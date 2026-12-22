//! Drives. The mounting itself happens in other processes, see [`crate::mounter`]: this service has
//! neither the rights for it nor the view of the files that everyone else has.

use crate::{
    caller::Refusal,
    core::{Core, ourselves, systemctl},
    hands::{Order, Role},
    signal::{Signal, lock},
    wire::with,
};
use account::{Account, Owner, SiteId};
use files::{Drive, Mounted, Packed, drives};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const HELPER: &str = "unifi-remote-drives.service";
/// How often a drive that is connected, or should be, is looked after.
const LOOK: Duration = Duration::from_secs(60);
/// How long a helper has to come.
const COME: Duration = Duration::from_secs(10);

/// What went wrong with one drive.
#[derive(Clone, PartialEq, Deserialize)]
struct Trouble {
    drive: String,
    reason: String,
    message: String,
}

#[derive(Default)]
pub struct Drives {
    pub wake: Signal,
    /// What was mounted when a helper was last asked.
    mounted: Mutex<BTreeMap<Owner, Vec<Mounted>>>,
    troubles: Mutex<BTreeMap<(Owner, SiteId), Vec<Trouble>>>,
}

impl Drives {
    /// The thread that connects what was chosen and keeps it connected.
    pub fn keep(&self, core: &Core) {
        loop {
            let seen = self.wake.now();
            for (owner, site) in core.kept.get().everyone() {
                let chosen = !core.chosen(owner, &site).drives.is_empty();
                let account = core.accounts.get(ourselves(owner), owner);
                if let (true, Ok(account)) = (chosen, account) {
                    self.bring_up(core, owner, &account, &site);
                }
            }
            self.wake.wait(seen, LOOK);
        }
    }

    /// Whoever comes to mount first clears away what no sign-in is left for.
    pub fn arrived(&self, core: &Core, owner: Owner) {
        let everyone = core.kept.get().everyone().into_iter();
        let own = everyone.filter(|(one, _)| *one == owner);
        let signed_in = own.map(|(_, site)| site).collect();
        if let Err(refusal) = self.order(core, owner, &Order::CleanUp { signed_in }) {
            log::warn!("clearing the drives of {owner}: {refusal}");
        }
        self.wake.raise();
    }

    /// Has the helper there, root's by starting it.
    fn helper(&self, core: &Core, owner: Owner) -> Result<(), Refusal> {
        let there = || core.hands.has(owner, Role::Drives);
        if there() {
            return Ok(());
        }
        let none = match owner {
            Owner::User(_) => {
                "Your own drives need a desktop session. For the whole computer, run: sudo unifi-remote drives mount"
            }
            Owner::Machine => {
                "The part that connects drives does not start. Look at: journalctl -u unifi-remote-drives"
            }
        };
        let coming = match owner {
            Owner::User(_) => core.hands.has(owner, Role::Desktop),
            Owner::Machine => systemctl(&["start", "--no-block", HELPER]),
        };
        let end = Instant::now() + COME;
        while coming && Instant::now() < end {
            let seen = core.changed.now();
            if there() {
                return Ok(());
            }
            core.changed.wait(seen, Duration::from_millis(500));
        }
        Err(Refusal::new("noHelper", none))
    }

    fn order(&self, core: &Core, owner: Owner, order: &Order) -> Result<Value, Refusal> {
        let nobody = |_, _: &str| Err(account::Error::Locked);
        core.hands.ask(owner, Role::Drives, order, &nobody)
    }

    /// The same for an order that sends a password, once the console was checked.
    fn order_checked(
        &self,
        core: &Core,
        owner: Owner,
        account: &Account,
        site: &SiteId,
        order: &Order,
    ) -> Result<Value, Refusal> {
        let public_proxy = account.credential(site)?.has_feature("ucore_public_proxy");
        let check = |address, console: &str| {
            let checked = account.check_console(site, address, console, public_proxy);
            checked.map(drop)
        };
        core.hands.ask(owner, Role::Drives, order, &check)
    }

    fn look(&self, core: &Core, owner: Owner) {
        if let Ok(all) = self.order(core, owner, &Order::Mounted) {
            let all = serde_json::from_value(all).unwrap_or_default();
            lock(&self.mounted).insert(owner, all);
        }
        core.changed.raise();
    }

    pub fn mount(
        &self,
        core: &Core,
        owner: Owner,
        account: &Account,
        site: &SiteId,
        id: &str,
    ) -> Result<Value, Refusal> {
        let all = drives(&*account.credential(site)?);
        let drive = all.into_iter().find(|drive| drive.id == id);
        let none = || Refusal::new("notOffered", "This site does not offer such a drive.");
        let drive = drive.ok_or_else(none)?;
        self.helper(core, owner)?;
        let mounted = self.mount_one(core, owner, account, site, drive);
        self.look(core, owner);
        mounted
    }

    fn mount_one(
        &self,
        core: &Core,
        owner: Owner,
        account: &Account,
        site: &SiteId,
        drive: Drive,
    ) -> Result<Value, Refusal> {
        let order = Order::Mount {
            site: site.clone(),
            drive: Packed::from(drive),
            access: core.kept.get().access,
        };
        self.order_checked(core, owner, account, site, &order)
    }

