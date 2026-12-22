//! The drives that are connected. What we mounted is written down before it is mounted, so that a
//! later run finds it again, and nothing else is ever unmounted.

use crate::{
    desktop,
    drive::{Check, Drive},
    error::{Error, Result},
    kernel::{self, Access},
};
use account::SiteId;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    io::Write,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// A drive that is connected, or was when we last knew.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub site: String,
    /// The drive's [`Drive::id`].
    pub drive: String,
    pub share: String,
    pub address: Ipv4Addr,
    /// The folder it is in, or for a desktop the address to open.
    pub target: String,
}

pub type Mounted = Record;

enum Way {
    Kernel { root: PathBuf, access: Access },
    Desktop,
}

pub struct Mounts {
    way: Way,
    /// Where the records are.
    list: PathBuf,
    busy: Mutex<()>,
}

/// How long to wait for a drive that should answer, and for one that may just be coming back.
const ANSWER: Duration = Duration::from_secs(5);
const RETURN: Duration = Duration::from_secs(15);

impl Mounts {
    /// Mounts for the whole machine, for the root service: in folders below `root`, for example
    /// `/mnt/unifi`. `list` is a file in a folder only root can write.
    pub fn for_machine(root: &Path, list: &Path, access: Access) -> Self {
        let root = root.into();
        Self::new(Way::Kernel { root, access }, list)
    }

    /// Mounts in the person's desktop session, for the per-user process. `list` belongs into
    /// `$XDG_RUNTIME_DIR`, since these mounts end with the session.
    pub fn for_desktop(list: &Path) -> Self {
        Self::new(Way::Desktop, list)
    }

    fn new(way: Way, list: &Path) -> Self {
        Self {
            way,
            list: list.into(),
            busy: Mutex::default(),
        }
    }

    /// Connects a drive at the first of its addresses that passes `check` and lets us in, and
    /// gives the place where it is. A drive that is connected already stays as it is.
    pub fn mount(&self, site: &SiteId, drive: &Drive, check: Check) -> Result<Mounted> {
        let _busy = self.busy();
        self.mount_now(site, drive, check)
    }

    fn mount_now(&self, site: &SiteId, drive: &Drive, check: Check) -> Result<Mounted> {
        if let Some(why) = drive.unavailable {
            return Err(Error::Unavailable(why));
        }
        let mut records = self.records()?;
        let old = records
            .iter()
            .position(|r| r.site == site.0 && r.drive == drive.id);
        if let Some(old) = old {
            if self.is_present(&records[old])? {
                return Ok(records.remove(old));
            }
            self.forget(&records.remove(old))?;
        }
        let mut first = None;
        for address in &drive.addresses {
            match self.mount_at(site, drive, *address, &records, check) {
                Ok(record) => return Ok(record),
                // The other addresses lead to the same drive.
                Err(error @ (Error::Refused | Error::NeedsPackage(_))) => return Err(error),
                Err(error) => first = first.or(Some(error)),
            }
        }
        Err(first.unwrap_or(Error::Unusable("the drive has no address")))
    }

    fn mount_at(
        &self,
        site: &SiteId,
        drive: &Drive,
        address: Ipv4Addr,
        others: &[Record],
        check: Check,
    ) -> Result<Mounted> {
        drive.check(address, check)?;
        // Finds out soon that nothing is there; the mounting programs take their time.
        TcpStream::connect_timeout(&SocketAddr::from((address, drive.port)), ANSWER)
            .map_err(|_| Error::Unreachable(address))?;
        let target = match &self.way {
            Way::Kernel { root, .. } => {
                let place = kernel::place(root, drive, others)?;
                let place = place.to_str().ok_or(Error::Storage("the folder's name"))?;
                place.to_owned()
            }
            Way::Desktop => desktop::uri(drive, address),
        };
        let record = Record {
            site: site.0.clone(),
            drive: drive.id.clone(),
            share: drive.share.clone(),
            address,
            target,
        };
        if matches!(self.way, Way::Desktop) && desktop::is_present(&record)? {
            // The person opened it themselves: it is theirs, also after a sign-out.
            return Ok(record);
        }
        let mut now = others.to_vec();
        now.push(record.clone());
        self.write(&now)?;
        let done = match &self.way {
            Way::Kernel { access, .. } => kernel::mount(&record, drive, address, *access),
            Way::Desktop => desktop::mount(&record.target, drive),
        };
        match done {
            Ok(()) => Ok(record),
            // It may still come, later than we waited.
            Err(Error::TimedOut) => {
                let _ = self.take(&record, true);
                Err(Error::TimedOut)
            }
            Err(error) => {
                self.forget(&record)?;
                Err(error)
            }
        }
    }

    /// Disconnects a drive after everything is written, and says [`Error::Busy`] while programs
    /// use it.
    pub fn unmount(&self, site: &SiteId, drive: &str) -> Result<()> {
        let _busy = self.busy();
        let mut records = self.records()?.into_iter();
        let record = records.find(|record| record.site == site.0 && record.drive == drive);
        self.take(&record.ok_or(Error::NotMounted)?, false)
    }

