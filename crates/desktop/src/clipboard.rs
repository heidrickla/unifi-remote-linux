//! Clipboard text to and from the desktop, through pipes a program on the other end fills or empties.

use crate::Msg;
use crate::mutter::Remote;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// What the desktop's programs are offered; the first is the one read.
pub const TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// Password managers mark what they copy with this type.
const SECRET: &str = "x-kde-passwordManagerHint";
/// More than this is not sent: as JSON it could outgrow the largest message.
const LARGEST: usize = 2 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(5);

/// The type to read when the desktop's clipboard holds text meant to be shared.
pub fn readable(types: &[String]) -> Option<&'static str> {
    if types.iter().any(|offered| offered == SECRET) {
        return None;
    }
    TYPES
        .into_iter()
        .find(|wanted| types.iter().any(|offered| offered == wanted))
}

/// Reads the desktop's clipboard and passes the text on, all in the background.
pub fn fetch(remote: Remote, mime: &'static str, to: Sender<Msg>) {
    background("clipboard-read", move || {
        let text = remote
            .selection_read(mime)
            .and_then(|pipe| read(&mut pipe.into()));
        match text {
            Ok(Some(text)) => {
                // The main loop is gone only when the program is ending.
                let _ = to.send(Msg::Copied(text));
            }
            Ok(None) => eprintln!("the clipboard holds more than {LARGEST} bytes; not sent"),
            Err(error) => eprintln!("cannot read the clipboard: {error}"),
        }
    });
}

/// Answers a program that pastes the viewer's text.
pub fn deliver(remote: Remote, serial: u32, text: Arc<str>) {
    background("clipboard-write", move || {
        let written = remote
            .selection_write(serial)
            .and_then(|pipe| write(&mut pipe.into(), text.as_bytes()));
        if let Err(error) = &written {
            eprintln!("cannot hand over the clipboard: {error}");
        }
        if let Err(error) = remote.selection_written(serial, written.is_ok()) {
            eprintln!("cannot finish handing over the clipboard: {error}");
        }
    });
}

fn background(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(work) {
        eprintln!("cannot start {name}: {error}");
    }
}

/// The whole text, or `None` when there is too much of it.
fn read(pipe: &mut File) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let mut part = vec![0; 64 * 1024];
    loop {
        ready(pipe, PollFlags::IN)?;
        match pipe.read(&mut part)? {
            0 => break,
            count => bytes.extend_from_slice(&part[..count]),
        }
        if bytes.len() > LARGEST {
            return Ok(None);
        }
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn write(pipe: &mut File, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        ready(pipe, PollFlags::OUT)?;
        // A pipe that polls writable takes at least this much without blocking.
        let count = pipe.write(&bytes[..bytes.len().min(4096)])?;
        bytes = &bytes[count..];
    }
    Ok(())
}

fn ready(pipe: &File, what: PollFlags) -> io::Result<()> {
    let patience = Timespec {
        tv_sec: PATIENCE.as_secs() as i64,
        tv_nsec: 0,
    };
    match poll(
        &mut [PollFd::from_borrowed_fd(pipe.as_fd(), what)],
        Some(&patience),
    )? {
        0 => Err(io::ErrorKind::TimedOut.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn text_is_read_and_passwords_are_not() {
        assert_eq!(readable(&types(&["image/png"])), None);
        assert_eq!(
            readable(&types(&["text/plain", "text/plain;charset=utf-8"])),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(readable(&types(&["text/plain", SECRET])), None);
    }

    #[test]
    fn long_text_goes_through_a_pipe_and_too_long_text_does_not() {
        for (length, whole) in [(300_000, true), (LARGEST * 2, false)] {
            let (from, to) = rustix::pipe::pipe().unwrap();
            let text = "é".repeat(length / 2 + 1);
            let sent = text.clone();
            let writer = std::thread::spawn(move || write(&mut to.into(), sent.as_bytes()));
            let mut from = File::from(from);
            let read = read(&mut from).unwrap();
            drop(from);
            assert_eq!(read.as_deref(), whole.then_some(text.as_str()));
            assert_eq!(writer.join().unwrap().is_ok(), whole);
        }
    }
}
