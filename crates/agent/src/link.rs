//! The connection to the relay: kept up while the computer is paired, and the way every session
//! begins and ends.

use crate::{
    machine,
    service::{Connection, Order, STOPPED_FOR, Service, SessionStatus, now},
    session::{self, Cause, Connected, Setting, ToSession, plain},
    store::Pairing,
};
use futures_util::{SinkExt, StreamExt};
use proto::{
    Secret,
    relay::{Declined, Detail, FromRelay, Request, SessionId, Status, ToRelay},
    strict::MAX_MESSAGE,
};
use std::{future::pending, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{
        self, Message,
        client::IntoClientRequest,
        http::{HeaderMap, HeaderValue, StatusCode, header},
        protocol::WebSocketConfig,
    },
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const CONNECT: Duration = Duration::from_secs(30);
const SEND: Duration = Duration::from_secs(10);
const WELCOME: Duration = Duration::from_secs(30);
const STATUS_EVERY: Duration = Duration::from_secs(10);
/// Longer than a session needs to release its source.
const SESSION_END: Duration = Duration::from_secs(10);
const REFUSED: Duration = Duration::from_secs(3600);
const REFUSED_MOST: Duration = Duration::from_secs(24 * 3600);
const REMOVED: u16 = 4410;
const REPLACED: u16 = 4409;

/// Why there is no connection any more.
#[derive(Debug, PartialEq)]
enum End {
    Quit,
    Reload,
    Removed,
    /// Try again, no sooner than this if the relay named a time.
    Lost {
        why: String,
        wait: Option<Duration>,
    },
    /// The credential was not accepted.
    Refused,
}

fn lost(why: impl std::fmt::Display) -> End {
    End::Lost {
        why: why.to_string(),
        wait: None,
    }
}

pub async fn run(service: Arc<Service>, orders: mpsc::Receiver<Order>) {
    let (to_relay, mut outgoing) = mpsc::channel(256);
    let mut keeper = Keeper {
        service,
        orders,
        to_relay,
        session: None,
        stopped_until: None,
        alone_until: None,
        view_only: false,
        quit: None,
    };
    let mut backoff = Backoff::default();
    loop {
        let pairing = match keeper.service.store.pairing() {
            Ok(Some(pairing)) => pairing,
            read => {
                let problem = read.err().map(|error| error.to_string());
                keeper.show(Connection::Unpaired, problem);
                match keeper.wait(None).await {
                    End::Quit => break,
                    _ => continue,
                }
            }
        };
        let device = Some(pairing.device_id.clone());
        keeper.service.show(|status| status.device_id = device);
        keeper.show(Connection::Connecting, None);
        let mut online = None;
        let end = match keeper.connect(&pairing).await {
            Ok(mut socket) => {
                let end = keeper
                    .serve(&pairing, &mut socket, &mut outgoing, &mut online)
                    .await;
                keeper.part(&end).await;
                keeper.say_goodbye(&mut socket, &mut outgoing, &end).await;
                end
            }
            Err(end) => {
                keeper.part(&end).await;
                end
            }
        };
        if online.is_some_and(|since: Instant| since.elapsed() >= Backoff::MOST) {
            backoff = Backoff::default();
        }
        let wait = match end {
            End::Quit => break,
            End::Reload => {
                backoff = Backoff::default();
                continue;
            }
            End::Removed => {
                log::warn!("this computer was removed in Site Manager");
                if let Err(error) = keeper.service.forget_pairing() {
                    // Without this the next start would try the dead credential again.
                    log::error!("deleting the credential: {error}");
                }
                continue;
            }
            End::Refused => {
                let wait = backoff.refused();
                log::warn!("UniFi refused this computer's credential");
                let problem = "UniFi does not accept this computer any more. If you removed it in Site Manager, unpair it here and pair it again.";
                keeper.show(Connection::Offline, Some(problem.into()));
                wait
            }
            End::Lost { why, wait } => {
                let wait = wait.unwrap_or_else(|| backoff.lost());
                log::warn!(
                    "no connection to UniFi: {why}; next try in {} s",
                    wait.as_secs()
                );
                let problem = format!("No connection to UniFi ({why}). The service keeps trying.");
                keeper.show(Connection::Offline, Some(problem));
                wait
            }
        };
        let end = keeper.wait(Some(wait)).await;
        if matches!(end, End::Quit | End::Reload) {
            // A session that was going on without the relay ends here too.
            keeper.part(&end).await;
            backoff = Backoff::default();
        }
        if end == End::Quit {
            break;
        }
    }
    if let Some(quit) = keeper.quit.take() {
        let _ = quit.send(());
    }
}

/// A session that is running or on its way out.
struct Current {
    id: SessionId,
    inbox: mpsc::Sender<ToSession>,
    task: JoinHandle<Cause>,
    connected: mpsc::Receiver<Connected>,
    viewer: String,
    address: Option<String>,
    ending: bool,
    /// The viewer is connected and needs the relay no more.
    shown: bool,
    /// A viewer that asked while this session was on its way out.
    next: Option<Request>,
}

/// Looks after the orders and the session, whether or not there is a connection.
struct Keeper {
    service: Arc<Service>,
    orders: mpsc::Receiver<Order>,
    to_relay: mpsc::Sender<ToRelay>,
    session: Option<Current>,
    stopped_until: Option<Instant>,
    /// Until when a session may go on without the relay connection it came from.
    alone_until: Option<Instant>,
    /// The last source could not take keys or pointer.
    view_only: bool,
    quit: Option<oneshot::Sender<()>>,
}

enum Event {
    Order(Option<Order>),
    Connected(Connected),
    SessionOver,
    StopOver,
    AloneOver,
}

impl Keeper {
    fn show(&self, connection: Connection, problem: Option<String>) {
        self.service.show(|status| {
            status.connection = connection;
            status.problem = problem;
            if connection == Connection::Unpaired {
                status.device_id = None;
            }
        });
    }

    /// The next thing to look after. Dropping this loses nothing.
    async fn next(&mut self) -> Event {
        let (stopped_until, alone_until) = (self.stopped_until, self.alone_until);
        let session = async {
            match &mut self.session {
                None => pending().await,
                Some(current) => tokio::select! {
                    biased;
                    Some(connected) = current.connected.recv() => Event::Connected(connected),
                    _ = &mut current.task => Event::SessionOver,
                },
            }
        };
        let (stop_over, alone_over) = (at(stopped_until), at(alone_until));
        tokio::select! {
            order = self.orders.recv() => Event::Order(order),
            event = session => event,
            () = stop_over => Event::StopOver,
            () = alone_over => Event::AloneOver,
        }
    }

    /// Does what an event asks for, and says when the connection has to end for it.
    fn handle(&mut self, event: Event) -> Option<End> {
        match event {
            Event::Order(None) => return Some(End::Quit),
            Event::Order(Some(Order::Quit(quit))) => {
                self.quit = Some(quit);
                return Some(End::Quit);
            }
            Event::Order(Some(Order::Reload)) => return Some(End::Reload),
            Event::Order(Some(Order::Stop)) => {
                self.stopped_until = Some(Instant::now() + STOPPED_FOR);
                let until = now() + STOPPED_FOR.as_secs();
                self.service.show(|s| s.stopped_until = Some(until));
                self.end_session(Cause::Stopped {
                    blocked_seconds: STOPPED_FOR.as_secs(),
                });
            }
            Event::Order(Some(Order::Close)) => self.end_session(Cause::Closed),
            Event::Order(Some(Order::Open)) | Event::StopOver => {
                self.stopped_until = None;
                self.service.show(|status| status.stopped_until = None);
            }
            Event::AloneOver => {
                self.alone_until = None;
                self.end_session(Cause::RelayLost);
            }
            Event::Connected(connected) => {
                self.view_only = !connected.input;
                if let Some(current) = &mut self.session {
                    current.shown = true;
                    let shown = SessionStatus {
                        viewer: current.viewer.clone(),
                        address: current.address.clone(),
                        source: connected.source.into(),
                        since: now(),
                    };
                    self.service.show(|status| status.session = Some(shown));
                }
            }
            Event::SessionOver => {
                self.service.show(|status| status.session = None);
                let next = self.session.take().and_then(|current| current.next);
                if let Some(request) = next {
                    self.request(request);
                }
            }
        }
        None
    }

    /// Waits without a connection. A finished wait is a `Lost` with nothing to say.
    async fn wait(&mut self, time: Option<Duration>) -> End {
        let until = time.map(|time| Instant::now() + time);
        loop {
            let event = match until {
                Some(until) => match timeout_at(until, self.next()).await {
                    Ok(event) => event,
                    Err(_) => return lost(""),
                },
                None => self.next().await,
            };
            if let Some(end) = self.handle(event) {
                return end;
            }
        }
    }

    fn end_session(&mut self, cause: Cause) {
        if let Some(current) = &mut self.session {
            current.ending = true;
            current.next = None;
            let _ = current.inbox.try_send(ToSession::End(cause));
        }
    }

    /// Ends a session along with the connection it came from, unless it may go on for a while.
    async fn part(&mut self, end: &End) {
        if let (End::Lost { .. }, Some(current)) = (end, &self.session) {
            let grace = self.service.status().settings.performance.relay_grace;
            if current.shown && !current.ending && grace > 0 {
                let until = Instant::now() + Duration::from_secs(grace.into());
                self.alone_until.get_or_insert(until);
                return;
            }
        }
        self.alone_until = None;
        self.end_session(match end {
            End::Quit => Cause::ServiceStopping,
            End::Reload => Cause::Unpaired,
            End::Removed => Cause::Removed,
            End::Lost { .. } | End::Refused => Cause::RelayLost,
        });
        if let Some(mut current) = self.session.take() {
            if timeout(SESSION_END, &mut current.task).await.is_err() {
                log::warn!("session {} did not end in time", current.id);
                current.task.abort();
            }
            self.service.show(|status| status.session = None);
        }
    }

    async fn connect(&mut self, pairing: &Pairing) -> Result<Socket, End> {
        let mut request = pairing.relay.as_str().into_client_request().map_err(lost)?;
        let headers = request.headers_mut();
        headers.insert(header::AUTHORIZATION, bearer(&pairing.token)?);
        let agent = HeaderValue::from_str(&machine::user_agent()).map_err(lost)?;
        headers.insert(header::USER_AGENT, agent);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let tls = Connector::Rustls(Arc::clone(&self.service.tls));
        let connect = connect_async_tls_with_config(request, Some(config), true, Some(tls));
        let connect = timeout(CONNECT, connect);
        tokio::pin!(connect);
        loop {
            tokio::select! {
                connected = &mut connect => return match connected {
                    Ok(Ok((socket, _))) => Ok(socket),
                    Ok(Err(tungstenite::Error::Http(answer))) => {
                        Err(turned_away(answer.status(), answer.headers()))
                    }
                    Ok(Err(error)) => Err(lost(error)),
                    Err(_) => Err(lost("no answer")),
                },
                event = self.next() => if let Some(end) = self.handle(event) {
                    return Err(end);
                },
            }
        }
    }

    /// Runs the connection until it ends. `online` is set once the relay has said welcome.
    async fn serve(
        &mut self,
        pairing: &Pairing,
        socket: &mut Socket,
        outgoing: &mut mpsc::Receiver<ToRelay>,
        online: &mut Option<Instant>,
    ) -> End {
        let mut silent_at = Instant::now() + WELCOME;
        let next_ping = || machine::RELAY_PING.map(|interval| Instant::now() + interval);
        let mut ping_at = next_ping();
        let mut silence = WELCOME;
        let mut told: Option<(Status, Instant)> = None;
        loop {
            let status = self.relay_status();
            let status_at = online.is_some().then(|| match &told {
                None => Some(Instant::now()),
                Some((last, _)) if same_state(last, &status) => None,
                Some((_, at)) => Some(*at + STATUS_EVERY),
            });
            let report = at(status_at.flatten());
            tokio::select! {
                // Use an absolute deadline across select iterations. Only incoming traffic resets silent_at.
                _ = at(ping_at), if ping_at.is_some() && online.is_some() => {
                    match timeout(SEND, socket.send(Message::Ping(Default::default()))).await {
                        Ok(Ok(())) => ping_at = next_ping(),
                        Ok(Err(error)) => return lost(error),
                        Err(_) => return lost("relay ping timed out"),
                    }
                }
                frame = timeout_at(silent_at, socket.next()) => {
                    let text = match frame {
                        Err(_) => return lost("the relay went silent"),
                        Ok(None) => return lost("the relay closed the connection"),
                        Ok(Some(Err(error))) => return lost(error),
                        Ok(Some(Ok(Message::Text(text)))) => Some(text),
                        Ok(Some(Ok(Message::Close(frame)))) => {
                            return match frame.map(|f| u16::from(f.code)) {
                                Some(REMOVED) => End::Removed,
                                Some(REPLACED) => {
                                    lost("another agent is connected as this computer")
                                }
                                _ => lost("the relay closed the connection"),
                            };
                        }
                        Ok(Some(Ok(Message::Binary(_)))) => return lost("a binary frame"),
                        Ok(Some(Ok(Message::Pong(_)))) if ping_at.is_some() => {
                            log::debug!("UniFi relay pong");
                            None
                        }
                        Ok(Some(Ok(_))) => None,
                    };
                    if let Some(text) = text {
                        match FromRelay::parse(&text) {
                            Ok(FromRelay::Welcome { device_id, heartbeat_seconds }) => {
                                if !device_id.eq_ignore_ascii_case(&pairing.device_id) {
                                    log::warn!("the relay knows this computer by another name");
                                }
                                silence = Duration::from_secs(3 * heartbeat_seconds);
                                if online.is_none() {
                                    *online = Some(Instant::now());
                                    log::info!("connected to UniFi");
                                    self.show(Connection::Online, None);
                                    self.alone_until = None;
                                    let service = Arc::clone(&self.service);
                                    tokio::spawn(async move { service.report_password().await });
                                }
                            }
                            Ok(_) if online.is_none() => return lost("no welcome"),
                            Ok(message) => if let Some(end) = self.message(message) {
                                return end;
                            },
                            Err(bad) => {
                                log::warn!("a frame from the relay: {}", bad.why);
                                if let Some(session) = bad.request {
                                    self.decline(session, Declined::NotReady);
                                }
                            }
                        }
                    }
                    if online.is_some() {
                        silent_at = Instant::now() + silence;
                    }
                }
                Some(message) = outgoing.recv() => {
                    if let Err(end) = send(socket, &message).await {
                        return end;
                    }
                }
                () = report => {
                    if let Err(end) = send(socket, &ToRelay::Status(status.clone())).await {
                        return end;
                    }
                    told = Some((status, Instant::now()));
                }
                event = self.next() => if let Some(end) = self.handle(event) {
                    return end;
                },
            }
        }
    }

    /// What a session said last still goes out when this side ends the connection.
    async fn say_goodbye(
        &self,
        socket: &mut Socket,
        outgoing: &mut mpsc::Receiver<ToRelay>,
        end: &End,
    ) {
        let ours = matches!(end, End::Quit | End::Reload);
        while let Ok(message) = outgoing.try_recv() {
            if ours && send(socket, &message).await.is_err() {
                return;
            }
        }
        if ours {
            let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
        }
    }

    fn message(&mut self, message: FromRelay) -> Option<End> {
        match message {
            FromRelay::Request(request) => self.request(request),
            FromRelay::Answer { session, sdp } => self.pass(&session, ToSession::Answer(sdp)),
            FromRelay::Candidate {
                session,
                candidate,
                mid,
            } => {
                if !candidate.is_empty() {
                    self.pass(&session, ToSession::Candidate { candidate, mid });
                }
            }
            FromRelay::Bye { session, reason } => match &mut self.session {
                Some(current) if current.id == session => {
                    current.ending = true;
                    self.pass(&session, ToSession::End(Cause::Bye(reason)));
                }
                Some(current) => {
                    current.next.take_if(|next| next.session == session);
                }
                None => {}
            },
            FromRelay::Disconnect { .. } | FromRelay::Uninstall => return Some(End::Removed),
            FromRelay::Welcome { .. } | FromRelay::Unknown => {}
        }
        None
    }

    fn pass(&self, session: &SessionId, message: ToSession) {
        if let Some(current) = self.session.as_ref().filter(|c| c.id == *session)
            // A session has room for all it can use; what does not fit is no loss.
            && current.inbox.try_send(message).is_err()
        {
            log::debug!("session {session} took no more messages");
        }
    }

    fn decline(&self, session: SessionId, reason: Declined) {
        log::info!("session {session} declined: {reason:?}");
        self.relay(ToRelay::Declined { session, reason });
    }

    fn relay(&self, message: ToRelay) {
        if self.to_relay.try_send(message).is_err() {
            log::warn!("the relay connection is behind; a message was dropped");
        }
    }

    fn relay_status(&self) -> Status {
        if self.service.status().settings.closed {
            return Status::Limited {
                detail: Detail::ClosedLocally,
            };
        }
        match self.stopped_until {
            Some(until) => Status::Blocked {
                retry_after: seconds_left(until),
            },
            None if self.view_only => Status::Limited {
                detail: Detail::AccessibilityNotGranted,
            },
            None => Status::Ok,
        }
    }

    fn request(&mut self, request: Request) {
        match self.relay_status() {
            Status::Blocked { retry_after } => {
                return self.decline(request.session, Declined::Blocked { retry_after });
            }
            Status::Limited {
                detail: Detail::ClosedLocally,
            } => return self.decline(request.session, Declined::NotReady),
            Status::Limited { .. } | Status::Ok => {}
        }
        match &mut self.session {
            Some(current) if current.ending && current.next.is_none() => {
                current.next = Some(request);
                return;
            }
            Some(_) => return self.decline(request.session, Declined::Busy),
            None => {}
        }
        let store = &self.service.store;
        let read = || Ok((store.pairing()?, store.password()?, store.settings()?));
        let (pairing, password, settings) = match read() {
            Ok((Some(pairing), password, settings)) => (pairing, password, settings),
            Ok((None, ..)) => return self.decline(request.session, Declined::NotReady),
            Err(error) => {
                let error: std::io::Error = error;
                log::error!("{error}");
                return self.decline(request.session, Declined::NotReady);
            }
        };
        let (inbox, messages) = mpsc::channel(128);
        let (tell, connected) = mpsc::channel(1);
        let setting = Setting {
            device: pairing.device_id,
            password,
            servers: session::servers(&request, &pairing.ice_servers),
            sources: self.service.sources.clone(),
            settings,
            live: self.service.watch(),
            tls: Arc::clone(&self.service.tls),
            to_relay: self.to_relay.clone(),
            connected: tell,
        };
        let viewer = &request.viewer;
        self.session = Some(Current {
            id: request.session.clone(),
            inbox,
            viewer: plain(viewer.name.as_ref().unwrap_or(&viewer.id)),
            address: viewer.address.as_deref().map(plain),
            task: tokio::spawn(session::run(request, setting, messages)),
            connected,
            ending: false,
            shown: false,
            next: None,
        });
    }
}

/// Waits for a moment, or for ever when there is none.
async fn at(moment: Option<Instant>) {
    match moment {
        Some(moment) => sleep_until(moment).await,
        None => pending().await,
    }
}

fn same_state(a: &Status, b: &Status) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

fn seconds_left(until: Instant) -> u64 {
    let left = until.saturating_duration_since(Instant::now());
    left.as_secs().clamp(1, STOPPED_FOR.as_secs())
}

fn bearer(token: &Secret) -> Result<HeaderValue, End> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.0))
        .map_err(|_| lost("the credential"))?;
    value.set_sensitive(true);
    Ok(value)
}

