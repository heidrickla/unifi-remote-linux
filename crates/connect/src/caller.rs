//! Who is on the other end of a control socket, and what they may do. Both services ask here.

use nix::unistd::{Gid, Group, Uid, User, getgrouplist};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{
    ffi::CString,
    fmt, fs, io,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

/// Letting someone in from outside, or changing what belongs to the whole computer.
pub const MANAGE: &str = "org.unifi-remote-linux.manage";
/// Using one's own sign-in: VPN, WiFi, drives. Needs no password from whoever sits at the computer.
pub const CONNECT: &str = "org.unifi-remote-linux.connect";
/// Installing a certificate authority. Asked every time.
pub const TRUST: &str = "org.unifi-remote-linux.trust";

/// The groups whose members administer a computer, on Debian's side and on Red Hat's.
const ADMINISTRATORS: [&str; 2] = ["sudo", "wheel"];
/// A person may be typing a password into polkit's dialog.
const ASK: Duration = Duration::from_secs(120);

/// Why something a person asked for was not done.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    pub code: &'static str,
    pub words: String,
    /// What else a program needs to know to go on.
    pub more: Map<String, Value>,
}

impl Refusal {
    pub fn new(code: &'static str, words: impl Into<String>) -> Self {
        Self {
            code,
            words: words.into(),
            more: Map::new(),
        }
    }

    pub fn with(mut self, name: &str, value: impl Serialize) -> Self {
        let value = serde_json::to_value(value).unwrap_or_default();
        self.more.insert(name.into(), value);
        self
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.words)
    }
}

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        Self::new(
            "storage",
            format!("The service could not read or save its files: {error}."),
        )
    }
}

/// A caller as the socket says, never as the request says.
#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: Uid,
    /// The process and when it began, which together stay the same process.
    process: Option<(i32, u64)>,
    pub administrator: bool,
}

impl Caller {
    pub fn new(uid: u32, gid: u32, pid: Option<i32>) -> Self {
        let uid = Uid::from_raw(uid);
        Self {
            uid,
            process: pid.and_then(|pid| Some((pid, started(pid)?))),
            administrator: is_administrator(uid, Gid::from_raw(gid)),
        }
    }

    /// Root, or the user a service was started as by hand.
    pub fn is_service(&self) -> bool {
        self.uid.is_root() || self.uid == Uid::effective()
    }

    /// Only an administrator goes on, and only after polkit agrees to `action`; without one it is
    /// enough to be an administrator.
    pub fn administers(&self, action: Option<&str>) -> Result<(), Refusal> {
        if self.is_service() {
            return Ok(());
        }
        if !self.administrator {
            return Err(Refusal::new(
                "notAllowed",
                "Only an administrator of this computer can do this.",
            ));
        }
        action.map_or(Ok(()), |action| self.confirms(action, &[]))
    }

    /// Has polkit decide, which asks the person on their own screen when it has to. Blocks until
    /// they answer.
    pub fn confirms(&self, action: &str, details: &[(&str, &str)]) -> Result<(), Refusal> {
        if self.is_service() || self.ask(action, details) {
            return Ok(());
        }
        Err(Refusal::new(
            "notConfirmed",
            "This needs an administrator's confirmation. In a terminal, run the command with sudo.",
        ))
    }

    fn ask(&self, action: &str, details: &[(&str, &str)]) -> bool {
        let Some((pid, started)) = self.process else {
            return false;
        };
        let mut check = Command::new("pkcheck");
        check
            .args(["--action-id", action, "--allow-user-interaction"])
            .args(["--process", &format!("{pid},{started},{}", self.uid)]);
        for (name, value) in details {
            check.args(["--detail", name, value]);
        }
        let check = check
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut check) = check else {
            return false;
        };
        let end = Instant::now() + ASK;
        loop {
            match check.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < end => sleep(Duration::from_millis(20)),
                _ => {
                    let _ = check.kill();
                    let _ = check.wait();
                    return false;
                }
            }
        }
    }
}

fn is_administrator(uid: Uid, gid: Gid) -> bool {
    let Ok(Some(user)) = User::from_uid(uid) else {
        return false;
    };
    let Ok(name) = CString::new(user.name) else {
        return false;
    };
    let groups = getgrouplist(&name, gid).unwrap_or_default();
    ADMINISTRATORS.iter().any(|name| {
        let group = Group::from_name(name).ok().flatten();
        group.is_some_and(|group| groups.contains(&group.gid))
    })
}

/// When a process began, in the kernel's ticks.
fn started(pid: i32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before the last bracket may hold anything.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_has_a_start_time() {
        assert!(started(std::process::id() as i32).is_some_and(|ticks| ticks > 0));
        assert_eq!(started(-1), None);
    }

    #[test]
    fn nobody_is_not_an_administrator() {
        let nobody = Caller::new(65534, 65534, None);
        assert!(!nobody.administrator);
        assert_eq!(nobody.administers(None).unwrap_err().code, "notAllowed");
        assert_eq!(
            nobody.confirms(CONNECT, &[]).unwrap_err().code,
            "notConfirmed"
        );
    }
}
