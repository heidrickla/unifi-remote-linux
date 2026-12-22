//! The split VPN as a whole: a thread that follows the administrator's lists, keeps a tunnel to
//! each site they need, and sets the ways.
//!
//! Until the first site answers nothing changes on the machine. From then on every rule holds: what
//! belongs to a site that is away waits, and does not go around it.

use crate::{
    forward::{Forwarder, Names, PLACE, Server, Way as Asked, ask, ask_usual},
    message::{Answer, Found, Question},
    resources::Resource,
    rules::{Plan, Refused, SITES, can_connect},
    site::{Site, lock, measure},
    ways::{SPACE, Tunnel, Ways, choose, forget_connections, keep_connections},
};
use account::{Account, Caller, Credential, Owner, SiteId};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use vpn::{
    Changes, Dns, Linux, Phase, Reason, System,
    dns::{self, uses_resolved},
    kernel,
    plan::Device,
};

/// How often everything is looked at, also when nothing was heard.
const TICK: Duration = Duration::from_secs(5);
/// A person's first try may take this long.
const FIRST_TRY: Duration = Duration::from_secs(40);
/// A site that cannot be connected for a reason of its own is tried again after this.
const AGAIN: Duration = Duration::from_secs(30);
/// The ways through the sites are compared this often.
const MEASURE: Duration = Duration::from_secs(180);

/// What to connect. The service can keep it to connect again at the next start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub site: SiteId,
    /// 1280 to 1420; `None` for 1280.
    #[serde(default)]
    pub mtu: Option<u32>,
    /// Nobody is there: never ask for a sign-in, wait for the network, and keep trying.
    #[serde(default)]
    pub unattended: bool,
}

/// What may be shown to the owner. No secrets.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Status {
    pub phase: Phase,
    /// Why it is not connected, as a fixed name.
    pub reason: Option<&'static str>,
    /// The same and everything else worth knowing, in sentences.
    pub message: String,
    pub owner: Option<String>,
    pub site: Option<SiteId>,
    pub sites: Vec<SiteStatus>,
    /// Everything goes through the VPN, except what the administrator let out.
    pub all_traffic: bool,
    pub dns: Dns,
    /// Rules that are not followed here, and why.
    pub refused: Vec<Refused>,
    /// How many addresses of names have their way now.
    pub addresses: usize,
    pub resources: Vec<Resource>,
    /// Seconds since 1970, with MFA.
    pub session_ends_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SiteStatus {
    pub vpn: String,
    pub name: String,
    pub phase: Phase,
    pub reason: Option<&'static str>,
    pub server: Option<SocketAddr>,
    pub addresses: Vec<IpAddr>,
    /// How long its way takes, where several sites are compared.
    pub milliseconds: Option<u32>,
    pub received: u64,
    pub sent: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The phase or reason of the whole or of a site is another one.
    Changed { status: Box<Status> },
    /// Open this address in the owner's browser, or print it. The link it comes back with goes to
    /// [`Split::answer`].
    SignIn { owner: String, url: String },
    /// Offer [`Split::renew`]. Seconds since 1970.
    SessionEndsSoon { owner: String, ends_at: i64 },
}

/// One split VPN for the machine.
pub struct Split {
    running: Mutex<Option<Running>>,
    ended: Arc<Mutex<Option<Reason>>>,
    send: Sender<Event>,
    events: Mutex<Receiver<Event>>,
}

struct Running {
    all: Arc<All>,
    thread: Option<JoinHandle<()>>,
}

/// What the threads share.
struct All {
    account: Arc<Account>,
    owner: Owner,
    request: Request,
    stop: AtomicBool,
    linux: Linux,
    sites: Mutex<BTreeMap<String, Arc<Site>>>,
    ways: Mutex<Ways>,
    /// The kernel does not have the routes of `ways` yet.
    behind: AtomicBool,
    /// Traffic has its ways, and nothing goes around them.
    held: AtomicBool,
    dns: Mutex<Dns>,
}

