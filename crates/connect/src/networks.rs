//! WiFi and wired sign-in. NetworkManager keeps the profiles and connects by itself; what is here
//! follows the sign-ins and the adapters.

use crate::{
    caller::Refusal,
    core::{Core, spawn},
    signal::lock,
    wire::with,
};
use account::{Account, Owner, SiteId};
use nm::{Interrupt, Kind, Nm, Port, PortState, Ports, Profile, Who, choose};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
    thread::sleep,
    time::Duration,
};
use trust::{Flag, Managed};

#[derive(Default)]
pub struct Networks {
    /// Asked for when the first person wants it, and never on a computer where nobody does.
    nm: Mutex<Option<Arc<Nm>>>,
}

impl Networks {
    /// Removes what is left of sign-ins that are gone, if there ever was anything.
    pub fn start(&self, core: &Core) {
        if there_are_any()
            && let Err(refusal) = self.nm(core)
        {
            log::warn!("looking after WiFi and wired sign-in: {refusal}");
        }
    }

    fn nm(&self, core: &Core) -> Result<Arc<Nm>, Refusal> {
        let mut nm = lock(&self.nm);
        if let Some(nm) = nm.as_ref() {
            return Ok(nm.clone());
        }
        let new = Nm::new(Path::new(nm::CERTIFICATES))?;
        let everyone = core.kept.get().everyone().into_iter();
        let everyone: Vec<_> = everyone.map(|(owner, site)| Who { owner, site }).collect();
        new.clean_up(&everyone)?;
        Ok(nm.insert(Arc::new(new)).clone())
    }

    /// Joins a site's WiFi, the named one or the best.
    pub fn join(
        &self,
        core: &Core,
        account: &Account,
        who: &Who,
        name: Option<&str>,
        interrupt: Interrupt,
    ) -> Result<String, Refusal> {
        let services = account.credential(&who.site)?.services();
        let access = match name {
            Some(name) => services.wifi.iter().find(|one| one.network.ssid == name),
            None => choose(&services.wifi),
        };
        let none = || {
            Refusal::new(
                "notOffered",
                "This site does not offer such a WiFi network.",
            )
        };
        let access = access.ok_or_else(none)?;
        let nm = self.nm(core)?;
        nm.join(who, access, interrupt)?;
        self.still_wanted(account, who, &nm)?;
        Ok(access.network.ssid.clone())
    }

    /// Puts a site's wired sign-in on every port.
    pub fn wire(
        &self,
        core: &Core,
        account: &Account,
        who: &Who,
        interrupt: Interrupt,
    ) -> Result<Vec<Port>, Refusal> {
        let services = account.credential(&who.site)?.services();
        let none = || Refusal::new("notOffered", "This site does not offer wired sign-in.");
        let access = services.wired.ok_or_else(none)?;
        let nm = self.nm(core)?;
        let ports = nm.wired(who, &access, &Ports::All, interrupt)?;
        self.still_wanted(account, who, &nm)?;
        Ok(ports)
    }

    /// Whoever signed out while it was connecting finds nothing of it.
    fn still_wanted(&self, account: &Account, who: &Who, nm: &Nm) -> Result<(), Refusal> {
        if let Err(error) = account.credential(&who.site) {
            nm.sign_out(who)?;
            return Err(error.into());
        }
        Ok(())
    }

    pub fn leave(&self, core: &Core, who: &Who, kind: Kind) -> Result<(), Refusal> {
        Ok(self.nm(core)?.leave(who, kind)?)
    }

    /// Everything of one sign-in. Without NetworkManager there is nothing to remove it from; the
    /// next start removes it then.
    pub fn take_down(&self, core: &Core, owner: Owner, site: &SiteId) {
        let chosen = core.chosen(owner, site);
        if chosen.wifi.is_empty() && !chosen.wired && lock(&self.nm).is_none() {
            return;
        }
        let site = site.clone();
        let gone = self.nm(core).and_then(|nm| {
            let who = Who { owner, site };
            nm.sign_out(&who).map_err(Refusal::from)
        });
        if let Err(refusal) = gone {
            log::warn!("removing the networks of {owner}: {refusal}");
        }
    }

    /// Brings the profiles in line with the credential and the choices, on a thread of its own,
    /// since connecting takes its time. It never cuts another connection.
    pub fn restore(&self, core: &Arc<Core>, owner: Owner, account: &Arc<Account>, site: &SiteId) {
        let chosen = core.chosen(owner, site);
        let managed = Managed::read().unwrap_or_default();
        let wifi = managed.flag(Flag::ConnectWiFiOnStartup, None, !chosen.wifi.is_empty());
        if !wifi.value && !chosen.wired && chosen.wifi.is_empty() {
            return;
        }
        let (core, account) = (core.clone(), account.clone());
        let who = Who {
            owner,
            site: site.clone(),
        };
        let started = spawn("networks", move || {
            let done = core.networks.follow(&core, &account, &who, wifi.value);
            if let Err(refusal) = done {
                let mut more = with("site", &who.site);
                more.insert("reason".into(), refusal.code.into());
                more.extend(refusal.more);
                core.tell(owner, "network", &refusal.words, more);
            }
            core.changed.raise();
        });
        if let Err(error) = started {
            log::error!("a thread could not be started: {error}");
        }
    }