    /// For a sign-in that ended: disconnects all its drives, also those in use.
    pub fn sign_out(&self, site: &SiteId) -> Result<()> {
        let _busy = self.busy();
        self.take_all(|record| record.site == site.0)
    }

    /// For the start: disconnects what belongs to no sign-in in `signed_in`, and forgets what is
    /// not mounted any more.
    pub fn clean_up(&self, signed_in: &[SiteId]) -> Result<()> {
        let _busy = self.busy();
        let known = |record: &Record| signed_in.iter().any(|site| site.0 == record.site);
        let gone = |record: &Record| self.is_present(record) == Ok(false);
        self.take_all(|record| !known(record) || gone(record))
    }

    fn take_all(&self, which: impl Fn(&Record) -> bool) -> Result<()> {
        let mut result = Ok(());
        for record in self.records()?.iter().filter(|record| which(record)) {
            result = result.and(self.take(record, true));
        }
        result
    }

    /// Brings what is connected in line with the workspace and the network. Call it after the
    /// credential changed, after the network came back, after a resume and every minute or so. It
    /// disconnects drives that are no longer offered, and connects those again that do not answer
    /// although their console does. A drive that cannot be reached stays: programs get errors from
    /// it, and it works again when it is back. Gives what went wrong for each drive.
    pub fn update(&self, site: &SiteId, drives: &[Drive], check: Check) -> Vec<(String, Error)> {
        let _busy = self.busy();
        let records = match self.records() {
            Ok(records) => records,
            Err(error) => return vec![(String::new(), error)],
        };
        let own = records.into_iter().filter(|record| record.site == site.0);
        let failed = own.filter_map(|record| {
            let drive = drives.iter().find(|drive| drive.id == record.drive);
            let error = self.renew(site, &record, drive, check).err()?;
            Some((record.drive, error))
        });
        failed.collect()
    }

    fn renew(
        &self,
        site: &SiteId,
        record: &Record,
        drive: Option<&Drive>,
        check: Check,
    ) -> Result<()> {
        let Some(drive) = drive.filter(|drive| drive.unavailable.is_none()) else {
            return self.take(record, true);
        };
        let listed = drive.addresses.contains(&record.address);
        if self.is_present(record)? {
            if listed && self.answers(record, ANSWER) {
                return Ok(());
            }
            let mut first = None;
            let found = drive.addresses.iter().find(|address| {
                let checked = drive.check(**address, check);
                checked
                    .map_err(|error| first.get_or_insert(error).clone())
                    .is_ok()
            });
            let missing = Error::Unusable("the drive has no address");
            let found = found.ok_or(first.unwrap_or(missing))?;
            if *found == record.address && self.answers(record, RETURN) {
                return Ok(());
            }
            self.take(record, true)?;
        }
        self.mount_now(site, drive, check).map(drop)
    }

    /// What is connected now, also drives that do not answer at the moment.
    pub fn mounted(&self) -> Result<Vec<Mounted>> {
        let _busy = self.busy();
        let mut records = self.records()?;
        records.retain(|record| self.is_present(record) != Ok(false));
        Ok(records)
    }

    fn is_present(&self, record: &Record) -> Result<bool> {
        match self.way {
            Way::Kernel { .. } => kernel::is_present(record),
            Way::Desktop => desktop::is_present(record),
        }
    }

    fn answers(&self, record: &Record, limit: Duration) -> bool {
        match self.way {
            Way::Kernel { .. } => kernel::answers(record, limit),
            Way::Desktop => desktop::answers(record, limit),
        }
    }

    /// Unmounts what is ours. Something else at the same place is left alone.
    fn take(&self, record: &Record, anyway: bool) -> Result<()> {
        if self.is_present(record)? {
            match self.way {
                Way::Kernel { .. } => kernel::unmount(record, anyway)?,
                Way::Desktop => desktop::unmount(record, anyway)?,
            }
        }
        self.forget(record)
    }

    fn forget(&self, record: &Record) -> Result<()> {
        if matches!(self.way, Way::Kernel { .. }) {
            kernel::remove_place(Path::new(&record.target));
        }
        let mut records = self.records()?;
        records.retain(|other| other != record);
        self.write(&records)
    }

    fn busy(&self) -> MutexGuard<'_, ()> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn records(&self) -> Result<Vec<Record>> {
        match fs::read(&self.list) {
            Ok(text) => serde_json::from_slice(&text).map_err(|_| Error::Storage("it is damaged")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(_) => Err(Error::Storage("it cannot be read")),
        }
    }

    fn write(&self, records: &[Record]) -> Result<()> {
        let write = || {
            if records.is_empty() {
                return match fs::remove_file(&self.list) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    other => other,
                };
            }
            if let Some(folder) = self.list.parent() {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(folder)?;
            }
            let new = self.list.with_extension("new");
            let mut options = fs::OpenOptions::new();
            let mut file = options
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&new)?;
            file.write_all(&serde_json::to_vec(records)?)?;
            file.sync_all()?;
            fs::rename(&new, &self.list)
        };
        write().map_err(|_| Error::Storage("it cannot be written"))
    }
}
