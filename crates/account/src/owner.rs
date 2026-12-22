//! Whose account it is, and who may use it. Every way to an account goes through [`Accounts`].

use crate::{
    account::Account,
    error::{Error, Result},
    platform::Platform,
    store::{self, MasterKey, private_dir},
};
use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Owner {
    /// The computer itself, for what has to work before anyone signs in.
    Machine,
    User(u32),
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Machine => f.write_str("machine"),
            Self::User(uid) => write!(f, "user-{uid}"),
        }
    }
}

/// Who asks, as the socket and polkit say, never as the request says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
    pub uid: u32,
    /// Root, or someone polkit lets manage the machine's account.
    pub administrator: bool,
}

impl Caller {
    fn check(self, owner: Owner) -> Result<()> {
        let allowed = match owner {
            Owner::Machine => self.administrator || self.uid == 0,
            // Not even an administrator: another person's sign-in is not the machine's business.
            Owner::User(uid) => self.uid == uid,
        };
        allowed.then_some(()).ok_or(Error::NotAllowed)
    }
}

/// The accounts of all owners on this computer. Each has a folder and a key of its own.
pub struct Accounts {
    root: PathBuf,
    platform: Arc<dyn Platform>,
    open: Mutex<BTreeMap<Owner, Arc<Account>>>,
}

impl Accounts {
    pub fn new(root: PathBuf, platform: Arc<dyn Platform>) -> Self {
        Self {
            root,
            platform,
            open: Mutex::default(),
        }
    }

    fn open(&self) -> MutexGuard<'_, BTreeMap<Owner, Arc<Account>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn folder(&self, owner: Owner) -> PathBuf {
        self.root.join(owner.to_string())
    }

    /// Whether the owner has files already, under a key that must not be replaced.
    pub fn in_use(&self, caller: Caller, owner: Owner) -> Result<bool> {
        caller.check(owner)?;
        store::has_files(&self.folder(owner))
    }

    /// Opens an owner's account with its key. Opening an open one gives the same account.
    pub fn unlock(&self, caller: Caller, owner: Owner, key: &MasterKey) -> Result<Arc<Account>> {
        caller.check(owner)?;
        let mut open = self.open();
        if let Some(account) = open.get(&owner) {
            return Ok(account.clone());
        }
        private_dir(&self.root)?;
        let account = Account::open(&self.folder(owner), owner, key, self.platform.clone())?;
        let account = Arc::new(account);
        open.insert(owner, account.clone());
        Ok(account)
    }

    /// An account that is open, for a caller who may use it.
    pub fn get(&self, caller: Caller, owner: Owner) -> Result<Arc<Account>> {
        caller.check(owner)?;
        self.open().get(&owner).cloned().ok_or(Error::Locked)
    }

    /// Forgets an owner's key and credentials until the next unlock, for example when a user's
    /// last session ends.
    pub fn lock(&self, owner: Owner) {
        if let Some(account) = self.open().remove(&owner) {
            account.stop();
        }
    }

    /// Removes an owner's folder once nothing in it is of use: no site, no sign-out that a hub has
    /// not heard of, no sign-in that waits. Says whether it is gone; its key can go then too.
    pub fn forget(&self, owner: Owner) -> Result<bool> {
        let mut open = self.open();
        let Some(account) = open.get(&owner) else {
            return Ok(false);
        };
        if !account.is_spent() {
            return Ok(false);
        }
        account.stop();
        open.remove(&owner);
        store::remove(&self.folder(owner))?;
        // The last owner's folder takes the one around it along.
        let _ = std::fs::remove_dir(&self.root);
        Ok(true)
    }

    /// Every open account, for the service's own timers.
    pub fn all_open(&self) -> Vec<(Owner, Arc<Account>)> {
        let open = self.open();
        open.iter().map(|(owner, a)| (*owner, a.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_owner_is_reached_only_by_who_may() {
        let caller = |uid, administrator| Caller { uid, administrator };
        for (caller, owner, allowed) in [
            (caller(1000, false), Owner::User(1000), true),
            (caller(1001, false), Owner::User(1000), false),
            (caller(1001, true), Owner::User(1000), false),
            (caller(0, true), Owner::User(1000), false),
            (caller(0, false), Owner::Machine, true),
            (caller(1000, true), Owner::Machine, true),
            (caller(1000, false), Owner::Machine, false),
        ] {
            assert_eq!(caller.check(owner).is_ok(), allowed, "{caller:?} {owner}");
        }
    }
}
