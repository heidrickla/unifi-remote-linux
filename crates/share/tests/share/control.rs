//! Control: a second question, pauses, keys that never pass, and its ends.

use crate::common::{Computer, ms, seconds};
use serde_json::{Value, json};
use share::{Action, By, ControlEnd, Input, Media, Pause, Pointer, Record, Reply};

fn key(code: &str) -> Value {
    json!({"type": "keyDown", "code": code, "modifiers": {}})
}

fn inputs(computer: &mut Computer) -> usize {
    let actions = computer.take();
    let inputs = actions.iter().filter(|a| matches!(a, Action::Input(_)));
    inputs.count()
}

#[test]
fn it_is_refused_with_the_reason() {
    let mut computer = Computer::watched();
    computer.say("controlRequest");
    computer.show();
    computer.say("controlRequest");
    assert_eq!(
        computer.sent(),
        ["controlDenied busy"],
        "a question is open"
    );
    computer.reply(Reply::Refuse);
    assert_eq!(computer.sent(), ["controlDenied user_declined"]);
    computer.pass(seconds(59));
    computer.say("controlRequest");
    assert_eq!(computer.sent(), ["controlDenied busy"], "within a minute");
    computer.pass(seconds(1));
    computer.say("controlRequest");
    computer.reply(Reply::Gone);
    assert_eq!(computer.sent(), ["controlDenied error"]);
    computer.media(Media::InputOpen(false));
    computer.say("controlRequest");
    assert_eq!(computer.sent(), ["controlDenied"]);

    let mut computer = Computer::new();
    computer.asked();
    computer.reply(Reply::Allow);
    computer.media(Media::Started {
        what: "x".into(),
        control: false,
    });
    computer.media(Media::InputOpen(true));
    computer.sent();
    computer.say("controlRequest");
    assert_eq!(
        computer.sent(),
        ["controlDenied error"],
        "the desktop gave no rights"
    );

    let mut computer = Computer::watched();
    computer.share.set_silence(share::Silence::Refuses);
    computer.say("controlRequest");
    computer.show();
    computer.pass(seconds(30));
    assert_eq!(computer.sent(), ["controlDenied approval_timeout"]);
    // Another viewer cannot ask for it, and a cancelled question is gone.
    computer.from("other", "request", &json!({"type": "controlRequest"}));
    assert_eq!(computer.questions(), 2);
    computer.share.set_silence(share::Silence::Allows);
    computer.say("controlRequest");
    computer.show();
    computer.say("sessionControlCancel");
    computer.pass(seconds(60));
    computer.input(&key("KeyA"));
    assert_eq!(computer.take(), []);
}

#[test]
fn a_late_refusal_takes_it_back() {
    let mut computer = Computer::watched();
    computer.say("controlRequest");
    computer.show();
    computer.pass(seconds(31));
    assert_eq!(computer.sent(), ["controlGranted"]);
    computer.input(&key("KeyA"));
    assert_eq!(inputs(&mut computer), 1);
    computer.reply(Reply::Refuse);
    assert_eq!(computer.sent(), ["controlRevoked user_toggle"]);
    computer.take();
    computer.input(&key("KeyA"));
    computer.say("controlRequest");
    assert_eq!(computer.sent(), ["controlDenied busy"]);
    assert!(!computer.gave_anything());
}

