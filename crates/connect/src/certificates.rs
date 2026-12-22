//! The certificate authority with which a site inspects encrypted traffic. It is installed only
//! after an administrator said yes to exactly this one, each time, and goes with the sign-in.

use crate::{
    caller::{Caller, Refusal, TRUST},
    core::{Core, name_of, ourselves},
    signal::lock,
    wire::with,
};
use account::{Account, Kind, Method, Owner, SiteId};
use cloud::{Who, ask_console};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use trust::{Administrator, Authority, Question, Reporter, Store, Way, body, fingerprints, offers};

/// How often is looked whether a console has to be told what is installed.
const LOOK: Duration = Duration::from_secs(30);

/// Makes the connection to a console that is somewhere else.
pub type MakePeer = fn() -> std::io::Result<Box<dyn cloud::Peer>>;

#[derive(Default)]
struct Reports {
    network: Reporter,
    cloud: Reporter,
}

pub struct Certificates {
    /// One change of the computer's store at a time.
    change: Mutex<()>,
    reports: Mutex<BTreeMap<(Owner, SiteId), Reports>>,
    peer: MakePeer,
}

/// An administrator who has confirmed just this certificate.
struct Confirmed<'a>(&'a Authority);

impl Administrator for Confirmed<'_> {
    fn approves(&mut self, question: &Question) -> bool {
        self.0 == question.authority
    }
}

/// Has polkit ask an administrator. The caller's own question came before and had "No" as its
/// default.
fn confirm<'a>(caller: &Caller, authority: &'a Authority) -> Result<Confirmed<'a>, Refusal> {
    let message = format!(
        "Install the certificate authority \"{}\" of {}? {} SHA-256: {}",
        authority.subject,
        authority.site,
        Question { authority }.meaning(),
        authority.sha256
    );
    caller.confirms(TRUST, &[("polkit.message", &message)])?;
    Ok(Confirmed(authority))
}

fn kind_of(account: &Account, site: &SiteId) -> Option<Kind> {
    let mut all = account.status().into_iter();
    all.find(|one| one.site == *site).map(|one| one.kind)
}

/// What a site offers now. `None` while that is unknown, also when one of them cannot be read.
fn offered(account: &Account, site: &SiteId) -> Option<Vec<Authority>> {
    let services = account.credential(site).ok()?.services();
    let all = offers(kind_of(account, site)?, services.inspection.as_deref())?;
    all.into_iter().collect::<Result<_, _>>().ok()
}

impl Certificates {
    pub fn new(peer: MakePeer) -> Self {
        Self {
            change: Mutex::default(),
            reports: Mutex::default(),
            peer,
        }
    }

    pub fn install(
        &self,
        core: &Core,
        caller: &Caller,
        owner: Owner,
        account: &Account,
        site: &SiteId,
        sha256: &str,
    ) -> Result<(), Refusal> {
        account.credential(site)?;
        let find = || {
            let all = offered(account, site).unwrap_or_default();
            all.into_iter().find(|one| one.sha256 == sha256)
        };
        let none = || Refusal::new("notOffered", "This site does not offer this certificate.");
        let authority = find().ok_or_else(none)?;
        let store = Store::find()?;
        let mut administrator = confirm(caller, &authority)?;
        // Only after the answer: a question that nobody answers holds up nobody else.
        let _change = lock(&self.change);
        let still_offered = |_: &Authority| find().is_some();
        // Kept first. A certificate that nobody remembers would outlive the sign-in.
        let sha1 = authority.sha1.clone();
        core.choose(&owner, site, |site| site.certificates.insert(sha1.clone()))?;
        let installed = store.install(&authority, &mut administrator, still_offered);
        let there = store.installed().unwrap_or_default();
        if !there.iter().any(|one| one.sha1 == sha1) {
            core.choose(&owner, site, |site| site.certificates.remove(&sha1))?;
        }
        Ok(installed?)
    }

    /// Takes a site's certificates out again, except those that another site counts on.
    pub fn remove(&self, core: &Core, owner: Owner, site: &SiteId) -> Result<(), Refusal> {
        let chosen = core.chosen(owner, site).certificates;
        core.choose(&owner, site, |site| site.certificates.clear())?;
        self.forget(core, &chosen)
    }

    /// Takes out what no sign-in counts on any more.
    pub fn forget(&self, core: &Core, sha1s: &BTreeSet<String>) -> Result<(), Refusal> {
        let _change = lock(&self.change);
        let choices = core.kept.get();
        let gone: Vec<_> = sha1s.iter().filter(|one| !choices.counts_on(one)).collect();
        if gone.is_empty() {
            return Ok(());
        }
        let store = Store::find()?;
        let mut result = Ok(());
        for sha1 in gone {
            result = result.and(store.remove(sha1));
        }
        Ok(result?)
    }

