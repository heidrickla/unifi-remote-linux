//! What the service keeps between runs, in files only its own user can read.

use crate::codec::CodecChoice;
use proto::{IceServer, Secret, access::AccessKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use source::View;
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const PAIRING: &str = "pairing.json";
const PASSWORD: &str = "password.json";
const SETTINGS: &str = "settings.json";

/// This machine's place in Site Manager.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub device_id: String,
    pub token: Secret,
    pub relay: String,
    pub ice_servers: Vec<IceServer>,
    /// What the backend last recorded about the connection password.
    pub password_reported: Option<bool>,
}

#[derive(Serialize, Deserialize)]
struct StoredPassword {
    key: Secret,
    /// Made from a typed password, which holds for one device id only.
    #[serde(default)]
    typed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceChoice {
    /// The desktop when someone is signed in to one, the console otherwise.
    #[default]
    Auto,
    Desktop,
    Console,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub source: SourceChoice,
    /// The monitor a session with the desktop starts with, or all of them.
    pub monitor: View,
    /// A viewer sees the screen and can do nothing to it.
    pub view_only: bool,
    /// The most video to send, in bits per second, whatever the viewer asks for.
    pub max_bitrate: Option<u32>,
    /// Nobody may connect until this is lifted.
    pub closed: bool,
    pub performance: Performance,
}

/// What can make a connection faster. Each can be turned off, and compared with and without.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Performance {
    pub codec: CodecChoice,
    /// Describes H.264 in the offer with an `fmtp` line. The vendor's agents leave it out.
    pub format_line: bool,
    /// Lets a large frame leave over a moment instead of all at once.
    pub pacing: bool,
    /// Asks the viewer's browser to show frames at once instead of smoothing them.
    pub playout_delay: bool,
    /// Follows the bandwidth that packet arrival times show, instead of losses alone.
    pub arrival_estimate: bool,
    /// For how many seconds a session outlives the relay connection it came from.
    pub relay_grace: u32,
}

impl Default for Performance {
    /// What changes the offer or the relay's view stays off until a session with Site Manager has
    /// shown that it does no harm, and pacing because it slows large frames on a fast network.
    fn default() -> Self {
        Self {
            codec: CodecChoice::Auto,
            format_line: true,
            pacing: false,
            playout_delay: false,
            arrival_estimate: false,
            relay_grace: 120,
        }
    }
}

#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open(dir: &Path) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        Ok(Self { dir: dir.into() })
    }

    pub fn pairing(&self) -> io::Result<Option<Pairing>> {
        self.read(PAIRING)
    }

    pub fn set_pairing(&self, pairing: Option<&Pairing>) -> io::Result<()> {
        self.write(PAIRING, pairing)
    }

    /// The connection password, when one is set. A damaged file is an error and not "none", so
    /// that it cannot open the machine to someone without the password.
    pub fn password(&self) -> io::Result<Option<AccessKey>> {
        let password: Option<StoredPassword> = self.read(PASSWORD)?;
        password
            .map(|p| AccessKey::read(&p.key.0))
            .transpose()
            .map_err(|error| damaged(PASSWORD, error))
    }

    pub fn set_password(&self, key: Option<&AccessKey>, typed: bool) -> io::Result<()> {
        let password = key.map(|key| StoredPassword {
            key: Secret(key.text()),
            typed,
        });
        self.write(PASSWORD, password.as_ref())
    }

    /// Forgets the pairing, and with it a typed password: its key is worth nothing under the
    /// device id of another pairing.
    pub fn forget_pairing(&self) -> io::Result<()> {
        self.set_pairing(None)?;
        let password: Option<StoredPassword> = self.read(PASSWORD)?;
        if password.is_some_and(|password| password.typed) {
            self.set_password(None, false)?;
        }
        Ok(())
    }

    pub fn settings(&self) -> io::Result<Settings> {
        Ok(self.read(SETTINGS)?.unwrap_or_default())
    }

    pub fn set_settings(&self, settings: &Settings) -> io::Result<()> {
        self.write(SETTINGS, Some(settings))
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> io::Result<Option<T>> {
        match fs::read(self.dir.join(name)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                // The position only: the error's own text can quote the content.
                .map_err(|error| damaged(name, format!("line {}", error.line()))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Replaces a file whole, so a crash leaves the old one or the new one.
    fn write<T: Serialize>(&self, name: &str, value: Option<&T>) -> io::Result<()> {
        let path = self.dir.join(name);
        let Some(value) = value else {
            return match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        };
        let new = self.dir.join(format!("{name}.new"));
        // A leftover from a crash would keep its own mode.
        let _ = fs::remove_file(&new);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(value)?)?;
        file.sync_all()?;
        fs::rename(new, path)
    }
}

fn damaged(name: &str, why: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{name} is damaged ({why})"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn what_is_kept_comes_back_and_only_the_owner_reads_it() {
        let dir = std::env::temp_dir().join(format!("uur-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::open(&dir).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(store.pairing().unwrap(), None);
        assert_eq!(store.settings().unwrap(), Settings::default());

        let pairing = Pairing {
            device_id: "aa:bb:cc:dd:ee:ff".into(),
            token: Secret("token".into()),
            relay: "wss://relay.example/".into(),
            ice_servers: vec![],
            password_reported: Some(false),
        };
        store.set_pairing(Some(&pairing)).unwrap();
        assert_eq!(store.pairing().unwrap(), Some(pairing));
        assert_eq!(mode(&dir.join(PAIRING)), 0o600);
        store.set_pairing(None).unwrap();
        store.set_pairing(None).unwrap();
        assert_eq!(store.pairing().unwrap(), None);

        let key = AccessKey::generate().unwrap();
        store.set_password(Some(&key), false).unwrap();
        store.forget_pairing().unwrap();
        assert_eq!(store.password().unwrap(), Some(key.clone()));
        store.set_password(Some(&key), true).unwrap();
        store.forget_pairing().unwrap();
        assert_eq!(store.password().unwrap(), None);
        store.set_password(Some(&key), true).unwrap();
        fs::write(dir.join(PASSWORD), "{\"key\": \"secret").unwrap();
        let error = store.password().unwrap_err().to_string();
        assert!(!error.contains("secret"), "{error}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
