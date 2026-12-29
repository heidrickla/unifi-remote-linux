//! What the invented servers know.

use crate::{
    clock::Clock,
    cloud::Cloud,
    names,
    seal::{self, Shared},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, net::Ipv4Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Console,
    Organization,
}

/// An organization and its hub.
#[derive(Clone, Debug)]
pub struct Organization {
    pub name: String,
    pub hub: String,
    /// The `protocol` of each way to sign in, in the order they are listed.
    pub protocols: Vec<&'static str>,
    pub id: String,
    pub passwords: BTreeMap<String, String>,
    /// Link ids with their codes, each good for one import.
    pub codes: BTreeMap<String, String>,
    /// What the hub answers as the browser address.
    pub sign_in_address: String,
}

/// An invitation to the console, and what its link says.
#[derive(Clone, Debug)]
pub struct ConsoleInvite {
    pub id: String,
    pub code: String,
    pub token: String,
    pub exchange_key: String,
    pub device_id: String,
    /// Whether the link carries the code.
    pub with_code: bool,
    /// The `ft` bits.
    pub features: u32,
    pub address: Option<Ipv4Addr>,
    pub wifi: Option<String>,
    pub by_code: bool,
    pub used: bool,
}

/// A credential that was handed out.
#[derive(Clone, Debug)]
pub struct Issued {
    pub kind: Kind,
    pub device_id: String,
    pub public_key: String,
    pub cloud_public_key: String,
    pub code: String,
    pub link_id: String,
    pub confirmed: bool,
    pub aes_key: [u8; 32],
    pub user_version: u64,
    pub global_version: u64,
    /// Why it no longer works.
    pub ended: Option<String>,
    /// Milliseconds since 1970, or 0.
    pub expires_at: i64,
    pub capabilities: Vec<String>,
    pub fingerprint: String,
    pub device_name: String,
}

pub struct World {
    pub clock: Clock,
    pub organization: Organization,
    pub invites: Vec<ConsoleInvite>,
    pub issued: BTreeMap<String, Issued>,
    /// What each console's or hub's credential says. Raise the version with [`World::change`].
    pub user: BTreeMap<&'static str, Value>,
    pub global: BTreeMap<&'static str, Value>,
    pub user_version: u64,
    pub global_version: u64,
    /// How long an organization's sign-in lasts.
    pub lasts_ms: i64,
    /// The id the console answers with.
    pub console_id: String,
    pub console_schema: String,
    /// Links and the console show only the hash of its id.
    pub hashed_ids: bool,
    /// Consoles that answer with another id, by their address.
    pub(crate) consoles_at: BTreeMap<Ipv4Addr, String>,
    pub is_enterprise: bool,
    pub shared: Shared,
    /// For how many imports `shared` applies; later ones are ordinary.
    pub shared_for: u32,
    /// Refuse every app whose `client-type` is not the vendor's.
    pub only_vendor_app: bool,
    pub vpn: crate::vpn::Sessions,
    /// Send bodies in pieces.
    pub chunked: bool,
    pub cloud: Cloud,
    next: u64,
}

pub(crate) const ORGANIZATION: &str = "organization";
pub(crate) const CONSOLE: &str = "console";

impl World {
    pub(crate) fn new(clock: Clock) -> Self {
        let organization = Organization {
            name: names::ORGANIZATION.into(),
            hub: names::HUB.into(),
            protocols: vec!["none", "saml"],
            id: "org-0001".into(),
            passwords: BTreeMap::from([(names::PERSON.into(), "Correct-Horse-7731".into())]),
            codes: BTreeMap::new(),
            sign_in_address: "https://idp.example/sso?request=abc".into(),
        };
        Self {
            clock,
            organization,
            invites: Vec::new(),
            issued: BTreeMap::new(),
            user: BTreeMap::from([
                (ORGANIZATION, organization_user()),
                (CONSOLE, console_user()),
            ]),
            global: BTreeMap::from([
                (ORGANIZATION, organization_global()),
                (CONSOLE, console_global()),
            ]),
            user_version: 1,
            global_version: 1,
            lasts_ms: 12 * 60 * 60 * 1000,
            console_id: "std-console-0001".into(),
            console_schema: "2.2".into(),
            hashed_ids: false,
            consoles_at: BTreeMap::new(),
            is_enterprise: false,
            shared: Shared::Any,
            shared_for: 0,
            only_vendor_app: false,
            vpn: crate::vpn::Sessions::default(),
            chunked: false,
            cloud: Cloud::default(),
            next: 0,
        }
    }

