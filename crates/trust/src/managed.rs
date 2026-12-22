//! Settings an administrator gives to everyone on this machine, and may fix.

use account::organization_name;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fmt, fs,
    io::{ErrorKind, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

const FILE: &str = "/etc/unifi-remote-linux/managed.toml";
const MAX: u64 = 64 * 1024;
const ORGANIZATION: &str = "OrgDomain";

/// A setting that is on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    CheckUpdate,
    LaunchAtStartup,
    ConnectWiFiOnStartup,
    ConnectVpnOnStartup,
    AutoReconnectWiFi,
    /// Ours: a request for the screen that nobody answers is refused instead of allowed.
    RefuseUnansweredScreenSharing,
}

/// A value and whether the person may change it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub value: bool,
    pub enforced: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct File {
    org_domain: Option<String>,
    check_update: Option<bool>,
    launch_at_startup: Option<bool>,
    #[serde(rename = "ConnectWiFiOnStartup")]
    connect_wifi_on_startup: Option<bool>,
    connect_vpn_on_startup: Option<bool>,
    #[serde(rename = "AutoReconnectWiFi")]
    auto_reconnect_wifi: Option<bool>,
    refuse_unanswered_screen_sharing: Option<bool>,
    #[serde(default, rename = "enforce")]
    enforce: BTreeSet<String>,
}

/// The file is there and cannot be followed. Nobody should be signed in until it is mended, since
/// it may say who must not be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unusable {
    /// Someone other than root can change it, or the folder it is in.
    NotOnlyRoots,
    Unreadable,
    /// What is wrong, for the administrator.
    Form(String),
}

impl std::error::Error for Unusable {}

impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotOnlyRoots => {
                write!(
                    f,
                    "{FILE} and its folder must belong to root and be writable by nobody else."
                )
            }
            Self::Unreadable => write!(f, "{FILE} cannot be read."),
            Self::Form(what) => write!(f, "{FILE} has a mistake: {what}"),
        }
    }
}

/// What an administrator set. Without a file: nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Managed(File);

impl Managed {
    pub fn read() -> Result<Self, Unusable> {
        Self::read_from(Path::new(FILE), 0)
    }

    fn read_from(path: &Path, root: u32) -> Result<Self, Unusable> {
        let only_roots = |about: &fs::Metadata| about.uid() == root && about.mode() & 0o022 == 0;
        let file = match fs::File::open(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            other => other.map_err(|_| Unusable::Unreadable)?,
        };
        let about = file.metadata().map_err(|_| Unusable::Unreadable)?;
        let folder = path.parent().and_then(|folder| fs::metadata(folder).ok());
        if !only_roots(&about) || !folder.is_some_and(|folder| only_roots(&folder)) {
            return Err(Unusable::NotOnlyRoots);
        }
        let mut text = String::new();
        let read = file.take(MAX).read_to_string(&mut text);
        match read {
            Ok(_) if about.is_file() && about.len() < MAX => Self::parse(&text),
            _ => Err(Unusable::Unreadable),
        }
    }

    fn parse(text: &str) -> Result<Self, Unusable> {
        let form = |what: String| Unusable::Form(what);
        let mut file: File = toml::from_str(text).map_err(|error| form(error.message().into()))?;
        if let Some(name) = &mut file.org_domain {
            *name = organization_name(name)
                .map_err(|_| form(format!("{ORGANIZATION} is not an organization's name")))?;
        }
        let managed = Self(file);
        // Anything that cannot be enforced must be told, or the administrator would rely on it.
        for name in &managed.0.enforce {
            let has_value = match name.as_str() {
                ORGANIZATION => managed.0.org_domain.is_some(),
                "CheckUpdate" => managed.0.check_update.is_some(),
                "LaunchAtStartup" => managed.0.launch_at_startup.is_some(),
                "ConnectWiFiOnStartup" => managed.0.connect_wifi_on_startup.is_some(),
                "ConnectVpnOnStartup" => managed.0.connect_vpn_on_startup.is_some(),
                "RefuseUnansweredScreenSharing" => {
                    managed.0.refuse_unanswered_screen_sharing.is_some()
                }
                _ => return Err(form(format!("\"{name}\" cannot be enforced"))),
            };
            if !has_value {
                return Err(form(format!("\"{name}\" is enforced and has no value")));
            }
        }
        Ok(managed)
    }

