//! Requests to a console that is somewhere else, with a WebRTC connection that is only memory.

use crate::common::Setup;
use account::{Cancel, Line, Secret, read_answer};
use cloud::{Answer, Candidate, Error, IceServer, Peer, PeerEvent, Waker, Who, ask_console};
use mock_console::Mock;
use serde_json::{Value, json};
use std::{collections::VecDeque, io, sync::Arc, thread, time::Duration};

const PATH: &str = "/proxy/users/api/v2/identity/network/ssl_inspection/installed_certificates";
const OWN: &str = "candidate:1 1 udp 1 10.0.0.2 5000 typ host";

/// What the console sends back for the header and body it got.
type Console = fn(&Value, &[u8]) -> Vec<u8>;

/// The near end; the console is inside it and answers once both ends know each other.
struct Memory {
    mock: Arc<Mock>,
    waker: Option<Waker>,
    events: VecDeque<PeerEvent>,
    arrived: Vec<u8>,
    said: Vec<String>,
    console: Console,
    opens: bool,
    closed: bool,
}

impl Memory {
    fn new(setup: &Setup, console: Console) -> Self {
        Self {
            mock: setup.mock.clone(),
            waker: None,
            events: VecDeque::new(),
            arrived: Vec::new(),
            said: Vec::new(),
            console,
            opens: true,
            closed: false,
        }
    }

    fn give(&mut self, event: PeerEvent) {
        self.events.push_back(event);
        self.waker.as_ref().unwrap().wake();
    }
}

impl Peer for Memory {
    fn offer(&mut self, channel: &str, ice: &[IceServer], waker: Waker) -> io::Result<String> {
        assert_eq!((channel, ice.len()), ("api:1", 1));
        self.waker = Some(waker);
        self.give(PeerEvent::Candidate(Candidate {
            candidate: OWN.into(),
            mid: Some("0".into()),
            line: Some(0),
        }));
        Ok("offer-sdp".into())
    }

    fn answer(&mut self, sdp: &str) -> io::Result<()> {
        self.said.push(sdp.into());
        Ok(())
    }

    fn add_candidate(&mut self, candidate: &Candidate) -> io::Result<()> {
        self.said.push(candidate.candidate.clone());
        if self.opens {
            self.give(PeerEvent::Open);
        }
        Ok(())
    }

    fn send(&mut self, message: &[u8]) -> io::Result<()> {
        self.arrived.extend(message);
        let length = |at: usize| {
            let bytes = self.arrived.get(at + 4..at + 8)?;
            usize::try_from(u32::from_be_bytes(bytes.try_into().ok()?)).ok()
        };
        let Some(header) = length(0) else {
            return Ok(());
        };
        let Some(body) = length(8 + header) else {
            return Ok(());
        };
        if self.arrived.len() < 16 + header + body {
            return Ok(());
        }
        assert_eq!(self.arrived[..4], [1, 1, 0, 0]);
        assert_eq!(self.arrived[8 + header..][..4], [2, 3, 0, 0]);
        let head = serde_json::from_slice(&self.arrived[8..8 + header]).unwrap();
        let answer = (self.console)(&head, &self.arrived[16 + header..]);
        for piece in answer.chunks(11) {
            self.give(PeerEvent::Message(piece.into()));
        }
        Ok(())
    }

    fn next(&mut self) -> Option<PeerEvent> {
        let event = self.events.pop_front();
        if event.is_none() && !self.opens {
            // Nobody comes, and the time goes by.
            self.mock.clock().advance(Duration::from_secs(5));
        }
        event
    }

    fn close(&mut self) {
        self.closed = true;
    }
}

fn block(part: u8, bytes: &[u8]) -> Vec<u8> {
    let length = u32::try_from(bytes.len()).unwrap().to_be_bytes();
    [&[part, 1, 0, 0], length.as_slice(), bytes].concat()
}

fn good(head: &Value, body: &[u8]) -> Vec<u8> {
    assert_eq!(head["path"], PATH);
    assert_eq!(head["method"], "POST");
    assert_eq!(head["headers"]["Content-Length"], body.len().to_string());
    let header = json!({"id": head["id"], "statusCode": 200}).to_string();
    let answer = json!({"code": 1, "data": {"got": body.len()}}).to_string();
    [block(1, header.as_bytes()), block(2, answer.as_bytes())].concat()
}

/// The console's side on the broker: waits for an offer and answers it.
fn console(mock: &Arc<Mock>, role: &'static str, replies: Vec<Value>) -> thread::JoinHandle<Value> {
    let mock = mock.clone();
    thread::spawn(move || {
        let broker = mock.broker();
        let limit = Duration::from_secs(10);
        let read = |topic: &str, payload: &[u8]| {
            let message: Value = serde_json::from_slice(payload).unwrap();
            Some((topic.to_owned(), message))
        };
        let (at, (topic, offer)) = broker.wait(0, limit, read).expect("an offer");
        let before =
            format!("client/eu-west-1:11111111-2222/device/clouddev-77/{role}/connect/linux-");
        assert!(topic.starts_with(&before), "{topic}");
        // The candidate that was found first comes after the offer.
        let (_, (_, own)) = broker.wait(at, limit, read).expect("a candidate");
        assert_eq!(
            (&own["event"], &own["candidate"]),
            (&json!("icecandidate"), &json!(OWN))
        );
        for reply in replies {
            broker.publish(
                &topic.replace("/device/", "/"),
                reply.to_string().as_bytes(),
            );
        }
        offer
    })
}

