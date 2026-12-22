//! The drives in a credential.

use crate::error::{Error, Result};
use account::{Credential, DriveAccess, Kind, Secret};
use serde::{Deserialize, Serialize};
use std::{fmt, net::Ipv4Addr};

/// Whether the machine at an address is the console with this id. In the service this is
/// `Account::check_console`, which also remembers the certificate.
pub type Check<'a> = &'a dyn Fn(Ipv4Addr, &str) -> account::Result<()>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveKind {
    Personal,
    Shared { role: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unavailable {
    /// The administrator switched it off.
    Off,
    /// It is encrypted and has to be unlocked on the UniFi side.
    Locked,
    /// The console reports a problem with it.
    Fault,
    /// Its name or addresses are not ones this app uses.
    Unusable,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "This drive is switched off. Ask your administrator.",
            Self::Locked => "This drive is locked. It has to be unlocked in UniFi first.",
            Self::Fault => "The console reports a problem with this drive.",
            Self::Unusable => "This drive's name or address cannot be used.",
        })
    }
}

/// One folder on a UniFi drive. It serializes for showing, without the login.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Drive {
    /// Stays the same between refreshes.
    pub id: String,
    pub site_name: String,
    pub share: String,
    pub kind: DriveKind,
    pub unavailable: Option<Unavailable>,
    /// Fastest first.
    pub(crate) addresses: Vec<Ipv4Addr>,
    pub(crate) port: u16,
    /// Ids of which the console behind the addresses must have one.
    #[serde(skip)]
    pub(crate) consoles: Vec<String>,
    #[serde(skip)]
    pub(crate) user: String,
    #[serde(skip)]
    pub(crate) password: Secret,
}

/// A drive with its login, for the process that mounts it. It goes over a socket that only this
/// process has, and nowhere else.
#[derive(Clone, Serialize, Deserialize)]
pub struct Packed {
    id: String,
    site_name: String,
    share: String,
    kind: DriveKind,
    unavailable: Option<Unavailable>,
    addresses: Vec<Ipv4Addr>,
    port: u16,
    consoles: Vec<String>,
    user: String,
    password: Secret,
}

impl From<Drive> for Packed {
    fn from(drive: Drive) -> Self {
        Self {
            id: drive.id,
            site_name: drive.site_name,
            share: drive.share,
            kind: drive.kind,
            unavailable: drive.unavailable,
            addresses: drive.addresses,
            port: drive.port,
            consoles: drive.consoles,
            user: drive.user,
            password: drive.password,
        }
    }
}

impl From<Packed> for Drive {
    fn from(packed: Packed) -> Self {
        Self {
            id: packed.id,
            site_name: packed.site_name,
            share: packed.share,
            kind: packed.kind,
            unavailable: packed.unavailable,
            addresses: packed.addresses,
            port: packed.port,
            consoles: packed.consoles,
            user: packed.user,
            password: packed.password,
        }
    }
}

/// All drives of a workspace, also those that cannot be connected now.
pub fn drives(credential: &Credential) -> Vec<Drive> {
    let services = credential.services();
    let all = services.drives.iter();
    all.flat_map(|access| of(credential, access)).collect()
}