async fn send(socket: &mut Socket, message: &ToRelay) -> Result<(), End> {
    let text = serde_json::to_string(message).map_err(lost)?;
    if text.len() > MAX_MESSAGE {
        log::error!("a message too large for the relay");
        return Ok(());
    }
    match timeout(SEND, socket.send(Message::text(text))).await {
        Ok(sent) => sent.map_err(lost),
        Err(_) => Err(lost("the relay takes no messages")),
    }
}

/// The meaning of a refused connection.
fn turned_away(status: StatusCode, headers: &HeaderMap) -> End {
    let wait = headers
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .map(|seconds: u64| Duration::from_secs(seconds.clamp(1, 24 * 3600)));
    match status {
        StatusCode::UNAUTHORIZED => End::Refused,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => End::Lost {
            why: format!("answer {}", status.as_u16()),
            wait,
        },
        _ => lost(format!("answer {}", status.as_u16())),
    }
}

/// How long to wait before the next try.
#[derive(Debug, Default)]
struct Backoff {
    failures: u32,
    refusals: u32,
}

impl Backoff {
    const MOST: Duration = Duration::from_secs(60);

    fn lost(&mut self) -> Duration {
        let wait = Duration::from_secs(1 << self.failures.min(6)).min(Self::MOST);
        self.failures += 1;
        // Many computers lose a relay at once and must not all come back at once.
        wait.mul_f64(0.75 + 0.25 * random())
    }

