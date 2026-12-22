//! Nothing is shared and nobody gets control without a yes: the person's, or a countdown that ran
//! to its end in sight of whoever may have been there.

use crate::common::{Computer, START_MS, allowed_by, ms, seconds, wire};
use proptest::prelude::*;
use serde_json::{Value, json};
use share::{Able, Action, By, Media, Notice, Question, Reply, Silence};

#[test]
fn the_person_allows_and_refuses() {
    let mut computer = Computer::new();
    computer.asked();
    assert!(!computer.gave_anything());
    let seen = computer.person.0.lock().unwrap().asked[0].1.clone();
    let Question::View {
        asker,
        reason,
        minutes,
    } = seen
    else {
        panic!("{seen:?}");
    };
    assert_eq!(
        (
            asker.name.as_str(),
            asker.role.as_str(),
            asker.site.as_str()
        ),
        ("Ann", "Admin", "Acme Test")
    );
    assert_eq!((reason.as_str(), minutes), ("help", 30));
    computer.reply(Reply::Allow);
    assert!(computer.actions.contains(&Action::Start { by: By::Person }));
    assert_eq!(computer.sent(), ["sessionResponse yes"]);

    let mut computer = Computer::new();
    computer.asked();
    computer.reply(Reply::Refuse);
    assert_eq!(computer.sent(), ["sessionResponse no declined"]);
    computer.pass(seconds(59));
    let request = computer.request();
    computer.from("peer", "again", &request);
    assert_eq!(
        computer.sent(),
        ["sessionResponse no busy"],
        "within a minute"
    );
    computer.pass(seconds(1));
    computer.from("peer", "later", &request);
    assert_eq!(computer.questions(), 2);
    assert!(!computer.gave_anything());
}

#[test]
fn silence_allows_after_thirty_seconds_in_sight() {
    let mut computer = Computer::new();
    computer.asked();
    computer.pass(ms(29_999));
    assert!(!computer.gave_anything());
    assert_eq!(computer.sent(), [""; 0]);
    computer.pass(ms(1));
    assert_eq!(computer.sent(), ["sessionResponse yes"]);
    assert_eq!(computer.take(), [Action::Start { by: By::Countdown }]);
    // The question goes, the indicator comes, and the record knows who it was.
    assert_eq!(computer.person.0.lock().unwrap().withdrawn.len(), 1);
    computer.connect();
    let told = computer.person.0.lock().unwrap().told.clone();
    assert!(
        matches!(
            &told[..],
            [Notice::Shared {
                by: By::Countdown,
                ..
            }]
        ),
        "{told:?}"
    );
    computer.share.stop();
    assert_eq!(allowed_by(&computer.records()), Some(By::Countdown));
}

#[test]
fn a_refusal_wins_at_the_last_moment_and_just_after_it() {
    // The time is over, but nobody has looked at the clock yet.
    let mut computer = Computer::new();
    computer.asked();
    computer.jump(ms(30_050));
    computer.reply(Reply::Refuse);
    assert_eq!(computer.sent(), ["sessionResponse no declined"]);
    assert!(!computer.gave_anything());

    // The countdown was faster by a moment: what it began ends at once.
    let mut computer = Computer::new();
    computer.asked();
    computer.pass(seconds(30));
    assert_eq!(computer.sent(), ["sessionResponse yes"]);
    computer.reply(Reply::Refuse);
    assert_eq!(computer.sent(), ["sessionEnd user_stopped"]);
    assert_eq!(computer.share.next_due(), None);
    let request = computer.request();
    computer.from("peer", "again", &request);
    assert_eq!(computer.sent(), ["sessionResponse no busy"]);

    // More time is taken back in the same way: the 30 minutes stay 30.
    let mut computer = Computer::watched();
    computer.viewer(&json!({"type": "sessionExtend", "durationMinutes": 60}));
    computer.show();
    computer.pass(seconds(30));
    assert_eq!(computer.sent(), ["sessionResponse yes"]);
    computer.reply(Reply::Refuse);
    computer.reply(Reply::Refuse);
    computer.pass(seconds(29 * 60 + 29));
    assert_eq!(computer.sent(), [""; 0]);
    computer.pass(seconds(1));
    assert_eq!(computer.sent(), ["sessionEnd duration_expired"]);
}

