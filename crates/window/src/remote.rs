//! The page for Remote Desktop.

use crate::model::{Act, Button, Group, Page, Row, Seen, Weight};
use gtk::glib::DateTime;
use source::View;
use unifi_remote_agent::{
    Connection, Request, SessionStatus, SourceChoice, Status, monitor_words, words,
};

/// What the page needs to know besides the service's status.
#[derive(Clone, Debug, Default)]
pub struct Around {
    /// The monitors of this desktop: their connectors, and what a person calls them.
    pub monitors: Vec<(String, String)>,
    pub at_boot: bool,
    /// The service has run here before.
    pub known: bool,
    /// Seconds since 1970.
    pub now: u64,
}

const ICON: &str = "org.unifi-remote-linux.Window";
const NOT_YET: &str = "Set up Remote Desktop, and you can open this computer from UniFi Site Manager in a browser. For that you need a setup code from Site Manager and an administrator's password for this computer.";
const SAVED_KEYS: &str = "If your computer keeps those keys to itself, add them in Site Manager's viewer under Settings, Virtual Keyboard, Shortcuts. The viewer's on-screen keyboard then has a button for them.";
/// Megabits a second that suit a phone's network up to a fast one.
const LIMITS: [f64; 7] = [0.5, 1.0, 2.0, 4.0, 8.0, 15.0, 30.0];

pub fn page(seen: &Seen<Status>, around: &Around) -> Page {
    let empty = |icon, title: &str, text: &str, button| Page::Empty {
        icon,
        title: title.into(),
        text: text.into(),
        button,
    };
    let set_up = Button {
        label: "Set Up",
        act: Act::SetUp,
        weight: Weight::Suggested,
    };
    match seen {
        Seen::Away if around.known => empty(
            ICON,
            "Remote Desktop is not running",
            "Nobody can open this computer from Site Manager.",
            Some(Button {
                label: "Start",
                act: Act::Service {
                    start: true,
                    at_boot: None,
                },
                weight: Weight::Suggested,
            }),
        ),
        Seen::Away => empty(
            ICON,
            "Open this computer from anywhere",
            NOT_YET,
            Some(set_up),
        ),
        Seen::Refused(why) => empty(
            "system-lock-screen-symbolic",
            "Remote Desktop is up to an administrator",
            why,
            None,
        ),
        Seen::Here(status) if status.connection == Connection::Unpaired => {
            let problem = status.problem.as_deref();
            empty(
                ICON,
                "Open this computer from anywhere",
                problem.unwrap_or(NOT_YET),
                Some(set_up),
            )
        }
        Seen::Here(status) => Page::Groups(vec![
            now(status, around),
            shown(status, around),
            safety(status),
            computer(status, around),
        ]),
    }
}

fn now(status: &Status, around: &Around) -> Group {
    let (title, text) = state(status);
    let mut state = Row::new("state", title, text);
    if !status.settings.closed && status.stopped_until.is_some() {
        state = state.button("Let Viewers In", Act::Remote(Request::Open));
    }
    let session = match &status.session {
        Some(session) => Row::new(
            "session",
            format!("{} is connected", session.viewer),
            about(session, around.now),
        )
        .weighted("Stop", Act::Remote(Request::Stop), Weight::Destructive),
        None => Row::new("session", "Nobody is connected", ""),
    };
    let watch = |on| Act::Remote(Request::ViewOnly { on });
    Group::new("now", "", "")
        .row(state)
        .row(session)
        .row(
            Row::new(
                "open",
                "Let viewers connect",
                "Turning it off ends a session and keeps everyone out, also after a restart.",
            )
            .switch(
                !status.settings.closed,
                Act::Remote(Request::Open),
                Act::Remote(Request::Close),
            ),
        )
        .row(
            Row::new(
                "watch",
                "Viewers can only watch",
                "They see the screen and can do nothing to it. This counts at once.",
            )
            .switch(status.settings.view_only, watch(true), watch(false)),
        )
}

/// How things are, in a few words and in a sentence. The tray icon says it too.
pub fn state(status: &Status) -> (&'static str, String) {
    if status.settings.closed {
        return (
            "Off",
            "Nobody can connect until you turn it on again.".into(),
        );
    }
    if let Some(until) = status.stopped_until {
        let text = format!("Nobody can connect until {}.", clock(until));
        return ("Stopped", text);
    }
    let problem = || status.problem.clone().unwrap_or_default();
    match status.connection {
        Connection::Online => (
            "Ready",
            "This computer can be opened from Site Manager.".into(),
        ),
        Connection::Connecting => ("Connecting to UniFi", problem()),
        Connection::Offline => {
            let text = format!("{} It tries again by itself.", problem());
            ("Not connected to UniFi", text.trim_start().into())
        }
        Connection::Unpaired => ("Not set up", problem()),
    }
}

