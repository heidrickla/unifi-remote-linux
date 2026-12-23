//! The two standing connections of a site: to its console while that is on this network, which says
//! at once when something changed, and to UniFi's cloud, over which others reach this computer.

use crate::{
    core::{Core, LONG, spawn},
    signal::{Signal, lock},
};
use account::{Account, Kind, Owner, SiteId};
use cloud::{Address, Event, SiteLink, Waker};
use proto::IceServer;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Sender, channel},
    },
    thread::sleep,
    time::{Duration, Instant},
};

const TRIES: u32 = 3;
/// A connection that held this long was a good one.
const GOOD: Duration = Duration::from_secs(60);
const FLUSH: Duration = Duration::from_secs(3);

struct Link {
    account: Arc<Account>,
    site: SiteId,
    stopped: AtomicBool,
    /// Another network or a new sign-in: try again now.
    again: Signal,
    waker: Mutex<Option<Waker>>,
    cloud: Mutex<Cloud>,
    /// Until the thread of this connection sends it.
    outbox: Mutex<Vec<Mail>>,
    /// What helps a viewer and this computer find each other. It comes with the connection's keys.
    ice: Mutex<Vec<IceServer>>,
}

enum Mail {
    ToViewer(Address, String),
    /// Says that everything before it is on its way.
    Mark(Sender<()>),
}

#[derive(Default)]
struct Cloud {
    up: bool,
    /// Why nothing is tried any more.
    stopped: Option<String>,
}

