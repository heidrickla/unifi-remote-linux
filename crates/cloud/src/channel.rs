//! One request to a console that is not on this network, over a WebRTC data channel. Who makes the
//! WebRTC connection is not decided here: it comes as a [`Peer`].

use crate::{
    CLIENT,
    blocks::{self, Part, Reader},
    broker::{Broker, random},
    error::{Error, Result},
    pass::{self, IceServer, Pass, Token},
    sign::hex,
    wake::{Waiter, Waker},
};
use account::{Credential, Line, Platform, Secret};
use serde_json::{Value, json};
use std::{io, os::fd::AsFd, time::Duration};

const CHANNEL: &str = "api:1";
const CONNECT: Duration = Duration::from_secs(20);
const ANSWER: Duration = Duration::from_secs(20);
/// What fits into one message of every WebRTC implementation.
const PIECE: usize = 16 * 1024;
const MAX_SDP: usize = 64 * 1024;
const MAX_CANDIDATE: usize = 1024;

/// A WebRTC connection with one ordered data channel, made by someone else. No call waits, except
/// for what it takes to make the offer.
pub trait Peer {
    /// Starts a connection with a channel of that name and gives the offer. `wake` is used
    /// whenever [`Peer::next`] has something new.
    fn offer(&mut self, channel: &str, ice: &[IceServer], wake: Waker) -> io::Result<String>;
    fn answer(&mut self, sdp: &str) -> io::Result<()>;
    fn add_candidate(&mut self, candidate: &Candidate) -> io::Result<()>;
    fn send(&mut self, message: &[u8]) -> io::Result<()>;
    fn next(&mut self) -> Option<PeerEvent>;
    fn close(&mut self);
}

#[derive(Clone, Debug, PartialEq)]
pub enum PeerEvent {
    Candidate(Candidate),
    /// The channel can be used.
    Open,
    Message(Vec<u8>),
    Closed,
}

/// A way the two ends may reach each other. `candidate` begins with `candidate:`.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub candidate: String,
    pub mid: Option<String>,
    pub line: Option<u16>,
}

