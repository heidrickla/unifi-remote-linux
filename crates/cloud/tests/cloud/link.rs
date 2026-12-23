//! The connection a site keeps open.

use crate::common::{Setup, is, until};
use account::Event as AccountEvent;
use cloud::{Address, Error, Event, SiteLink};
use mock_console::{Fault, names};
use serde_json::json;
use std::{
    thread,
    time::{Duration, Instant},
};

const MINUTE: Duration = Duration::from_secs(60);

fn address() -> Address {
    Address {
        peer: "peer-1".into(),
        request: "request-1".into(),
    }
}

fn payload(event: &Event) -> Option<Vec<u8>> {
    match event {
        Event::Message { from, payload } if *from == address() => Some(payload.clone()),
        _ => None,
    }
}

/// Lets the link work for a moment and gives what happened.
fn moment(link: &mut SiteLink) -> Vec<Event> {
    let end = Instant::now() + Duration::from_millis(300);
    let mut events = Vec::new();
    while Instant::now() < end {
        events.extend(link.poll(Duration::from_millis(20)));
    }
    events
}

/// How often the link has asked for keys.
fn tries(setup: &Setup) -> usize {
    setup.mock.seen("/ids/remote-credentials").len()
}

#[test]
fn a_viewer_and_this_device_reach_each_other() {
    let setup = Setup::new();
    let mut link = setup.link();
    assert!(!link.publish(&address(), b"{}"), "nothing to send on yet");
    until(&mut link, is(Event::Up));
    let mut viewer = setup.mock.viewer("peer-1", "request-1");
    viewer.send(&json!({"type": "presencePing"}));
    let ping = until(&mut link, payload);
    assert_eq!(ping, br#"{"type":"presencePing"}"#);
    assert!(link.publish(&address(), br#"{"type":"presencePong"}"#));
    let answer = viewer.next(Duration::from_secs(5)).unwrap();
    assert_eq!(answer, json!({"type": "presencePong"}));
    // A message as large as the broker takes.
    let large = vec![b'x'; 128 * 1024];
    viewer.send_raw(&large);
    assert!(until(&mut link, payload) == large);

    let ice = link.ice_servers();
    assert_eq!(ice.len(), 1);
    assert_eq!(ice[0].urls.len(), 2);
    // Our own name everywhere, and the vendor's nowhere.
    let clients = setup.mock.broker().clients();
    assert!(
        clients[0].starts_with("unifi-remote-linux-stdorg00-"),
        "{clients:?}"
    );
    for request in setup.mock.seen("") {
        assert_eq!(request.header("client-type"), "unifi-remote-linux");
        assert!(
            request
                .header("user-agent")
                .starts_with("unifi-remote-linux/")
        );
    }
    // Nothing that is printed holds a secret.
    let printed = format!("{ice:?} {:?}", Error::RemoteAccessOff);
    for secret in setup.mock.world(|world| world.secrets()) {
        assert!(!printed.contains(&secret));
    }
}

#[test]
fn a_new_connection_takes_over_before_the_keys_run_out() {
    let setup = Setup::new();
    let mut link = setup.link();
    until(&mut link, is(Event::Up));
    let before = setup.mock.broker().clients();
    setup.pass(49 * MINUTE);
    // Time enough for the check whether the broker is there.
    assert_eq!(moment(&mut link), []);
    assert_eq!(setup.mock.broker().clients(), before, "too early");
    setup.pass(MINUTE);
    let viewer = setup.mock.viewer("peer-1", "request-1");
    let mut sent = 0;
    let mut got = Vec::new();
    // While both connections stand, the broker gives every message to both.
    let end = Instant::now() + Duration::from_secs(20);
    assert_eq!(link.poll(Duration::ZERO), []);
    while setup.mock.broker().clients().len() != 2 {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(1));
    }
    for _ in 0..3 {
        viewer.send(&json!({"number": sent}));
        sent += 1;
    }
    thread::sleep(Duration::from_millis(100));
    // All the while messages come, and each arrives once.
    while setup.mock.broker().clients() == before || setup.mock.broker().clients().len() != 1 {
        assert!(Instant::now() < end);
        viewer.send(&json!({"number": sent}));
        sent += 1;
        for event in link.poll(Duration::from_millis(5)) {
            got.push(payload(&event).unwrap_or_else(|| panic!("{event:?}")));
        }
    }
    got.extend(moment(&mut link).iter().filter_map(payload));
    let expected: Vec<_> = (0..sent)
        .map(|n| format!("{{\"number\":{n}}}").into_bytes())
        .collect();
    assert_eq!(got, expected);
    assert_eq!(tries(&setup), 2);
}

#[test]
fn keys_that_cannot_be_renewed_run_out_and_come_back() {
    let setup = Setup::new();
    let mut link = setup.link();
    until(&mut link, is(Event::Up));
    let path = "/ids/remote-credentials";
    setup.mock.fail(path, 100, Fault::Code(503, "x".into()));
    setup.pass(50 * MINUTE);
    // Tries again and again, while the old connection goes on.
    assert_eq!(moment(&mut link), []);
    assert_eq!(tries(&setup), 2);
    for (wait, tried) in [(9, 2), (1, 3), (19, 3), (1, 4)] {
        setup.pass(Duration::from_secs(wait));
        assert_eq!(moment(&mut link), []);
        assert_eq!(tries(&setup), tried);
    }
    // This side ends it, even if the broker would go on.
    setup.mock.broker().lenient(true);
    setup.pass(10 * MINUTE);
    until(&mut link, is(Event::Down));
    assert!(!link.is_up());
    setup.mock.heal();
    setup.pass(5 * MINUTE);
    until(&mut link, is(Event::Up));
}

#[test]
fn a_lost_connection_is_made_again_with_growing_waits() {
    let setup = Setup::new();
    let mut link = setup.link();
    until(&mut link, is(Event::Up));
    setup.mock.broker().refuse(true);
    setup.mock.broker().cut();
    until(&mut link, is(Event::Down));
    // A broker that turns this app away is not asked again until something changes.
    until(&mut link, is(Event::Stopped(Error::AppRefused)));
    let before = tries(&setup);
    setup.pass(60 * MINUTE);
    assert_eq!(moment(&mut link), []);
    assert_eq!(tries(&setup), before);

    // Trouble that passes: 10 s, doubling to 300 s.
    let settings = "/cloudAccessConfig.json";
    setup.mock.fail(settings, 100, Fault::Cut);
    let asked = || setup.mock.seen(settings).len();
    link.try_now();
    moment(&mut link);
    let mut expected = asked();
    for wait in [10, 20, 40, 80, 160, 300, 300] {
        setup.pass(Duration::from_secs(wait - 1));
        assert_eq!(moment(&mut link), []);
        assert_eq!(asked(), expected, "before {wait} s");
        setup.pass(Duration::from_secs(1));
        moment(&mut link);
        expected += 1;
        assert_eq!(asked(), expected, "after {wait} s");
    }
    // A change of the network ends the wait.
    setup.mock.heal();
    setup.mock.broker().refuse(false);
    link.try_now();
    until(&mut link, is(Event::Up));
}

#[test]
fn a_broker_that_went_silent_during_sleep_is_noticed() {
    let setup = Setup::new();
    let mut link = setup.link();
    until(&mut link, is(Event::Up));
    // Quiet for a while and still there.
    for _ in 0..3 {
        setup.pass(Duration::from_secs(31));
        assert_eq!(moment(&mut link), []);
    }
    assert_eq!(tries(&setup), 1);
    setup.mock.broker().silent(true);
    setup.pass(20 * MINUTE);
    assert_eq!(moment(&mut link), []);
    setup.pass(Duration::from_secs(10));
    until(&mut link, is(Event::Down));
    setup.mock.broker().silent(false);
    until(&mut link, is(Event::Up));
}

#[test]
fn another_thread_ends_the_wait() {
    let setup = Setup::new();
    let mut link = setup.link();
    until(&mut link, is(Event::Up));
    let waker = link.waker();
    let start = Instant::now();
    std::thread::spawn(move || waker.wake());
    link.poll(Duration::from_secs(20));
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn nothing_connects_for_a_sign_in_that_ended() {
    let setup = Setup::new();
    // The keys would last longer than the sign-in.
    setup
        .mock
        .world(|world| world.cloud.lasts_ms = 100 * 3_600_000);
    let mut link = setup.link();
    until(&mut link, is(Event::Up));
    // The hub says only in a refresh when the sign-in ends.
    setup.pass(MINUTE);
    setup.account.refresh(&setup.site).unwrap();
    setup.pass(48 * 60 * MINUTE);
    let stopped = |event: &Event| match event {
        Event::Stopped(Error::Account(error)) => Some(error.clone()),
        _ => None,
    };
    assert_eq!(until(&mut link, stopped), account::Error::SignInAgain);
    setup.account.run_due();
    let events = setup.account.take_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AccountEvent::Ended { .. }))
    );
    let before = tries(&setup);
    link.try_now();
    assert_eq!(until(&mut link, stopped), account::Error::SignInAgain);
    assert_eq!(tries(&setup), before);

    let setup = Setup::new();
    let mut link = setup.link();
    until(&mut link, is(Event::Up));
    setup.account.sign_out(&setup.site).unwrap();
    assert_eq!(until(&mut link, stopped), account::Error::UnknownSite);
    let end = Instant::now() + Duration::from_secs(5);
    while !setup.mock.broker().clients().is_empty() {
        assert!(Instant::now() < end, "still connected");
    }
}

