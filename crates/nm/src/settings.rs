//! From a workspace's data to a NetworkManager profile. Nothing here talks to anything.

use crate::error::{Error, Result};
use account::{Secret, WifiAccess, WiredAccess};
use base64::{Engine, prelude::BASE64_STANDARD as STANDARD};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use serde::Serialize;
use std::collections::BTreeMap;
use zbus::Variant;

/// A profile as NetworkManager takes it: sections with keys and values.
pub type Settings = BTreeMap<String, BTreeMap<String, Variant<'static>>>;

/// Wired sign-in is tried before the person's own profile. A port that does not ask for it costs
/// this long, once, before the next profile's turn.
const WIRED_FIRST: i32 = 10;
const WIRED_WAIT: i32 = 15;
const WIFI_WAIT: i32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Wifi,
    Wired,
}

/// Whose profile it is and for what. Kept in the profile itself, together with the profile's own
/// id: a copy that a person makes of one has another id and is theirs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub owner: String,
    pub site: String,
    pub kind: Kind,
    /// Not known to work yet, and gone after a restart of NetworkManager.
    pub trial: bool,
}

const MARK: &str = "unifi-remote-linux";

impl Mark {
    /// In the profile's `stable-id`, which may be any text and is different for each profile
    /// anyway. `user.data` would be the place, but netplan, which keeps the profiles on Ubuntu,
    /// loses it.
    fn write(&self, uuid: &str) -> String {
        let kind = match self.kind {
            Kind::Wifi => "wifi",
            Kind::Wired => "wired",
        };
        let state = if self.trial { "trial" } else { "kept" };
        // The site is last: its name comes from outside.
        format!("{MARK} {uuid} {} {kind} {state} {}", self.owner, self.site)
    }

    /// The mark of a profile of ours, and `None` for every other.
    pub fn read(settings: &Settings) -> Option<Self> {
        let mark: String = value(settings, "connection", "stable-id")?;
        let uuid: String = value(settings, "connection", "uuid")?;
        let mut parts = mark.splitn(6, ' ');
        if parts.next()? != MARK || parts.next()? != uuid {
            return None;
        }
        Some(Self {
            owner: parts.next()?.to_owned(),
            kind: match parts.next()? {
                "wifi" => Kind::Wifi,
                "wired" => Kind::Wired,
                _ => return None,
            },
            trial: match parts.next()? {
                "trial" => true,
                "kept" => false,
                _ => return None,
            },
            site: parts.next()?.to_owned(),
        })
    }
}

/// One value of a profile, when it is there and of this type.
pub fn value<T: TryFrom<Variant<'static>>>(
    settings: &Settings,
    part: &str,
    key: &str,
) -> Option<T> {
    let value = settings.get(part)?.get(key)?.try_clone().ok()?;
    T::try_from(value).ok()
}

/// The network to offer first: a healthy one without exceptions, else one that is available, else
/// one without exceptions, else any.
pub fn choose(networks: &[WifiAccess]) -> Option<&WifiAccess> {
    let score = |access: &&WifiAccess| {
        let (network, health) = (&access.network, &access.network.health);
        let healthy = health.available
            && health.running
            && health.configured
            && !health.no_ap
            && !health.ap_abnormal;
        let plain = network.exceptions.is_empty();
        match (healthy && plain, health.available, plain) {
            (true, ..) => 0,
            (_, true, _) => 1,
            (.., true) => 2,
            _ => 3,
        }
    };
    let offered = networks.iter().filter(|access| offered(access));
    offered.min_by_key(score)
}

pub fn offered(access: &WifiAccess) -> bool {
    access.network.enable && !access.network.deleted
}

/// What the scan says about a network, over all its access points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The key managements on offer, as NetworkManager numbers them.
    pub keys: u32,
}

const PSK: u32 = 0x100;
const SAE: u32 = 0x400;
const OWE: u32 = 0x800;

#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    username: String,
    password: Secret,
    ca: String,
    /// The name the server's certificate must have.
    server: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Security {
    Login(Login),
    Password(Secret),
    None,
}

/// A profile to be made.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    target: Target,
    security: Security,
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Wifi {
        ssid: String,
        hidden: bool,
        seen: Seen,
    },
    Wired {
        interface: String,
    },
}

/// What a new profile is made with besides [`Wanted`].
pub struct Making<'a> {
    pub mark: &'a Mark,
    pub uuid: &'a str,
    /// The file for [`Wanted::ca`].
    pub ca_file: &'a str,
    /// The only user who may use the profile and see its password; `None` for everyone.
    pub user: Option<&'a str>,
}

