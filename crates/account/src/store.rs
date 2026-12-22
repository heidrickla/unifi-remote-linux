//! One owner's files. Each is encrypted by itself and bound to its owner and its name, so that a
//! file moved to another place does not open there.

use crate::{
    crypto::{self, SealKey},
    error::{Error, Result},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"uur account 1\n";
const SITE: &str = "site-";
const NEW: &str = ".new";
const LOCK: &str = "lock";

/// The key all files of one owner are under. Whoever has it can read them.
#[derive(Clone)]
pub struct MasterKey(Zeroizing<[u8; 32]>);

impl MasterKey {
    pub fn generate() -> Result<Self> {
        crypto::random().map(|key| Self(Zeroizing::new(key)))
    }

    /// `None` unless there are exactly 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        bytes.try_into().ok().map(|key| Self(Zeroizing::new(key)))
    }

    /// For handing the key from the user's own process to the service. Never write it anywhere.
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("<master key>")
    }
}

pub(crate) struct Store {
    dir: PathBuf,
    context: String,
    key: SealKey,
    /// Held while the store is open, so that two programs do not write over each other.
    _lock: File,
}

impl Store {
    /// Opens the store in `dir`, or starts one there.
    pub fn open(dir: &Path, context: String, key: &MasterKey) -> Result<Self> {
        private_dir(dir)?;
        let lock = private_file()
            .create(true)
            .truncate(false)
            .open(dir.join(LOCK))
            .map_err(|_| Error::Storage("its folder cannot be written"))?;
        lock.try_lock()
            .map_err(|_| Error::Storage("another program is using them"))?;
        let store = Self {
            dir: dir.into(),
            context,
            key: SealKey::new(key.expose())?,
            _lock: lock,
        };
        for name in store.names()? {
            // A write that was cut short. The file it was to replace is still whole.
            if name.ends_with(NEW) {
                let _ = fs::remove_file(store.dir.join(name));
            }
        }
        Ok(store)
    }

    fn names(&self) -> Result<Vec<String>> {
        file_names(&self.dir).map_err(|_| Error::Storage("their folder cannot be read"))
    }

    /// The names of the site files.
    pub fn sites(&self) -> Result<Vec<String>> {
        let mut names = self.names()?;
        names.retain(|name| name.starts_with(SITE) && !name.ends_with(NEW));
        names.sort();
        Ok(names)
    }

    /// A site's id comes from a server, so the file is named after its hash.
    pub fn site_file(site: &str) -> String {
        format!("{SITE}{}", crypto::hex(&crypto::sha256(site.as_bytes())))
    }

    fn context(&self, name: &str) -> Vec<u8> {
        format!("{}\0{name}", self.context).into_bytes()
    }

    pub fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let sealed = match read_private(&self.dir.join(name)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Error::Storage("a file cannot be read")),
        };
        let sealed = sealed
            .strip_prefix(MAGIC)
            .ok_or(Error::Storage("a file is damaged"))?;
        let text = self
            .key
            .open(sealed, &self.context(name))
            .map_err(|_| Error::Storage("a file is damaged or was made with another key"))?;
        // The parser's own message can quote the content.
        serde_json::from_slice(&text)
            .map(Some)
            .map_err(|_| Error::Storage("a file is from another version"))
    }

    /// Replaces a file whole, so that a crash leaves the old one or the new one.
    pub fn write(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let failed = |_| Error::Storage("a file cannot be written");
        let mut text = Zeroizing::new(Vec::with_capacity(256 * 1024));
        serde_json::to_writer(&mut *text, value)
            .map_err(|_| Error::Internal("cannot write JSON"))?;
        let sealed = [MAGIC, &self.key.seal(&text, &self.context(name))?].concat();
        write_private(&self.dir.join(name), &sealed).map_err(failed)
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.dir.join(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(Error::Storage("a file cannot be removed"))
            }
            _ => sync_dir(&self.dir).map_err(|_| Error::Storage("a file cannot be removed")),
        }
    }
}

/// Whether there is anything a new key would lose.
pub(crate) fn has_files(dir: &Path) -> Result<bool> {
    match file_names(dir) {
        Ok(names) => Ok(names
            .iter()
            .any(|name| name != LOCK && !name.ends_with(NEW))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Error::Storage("their folder cannot be read")),
    }
}