fn of(credential: &Credential, access: &DriveAccess) -> Vec<Drive> {
    let (global, smb) = (&credential.global, &access.nas.smb);
    let Some(own) = &access.own.smb else {
        return Vec::new();
    };
    let site = &access.own.site_id;
    let consoles = match credential.kind {
        Kind::Console => vec![global.standard_id.clone()],
        Kind::Organization => {
            let here = global.consoles.iter().filter(|c| c.site_ids.contains(site));
            let ids = here.map(|console| console.standard_id_hashed.clone());
            ids.filter(|id| !id.is_empty()).collect()
        }
    };
    let mut addresses: Vec<_> = smb
        .network_interfaces
        .iter()
        .filter_map(|at| Some((speed(&at.max_speed), usable(&at.address)?)))
        .collect();
    addresses.sort_by(|a, b| b.0.total_cmp(&a.0));
    let port = smb.port.map_or(Some(445), |port| u16::try_from(port).ok());
    let port = port.filter(|port| *port != 0);
    let login = is_plain(&own.user) && is_plain(own.password.expose());
    let base = Drive {
        id: String::new(),
        site_name: access.site_name.clone(),
        share: String::new(),
        kind: DriveKind::Personal,
        unavailable: if !access.nas.enable || !smb.enable || !access.own.enabled {
            Some(Unavailable::Off)
        } else if access.nas.has_error {
            Some(Unavailable::Fault)
        } else if consoles.is_empty() || addresses.is_empty() || port.is_none() || !login {
            Some(Unavailable::Unusable)
        } else {
            None
        },
        addresses: addresses.into_iter().map(|(_, address)| address).collect(),
        port: port.unwrap_or(445),
        consoles,
        user: own.user.clone(),
        password: own.password.clone(),
    };
    let drive = |share: &str, kind, enabled: bool, locked: bool| {
        let own = match (enabled, locked) {
            _ if !is_share(share) => Some(Unavailable::Unusable),
            (false, _) => Some(Unavailable::Off),
            (_, true) => Some(Unavailable::Locked),
            _ => None,
        };
        Drive {
            id: format!("{site}/{share}"),
            share: share.into(),
            kind,
            unavailable: base.unavailable.or(own),
            ..base.clone()
        }
    };
    let personal = own.drives.personal.iter();
    let personal = personal.map(|own| {
        drive(
            &own.share_name,
            DriveKind::Personal,
            own.enabled,
            own.locked,
        )
    });
    let shared = own.drives.shared_drive_detail.iter().map(|shared| {
        let role = shared.role.clone();
        drive(
            &shared.share_name,
            DriveKind::Shared { role },
            true,
            shared.locked,
        )
    });
    personal.chain(shared).collect()
}

/// The number in a text like `10000` or `2.5 Gbps`; the servers' unit is not known.
fn speed(text: &str) -> f64 {
    let number = text.trim_start_matches(|c: char| !c.is_ascii_digit());
    let end = number.find(|c: char| !c.is_ascii_digit() && c != '.');
    number[..end.unwrap_or(number.len())].parse().unwrap_or(0.0)
}

/// An address of one machine on a network, written as four numbers and nothing else.
fn usable(text: &str) -> Option<Ipv4Addr> {
    let address: Ipv4Addr = text.parse().ok()?;
    let special = address.is_loopback()
        || address.is_unspecified()
        || address.is_broadcast()
        || address.is_multicast();
    (!special).then_some(address)
}

/// Letters, digits, space, `_`, `-` and `.`, beginning with a letter or digit, at most 80.
pub(crate) fn is_share(name: &str) -> bool {
    let inner = |c: char| c.is_alphanumeric() || " _-.".contains(c);
    name.starts_with(char::is_alphanumeric)
        && name.chars().all(inner)
        && name.chars().count() <= 80
        && !name.ends_with([' ', '.'])
}

/// The login goes to the mounting programs line by line.
fn is_plain(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(char::is_control)
}