/// In whose name a console is asked.
#[derive(Clone, Copy)]
pub enum Who<'a> {
    /// Someone who was invited, with the token of the link.
    Guest(&'a Secret),
    Person(&'a Credential),
}

#[derive(Debug, PartialEq)]
pub struct Answer {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Sends one POST with a JSON body to the console and waits for the answer. Blocks for as long as
/// the cloud and the console take, at most about two minutes, or until the line is cancelled.
pub fn ask_console(
    line: &Line,
    platform: &dyn Platform,
    who: Who,
    peer: &mut dyn Peer,
    path: &str,
    body: &[u8],
) -> Result<Answer> {
    let (token, role) = match who {
        Who::Guest(token) => (Token::Guest(token.clone()), "guest"),
        Who::Person(credential) => (pass::console_token(line, credential)?, "identityUser"),
    };
    let pass = Pass::new(line, &token)?;
    let place = format!("{}/{role}/connect/linux-{}", pass.device, uuid()?);
    let broker = Broker::connect(line, platform, pass, "console", &place)?;
    let mut call = Call {
        platform,
        broker,
        topic: format!("device/{place}"),
        peer,
        waiter: Waiter::new()?,
        answered: false,
    };
    let answer = call.run(&token, path, body);
    call.peer.close();
    answer
}

struct Call<'a> {
    platform: &'a dyn Platform,
    broker: Broker,
    topic: String,
    peer: &'a mut dyn Peer,
    waiter: Waiter,
    answered: bool,
}

/// What the console says on the broker.
#[derive(Debug, PartialEq)]
enum Signal {
    Answer(String),
    Candidate(Candidate),
    Failed(Error),
}

impl Call<'_> {
    fn run(&mut self, token: &Token, path: &str, body: &[u8]) -> Result<Answer> {
        let lost = |_: io::Error| Error::Lost;
        let ice = self.broker.pass.ice.clone();
        let offer = self.peer.offer(CHANNEL, &ice, self.waiter.waker());
        let user = self.broker.pass.user_token.clone();
        let shown = match token {
            Token::Guest(token) => token.expose(),
            Token::Person(_) => user.expose(),
        };
        // Candidates are asked for only after this, so none goes out before the offer.
        self.publish(json!({
            "event": "offer",
            "token": shown,
            "iceServers": ice,
            "offer": offer.map_err(lost)?,
        }))?;
        let end = self.platform.uptime() + CONNECT;
        while !matches!(self.next(end)?, PeerEvent::Open) {}

        let id = uuid()?;
        for piece in request(&id, path, user.expose(), body)?.chunks(PIECE) {
            self.peer.send(piece).map_err(lost)?;
        }
        let end = self.platform.uptime() + ANSWER;
        let mut reader = Reader::default();
        let mut status = None;
        loop {
            let PeerEvent::Message(bytes) = self.next(end)? else {
                continue;
            };
            reader.add(&bytes);
            while let Some((part, bytes)) = reader
                .take()
                .map_err(|_| Error::Answer("its blocks are wrong"))?
            {
                match (part, status) {
                    (Part::Header, _) => status = Some(read_header(&bytes, &id)?),
                    (Part::Body, Some(status)) => {
                        return Ok(Answer {
                            status,
                            body: bytes,
                        });
                    }
                    (Part::Body, None) => return Err(Error::Answer("it has no header")),
                }
            }
        }
    }

    fn publish(&mut self, mut message: Value) -> Result<()> {
        message["client"] = CLIENT.into();
        message["clientVersion"] = env!("CARGO_PKG_VERSION").into();
        message["os"] = "linux".into();
        self.broker
            .publish(&self.topic, message.to_string().as_bytes())
    }

    /// The next thing the connection says. Passes on what the two ends tell each other meanwhile.
    fn next(&mut self, end: Duration) -> Result<PeerEvent> {
        loop {
            while let Some(event) = self.peer.next() {
                match event {
                    PeerEvent::Candidate(own) => self.publish(json!({
                        "event": "icecandidate",
                        "candidate": own.candidate,
                        "mid": own.mid,
                        "mline_index": own.line,
                    }))?,
                    PeerEvent::Closed => return Err(Error::Lost),
                    other => return Ok(other),
                }
            }
            let now = self.platform.uptime();
            while let Some(message) = self.broker.receive(now)? {
                let done = match read_signal(&message.payload) {
                    Some(Signal::Answer(sdp)) if !self.answered => {
                        self.answered = true;
                        self.peer.answer(&sdp)
                    }
                    Some(Signal::Candidate(theirs)) => self.peer.add_candidate(&theirs),
                    Some(Signal::Failed(error)) => return Err(error),
                    _ => Ok(()),
                };
                done.map_err(|_| Error::Lost)?;
            }
            if now >= end {
                return Err(Error::Timeout);
            }
            self.waiter.wait(Some(self.broker.as_fd()), end - now);
        }
    }
}

fn request(id: &str, path: &str, token: &str, body: &[u8]) -> Result<Vec<u8>> {
    let header = json!({
        "id": id,
        "method": "POST",
        "type": "httpRequest",
        "path": path,
        "headers": {
            "Content-Length": body.len().to_string(),
            "Content-Type": "application/json; charset=utf-8",
            "Accept": "application/json",
            "Authorization": format!("Bearer {token}"),
        },
    });
    let mut out = Vec::new();
    blocks::write(&mut out, Part::Header, header.to_string().as_bytes())
        .and_then(|()| blocks::write(&mut out, Part::Body, body))
        .map_err(|_| Error::Internal("a request is too long"))?;
    Ok(out)
}

/// The status, which may be left out when all is well.
fn read_header(bytes: &[u8], id: &str) -> Result<u16> {
    let header: Value =
        serde_json::from_slice(bytes).map_err(|_| Error::Answer("its header is not JSON"))?;
    let of = header.get("id").and_then(Value::as_str);
    if of.is_some_and(|of| of != id) {
        return Err(Error::Answer("it is for another request"));
    }
    let status = header.get("statusCode").or_else(|| header.get("status"));
    match status {
        None => Ok(200),
        Some(status) => status
            .as_u64()
            .and_then(|status| u16::try_from(status).ok())
            .ok_or(Error::Answer("its status is wrong")),
    }
}