/// Removes whatever an earlier run left behind. Safe to call at any time while no split VPN runs,
/// and what the unit calls when the service has died.
pub fn clean_up() -> Result<(), Reason> {
    // The names go first: systemd-resolved forgets our server with its interface. While the rules
    // stand, the routes keep traffic from going out in the clear.
    let mut done = kernel::remove_interface(Device::Names);
    done = done.and(kernel::set_rules(&SPACE, &[]));
    for (_, device) in kernel::interfaces()? {
        if matches!(device, Device::Site(_)) {
            done = done.and(kernel::remove_interface(device));
        }
    }
    let routes = kernel::set_routes(&SPACE, &[]);
    done.and(routes).and(forget_connections())
}

impl Split {
    /// Removes what an earlier run left behind first.
    pub fn new() -> Result<Self, Reason> {
        clean_up()?;
        let (send, events) = channel();
        Ok(Self {
            running: Mutex::default(),
            ended: Arc::default(),
            send,
            events: Mutex::new(events),
        })
    }

    /// Checks what can be checked at once and starts. The same owner replaces theirs; another gets
    /// `InUse`. End a full tunnel of the crate `vpn` first.
    pub fn connect(
        &self,
        account: &Arc<Account>,
        owner: Owner,
        request: Request,
    ) -> Result<(), Reason> {
        let mut running = lock(&self.running);
        if running
            .as_ref()
            .is_some_and(|r| r.is_on() && r.all.owner != owner)
        {
            return Err(Reason::InUse);
        }
        let credential = account.credential_to_connect(&request.site)?;
        let services = credential.services();
        let plan = Plan::read(&services).ok_or(Reason::NoSplit)?;
        let used = |id: &String| plan.sites.contains_key(id);
        let mut ready = services.vpn.iter().filter(|vpn| can_connect(vpn));
        if !ready.any(|vpn| used(&vpn.server.id)) {
            return Err(Reason::NotRunning);
        }
        *running = None;
        *lock(&self.ended) = None;
        let all = Arc::new(All {
            account: account.clone(),
            owner,
            request,
            stop: AtomicBool::new(false),
            linux: Linux::new(),
            sites: Mutex::default(),
            ways: Mutex::new(Ways::new(plan)),
            behind: AtomicBool::new(true),
            held: AtomicBool::new(false),
            dns: Mutex::default(),
        });
        let keeper = Keeper {
            all: all.clone(),
            credential,
            forwarder: None,
            started: all.linux.uptime(),
            checked: None,
            measured: None,
            warned: 0,
            told: None,
            send: self.send.clone(),
        };
        let ended = self.ended.clone();
        *running = Some(Running {
            all,
            thread: Some(thread::spawn(move || keeper.run(&ended))),
        });
        Ok(())
    }

    /// Ends it. Everything of ours is gone when this returns. For its owner and administrators.
    pub fn disconnect(&self, caller: Caller) -> Result<(), Reason> {
        let mut running = lock(&self.running);
        allowed(caller, running.as_ref())?;
        *running = None;
        Ok(())
    }

    /// Takes the link a browser came back with. After an error the sign-in still waits.
    pub fn answer(&self, caller: Caller, link: &str) -> Result<(), Reason> {
        let sites = self.sites(caller)?;
        let answers = sites.iter().map(|site| site.answer(link));
        first_but(answers, |reason| *reason == Reason::NoSignInWaiting)
    }

    /// Asks for another sign-in before a session ends. The tunnels stay up.
    pub fn renew(&self, caller: Caller) -> Result<(), Reason> {
        let sites = self.sites(caller)?;
        let other = |reason: &Reason| matches!(reason, Reason::NoSession | Reason::NotConnected);
        first_but(sites.iter().map(|site| site.renew()), other)
    }

    fn sites(&self, caller: Caller) -> Result<Vec<Arc<Site>>, Reason> {
        let running = lock(&self.running);
        let running = allowed(caller, running.as_ref())?;
        Ok(lock(&running.all.sites).values().cloned().collect())
    }

    pub fn status(&self) -> Status {
        if let Some(running) = lock(&self.running).as_ref().filter(|r| r.is_on()) {
            return running.all.status();
        }
        off(lock(&self.ended).as_ref())
    }