    pub(crate) fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Changes what new downloads contain.
    pub fn change(&mut self, change: impl FnOnce(&mut Self)) {
        change(self);
        self.user_version += 1;
        self.global_version += 1;
    }

    /// The only credential that is out.
    pub fn only_issued(&mut self) -> &mut Issued {
        assert_eq!(self.issued.len(), 1, "one credential is out");
        self.issued.values_mut().next().expect("one credential")
    }

    /// An invitation link to the organization, good for one import.
    pub fn organization_link(&mut self, with_code: bool) -> String {
        let (id, code) = self.organization_code();
        let hub = &self.organization.hub;
        let code = if with_code {
            format!("&code={code}")
        } else {
            String::new()
        };
        let inner = format!("https://{hub}/invite?a={hub}&src=ucs&v=4.1&id={id}{code}");
        setup_link(&inner)
    }

    /// The same through the lookup service.
    pub fn organization_link_by_name(&mut self) -> String {
        let (id, code) = self.organization_code();
        let inner = format!(
            "https://{0}/invite?oa={0}&org={1}&src=ucs&id={id}&code={code}&type=code",
            names::LOOKUP,
            self.organization.name
        );
        setup_link(&inner)
    }

    /// What the browser comes back with after a sign-in.
    pub fn return_link(&mut self) -> String {
        let (id, code) = self.organization_code();
        let hub = &self.organization.hub;
        let inner = format!("https://{hub}/done?a={hub}&src=ucs&id={id}&code={code}");
        format!(
            "identity-standard://identity-standard/idp?dn={hub}&url={}",
            encode(&inner)
        )
    }

    fn organization_code(&mut self) -> (String, String) {
        let number = self.number();
        let id = format!("olink-{number:04}-{}", hex(&seal::random::<8>()));
        let code = format!("{:04}", 4000 + number);
        self.organization.codes.insert(id.clone(), code.clone());
        (id, code)
    }

    /// An invitation to the console; `change` sets what is unusual about it.
    pub fn console_link(&mut self, change: impl FnOnce(&mut ConsoleInvite)) -> String {
        let number = self.number();
        let mut invite = ConsoleInvite {
            id: format!("clink-{number:04}-{}", hex(&seal::random::<8>())),
            code: format!("{:04}", 7000 + number),
            token: format!("sharetoken-{}", hex(&seal::random::<16>())),
            exchange_key: format!("exchange-{}", hex(&seal::random::<16>())),
            device_id: "device:console:0001".into(),
            with_code: true,
            features: 1,
            address: Some(names::CONSOLE),
            wifi: None,
            by_code: false,
            used: false,
        };
        change(&mut invite);
        let link = self.link_of(&invite);
        self.invites.push(invite);
        link
    }

    pub fn public_id(&self, id: &str) -> String {
        if self.hashed_ids {
            seal::hash(id)
        } else {
            id.to_owned()
        }
    }

    fn link_of(&self, invite: &ConsoleInvite) -> String {
        let mut parts = vec![
            ("a", names::CLOUD.to_owned()),
            ("id", invite.id.clone()),
            ("t", seal::link_value(&invite.id, &invite.token)),
            ("sid", self.public_id(&self.console_id)),
            ("ft", invite.features.to_string()),
            ("v", "4.1".into()),
        ];
        if invite.with_code {
            parts.push(("code", invite.code.clone()));
        }
        if let Some(address) = invite.address {
            parts.push(("ip", address.to_string()));
        }
        if let Some(wifi) = &invite.wifi {
            parts.push(("wifi", wifi.clone()));
        }
        if invite.features & 1 != 0 {
            parts.push(("tek", seal::link_value(&invite.id, &invite.exchange_key)));
            parts.push(("did", seal::base64(invite.device_id.as_bytes())));
        }
        if invite.by_code {
            parts.push(("type", "code".into()));
        }
        let query: Vec<_> = parts
            .iter()
            .map(|(name, value)| format!("{name}={}", encode(value)))
            .collect();
        setup_link(&format!(
            "https://{}/invite?{}",
            names::CLOUD,
            query.join("&")
        ))
    }

