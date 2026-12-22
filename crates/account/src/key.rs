//! Where the master key is kept: in the user's Secret Service on a desktop, and for the machine
//! in a systemd credential or, without systemd, a file only root can read.

use crate::{
    crypto,
    error::{Error, Result},
    store::{MasterKey, private_dir, read_private, write_private},
};
use std::{
    collections::HashMap,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use zbus::{
    Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant,
    export::ordered_stream::OrderedStreamExt,
};
use zeroize::Zeroizing;

/// The credential's name for systemd, in a unit's `LoadCredentialEncrypted=` as well.
pub const CREDENTIAL: &str = "unifi-remote-linux-account";
const PLAIN_FILE: &str = "account.key";
const SEALED_FILE: &str = "account.cred";

/// Where the machine's key came from, for the one sentence setup says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptIn {
    SystemdCredential,
    RootFile,
}

/// The machine's key from `dir`, made on first use. `in_use` says that there are files under an
/// earlier key: then a missing key is an error, since a new one would lose them.
pub fn machine_key(dir: &Path, in_use: bool) -> Result<(MasterKey, KeptIn)> {
    let given = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
    machine_key_from(given.as_deref(), dir, in_use)
}

fn machine_key_from(given: Option<&Path>, dir: &Path, in_use: bool) -> Result<(MasterKey, KeptIn)> {
    if let Some(given) = given {
        let path = given.join(CREDENTIAL);
        // systemd owns this folder and sees to who can read it.
        match fs::read(path).map(Zeroizing::new) {
            Ok(text) => return Ok((from_text(&text)?, KeptIn::SystemdCredential)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(Error::Key("systemd's credential cannot be read")),
        }
    }
    private_dir(dir)?;
    let (sealed, plain) = (dir.join(SEALED_FILE), dir.join(PLAIN_FILE));
    if let Some(sealed) = existing(&sealed)? {
        let text = systemd_creds("decrypt", &sealed).ok_or(Error::Key(
            "systemd cannot open its credential on this machine",
        ))?;
        return Ok((from_text(&text)?, KeptIn::SystemdCredential));
    }
    if let Some(text) = existing(&plain)? {
        return Ok((from_text(&text)?, KeptIn::RootFile));
    }
    if in_use {
        return Err(Error::Key("it is missing, and only it opens them"));
    }
    let key = MasterKey::generate()?;
    let text = Zeroizing::new(crypto::to_base64(key.expose()));
    let failed = |_| Error::Key("it cannot be written");
    // Sealed and opened once: a credential that this machine cannot open again is worth nothing.
    let sealed_text = systemd_creds("encrypt", text.as_bytes()).filter(|sealed| {
        systemd_creds("decrypt", sealed).is_some_and(|back| *back == *text.as_bytes())
    });
    match sealed_text {
        Some(text) => {
            write_private(&sealed, &text).map_err(failed)?;
            Ok((key, KeptIn::SystemdCredential))
        }
        None => {
            write_private(&plain, text.as_bytes()).map_err(failed)?;
            Ok((key, KeptIn::RootFile))
        }
    }
}

/// Removes the machine's key, once nothing is stored under it.
pub fn forget_machine_key(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(Error::Key("it cannot be removed"))
        }
        _ => Ok(()),
    }
}

fn existing(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    match read_private(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Key(
            "its file cannot be read or is open to other users",
        )),
    }
}

fn from_text(text: &[u8]) -> Result<MasterKey> {
    let text = std::str::from_utf8(text).ok();
    let bytes = text.and_then(crypto::base64).map(Zeroizing::new);
    bytes
        .and_then(|bytes| MasterKey::from_bytes(&bytes))
        .ok_or(Error::Key("it is damaged"))
}