impl Drive {
    /// Whether the machine at the address is the drive's console. The only way to a mount leads
    /// through here.
    pub(crate) fn check(&self, address: Ipv4Addr, check: Check) -> Result<()> {
        let mut result = Err(Error::Unusable("the drive's console is not named"));
        for console in &self.consoles {
            match check(address, console) {
                Ok(()) => return Ok(()),
                Err(account::Error::Unreachable(_)) => return Err(Error::Unreachable(address)),
                Err(error) => result = Err(Error::NotChecked(error)),
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mock_console::Mock;
    use serde_json::{Value, json};

    fn listed(change: impl FnOnce(&mut Value, &mut Value)) -> Vec<Drive> {
        let mock = Mock::start();
        let (mut user, mut global) = mock.world(|world| {
            world.offer_drive(&[[192, 168, 77, 20].into()], 445, &[]);
            let mut user = world.user["organization"].clone();
            user["aes_key"] = "".into();
            (user, world.global["organization"].clone())
        });
        change(&mut user["services"]["drive"]["list"][0], &mut global);
        let secret = |value: Value| Secret::new(value.to_string());
        let credential = Credential::read(Kind::Organization, &secret(user), &secret(global));
        drives(&credential.unwrap())
    }

    #[test]
    fn the_list_says_what_can_be_connected() {
        let with = |name: &str, more: Value| {
            let mut shared = json!({"id": name, "share_name": name, "role": "editor"});
            shared
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            shared
        };
        let found = listed(|user, _| {
            user["smb"]["drives"]["shared_drive_detail"] = json!([
                with("Shared Docs", json!({})),
                with("Safe", json!({"locked": true})),
                with("../etc", json!({})),
                with("a/b", json!({})),
                with("-o", json!({})),
                with("Büro Süd", json!({})),
                with("x".repeat(81).as_str(), json!({})),
            ]);
        });
        let states: Vec<_> = found
            .iter()
            .map(|d| (d.share.as_str(), d.unavailable))
            .collect();
        const BAD: Option<Unavailable> = Some(Unavailable::Unusable);
        assert_eq!(
            states,
            [
                ("Pat", None),
                ("Shared Docs", None),
                ("Safe", Some(Unavailable::Locked)),
                ("../etc", BAD),
                ("a/b", BAD),
                ("-o", BAD),
                ("Büro Süd", None),
                ("x".repeat(81).as_str(), BAD),
            ]
        );
        assert_eq!(found[1].id, "site-1/Shared Docs");
        let shown = serde_json::to_string(&found).unwrap();
        assert!(!shown.contains(found[0].password.expose()));

        for (pointer, value, why) in [
            ("/enabled", json!(false), Unavailable::Off),
            (
                "/smb/drives/personal/enabled",
                json!(false),
                Unavailable::Off,
            ),
            (
                "/smb/drives/personal/locked",
                json!(true),
                Unavailable::Locked,
            ),
            ("/smb/password", json!("two\nlines"), Unavailable::Unusable),
            ("/smb/user", json!(""), Unavailable::Unusable),
        ] {
            let found = listed(|user, _| *user.pointer_mut(pointer).unwrap() = value);
            assert_eq!(found[0].unavailable, Some(why), "{pointer}");
        }
    }

    #[test]
    fn addresses_come_fastest_first_and_only_real_ones() {
        let found = listed(|_, global| {
            let list = &mut global["services"]["drive"]["list"][0]["credential"]["smb"];
            list["network_interfaces"] = json!([
                {"address": "10.0.0.1", "max_speed": "1000"},
                {"address": "10.0.0.2", "max_speed": "10000 Mbps"},
                {"address": "drive.example", "max_speed": "99999"},
                {"address": "127.0.0.1", "max_speed": "99999"},
                {"address": "10.0.0.3,ro", "max_speed": "99999"},
                {"address": "10.0.0.4"},
            ]);
            list["port"] = 1445.into();
        });
        let wanted = [[10, 0, 0, 2], [10, 0, 0, 1], [10, 0, 0, 4]].map(Ipv4Addr::from);
        assert_eq!(
            (found[0].addresses.as_slice(), found[0].port),
            (&wanted[..], 1445)
        );
        // Which console it has to be must be known.
        let unnamed = listed(|_, global| global["consoles"] = json!([]));
        assert_eq!(unnamed[0].unavailable, Some(Unavailable::Unusable));
    }

    #[test]
    fn an_address_passes_only_as_one_of_the_sites_consoles() {
        let mut drive = listed(|_, _| {}).remove(0);
        drive.consoles = vec!["one".into(), "two".into()];
        let address = drive.addresses[0];
        let is = |right: &'static str| {
            move |at, console: &str| match console == right {
                true => Ok(()),
                false => Err(account::Error::OtherConsole(at)),
            }
        };
        assert_eq!(drive.check(address, &is("two")), Ok(()));
        let other = account::Error::OtherConsole(address);
        assert_eq!(
            drive.check(address, &is("x")),
            Err(Error::NotChecked(other))
        );
        drive.consoles.clear();
        assert!(drive.check(address, &|_, _| Ok(())).is_err());
    }
}