impl Wanted {
    pub fn wifi(access: &WifiAccess) -> Result<Self> {
        let network = &access.network;
        let ssid = network.ssid.clone();
        if ssid.is_empty() || ssid.len() > 32 || !printable(&ssid) {
            return Err(Error::Unusable("the network's name is not valid"));
        }
        let kind = network.wpa_type.to_ascii_lowercase();
        // The second is a spelling that UniFi has used.
        let login = kind.contains("enterprise") || kind.contains("enteprise");
        let security = if login {
            let certificate = &access.certificate;
            let server = match name_in(&certificate.cert) {
                Some(name) => Some(name),
                None => server_name(&network.domain)?,
            };
            Security::Login(login_with(
                &access.username,
                &access.password,
                &certificate.ca,
                server,
            )?)
        } else if access.password.is_empty() {
            if kind.contains("wpa") {
                return Err(Error::Unusable("the network's password is missing"));
            }
            Security::None
        } else {
            let password = access.password.expose();
            let good = (8..=63).contains(&password.len()) && password.is_ascii();
            if !good || !printable(password) {
                return Err(Error::Unusable("the network's password is not valid"));
            }
            Security::Password(access.password.clone())
        };
        Ok(Self {
            target: Target::Wifi {
                ssid,
                hidden: network.hide_ssid,
                seen: Seen::default(),
            },
            security,
        })
    }

    pub fn wired(access: &WiredAccess, interface: &str) -> Result<Self> {
        let certificate = &access.certificate;
        let server = server_name(&certificate.domain)?
            .ok_or(Error::Unusable("the name of its sign-in server is missing"))?;
        let login = login_with(
            &access.username,
            &access.password,
            &certificate.ca,
            Some(server),
        )?;
        Ok(Self {
            target: Target::Wired {
                interface: interface.into(),
            },
            security: Security::Login(login),
        })
    }

    pub fn see(&mut self, now: Seen) {
        if let Target::Wifi { seen, .. } = &mut self.target {
            *seen = now;
        }
    }

    /// Keeps the kind of key that a profile was made with.
    pub fn see_like(&mut self, settings: &Settings) {
        let kind: Option<String> = value(settings, "802-11-wireless-security", "key-mgmt");
        let keys = match kind.as_deref() {
            Some("sae") => SAE,
            Some("owe") => OWE,
            _ => 0,
        };
        self.see(Seen { keys });
    }

    pub fn kind(&self) -> Kind {
        match self.target {
            Target::Wifi { .. } => Kind::Wifi,
            Target::Wired { .. } => Kind::Wired,
        }
    }

    /// The certificate file's content.
    pub fn ca(&self) -> Option<&str> {
        match &self.security {
            Security::Login(login) => Some(&login.ca),
            _ => None,
        }
    }

    pub fn settings(&self, making: &Making) -> Settings {
        let Making {
            mark,
            uuid,
            ca_file,
            user,
        } = making;
        let text = |text: &str| Variant::from(text.to_owned());
        let (kind, name) = match &self.target {
            Target::Wifi { ssid, .. } => ("802-11-wireless", ssid),
            Target::Wired { interface } => ("802-3-ethernet", interface),
        };
        let mut connection = vec![
            ("id", text(&format!("{name} ({MARK})"))),
            ("uuid", text(uuid)),
            ("type", text(kind)),
            ("stable-id", text(&mark.write(uuid))),
            // Until it has worked, NetworkManager must not try it by itself.
            ("autoconnect", (!mark.trial).into()),
            ("auth-retries", 1i32.into()),
        ];
        if let Some(user) = user {
            connection.push(("permissions", vec![format!("user:{user}:")].into()));
        }
        let mut link = Vec::new();
        let mut security = Vec::new();
        match &self.target {
            Target::Wired { interface } => {
                connection.push(("interface-name", text(interface)));
                connection.push(("autoconnect-priority", WIRED_FIRST.into()));
                connection.push(("autoconnect-retries", 1i32.into()));
            }
            Target::Wifi { ssid, hidden, seen } => {
                link.push(("ssid", ssid.clone().into_bytes().into()));
                link.push(("mode", text("infrastructure")));
                if *hidden {
                    link.push(("hidden", true.into()));
                }
                match &self.security {
                    Security::Login(_) => security.push(("key-mgmt", text("wpa-eap"))),
                    Security::Password(password) => {
                        let only_wpa3 = seen.keys & SAE != 0 && seen.keys & PSK == 0;
                        let kind = if only_wpa3 { "sae" } else { "wpa-psk" };
                        security.push(("key-mgmt", text(kind)));
                        security.push(("psk", text(password.expose())));
                        security.push(("psk-flags", KEPT_BY_NETWORK_MANAGER.into()));
                    }
                    Security::None if seen.keys & OWE != 0 => {
                        security.push(("key-mgmt", text("owe")));
                    }
                    Security::None => {}
                }
            }
        }
        let mut login = Vec::new();
        if let Security::Login(with) = &self.security {
            let wait = match self.target {
                Target::Wifi { .. } => WIFI_WAIT,
                Target::Wired { .. } => WIRED_WAIT,
            };
            let ca = format!("file://{ca_file}\0").into_bytes();
            login.extend([
                ("eap", vec!["ttls".to_owned()].into()),
                ("phase2-auth", text("pap")),
                ("anonymous-identity", text("anonymous")),
                ("identity", text(&with.username)),
                ("password", text(with.password.expose())),
                ("password-flags", KEPT_BY_NETWORK_MANAGER.into()),
                ("ca-cert", ca.into()),
                ("auth-timeout", wait.into()),
            ]);
            if let Some(server) = &with.server {
                login.push(("domain-suffix-match", text(server)));
            }
        }
        let parts = [
            ("connection", connection),
            (kind, link),
            ("802-11-wireless-security", security),
            ("802-1x", login),
            ("ipv4", vec![("method", text("auto"))]),
            ("ipv6", vec![("method", text("auto"))]),
        ];
        parts
            .into_iter()
            .filter(|(name, keys)| !keys.is_empty() || *name == kind)
            .map(|(name, keys)| {
                let keys = keys.into_iter().map(|(key, value)| (key.to_owned(), value));
                (name.to_owned(), keys.collect())
            })
            .collect()
    }
}

