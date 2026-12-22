//! A session from the request to its record.

use crate::common::{Computer, DEVICE, SITE, START_MS, ms, seconds, wire};
use proptest::prelude::*;
use serde_json::{Value, json};
use share::{Able, Action, Candidate, End, Media, Notice, Record, Reply};

fn message(action: &Action) -> Value {
    match action {
        Action::Send { message, .. } => serde_json::from_str(message).unwrap(),
        other => panic!("{other:?}"),
    }
}

fn why(computer: &mut Computer) -> End {
    let records = computer.records();
    let mut ends = records.iter().filter_map(|record| match record {
        Record::Session { why, .. } => Some(*why),
        _ => None,
    });
    let why = ends.next().expect("a record");
    assert_eq!(ends.next(), None);
    why
}

#[test]
fn a_ping_is_answered_for_this_device_only() {
    let mut computer = Computer::new();
    computer.viewer(&json!({"type": "presencePing"}));
    computer.viewer(&json!({"type": "presencePing", "targetDeviceId": DEVICE}));
    let answers = computer.take();
    assert_eq!(answers.len(), 2);
    assert_eq!(
        message(&answers[0]),
        json!({"type": "presencePong", "deviceId": DEVICE})
    );
    for device in [json!("dev-2"), json!(""), json!(5)] {
        computer.viewer(&json!({"type": "presencePing", "targetDeviceId": device}));
        let mut request = computer.request();
        request["targetDeviceId"] = device;
        computer.viewer(&request);
    }
    let request = computer.request().to_string();
    computer
        .share
        .receive("other-site", "peer", "request", request.as_bytes());
    assert_eq!(computer.take(), []);
    assert_eq!(computer.questions(), 0);
    // One that names no device is taken, as the specification wants.
    let mut request = computer.request();
    request.as_object_mut().unwrap().remove("targetDeviceId");
    computer.viewer(&request);
    assert_eq!(computer.questions(), 1);
}

#[test]
fn what_cannot_be_asked_now_is_refused_with_the_reason() {
    let mut computer = Computer::new();
    let request = computer.request();
    computer.viewer(&request);
    // The same again gets no answer, another one does.
    computer.viewer(&request);
    assert_eq!(computer.sent(), [""; 0]);
    computer.from("other", "request", &request);
    assert_eq!(computer.sent(), ["sessionResponse no busy"]);
    assert_eq!(computer.questions(), 1);

    let mut computer = Computer::new();
    computer
        .share
        .set_able(Able::No("Install the portal.".into()));
    for id in ["1", "2"] {
        computer.from("peer", id, &request);
        assert_eq!(computer.sent(), ["sessionResponse no error"]);
    }
    let told = computer.person.0.lock().unwrap().told.clone();
    assert_eq!(told, [Notice::CannotShare("Install the portal.".into())]);
    computer.share.set_able(Able::Busy);
    computer.from("peer", "3", &request);
    assert_eq!(computer.sent(), ["sessionResponse no busy"]);

    let mut computer = Computer::new();
    computer.pass(ms(120_001));
    computer.from("peer", "old", &request);
    assert_eq!(computer.sent(), ["sessionResponse no expired"]);
    let mut fresh = request.clone();
    fresh["requestedAt"] = json!(wire(START_MS + 1));
    computer.from("peer", "fresh", &fresh);
    assert_eq!(computer.questions(), 1);
}

