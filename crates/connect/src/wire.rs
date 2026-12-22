//! One JSON object a line, both ways, as docs/control.md describes it.

use crate::caller::Refusal;
use serde::Serialize;
use serde_json::{Map, Value};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

/// The longest line this program takes from its own service, which lists whole workspaces.
const MOST: usize = 4 * 1024 * 1024;

pub struct Lines {
    from: BufReader<UnixStream>,
    most: usize,
}

impl Lines {
    /// For the end that anyone may talk to.
    pub fn from_anyone(stream: UnixStream) -> Self {
        Self::new(stream, proto::strict::MAX_MESSAGE)
    }

    pub fn from_the_service(stream: UnixStream) -> Self {
        Self::new(stream, MOST)
    }

    fn new(stream: UnixStream, most: usize) -> Self {
        let from = BufReader::new(stream);
        Self { from, most }
    }

    pub fn stream(&self) -> &UnixStream {
        self.from.get_ref()
    }

    /// The next line, or `None` at the end.
    pub fn read(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        let most = self.most as u64 + 1;
        let read = (&mut self.from).take(most).read_line(&mut line)?;
        if read > 0 && !line.ends_with('\n') {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a cut line"));
        }
        Ok((read > 0).then_some(line))
    }

    pub fn write(&self, value: &impl Serialize) -> io::Result<()> {
        write(self.stream(), value)
    }

    /// Asks and waits for the answer.
    pub fn ask(&mut self, request: &impl Serialize) -> io::Result<Map<String, Value>> {
        self.write(request)?;
        self.answer()
    }

    pub fn answer(&mut self) -> io::Result<Map<String, Value>> {
        let line = self.read()?.ok_or(io::ErrorKind::UnexpectedEof)?;
        Ok(serde_json::from_str(&line)?)
    }

    pub fn limit(&self, limit: Option<Duration>) -> io::Result<()> {
        self.stream().set_read_timeout(limit)
    }
}

pub fn write(mut stream: &UnixStream, value: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    stream.write_all(line.as_bytes())
}

/// `{"ok": true}` with what it is about, or `{"ok": false}` with why not.
pub fn answer(result: Result<Map<String, Value>, Refusal>) -> Map<String, Value> {
    let (ok, mut answer) = match result {
        Ok(answer) => (true, answer),
        Err(refusal) => {
            let mut answer = refusal.more;
            answer.insert("error".into(), refusal.code.into());
            answer.insert("message".into(), refusal.words.into());
            (false, answer)
        }
    };
    answer.insert("ok".into(), ok.into());
    answer
}

/// An answer with one thing in it.
pub fn with(name: &str, value: impl Serialize) -> Map<String, Value> {
    let value = serde_json::to_value(value).unwrap_or_default();
    Map::from_iter([(name.to_owned(), value)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_whole_and_within_bounds() {
        let (near, far) = UnixStream::pair().unwrap();
        let (mut near, far) = (Lines::from_anyone(near), Lines::from_the_service(far));
        far.write(&with("command", "status")).unwrap();
        assert_eq!(near.answer().unwrap()["command"], "status");
        let long = with("x", "y".repeat(proto::strict::MAX_MESSAGE));
        // More than the socket holds, so somebody has to read meanwhile.
        let writer = std::thread::spawn(move || {
            let _ = far.write(&long);
        });
        assert_eq!(near.read().unwrap_err().kind(), io::ErrorKind::InvalidData);
        drop(near);
        writer.join().unwrap();
    }

    #[test]
    fn a_refusal_carries_what_a_program_needs() {
        let refusal = Refusal::new("inUse", "eth0 is connected.").with("interface", "eth0");
        let answer = answer(Err(refusal));
        assert_eq!(
            Value::Object(answer),
            serde_json::json!({"ok": false, "error": "inUse", "message": "eth0 is connected.",
                "interface": "eth0"})
        );
    }
}