/// NetworkManager keeps the password in files only root can read, so that it works before anyone
/// has signed in.
const KEPT_BY_NETWORK_MANAGER: u32 = 0;

/// What makes two profiles differ in what they do. NetworkManager leaves out what has its default,
/// or gives an empty list.
const DECIDING: [(&str, &str); 9] = [
    ("802-11-wireless", "hidden"),
    ("802-11-wireless-security", "key-mgmt"),
    ("802-11-wireless-security", "psk"),
    ("802-1x", "identity"),
    ("802-1x", "password"),
    ("802-1x", "domain-suffix-match"),
    ("802-1x", "ca-cert"),
    ("connection", "permissions"),
    ("connection", "interface-name"),
];

pub fn same(a: &Settings, b: &Settings) -> bool {
    let of = |settings: &Settings, part: &str, key: &str| {
        let value = settings.get(part)?.get(key)?.try_clone().ok()?;
        let nothing = matches!(&value, Variant::Array(list) if list.is_empty());
        (!nothing).then_some(value)
    };
    let mut keys = DECIDING.iter();
    let other = keys.find(|(part, key)| of(a, part, key) != of(b, part, key));
    if let Some((part, key)) = other {
        log::debug!("a profile differs in {part}.{key}");
    }
    other.is_none()
}

fn login_with(
    username: &str,
    password: &Secret,
    ca: &str,
    server: Option<String>,
) -> Result<Login> {
    if username.is_empty() || !printable(username) {
        return Err(Error::Unusable("the user name is missing or not valid"));
    }
    if password.is_empty() || !printable(password.expose()) {
        return Err(Error::Unusable("the password is missing or not valid"));
    }
    let certificates = authorities(ca)?;
    if server.is_none() && certificates.iter().any(is_public) {
        // Anyone can get a certificate from such an authority.
        return Err(Error::Unusable("the name of its sign-in server is missing"));
    }
    Ok(Login {
        username: username.into(),
        password: password.clone(),
        ca: certificates.iter().map(to_pem).collect(),
        server,
    })
}

fn printable(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

/// The certificates to check the server with. The password goes to whoever passes that check, so
/// without them there is no profile.
fn authorities(pem: &str) -> Result<Vec<CertificateDer<'static>>> {
    const BAD: Error = Error::Unusable("the certificate to check its server with cannot be read");
    if pem.trim().is_empty() {
        return Err(Error::Unusable(
            "the certificate to check its server with is missing",
        ));
    }
    let found = CertificateDer::pem_slice_iter(pem.as_bytes());
    let found: Vec<_> = found.collect::<Result<_, _>>().map_err(|_| BAD)?;
    let good = |certificate| webpki::anchor_from_trusted_cert(certificate).is_ok();
    if found.is_empty() || found.len() > 8 || !found.iter().all(good) {
        return Err(BAD);
    }
    Ok(found)
}

