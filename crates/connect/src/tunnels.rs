//! The VPN: everything through one site, or split over several, and never both.

use crate::{
    caller::Refusal,
    choices::Tunnel,
    core::{Core, LONG, ourselves, spawn},
    hands::{Order, Role},
    network::Network,
    signal::lock,
    wire::with,
};
use account::{Account, Caller, Owner, SiteId};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde_json::{Map, Value, json};
use split::Split;
use std::{
    io::{self, Read, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use trust::{Flag, Managed};
use vpn::{Changes, Phase, Reason, System, Vpn};

pub struct Tunnels {
    network: Arc<Network>,
    /// Made at the start. When that fails, for example without the rights for it, whoever asks is
    /// told, and the rest of the service works.
    vpn: Mutex<Result<Arc<Vpn>, Reason>>,
    split: Mutex<Result<Arc<Split>, Reason>>,
    /// One change at a time, or both kinds could run for a moment.
    change: Mutex<()>,
    /// Whose VPN there is, or was last.
    owner: Mutex<Option<Owner>>,
    /// Where the owner's browser has to come back from.
    sign_in: Mutex<Option<String>>,
    waker: UnixStream,
    woken: UnixStream,
}

impl Tunnels {
    pub fn new(network: Arc<Network>) -> io::Result<Self> {
        let (woken, waker) = UnixStream::pair()?;
        woken.set_nonblocking(true)?;
        waker.set_nonblocking(true)?;
        Ok(Self {
            network,
            vpn: Mutex::new(Err(Reason::NotRoot)),
            split: Mutex::new(Err(Reason::NotRoot)),
            change: Mutex::default(),
            owner: Mutex::default(),
            sign_in: Mutex::default(),
            waker,
            woken,
        })
    }

    /// Removes what an earlier run left, and starts the threads.
    pub fn start(&self, core: &Arc<Core>) {
        let vpn = Vpn::new(self.network.linux.clone()).map(Arc::new);
        let changes = Changes::new().map_err(|error| Reason::Kernel("notices", error.to_string()));
        let kept = vpn.as_ref().map(Arc::clone).map_err(Clone::clone);
        match vpn.and_then(|vpn| Ok((vpn, changes?))) {
            Ok((vpn, changes)) => {
                let core = core.clone();
                let started = spawn("vpn", move || core.tunnels.keep(&core, &vpn, &changes));
                core_report(started);
            }
            Err(reason) => log::warn!("the VPN cannot be used: {reason}"),
        }
        *lock(&self.vpn) = kept;
        let split = Split::new().map(Arc::new);
        match &split {
            Ok(split) => {
                let (core, split) = (core.clone(), split.clone());
                core_report(spawn("split", move || {
                    loop {
                        for event in split.events(LONG) {
                            core.tunnels.split_event(&core, event);
                        }
                    }
                }));
            }
            Err(reason) => log::warn!("split VPN cannot be used: {reason}"),
        }
        *lock(&self.split) = split;
    }

    fn vpn(&self) -> Result<Arc<Vpn>, Reason> {
        lock(&self.vpn).clone()
    }

    fn split(&self) -> Result<Arc<Split>, Reason> {
        lock(&self.split).clone()
    }

    fn wake(&self) {
        // A full pipe means that a wake is waiting already.
        let _ = (&self.waker).write(&[1]);
    }

    /// The thread that does what the VPN has due, and that hears first of another network.
    fn keep(&self, core: &Arc<Core>, vpn: &Vpn, changes: &Changes) {
        let linux = &self.network.linux;
        let slept = || linux.uptime().saturating_sub(linux.awake());
        let mut before = (linux.network(), slept());
        loop {
            vpn.run_due();
            for event in vpn.take_events() {
                self.event(core, event);
            }
            let left = vpn.next_due().unwrap_or(LONG).min(LONG);
            let left = PollTimeout::try_from(left).unwrap_or(PollTimeout::MAX);
            let mut ends = [
                PollFd::new(changes.as_fd(), PollFlags::POLLIN),
                PollFd::new(self.woken.as_fd(), PollFlags::POLLIN),
            ];
            let _ = poll(&mut ends, left);
            while (&self.woken).read(&mut [0; 64]).is_ok_and(|read| read > 0) {}
            let changed = changes.wait(Duration::ZERO);
            if changed {
                vpn.network_changed();
            }
            let now = (linux.network(), slept());
            // Our own routes are notices too. Only another network concerns the rest.
            if now.0 != before.0 || now.1.abs_diff(before.1) > Duration::from_secs(3) {
                log::info!("the network changed");
                core.network_changed();
                before = now;
            }
        }
    }

    // ---- What a person asks for ----

    pub fn connect(
        &self,
        owner: Owner,
        account: &Arc<Account>,
        wanted: Tunnel,
    ) -> Result<(), Refusal> {
        let _change = lock(&self.change);
        let own = ourselves(owner);
        if self.runs_for().is_some_and(|other| other != owner) {
            return Err(Reason::InUse.into());
        }
        *lock(&self.owner) = Some(owner);
        match wanted {
            Tunnel::Full(request) => {
                let vpn = self.vpn()?;
                self.end_split(own)?;
                vpn.connect(account, owner, request)?;
            }
            Tunnel::Split(request) => {
                let split = self.split()?;
                if let Ok(vpn) = self.vpn() {
                    ended(vpn.disconnect(own))?;
                }
                self.network.splits.store(true, Ordering::Relaxed);
                let started = split.connect(account, owner, request);
                if started.is_err() && split.status().phase == Phase::Off {
                    self.network.splits.store(false, Ordering::Relaxed);
                }
                started?;
            }
        }
        *lock(&self.sign_in) = None;
        self.wake();
        Ok(())
    }

    pub fn disconnect(&self, caller: Caller) -> Result<(), Refusal> {
        let _change = lock(&self.change);
        if self.runs_for().is_none() {
            return Err(Reason::NotConnected.into());
        }
        self.end_split(caller)?;
        ended(self.vpn()?.disconnect(caller))?;
        *lock(&self.sign_in) = None;
        self.wake();
        Ok(())
    }

    fn end_split(&self, caller: Caller) -> Result<(), Reason> {
        if let Ok(split) = self.split() {
            ended(split.disconnect(caller))?;
        }
        self.network.splits.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// The link a browser came back with.
    pub fn answer(&self, caller: Caller, link: &str) -> Result<(), Refusal> {
        if self.splits() {
            self.split()?.answer(caller, link)?;
        } else {
            self.vpn()?.answer(caller, link)?;
        }
        *lock(&self.sign_in) = None;
        self.wake();
        Ok(())
    }

    pub fn renew(&self, caller: Caller) -> Result<(), Refusal> {
        if self.splits() {
            self.split()?.renew(caller)?;
        } else {
            self.vpn()?.renew(caller)?;
        }
        self.wake();
        Ok(())
    }

    fn splits(&self) -> bool {
        self.network.splits.load(Ordering::Relaxed)
    }

    /// Whose VPN runs now.
    pub fn runs_for(&self) -> Option<Owner> {
        let on = |phase: Phase| phase != Phase::Off;
        let runs = self.vpn().is_ok_and(|vpn| on(vpn.status().phase))
            || self.split().is_ok_and(|split| on(split.status().phase));
        lock(&self.owner).filter(|_| runs)
    }

    // ---- With the sign-ins ----

    /// Connects again what an owner had connected through this site, unless it runs.
    pub fn restore(&self, core: &Core, owner: Owner, account: &Arc<Account>, site: &SiteId) {
        if self.runs_for().is_some() {
            return;
        }
        let chosen = core.kept.get().of(owner).vpn;
        let managed = Managed::read().unwrap_or_default();
        let wanted = managed.flag(Flag::ConnectVpnOnStartup, None, chosen.is_some());
        let first = || first_of(account, site);
        let tunnel = chosen.or_else(first).filter(|tunnel| tunnel.site() == site);
        let Some(tunnel) = tunnel.filter(|_| wanted.value) else {
            return;
        };
        if let Err(refusal) = self.connect(owner, account, tunnel.unattended()) {
            core.tell(owner, "vpn", &refusal.words, with("site", site));
        }
    }

    /// Ends an owner's VPN, when it goes through this site. The choice stays.
    pub fn take_down(&self, owner: Owner, site: Option<&SiteId>) {
        let status = self.status(owner);
        let same = |site: &SiteId| status["site"] == site.0.as_str();
        if status["mine"] == true && site.is_none_or(same) {
            // It may have ended by itself just now.
            let _ = self.disconnect(ourselves(owner));
        }
    }

    // ---- Telling ----

    fn event(&self, core: &Core, event: vpn::Event) {
        match event {
            vpn::Event::Changed { status } => {
                self.changed(core, status.phase, status.reason, &status.message);
            }
            vpn::Event::SignIn { url, .. } => self.ask_to_sign_in(core, url),
            vpn::Event::SessionEndsSoon { .. } => self.session_ends(core),
        }
    }

    fn split_event(&self, core: &Core, event: split::Event) {
        match event {
            split::Event::Changed { status } => {
                if status.phase == Phase::Off {
                    // Whoever connects meanwhile sets it again after this.
                    let _change = lock(&self.change);
                    let off = self
                        .split()
                        .is_ok_and(|now| now.status().phase == Phase::Off);
                    self.network.splits.store(!off, Ordering::Relaxed);
                }
                self.changed(core, status.phase, status.reason, &status.message);
            }
            split::Event::SignIn { url, .. } => self.ask_to_sign_in(core, url),
            split::Event::SessionEndsSoon { .. } => self.session_ends(core),
        }
    }

    fn changed(&self, core: &Core, phase: Phase, reason: Option<&str>, message: &str) {
        let why = reason.unwrap_or_default();
        log::info!("the VPN is {phase:?} {why}");
        if phase != Phase::SignIn {
            *lock(&self.sign_in) = None;
        }
        let owner = *lock(&self.owner);
        if let (Phase::Off, Some(owner)) = (phase, owner)
            && !matches!(why, "" | "disconnected")
        {
            core.tell(owner, "vpn", message, with("reason", why));
        }
        core.changed.raise();
    }

    fn ask_to_sign_in(&self, core: &Core, url: String) {
        *lock(&self.sign_in) = Some(url.clone());
        core.changed.raise();
        let owner = *lock(&self.owner);
        if let Some(owner) = owner {
            core.hands.tell(owner, Role::Desktop, &Order::Open { url });
        }
    }

    fn session_ends(&self, core: &Core) {
        let owner = *lock(&self.owner);
        if let Some(owner) = owner {
            let message = "Your VPN session ends soon. Sign in again to stay connected.";
            core.tell(owner, "sessionEndsSoon", message, Map::new());
        }
    }

    /// The VPN as an owner may see it.
    pub fn status(&self, owner: Owner) -> Value {
        let mut status = if self.splits() {
            let split = self.split().map(|split| split.status());
            json!(split.unwrap_or_default())
        } else {
            let vpn = self.vpn().map(|vpn| vpn.status());
            json!(vpn.unwrap_or_default())
        };
        if lock(&self.owner).is_some_and(|other| other != owner) {
            return json!({"mine": false, "phase": status["phase"]});
        }
        if let Value::Object(status) = &mut status {
            status.remove("owner");
        }
        status["mine"] = true.into();
        status["split"] = self.splits().into();
        status["signInUrl"] = json!(*lock(&self.sign_in));
        status
    }
}

/// What a site has to connect with.
pub fn offered(account: &Account, site: &SiteId) -> Map<String, Value> {
    let Ok(credential) = account.credential(site) else {
        return Map::new();
    };
    let services = credential.services();
    let vpns = services.vpn.iter().map(|access| {
        let server = &access.server;
        // A site with one gateway often gives both the gateway's name, which is enough once.
        let place = Some(&server.site_name).filter(|place| **place != server.name);
        json!({"id": server.id, "name": server.name, "place": place.map_or("", |place| place),
            "usable": access.usable(), "mfa": access.mfa})
    });
    let mut offered = with("vpns", vpns.collect::<Vec<_>>());
    offered.insert("resources".into(), json!(split::resources(&services)));
    offered
}

/// The VPN to take when an administrator wants one at the start and nobody chose.
fn first_of(account: &Account, site: &SiteId) -> Option<Tunnel> {
    let credential = account.credential(site).ok()?;
    let mut all = credential.services().vpn.into_iter();
    let first = all.find(|access| access.usable())?;
    Some(full(site.clone(), first.server.id))
}

pub fn full(site: SiteId, vpn: String) -> Tunnel {
    Tunnel::Full(vpn::Request {
        site,
        vpn,
        traffic: None,
        mtu: None,
        unattended: false,
    })
}

/// Nothing to end is an end too.
fn ended(result: Result<(), Reason>) -> Result<(), Reason> {
    match result {
        Err(Reason::NotConnected) => Ok(()),
        other => other,
    }
}

fn core_report(started: io::Result<()>) {
    if let Err(error) = started {
        log::error!("a thread could not be started: {error}");
    }
}

/// Removes what a killed service left behind.
pub fn clean_up() -> Result<(), Reason> {
    let split = split::clean_up();
    vpn::clean_up().and(split)
}