#[test]
fn a_session_runs_from_offer_to_record() {
    let mut computer = Computer::new();
    computer.asked();
    computer.reply(Reply::Allow);
    // The viewer runs ahead: nothing of this counts yet.
    computer.viewer(&json!({"type": "webrtcAnswer", "sdp": "early"}));
    computer.viewer(&json!({"type": "webrtcIceCandidate", "candidate": "candidate:0"}));
    computer.take();
    computer.pass(seconds(100));
    computer.media(Media::Started {
        what: "Screen 1".into(),
        control: false,
    });
    assert_eq!(computer.take(), [Action::Offer]);
    // Candidates wait for the offer.
    let own = Candidate {
        candidate: "candidate:1".into(),
        mid: Some("0".into()),
        line: Some(0),
    };
    computer.media(Media::Candidate(own.clone()));
    computer.viewer(&json!({"type": "webrtcAnswer", "sdp": "early"}));
    assert_eq!(computer.take(), []);
    computer.media(Media::Offer("sdp".into()));
    let sent: Vec<_> = computer.take().iter().map(message).collect();
    // The time runs from when something was picked.
    let ends = wire(START_MS + 100_000 + 30 * 60_000);
    assert_eq!(
        sent,
        [
            json!({"type": "webrtcOffer", "sdp": "sdp", "expiresAt": ends}),
            json!({"type": "webrtcIceCandidate", "candidate": "candidate:1", "sdpMid": "0", "sdpMLineIndex": 0}),
        ]
    );
    // Others cannot answer for the viewer.
    let answer = json!({"type": "webrtcAnswer", "sdp": "answer"});
    computer.from("other", "request", &answer);
    computer.from("peer", "other", &answer);
    assert_eq!(computer.take(), []);
    computer.viewer(&answer);
    computer.viewer(&answer);
    computer.viewer(&json!({"type": "webrtcIceCandidate", "candidate": "candidate:9"}));
    let theirs = Candidate {
        candidate: "candidate:9".into(),
        mid: None,
        line: None,
    };
    assert_eq!(
        computer.take(),
        [Action::Answer("answer".into()), Action::Candidate(theirs)]
    );
    computer.media(Media::Connected);
    computer.media(Media::Connected);
    let sent: Vec<_> = computer.take().iter().map(message).collect();
    assert_eq!(
        sent,
        [json!({"type": "sessionStart", "origin": "endpoint",
        "startedAt": wire(START_MS + 100_000), "endpointUser": "pat", "endpointHost": "desk"})]
    );
    computer.from("other", "request", &json!({"type": "sessionEnd"}));
    computer.pass(seconds(30 * 60 - 1));
    assert_eq!(computer.take(), []);
    computer.pass(seconds(1));
    assert_eq!(computer.sent(), ["sessionEnd duration_expired"]);
    let actions = computer.take();
    let [Action::Stop, Action::Record(record)] = &actions[..] else {
        panic!("{actions:?}");
    };
    assert_eq!(
        serde_json::to_value(record).unwrap(),
        json!({
            "record": "session",
            "viewer": {"site": SITE, "peer": "peer", "request": "request"},
            "name": "Ann", "role": "Admin", "reason": "help", "allowed_by": "person",
            "what": "Screen 1", "started": wire(START_MS + 100_000), "ended": ends,
            "why": "duration_expired", "dropped_input": 0,
        })
    );
}

#[test]
fn a_connection_that_fails_is_tried_again_twice() {
    let mut computer = Computer::new();
    computer.asked();
    computer.reply(Reply::Allow);
    computer.media(Media::Started {
        what: "x".into(),
        control: true,
    });
    for tries in 0..3 {
        assert!(computer.take().contains(&Action::Offer), "{tries}");
        computer.media(Media::Offer("sdp".into()));
        computer.viewer(&json!({"type": "webrtcAnswer", "sdp": "answer"}));
        assert!(computer.take().contains(&Action::Answer("answer".into())));
        computer.media(Media::Failed);
    }
    assert_eq!(computer.sent(), ["sessionEnd error"]);
    assert_eq!(why(&mut computer), End::TransportDisconnected);

    // No answer within 30 s.
    let mut computer = Computer::new();
    computer.asked();
    computer.reply(Reply::Allow);
    computer.media(Media::Started {
        what: "x".into(),
        control: true,
    });
    computer.media(Media::Offer("sdp".into()));
    computer.pass(ms(29_999));
    assert_eq!(computer.records(), []);
    computer.pass(ms(1));
    assert_eq!(why(&mut computer), End::Timeout);
}

#[test]
fn a_lost_connection_has_three_seconds() {
    let mut computer = Computer::watched();
    computer.media(Media::Disconnected);
    computer.pass(ms(2_999));
    computer.media(Media::Connected);
    computer.pass(seconds(60));
    assert_eq!(computer.take(), []);
    computer.media(Media::Failed);
    computer.pass(seconds(3));
    assert_eq!(computer.sent(), ["sessionEnd error"]);
    assert_eq!(why(&mut computer), End::TransportDisconnected);
    // The viewer says that it was the one, but only the same one and only soon.
    computer.from(
        "other",
        "request",
        &json!({"type": "sessionEnd", "reason": "viewer_stopped"}),
    );
    assert_eq!(computer.records(), []);
    computer.pass(seconds(3));
    computer.viewer(&json!({"type": "sessionEnd", "reason": "viewer_stopped"}));
    computer.viewer(&json!({"type": "sessionEnd", "reason": "viewer_stopped"}));
    let records = computer.records();
    assert!(matches!(
        &records[..],
        [Record::Correction {
            why: End::ViewerStopped,
            ..
        }]
    ));
}

