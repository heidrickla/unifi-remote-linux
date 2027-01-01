//! Frames can wait briefly for the network. Input and clipboard share the source socket,
//! so the reader must never wait for space in the video queue.

use crate::{screen::Shown, store::Priority};
use source::Command;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError, Weak, mpsc::Sender},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout_at},
};

const RETRY: Duration = Duration::from_millis(500);

/// A single wake-up covers all changes until the sender gets back to the queue.
#[derive(Clone)]
pub struct Feed {
    queue: Arc<Mutex<Queue>>,
    wake: mpsc::Sender<()>,
}

pub struct Frames {
    queue: Arc<Mutex<Queue>>,
    wake: mpsc::Receiver<()>,
}

pub enum Next {
    Frame(Shown),
    Reset,
}

pub fn channel(priority: Priority) -> (Feed, Frames) {
    let (wake, receiver) = mpsc::channel(1);
    let queue = Arc::new(Mutex::new(Queue::new(priority)));
    (
        Feed {
            queue: queue.clone(),
            wake,
        },
        Frames {
            queue,
            wake: receiver,
        },
    )
}

impl Feed {
    #[cfg(target_os = "linux")]
    pub fn priority(&self) -> Priority {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .priority
    }

    fn change(&self, change: impl FnOnce(&mut Queue)) {
        change(&mut self.queue.lock().unwrap_or_else(PoisonError::into_inner));
        let _ = self.wake.try_send(());
    }

    /// Do not hold the source open after its owner has stopped it.
    pub fn select(&self, source: u32, commands: Weak<Sender<Command>>) {
        self.change(|q| {
            let previous = q.commands.is_some();
            *q = Queue {
                source,
                commands: Some(commands),
                reset: previous,
                ..Queue::new(q.priority)
            };
        });
    }

    pub fn push(&self, shown: Shown) {
        self.change(|q| q.push(shown, Instant::now()));
    }

    /// Viewer feedback shares the same request and retry clock as sender recovery.
    pub fn refresh(&self) {
        self.change(|q| {
            // A decoder that asked for a refresh cannot use queued deltas. Keeping
            // them flowing would also keep a busy stream from ever reaching retry().
            if !q.broken
                && q.pending
                    .front()
                    .is_none_or(|(_, shown)| !shown.frame.keyframe)
            {
                q.gap();
            }
        });
    }
}

impl Frames {
    pub async fn next(&mut self) -> Option<Next> {
        loop {
            let deadline = {
                let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                let now = Instant::now();
                if let Some(next) = q.take(now) {
                    return Some(next);
                }
                q.retry(now)
            };
            match deadline {
                Some(at) => match timeout_at(at, self.wake.recv()).await {
                    Ok(wake) => wake?,
                    Err(_) => continue,
                },
                None => self.wake.recv().await?,
            }
        }
    }
}

struct Queue {
    priority: Priority,
    source: u32,
    commands: Option<Weak<Sender<Command>>>,
    // The console and desktop timestamps do not use the same clock.
    pending: VecDeque<(Instant, Shown)>,
    reset: bool,
    broken: bool,
    last_request: Option<Instant>,
}

impl Queue {
    fn new(priority: Priority) -> Self {
        Self {
            priority,
            source: 0,
            commands: None,
            pending: VecDeque::new(),
            reset: false,
            broken: false,
            last_request: None,
        }
    }

    fn budget(&self) -> Duration {
        Duration::from_millis(match self.priority {
            Priority::Latency => 80,
            Priority::Balanced => 180,
            Priority::Quality => 350,
        })
    }

    /// A lost delta invalidates the rest of its chain. Skip them before assigning RTP numbers.
    fn gap(&mut self) {
        log::debug!("video recovery: reset ({} waiting)", self.pending.len());
        self.pending.clear();
        self.broken = true;
        self.reset = true;
    }

    fn push(&mut self, shown: Shown, now: Instant) {
        if shown.source != self.source {
            return;
        }
        if shown.frame.keyframe {
            if self.broken {
                log::debug!("video recovery: keyframe received");
            }
            self.pending.clear();
            self.broken = false;
        } else if self.broken {
            return;
        } else if self.pending.len() == 2 {
            self.gap();
            return;
        }
        self.pending.push_back((now, shown));
    }

    fn take(&mut self, now: Instant) -> Option<Next> {
        if self
            .pending
            .front()
            .is_some_and(|(at, _)| now - *at >= self.budget())
        {
            self.gap();
        }
        if std::mem::take(&mut self.reset) {
            return Some(Next::Reset);
        }
        self.pending
            .pop_front()
            .map(|(_, shown)| Next::Frame(shown))
    }