    /// An enforced value wins, then the person's, then the machine's, then the default.
    pub fn flag(&self, flag: Flag, person: Option<bool>, default: bool) -> Setting {
        let file = &self.0;
        let (name, machine) = match flag {
            Flag::CheckUpdate => ("CheckUpdate", file.check_update),
            Flag::LaunchAtStartup => ("LaunchAtStartup", file.launch_at_startup),
            Flag::ConnectWiFiOnStartup => ("ConnectWiFiOnStartup", file.connect_wifi_on_startup),
            Flag::ConnectVpnOnStartup => ("ConnectVpnOnStartup", file.connect_vpn_on_startup),
            Flag::AutoReconnectWiFi => ("AutoReconnectWiFi", file.auto_reconnect_wifi),
            Flag::RefuseUnansweredScreenSharing => (
                "RefuseUnansweredScreenSharing",
                file.refuse_unanswered_screen_sharing,
            ),
        };
        let enforced = file.enforce.contains(name);
        let value = match machine.filter(|_| enforced) {
            Some(value) => value,
            None => person.or(machine).unwrap_or(default),
        };
        Setting { value, enforced }
    }

    /// The organization to fill in when someone signs in.
    pub fn organization(&self) -> Option<&str> {
        self.0.org_domain.as_deref()
    }

    /// Whether a sign-in to this organization may be made or kept; `None` stands for a console
    /// without an organization. Ask when a link is opened, after the lookup, before a sign-in is
    /// kept and at every start.
    pub fn allows(&self, organization: Option<&str>) -> bool {
        if !self.0.enforce.contains(ORGANIZATION) {
            return true;
        }
        let name = organization.and_then(|name| organization_name(name).ok());
        name.is_some() && name == self.0.org_domain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn enforced_then_the_persons_then_the_machines_then_the_default() {
        let managed = Managed::parse(
            "CheckUpdate = false\nConnectVpnOnStartup = true\nRefuseUnansweredScreenSharing = true\n\
             enforce = [\"ConnectVpnOnStartup\", \"RefuseUnansweredScreenSharing\"]",
        )
        .unwrap();
        let flag = |flag, person| {
            let Setting { value, enforced } = managed.flag(flag, person, true);
            (value, enforced)
        };
        assert_eq!(flag(Flag::ConnectVpnOnStartup, Some(false)), (true, true));
        assert_eq!(
            flag(Flag::RefuseUnansweredScreenSharing, Some(false)),
            (true, true)
        );
        assert_eq!(flag(Flag::CheckUpdate, Some(true)), (true, false));
        assert_eq!(flag(Flag::CheckUpdate, None), (false, false));
        assert_eq!(flag(Flag::AutoReconnectWiFi, None), (true, false));
    }

    #[test]
    fn an_enforced_organization_allows_no_other() {
        let text = "OrgDomain = \"Acme.ui.com\"\n";
        let free = Managed::parse(text).unwrap();
        assert_eq!(free.organization(), Some("acme"));
        assert!(free.allows(Some("other")) && free.allows(None));
        let fixed = Managed::parse(&format!("{text}enforce = [\"OrgDomain\"]")).unwrap();
        for (name, good) in [
            (Some("acme"), true),
            (Some("ACME.ui.com"), true),
            (Some("other"), false),
            (Some("acme.evil.example"), false),
            (Some(""), false),
            (None, false),
        ] {
            assert_eq!(fixed.allows(name), good, "{name:?}");
        }
        assert!(Managed::default().allows(None));
    }

    #[test]
    fn a_mistake_is_told_and_not_skipped() {
        for text in [
            "CheckUpdate = \"no\"",
            "ChekUpdate = false",
            "OrgDomain = \"a b\"",
            "enforce = [\"OrgDomain\"]",
            "AutoReconnectWiFi = true\nenforce = [\"AutoReconnectWiFi\"]",
            "enforce = [\"Everything\"]",
            "[",
        ] {
            assert!(
                matches!(Managed::parse(text), Err(Unusable::Form(_))),
                "{text}"
            );
        }
    }

    #[test]
    fn only_a_file_that_is_roots_alone_counts() {
        let folder = std::env::temp_dir().join(format!("uur-managed-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap()
        };
        mode(&folder, 0o755);
        let path = folder.join("managed.toml");
        let own = fs::metadata(&folder).unwrap().uid();
        assert_eq!(Managed::read_from(&path, own), Ok(Managed::default()));
        fs::write(&path, "CheckUpdate = false").unwrap();
        mode(&path, 0o644);
        assert!(
            Managed::read_from(&path, own)
                .unwrap()
                .0
                .check_update
                .is_some()
        );
        assert_eq!(
            Managed::read_from(&path, own + 1),
            Err(Unusable::NotOnlyRoots)
        );
        mode(&path, 0o664);
        assert_eq!(Managed::read_from(&path, own), Err(Unusable::NotOnlyRoots));
        mode(&path, 0o644);
        mode(&folder, 0o777);
        assert_eq!(Managed::read_from(&path, own), Err(Unusable::NotOnlyRoots));
        mode(&folder, 0o755);
        fs::write(&path, vec![b'#'; 70_000]).unwrap();
        assert_eq!(Managed::read_from(&path, own), Err(Unusable::Unreadable));
        fs::remove_dir_all(&folder).unwrap();
    }
}
