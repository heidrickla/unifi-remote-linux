//! Screen sharing: a scripted viewer on one side, and a scripted desktop session on the other.

use super::Setup;
use crate::{
    sharing::{Order, Said},
    wire::Lines,
};
use account::Owner;
use mock_console::Viewer;
use serde_json::{Value, json};
use share::{FromWindow, Media, Notice, QuestionId, Reply, Silence, ToWindow};
use std::{
    os::unix::net::UnixStream,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: Duration = Duration::from_secs(20);

struct Desk(Lines);

impl Desk {
    /// Attaches and says that it can show the screen, or why not.
    fn new(setup: &Setup, problem: Option<&str>) -> Self {
        let stream = UnixStream::connect(setup.socket()).unwrap();
        let mut lines = Lines::from_the_service(stream);
        let answer = lines.ask(&json!({"command": "attach", "role": "screen"}));
        assert_eq!(answer.unwrap()["ok"], true);
        lines.limit(Some(LIMIT)).unwrap();
        let mut desk = Self(lines);
        assert!(matches!(desk.next(), Order::Check));
        desk.say(Said::Able(problem.map(Into::into)));
        desk
    }

    fn say(&self, said: Said) {
        self.0.write(&said).unwrap();
    }

    fn next(&mut self) -> Order {
        let line = self.0.read().unwrap().expect("an order");
        serde_json::from_str(&line).unwrap()
    }

    fn asked(&mut self) -> (QuestionId, Silence) {
        match self.next() {
            Order::Window(ToWindow::Ask { id, silence, .. }) => (id, silence),
            other => panic!("{other:?} instead of a question"),
        }
    }

    fn answer(&mut self, reply: Reply) {
        let (id, _) = self.asked();
        self.say(Said::Window(FromWindow::Shown(id)));
        self.say(Said::Window(FromWindow::Answer(id, reply)));
        assert!(matches!(self.next(), Order::Window(ToWindow::Withdraw(_))));
    }

    /// The connection to the viewer stands.
    fn connect(&mut self, viewer: &mut Viewer) {
        assert!(matches!(self.next(), Order::Start));
        self.say(Said::Media(Media::Started {
            what: "Screen".into(),
            control: true,
        }));
        let told = self.next();
        assert!(
            matches!(&told, Order::Window(ToWindow::Tell(Notice::Shared { .. }))),
            "{told:?}"
        );
        let Order::Offer(servers) = self.next() else {
            panic!("no offer was asked for");
        };
        assert!(!servers.is_empty() && servers[0].credential.is_some());
        self.say(Said::Media(Media::Offer("offer".into())));
        hears(viewer, "webrtcOffer");
        viewer.send(&json!({"type": "webrtcAnswer", "sdp": "answer"}));
        assert!(matches!(self.next(), Order::Answer(sdp) if sdp == "answer"));
        self.say(Said::Media(Media::Connected));
        hears(viewer, "sessionStart");
    }
}

fn hears(viewer: &mut Viewer, kind: &str) -> Value {
    let message = viewer.next(LIMIT).expect(kind);
    assert_eq!(message["type"], kind, "{message}");
    message
}

fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < end, "{what} never came");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ask(setup: &Setup, number: u32) -> Viewer {
    let viewer = setup
        .mock
        .viewer(&format!("peer-{number}"), &format!("request-{number}"));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let now = time_text(now.as_secs());
    viewer.send(
        &json!({"type": "sessionRequest", "userName": "Ann", "reason": "help",
        "durationMinutes": 5, "requestedAt": now}),
    );
    viewer
}