/// From where somebody is connected, what they see and for how long.
fn about(session: &SessionStatus, now: u64) -> String {
    let from = session.address.as_ref();
    let from = from.map_or(String::new(), |address| format!("From {address}. "));
    let long = match now.saturating_sub(session.since) / 60 {
        0 => "less than a minute".into(),
        1 => "1 minute".into(),
        minutes @ ..120 => format!("{minutes} minutes"),
        minutes => format!("{} hours", minutes / 60),
    };
    let what = match session.source.as_str() {
        "console" => "a text console",
        _ => "the desktop",
    };
    format!("{from}Sees {what}, for {long} now.")
}

pub fn clock(at: u64) -> String {
    written(at, "%H:%M")
}

pub fn day(at: u64) -> String {
    written(at, "%-d %B, %H:%M")
}

fn written(at: u64, form: &str) -> String {
    let time = DateTime::from_unix_local(at as i64).and_then(|time| time.format(form));
    time.map(String::from).unwrap_or_default()
}

fn shown(status: &Status, around: &Around) -> Group {
    let settings = &status.settings;
    let sources = words::SOURCES.map(|(source, text)| {
        let act = Act::Remote(Request::Source { source });
        (text.to_owned(), act)
    });
    let now = words::SOURCES
        .iter()
        .position(|(one, _)| *one == settings.source);
    let mut group = Group::new(
        "shown",
        "What Viewers See",
        "A change counts from the next connection.",
    )
    .row(Row::new("source", "Screen", "").choice(sources.into(), now.unwrap_or(0)));
    if settings.source != SourceChoice::Console {
        let all = monitors(&around.monitors, &settings.monitor);
        let now = all.iter().position(|(_, one)| *one == settings.monitor);
        let all = all.into_iter().map(|(text, monitor)| {
            let act = Act::Remote(Request::Monitor { monitor });
            (text, act)
        });
        group = group
            .row(
                Row::new("monitor", "The desktop starts with", "")
                    .choice(all.collect(), now.unwrap_or(0)),
            )
            .row(Row::new(
                "keys",
                "Several monitors",
                format!("{} {SAVED_KEYS}", words::NEXT_MONITOR),
            ));
    }
    let (limits, now) = limits(settings.max_bitrate);
    group.row(Row::new("limit", "Most video to send", "").choice(limits, now))
}