fn is_public(certificate: &CertificateDer) -> bool {
    let system = rustls_native_certs::load_native_certs().certs;
    system.iter().any(|known| known == certificate)
}

fn to_pem(certificate: &CertificateDer) -> String {
    let mut text = String::from("-----BEGIN CERTIFICATE-----\n");
    for (at, letter) in STANDARD.encode(certificate).chars().enumerate() {
        if at > 0 && at % 64 == 0 {
            text.push('\n');
        }
        text.push(letter);
    }
    text + "\n-----END CERTIFICATE-----\n"
}

/// The name in the server's own certificate, when the workspace sent that too.
fn name_in(pem: &str) -> Option<String> {
    let certificate = CertificateDer::from_pem_slice(pem.as_bytes()).ok()?;
    let certificate = webpki::EndEntityCert::try_from(&certificate).ok()?;
    let mut names = certificate.valid_dns_names();
    names.find_map(|name| server_name(name).ok().flatten())
}

/// A host name, `None` for an empty one. wpa_supplicant would take a `;` for a second name.
fn server_name(name: &str) -> Result<Option<String>> {
    let label = |label: &str| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    };
    let name = name.trim_end_matches('.');
    match name {
        "" => Ok(None),
        _ if name.len() <= 253 && name.split('.').all(label) => Ok(Some(name.into())),
        _ => Err(Error::Unusable(
            "the name of its sign-in server is not valid",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use account::{WifiCertificate, WifiNetwork};
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};

    fn certificate(names: &[&str], ca: bool) -> String {
        let names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
        let mut params = CertificateParams::new(names).unwrap();
        if ca {
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        }
        params
            .self_signed(&KeyPair::generate().unwrap())
            .unwrap()
            .pem()
    }

    fn office() -> WifiAccess {
        WifiAccess {
            network: WifiNetwork {
                ssid: "Acme Office 5%".into(),
                domain: "radius.example".into(),
                enable: true,
                wpa_type: "WPA2 Enterprise".into(),
                ..Default::default()
            },
            certificate: WifiCertificate {
                ca: certificate(&[], true),
                ..Default::default()
            },
            username: "pat".into(),
            password: Secret::new("a-long-wifi-password"),
        }
    }

    fn mark(trial: bool) -> Mark {
        Mark {
            owner: "user-1000".into(),
            site: "std-org-0001".into(),
            kind: Kind::Wifi,
            trial,
        }
    }

    fn made(access: &WifiAccess, user: Option<&str>) -> Settings {
        Wanted::wifi(access).unwrap().settings(&Making {
            mark: &mark(false),
            uuid: "uuid-1",
            ca_file: "/ca/uuid-1.pem",
            user,
        })
    }

    fn text(settings: &Settings, part: &str, key: &str) -> Option<String> {
        value(settings, part, key)
    }

    #[test]
    fn enterprise_checks_the_servers_certificate_and_name() {
        let mut access = office();
        for kind in ["WPA2 Enterprise", "wpa3enterprise", "WPA3 Enteprise"] {
            access.network.wpa_type = kind.into();
            let settings = made(&access, Some("pat"));
            let get = |key| text(&settings, "802-1x", key);
            assert_eq!(
                get("domain-suffix-match").as_deref(),
                Some("radius.example")
            );
            assert_eq!(get("anonymous-identity").as_deref(), Some("anonymous"));
            let ca: Vec<u8> = value(&settings, "802-1x", "ca-cert").unwrap();
            assert_eq!(ca, b"file:///ca/uuid-1.pem\0");
            assert_eq!(value::<u32>(&settings, "802-1x", "password-flags"), Some(0));
            let allowed: Vec<String> = value(&settings, "connection", "permissions").unwrap();
            assert_eq!(allowed, ["user:pat:"]);
        }
        assert_eq!(
            text(&made(&access, None), "connection", "permissions"),
            None
        );
        // The name in the server's certificate is certain; the entry's domain may be another's.
        access.certificate.cert = certificate(&["*.example", "wifi.example"], false);
        let settings = made(&access, None);
        assert_eq!(
            text(&settings, "802-1x", "domain-suffix-match").as_deref(),
            Some("wifi.example")
        );
    }

    #[test]
    fn no_profile_without_what_it_needs() {
        let refused = |change: fn(&mut WifiAccess)| {
            let mut access = office();
            change(&mut access);
            let error = Wanted::wifi(&access).unwrap_err();
            assert!(matches!(error, Error::Unusable(_)), "{error:?}");
            assert!(!format!("{error:?} {error}").contains("a-long-wifi"));
        };
        refused(|access| access.certificate.ca.clear());
        refused(|access| access.certificate.ca = "CA-PEM".into());
        refused(|access| access.certificate.ca = access.certificate.ca.replace("MI", "AA"));
        refused(|access| access.username.clear());
        refused(|access| access.username = "pat\npassword=x".into());
        refused(|access| access.password = Secret::new(""));
        refused(|access| access.password = Secret::new("two\r\nlines"));
        refused(|access| access.network.domain = "radius.example;evil.example".into());
        refused(|access| access.network.ssid = "a\0b".into());
        refused(|access| access.network.ssid = "x".repeat(33));
        refused(|access| {
            access.network.wpa_type = "WPA2".into();
            access.password = Secret::new("");
        });
        // Anyone can get a certificate from a public authority, so then the name must be known.
        let public = rustls_native_certs::load_native_certs().certs;
        if let Some(public) = public.first() {
            let mut access = office();
            access.certificate.ca = to_pem(public);
            assert!(Wanted::wifi(&access).is_ok());
            access.network.domain.clear();
            assert!(Wanted::wifi(&access).is_err());
        }
    }

    #[test]
    fn other_networks_use_the_kind_of_key_that_is_on_offer() {
        let mut access = office();
        access.network.wpa_type = "WPA2/WPA3".into();
        access.network.hide_ssid = true;
        let kind = |access: &WifiAccess, keys| {
            let mut wanted = Wanted::wifi(access).unwrap();
            wanted.see(Seen { keys });
            let settings = wanted.settings(&Making {
                mark: &mark(true),
                uuid: "uuid-1",
                ca_file: "",
                user: None,
            });
            assert_eq!(
                value::<bool>(&settings, "connection", "autoconnect"),
                Some(false)
            );
            assert_eq!(
                value::<bool>(&settings, "802-11-wireless", "hidden"),
                Some(true)
            );
            text(&settings, "802-11-wireless-security", "key-mgmt")
        };
        assert_eq!(kind(&access, SAE).as_deref(), Some("sae"));
        assert_eq!(kind(&access, SAE | PSK).as_deref(), Some("wpa-psk"));
        assert_eq!(kind(&access, 0).as_deref(), Some("wpa-psk"));
        access.network.wpa_type = "open".into();
        access.password = Secret::new("");
        assert_eq!(kind(&access, OWE).as_deref(), Some("owe"));
        assert_eq!(kind(&access, 0), None);
    }

    #[test]
    fn only_a_profile_with_our_mark_and_its_own_id_is_ours() {
        let mut settings = made(&office(), None);
        assert_eq!(Mark::read(&settings), Some(mark(false)));
        // What `nmcli connection clone` makes is the person's.
        let connection = settings.get_mut("connection").unwrap();
        connection.insert("uuid".into(), "uuid-2".to_owned().into());
        assert_eq!(Mark::read(&settings), None);
        let connection = settings.get_mut("connection").unwrap();
        connection.remove("stable-id");
        assert_eq!(Mark::read(&settings), None);
    }

    #[test]
    fn a_change_that_matters_is_seen() {
        let before = made(&office(), None);
        assert!(same(&before, &made(&office(), None)));
        for change in [
            (|access| access.password = Secret::new("another-password")) as fn(&mut WifiAccess),
            |access| access.username = "sam".into(),
            |access| access.network.domain.clear(),
            |access| access.network.hide_ssid = true,
            |access| access.network.wpa_type = "WPA2".into(),
        ] {
            let mut access = office();
            change(&mut access);
            assert!(!same(&before, &made(&access, None)));
        }
    }

    #[test]
    fn the_healthy_network_without_exceptions_comes_first() {
        let network = |ssid: &str, change: fn(&mut WifiNetwork)| {
            let mut access = office();
            access.network.ssid = ssid.into();
            change(&mut access.network);
            access
        };
        let healthy: fn(&mut WifiNetwork) = |network| {
            network.health.available = true;
            network.health.running = true;
            network.health.configured = true;
        };
        let mut all = vec![
            network("deleted", |network| network.deleted = true),
            network("off", |network| network.enable = false),
            network("odd", |network| network.exceptions = vec!["x".into()]),
            network("plain", |_| {}),
            network("available", |network| {
                network.health.available = true;
                network.exceptions = vec!["x".into()];
            }),
            network("healthy", healthy),
        ];
        for best in ["healthy", "available", "plain", "odd"] {
            assert_eq!(choose(&all).unwrap().network.ssid, best);
            all.retain(|access| access.network.ssid != best);
        }
        assert_eq!(choose(&all), None);
    }
}
