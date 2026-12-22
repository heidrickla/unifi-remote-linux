//! The connection a signed-in site keeps open, so that a viewer can ask for the screen.

use crate::{
    broker::{Broker, Message},
    error::{Error, Result},
    pass::{self, IceServer, Pass},
    wake::{Waiter, Waker},
};
use account::{Account, Platform, SiteId};
use std::{
    collections::VecDeque,
    os::fd::AsFd,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

const TOPIC: &str = "peer/+/screenshare/+/forwarded";
/// So long before the keys expire there is a new connection.
const RENEW_BEFORE_MS: i64 = 10 * 60 * 1000;
const FIRST_WAIT: Duration = Duration::from_secs(10);
const LONGEST_WAIT: Duration = Duration::from_secs(300);
/// While one connection takes over from another, the broker gives a message to both.
const TAKEOVER: Duration = Duration::from_secs(5);
const REMEMBERED: usize = 64;
const MAX_ID: usize = 128;

/// One request of one viewer.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address {
    pub peer: String,
    pub request: String,
}

impl Address {
    /// From `client/<identity>/peer/<peer>/screenshare/<request>/forwarded`.
    fn from_topic(topic: &str, identity: &str) -> Option<Self> {
        let rest = topic.strip_prefix("client/")?.strip_prefix(identity)?;
        let mut parts = rest.strip_prefix("/peer/")?.split('/');
        let (peer, share, request, end) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let plain = |id: &str| {
            (1..=MAX_ID).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !b"+#".contains(&b))
        };
        let good = share == "screenshare"
            && end == "forwarded"
            && parts.next().is_none()
            && plain(peer)
            && plain(request);
        good.then(|| Self {
            peer: peer.into(),
            request: request.into(),
        })
    }

    fn topic(&self) -> String {
        format!("peer/{}/screenshare/{}", self.peer, self.request)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Messages can come and go.
    Up,
    /// They cannot. The next connection is made by itself.
    Down,
    /// Something has to change before another try makes sense; then call [`SiteLink::try_now`].
    Stopped(Error),
    Message {
        from: Address,
        payload: Vec<u8>,
    },
}

/// Keeps one connection for one site, on the thread that calls [`SiteLink::poll`].
pub struct SiteLink {
    account: Arc<Account>,
    platform: Arc<dyn Platform>,
    site: SiteId,
    live: Option<Live>,
    attempt: Option<mpsc::Receiver<Result<Broker>>>,
    /// When to connect next, or `None` until something changes.
    next: Option<Duration>,
    wait: Duration,
    recent: VecDeque<(Duration, Message)>,
    taken_over: Option<Duration>,
    waiter: Waiter,
}

struct Live {
    broker: Broker,
    renew_at: i64,
}

impl SiteLink {
    pub fn new(account: Arc<Account>, platform: Arc<dyn Platform>, site: SiteId) -> Result<Self> {
        Ok(Self {
            next: Some(platform.uptime()),
            account,
            platform,
            site,
            live: None,
            attempt: None,
            wait: FIRST_WAIT,
            recent: VecDeque::new(),
            taken_over: None,
            waiter: Waiter::new()?,
        })
    }

    /// Ends a [`SiteLink::poll`] from another thread.
    pub fn waker(&self) -> Waker {
        self.waiter.waker()
    }

    /// After a network change, a resume or a new credential: connects at once, and leaves the
    /// connection there is only when the new one stands.
    pub fn try_now(&mut self) {
        self.attempt = None;
        self.wait = FIRST_WAIT;
        self.next = Some(self.platform.uptime());
    }

    pub fn is_up(&self) -> bool {
        self.live.is_some()
    }

    /// Servers for the picture's own connection. They come with the keys.
    pub fn ice_servers(&self) -> Vec<IceServer> {
        let live = self.live.as_ref();
        live.map_or(Vec::new(), |live| live.broker.pass.ice.clone())
    }

    /// Sends to a viewer. False when it cannot be sent now.
    pub fn publish(&mut self, to: &Address, payload: &[u8]) -> bool {
        let live = self.live.as_mut();
        live.is_some_and(|live| live.broker.publish(&to.topic(), payload).is_ok())
    }

    /// Waits until something happens, a waker is used or `limit` is over, and does what is due.
    pub fn poll(&mut self, limit: Duration) -> Vec<Event> {
        let mut events = self.work();
        if events.is_empty() {
            let limit = limit.min(self.until_due());
            let fd = self.live.as_ref().map(|live| live.broker.as_fd());
            self.waiter.wait(fd, limit);
            events = self.work();
        }
        events
    }

    fn until_due(&self) -> Duration {
        let (now, wall) = (self.platform.uptime(), self.platform.wall_ms());
        let retry = self.next.filter(|_| self.attempt.is_none());
        let check = self.live.as_ref().map(|live| live.broker.next_check());
        let due = retry.into_iter().chain(check).min();
        let due = due.map_or(LONGEST_WAIT, |due| due.saturating_sub(now));
        let ends = self.live.as_ref().map(|live| {
            let next = match self.next {
                None if self.attempt.is_none() => live.renew_at,
                _ => live.broker.pass.expires_at,
            };
            Duration::from_millis(u64::try_from(next - wall).unwrap_or(0))
        });
        due.min(ends.unwrap_or(LONGEST_WAIT))
    }

