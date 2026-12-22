//! The message broker, MQTT 3.1.1 over a WebSocket, and scripted viewers that talk through it. Like
//! AWS IoT it lets each identity use only its own topics and drops whoever tries another.

use crate::{
    cloud,
    routes::Request,
    server::{Shared, Stream, lock, upgrade},
};
use serde_json::Value;
use std::{
    io,
    sync::{Arc, Condvar, Mutex, PoisonError, mpsc},
    time::{Duration, Instant},
};
use tungstenite::{Error, Message, protocol::WebSocket};

#[derive(Default)]
pub struct Broker {
    state: Mutex<State>,
    news: Condvar,
}

#[derive(Default)]
struct State {
    clients: Vec<Client>,
    next: u64,
    /// Everything the devices published.
    published: Vec<(String, Vec<u8>)>,
    refuse: bool,
    silent: bool,
    lenient: bool,
}

struct Client {
    number: u64,
    name: String,
    topic: String,
    to: mpsc::Sender<Vec<u8>>,
}

impl Broker {
    /// Hands a message to everyone who subscribed to its topic. Gives how many did.
    pub fn publish(&self, topic: &str, payload: &[u8]) -> usize {
        let mut packet = vec![0x30];
        let mut left = topic.len() + 2 + payload.len();
        while left > 127 {
            packet.push(u8::try_from(left % 128).expect("below 128") | 128);
            left /= 128;
        }
        packet.push(u8::try_from(left).expect("below 128"));
        packet.extend(u16::try_from(topic.len()).expect("short").to_be_bytes());
        packet.extend(topic.as_bytes());
        packet.extend(payload);
        let state = lock(&self.state);
        let wanted = state
            .clients
            .iter()
            .filter(|client| matches(&client.topic, topic));
        wanted
            .filter(|client| client.to.send(packet.clone()).is_ok())
            .count()
    }

    /// The names of those who are connected and subscribed.
    pub fn clients(&self) -> Vec<String> {
        let state = lock(&self.state);
        state.clients.iter().map(|c| c.name.clone()).collect()
    }

    /// Cuts everyone off.
    pub fn cut(&self) {
        lock(&self.state).clients.clear();
    }

    /// Whether to turn everyone away, as a broker does that is not well.
    pub fn refuse(&self, refuse: bool) {
        lock(&self.state).refuse = refuse;
    }

    /// Lets clients stay whose keys have expired.
    pub fn lenient(&self, lenient: bool) {
        lock(&self.state).lenient = lenient;
    }

    /// Whether to stop answering without closing, as after a network that went away.
    pub fn silent(&self, silent: bool) {
        lock(&self.state).silent = silent;
    }