    /// Request only when ready to send again. A lost request must recover even on a still screen.
    fn retry(&mut self, now: Instant) -> Option<Instant> {
        if !self.broken {
            return None;
        }
        let commands = self.commands.as_ref()?.upgrade()?;
        if let Some(last) = self.last_request
            && now < last + RETRY
        {
            return Some(last + RETRY);
        }
        commands.send(Command::Keyframe).ok()?;
        log::debug!("video recovery: keyframe requested");
        self.last_request = Some(now);
        Some(now + RETRY)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::shown;
    use super::*;

    #[test]
    fn the_oldest_pending_frame_sets_the_deadline_in_each_mode() {
        let now = Instant::now();
        for (priority, ms) in [
            (Priority::Latency, 80),
            (Priority::Balanced, 180),
            (Priority::Quality, 350),
        ] {
            let mut q = Queue::new(priority);
            let end = now + Duration::from_millis(ms);
            q.push(shown(0, true, 1), now);
            assert!(matches!(
                q.take(end - Duration::from_millis(1)),
                Some(Next::Frame(_))
            ));
            q.push(shown(0, false, 2), end);
            let later = end + Duration::from_millis(ms);
            q.push(shown(0, false, 3), later);
            assert!(matches!(q.take(later), Some(Next::Reset)));
            assert!(q.take(later).is_none());
            assert!(q.broken);
        }
    }

    #[test]
    fn a_fresh_keyframe_before_retry_needs_no_duplicate_request() {
        let mut q = Queue::new(Priority::Balanced);
        let (tx, rx) = std::sync::mpsc::channel();
        let commands = Arc::new(tx);
        q.commands = Some(Arc::downgrade(&commands));
        let now = Instant::now();
        q.gap();
        q.push(shown(0, true, 1), now);
        assert!(matches!(q.take(now), Some(Next::Reset)));
        assert_eq!(q.retry(now), None);
        assert!(rx.try_recv().is_err());
        assert!(matches!(q.take(now), Some(Next::Frame(f)) if f.frame.keyframe));
    }

    #[test]
    fn overflow_discards_the_chain_and_retries_even_if_the_screen_stops_changing() {
        let now = Instant::now();
        let mut q = Queue::new(Priority::Balanced);
        let (tx, rx) = std::sync::mpsc::channel();
        let commands = Arc::new(tx);
        q.commands = Some(Arc::downgrade(&commands));
        q.push(shown(0, true, 1), now);
        q.push(shown(0, false, 2), now);
        q.push(shown(0, false, 3), now);
        assert!(matches!(q.take(now), Some(Next::Reset)));
        assert_eq!(q.retry(now), Some(now + RETRY));
        assert_eq!(rx.try_recv(), Ok(Command::Keyframe));
        for at in 4..100 {
            q.push(shown(0, false, at), now);
            assert!(q.take(now).is_none());
            assert_eq!(q.retry(now), Some(now + RETRY));
        }
        assert!(rx.try_recv().is_err());
        let later = now + RETRY;
        assert_eq!(q.retry(later), Some(later + RETRY));
        assert_eq!(rx.try_recv(), Ok(Command::Keyframe));
        q.push(shown(0, true, 100), later);
        q.push(shown(0, false, 101), later);
        assert!(matches!(q.take(later), Some(Next::Frame(f)) if f.frame.at == 100));
        assert!(matches!(q.take(later), Some(Next::Frame(f)) if f.frame.at == 101));
        assert_eq!(q.retry(later + RETRY), None);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn only_the_current_source_can_satisfy_or_receive_a_refresh() {
        let (feed, mut frames) = channel(Priority::Quality);
        let (tx, old) = std::sync::mpsc::channel();
        let first = Arc::new(tx);
        feed.select(1, Arc::downgrade(&first));
        feed.push(shown(1, true, 1));
        let (tx, rx) = std::sync::mpsc::channel();
        let second = Arc::new(tx);
        feed.select(2, Arc::downgrade(&second));
        feed.push(shown(1, true, 2));
        feed.push(shown(2, false, 3));
        for _ in 0..10 {
            feed.refresh();
        }
        assert!(matches!(frames.next().await, Some(Next::Reset)));
        let next = frames.next();
        tokio::pin!(next);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(next.as_mut().poll(cx).is_pending()))
                .await
        );
        assert_eq!(rx.try_recv(), Ok(Command::Keyframe));
        assert!(rx.try_recv().is_err() && old.try_recv().is_err());
        feed.push(shown(2, true, 4));
        feed.push(shown(2, true, 5));
        feed.refresh();
        feed.push(shown(1, true, 6));
        assert!(matches!(next.await, Some(Next::Frame(f)) if f.source == 2 && f.frame.at == 5));
        drop(second);
        assert_eq!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
    }
}