    /// What happened since the last call; waits this long when that is nothing.
    pub fn events(&self, limit: Duration) -> Vec<Event> {
        let events = lock(&self.events);
        let first = events.recv_timeout(limit).ok();
        first.into_iter().chain(events.try_iter()).collect()
    }
}

/// The first answer that is not one of those that only mean "ask another".
fn first_but(
    answers: impl Iterator<Item = Result<(), Reason>>,
    other: impl Fn(&Reason) -> bool,
) -> Result<(), Reason> {
    let mut last = Err(Reason::NotConnected);
    for answer in answers {
        last = answer;
        if !last.as_ref().is_err_and(&other) {
            break;
        }
    }
    last
}

fn allowed(caller: Caller, running: Option<&Running>) -> Result<&Running, Reason> {
    let running = running.filter(|r| r.is_on()).ok_or(Reason::NotConnected)?;
    let own = running.all.owner == Owner::User(caller.uid);
    (own || caller.administrator)
        .then_some(running)
        .ok_or(Reason::NotAllowed)
}

fn off(reason: Option<&Reason>) -> Status {
    Status {
        reason: reason.map(Reason::code),
        message: reason.map(Reason::to_string).unwrap_or_default(),
        ..Status::default()
    }
}

impl Running {
    fn is_on(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.all.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Names for All {
    fn way(&self, name: &str) -> Asked {
        lock(&self.ways).servers(name)
    }

    fn ask_usual(&self, question: &Question) -> Option<Vec<u8>> {
        ask_usual(question)
    }

    fn ask(&self, servers: &[Server], question: &Question) -> Option<(Vec<u8>, Answer)> {
        ask(servers, question)
    }

    fn lead(&self, name: &str, found: &Found) -> bool {
        let mut ways = lock(&self.ways);
        if self.stop.load(Ordering::Relaxed) {
            return false;
        }
        let Some(new) = ways.take(name, &found.addresses, found.ttl, self.linux.uptime()) else {
            log::warn!("too many addresses of names are in use, so {name} gets none");
            return false;
        };
        if new || self.behind.load(Ordering::Relaxed) {
            return self.set_routes(&ways).is_ok();
        }
        true
    }
}

impl All {
    fn set_routes(&self, ways: &Ways) -> Result<(), Reason> {
        let done = kernel::set_routes(&SPACE, &ways.routes());
        self.behind.store(done.is_err(), Ordering::Relaxed);
        done
    }

    fn status(&self) -> Status {
        let sites = lock(&self.sites).clone();
        let ways = lock(&self.ways).clone();
        let dns = *lock(&self.dns);
        let held = self.held.load(Ordering::Relaxed);
        let mut sentences = Vec::new();
        let mut ends_at = None;
        let mut all = Vec::new();
        for (id, site) in &sites {
            let mut status = site.status();
            // Its names and traffic have no way before the ways know of it.
            if status.phase == Phase::Connected && !(held && ways.up.contains(id)) {
                status.phase = Phase::Connecting;
            }
            let reason = site.ended().0.filter(|_| status.phase == Phase::Off);
            let name = ways.plan.sites.get(id).map(|site| site.name.clone());
            let name = name.unwrap_or_default();
            let said = reason.as_ref().map_or(status.message, Reason::to_string);
            if status.phase != Phase::Connected && !said.is_empty() {
                sentences.push(format!("{name}: {said}"));
            }
            ends_at = ends_at.max(status.session_ends_at);
            all.push(SiteStatus {
                vpn: id.clone(),
                name,
                phase: status.phase,
                reason: reason.as_ref().map(Reason::code).or(status.reason),
                server: status.server,
                addresses: status.addresses,
                milliseconds: *lock(&site.milliseconds),
                received: status.received,
                sent: status.sent,
            });
        }
        let is = |phase| all.iter().any(|site| site.phase == phase);
        let phase = match held {
            true if is(Phase::Connected) => Phase::Connected,
            true => Phase::Reconnecting,
            false if is(Phase::SignIn) => Phase::SignIn,
            false => Phase::Connecting,
        };
        if held {
            sentences.push(dns.to_string());
        }
        if !ways.plan.refused.is_empty() {
            sentences.push(format!(
                "Rules of your organization that are not followed here: {}.",
                ways.plan.refused.len()
            ));
        }
        sentences.retain(|sentence| !sentence.is_empty());
        Status {
            phase,
            reason: all
                .iter()
                .find_map(|s| s.reason)
                .filter(|_| phase != Phase::Connected),
            message: sentences.join(" "),
            owner: Some(self.owner.to_string()),
            site: Some(self.request.site.clone()),
            sites: all,
            all_traffic: ways.plan.all,
            dns,
            addresses: ways.addresses(),
            refused: ways.plan.refused,
            resources: ways.plan.resources,
            session_ends_at: ends_at,
        }
    }
}

/// The thread's own part.
struct Keeper {
    all: Arc<All>,
    credential: Arc<Credential>,
    forwarder: Option<Forwarder>,
    /// When the first try began, not counting sign-ins.
    started: Duration,
    /// When the machine was last compared with what it should be.
    checked: Option<Duration>,
    measured: Option<Duration>,
    /// The end of the session that was warned about.
    warned: i64,
    told: Option<Status>,
    send: Sender<Event>,
}

/// These end the whole, since no site could do better, or the person has to act.
fn ends_all(reason: &Reason) -> bool {
    matches!(
        reason,
        Reason::SessionEnded
            | Reason::SessionDamaged
            | Reason::SignInTimedOut
            | Reason::OtherPerson
            | Reason::NoWireguard
            | Reason::NotRoot
            | Reason::NameTaken
    )
}

impl Keeper {
    fn run(mut self, ended: &Mutex<Option<Reason>>) {
        let changes = Changes::new();
        let mut reason = Reason::Disconnected;
        let mut heard = true;
        while !self.all.stop.load(Ordering::Relaxed) {
            if let Err(why) = self.step(heard) {
                reason = why;
                break;
            }
            self.tell();
            let held = self.all.held.load(Ordering::Relaxed);
            let limit = Duration::from_millis(if held { 500 } else { 100 });
            heard = match &changes {
                Ok(changes) => changes.wait(limit),
                Err(_) => {
                    thread::sleep(limit);
                    false
                }
            };
            if heard {
                // What belongs together arrives within moments.
                thread::sleep(Duration::from_millis(20));
            }
        }
        // An answer that is still on its way must not set routes any more. Whoever does so now has
        // the lock.
        self.all.stop.store(true, Ordering::Relaxed);
        drop(lock(&self.all.ways));
        for site in std::mem::take(&mut *lock(&self.all.sites)).into_values() {
            site.stop();
        }
        if let Err(error) = clean_up() {
            log::error!("not everything of the split VPN could be removed: {error}");
        }
        self.forwarder = None;
        let status = Box::new(off(Some(&reason)));
        *lock(ended) = Some(reason);
        let _ = self.send.send(Event::Changed { status });
    }

    /// Looks at everything once. An error ends the split VPN.
    fn step(&mut self, heard: bool) -> Result<(), Reason> {
        let now = self.all.linux.uptime();
        let followed = self.follow_credential()?;
        self.tend_sites(followed, heard, now)?;
        let sites = lock(&self.all.sites).clone();
        self.pass_on(&sites);

        let phases: BTreeMap<_, _> = sites.iter().map(|(id, site)| (id, site.status())).collect();
        let is = |id: &String, phase| phases.get(id).is_some_and(|s| s.phase == phase);
        if phases.keys().any(|id| is(id, Phase::SignIn)) {
            self.started = now;
        }
        let held = self.all.held.load(Ordering::Relaxed);
        if !held && !sites.values().any(|site| site.worked()) {
            let waited = now.saturating_sub(self.started) > FIRST_TRY;
            if waited && !self.all.request.unattended {
                let mut reasons = sites.values().filter_map(|site| site.ended().0);
                return Err(reasons.next().unwrap_or(Reason::NoAnswer));
            }
            return Ok(());
        }

        let there = kernel::interfaces()?;
        let direct = kernel::direct()?;
        let all = self.all.clone();
        let mut ways = lock(&all.ways);
        ways.forget(now);
        let before = (ways.up.clone(), ways.tunnels.clone(), ways.chosen.clone());
        ways.direct = direct;
        let up = phases.keys().filter(|id| is(id, Phase::Connected));
        ways.up = up.map(|id| (*id).clone()).collect();
        ways.tunnels = sites
            .iter()
            .filter(|(_, site)| {
                let mut devices = there.iter().map(|(_, device)| *device);
                devices.any(|device| device == Device::Site(site.number))
            })
            .map(|(id, site)| {
                let tunnel = Tunnel {
                    number: site.number,
                    addresses: phases[id].addresses.clone(),
                };
                (id.clone(), tunnel)
            })
            .collect();
        let groups: Vec<_> = ways.plan.groups().into_iter().cloned().collect();
        ways.chosen = groups
            .into_iter()
            .filter_map(|group| {
                let known = group.iter().map(|id| {
                    let ms = sites.get(id).and_then(|site| *lock(&site.milliseconds));
                    (id.clone(), ways.up.contains(id), ms)
                });
                let chosen = choose(ways.site(&group), &known.collect::<Vec<_>>())?;
                Some((group, chosen))
            })
            .collect();
        let new_site = ways.up.iter().any(|id| !before.0.contains(id));
        let elsewhere = ways.chosen != before.2;
        let same = before == (ways.up.clone(), ways.tunnels.clone(), ways.chosen.clone());
        let due = self.checked.is_none_or(|at| now.saturating_sub(at) >= TICK);
        if heard || followed || !same || due {
            self.checked = Some(now);
            let done = self.apply(ways);
            match done {
                Err(reason) if !held => return Err(reason),
                Err(reason) => log::warn!("the split VPN's ways could not be checked: {reason}"),
                Ok(()) => self.all.held.store(true, Ordering::Relaxed),
            }
            if followed || elsewhere {
                // systemd-resolved may know answers of a site that is not asked any more.
                dns::forget_answers();
            }
        } else {
            drop(ways);
        }
        self.measure(new_site, &sites, now);
        Ok(())
    }

    /// Whether the administrator changed something for this person.
    fn follow_credential(&mut self) -> Result<bool, Reason> {
        let credential = self.all.account.credential(&self.all.request.site)?;
        if Arc::ptr_eq(&credential, &self.credential) {
            return Ok(false);
        }
        if credential.user.user_id != self.credential.user.user_id {
            return Err(Reason::OtherPerson);
        }
        let plan = Plan::read(&credential.services()).ok_or(Reason::NoSplit)?;
        self.credential = credential;
        lock(&self.all.ways).plan = plan;
        Ok(true)
    }

    /// A tunnel for each site that a rule needs, and for no other.
    fn tend_sites(&self, followed: bool, heard: bool, now: Duration) -> Result<(), Reason> {
        let wanted: Vec<_> = lock(&self.all.ways).plan.sites.keys().cloned().collect();
        let mut sites = lock(&self.all.sites);
        sites.retain(|id, site| {
            let stays = wanted.contains(id);
            if !stays {
                site.stop();
            }
            stays
        });
        for id in wanted {
            if sites.contains_key(&id) {
                continue;
            }
            let free = |number: &u8| sites.values().all(|site| site.number != *number);
            if let Some(number) = (1..=SITES as u8).find(free) {
                sites.insert(id, Site::new(number)?);
            }
        }
        for (id, site) in sites.iter() {
            let phase = site.status().phase;
            if phase != Phase::Off {
                if heard || followed {
                    site.look();
                }
                continue;
            }
            let (reason, next) = site.ended();
            let ask = match reason {
                None => false,
                Some(reason) if ends_all(&reason) => return Err(reason),
                Some(reason @ (Reason::MfaUnattended | Reason::SignInToConnect)) => {
                    if self.all.request.unattended {
                        return Err(reason);
                    }
                    // One sign-in opens the session for all sites.
                    let mut others = sites.values();
                    if others.any(|other| {
                        let phase = other.status().phase;
                        let busy = !matches!(phase, Phase::Off | Phase::Connected);
                        busy && other.asked.load(Ordering::Relaxed)
                    }) {
                        continue;
                    }
                    true
                }
                Some(_) if now < next && !followed => continue,
                Some(_) => false,
            };
            let request = &self.all.request;
            let to = (request.site.clone(), id.clone(), request.mtu);
            site.connect(&self.all.account, self.all.owner, to, ask, now + AGAIN);
        }
        Ok(())
    }

    /// Makes the machine what it should be. Whatever somebody else took away comes back.
    fn apply(&mut self, ways: std::sync::MutexGuard<Ways>) -> Result<(), Reason> {
        let own = kernel::addresses_outside()?;
        let usual = dns::usual_servers(&[PLACE.into()]);
        let rules = ways.rules(&own, &kernel::listening(), &usual);
        let mut domains = ways.plan.domains();
        let all = ways.plan.all;
        keep_connections()?;
        // The routes first, so that the rules never lead to a table with nothing in it.
        let routes = self.all.set_routes(&ways);
        drop(ways);
        kernel::set_rules(&SPACE, &rules)?;
        routes?;

        let link = kernel::plain(Device::Names, PLACE.into())?;
        if self.forwarder.is_none() {
            let started = Forwarder::start(self.all.clone());
            let refused = |e: std::io::Error| Reason::Kernel("a name server", e.to_string());
            self.forwarder = Some(started.map_err(refused)?);
        }
        for domain in domains.iter_mut().filter(|domain| domain.is_empty()) {
            ".".clone_into(domain);
        }
        let known = if !uses_resolved() {
            Dns::NoResolved
        } else {
            let names = dns::Names {
                servers: vec![PLACE.into()],
                domains: domains.into_iter().map(|domain| (domain, true)).collect(),
                rest: all,
                unsigned: true,
            };
            dns::set(&names, link)
        };
        *lock(&self.all.dns) = known;
        Ok(())
    }

    /// Compares the ways through sites that some rule can choose between.
    fn measure(&mut self, new_site: bool, sites: &BTreeMap<String, Arc<Site>>, now: Duration) {
        let due = self
            .measured
            .is_none_or(|at| now.saturating_sub(at) >= MEASURE);
        if !due && !new_site {
            return;
        }
        self.measured = Some(now);
        let ways = lock(&self.all.ways);
        let groups = ways
            .plan
            .groups()
            .into_iter()
            .filter(|group| group.len() > 1);
        let mut compared: Vec<_> = groups
            .flatten()
            .filter(|id| ways.up.contains(*id))
            .collect();
        compared.sort();
        compared.dedup();
        for id in compared {
            let (Some(site), Some(known)) = (sites.get(id).cloned(), ways.plan.sites.get(id))
            else {
                continue;
            };
            let (dns, test) = (known.dns.clone(), ways.plan.test.clone());
            thread::spawn(move || {
                let time = measure(site.number, &dns, test.as_ref());
                *lock(&site.milliseconds) = time;
            });
        }
    }

    /// Hands on what the tunnels want from a person, once.
    fn pass_on(&mut self, sites: &BTreeMap<String, Arc<Site>>) {
        for event in sites.values().flat_map(|site| site.vpn.take_events()) {
            let event = match event {
                vpn::Event::Changed { .. } => continue,
                vpn::Event::SignIn { owner, url } => Event::SignIn { owner, url },
                vpn::Event::SessionEndsSoon { ends_at, .. } if ends_at == self.warned => continue,
                vpn::Event::SessionEndsSoon { owner, ends_at } => {
                    self.warned = ends_at;
                    Event::SessionEndsSoon { owner, ends_at }
                }
            };
            let _ = self.send.send(event);
        }
    }

    /// Queues an event when something changed that a person would notice.
    fn tell(&mut self) {
        let status = self.all.status();
        let telling = |status: &Status| {
            let sites = status
                .sites
                .iter()
                .map(|s| (s.vpn.clone(), s.phase, s.reason));
            (
                status.phase,
                status.reason,
                status.dns,
                status.refused.clone(),
                sites.collect::<Vec<_>>(),
            )
        };
        if self.told.as_ref().map(telling) != Some(telling(&status)) {
            self.told = Some(status.clone());
            let status = Box::new(status);
            let _ = self.send.send(Event::Changed { status });
        }
    }
}
