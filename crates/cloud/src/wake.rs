//! Waiting for a connection and for other threads at the same time.

use crate::error::{Error, Result};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
    time::Duration,
};

/// Ends a wait from another thread. One that comes before the wait counts for it.
#[derive(Clone, Debug)]
pub struct Waker(Arc<UnixStream>);

impl Waker {
    pub fn wake(&self) {
        // A full pipe means that a wake is waiting already.
        let _ = (&*self.0).write(&[1]);
    }
}

#[derive(Debug)]
pub(crate) struct Waiter {
    from: UnixStream,
    waker: Waker,
}

impl Waiter {
    pub fn new() -> Result<Self> {
        let pair = || {
            let (from, to) = UnixStream::pair()?;
            from.set_nonblocking(true)?;
            to.set_nonblocking(true)?;
            Ok((from, to))
        };
        let (from, to) = pair().map_err(|_: std::io::Error| Error::Internal("no socket pair"))?;
        let waker = Waker(Arc::new(to));
        Ok(Self { from, waker })
    }

    pub fn waker(&self) -> Waker {
        self.waker.clone()
    }

    /// Returns when `also` has something to read, on a wake, or after `limit`.
    pub fn wait(&mut self, also: Option<BorrowedFd>, limit: Duration) {
        let mut all = vec![PollFd::new(self.from.as_fd(), PollFlags::POLLIN)];
        all.extend(also.map(|fd| PollFd::new(fd, PollFlags::POLLIN)));
        // Rounded up, or the last part of a millisecond would be spent in a busy loop.
        let ms = limit.as_nanos().div_ceil(1_000_000);
        let ms = i32::try_from(ms).unwrap_or(i32::MAX);
        let limit = PollTimeout::try_from(ms).unwrap_or(PollTimeout::MAX);
        if let Err(error) = poll(&mut all, limit)
            && error != Errno::EINTR
        {
            log::error!("cannot wait: {error}");
        }
        let mut spent = [0; 64];
        loop {
            match self.from.read(&mut spent) {
                Ok(length) if length == spent.len() => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                _ => return,
            }
        }
    }
}