    fn work(&mut self) -> Vec<Event> {
        let (now, wall) = (self.platform.uptime(), self.platform.wall_ms());
        let mut events = Vec::new();
        // Whoever is signed out or whose sign-in has ended is not reached any more, at once.
        if let Err(error) = self.account.credential(&self.site) {
            self.attempt = None;
            let had_plans = self.next.take().is_some();
            if self.live.take().is_some() {
                events.push(Event::Down);
                events.push(Event::Stopped(error.into()));
            } else if had_plans {
                events.push(Event::Stopped(error.into()));
            }
            return events;
        }
        self.read(now, &mut events);
        self.take_attempt(now, wall, &mut events);
        if let Some(live) = &mut self.live {
            let expired = wall >= live.broker.pass.expires_at;
            if expired || live.broker.check(now).is_err() {
                self.lose(now, &mut events);
            } else if self.next.is_none() && self.attempt.is_none() && wall >= live.renew_at {
                self.next = Some(now);
            }
        }
        if self.attempt.is_none() && self.next.is_some_and(|at| at <= now) {
            self.start();
        }
        events
    }

    fn read(&mut self, now: Duration, events: &mut Vec<Event>) {
        while let Some(live) = &mut self.live {
            let message = match live.broker.receive(now) {
                Ok(Some(message)) => message,
                Ok(None) => return,
                Err(_) => return self.lose(now, events),
            };
            let Some(from) = Address::from_topic(&message.topic, &live.broker.pass.identity) else {
                log::debug!("a message on a topic of no use was dropped");
                continue;
            };
            let payload = message.payload.clone();
            if !self.seen_before(now, message) {
                events.push(Event::Message { from, payload });
            }
        }
    }

    /// Whether the connection before this one brought the same message already.
    fn seen_before(&mut self, now: Duration, message: Message) -> bool {
        if self.taken_over.is_some_and(|at| now < at + TAKEOVER) {
            let same = |(_, old): &(Duration, Message)| {
                old.topic == message.topic && old.payload == message.payload
            };
            if let Some(at) = self.recent.iter().position(same) {
                self.recent.remove(at);
                return true;
            }
            return false;
        }
        self.recent.retain(|(at, _)| now < *at + TAKEOVER);
        if self.recent.len() == REMEMBERED {
            self.recent.pop_front();
        }
        self.recent.push_back((now, message));
        false
    }

    fn lose(&mut self, now: Duration, events: &mut Vec<Event>) {
        if self.live.take().is_some() {
            events.push(Event::Down);
            // The first try after a connection that worked needs no wait.
            if self.attempt.is_none() && self.next.is_none() {
                self.next = Some(now);
            }
        }
    }

    fn start(&mut self) {
        let (to, from) = mpsc::channel();
        self.attempt = Some(from);
        self.next = None;
        let (account, platform) = (self.account.clone(), self.platform.clone());
        let (site, waker) = (self.site.clone(), self.waker());
        thread::spawn(move || {
            let _ = to.send(connect(&account, &platform, &site));
            waker.wake();
        });
    }

    fn take_attempt(&mut self, now: Duration, wall: i64, events: &mut Vec<Event>) {
        let Some(attempt) = &self.attempt else { return };
        let result = match attempt.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(Error::Internal("connecting failed")),
        };
        self.attempt = None;
        match result {
            Ok(broker) => {
                // What the old connection still holds comes first, and is not told twice.
                self.read(now, events);
                self.wait = FIRST_WAIT;
                self.next = None;
                let lasts = broker.pass.expires_at - wall;
                // Keys that last shorter than that are renewed halfway.
                let renew_at = broker.pass.expires_at - RENEW_BEFORE_MS.min(lasts / 2);
                if self.live.replace(Live { broker, renew_at }).is_some() {
                    self.recent.retain(|(at, _)| now < *at + TAKEOVER);
                    self.taken_over = Some(now);
                } else {
                    self.recent.clear();
                    self.taken_over = None;
                    events.push(Event::Up);
                }
                self.read(now, events);
            }
            Err(error) if error.passes() => {
                log::debug!("no connection for screen sharing: {error}");
                self.next = Some(now + self.wait);
                self.wait = (self.wait * 2).min(LONGEST_WAIT);
            }
            Err(error) => events.push(Event::Stopped(error)),
        }
    }
}

fn connect(account: &Account, platform: &Arc<dyn Platform>, site: &SiteId) -> Result<Broker> {
    let line = account.line(site)?;
    let credential = account.credential(site)?;
    let token = pass::organization_token(&line, &credential)?;
    let pass = Pass::new(&line, &token)?;
    let plain = site.0.chars().filter(char::is_ascii_alphanumeric);
    let name: String = plain.take(8).collect();
    Broker::connect(&line, platform.as_ref(), pass, &name, TOPIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_topics_of_this_identity_count() {
        let read = |topic: &str| Address::from_topic(topic, "eu:1");
        let good = read("client/eu:1/peer/p-1/screenshare/r-1/forwarded").unwrap();
        assert_eq!((good.peer.as_str(), good.request.as_str()), ("p-1", "r-1"));
        assert_eq!(good.topic(), "peer/p-1/screenshare/r-1");
        for topic in [
            "",
            "client/eu:2/peer/p-1/screenshare/r-1/forwarded",
            "client/eu:1/peer/p-1/screenshare/r-1",
            "client/eu:1/peer/p-1/screenshare/r-1/forwarded/x",
            "client/eu:1/peer//screenshare/r-1/forwarded",
            "client/eu:1/peer/+/screenshare/r-1/forwarded",
            "client/eu:1/peer/p 1/screenshare/r-1/forwarded",
            "client/eu:1/peer/p-1/other/r-1/forwarded",
            "client/eu:11/peer/p-1/screenshare/r-1/forwarded",
        ] {
            assert_eq!(read(topic), None, "{topic}");
        }
    }
}