    fn follow(&self, core: &Core, account: &Account, who: &Who, wifi: bool) -> Result<(), Refusal> {
        let nm = self.nm(core)?;
        nm.update(who, &account.credential(&who.site)?.services())?;
        let chosen = core.chosen(who.owner, &who.site);
        let there = self.profiles(who);
        let has = |name: &str| there.iter().any(|profile| profile.name == name);
        let mut result = Ok(());
        if wifi && chosen.wifi.is_empty() && !there.iter().any(|one| one.kind == Kind::Wifi) {
            result = self.join(core, account, who, None, Interrupt::No).map(drop);
        }
        for name in chosen.wifi.iter().filter(|name| wifi && !has(name)) {
            let joined = self.join(core, account, who, Some(name), Interrupt::No);
            result = result.and(joined.map(drop));
        }
        if chosen.wired {
            result = result.and(self.wire(core, account, who, Interrupt::No).map(drop));
        }
        result
    }

    fn profiles(&self, who: &Who) -> Vec<Profile> {
        let Some(nm) = lock(&self.nm).clone() else {
            return Vec::new();
        };
        let mut all = nm.profiles().unwrap_or_default();
        let owner = who.owner.to_string();
        all.retain(|one| one.owner == owner && one.site == who.site.0);
        all
    }

    /// What a site offers, and what of it this computer uses.
    pub fn status(&self, core: &Core, owner: Owner, account: &Account, site: &SiteId) -> Value {
        let Ok(credential) = account.credential(site) else {
            return json!({});
        };
        let services = credential.services();
        let chosen = core.chosen(owner, site);
        let who = Who {
            owner,
            site: site.clone(),
        };
        // NetworkManager is asked only about what somebody turned on.
        let profiles = match chosen.wired || !chosen.wifi.is_empty() {
            true => self.profiles(&who),
            false => Vec::new(),
        };
        let of = |kind| profiles.iter().filter(move |one| one.kind == kind);
        let best = choose(&services.wifi).map(|best| best.network.ssid.clone());
        let wifi = services.wifi.iter().map(|access| {
            let name = &access.network.ssid;
            json!({"name": name, "chosen": chosen.wifi.contains(name),
                "best": best.as_ref() == Some(name),
                "connected": of(Kind::Wifi).any(|one| one.name == *name && one.connected)})
        });
        let ports = of(Kind::Wired).map(|one| json!({"name": one.name, "signedIn": one.connected}));
        json!({
            "wifi": wifi.collect::<Vec<_>>(),
            "wired": {"offered": services.wired.is_some(), "chosen": chosen.wired,
                "ports": ports.collect::<Vec<_>>()},
        })
    }

    /// The thread that puts wired sign-in on adapters which come later.
    pub fn keep(&self, core: &Arc<Core>) {
        let mut before = adapters();
        loop {
            sleep(Duration::from_secs(5));
            let now = adapters();
            if now.is_subset(&before) {
                before = now;
                continue;
            }
            before = now;
            for (owner, site) in core.kept.get().everyone() {
                if !core.chosen(owner, &site).wired {
                    continue;
                }
                let opened = core.accounts.get(crate::core::ourselves(owner), owner);
                if let Ok(account) = opened {
                    self.restore(core, owner, &account, &site);
                }
            }
        }
    }
}

/// Each of our profiles has its certificate here.
fn there_are_any() -> bool {
    fs::read_dir(nm::CERTIFICATES).is_ok_and(|mut files| files.next().is_some())
}

/// Takes every profile of ours out of NetworkManager.
pub fn remove_all() -> nm::Result<()> {
    if !there_are_any() {
        return Ok(());
    }
    Nm::new(Path::new(nm::CERTIFICATES))?.clean_up(&[])
}

fn adapters() -> BTreeSet<String> {
    let all = fs::read_dir("/sys/class/net").into_iter().flatten();
    let name = |entry: io::Result<fs::DirEntry>| entry.ok()?.file_name().into_string().ok();
    all.filter_map(name).collect()
}

/// The ports as an answer. One that is in use for something else waits for its next connection.
pub fn told(ports: &[Port]) -> Value {
    let told = ports.iter().map(|port| match &port.state {
        Ok(state) => json!({"name": port.interface, "signedIn": *state == PortState::SignedIn,
            "inUse": *state == PortState::Waiting && is_in_use(&port.interface)}),
        Err(error) => {
            json!({"name": port.interface, "signedIn": false, "problem": error.to_string()})
        }
    });
    told.collect()
}

/// Whether there is a cable with something at its other end.
fn is_in_use(interface: &str) -> bool {
    let state = Path::new("/sys/class/net").join(interface).join("carrier");
    fs::read_to_string(state).is_ok_and(|carrier| carrier.trim() == "1")
}