fn time_text(seconds: u64) -> String {
    let out = std::process::Command::new("date")
        .args(["-u", "-d", &format!("@{seconds}"), "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn sharing(setup: &Setup) -> Value {
    setup.account(false)["screenSharing"].clone()
}

fn offered(setup: &Setup) -> Vec<String> {
    setup
        .mock
        .world(|world| world.only_issued().capabilities.clone())
}

/// Signed in, with the site's connection up.
fn ready(name: &str) -> (Setup, String) {
    let setup = Setup::new(name);
    // Only an organization with a console has a place in the cloud.
    setup.mock.world(mock_console::cloud::with_console);
    setup.unlock();
    let site = setup.sign_in(false);
    until("the cloud", || !setup.mock.broker().clients().is_empty());
    (setup, site)
}

fn on(setup: &Setup) {
    setup.have(json!({"command": "screenSharing", "on": true}));
}

fn until_able(setup: &Setup) {
    until("an able desk", || sharing(setup)["problem"].is_null());
}

#[test]
fn nobody_is_answered_until_the_person_turns_it_on() {
    let (setup, _) = ready("share-off");
    let expected = json!({"on": false, "silence": "allow", "silenceFixed": false});
    assert_eq!(sharing(&setup), expected);
    assert_eq!(setup.account(true)["screenSharing"], Value::Null);
    // The computer's own account, which root has, is nobody's.
    let core = &setup.core;
    let set = core.sharing.set(core, Owner::Machine, Some(true), None);
    assert_eq!(set.unwrap_err().code, "notOffered");
    let refused = setup.ask(json!({"command": "screenSharingStop"}));
    assert_eq!(refused["error"], "notShared");
    let mut early = ask(&setup, 1);
    assert_eq!(early.next(Duration::from_millis(500)), None);

    on(&setup);
    let status = sharing(&setup);
    assert!(
        status["problem"]
            .as_str()
            .unwrap()
            .contains("Nobody is signed in"),
        "{status}"
    );
    let mut second = ask(&setup, 2);
    let refused = hears(&mut second, "sessionResponse");
    assert_eq!(
        (&refused["accepted"], &refused["reason"]),
        (&json!(false), &json!("error"))
    );
    assert_eq!(setup.account(false)["screenSharing"]["on"], true);
}

#[test]
fn the_site_is_told_only_what_works_here() {
    let (mut setup, _) = ready("share-able");
    on(&setup);
    let desk = Desk::new(&setup, Some("Install the package."));
    until("the reason", || {
        sharing(&setup)["problem"] == "Install the package."
    });
    assert!(offered(&setup).is_empty());
    // At once, and not after a question that nobody could have seen.
    let mut viewer = ask(&setup, 1);
    let refused = viewer.next(Duration::from_secs(5)).expect("a refusal");
    assert_eq!(refused["reason"], "error");
    drop(desk);
    let desk = Desk::new(&setup, None);
    until("the offer", || offered(&setup) == ["screenshare"]);
    drop(desk);
    until("the reason", || sharing(&setup)["problem"].is_string());
    setup.have(json!({"command": "screenSharing", "on": false}));
    // A hub is told at most every four hours, or after a start.
    setup.restart();
    setup.unlock();
    until("no offer", || offered(&setup).is_empty());
}

#[test]
fn a_person_allows_a_viewer_and_stops_it() {
    let (setup, _) = ready("share-allow");
    on(&setup);
    setup.have(json!({"command": "screenSharing", "silence": "refuse"}));
    let mut desk = Desk::new(&setup, None);
    until_able(&setup);
    let mut viewer = ask(&setup, 1);
    desk.answer(Reply::Allow);
    assert_eq!(hears(&mut viewer, "sessionResponse")["accepted"], true);
    desk.connect(&mut viewer);
    let session = &sharing(&setup)["session"];
    assert_eq!(
        (
            &session["asker"],
            &session["control"],
            &session["allowedBy"]
        ),
        (&json!("Ann"), &json!(false), &json!("person"))
    );
    let mut other = ask(&setup, 2);
    assert_eq!(hears(&mut other, "sessionResponse")["reason"], "busy");
    let refused = setup.ask(json!({"command": "screenSharingControl", "on": false}));
    assert_eq!(refused["error"], "notShared");
    setup.have(json!({"command": "screenSharingStop"}));
    assert_eq!(hears(&mut viewer, "sessionEnd")["reason"], "user_stopped");
    until("the end", || sharing(&setup)["session"].is_null());
}

#[test]
fn a_question_keeps_the_choice_about_silence_and_a_refusal_wins() {
    let (setup, _) = ready("share-refuse");
    on(&setup);
    let mut desk = Desk::new(&setup, None);
    until_able(&setup);
    let mut viewer = ask(&setup, 1);
    let (id, silence) = desk.asked();
    assert_eq!(silence, Silence::Allows);
    desk.say(Said::Window(FromWindow::Answer(id, Reply::Refuse)));
    assert_eq!(hears(&mut viewer, "sessionResponse")["reason"], "declined");
    assert!(matches!(desk.next(), Order::Window(ToWindow::Withdraw(_))));

    setup.have(json!({"command": "screenSharing", "silence": "refuse"}));
    let mut viewer = ask(&setup, 2);
    let (id, silence) = desk.asked();
    assert_eq!(silence, Silence::Refuses);
    // Its window was killed: nobody can have been silent at it.
    desk.say(Said::Window(FromWindow::Shown(id)));
    desk.say(Said::Window(FromWindow::Answer(id, Reply::Gone)));
    assert_eq!(hears(&mut viewer, "sessionResponse")["reason"], "error");
}

#[test]
fn a_session_does_not_outlive_the_desktop_or_the_sign_in() {
    let (setup, site) = ready("share-ends");
    on(&setup);
    let mut desk = Desk::new(&setup, None);
    until_able(&setup);
    let mut viewer = ask(&setup, 1);
    desk.answer(Reply::Allow);
    hears(&mut viewer, "sessionResponse");
    desk.connect(&mut viewer);
    drop(desk);
    assert_eq!(hears(&mut viewer, "sessionEnd")["reason"], "error");

    let mut desk = Desk::new(&setup, None);
    until_able(&setup);
    let mut viewer = ask(&setup, 2);
    desk.answer(Reply::Allow);
    hears(&mut viewer, "sessionResponse");
    desk.connect(&mut viewer);
    setup.have(json!({"command": "logout", "site": site}));
    assert_eq!(
        hears(&mut viewer, "sessionEnd")["reason"],
        "credential_removed"
    );
}

#[test]
fn turning_it_off_ends_the_session() {
    let (setup, _) = ready("share-turned-off");
    on(&setup);
    let mut desk = Desk::new(&setup, None);
    until_able(&setup);
    let mut viewer = ask(&setup, 1);
    desk.answer(Reply::Allow);
    hears(&mut viewer, "sessionResponse");
    desk.connect(&mut viewer);
    setup.have(json!({"command": "screenSharing", "on": false}));
    assert_eq!(hears(&mut viewer, "sessionEnd")["reason"], "user_stopped");
    let mut late = ask(&setup, 2);
    assert_eq!(late.next(Duration::from_millis(500)), None);
}