#[test]
fn without_the_broker_a_session_lasts_thirty_seconds() {
    let mut computer = Computer::new();
    computer.asked();
    computer.reply(Reply::Allow);
    computer.media(Media::Started {
        what: "x".into(),
        control: true,
    });
    computer.media(Media::Offer("sdp".into()));
    computer.viewer(&json!({"type": "webrtcAnswer", "sdp": "answer"}));
    computer.take();
    computer.share.signal("other-site", false);
    computer.share.signal(SITE, false);
    computer.media(Media::Connected);
    computer.pass(ms(29_999));
    assert_eq!(computer.sent(), [""; 0]);
    // What could not be said is said when the broker is back.
    computer.share.signal(SITE, true);
    assert_eq!(computer.sent(), ["sessionStart"]);
    computer.pass(seconds(60));
    computer.share.signal(SITE, false);
    computer.pass(seconds(30));
    assert_eq!(why(&mut computer), End::TransportDisconnected);
}

#[test]
fn everyone_can_end_it() {
    let mut computer = Computer::watched();
    computer.share.stop();
    assert_eq!(computer.sent(), ["sessionEnd user_stopped"]);
    assert_eq!(why(&mut computer), End::UserStopped);

    for kind in ["sessionEnd", "sessionRequestCancel"] {
        let mut computer = Computer::watched();
        computer.say(kind);
        assert_eq!(computer.sent(), [""; 0]);
        assert_eq!(why(&mut computer), End::ViewerStopped);
    }

    let mut computer = Computer::watched();
    computer.share.remove_site(SITE);
    assert_eq!(computer.sent(), ["sessionEnd credential_removed"]);
    assert_eq!(why(&mut computer), End::CredentialRemoved);
    computer.take();
    let request = computer.request();
    computer.from("peer", "next", &request);
    assert_eq!(computer.take(), []);

    // The person signs out while the question is open.
    let mut computer = Computer::new();
    computer.asked();
    computer.share.remove_site(SITE);
    assert_eq!(computer.sent(), ["sessionResponse no error"]);

    let mut computer = Computer::watched();
    computer.media(Media::Unavailable);
    assert_eq!(computer.sent(), ["sessionEnd error"]);
    assert_eq!(why(&mut computer), End::CaptureUnavailable);

    // The desktop's picker is the second yes, and closing it is a no.
    let mut computer = Computer::new();
    computer.asked();
    computer.reply(Reply::Allow);
    computer.media(Media::Canceled);
    assert_eq!(
        computer.sent(),
        ["sessionResponse yes", "sessionEnd user_stopped"]
    );
    computer.from("peer", "next", &request);
    assert_eq!(computer.sent(), ["sessionResponse no busy"]);

    // Stop while the question is open refuses it.
    let mut computer = Computer::new();
    computer.asked();
    computer.share.stop();
    assert_eq!(computer.sent(), ["sessionResponse no declined"]);
    assert_eq!(computer.records(), []);
}

#[test]
fn an_extension_is_asked_for() {
    let extend = |minutes: u32| json!({"type": "sessionExtend", "durationMinutes": minutes});
    let mut computer = Computer::watched();
    computer.viewer(&extend(10));
    computer.show();
    computer.viewer(&extend(1000));
    assert_eq!(
        computer.questions(),
        2,
        "a second one while the first is open is ignored"
    );
    computer.reply(Reply::Allow);
    let actions = computer.take();
    assert_eq!(
        message(&actions[0]),
        json!({"type": "sessionResponse", "accepted": true,
        "expiresAt": wire(START_MS + 40 * 60_000)})
    );
    computer.viewer(&extend(10));
    computer.show();
    computer.reply(Reply::Refuse);
    assert_eq!(computer.sent(), ["sessionResponse no declined"]);
    computer.viewer(&extend(10));
    computer.say("sessionExtendCancel");
    // Never beyond a day from the start, and nobody is asked about it.
    computer.viewer(&extend(1440));
    assert_eq!(computer.sent(), ["sessionResponse no declined"]);
    assert_eq!(computer.questions(), 4);
    computer.pass(seconds(40 * 60 - 1));
    assert_eq!(computer.take(), []);
    // A question that is open does not keep the session alive.
    computer.viewer(&extend(10));
    computer.show();
    computer.pass(seconds(1));
    assert_eq!(why(&mut computer), End::DurationExpired);
    computer.reply(Reply::Allow);
    assert_eq!(computer.share.next_due(), None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]
    #[test]
    fn no_message_breaks_the_parsers(bytes in proptest::collection::vec(any::<u8>(), 0..200),
        text in r#"\{"type":"(sessionRequest|webrtcAnswer|mouseMove|wheel|keyDown)"(,"(x|y|sdp|code|requestedAt|durationMinutes)":(-?[0-9]{1,3}(\.5|e9|e999)?|"\PC{0,20}"|null|\[\])){0,4}\}"#) {
        share::fuzz(&bytes);
        share::fuzz(text.as_bytes());
        let mut computer = Computer::watched();
        computer.share.receive(SITE, "peer", "request", text.as_bytes());
        computer.share.media(Media::Input(text.into_bytes()));
        prop_assert!(!computer.gave_anything());
    }
}
