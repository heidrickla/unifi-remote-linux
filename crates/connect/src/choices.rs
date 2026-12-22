//! What people chose to have, so that it is there again after a restart. No secrets: those are in
//! the account library's files.

use crate::signal::lock;
use account::{Owner, SiteId};
use serde::{Deserialize, Serialize};
use share::Silence;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::Mutex,
};

/// Which VPN runs. There is one at a time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tunnel {
    Full(vpn::Request),
    Split(split::Request),
}

impl Tunnel {
    pub fn site(&self) -> &SiteId {
        match self {
            Self::Full(request) => &request.site,
            Self::Split(request) => &request.site,
        }
    }

    /// The same for a start without a person.
    pub fn unattended(mut self) -> Self {
        match &mut self {
            Self::Full(request) => request.unattended = true,
            Self::Split(request) => request.unattended = true,
        }
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForSite {
    /// WiFi networks by name.
    pub wifi: BTreeSet<String>,
    pub wired: bool,
    /// Ids of drives.
    pub drives: BTreeSet<String>,
    /// SHA-1 of the authorities that were installed for this site.
    pub certificates: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForOwner {
    pub sites: BTreeMap<SiteId, ForSite>,
    pub vpn: Option<Tunnel>,
    /// Sites may ask to see this person's screen.
    pub shares_screen: bool,
    /// What it means when nobody answers them.
    pub silence: Option<Silence>,
}

/// Who may use the files of drives that the computer itself has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

impl From<Access> for files::Access {
    fn from(access: Access) -> Self {
        let Access { uid, gid, mode } = access;
        Self { uid, gid, mode }
    }
}

impl Default for Access {
    fn default() -> Self {
        Self {
            uid: 0,
            gid: 0,
            mode: 0o700,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Choices {
    /// By [`Owner`], as it prints.
    owners: BTreeMap<String, ForOwner>,
    pub access: Access,
    /// The service enabled its own unit, and may disable it again.
    pub starts_itself: bool,
}

impl Choices {
    pub fn forget(&mut self, owner: Owner) {
        self.owners.remove(&owner.to_string());
        if owner == Owner::Machine {
            self.access = Access::default();
        }
    }

    pub fn of(&self, owner: Owner) -> ForOwner {
        self.owners
            .get(&owner.to_string())
            .cloned()
            .unwrap_or_default()
    }

    pub fn owner(&mut self, owner: Owner) -> &mut ForOwner {
        self.owners.entry(owner.to_string()).or_default()
    }

    /// Every sign-in there is, also those whose account is locked now.
    pub fn everyone(&self) -> Vec<(Owner, SiteId)> {
        let owners = self.owners.iter().filter_map(|(name, chosen)| {
            let owner = match name.strip_prefix("user-") {
                Some(uid) => Owner::User(uid.parse().ok()?),
                None => Owner::Machine,
            };
            Some(chosen.sites.keys().map(move |site| (owner, site.clone())))
        });
        owners.flatten().collect()
    }

    /// Whether any site still counts on this authority.
    pub fn counts_on(&self, sha1: &str) -> bool {
        let mut sites = self.owners.values().flat_map(|owner| owner.sites.values());
        sites.any(|site| site.certificates.contains(sha1))
    }
}

/// The choices and their file.
pub struct Kept {
    path: PathBuf,
    choices: Mutex<Choices>,
}

impl Kept {
    /// A damaged file is told and kept beside: everything is off then, and nothing is lost.
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let choices = match fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text).or_else(|error| {
                log::error!(
                    "{} is damaged (line {}) and was put aside",
                    path.display(),
                    error.line()
                );
                fs::rename(&path, path.with_extension("damaged")).map(|()| Choices::default())
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Choices::default(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            path,
            choices: Mutex::new(choices),
        })
    }

    pub fn get(&self) -> Choices {
        lock(&self.choices).clone()
    }

    /// Changes them, on disk first.
    pub fn change<T>(&self, change: impl FnOnce(&mut Choices) -> T) -> io::Result<T> {
        let mut choices = lock(&self.choices);
        let mut new = choices.clone();
        let result = change(&mut new);
        new.owners.retain(|_, owner| *owner != ForOwner::default());
        if new != *choices {
            self.write(&new)?;
            *choices = new;
        }
        Ok(result)
    }

    fn write(&self, choices: &Choices) -> io::Result<()> {
        if *choices == Choices::default() {
            return match fs::remove_file(&self.path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        let new = self.path.with_extension("new");
        let _ = fs::remove_file(&new);
        let mut options = fs::OpenOptions::new();
        let mut file = options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(choices)?)?;
        file.sync_all()?;
        fs::rename(new, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_come_back_and_leave_no_file_when_there_are_none() {
        let path = std::env::temp_dir().join(format!("uur-choices-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        let (site, sam) = (SiteId("s-1".into()), Owner::User(1001));
        let request = split::Request {
            site: site.clone(),
            mtu: None,
            unattended: false,
        };
        let kept = Kept::open(path.clone()).unwrap();
        let change = |choices: &mut Choices| {
            choices.owner(sam).vpn = Some(Tunnel::Split(request.clone()).unattended());
            let one = choices.owner(sam).sites.entry(site.clone()).or_default();
            one.certificates.insert("aa".into());
            choices
                .owner(Owner::Machine)
                .sites
                .entry(site.clone())
                .or_default();
        };
        kept.change(change).unwrap();

        let again = Kept::open(path.clone()).unwrap().get();
        assert_eq!(again, kept.get());
        let everyone = [(Owner::Machine, site.clone()), (sam, site.clone())];
        assert_eq!(again.everyone(), everyone);
        assert!(again.counts_on("aa") && !again.counts_on("bb"));
        let vpn = again.of(sam).vpn.unwrap();
        assert!(matches!(vpn, Tunnel::Split(request) if request.unattended));

        kept.change(|choices| *choices = Choices::default())
            .unwrap();
        assert!(!path.exists());

        fs::write(&path, "{\"owners\": 5}").unwrap();
        assert_eq!(Kept::open(path.clone()).unwrap().get(), Choices::default());
        let aside = path.with_extension("damaged");
        assert!(!path.exists() && aside.exists());
        fs::remove_file(aside).unwrap();
    }
}