#[test]
fn a_question_that_was_never_in_sight_is_not_silence() {
    // There is nowhere to show it.
    let mut computer = Computer::new();
    computer.person.0.lock().unwrap().nowhere = true;
    let request = computer.request();
    computer.viewer(&request);
    assert_eq!(computer.sent(), ["sessionResponse no error"]);

    // The window was started and never came.
    let mut computer = Computer::new();
    let request = computer.request();
    computer.viewer(&request);
    computer.pass(seconds(60));
    assert_eq!(computer.sent(), ["sessionResponse no error"]);
    assert!(!computer.gave_anything());

    // It came and went away, by itself or with the whole desktop.
    for act in [
        (|c: &mut Computer| c.reply(Reply::Gone)) as fn(&mut Computer),
        |c| c.share.set_able(Able::No("no desktop".into())),
    ] {
        let mut computer = Computer::new();
        computer.asked();
        computer.pass(seconds(29));
        act(&mut computer);
        computer.pass(seconds(60));
        assert_eq!(computer.sent(), ["sessionResponse no error"]);
        assert!(!computer.gave_anything());
    }

    // A slow window still gets its whole countdown.
    let mut computer = Computer::new();
    let request = computer.request();
    computer.viewer(&request);
    computer.pass(seconds(4));
    computer.show();
    computer.pass(seconds(29));
    computer.show();
    assert_eq!(computer.sent(), [""; 0]);
    computer.pass(seconds(1));
    assert_eq!(computer.sent(), ["sessionResponse yes"]);
}

#[test]
fn an_old_countdown_allows_nothing_new() {
    let mut computer = Computer::new();
    computer.asked();
    let old = computer.question();
    computer.pass(seconds(20));
    computer.say("sessionRequestCancel");
    computer.pass(seconds(60));
    assert_eq!(computer.sent(), [""; 0]);
    assert!(!computer.gave_anything());

    // Taken back and asked again: the countdown begins again, and an old answer fits nothing.
    let mut request = computer.request();
    request["requestedAt"] = json!(wire(START_MS + 80_000));
    computer.from("peer", "second", &request);
    computer.show();
    computer.pass(seconds(29));
    computer.share.answer(old, Reply::Allow);
    computer.share.shown(old);
    computer.collect();
    assert!(!computer.gave_anything());
    computer.pass(seconds(1));
    assert_eq!(computer.sent(), ["sessionResponse yes"]);
}

#[test]
fn neither_a_clock_that_jumps_nor_sleep_shortens_it() {
    let mut computer = Computer::new();
    computer.asked();
    computer.pass(seconds(10));
    computer.clock.0.lock().unwrap().wall_ms += 3_600_000;
    computer.run();
    computer.clock.0.lock().unwrap().wall_ms -= 9_000_000;
    computer.run();
    computer.sleep(seconds(3600));
    computer.run();
    assert_eq!(computer.share.next_due(), Some(seconds(20)));
    computer.pass(ms(19_999));
    assert!(!computer.gave_anything());
    computer.pass(ms(1));
    assert!(computer.gave_anything());
}

#[test]
fn a_viewer_that_was_lost_meanwhile_is_not_let_in() {
    let mut computer = Computer::new();
    computer.asked();
    computer.pass(seconds(10));
    computer.share.signal(crate::common::SITE, false);
    computer.pass(seconds(20));
    computer.share.signal(crate::common::SITE, true);
    computer.pass(seconds(60));
    assert!(!computer.gave_anything());

    // The same for control and for more time.
    let extend = json!({"type": "sessionExtend", "durationMinutes": 5});
    for (ask, refusal) in [
        (
            json!({"type": "controlRequest"}),
            "controlDenied approval_timeout",
        ),
        (extend, "sessionResponse no timeout"),
    ] {
        let mut computer = Computer::watched();
        computer.viewer(&ask);
        computer.show();
        computer.pass(seconds(10));
        computer.share.signal(crate::common::SITE, false);
        computer.pass(seconds(20));
        computer.share.signal(crate::common::SITE, true);
        assert_eq!(computer.sent(), [refusal]);
        computer.pass(seconds(1));
        computer.input(&json!({"type": "keyDown", "code": "KeyA"}));
        assert!(!computer.gave_anything());
    }
}