/// The key goes through pipes only: not in an argument, a variable or a file. `None` when systemd
/// is not there or will not do it.
fn systemd_creds(what: &str, input: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut child = Command::new("systemd-creds")
        .args([what, &format!("--name={CREDENTIAL}"), "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = child.stdin.take()?.write_all(input);
    let output = child.wait_with_output().ok()?;
    let good = sent.is_ok() && output.status.success() && !output.stdout.is_empty();
    good.then(|| Zeroizing::new(output.stdout))
}

const SERVICE: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const DEFAULT: &str = "/org/freedesktop/secrets/aliases/default";
const NONE: &str = "/";

/// A secret as the Secret Service sends it: session, parameters, value, content type.
type Sent = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);
type Properties<'a> = HashMap<&'a str, Variant<'a>>;

/// This user's key from the Secret Service, made on first use. Runs as the user. `in_use` as in
/// [`machine_key`].
pub fn desktop_key(in_use: bool) -> Result<MasterKey> {
    zbus::block_on(async {
        let keyring = Keyring::open().await?;
        match keyring.find().await? {
            Some(key) => Ok(key),
            None if in_use => Err(Error::Key("it is missing, and only it opens them")),
            None => keyring.create().await,
        }
    })
}

/// Removes this user's key from the Secret Service, once nothing is stored under it.
pub fn forget_desktop_key() -> Result<()> {
    zbus::block_on(async { Keyring::open().await?.delete().await })
}

struct Keyring {
    bus: Connection,
    session: OwnedObjectPath,
}

/// What a call failed with stays inside: it can quote what was sent.
fn unavailable(_: zbus::Error) -> Error {
    Error::Key("no Secret Service answers; on a computer without a desktop use a machine account")
}

impl Keyring {
    async fn open() -> Result<Self> {
        let bus = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(25))
            .build()
            .await
            .map_err(unavailable)?;
        // Without encryption on the way: only this user's own programs can listen on this bus, and
        // those can ask for the key themselves.
        let (_, session): (OwnedVariant, OwnedObjectPath) = call(
            &bus,
            ROOT,
            "Service",
            "OpenSession",
            &("plain", Variant::from("")),
        )
        .await?;
        Ok(Self { bus, session })
    }

    fn attributes() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("application", "unifi-remote-linux"),
            ("purpose", "account-master-key"),
        ])
    }

    /// Our items that can be read, and those behind a locked collection.
    async fn search(&self) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)> {
        let attributes = (Self::attributes(),);
        call(&self.bus, ROOT, "Service", "SearchItems", &attributes).await
    }

    async fn delete(&self) -> Result<()> {
        let (open, locked) = self.search().await?;
        for item in open.iter().chain(&locked) {
            let (prompt,): (OwnedObjectPath,) =
                call(&self.bus, item.as_str(), "Item", "Delete", &()).await?;
            self.prompt(&prompt).await?;
        }
        Ok(())
    }

    async fn find(&self) -> Result<Option<MasterKey>> {
        let (open, locked) = self.search().await?;
        let item = match (open.into_iter().next(), locked.into_iter().next()) {
            (Some(item), _) => item,
            (None, Some(item)) => {
                self.unlock(item.as_str()).await?;
                item
            }
            (None, None) => return Ok(None),
        };
        let (secret,): (Sent,) = call(
            &self.bus,
            item.as_str(),
            "Item",
            "GetSecret",
            &(&self.session,),
        )
        .await?;
        from_text(&Zeroizing::new(secret.2)).map(Some)
    }

    async fn create(&self) -> Result<MasterKey> {
        self.unlock(DEFAULT).await?;
        let key = MasterKey::generate()?;
        let text = Zeroizing::new(crypto::to_base64(key.expose()));
        let properties: Properties = HashMap::from([
            (
                "org.freedesktop.Secret.Item.Label",
                Variant::from("Remote Desktop for UniFi: key for stored sign-ins"),
            ),
            (
                "org.freedesktop.Secret.Item.Attributes",
                Variant::from(Self::attributes()),
            ),
        ]);
        let secret = (
            &self.session,
            Vec::<u8>::new(),
            text.as_bytes(),
            "text/plain",
        );
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = call(
            &self.bus,
            DEFAULT,
            "Collection",
            "CreateItem",
            &(properties, secret, true),
        )
        .await?;
        self.prompt(&prompt).await?;
        // Read back: a key that was not kept would lose everything stored under it.
        match self.find().await? {
            Some(kept) if kept.expose() == key.expose() => Ok(key),
            _ => Err(Error::Key("the Secret Service did not keep it")),
        }
    }

    async fn unlock(&self, object: &str) -> Result<()> {
        let object = zbus::ObjectPath::try_from(object).map_err(unavailable)?;
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
            call(&self.bus, ROOT, "Service", "Unlock", &(vec![object],)).await?;
        self.prompt(&prompt).await
    }

    /// Shows the desktop's own question, when it has one, and waits until the person answers.
    async fn prompt(&self, prompt: &OwnedObjectPath) -> Result<()> {
        if prompt.as_str() == NONE {
            return Ok(());
        }
        let prompt = Proxy::new(
            &self.bus,
            SERVICE,
            prompt.as_str(),
            "org.freedesktop.Secret.Prompt",
        )
        .await
        .map_err(unavailable)?;
        // Listened for before asking, so that a quick answer is not missed.
        let mut done = prompt
            .receive_signal("Completed")
            .await
            .map_err(unavailable)?;
        prompt
            .call_noreply("Prompt", &("",))
            .await
            .map_err(unavailable)?;
        const LOCKED: Error = Error::Key("the keyring stayed locked");
        let answer = done.next().await.ok_or(LOCKED)?;
        let (dismissed, _): (bool, OwnedVariant) =
            answer.body().deserialize().map_err(unavailable)?;
        if dismissed { Err(LOCKED) } else { Ok(()) }
    }
}