/// Removes a store's folder with its files.
pub(crate) fn remove(dir: &Path) -> Result<()> {
    fs::remove_dir_all(dir).map_err(|_| Error::Storage("their folder cannot be removed"))
}

fn file_names(dir: &Path) -> io::Result<Vec<String>> {
    fs::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// Makes a folder only this user can enter, or checks that it is one.
pub(crate) fn private_dir(dir: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| Error::Storage("their folder cannot be made"))?;
    let about = fs::symlink_metadata(dir).map_err(|_| Error::Storage("their folder is gone"))?;
    if !about.is_dir() || !is_private(&about) {
        return Err(Error::Storage("their folder is open to other users"));
    }
    Ok(())
}

fn is_private(about: &fs::Metadata) -> bool {
    about.uid() == nix::unistd::geteuid().as_raw() && about.mode() & 0o077 == 0
}

fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).mode(0o600);
    options
}

/// Reads a file that belongs to this user alone; any other is refused.
pub(crate) fn read_private(path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    let about = fs::symlink_metadata(path)?;
    if !about.is_file() || !is_private(&about) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    File::open(path)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut new = path.as_os_str().to_owned();
    new.push(NEW);
    let new = PathBuf::from(new);
    // A leftover would keep its own mode.
    let _ = fs::remove_file(&new);
    let mut file = private_file().create_new(true).open(&new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&new, path)?;
    path.parent().map_or(Ok(()), sync_dir)
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A folder that goes away with the test.
    pub struct Folder(pub PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Self {
            let unique = crypto::hex(&crypto::random::<8>().unwrap());
            let path = std::env::temp_dir().join(format!("uur-account-{name}-{unique}"));
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn open(dir: &Path, context: &str, key: &MasterKey) -> Result<Store> {
        Store::open(dir, context.into(), key)
    }

    #[test]
    fn files_open_only_with_their_key_owner_and_name() {
        let folder = Folder::new("store");
        let key = MasterKey::generate().unwrap();
        let store = open(&folder.0, "one", &key).unwrap();
        store.write("a", &"content-of-a").unwrap();
        assert_eq!(store.read::<String>("a").unwrap().unwrap(), "content-of-a");
        assert_eq!(store.read::<String>("b").unwrap(), None);
        let raw = fs::read(folder.0.join("a")).unwrap();
        assert!(!raw.windows(7).any(|part| part == b"content"));

        fs::copy(folder.0.join("a"), folder.0.join("b")).unwrap();
        assert!(store.read::<String>("b").is_err(), "another name");
        drop(store);
        let other = open(&folder.0, "two", &key).unwrap();
        assert!(other.read::<String>("a").is_err(), "another owner");
        drop(other);
        let other = open(&folder.0, "one", &MasterKey::generate().unwrap()).unwrap();
        assert!(other.read::<String>("a").is_err(), "another key");
        drop(other);

        let mut changed = raw;
        *changed.last_mut().unwrap() ^= 1;
        fs::write(folder.0.join("a"), changed).unwrap();
        let store = open(&folder.0, "one", &key).unwrap();
        assert!(store.read::<String>("a").is_err(), "a changed byte");
    }

    #[test]
    fn only_the_user_may_reach_the_files() {
        let folder = Folder::new("modes");
        let key = MasterKey::generate().unwrap();
        let store = open(&folder.0, "one", &key).unwrap();
        store.write("a", &1).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder.0), 0o700);
        assert_eq!(mode(&folder.0.join("a")), 0o600);
        let allow = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(&folder.0.join("a"), 0o644);
        assert!(store.read::<i32>("a").is_err());
        drop(store);
        allow(&folder.0, 0o755);
        assert!(open(&folder.0, "one", &key).is_err());
    }

    #[test]
    fn one_program_at_a_time_and_leftovers_go() {
        let folder = Folder::new("lock");
        let key = MasterKey::generate().unwrap();
        let store = open(&folder.0, "one", &key).unwrap();
        assert!(!has_files(&folder.0).unwrap());
        store.write("a", &1).unwrap();
        assert!(has_files(&folder.0).unwrap());
        assert!(open(&folder.0, "one", &key).is_err());
        fs::write(folder.0.join("site-x.new"), "half").unwrap();
        drop(store);
        let store = open(&folder.0, "one", &key).unwrap();
        assert!(!folder.0.join("site-x.new").exists());
        assert!(store.sites().unwrap().is_empty());
    }
}
