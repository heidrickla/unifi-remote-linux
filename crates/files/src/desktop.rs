//! Mounts in a person's desktop session, by GVFS through its `gio` program. Runs as that person.

use crate::{
    drive::Drive,
    error::{Error, Result},
    mounts::Record,
    wait::Running,
};
use std::{io, io::Write, net::Ipv4Addr, process::Command, time::Duration};

/// The address that file managers show and open.
pub fn uri(drive: &Drive, address: Ipv4Addr) -> String {
    let port = match drive.port {
        445 => String::new(),
        port => format!(":{port}"),
    };
    format!(
        "smb://{}@{address}{port}/{}",
        encode(&drive.user),
        encode(&drive.share)
    )
}

fn encode(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    let letter = |b| match plain(b) {
        true => char::from(b).to_string(),
        false => format!("%{b:02X}"),
    };
    text.bytes().map(letter).collect()
}

fn decode(text: &str) -> String {
    let mut parts = text.split('%');
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let code = part
            .get(..2)
            .and_then(|code| u8::from_str_radix(code, 16).ok());
        bytes.extend(code.or(Some(b'%')));
        bytes.extend(part[if code.is_some() { 2 } else { 0 }..].bytes());
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn gio(words: &[&str], limit: u64) -> Result<Running> {
    Running::start(Command::new("gio").args(words), Duration::from_secs(limit)).map_err(|error| {
        match error.kind() {
            io::ErrorKind::NotFound => Error::NeedsPackage("libglib2.0-bin (or glib2)"),
            kind => Error::System(kind.to_string()),
        }
    })
}

/// Everything that is mounted in the session, the person's own mounts among them.
fn mounted() -> Result<Vec<String>> {
    let (_, text) = gio(&["mount", "-l"], 10)?.finish().ok_or(Error::TimedOut)?;
    Ok(uris(&text))
}

fn uris(text: &str) -> Vec<String> {
    let shown = text
        .lines()
        .filter_map(|line| line.split_once(" -> ")?.1.split(' ').next());
    shown.map(|uri| decode(uri.trim_end_matches('/'))).collect()
}

/// GVFS writes names its own way, and SMB does not tell upper from lower case.
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub fn is_present(record: &Record) -> Result<bool> {
    let wanted = decode(&record.target);
    Ok(mounted()?.iter().any(|there| same(there, &wanted)))
}

pub fn mount(uri: &str, drive: &Drive) -> Result<()> {
    let mut running = gio(&["mount", uri], 40)?;
    let mut answered = 0;
    let mut asked = false;
    // The program asks on its output for what GVFS wants to know and reads the answers line by
    // line. A second question for the password means that the first was not accepted.
    loop {
        let open = running.listen();
        let question = running.text[answered..].to_owned();
        let answer = if question.ends_with("Password: ") {
            if asked {
                running.stop();
                return Err(Error::Refused);
            }
            asked = true;
            Some(drive.password.expose())
        } else if question.ends_with("]: ") && question.contains("User [") {
            Some(drive.user.as_str())
        } else if question.ends_with("]: ") {
            Some("")
        } else {
            None
        };
        if let (Some(answer), Some(pipe)) = (answer, &mut running.child.stdin) {
            answered = running.text.len();
            if writeln!(pipe, "{answer}").is_err() {
                break;
            }
        }
        if !open {
            break;
        }
        if running.is_late() {
            running.stop();
            return Err(Error::TimedOut);
        }
    }
    let (status, text) = running.finish().ok_or(Error::TimedOut)?;
    if status.success() {
        return Ok(());
    }
    // Only what `gio` itself says is certain to be in English.
    Err(
        if text.contains("not supported") || text.contains("implement mount") {
            Error::NeedsPackage("gvfs-backends (or gvfs-smb)")
        } else {
            Error::System("GVFS did not connect it".into())
        },
    )
}

pub fn answers(record: &Record, limit: Duration) -> bool {
    let words = ["info", "--filesystem", &record.target];
    let done = gio(&words, limit.as_secs()).ok().and_then(Running::finish);
    done.is_some_and(|(status, _)| status.success())
}

pub fn unmount(record: &Record, anyway: bool) -> Result<()> {
    // GVFS first ends what waits for a drive that is gone, which took 20 seconds when measured.
    let done = gio(&["mount", "-u", &record.target], 30)?.finish();
    if !is_present(record)? {
        return Ok(());
    }
    if anyway {
        let _ = gio(&["mount", "-u", "-f", &record.target], 10)?.finish();
        if !is_present(record)? {
            return Ok(());
        }
    }
    Err(if done.is_some() {
        Error::Busy
    } else {
        Error::TimedOut
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_written_and_read_back() {
        let text = "Drive(0): x\nMount(0): shared docs on 10.0.0.1 -> smb://pat@10.0.0.1/shared%20docs/\n  \
            Type: GProxyShadowMount\n";
        let there = uris(text);
        assert_eq!(there, ["smb://pat@10.0.0.1/shared docs"]);
        assert!(same(&decode("smb://pat@10.0.0.1/Shared%20Docs"), &there[0]));
        assert_eq!(encode("a b@c/ü%"), "a%20b%40c%2F%C3%BC%25");
        assert_eq!(decode("%C3%BC%zz%"), "ü%zz%");
    }
}