impl Link {
    fn wake(&self) {
        self.again.raise();
        if let Some(waker) = lock(&self.waker).as_ref() {
            waker.wake();
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
pub struct Links {
    all: Mutex<BTreeMap<(Owner, SiteId), Arc<Link>>>,
}

impl Links {
    pub fn restore(&self, core: &Arc<Core>, owner: Owner, account: &Arc<Account>, site: &SiteId) {
        let mut all = lock(&self.all);
        let key = (owner, site.clone());
        if let Some(link) = all.get(&key) {
            link.wake();
            return;
        }
        let link = Arc::new(Link {
            account: account.clone(),
            site: site.clone(),
            stopped: AtomicBool::new(false),
            again: Signal::default(),
            waker: Mutex::default(),
            cloud: Mutex::default(),
            outbox: Mutex::default(),
            ice: Mutex::default(),
        });
        all.insert(key, link.clone());
        drop(all);
        let status = account.status().into_iter().find(|one| one.site == *site);
        let listening = link.clone();
        let mut started = spawn("console", move || listen(&listening));
        // A single console has no messages in the cloud.
        if status.is_some_and(|status| status.kind == Kind::Organization) {
            let core = core.clone();
            started = started.and(spawn("cloud", move || keep(&core, owner, &link)));
        }
        if let Err(error) = started {
            log::error!("a thread could not be started: {error}");
        }
    }

    pub fn take_down(&self, owner: Owner, site: &SiteId) {
        let link = lock(&self.all).remove(&(owner, site.clone()));
        if let Some(link) = link {
            link.stopped.store(true, Ordering::Relaxed);
            link.wake();
        }
    }

    /// For an account that is locked.
    pub fn take_all_down(&self, owner: Owner) {
        let sites: Vec<_> = {
            let all = lock(&self.all);
            let own = all.keys().filter(|(one, _)| *one == owner);
            own.map(|(_, site)| site.clone()).collect()
        };
        for site in sites {
            self.take_down(owner, &site);
        }
    }

    pub fn network_changed(&self) {
        for link in lock(&self.all).values() {
            link.wake();
        }
    }

    fn find(&self, owner: Owner, site: &SiteId) -> Option<Arc<Link>> {
        lock(&self.all).get(&(owner, site.clone())).cloned()
    }

    /// Sends to a viewer as soon as the connection's thread gets to it.
    pub fn publish(&self, owner: Owner, site: &SiteId, to: Address, message: String) {
        self.post(owner, site, Mail::ToViewer(to, message));
    }

    /// Waits for what was published before, but not for long.
    pub fn flush(&self, owner: Owner, site: &SiteId) {
        let (mark, seen) = channel();
        self.post(owner, site, Mail::Mark(mark));
        let _ = seen.recv_timeout(FLUSH);
    }

    fn post(&self, owner: Owner, site: &SiteId, mail: Mail) {
        if let Some(link) = self.find(owner, site) {
            lock(&link.outbox).push(mail);
            if let Some(waker) = lock(&link.waker).as_ref() {
                waker.wake();
            }
        }
    }

    pub fn ice_servers(&self, owner: Owner, site: &SiteId) -> Vec<IceServer> {
        let link = self.find(owner, site);
        link.map_or(Vec::new(), |link| lock(&link.ice).clone())
    }

    pub fn status(&self, owner: Owner, site: &SiteId) -> Value {
        let Some(link) = self.find(owner, site) else {
            return Value::Null;
        };
        let cloud = lock(&link.cloud);
        json!({"up": cloud.up, "problem": cloud.stopped})
    }
}

/// The thread that listens to the console: three tries, then again when something changed.
fn listen(link: &Link) {
    let mut left = TRIES;
    while !link.is_stopped() {
        let seen = link.again.now();
        let began = Instant::now();
        if let Err(error) = link.account.listen_to_console(&link.site) {
            log::debug!("listening to the console of {}: {error}", link.site);
        }
        left = match began.elapsed() >= GOOD {
            true => TRIES,
            false => left - 1,
        };
        if left > 0 {
            sleep(Duration::from_secs(1));
            continue;
        }
        while link.again.now() == seen && !link.is_stopped() {
            link.again.wait(seen, LONG);
        }
        // A network that has just come is not ready at once.
        sleep(Duration::from_secs(5));
        left = TRIES;
    }
}

/// The thread of the connection to the cloud.
fn keep(core: &Arc<Core>, owner: Owner, link: &Link) {
    let made = SiteLink::new(link.account.clone(), core.platform(), link.site.clone());
    let mut way = match made {
        Ok(way) => way,
        Err(error) => {
            lock(&link.cloud).stopped = Some(error.to_string());
            return;
        }
    };
    *lock(&link.waker) = Some(way.waker());
    let mut seen = link.again.now();
    while !link.is_stopped() {
        for event in way.poll(LONG) {
            let cloud = match event {
                Event::Up => Cloud {
                    up: true,
                    stopped: None,
                },
                Event::Down => Cloud::default(),
                Event::Stopped(error) => {
                    log::warn!("the cloud of {} cannot be used: {error}", link.site);
                    Cloud {
                        up: false,
                        stopped: Some(error.to_string()),
                    }
                }
                Event::Message { from, payload } => {
                    let from = (link.site.clone(), from);
                    core.sharing.message(core, owner, from, payload);
                    continue;
                }
            };
            let up = cloud.up;
            let before = std::mem::replace(&mut *lock(&link.cloud), cloud);
            if before.up != up {
                log::info!("the cloud of {} is up: {up}", link.site);
            }
            core.sharing.signal(core, owner, &link.site, up);
            core.changed.raise();
        }
        *lock(&link.ice) = way.ice_servers().into_iter().map(usable).collect();
        let mail = std::mem::take(&mut *lock(&link.outbox));
        for one in mail {
            match one {
                Mail::ToViewer(to, message) => {
                    if !way.publish(&to, message.as_bytes()) {
                        log::info!("a message for a viewer at {} could not be sent", link.site);
                    }
                }
                Mail::Mark(mark) => drop(mark.send(())),
            }
        }
        let now = link.again.now();
        if now != seen {
            seen = now;
            way.try_now();
        }
    }
}

fn usable(server: cloud::IceServer) -> IceServer {
    IceServer {
        urls: server.urls,
        username: Some(server.username),
        credential: Some(proto::Secret(server.credential.expose().into())),
    }
}
