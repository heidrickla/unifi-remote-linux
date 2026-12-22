//! What there is, for whoever may see it. No secrets.

use crate::{
    caller::Caller,
    core::{Core, ourselves},
    hands::Role,
    signal::lock,
    tunnels,
};
use account::Owner;
use serde_json::{Map, Value, json};
use trust::Managed;

/// The caller's own part, and the computer's for an administrator.
pub fn status(core: &Core, caller: &Caller) -> Map<String, Value> {
    let mut owners = Vec::new();
    if !caller.uid.is_root() {
        owners.push(Owner::User(caller.uid.as_raw()));
    }
    if caller.administers(None).is_ok() {
        owners.push(Owner::Machine);
    }
    let accounts: Vec<_> = owners.iter().map(|owner| account(core, *owner)).collect();
    let mut status = Map::new();
    status.insert("version".into(), env!("CARGO_PKG_VERSION").into());
    status.insert("accounts".into(), accounts.into());
    status.insert("managed".into(), managed());
    status
}

fn managed() -> Value {
    match Managed::read() {
        Ok(managed) => json!({"organization": managed.organization()}),
        Err(problem) => json!({"problem": problem.to_string()}),
    }
}

fn account(core: &Core, owner: Owner) -> Value {
    let open = core.accounts.get(ourselves(owner), owner);
    let in_use = core.accounts.in_use(ourselves(owner), owner);
    let mut told = json!({
        "computer": owner == Owner::Machine,
        "locked": open.is_err() && in_use.unwrap_or(false),
        "desktop": core.hands.has(owner, Role::Desktop),
        "notices": core.notices(owner),
        "vpn": core.tunnels.status(owner),
    });
    if owner != Owner::Machine {
        told["screenSharing"] = core.sharing.status(core, owner);
    }
    let Ok(account) = open else {
        told["sites"] = json!([]);
        return told;
    };
    let waiting = core.watch(owner).and_then(|w| lock(&w.waiting).clone());
    told["waiting"] = json!(waiting);
    told["unreadable"] = account.unreadable().into();
    let sites = account.status().into_iter().map(|site| {
        let mut told = tunnels::offered(&account, &site.site);
        if let Value::Object(networks) = core.networks.status(core, owner, &account, &site.site) {
            told.extend(networks);
        }
        let drives = core.drives.status(core, owner, &account, &site.site);
        told.insert("drives".into(), drives);
        let certificates = core.certificates.status(core, owner, &account, &site.site);
        told.insert("certificates".into(), certificates);
        told.insert("cloud".into(), core.links.status(owner, &site.site));
        if let Value::Object(site) = json!(site) {
            told.extend(site);
        }
        Value::Object(told)
    });
    told["sites"] = sites.collect();
    told
}