    pub(crate) fn kind_name(kind: Kind) -> &'static str {
        match kind {
            Kind::Console => CONSOLE,
            Kind::Organization => ORGANIZATION,
        }
    }

    /// The credential as the device with this key can read it.
    pub(crate) fn sealed_user(&mut self, issued: &Issued) -> Option<String> {
        let mut user = self.user[Self::kind_name(issued.kind)].clone();
        user["aes_key"] = seal::base64(&issued.aes_key).into();
        let shared = if self.shared_for > 0 {
            self.shared_for -= 1;
            self.shared
        } else {
            Shared::Any
        };
        seal::user_credential(&issued.public_key, &user.to_string(), shared)
    }

    pub(crate) fn sealed_global(&self, issued: &Issued) -> String {
        let mut global = self.global[Self::kind_name(issued.kind)].clone();
        if issued.kind == Kind::Console {
            global["standard_id"] = self.console_id.clone().into();
        }
        seal::global_credential(&issued.aes_key, &global.to_string())
    }

    /// Every secret the servers handed out or were given, to look for where none may be.
    pub fn secrets(&self) -> Vec<String> {
        let mut found = Vec::new();
        for value in self.user.values() {
            secrets_in(value, &mut found);
        }
        found.extend(self.organization.passwords.values().cloned());
        found.extend(self.organization.codes.keys().cloned());
        for invite in &self.invites {
            found.extend([
                invite.id.clone(),
                invite.token.clone(),
                invite.exchange_key.clone(),
            ]);
        }
        for issued in self.issued.values() {
            found.push(seal::base64(&issued.aes_key));
            found.push(issued.link_id.clone());
        }
        found.extend(self.cloud.secrets());
        found.retain(|secret| secret.len() >= 8);
        found
    }
}

fn secrets_in(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (name, value) in object {
                let secret = [
                    "token",
                    "private_key",
                    "password",
                    "cookie_value",
                    "csrf_token",
                    "user_exchange_key",
                    "user_token_exchange_key",
                ];
                match value.as_str() {
                    Some(text) if secret.contains(&name.as_str()) => found.push(text.into()),
                    _ => secrets_in(value, found),
                }
            }
        }
        Value::Array(list) => list.iter().for_each(|value| secrets_in(value, found)),
        _ => {}
    }
}

fn setup_link(inner: &str) -> String {
    format!(
        "identity-standard://identity-standard/setup?url={}",
        encode(inner)
    )
}