    /// After the credential changed: what the site took back goes, and what is new is only told.
    pub fn follow(&self, core: &Core, owner: Owner, account: &Account, site: &SiteId) {
        let Some(offered) = offered(account, site) else {
            return;
        };
        let chosen = core.chosen(owner, site).certificates;
        let is_offered = |sha1: &String| offered.iter().any(|one| one.sha1 == *sha1);
        let gone: BTreeSet<_> = chosen.into_iter().filter(|one| !is_offered(one)).collect();
        if !gone.is_empty() {
            let kept = core.choose(&owner, site, |site| {
                site.certificates.retain(|one| !gone.contains(one));
            });
            core.report(kept, "keeping the choices");
            core.report(self.forget(core, &gone), "removing a certificate");
        }
        let chosen = core.chosen(owner, site).certificates;
        if offered.iter().any(|one| !chosen.contains(&one.sha1)) {
            let name = name_of(account, site);
            let message = format!(
                "{name} wants to read this computer's encrypted web traffic and offers a certificate for that. Nothing was installed. Look at it before you decide."
            );
            core.tell(owner, "certificateOffered", &message, with("site", site));
        }
    }

    pub fn status(&self, core: &Core, owner: Owner, account: &Account, site: &SiteId) -> Value {
        let chosen = core.chosen(owner, site).certificates;
        let told = offered(account, site).unwrap_or_else(|| {
            // After the sign-in ended nothing is offered, and what is installed is still trusted.
            let mut all = Store::find()
                .and_then(|store| store.installed())
                .unwrap_or_default();
            all.retain(|one| chosen.contains(&one.sha1));
            all
        });
        let told = told.iter().map(|authority| {
            let question = Question { authority };
            let mut told = json!(authority);
            told["installed"] = chosen.contains(&authority.sha1).into();
            told["meaning"] = question.meaning().into();
            told["limits"] = question.limits().into();
            told
        });
        told.collect()
    }

    // ---- Telling the console what is installed ----

    /// The thread that tells consoles.
    pub fn keep(&self, core: &Core) {
        let began = Instant::now();
        loop {
            std::thread::sleep(LOOK);
            for (owner, site) in core.kept.get().everyone() {
                let Ok(account) = core.accounts.get(ourselves(owner), owner) else {
                    continue;
                };
                if let Some(installed) = self.to_tell(core, owner, &account, &site) {
                    self.tell(core, owner, &account, &site, installed, began.elapsed());
                }
            }
        }
    }

    /// The fingerprints of what is installed for a site. `None` where none ever was.
    fn to_tell(
        &self,
        core: &Core,
        owner: Owner,
        account: &Account,
        site: &SiteId,
    ) -> Option<Vec<String>> {
        let chosen = core.chosen(owner, site).certificates;
        let known = lock(&self.reports).contains_key(&(owner, site.clone()));
        if chosen.is_empty() && !known {
            return None;
        }
        let there = Store::find().and_then(|store| store.installed()).ok()?;
        let offered = offered(account, site)?;
        Some(fingerprints(kind_of(account, site)?, &offered, &there))
    }

    fn tell(
        &self,
        core: &Core,
        owner: Owner,
        account: &Arc<Account>,
        site: &SiteId,
        installed: Vec<String>,
        now: Duration,
    ) {
        let key = (owner, site.clone());
        let is_due = |way: Way| {
            let mut all = lock(&self.reports);
            let reports = all.entry(key.clone()).or_default();
            let reporter = match way {
                Way::Network => &mut reports.network,
                Way::Cloud => &mut reports.cloud,
            };
            reporter.is_due(now, way, &installed)
        };
        let Ok(device) = account.device_id(site) else {
            return;
        };
        let body = body(&device, &installed);
        let mut told = is_due(Way::Network)
            && account
                .call_console(site, Method::Post, trust::PATH, Some(&body))
                .inspect_err(|error| log::debug!("the console of {site}: {error}"))
                .is_ok();
        if !told && is_due(Way::Cloud) {
            let asked = self.ask_from_afar(core, account, site, &body);
            told = asked
                .inspect_err(|error| log::info!("telling the console of {site}: {error}"))
                .is_ok();
        }
        if told {
            let mut all = lock(&self.reports);
            let reports = all.entry(key).or_default();
            reports.network.sent(installed.clone());
            reports.cloud.sent(installed);
        }
    }

    /// Reaches a console that is not on this network, through the cloud.
    fn ask_from_afar(
        &self,
        core: &Core,
        account: &Account,
        site: &SiteId,
        body: &Value,
    ) -> Result<(), String> {
        let words = |error: account::Error| error.to_string();
        let credential = account.credential(site).map_err(words)?;
        let line = account.line(site).map_err(words)?;
        let mut peer = (self.peer)().map_err(|error| error.to_string())?;
        let who = Who::Person(&credential);
        let body = body.to_string();
        let platform = core.platform();
        let answer = ask_console(
            &line,
            &*platform,
            who,
            &mut *peer,
            trust::PATH,
            body.as_bytes(),
        );
        match answer.map_err(|error| error.to_string())?.status {
            200..300 => Ok(()),
            status => Err(format!("the console answered {status}")),
        }
    }
}

/// Takes every certificate of ours out of the computer's store.
pub fn remove_all() -> Result<(), trust::Error> {
    let store = match Store::find() {
        // Then nothing was ever installed.
        Err(trust::Error::UnknownSystem) => return Ok(()),
        other => other?,
    };
    match store.installed()?.is_empty() {
        true => Ok(()),
        false => store.remove_all(),
    }
}