/// What a session can start with: the two that always work, the monitors there are, and the one
/// that is set though it is not there now.
pub fn monitors(there: &[(String, String)], now: &View) -> Vec<(String, View)> {
    let mut all: Vec<_> = words::VIEWS
        .iter()
        .map(|(view, text)| ((*text).to_owned(), view.clone()))
        .collect();
    for (connector, name) in there {
        let text = match name.is_empty() {
            true => format!("The monitor on {connector}"),
            false => format!("{name} ({connector})"),
        };
        all.push((text, View::Monitor(connector.clone())));
    }
    if !all.iter().any(|(_, view)| view == now) {
        let text = format!("{}, which is not there now", capital(&monitor_words(now)));
        all.push((text, now.clone()));
    }
    all
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|c| c.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

/// The limits to choose from, with the one that is set among them wherever it came from.
fn limits(now: Option<u32>) -> (Vec<(String, Act)>, usize) {
    let mut all: Vec<_> = LIMITS.map(|most| (most * 1e6) as u32).into();
    if let Some(now) = now.filter(|now| !all.contains(now)) {
        all.push(now);
        all.sort_unstable();
    }
    let act = |bits| Act::Remote(Request::MaxBitrate { bits });
    let at = now.and_then(|now| all.iter().position(|one| *one == now));
    let text = |bits: u32| format!("{} Mb/s", f64::from(bits) / 1e6);
    let named = all.into_iter().map(|bits| (text(bits), act(Some(bits))));
    let all = [("No limit".to_owned(), act(None))]
        .into_iter()
        .chain(named);
    (all.collect(), at.map_or(0, |at| at + 1))
}

fn safety(status: &Status) -> Group {
    let password = Row::new(
        "password",
        match status.password {
            true => "Connection password: on",
            false => "Connection password: off",
        },
        words::PASSWORD_WHY,
    );
    let password = match status.password {
        true => password
            .button("Change…", Act::Password)
            .button("Remove", Act::Remote(Request::PasswordRemove)),
        false => password.button("Set…", Act::Password),
    };
    Group::new("safety", "Safety", "").row(password)
}

fn computer(status: &Status, around: &Around) -> Group {
    let at_boot = |on| Act::Service {
        start: false,
        at_boot: Some(on),
    };
    let device = status.device_id.as_deref().unwrap_or_default();
    Group::new("computer", "This Computer", "")
        .row(
            Row::new(
                "boot",
                "Start with the computer",
                "Then it can be opened before anyone signs in.",
            )
            .switch(around.at_boot, at_boot(true), at_boot(false)),
        )
        .row(
            Row::new(
                "paired",
                "Paired with UniFi",
                format!("Site Manager knows it by {device}."),
            )
            .button("Unpair…", Act::Unpair),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Control;
    use serde_json::{Value, json};

    /// As docs/control.md has it, with these properties changed.
    fn status(more: Value) -> Seen<Status> {
        let mut status = json!({"version": "0.1.0", "connection": "online", "password": false,
            "deviceId": "aa:bb:cc:dd:ee:ff", "source": "auto", "monitor": "primary",
            "viewOnly": false, "maxBitrate": null, "closed": false, "performance": {
            "codec": "auto", "formatLine": true, "pacing": false, "playoutDelay": false,
            "arrivalEstimate": false, "relayGrace": 120}});
        for (name, value) in more.as_object().unwrap() {
            status[name] = value.clone();
        }
        Seen::Here(serde_json::from_value(status).unwrap())
    }

    fn row(seen: &Seen<Status>, around: &Around, key: &str) -> Row {
        let Page::Groups(groups) = page(seen, around) else {
            panic!("an empty page")
        };
        let mut rows = groups.iter().flat_map(|group| &group.rows);
        rows.find(|row| row.key == key).unwrap().clone()
    }

    fn chosen(row: &Row) -> (Vec<&str>, usize) {
        let Control::Choice { from, chosen } = &row.control else {
            panic!("nothing to choose")
        };
        (
            from.iter().map(|(text, _)| text.as_str()).collect(),
            *chosen,
        )
    }

    #[test]
    fn a_service_that_ran_here_is_started_and_not_set_up_again() {
        let button = |known| {
            let around = Around {
                known,
                ..Around::default()
            };
            match page(&Seen::Away, &around) {
                Page::Empty { button, .. } => button.unwrap().label,
                Page::Groups(_) => panic!("not empty"),
            }
        };
        assert_eq!((button(false), button(true)), ("Set Up", "Start"));
    }

    #[test]
    fn nobody_is_let_in_while_it_says_ready() {
        let says = |more| {
            let seen = status(more);
            row(&seen, &Around::default(), "state").title
        };
        assert_eq!(says(json!({})), "Ready");
        assert_eq!(says(json!({"closed": true})), "Off");
        assert_eq!(says(json!({"stoppedUntil": 1_797_900_000})), "Stopped");
        let offline = json!({"connection": "offline", "problem": "UniFi cannot be reached."});
        let offline = row(&status(offline), &Around::default(), "state");
        assert_eq!(offline.title, "Not connected to UniFi");
        assert!(offline.text.starts_with("UniFi cannot be reached."));
    }

    #[test]
    fn only_a_session_can_be_stopped() {
        let session = json!({"session": {"viewer": "Ada", "address": "192.0.2.7",
            "source": "console", "since": 1000}});
        let around = Around {
            now: 1000 + 60 * 5,
            ..Around::default()
        };
        let there = row(&status(session), &around, "session");
        assert_eq!(there.title, "Ada is connected");
        assert_eq!(
            there.text,
            "From 192.0.2.7. Sees a text console, for 5 minutes now."
        );
        assert_eq!(there.buttons.len(), 1);
        assert!(
            row(&status(json!({})), &around, "session")
                .buttons
                .is_empty()
        );
    }

    #[test]
    fn a_setting_that_the_window_does_not_offer_is_shown_and_kept() {
        let around = Around {
            monitors: vec![("DP-1".into(), "Invented 27".into())],
            ..Around::default()
        };
        let seen = status(json!({"monitor": "HDMI-9", "maxBitrate": 3_300_000}));
        let monitor = row(&seen, &around, "monitor");
        let (monitors, now) = chosen(&monitor);
        assert!(monitors.contains(&"Invented 27 (DP-1)"), "{monitors:?}");
        assert!(monitors[now].contains("HDMI-9"), "{}", monitors[now]);
        let limit = row(&seen, &around, "limit");
        let (limits, now) = chosen(&limit);
        assert_eq!(limits[now], "3.3 Mb/s");
        assert_eq!(limits[now - 1], "2 Mb/s");
        let limit = row(&status(json!({})), &around, "limit");
        assert_eq!(chosen(&limit).1, 0);
    }
}