/// Percent encoding of everything but the characters no address changes.
pub(crate) fn encode(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    text.bytes()
        .map(|b| match plain(b) {
            true => char::from(b).to_string(),
            false => format!("%{b:02X}"),
        })
        .collect()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn person() -> Value {
    json!({
        "user_id": "user-0001",
        "name": "Pat Example",
        "first_name": "Pat",
        "last_name": "Example",
        "username": names::PERSON,
        "user_email": "pat@acme.example",
        "user_status": "ACTIVE",
        "groups": ["group-child"],
        "token": "wifi-password-5512-abcd",
        "user_token_exchange_key": "exchange-user-key-9931",
        "user_token": {
            "cookie_name": "TOKEN",
            "cookie_value": "cookie-value-4417-efgh",
            "csrf_token": "csrf-token-8823-ijkl",
        },
        "something_new": {"unknown": true},
    })
}

fn organization_user() -> Value {
    let mut user = person();
    user["radius_username"] = "pat@radius".into();
    user["services"] = json!({
        "wifi": {"list": [{"site_id": "site-1", "username": "pat", "is_by_user": true}]},
        "desktop_vpn": {"list": [
            {"id": "u1", "site_id": "site-1", "private_key": "vpn-private-key-site-1-0001",
             "address": "10.9.0.2/32", "is_by_user": false},
            {"id": "u2", "site_id": "site-2", "private_key": "vpn-private-key-site-2-0002",
             "address": "10.8.0.2/32", "is_by_user": false},
        ]},
        "drive": {"list": [{"site_id": "site-1", "enabled": true,
            "user_exchange_key": "drive-exchange-key-0001",
            "smb": {"user": "pat", "password": "smb-password-6620-mnop",
                "drives": {"personal": {"share_name": "Pat", "enabled": true, "locked": false}}}}]},
        "port_security": {"list": [{"site_id": "site-1"}]},
        "resources": {"list": [{"id": "r1", "is_by_user": true, "status": "applied"}]},
        "ssl_inspection": {"list": [{"site_id": "site-1"}]},
    });
    user
}

fn healthy() -> Value {
    json!({"available": true, "running": true, "configured": true})
}

fn organization_global() -> Value {
    json!({
        "standard_id": "std-org-0001",
        "features": ["user_token_lan_access"],
        "user_groups": [
            {"id": "group-child", "up_id": "group-parent", "up_ids": ["group-parent", "group-top"]},
        ],
        "console_lan_ip": names::CONSOLE.to_string(),
        "remote_access_enabled": true,
        "radius_cert": {"ca": "CA-PEM", "cert_fingerprint": "aa:bb", "domain": "radius.example"},
        "org": {"id": "org-0001", "name": "Acme Test"},
        "sites": [{"id": "site-1", "name": "Main"}, {"id": "site-2", "name": "Branch"}],
        "services": {
            "wifi": {
                "list": [{"id": "w1", "site_id": "site-1", "ssid": "Acme Office", "groups": [],
                    "enable": true, "health": healthy()}],
                "certificate": {"ca": "WIFI-CA-PEM", "cert_fingerprint": "cc:dd"},
            },
            "vpn": {
                "mfa_enforced": false,
                "list": [
                    {"id": "v1", "site_id": "site-1", "site_name": "Main", "name": "Main VPN",
                     "groups": ["group-top"], "enable": true, "health": healthy(),
                     "server_endpoint": "vpn.example:51820", "server_public_key": "server-key",
                     "dns": ["10.9.0.1"], "subnets": ["10.9.0.0/24"]},
                    {"id": "v2", "site_id": "site-2", "site_name": "Branch", "name": "Branch VPN",
                     "groups": ["group-other"], "enable": true, "health": healthy(),
                     "server_endpoint": "vpn2.example:51820", "server_public_key": "server-key-2"},
                    {"id": "broken", "site_id": "site-1", "groups": "not a list"},
                ],
                "resources": [
                    {"id": "r1", "name": "wiki.internal", "vpn_ids": ["v1"], "groups": []},
                    {"id": "r2", "name": "secret.internal", "vpn_ids": ["v1"], "groups": []},
                ],
            },
            "drive": {"list": [{"site_id": "site-1", "site_name": "Main", "credential":
                {"enable": true, "smb": {"enable": true, "port": 445, "network_interfaces":
                    [{"address": "192.168.77.20", "max_speed": "10000"}]}}}]},
            "ssl_inspection": {"list": [
                {"site_id": "site-1", "site_name": "Main", "certificate": "TUlJ",
                 "fingerprint": "sha256:00"},
                {"site_id": "site-2", "site_name": "Branch", "certificate": "TUlJ",
                 "fingerprint": "sha256:11"},
            ]},
        },
    })
}

fn console_user() -> Value {
    let mut user = person();
    user["wifi"] = json!({"username": "pat", "is_by_user": true});
    user["vpn"] = json!({"private_key": "vpn-private-key-mobile-0003", "address": "10.7.0.3/32",
        "is_by_user": true});
    user["vpn_desktop"] = json!({"private_key": "vpn-private-key-desktop-0004",
        "address": "10.7.0.4/32", "is_by_user": true});
    user
}

fn console_global() -> Value {
    json!({
        "standard_id": "",
        "features": ["vpn_desktop", "user_token_lan_access"],
        "user_groups": [],
        "console_lan_ip": names::CONSOLE.to_string(),
        "console_id": "console-0001",
        "workspace_name": "Pat's Home",
        "wifi": {"ssid": "Home", "groups": [], "enable": true, "health": healthy(),
            "server_ca": "HOME-CA"},
        "vpn": {"id": "v9", "name": "Home VPN", "groups": [], "enable": true, "health": healthy(),
            "server_endpoint": "home.example:51820", "server_public_key": "home-key"},
    })
}