#[test]
fn silence_can_mean_no() {
    let refuses = |set: fn(&mut Computer)| {
        let mut computer = Computer::new();
        set(&mut computer);
        computer.asked();
        computer.pass(seconds(15));
        computer
    };
    let mut computer = refuses(|c| c.share.set_silence(Silence::Refuses));
    assert_eq!(
        computer.person.0.lock().unwrap().asked[0].2,
        Silence::Refuses
    );
    computer.pass(seconds(60));
    assert_eq!(computer.sent(), ["sessionResponse no timeout"]);
    assert!(!computer.gave_anything());

    // An answer that comes after the time is no answer.
    let mut computer = refuses(|c| c.share.set_silence(Silence::Refuses));
    computer.jump(seconds(16));
    computer.reply(Reply::Allow);
    assert_eq!(computer.sent(), ["sessionResponse no timeout"]);

    // Whichever way the setting changes while the question is open, the stricter one holds.
    let mut computer = refuses(|_| {});
    computer.share.set_silence(Silence::Refuses);
    computer.pass(seconds(60));
    assert_eq!(computer.sent(), ["sessionResponse no timeout"]);
    let mut computer = refuses(|c| c.share.set_silence(Silence::Refuses));
    computer.share.set_silence(Silence::Allows);
    computer.pass(seconds(60));
    assert_eq!(computer.sent(), ["sessionResponse no timeout"]);
    assert!(!computer.gave_anything());

    // The person can still say yes.
    let mut computer = refuses(|c| c.share.set_silence(Silence::Refuses));
    computer.reply(Reply::Allow);
    assert_eq!(computer.sent(), ["sessionResponse yes"]);
}

#[test]
fn seeing_is_not_controlling() {
    let key = json!({"type": "keyDown", "code": "KeyA"});
    let mut computer = Computer::new();
    computer.asked();
    computer.pass(seconds(30));
    computer.connect();
    computer.take();
    // For as long as it lasts.
    for _ in 0..29 {
        computer.input(&key);
        computer.input(&json!({"type": "mouseMove", "x": 0.5, "y": 0.5}));
        computer.pass(seconds(60));
    }
    assert_eq!(computer.take(), []);

    // Control has a question and a countdown of its own.
    computer.viewer(&json!({"type": "sessionExtend", "durationMinutes": 60}));
    computer.show();
    computer.reply(Reply::Allow);
    computer.say("controlRequest");
    computer.show();
    computer.pass(ms(29_999));
    computer.input(&key);
    assert_eq!(computer.sent(), ["sessionResponse yes"]);
    assert_eq!(computer.take(), []);
    computer.pass(ms(251));
    assert_eq!(computer.sent(), ["controlGranted"]);
    computer.input(&key);
    assert!(matches!(&computer.take()[..], [Action::Input(_)]));
}

#[test]
fn a_locked_screen_gives_only_the_password_page() {
    let mut computer = Computer::new();
    computer.asked();
    computer.pass(seconds(30));
    computer.connect();
    computer.media(Media::Page(true));
    computer.take();
    computer.input(&json!({"type": "keyDown", "code": "KeyA", "key": "a"}));
    let actions = computer.take();
    assert!(
        matches!(&actions[..], [Action::PageInput(_)]),
        "{actions:?}"
    );
    // Once the desktop is back, watching is watching again.
    computer.media(Media::Page(false));
    computer.take();
    computer.input(&json!({"type": "keyUp", "code": "KeyA"}));
    computer.input(&json!({"type": "keyDown", "code": "KeyA"}));
    assert_eq!(computer.take(), []);
}

/// Any message a viewer can think of, and time.
fn anything() -> impl Strategy<Value = Option<Value>> {
    let kinds = proptest::sample::select(vec![
        "presencePing",
        "sessionRequest",
        "sessionRequestCancel",
        "sessionExtendCancel",
        "sessionControlCancel",
        "webrtcAnswer",
        "webrtcIceCandidate",
        "sessionExtend",
        "controlRequest",
        "controlRelease",
        "sessionEnd",
        "sessionResponse",
        "controlGranted",
    ]);
    let message = kinds.prop_map(|kind| {
        Some(
            json!({"type": kind, "userName": "Ann", "reason": "viewer_stopped",
            "durationMinutes": 5, "requestedAt": wire(START_MS), "sdp": "x",
            "candidate": "candidate:1", "accepted": true}),
        )
    });
    prop_oneof![9 => message, 1 => Just(None)]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]
    /// Whatever viewers send and whenever: as long as the person refuses or silence does, there is
    /// no picture and no input.
    #[test]
    fn no_order_of_messages_gets_around_the_person(
        steps in proptest::collection::vec((anything(), 0..3u8, 0..3u8), 1..60),
        refuse in any::<bool>(),
    ) {
        let mut computer = Computer::new();
        computer.share.set_silence(Silence::Refuses);
        for (step, peer, request) in steps {
            match step {
                Some(message) => computer.from(&format!("p{peer}"), &format!("r{request}"), &message),
                None => computer.pass(seconds(10)),
            }
            if computer.questions() > 0 {
                computer.show();
                if refuse {
                    computer.reply(Reply::Refuse);
                }
            }
            computer.input(&json!({"type": "keyDown", "code": "KeyA"}));
            computer.media(Media::Started { what: "x".into(), control: true });
            computer.media(Media::Connected);
            prop_assert!(!computer.gave_anything());
        }
    }
}