#[test]
fn it_pauses_for_the_person_and_for_questions() {
    let mut computer = Computer::controlled();
    computer.input(&key("KeyA"));
    computer.media(Media::LocalInput);
    assert_eq!(computer.sent(), ["controlRevoked local_input"]);
    // What was held is let go.
    let actions = computer.take();
    assert!(
        matches!(
            &actions[..],
            [Action::Input(_), Action::ReleaseAll, Action::Record(_)]
        ),
        "{actions:?}"
    );
    computer.pass(ms(900));
    computer.media(Media::LocalInput);
    computer.pass(ms(999));
    computer.input(&key("KeyA"));
    assert_eq!(computer.take(), []);
    computer.pass(ms(1));
    assert_eq!(computer.sent(), ["controlGranted"]);

    // A viewer must not answer the question it caused, nor any other of ours.
    computer.viewer(&json!({"type": "sessionExtend", "durationMinutes": 5}));
    computer.show();
    assert_eq!(computer.sent(), ["controlRevoked consent_dialog_open"]);
    computer.take();
    computer.input(&key("Enter"));
    assert_eq!(computer.take(), []);
    computer.reply(Reply::Refuse);
    computer.pass(ms(249));
    assert_eq!(computer.sent(), ["sessionResponse no declined"]);
    computer.pass(ms(1));
    assert_eq!(computer.sent(), ["controlGranted"]);
    computer.share.set_dialog(true);
    assert_eq!(computer.sent(), ["controlRevoked consent_dialog_open"]);
    computer.share.set_dialog(false);
    assert_eq!(computer.sent(), ["controlGranted"]);

    for (place, reason, why) in [
        (
            Pointer::OtherWindow,
            "controlRevoked wrong_window",
            Pause::WrongWindow,
        ),
        (
            Pointer::OtherMonitor,
            "controlRevoked wrong_monitor",
            Pause::WrongMonitor,
        ),
    ] {
        computer.take();
        computer.media(Media::Pointer(place));
        assert_eq!(computer.sent(), [reason]);
        let records = computer.records();
        assert!(matches!(&records[..], [Record::Paused { why: found, .. }] if *found == why));
        computer.media(Media::Pointer(Pointer::Shared));
        assert_eq!(computer.sent(), ["controlGranted"]);
    }
    computer.input(&key("KeyA"));
    assert_eq!(inputs(&mut computer), 1);
}

#[test]
fn keys_that_lock_or_leave_the_desktop_never_pass() {
    let held = |code: &str, modifiers: Value| json!({"type": "keyDown", "code": code, "modifiers": modifiers});
    let mut computer = Computer::controlled();
    computer.input(&held("KeyL", json!({"meta": true})));
    computer.input(&held("F1", json!({"ctrl": true, "alt": true})));
    computer.input(&held("F12", json!({"ctrl": true, "alt": true})));
    assert_eq!(inputs(&mut computer), 0);
    // Also when the viewer does not say what it holds.
    for (keys, last) in [
        (&["MetaRight"][..], "KeyL"),
        (&["ControlLeft", "AltLeft"], "F3"),
    ] {
        for code in keys {
            computer.input(&key(code));
        }
        assert_eq!(inputs(&mut computer), keys.len());
        computer.input(&key(last));
        assert_eq!(inputs(&mut computer), 0);
        for code in keys {
            computer.input(&json!({"type": "keyUp", "code": code}));
        }
        computer.input(&key(last));
        assert_eq!(inputs(&mut computer), keys.len() + 1);
        computer.input(&json!({"type": "keyUp", "code": last}));
        computer.take();
    }
    computer.input(&held("F13", json!({"ctrl": true, "alt": true})));
    assert_eq!(inputs(&mut computer), 1);
}

#[test]
fn every_end_is_an_end() {
    type Act = fn(&mut Computer);
    let ends: [(Act, &[&str], ControlEnd); 4] = [
        (|c| c.say("controlRelease"), &[], ControlEnd::Released),
        (
            |c| c.share.revoke_control(),
            &["controlRevoked user_toggle"],
            ControlEnd::UserToggle,
        ),
        (
            |c| c.media(Media::InputOpen(false)),
            &["controlRevoked"],
            ControlEnd::ChannelClosed,
        ),
        (
            |c| c.share.stop(),
            &["controlRevoked session_ending", "sessionEnd user_stopped"],
            ControlEnd::SessionEnding,
        ),
    ];
    for (act, sent, ended) in ends {
        let mut computer = Computer::controlled();
        computer.input(&key("KeyA"));
        computer.input(&json!({"type": "mouseMove"}));
        act(&mut computer);
        assert_eq!(computer.sent(), sent);
        let records = computer.records();
        let Some(Record::Control {
            allowed_by: By::Person,
            why,
            dropped_input: 1,
            ..
        }) = records.first()
        else {
            panic!("{records:?}");
        };
        assert_eq!(*why, ended);
        assert!(computer.take().contains(&Action::ReleaseAll));
        computer.media(Media::InputOpen(true));
        computer.input(&key("KeyA"));
        assert!(!computer.gave_anything(), "{ended:?}");
    }
}

#[test]
fn a_mouse_reaches_the_desktop_as_it_was_sent() {
    let mut computer = Computer::controlled();
    computer
        .input(&json!({"type": "wheel", "dx": 0, "dy": -3.5, "deltaMode": 1, "x": 0.25, "y": 2}));
    let expected = Input::Wheel {
        dx: 0.0,
        dy: -3.5,
        unit: share::WheelUnit::Line,
        x: 0.25,
        y: 1.0,
    };
    assert_eq!(computer.take(), [Action::Input(expected)]);
}