fn read_signal(bytes: &[u8]) -> Option<Signal> {
    let message: Value = serde_json::from_slice(bytes).ok()?;
    let text = |name| message.get(name).and_then(Value::as_str);
    match text("event") {
        None => {
            let said = message.pointer("/payload/message").and_then(Value::as_str);
            (said == Some("Device offline")).then_some(Signal::Failed(Error::ConsoleOffline))
        }
        Some("answer" | "sdpcomplete") => {
            let sdp = text("answer").filter(|sdp| sdp.len() <= MAX_SDP)?;
            Some(Signal::Answer(sdp.into()))
        }
        Some("icecandidate") => {
            let candidate = text("candidate").filter(|text| text.len() <= MAX_CANDIDATE)?;
            let candidate = candidate.strip_prefix("a=").unwrap_or(candidate);
            let line = message.get("mline_index").and_then(Value::as_u64);
            candidate.starts_with("candidate:").then(|| {
                Signal::Candidate(Candidate {
                    candidate: candidate.into(),
                    mid: text("mid").map(str::to_owned),
                    line: line.and_then(|line| line.try_into().ok()),
                })
            })
        }
        Some("error") => Some(Signal::Failed(match text("code") {
            Some("MAX_CONNECTIONS_REACHED") => Error::TooManyConnections,
            _ => Error::Answer("the console refused the connection"),
        })),
        Some(_) => None,
    }
}

fn uuid() -> Result<String> {
    let mut bytes: [u8; 16] = random()?;
    bytes[6] = bytes[6] & 0x0F | 0x40;
    bytes[8] = bytes[8] & 0x3F | 0x80;
    let text = hex(&bytes);
    let parts = [
        &text[..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..],
    ];
    Ok(parts.join("-"))
}

pub(crate) fn fuzz(bytes: &[u8]) {
    let _ = read_header(bytes, "id");
    if let Some(Signal::Candidate(candidate)) = read_signal(bytes) {
        assert!(candidate.candidate.starts_with("candidate:"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_console_says_is_read() {
        let read = |value: Value| read_signal(value.to_string().as_bytes());
        for event in ["answer", "sdpcomplete"] {
            let answer = json!({"event": event, "answer": "v=0"});
            assert_eq!(read(answer), Some(Signal::Answer("v=0".into())));
        }
        for text in ["a=candidate:1 1 udp", "candidate:1 1 udp"] {
            let told =
                json!({"event": "icecandidate", "candidate": text, "mid": "0", "mline_index": 0});
            let expected = Candidate {
                candidate: "candidate:1 1 udp".into(),
                mid: Some("0".into()),
                line: Some(0),
            };
            assert_eq!(read(told), Some(Signal::Candidate(expected)));
        }
        assert_eq!(
            read(json!({"event": "error", "code": "MAX_CONNECTIONS_REACHED"})),
            Some(Signal::Failed(Error::TooManyConnections))
        );
        assert_eq!(
            read(json!({"payload": {"message": "Device offline"}})),
            Some(Signal::Failed(Error::ConsoleOffline))
        );
        for other in [
            json!([]),
            json!({"event": "x"}),
            json!({"event": "answer"}),
            json!({"event": "icecandidate", "candidate": "evil"}),
            json!({"event": "answer", "answer": "x".repeat(MAX_SDP + 1)}),
        ] {
            assert_eq!(read(other), None);
        }
    }

    #[test]
    fn an_answer_to_another_request_is_refused() {
        assert_eq!(read_header(b"{\"id\":\"1\"}", "1"), Ok(200));
        assert_eq!(read_header(b"{\"statusCode\":404}", "1"), Ok(404));
        assert_eq!(read_header(b"{\"id\":\"1\",\"status\":403}", "1"), Ok(403));
        assert!(read_header(b"{\"id\":\"2\"}", "1").is_err());
        assert!(read_header(b"{\"status\":-1}", "1").is_err());
        assert!(read_header(b"no", "1").is_err());
    }
}