fn usual() -> Vec<Value> {
    vec![
        json!({"event": "answer", "answer": "answer-sdp"}),
        json!({"event": "answer", "answer": "a second one"}),
        json!({"event": "icecandidate", "candidate": "a=candidate:9 1 udp 1 10.0.0.1 1 typ host",
            "mid": "0", "mline_index": 0}),
    ]
}

fn ask(setup: &Setup, peer: &mut Memory, body: &[u8]) -> Result<Answer, Error> {
    let line = setup.account.line(&setup.site).unwrap();
    let credential = setup.account.credential(&setup.site).unwrap();
    let who = Who::Person(&credential);
    ask_console(&line, setup.platform.as_ref(), who, peer, PATH, body)
}

#[test]
fn a_person_reaches_the_console() {
    let setup = Setup::new();
    let far = console(&setup.mock, "identityUser", usual());
    let mut peer = Memory::new(&setup, good);
    // Larger than one message on the channel.
    let body = vec![b' '; 40_000];
    let answer = ask(&setup, &mut peer, &body).unwrap();
    let data = read_answer("console", answer.status, &answer.body).unwrap();
    assert_eq!(data, json!({"got": 40_000}));
    assert_eq!(
        peer.said,
        ["answer-sdp", "candidate:9 1 udp 1 10.0.0.1 1 typ host"]
    );
    assert!(peer.closed);
    let offer = far.join().unwrap();
    assert_eq!(offer["offer"], "offer-sdp");
    // Our own name, not the vendor's `ucore-windows`.
    assert_eq!(
        (&offer["client"], &offer["os"]),
        (&json!("unifi-remote-linux"), &json!("linux"))
    );
    assert!(
        offer["token"]
            .as_str()
            .unwrap()
            .starts_with("cloudsession-")
    );
}

#[test]
fn a_guest_reaches_it_with_the_invitation_alone() {
    let setup = Setup::new();
    let token = setup.mock.world(|world| {
        world.console_link(|_| {});
        world.invites[0].token.clone()
    });
    let far = console(&setup.mock, "guest", usual());
    let mut peer = Memory::new(&setup, good);
    let line = Line::new(setup.platform.clone(), Cancel::default()).unwrap();
    let secret = Secret::new(token.as_str());
    let who = Who::Guest(&secret);
    let answer = ask_console(&line, setup.platform.as_ref(), who, &mut peer, PATH, b"{}");
    assert_eq!(answer.unwrap().status, 200);
    assert_eq!(far.join().unwrap()["token"], token);

    let expired = Secret::new("no-such-token");
    let who = Who::Guest(&expired);
    let answer = ask_console(&line, setup.platform.as_ref(), who, &mut peer, PATH, b"{}");
    assert_eq!(answer, Err(Error::InvitationExpired));
}

#[test]
fn a_console_that_refuses_is_offline_or_never_comes() {
    for (reply, error) in [
        (
            json!({"event": "error", "code": "MAX_CONNECTIONS_REACHED"}),
            Error::TooManyConnections,
        ),
        (
            json!({"payload": {"message": "Device offline"}}),
            Error::ConsoleOffline,
        ),
    ] {
        let setup = Setup::new();
        let far = console(&setup.mock, "identityUser", vec![reply]);
        let mut peer = Memory::new(&setup, good);
        assert_eq!(ask(&setup, &mut peer, b"{}"), Err(error));
        assert!(peer.closed && peer.arrived.is_empty());
        far.join().unwrap();
    }
    let setup = Setup::new();
    let mut peer = Memory::new(&setup, good);
    peer.opens = false;
    let start = setup.mock.clock().uptime();
    assert_eq!(ask(&setup, &mut peer, b"{}"), Err(Error::Timeout));
    let took = setup.mock.clock().uptime() - start;
    assert!((20..=30).contains(&took.as_secs()), "{took:?}");
    assert!(peer.arrived.is_empty());
}

#[test]
fn an_answer_that_is_not_for_us_is_refused() {
    let wrong: [Console; 3] = [
        |_, _| [block(1, br#"{"id":"other"}"#), block(2, b"{}")].concat(),
        |_, _| block(2, b"{}"),
        |_, _| block(7, b"{}"),
    ];
    for answer in wrong {
        let setup = Setup::new();
        let far = console(&setup.mock, "identityUser", usual());
        let mut peer = Memory::new(&setup, answer);
        assert!(matches!(
            ask(&setup, &mut peer, b"{}"),
            Err(Error::Answer(_))
        ));
        far.join().unwrap();
    }
}

#[test]
fn only_the_vendors_name_being_allowed_is_told_as_that() {
    let setup = Setup::new();
    setup
        .mock
        .world(|world| world.cloud.only_vendor_topics = true);
    let mut peer = Memory::new(&setup, good);
    assert_eq!(ask(&setup, &mut peer, b"{}"), Err(Error::AppRefused));
    assert!(peer.arrived.is_empty() && peer.said.is_empty());
}
