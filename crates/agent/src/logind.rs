//! Who is signed in to this computer's screen, and whether it is locked.

use nix::unistd::{Uid, User};
use std::{io, path::PathBuf, process::Command};

#[derive(Clone, Debug)]
pub struct Logind {
    /// `loginctl`, or what stands in for it in tests.
    pub program: PathBuf,
}

impl Default for Logind {
    fn default() -> Self {
        Self {
            program: "loginctl".into(),
        }
    }
}

/// The graphical session on the screen now.
#[derive(Clone, Debug)]
pub struct Desktop {
    pub session: String,
    pub user: User,
    pub locked: bool,
}

impl Logind {
    pub fn desktop(&self) -> Option<Desktop> {
        let seat = ["show-seat", "seat0", "--property=ActiveSession", "--value"];
        let session = self.run(&seat).ok()?.trim().to_owned();
        if session.is_empty() {
            return None;
        }
        let properties = self
            .run(&[
                "show-session",
                &session,
                "--property=Type",
                "--property=Class",
                "--property=State",
                "--property=User",
                "--property=LockedHint",
            ])
            .ok()?;
        let (uid, locked) = signed_in(&properties)?;
        Some(Desktop {
            session,
            user: User::from_uid(uid).ok()??,
            locked,
        })
    }

    pub fn lock(&self, session: &str) -> io::Result<()> {
        self.run(&["lock-session", session]).map(drop)
    }

    pub fn unlock(&self, session: &str) -> io::Result<()> {
        self.run(&["unlock-session", session]).map(drop)
    }

    fn run(&self, arguments: &[&str]) -> io::Result<String> {
        let output = Command::new(&self.program)
            .args(arguments)
            .env("LC_ALL", "C")
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "loginctl {} failed",
                arguments.first().unwrap_or(&"")
            )));
        }
        String::from_utf8(output.stdout).map_err(io::Error::other)
    }
}

/// The user of an active graphical session and whether it is locked.
fn signed_in(properties: &str) -> Option<(Uid, bool)> {
    let value = |name: &str| {
        properties
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
    };
    let graphical = matches!(value("Type")?, "wayland" | "x11");
    let present = value("Class")? == "user" && value("State")? == "active";
    if !graphical || !present {
        return None;
    }
    let uid = value("User")?.parse().ok().map(Uid::from_raw)?;
    Some((uid, value("LockedHint") == Some("yes")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_active_graphical_user_session_counts() {
        let session = |kind: &str, class: &str, state: &str, locked: &str| {
            signed_in(&format!(
                "User=1000\nType={kind}\nClass={class}\nState={state}\nLockedHint={locked}\n"
            ))
        };
        let person = Uid::from_raw(1000);
        assert_eq!(
            session("wayland", "user", "active", "no"),
            Some((person, false))
        );
        assert_eq!(
            session("x11", "user", "active", "yes"),
            Some((person, true))
        );
        assert_eq!(session("tty", "user", "active", "no"), None);
        assert_eq!(session("wayland", "greeter", "active", "no"), None);
        assert_eq!(session("wayland", "user", "online", "no"), None);
        assert_eq!(signed_in(""), None);
    }
}
