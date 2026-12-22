//! The whole way: a scripted viewer, the invented broker, the site's connection and a session.

use crate::{
    cloud_common::{Setup, is, until},
    common::{Computer, SITE, START_MS, seconds, wire},
};
use cloud::{Address, Event, SiteLink};
use mock_console::Viewer;
use serde_json::{Value, json};
use share::{Action, End, Media, Record, Reply};
use std::time::{Duration, Instant};

struct Whole {
    setup: Setup,
    link: SiteLink,
    computer: Computer,
    viewer: Viewer,
    done: Vec<Action>,
}

impl Whole {
    fn new() -> Self {
        let setup = Setup::new();
        let mut link = setup.link();
        until(&mut link, is(Event::Up));
        let mut computer = Computer::new();
        let device = setup.account.device_id(&setup.site).unwrap();
        assert_eq!(setup.site.0, SITE);
        computer.share.set_site(SITE, "Acme Test", &device);
        let viewer = setup.mock.viewer("peer-7", "request-7");
        Self {
            setup,
            link,
            computer,
            viewer,
            done: Vec::new(),
        }
    }

    /// What the service does each time around.
    fn step(&mut self) {
        for event in self.link.poll(Duration::from_millis(10)) {
            let share = &mut self.computer.share;
            match event {
                Event::Up => share.signal(SITE, true),
                Event::Down => share.signal(SITE, false),
                Event::Stopped(_) => share.remove_site(SITE),
                Event::Message { from, payload } => {
                    share.receive(SITE, &from.peer, &from.request, &payload);
                }
            }
        }
        self.computer.share.run_due();
        for action in self.computer.take() {
            match action {
                Action::Send { to, message } => {
                    let to = Address {
                        peer: to.peer,
                        request: to.request,
                    };
                    self.link.publish(&to, message.as_bytes());
                }
                other => self.done.push(other),
            }
        }
    }

    fn hears(&mut self, kind: &str) -> Value {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            self.step();
            if let Some(message) = self.viewer.next(Duration::ZERO) {
                assert_eq!(message["type"], kind, "{message}");
                return message;
            }
            assert!(Instant::now() < end, "no {kind}");
        }
    }

    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < end);
            self.step();
        }
    }

    fn pass(&mut self, time: Duration) {
        self.setup.pass(time);
        self.computer.jump(time);
    }
}

#[test]
fn a_viewer_sees_the_screen_through_renewed_and_lost_credentials() {
    let mut all = Whole::new();
    let device = all.setup.account.device_id(&all.setup.site).unwrap();
    all.viewer
        .send(&json!({"type": "presencePing", "targetDeviceId": device}));
    assert_eq!(all.hears("presencePong")["deviceId"], json!(device));
    all.viewer.send(
        &json!({"type": "sessionRequest", "userName": "Ann", "reason": "help",
        "durationMinutes": 600, "requestedAt": wire(START_MS), "targetDeviceId": device}),
    );
    all.until(|all| all.computer.questions() == 1);
    all.computer.share.shown(all.computer.question());
    all.computer
        .share
        .answer(all.computer.question(), Reply::Allow);
    assert_eq!(all.hears("sessionResponse")["accepted"], json!(true));
    all.computer.share.media(Media::Started {
        what: "Screen".into(),
        control: true,
    });
    all.computer.share.media(Media::Offer("offer".into()));
    assert_eq!(all.hears("webrtcOffer")["sdp"], json!("offer"));
    all.viewer
        .send(&json!({"type": "webrtcAnswer", "sdp": "answer"}));
    all.until(|all| all.done.contains(&Action::Answer("answer".into())));
    all.computer.share.media(Media::Connected);
    all.hears("sessionStart");

    // New keys take over in the middle of the session, and nobody notices.
    let before = all.setup.mock.broker().clients();
    all.pass(seconds(51 * 60));
    all.until(|all| {
        let now = all.setup.mock.broker().clients();
        now.len() == 1 && now != before
    });
    all.viewer
        .send(&json!({"type": "sessionExtend", "durationMinutes": 900}));
    assert_eq!(all.hears("sessionResponse")["reason"], json!("declined"));

    // Keys that cannot be renewed run out: the session has 30 s from then.
    let gone = mock_console::Fault::Code(503, "x".into());
    all.setup.mock.fail("/ids/remote-credentials", 1000, gone);
    all.pass(seconds(61 * 60));
    all.until(|all| !all.link.is_up());
    all.step();
    let ended = |all: &Whole| {
        let mut done = all.done.iter();
        done.any(|action| {
            matches!(
                action,
                Action::Record(Record::Session {
                    why: End::TransportDisconnected,
                    ..
                })
            )
        })
    };
    all.pass(seconds(29));
    all.step();
    assert!(!ended(&all));
    all.pass(seconds(1));
    all.step();
    assert!(ended(&all) && all.done.contains(&Action::Stop));
}

#[test]
fn signing_out_ends_the_session() {
    let mut all = Whole::new();
    all.viewer.send(
        &json!({"type": "sessionRequest", "userName": "Ann", "reason": "help",
        "durationMinutes": 5, "requestedAt": wire(START_MS)}),
    );
    all.until(|all| all.computer.questions() == 1);
    all.computer.share.shown(all.computer.question());
    // Nobody is there.
    all.pass(seconds(30));
    assert_eq!(all.hears("sessionResponse")["accepted"], json!(true));
    all.setup.account.sign_out(&all.setup.site).unwrap();
    all.until(|all| all.done.contains(&Action::Stop));
}