    fn refused(&mut self) -> Duration {
        let wait = (REFUSED * (1 << self.refusals.min(5))).min(REFUSED_MOST);
        self.refusals += 1;
        wait
    }
}

/// Between nought and one.
fn random() -> f64 {
    let mut byte = [0];
    // Without randomness every wait is its longest, which still works.
    aws_lc_rs::rand::fill(&mut byte).map_or(1.0, |()| f64::from(byte[0]) / 255.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_double_and_stop_growing() {
        let mut backoff = Backoff::default();
        for longest in [1, 2, 4, 8, 16, 32, 60, 60, 60] {
            let wait = backoff.lost().as_secs_f64();
            assert!(
                wait <= f64::from(longest) && wait >= 0.75 * f64::from(longest),
                "{wait}"
            );
        }
        let hours: Vec<u64> = (0..7).map(|_| backoff.refused().as_secs() / 3600).collect();
        assert_eq!(hours, [1, 2, 4, 8, 16, 24, 24]);
    }

    #[test]
    fn a_refused_connection_says_when_to_come_back() {
        let headers = HeaderMap::from_iter([(header::RETRY_AFTER, HeaderValue::from(90))]);
        assert_eq!(
            turned_away(StatusCode::UNAUTHORIZED, &headers),
            End::Refused
        );
        for (status, expected) in [(429, Some(90)), (503, Some(90)), (500, None)] {
            let End::Lost { wait, .. } =
                turned_away(StatusCode::from_u16(status).unwrap(), &headers)
            else {
                panic!("not lost");
            };
            assert_eq!(wait.map(|w| w.as_secs()), expected);
        }
    }
}
