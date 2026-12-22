//! The process that mounts drives for the service: root's in a unit of its own, whose mounts
//! everyone sees, and a person's inside their desktop session.

use crate::{
    hands::{Checked, Order, Role, Said},
    session::{Failure, serve},
    wire::Lines,
};
use files::{Drive, Error, Mounts};
use nix::unistd::Uid;
use serde_json::{Value, json};
use std::{cell::RefCell, env, fs, net::Ipv4Addr, path::PathBuf};

const ROOT: &str = "/mnt/unifi";
const LIST: &str = "/var/lib/unifi-remote-linux/drives.json";

/// Mounts what the service asks for, until it lets go.
pub fn run(control: &std::path::Path) -> Result<(), String> {
    serve(control, Role::Drives, carry_out).map_err(|error| error.to_string())
}

fn is_root() -> bool {
    Uid::effective().is_root()
}

/// Where this process mounts. Root's mounts take an order's word for who may use the files.
fn mounts(access: files::Access) -> Result<Mounts, Error> {
    if is_root() {
        return Ok(Mounts::for_machine(ROOT.as_ref(), LIST.as_ref(), access));
    }
    let folder = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let folder = folder.ok_or(Error::Storage("there is no desktop session"))?;
    let folder = folder.join("unifi-remote-linux");
    fs::create_dir_all(&folder).map_err(|_| Error::Storage("its folder"))?;
    Ok(Mounts::for_desktop(&folder.join("drives.json")))
}

const NOBODY: files::Access = files::Access {
    uid: 0,
    gid: 0,
    mode: 0o700,
};

fn carry_out(order: Order, lines: &mut Lines) -> Result<Value, Failure> {
    let lines = RefCell::new(lines);
    let check = |address, console: &str| ask(&mut lines.borrow_mut(), address, console);
    let done = match order {
        Order::Mount {
            site,
            drive,
            access,
        } => mounts(access.into())
            .and_then(|mounts| mounts.mount(&site, &drive.into(), &check))
            .map(|mounted| json!(mounted)),
        Order::Update {
            site,
            drives,
            access,
        } => mounts(access.into()).map(|mounts| {
            let drives: Vec<Drive> = drives.into_iter().map(Drive::from).collect();
            let trouble = mounts.update(&site, &drives, &check).into_iter();
            let told = trouble.map(|(drive, error)| {
                json!({"drive": drive, "reason": code(&error), "message": error.to_string()})
            });
            told.collect()
        }),
        Order::Unmount { site, drive } => mounts(NOBODY)
            .and_then(|mounts| mounts.unmount(&site, &drive))
            .map(|()| Value::Null),
        Order::SignOut { site } => mounts(NOBODY)
            .and_then(|mounts| mounts.sign_out(&site))
            .map(|()| Value::Null),
        Order::CleanUp { signed_in } => mounts(NOBODY)
            .and_then(|mounts| mounts.clean_up(&signed_in))
            .map(|()| Value::Null),
        Order::Mounted => mounts(NOBODY)
            .and_then(|mounts| mounts.mounted())
            .map(|all| json!(all)),
        _ => return Err(("failed".into(), "This helper only mounts drives.".into())),
    };
    done.map_err(|error| (code(&error).into(), error.to_string()))
}

/// The service knows the console's certificate, and this process does not.
fn ask(lines: &mut Lines, address: Ipv4Addr, console: &str) -> account::Result<()> {
    let question = Said::Check {
        address,
        console: console.into(),
    };
    let unreachable = || account::Error::Unreachable(address.to_string());
    lines.write(&question).map_err(|_| unreachable())?;
    let answer = lines.read().ok().flatten().unwrap_or_default();
    match serde_json::from_str(&answer) {
        Ok(Checked::Good) => Ok(()),
        Ok(Checked::Bad) => Err(account::Error::NotAllowed),
        _ => Err(unreachable()),
    }
}

/// An error's name for programs.
fn code(error: &Error) -> &'static str {
    match error {
        Error::NotChecked(_) => "notChecked",
        Error::Unavailable(_) => "unavailable",
        Error::Unreachable(_) => "unreachable",
        Error::Refused => "refused",
        Error::NoSuchFolder => "noSuchFolder",
        Error::NeedsPackage(_) => "needsPackage",
        Error::Busy => "busy",
        Error::PlaceTaken(_) => "placeTaken",
        Error::NotMounted => "notMounted",
        Error::TimedOut => "timedOut",
        _ => "failed",
    }
}

/// Disconnects every drive of the whole computer, before the package goes.
pub fn remove_all() -> files::Result<()> {
    mounts(NOBODY)?.clean_up(&[])
}