    pub fn unmount(
        &self,
        core: &Core,
        owner: Owner,
        site: &SiteId,
        id: &str,
    ) -> Result<(), Refusal> {
        self.helper(core, owner)?;
        let order = Order::Unmount {
            site: site.clone(),
            drive: id.into(),
        };
        let done = self.order(core, owner, &order);
        self.look(core, owner);
        self.dismiss_idle(core, owner);
        match done {
            // Switched off is what the person wants, whether it was connected or not.
            Err(refusal) if refusal.more.get("reason") == Some(&json!("notMounted")) => Ok(()),
            other => other.map(drop),
        }
    }

    /// Root's helper goes when there is nothing for it to look after.
    pub fn dismiss_idle(&self, core: &Core, owner: Owner) {
        let own = core.kept.get().of(owner).sites;
        let idle = own.values().all(|site| site.drives.is_empty());
        if owner == Owner::Machine && idle {
            core.hands.let_go(owner, Role::Drives);
        }
    }

    /// Connects what was chosen, and brings what is connected in line with the credential.
    fn bring_up(&self, core: &Core, owner: Owner, account: &Account, site: &SiteId) {
        let Ok(credential) = account.credential(site) else {
            return;
        };
        let offered = drives(&credential);
        if self.helper(core, owner).is_err() {
            return;
        }
        let update = Order::Update {
            site: site.clone(),
            drives: offered.iter().cloned().map(Packed::from).collect(),
            access: core.kept.get().access,
        };
        let updated = self.order_checked(core, owner, account, site, &update);
        let updated = updated.map(|list| serde_json::from_value(list).unwrap_or_default());
        let mut troubles: Vec<Trouble> = updated.unwrap_or_default();
        self.look(core, owner);
        let chosen = core.chosen(owner, site).drives;
        for drive in offered {
            if !chosen.contains(&drive.id) || self.target(owner, site, &drive.id).is_some() {
                continue;
            }
            let id = drive.id.clone();
            if let Err(refusal) = self.mount_one(core, owner, account, site, drive) {
                let reason = refusal.more.get("reason").and_then(Value::as_str);
                troubles.push(Trouble {
                    drive: id,
                    reason: reason.unwrap_or(refusal.code).into(),
                    message: refusal.words,
                });
            }
        }
        self.look(core, owner);
        // Signed out while it was connecting: nothing of it may stay.
        if account.credential(site).is_err() {
            self.take_down(core, owner, site);
            return;
        }
        let key = (owner, site.clone());
        let before = lock(&self.troubles).insert(key, troubles.clone());
        let before = before.unwrap_or_default();
        for trouble in troubles {
            // Away is what a drive is on another network. That shows in the list, and disturbs nobody.
            if trouble.reason != "unreachable" && !before.contains(&trouble) {
                let mut more = with("site", site);
                more.insert("drive".into(), trouble.drive.into());
                core.tell(owner, "drive", &trouble.message, more);
            }
        }
    }

    /// Everything of one sign-in, also what is in use.
    pub fn take_down(&self, core: &Core, owner: Owner, site: &SiteId) {
        lock(&self.troubles).remove(&(owner, site.clone()));
        let left = owner == Owner::Machine && core.folder().join("drives.json").exists();
        if !left && !core.hands.has(owner, Role::Drives) {
            return;
        }
        let order = Order::SignOut { site: site.clone() };
        let gone = self
            .helper(core, owner)
            .and_then(|()| self.order(core, owner, &order));
        if let Err(refusal) = gone {
            log::warn!("disconnecting the drives of {owner}: {refusal}");
        }
        self.look(core, owner);
    }

    /// Clears what an earlier run left, when there is anything.
    pub fn start(&self, core: &Core) {
        let left = core.folder().join("drives.json").exists();
        if left && self.helper(core, Owner::Machine).is_err() {
            log::warn!("the part that connects drives does not start");
        }
    }

    fn target(&self, owner: Owner, site: &SiteId, id: &str) -> Option<String> {
        let mounted = lock(&self.mounted);
        let mut own = mounted.get(&owner)?.iter();
        let found = own.find(|one| one.site == site.0 && one.drive == id)?;
        Some(found.target.clone())
    }

    /// What a site offers, and what of it is connected.
    pub fn status(&self, core: &Core, owner: Owner, account: &Account, site: &SiteId) -> Value {
        let Ok(credential) = account.credential(site) else {
            return json!([]);
        };
        let chosen = core.chosen(owner, site).drives;
        let troubles = lock(&self.troubles);
        let troubles = troubles.get(&(owner, site.clone()));
        let told = drives(&credential).into_iter().map(|drive| {
            let mut told = json!(drive);
            told["chosen"] = chosen.contains(&drive.id).into();
            told["target"] = json!(self.target(owner, site, &drive.id));
            let mut trouble = troubles.into_iter().flatten();
            let trouble = trouble.find(|one| one.drive == drive.id);
            let trouble = trouble.map(|one| one.message.clone());
            told["problem"] = json!(drive.unavailable.map(|why| why.to_string()).or(trouble));
            told
        });
        told.collect()
    }
}
