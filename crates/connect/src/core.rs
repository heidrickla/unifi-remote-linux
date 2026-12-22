//! Everything the service holds, and what it does when a sign-in changes.

use crate::{
    SESSIONS,
    caller::Refusal,
    certificates::{Certificates, MakePeer},
    choices::{ForSite, Kept},
    drives::Drives,
    hands::{Hands, Order, Role},
    links::Links,
    network::Network,
    networks::Networks,
    sharing::Sharing,
    signal::{Signal, lock},
    tunnels::Tunnels,
    wire::with,
};
use account::{
    Account, Accounts, Caller, Event, MasterKey, Owner, Pin, Platform, Service, SiteId, Step,
    forget_machine_key, machine_key,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use trust::Managed;

pub const UNIT: &str = "unifi-remote-connect.service";
/// The timers' caller. Nobody on the socket becomes it.
pub const OURSELVES: Caller = Caller {
    uid: 0,
    administrator: true,
};
const NOTICES: usize = 50;
/// A thread with nothing planned looks around this often.
pub const LONG: Duration = Duration::from_secs(300);
/// A desktop session that restarts its helper is not one that ended.
const AWAY: Duration = Duration::from_secs(15);
const UNUSED: Duration = Duration::from_secs(120);
/// How long the service stays when nobody has signed in or everybody has signed out.
const IDLE: Duration = Duration::from_secs(60);

/// Something a person should know, kept until the service restarts.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    #[serde(skip)]
    owner: Owner,
    /// Seconds since 1970.
    at: u64,
    pub kind: &'static str,
    pub message: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// An account that is open, and its thread.
pub struct Watch {
    pub wake: Signal,
    /// Events are acted on one after the other, whoever takes them.
    acting: Mutex<()>,
    stopped: AtomicBool,
    /// What the sign-in that is going on asks for.
    pub waiting: Mutex<Option<Step>>,
    /// Certificates the person was told about: only those can be trusted again.
    changed: Mutex<Vec<(String, Ipv4Addr, Pin)>>,
    /// Somebody signed out, perhaps from the last site.
    left: AtomicBool,
    helped: AtomicBool,
    away: Mutex<Option<Instant>>,
    since: Instant,
}

impl Watch {
    fn new() -> Self {
        Self {
            wake: Signal::default(),
            acting: Mutex::default(),
            stopped: AtomicBool::new(false),
            waiting: Mutex::default(),
            changed: Mutex::default(),
            left: AtomicBool::new(false),
            helped: AtomicBool::new(false),
            away: Mutex::default(),
            since: Instant::now(),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

pub struct Core {
    folder: PathBuf,
    pub accounts: Accounts,
    pub kept: Kept,
    pub hands: Hands,
    pub tunnels: Tunnels,
    pub networks: Networks,
    pub drives: Drives,
    pub links: Links,
    pub certificates: Certificates,
    pub sharing: Sharing,
    network: Arc<Network>,
    /// Raised whenever the status is another one.
    pub changed: Signal,
    open: Mutex<BTreeMap<Owner, Arc<Watch>>>,
    opening: Mutex<()>,
    notices: Mutex<VecDeque<Notice>>,
    /// Open control connections, and when the last one ended.
    pub callers: Mutex<(usize, Instant)>,
}

impl Core {
    pub fn new(folder: &Path, network: Network, peer: MakePeer) -> io::Result<Self> {
        fs::create_dir_all(folder)?;
        let network = Arc::new(network);
        Ok(Self {
            folder: folder.into(),
            accounts: Accounts::new(folder.join("accounts"), network.clone()),
            kept: Kept::open(folder.join("choices.json"))?,
            hands: Hands::default(),
            tunnels: Tunnels::new(network.clone())?,
            network,
            networks: Networks::default(),
            drives: Drives::default(),
            links: Links::default(),
            certificates: Certificates::new(peer),
            sharing: Sharing::default(),
            changed: Signal::default(),
            open: Mutex::default(),
            opening: Mutex::default(),
            notices: Mutex::default(),
            callers: Mutex::new((0, Instant::now())),
        })
    }

    pub fn watch(&self, owner: Owner) -> Option<Arc<Watch>> {
        lock(&self.open).get(&owner).cloned()
    }

    /// Has an owner's thread look at once.
    pub fn nudge(&self, owner: Owner) {
        if let Some(watch) = self.watch(owner) {
            watch.wake.raise();
        }
    }

    pub fn wait_for_step(&self, owner: Owner, step: Option<Step>) {
        if let Some(watch) = self.watch(owner) {
            *lock(&watch.waiting) = step;
        }
        self.changed.raise();
    }

    /// A sign-in that this computer's administrator does not allow is gone again by now.
    pub fn still_there(&self, owner: Owner, site: &SiteId) -> Result<(), Refusal> {
        let account = self.accounts.get(ourselves(owner), owner);
        let there = |account: Arc<Account>| account.status().iter().any(|one| one.site == *site);
        if account.is_ok_and(there) {
            return Ok(());
        }
        let words = match Managed::read() {
            Ok(managed) => only(&managed),
            Err(problem) => problem.to_string(),
        };
        Err(Refusal::new("managed", words))
    }

    fn watches(&self) -> Vec<(Owner, Arc<Watch>)> {
        let open = lock(&self.open);
        open.iter().map(|(owner, w)| (*owner, w.clone())).collect()
    }

    // ---- Opening and closing accounts ----

    /// An open account. The machine's is opened when it is not; a user's needs their key first.
    pub fn account(
        self: &Arc<Self>,
        caller: Caller,
        owner: Owner,
    ) -> Result<Arc<Account>, Refusal> {
        match self.accounts.get(caller, owner) {
            Err(account::Error::Locked) if owner == Owner::Machine => {
                let in_use = self.accounts.in_use(caller, owner)?;
                let (key, _) = machine_key(&self.folder.join("key"), in_use)?;
                self.unlock(caller, owner, &key)
            }
            Err(error @ account::Error::Locked) => {
                let in_use = self.accounts.in_use(caller, owner)?;
                Err(Refusal::from(error).with("inUse", in_use))
            }
            other => Ok(other?),
        }
    }

    pub fn unlock(
        self: &Arc<Self>,
        caller: Caller,
        owner: Owner,
        key: &MasterKey,
    ) -> Result<Arc<Account>, Refusal> {
        let _opening = lock(&self.opening);
        let account = self.accounts.unlock(caller, owner, key)?;
        if self.watch(owner).is_some() {
            return Ok(account);
        }
        let watch = Arc::new(Watch::new());
        lock(&self.open).insert(owner, watch.clone());
        let core = self.clone();
        let opened = account.clone();
        spawn("account", move || core.keep(owner, &account, &watch))?;
        self.changed.raise();
        Ok(opened)
    }

    /// The machine's account at the start, when it has any sign-in.
    pub fn start(self: &Arc<Self>) {
        match self.accounts.in_use(OURSELVES, Owner::Machine) {
            Ok(false) => {}
            Ok(true) => {
                if let Err(refusal) = self.account(OURSELVES, Owner::Machine) {
                    log::error!("this computer's own sign-in: {refusal}");
                }
            }
            Err(error) => log::error!("this computer's own sign-in: {error}"),
        }
    }

    /// Forgets the key and the credentials of an owner until the next unlock, and ends what only
    /// they can use.
    pub fn close(&self, owner: Owner) {
        let watch = lock(&self.open).remove(&owner);
        if let Some(watch) = watch {
            watch.stopped.store(true, Ordering::Relaxed);
            watch.wake.raise();
            let _acting = lock(&watch.acting);
            self.sharing.close(owner);
            self.links.take_all_down(owner);
            self.tunnels.take_down(owner, None);
            self.accounts.lock(owner);
            log::info!("the account of {owner} is locked");
        }
        self.changed.raise();
    }

    // ---- The account's thread ----

    fn keep(self: &Arc<Self>, owner: Owner, account: &Arc<Account>, watch: &Watch) {
        for site in account.status() {
            if site.ended.is_some() {
                continue;
            }
            match self.is_allowed(account, &site.site) {
                Ok(()) => self.restore(owner, account, &site.site),
                Err(problem) => {
                    self.take_down(owner, &site.site);
                    self.tell(owner, "notAllowed", &problem, with("site", &site.site));
                }
            }
        }
        loop {
            let seen = watch.wake.now();
            if watch.is_stopped() {
                return;
            }
            account.run_due();
            self.attend(owner);
            self.changed.raise();
            let due = account.next_due().unwrap_or(LONG).min(LONG);
            // Never without a breath, also when something stays due.
            watch.wake.wait(seen, due.max(Duration::from_millis(500)));
        }
    }

    /// Acts on what happened to an owner's sign-ins. Returns when all of it is done.
    pub fn attend(self: &Arc<Self>, owner: Owner) {
        let Some(watch) = self.watch(owner) else {
            return;
        };
        // Held to the end: whoever finds nothing to do knows that all of it is done.
        let _acting = lock(&watch.acting);
        let Ok(account) = self.accounts.get(ourselves(owner), owner) else {
            return;
        };
        let events = account.take_events();
        let left = |event: &Event| matches!(event, Event::SignedOut { .. });
        watch
            .left
            .fetch_or(events.iter().any(left), Ordering::Relaxed);
        for event in events {
            self.act(owner, &account, &watch, event);
            self.changed.raise();
        }
        // Again each time until the hub was told, which can be after the event.
        if watch.left.load(Ordering::Relaxed) {
            self.forget_spent(owner);
        }
    }

    fn act(self: &Arc<Self>, owner: Owner, account: &Arc<Account>, watch: &Watch, event: Event) {
        match event {
            Event::SignedIn { site, other_person } => {
                *lock(&watch.waiting) = None;
                if other_person {
                    self.take_down(owner, &site);
                }
                if let Err(problem) = self.is_allowed(account, &site) {
                    self.tell(owner, "notAllowed", &problem, Map::new());
                    let _ = account.sign_out(&site);
                    return;
                }
                let kept = self.kept.change(|choices| {
                    choices.owner(owner).sites.entry(site.clone()).or_default();
                });
                self.report(kept, "keeping the choices");
                self.settle(owner);
                log::info!("{owner} is signed in to {site}");
                self.restore(owner, account, &site);
            }
            Event::Changed { site, changes } => {
                log::info!("{site} for {owner} changed: {changes:?}");
                let has = |wanted: &[Service]| changes.iter().any(|(one, _)| wanted.contains(one));
                if has(&[Service::Vpn, Service::SplitVpn]) {
                    self.tunnels.restore(self, owner, account, &site);
                }
                if has(&[Service::Wifi, Service::Wired]) {
                    self.networks.restore(self, owner, account, &site);
                }
                if has(&[Service::Inspection]) {
                    self.certificates.follow(self, owner, account, &site);
                }
                if has(&[Service::Files]) {
                    self.drives.wake.raise();
                }
            }
            Event::ExpiresSoon { site, minutes } => {
                let name = name_of(account, &site);
                let message = format!(
                    "Your sign-in to {name} ends in {minutes} minutes. Sign in again to stay connected."
                );
                self.tell(owner, "expiresSoon", &message, with("site", &site));
            }
            Event::ExpiredButWorks { site } => {
                let name = name_of(account, &site);
                let message = format!(
                    "{name} calls your sign-in expired but still accepts it. Sign in again soon."
                );
                self.tell(owner, "expired", &message, with("site", &site));
            }
            Event::Ended { site, why } => {
                self.take_down(owner, &site);
                let name = name_of(account, &site);
                let message = format!("{} Sign in again.", ended(&name, why));
                self.tell(owner, "ended", &message, with("site", &site));
            }
            Event::SignedOut { site } => {
                self.take_down(owner, &site);
                let certificates = self.chosen(owner, &site).certificates;
                let kept = self.kept.change(|choices| {
                    let own = choices.owner(owner);
                    own.sites.remove(&site);
                    own.vpn.take_if(|vpn| *vpn.site() == site);
                });
                self.report(kept, "keeping the choices");
                self.drives.dismiss_idle(self, owner);
                let gone = self.certificates.forget(self, &certificates);
                self.report(gone, "removing certificates");
                log::info!("{owner} is signed out of {site}");
            }
            Event::CertificateChanged {
                console,
                address,
                known,
                offered,
            } => {
                let message = format!(
                    "The certificate of the console at {address} changed. Nothing was sent to it. Known: {known}. Now: {offered}. Trust it again only if the console was replaced or reset."
                );
                let more = json!({"console": console, "address": address, "offered": offered});
                lock(&watch.changed).push((console, address, offered));
                let more = more.as_object().cloned().unwrap_or_default();
                self.tell(owner, "certificateChanged", &message, more);
            }
        }
    }

    pub fn platform(&self) -> Arc<dyn Platform> {
        self.network.clone()
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn chosen(&self, owner: Owner, site: &SiteId) -> ForSite {
        let mut own = self.kept.get().of(owner);
        own.sites.remove(site).unwrap_or_default()
    }

    /// Remembers a choice for a site, as long as somebody is signed in to it.
    pub fn choose<T>(
        &self,
        owner: &Owner,
        site: &SiteId,
        change: impl FnOnce(&mut ForSite) -> T,
    ) -> io::Result<()> {
        self.kept.change(|choices| {
            choices.owner(*owner).sites.get_mut(site).map(change);
        })?;
        self.changed.raise();
        Ok(())
    }

    /// Connects again what was chosen for a site.
    fn restore(self: &Arc<Self>, owner: Owner, account: &Arc<Account>, site: &SiteId) {
        self.tunnels.restore(self, owner, account, site);
        self.networks.restore(self, owner, account, site);
        self.drives.wake.raise();
        self.links.restore(self, owner, account, site);
    }

    /// Ends everything that came from a site. The choices stay.
    fn take_down(self: &Arc<Self>, owner: Owner, site: &SiteId) {
        self.sharing.take_down(self, owner, site);
        self.links.take_down(owner, site);
        self.tunnels.take_down(owner, Some(site));
        self.networks.take_down(self, owner, site);
        self.drives.take_down(self, owner, site);
    }

    /// This computer is on another network, or woke up.
    pub fn network_changed(&self) {
        for (owner, account) in self.accounts.all_open() {
            account.network_changed();
            self.nudge(owner);
        }
        self.links.network_changed();
        self.drives.wake.raise();
    }

    /// Trusts a console's new certificate, when the person was told about just this one.
    pub fn trust_console(
        self: &Arc<Self>,
        caller: Caller,
        owner: Owner,
        address: Ipv4Addr,
    ) -> Result<(), Refusal> {
        let account = self.account(caller, owner)?;
        let none = || {
            Refusal::new(
                "noSuch",
                "No console at this address has a new certificate.",
            )
        };
        let watch = self.watch(owner).ok_or_else(none)?;
        let mut changed = lock(&watch.changed);
        let last = changed.iter().rposition(|(_, at, _)| *at == address);
        let (console, address, offered) = changed[last.ok_or_else(none)?].clone();
        account.trust_certificate(&console, address, &offered)?;
        changed.retain(|(_, at, _)| *at != address);
        drop(changed);
        // It has been answered.
        let of_it = |notice: &Notice| notice.more.get("address") == Some(&json!(address));
        lock(&self.notices).retain(|notice| !of_it(notice));
        account.network_changed();
        watch.wake.raise();
        Ok(())
    }

    // ---- What an administrator fixed for everyone ----

    /// Whether this computer's administrator lets a site be used.
    fn is_allowed(&self, account: &Account, site: &SiteId) -> Result<(), String> {
        let managed = Managed::read().map_err(|problem| problem.to_string())?;
        let credential = account.credential(site);
        let organization = credential.ok().and_then(|credential| {
            let organization = credential.global.org.as_ref()?;
            let domain = [&organization.domain, &organization.name];
            domain.into_iter().find(|name| !name.is_empty()).cloned()
        });
        if managed.allows(organization.as_deref()) {
            return Ok(());
        }
        Err(only(&managed))
    }

    // ---- Coming and going ----

    /// The service starts with the computer as long as somebody is signed in.
    fn settle(&self, owner: Owner) {
        if let Owner::User(uid) = owner {
            let folder = self.folder.join(SESSIONS);
            let marked = fs::create_dir_all(&folder)
                .and_then(|()| fs::write(folder.join(uid.to_string()), ""));
            self.report(marked, "marking the user's session");
        }
        if !self.kept.get().starts_itself && !is_enabled() && systemctl(&["enable", UNIT]) {
            let kept = self.kept.change(|choices| choices.starts_itself = true);
            self.report(kept, "keeping the choices");
        }
    }

    /// Leaves nothing of an owner who signed out everywhere.
    fn forget_spent(&self, owner: Owner) {
        match self.accounts.forget(owner) {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => {
                log::error!("removing the files of {owner}: {error}");
                return;
            }
        }
        if let Some(watch) = lock(&self.open).remove(&owner) {
            watch.stopped.store(true, Ordering::Relaxed);
            watch.wake.raise();
        }
        self.sharing.close(owner);
        let kept = self.kept.change(|choices| choices.forget(owner));
        self.report(kept, "keeping the choices");
        match owner {
            Owner::Machine => {
                let gone = forget_machine_key(&self.folder.join("key"));
                self.report(gone, "removing the key");
            }
            Owner::User(uid) => {
                let sessions = self.folder.join(SESSIONS);
                let _ = fs::remove_file(sessions.join(uid.to_string()));
                let _ = fs::remove_dir(sessions);
                self.hands.tell(owner, Role::Desktop, &Order::ForgetKey);
                self.hands.dismiss(owner);
            }
        }
        lock(&self.notices).retain(|notice| notice.owner != owner);
        log::info!("nothing is left of {owner}");
        self.changed.raise();
    }

    /// Looks after what no event tells. False when the service has nothing to do any more.
    pub fn look_around(self: &Arc<Self>) -> bool {
        for (owner, watch) in self.watches() {
            // Opened for a sign-in that never came.
            if watch.since.elapsed() >= UNUSED {
                // A sign-out that is still being carried out ends with this itself.
                if let Ok(_acting) = watch.acting.try_lock() {
                    self.forget_spent(owner);
                }
            }
            let Owner::User(uid) = owner else { continue };
            let helped = self.hands.has(owner, Role::Desktop);
            watch.helped.fetch_or(helped, Ordering::Relaxed);
            let here = Path::new("/run/user").join(uid.to_string()).exists();
            let mut away = lock(&watch.away);
            if here && (helped || !watch.helped.load(Ordering::Relaxed)) {
                *away = None;
            } else if away.get_or_insert_with(Instant::now).elapsed() >= AWAY {
                drop(away);
                self.close(owner);
            }
        }
        let (callers, last) = *lock(&self.callers);
        let stored = self.folder.join("accounts").exists();
        let busy = stored || callers > 0 || last.elapsed() < IDLE;
        if busy || !lock(&self.open).is_empty() {
            return true;
        }
        if self.kept.get().starts_itself {
            systemctl(&["disable", UNIT]);
            let kept = self.kept.change(|choices| choices.starts_itself = false);
            self.report(kept, "keeping the choices");
        }
        // An administrator who enabled it wants it here for people to come.
        is_enabled()
    }

    // ---- Telling ----

    /// Keeps a notice, and shows it on the owner's desktop.
    pub fn tell(&self, owner: Owner, kind: &'static str, message: &str, more: Map<String, Value>) {
        log::info!("{owner}: {kind}");
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let mut notices = lock(&self.notices);
        notices.push_back(Notice {
            owner,
            at: since.unwrap_or_default().as_secs(),
            kind,
            message: message.into(),
            more,
        });
        if notices.len() > NOTICES {
            notices.pop_front();
        }
        drop(notices);
        let body = message.to_owned();
        self.hands
            .tell(owner, Role::Desktop, &Order::Notify { body });
        self.changed.raise();
    }

    pub fn notices(&self, owner: Owner) -> Vec<Notice> {
        let notices = lock(&self.notices);
        let own = notices.iter().filter(|notice| notice.owner == owner);
        own.cloned().collect()
    }

    pub fn report<E: std::fmt::Display>(&self, result: Result<(), E>, what: &str) {
        if let Err(error) = result {
            log::warn!("{what}: {error}");
        }
    }
}

/// The caller an owner's own timers act as.
pub fn ourselves(owner: Owner) -> Caller {
    match owner {
        Owner::Machine => OURSELVES,
        Owner::User(uid) => Caller {
            uid,
            administrator: false,
        },
    }
}

pub fn only(managed: &Managed) -> String {
    let name = managed.organization().unwrap_or_default();
    format!("This computer's administrator allows sign-ins to {name} only.")
}

pub fn name_of(account: &Account, site: &SiteId) -> String {
    let mut sites = account.status().into_iter();
    let found = sites.find(|status| status.site == *site);
    found.map_or_else(|| "UniFi".into(), |status| status.name)
}

fn ended(name: &str, why: account::Ended) -> String {
    use account::Ended::*;
    match why {
        Expired => format!("Your sign-in to {name} has expired."),
        Revoked => format!("An administrator of {name} withdrew your sign-in."),
        Deactivated => format!("Your account at {name} was switched off."),
        MovedToOrganization => {
            format!("The console {name} now belongs to an organization.")
        }
    }
}

pub fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let thread = thread::Builder::new().name(name.into());
    thread.spawn(work).map(drop)
}

pub fn systemctl(arguments: &[&str]) -> bool {
    let done = Command::new("systemctl")
        .arg("--quiet")
        .args(arguments)
        .status();
    done.is_ok_and(|status| status.success())
}

/// Without systemd nobody enables anything.
fn is_enabled() -> bool {
    std::env::var_os("INVOCATION_ID").is_none() || systemctl(&["is-enabled", UNIT])
}