    /// The first message after `from` that `wanted` takes, and where to go on.
    pub fn wait<T>(
        &self,
        from: usize,
        limit: Duration,
        wanted: impl Fn(&str, &[u8]) -> Option<T>,
    ) -> Option<(usize, T)> {
        let end = Instant::now() + limit;
        let mut state = lock(&self.state);
        loop {
            let mut new = state.published.iter().enumerate().skip(from);
            let found =
                new.find_map(|(at, (topic, payload))| Some((at + 1, wanted(topic, payload)?)));
            let left = end.saturating_duration_since(Instant::now());
            if found.is_some() || left.is_zero() {
                return found;
            }
            state = self
                .news
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

fn matches(filter: &str, topic: &str) -> bool {
    let (filter, topic) = (filter.split('/'), topic.split('/'));
    filter.clone().count() == topic.clone().count()
        && filter.zip(topic).all(|(f, t)| f == "+" || f == t)
}

/// Someone who looks at the screens of the invented organization.
pub struct Viewer {
    shared: Arc<Shared>,
    topic: String,
    seen: usize,
}

impl Viewer {
    pub(crate) fn new(shared: Arc<Shared>, peer: &str, request: &str) -> Self {
        let identity = lock(&shared.world).cloud.identity.clone();
        let topic = format!("client/{identity}/peer/{peer}/screenshare/{request}");
        Self {
            shared,
            topic,
            seen: 0,
        }
    }

    pub fn send(&self, message: &Value) {
        self.send_raw(message.to_string().as_bytes());
    }

    pub fn send_raw(&self, bytes: &[u8]) {
        self.shared
            .broker
            .publish(&format!("{}/forwarded", self.topic), bytes);
    }

    /// The next message for this viewer and request, or `None` if none comes in time.
    pub fn next(&mut self, limit: Duration) -> Option<Value> {
        let (seen, message) = self
            .shared
            .broker
            .wait(self.seen, limit, |topic, payload| {
                (topic == self.topic).then(|| serde_json::from_slice(payload).expect("JSON"))
            })?;
        self.seen = seen;
        Some(message)
    }
}

pub(crate) fn serve(stream: Stream, request: &Request, shared: &Shared) -> io::Result<()> {
    let keys = cloud::signed_by(&lock(&shared.world), request);
    let good = keys.filter(|_| request.header("sec-websocket-protocol") == "mqtt");
    let refused = lock(&shared.broker.state).refuse;
    let Some(keys) = good.filter(|_| !refused) else {
        return crate::server::refuse(stream, 403);
    };
    let mut socket = upgrade(stream, request, Some("mqtt"))?;
    let tick = Some(Duration::from_millis(5));
    socket.get_ref().sock.set_read_timeout(tick)?;
    let (to, from) = mpsc::channel();
    let number = {
        let mut state = lock(&shared.broker.state);
        state.next += 1;
        state.next
    };
    let mut talk = Talk {
        shared,
        to: Some(to),
        number,
        keys,
        name: String::new(),
    };
    let ended = talk.run(&mut socket, &from);
    let mut state = lock(&shared.broker.state);
    state.clients.retain(|client| client.number != number);
    ended
}

struct Talk<'a> {
    shared: &'a Shared,
    /// Goes to the list of clients once there is a subscription.
    to: Option<mpsc::Sender<Vec<u8>>>,
    number: u64,
    keys: String,
    name: String,
}

impl Talk<'_> {
    fn run(
        &mut self,
        socket: &mut WebSocket<Stream>,
        from: &mpsc::Receiver<Vec<u8>>,
    ) -> io::Result<()> {
        let gone = || io::Error::from(io::ErrorKind::ConnectionAborted);
        loop {
            match socket.read() {
                Ok(Message::Binary(packet)) => {
                    let silent = lock(&self.shared.broker.state).silent;
                    if let Some(answer) = self.answer(&packet).ok_or_else(gone)?
                        && !silent
                    {
                        socket
                            .send(Message::binary(answer))
                            .map_err(io::Error::other)?;
                    }
                }
                Ok(_) => {}
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(io::Error::other(error)),
            }
            let expired = {
                let world = lock(&self.shared.world);
                world.cloud.keys[&self.keys].expires_at <= world.clock.wall_ms()
            };
            if expired && !lock(&self.shared.broker.state).lenient {
                return Err(gone());
            }
            loop {
                match from.try_recv() {
                    // In two pieces, since nothing says that a packet is one message.
                    Ok(packet) => {
                        let (one, two) = packet.split_at(packet.len() / 2);
                        for part in [one, two] {
                            socket
                                .send(Message::binary(part.to_vec()))
                                .map_err(io::Error::other)?;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Err(gone()),
                }
            }
        }
    }

    /// What to answer. `None` for what a broker cuts the connection for.
    fn answer(&mut self, packet: &[u8]) -> Option<Option<Vec<u8>>> {
        let first = *packet.first()?;
        let length = packet.iter().skip(1).position(|byte| byte & 128 == 0)?;
        let body = &packet[length + 2..];
        let text = |bytes: &[u8]| {
            let size = usize::from(u16::from_be_bytes([*bytes.first()?, *bytes.get(1)?]));
            let text = String::from_utf8(bytes.get(2..2 + size)?.to_vec()).ok()?;
            Some((text, bytes[2 + size..].to_vec()))
        };
        match first {
            0x10 => {
                let (protocol, rest) = text(body)?;
                self.name = text(rest.get(4..)?)?.0;
                let good = protocol == "MQTT" && rest[0] == 4 && !self.name.is_empty();
                Some(Some(vec![0x20, 2, 0, u8::from(!good)]))
            }
            0x82 if !self.name.is_empty() => {
                let (topic, _) = text(&body[2..])?;
                let allowed = self.allowed(&topic);
                if allowed {
                    lock(&self.shared.broker.state).clients.push(Client {
                        number: self.number,
                        name: self.name.clone(),
                        topic,
                        to: self.to.take()?,
                    });
                }
                let code = if allowed { 0 } else { 0x80 };
                Some(Some(vec![0x90, 3, body[0], body[1], code]))
            }
            0x30 if self.to.is_none() => {
                let (topic, payload) = text(body)?;
                if !self.allowed(&topic) || topic.contains('+') {
                    return None;
                }
                let broker = &self.shared.broker;
                lock(&broker.state).published.push((topic, payload));
                broker.news.notify_all();
                Some(None)
            }
            0xC0 => Some(Some(vec![0xD0, 0])),
            _ => None,
        }
    }

    fn allowed(&self, topic: &str) -> bool {
        let world = lock(&self.shared.world);
        let own = format!("client/{}/", world.cloud.identity);
        let vendor = !world.cloud.only_vendor_topics
            || !topic.contains("/connect/")
            || topic.contains("/connect/windows-");
        topic.starts_with(&own) && vendor
    }
}