#[test]
fn what_the_credential_says_about_remote_access_does_not_stop_it() {
    let setup = Setup::new();
    setup.mock.world(|world| {
        world.change(|world| {
            let global = world.global.get_mut("organization").unwrap();
            global["remote_access_enabled"] = false.into();
        });
    });
    setup.pass(10 * MINUTE);
    setup.account.refresh(&setup.site).unwrap();
    let credential = setup.account.credential(&setup.site).unwrap();
    assert_eq!(credential.global.remote_access_enabled, Some(false));
    until(&mut setup.link(), is(Event::Up));
}

#[test]
fn a_console_that_is_not_opened_and_a_strange_broker_stop_it() {
    let setup = Setup::new();
    setup.mock.world(|world| world.cloud.remote_access = false);
    let mut link = setup.link();
    until(&mut link, is(Event::Stopped(Error::NotLetIn(403))));
    assert_eq!(tries(&setup), 0);

    setup.mock.world(|world| {
        world.cloud.remote_access = true;
        world.cloud.broker = "broker.evil.example".into();
    });
    link.try_now();
    assert_eq!(moment(&mut link), []);
    // Not even asked for: `Setup` checks that no other host was.
    assert_eq!(tries(&setup), 0);
    setup
        .mock
        .world(|world| world.cloud.broker = names::BROKER.into());
    setup.pass(MINUTE);
    until(&mut link, is(Event::Up));
}