async fn call<B, R>(bus: &Connection, path: &str, part: &str, method: &str, body: &B) -> Result<R>
where
    B: serde::Serialize + zbus::DynamicType,
    R: for<'d> zbus::wire::DynamicDeserialize<'d>,
{
    let interface = format!("org.freedesktop.Secret.{part}");
    let answer = bus
        .call_method(Some(SERVICE), path, Some(interface.as_str()), method, body)
        .await
        .map_err(unavailable)?;
    answer.body().deserialize().map_err(unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::Folder;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_machines_key_is_made_once_and_never_replaced() {
        let folder = Folder::new("key");
        let get = |in_use| machine_key_from(None, &folder.0, in_use);
        let missing = get(true).err();
        assert!(matches!(missing, Some(Error::Key(_))), "files but no key");
        let (key, kept) = get(false).unwrap();
        assert_eq!(get(true).unwrap().0.expose(), key.expose());
        assert_eq!(get(false).unwrap().0.expose(), key.expose());

        let file = folder.0.join(match kept {
            KeptIn::SystemdCredential => SEALED_FILE,
            KeptIn::RootFile => PLAIN_FILE,
        });
        let allow = |mode| {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o640);
        assert!(get(false).is_err(), "others could read it");
        allow(0o600);
        fs::write(&file, "damaged").unwrap();
        assert!(get(false).is_err(), "damaged");
    }

    #[test]
    fn a_key_from_the_unit_comes_first() {
        let (given, folder) = (Folder::new("given"), Folder::new("own"));
        let key = MasterKey::generate().unwrap();
        private_dir(&given.0).unwrap();
        fs::write(given.0.join(CREDENTIAL), crypto::to_base64(key.expose())).unwrap();
        let (found, kept) = machine_key_from(Some(&given.0), &folder.0, true).unwrap();
        assert_eq!(
            (found.expose(), kept),
            (key.expose(), KeptIn::SystemdCredential)
        );
        assert!(!folder.0.exists());
    }
}
