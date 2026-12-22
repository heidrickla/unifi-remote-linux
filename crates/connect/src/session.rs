//! The part that runs as the person, in their desktop session: it opens their account with the key
//! from their keyring, shows notices, and opens pages.

use crate::{
    FOLDER, SESSIONS,
    hands::{Order, Role, Said},
    wire::Lines,
};
use account::{desktop_key, forget_desktop_key};
use base64::{Engine, prelude::BASE64_STANDARD};
use nix::unistd::Uid;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io,
    os::unix::net::UnixStream,
    path::Path,
    process::{Command, Stdio},
};

pub type Failure = (String, String);

/// The part that shows this person's screen to a viewer. It ends when the service lets go.
pub type ShowScreen = fn(&Path) -> io::Result<()>;

const UNIT: &str = "unifi-remote-session.service";

/// After a sign-in on a desktop: shows notices, and opens the account at the next start of the
/// desktop.
pub fn start() {
    let _ = Command::new("systemctl")
        .args(["--user", "--quiet", "start", UNIT])
        .stderr(Stdio::null())
        .status();
}

/// Runs as long as this person is signed in to a site. Whenever the service lets go that is a
/// failure, so that systemd starts this again: it does not look at a unit's conditions then, so the
/// look at who is signed in is here.
pub fn run(control: &Path, screen: ShowScreen) -> Result<(), String> {
    let me = Uid::effective();
    if me.is_root() {
        return Err("This runs for a person, not for root.".into());
    }
    if !Path::new(FOLDER)
        .join(SESSIONS)
        .join(me.to_string())
        .exists()
    {
        return Ok(());
    }
    unlock_stored(control).map_err(|error| error.to_string())?;
    // Without one of its parts this process is no help. systemd starts all of it again.
    let place = control.to_owned();
    std::thread::spawn(move || {
        let ended = crate::mounter::run(&place);
        log::warn!("the part for drives ended: {ended:?}");
        std::process::exit(1);
    });
    let place = control.to_owned();
    std::thread::spawn(move || {
        let ended = screen(&place);
        log::warn!("the part for screen sharing ended: {ended:?}");
        std::process::exit(1);
    });
    serve(control, Role::Desktop, |order, _| carry_out(order))
        .map_err(|error| error.to_string())?;
    Err("the service let go".into())
}

/// Opens the caller's own account when there is something in it. A person who does not open their
/// keyring now is not asked again and again: the next command that needs the account asks.
fn unlock_stored(control: &Path) -> io::Result<()> {
    let mut lines = open(control)?;
    let status = lines.ask(&json!({"command": "status"}))?;
    if account_in(&status, false).is_none_or(|own| own["locked"] != true) {
        return Ok(());
    }
    let key = match desktop_key(true) {
        Ok(key) => key,
        Err(error) => {
            log::warn!("the stored sign-ins stay locked: {error}");
            return Ok(());
        }
    };
    let key = BASE64_STANDARD.encode(key.expose());
    let answer = lines.ask(&json!({"command": "unlock", "key": key}))?;
    if let Some(problem) = answer.get("message").and_then(Value::as_str) {
        log::warn!("the stored sign-ins stay locked: {problem}");
    }
    Ok(())
}

fn open(control: &Path) -> io::Result<Lines> {
    UnixStream::connect(control).map(Lines::from_the_service)
}

/// Does what the service asks for, until it lets go.
pub fn serve(
    control: &Path,
    role: Role,
    mut work: impl FnMut(Order, &mut Lines) -> Result<Value, Failure>,
) -> io::Result<()> {
    let mut lines = open(control)?;
    let answer = lines.ask(&json!({"command": "attach", "role": role}))?;
    if answer["ok"] != true {
        return Err(io::Error::other("the service did not take this helper"));
    }
    while let Some(line) = lines.read()? {
        let said = match work(serde_json::from_str(&line)?, &mut lines) {
            Ok(result) => Said::Done { result },
            Err((code, message)) => Said::Failed { code, message },
        };
        lines.write(&said)?;
    }
    Ok(())
}

fn carry_out(order: Order) -> Result<Value, Failure> {
    let failed = |error: String| ("failed".to_owned(), error);
    match order {
        Order::Open { url } => browse(&url).map_err(failed)?,
        Order::Notify { body } => notify(&body).map_err(|error| failed(error.to_string()))?,
        Order::ForgetKey => forget_desktop_key().map_err(|error| failed(error.to_string()))?,
        _ => return Err(failed("this helper mounts nothing".into())),
    }
    Ok(Value::Null)
}

/// Opens a page in the person's browser. Only pages: an address of another kind could start any
/// program that is registered for it.
pub fn browse(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("this is not a web page".into());
    }
    let opened = Command::new("xdg-open").arg(url).status();
    match opened {
        Ok(status) if status.success() => Ok(()),
        _ => Err("no browser could be opened".into()),
    }
}

fn notify(body: &str) -> zbus::Result<()> {
    // A click on it opens the settings window, where that is installed.
    let window = zbus::Variant::from("org.unifi-remote-linux.Window");
    let hints = HashMap::from([("desktop-entry", window)]);
    let actions: Vec<&str> = Vec::new();
    let what = (
        "UniFi",
        0u32,
        "network-vpn",
        "UniFi on this computer",
        body,
        actions,
        hints,
        -1i32,
    );
    zbus::block_on(async {
        let bus = zbus::Connection::session().await?;
        let name = "org.freedesktop.Notifications";
        let path = "/org/freedesktop/Notifications";
        bus.call_method(Some(name), path, Some(name), "Notify", &what)
            .await
            .map(drop)
    })
}

/// The account of a status that belongs to the caller, or to the computer.
pub fn account_in(status: &Map<String, Value>, computer: bool) -> Option<&Value> {
    let accounts = status.get("status")?.get("accounts")?.as_array()?;
    accounts.iter().find(|one| one["computer"] == computer)
}
