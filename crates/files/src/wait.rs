//! Doing things that may never end, for a limited time.

use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// Runs `work` on a thread of its own and gives up waiting after `limit`. The thread then ends by
/// itself when the kernel gives up.
pub fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (to, from) = mpsc::channel();
    thread::spawn(move || to.send(work()));
    from.recv_timeout(limit).ok()
}

/// A program that is running, and what it has said so far.
pub struct Running {
    pub child: Child,
    said: mpsc::Receiver<Vec<u8>>,
    pub text: String,
    end: Instant,
}

impl Running {
    /// Starts a program whose messages are not translated.
    pub fn start(command: &mut Command, limit: Duration) -> io::Result<Self> {
        let mut child = command
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (to, said) = mpsc::channel();
        let pipes: [Option<Box<dyn Read + Send>>; 2] = [
            child.stdout.take().map(|pipe| Box::new(pipe) as _),
            child.stderr.take().map(|pipe| Box::new(pipe) as _),
        ];
        for mut pipe in pipes.into_iter().flatten() {
            let to = to.clone();
            thread::spawn(move || {
                let mut piece = [0; 1024];
                while let Ok(length @ 1..) = pipe.read(&mut piece) {
                    if to.send(piece[..length].to_vec()).is_err() {
                        return;
                    }
                }
            });
        }
        Ok(Self {
            child,
            said,
            text: String::new(),
            end: Instant::now() + limit,
        })
    }

    /// Waits a moment for more text. False when the program will say nothing more.
    pub fn listen(&mut self) -> bool {
        match self.said.recv_timeout(Duration::from_millis(50)) {
            Ok(piece) => self.text.push_str(&String::from_utf8_lossy(&piece)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
        }
        true
    }

    pub fn is_late(&self) -> bool {
        Instant::now() >= self.end
    }

    /// The program's end, or `None` when it took too long and was stopped.
    pub fn finish(mut self) -> Option<(ExitStatus, String)> {
        drop(self.child.stdin.take());
        loop {
            let open = self.listen();
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    while self.listen() && !self.is_late() {}
                    return Some((status, self.text));
                }
                Ok(None) if !self.is_late() => {
                    if !open {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
                _ => {
                    self.stop();
                    return None;
                }
            }
        }
    }

    /// Kills the program without waiting for it: one that hangs in the kernel ends later.
    pub fn stop(mut self) {
        let _ = self.child.kill();
        thread::spawn(move || self.child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_waits_longer_than_asked() {
        let start = Instant::now();
        let short = Duration::from_millis(200);
        assert_eq!(
            within(short, || thread::sleep(Duration::from_secs(3))),
            None
        );
        assert_eq!(within(short, || 7), Some(7));
        let sleeping = Running::start(Command::new("sleep").arg("3"), short).unwrap();
        assert!(sleeping.finish().is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
        let said = Running::start(
            Command::new("sh").args(["-c", "echo a; echo b >&2; exit 3"]),
            Duration::from_secs(5),
        );
        let (status, text) = said.unwrap().finish().unwrap();
        assert_eq!(status.code(), Some(3));
        assert!(text.contains('a') && text.contains('b'), "{text}");
    }
}
