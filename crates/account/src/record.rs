//! What is kept about each site, and what is told to the outside.

use crate::{
    client::HubPass,
    credential::{Change, Credential, Kind, Service},
    crypto::DeviceKey,
    error::{Error, Result, ServerCode},
    host::CloudHost,
    platform::Platform,
    secret::Secret,
    tls::Pin,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, net::Ipv4Addr};

/// A workspace's `standard_id`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SiteId(pub String);

impl fmt::Display for SiteId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SiteId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a sign-in is of no use any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// Its time was up.
    Expired,
    /// The administrator withdrew it, or the server no longer knows it.
    Revoked,
    /// The person's account was switched off.
    Deactivated,
    /// The console went over to an organization.
    MovedToOrganization,
}

/// What the service has to act on.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// A site was added, or signed in to again. `other_person` means that what the person before
    /// had connected has to go.
    SignedIn { site: SiteId, other_person: bool },
    /// The credential changed: a lost service is disconnected, a changed one applied.
    Changed {
        site: SiteId,
        changes: Vec<(Service, Change)>,
    },
    /// The sign-in ends in so many minutes.
    ExpiresSoon { site: SiteId, minutes: i64 },
    /// The server calls the credential expired but still accepts it.
    ExpiredButWorks { site: SiteId },
    /// Disconnect everything of this site and offer to sign in again. The site stays.
    Ended { site: SiteId, why: Ended },
    /// Remove everything that came from this site. The site is gone.
    SignedOut { site: SiteId },
    /// Ask whether to trust the console again, showing both fingerprints. Told once for each.
    CertificateChanged {
        console: String,
        address: Ipv4Addr,
        known: Pin,
        offered: Pin,
    },
}

/// A site as it may be shown to its owner. No secrets.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SiteStatus {
    pub site: SiteId,
    pub name: String,
    pub kind: Kind,
    pub current: bool,
    pub person: String,
    pub email: String,
    /// `None` while the sign-in is good.
    pub ended: Option<Ended>,
    /// Milliseconds since 1970.
    pub expires_at: Option<i64>,
    pub refreshed_at: Option<i64>,
    /// Why the last refresh did not work, in words.
    pub trouble: Option<String>,
    pub services: Vec<Service>,
}

/// One site as it is written to disk.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SiteRecord {
    pub id: SiteId,
    pub route: Route,
    pub key: DeviceKey,
    pub device_id: String,
    pub credential_id: String,
    pub schema: String,
    /// The decrypted credential, as the server wrote it.
    pub user: Secret,
    pub global: Secret,
    pub user_version: Value,
    pub global_version: Value,
    pub expires_at: Option<i64>,
    pub refreshed_at: Option<i64>,
    pub ended: Option<Ended>,
    pub capabilities: Vec<String>,
    /// The VPN's own note about its session with MFA. It goes with the sign-in.
    #[serde(default)]
    pub vpn_session: Option<Secret>,
}

/// Where a site's sign-in is kept current.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Route {
    Hub {
        hub: CloudHost,
        /// What the person typed, to sign in again the same way.
        organization: Option<String>,
    },
    Cloud {
        host: CloudHost,
        code: Secret,
        key: DeviceKey,
    },
}

impl SiteRecord {
    pub fn kind(&self) -> Kind {
        match self.route {
            Route::Hub { .. } => Kind::Organization,
            Route::Cloud { .. } => Kind::Console,
        }
    }

    pub fn credential(&self) -> Result<Credential> {
        Credential::read(self.kind(), &self.user, &self.global)
    }

    /// `None` for a single console, which has no hub.
    pub fn hub_pass(&self, platform: &dyn Platform) -> Result<Option<HubPass>> {
        let Route::Hub { hub, .. } = &self.route else {
            return Ok(None);
        };
        let text = format!("{}/{}", self.device_id, self.credential_id);
        Ok(Some(HubPass {
            hub: hub.clone(),
            device_id: self.device_id.clone(),
            credential_id: self.credential_id.clone(),
            signature: self.key.sign(&text, platform.pad_signatures())?,
        }))
    }
}

impl Ended {
    /// Whether an error means that the credential is of no use any more.
    pub fn from_error(error: &Error) -> Option<Self> {
        match error {
            Error::MovedToOrganization => Some(Self::MovedToOrganization),
            error => match error.code()? {
                code if is_session_timeout(code) => Some(Self::Expired),
                code if code.as_str() == "CODE_CREDENTIAL_USER_HAS_DEACTIVATED" => {
                    Some(Self::Deactivated)
                }
                code => code.ends_sign_in().then_some(Self::Revoked),
            },
        }
    }
}

pub(crate) fn is_session_timeout(code: &ServerCode) -> bool {
    code.as_str() == crate::error::SESSION_TIMEOUT
}

/// What an owner has besides sites.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Device {
    /// Random, made once. Says nothing about the machine.
    pub fingerprint: String,
    pub current: Option<SiteId>,
    /// What the hubs should know this device can do.
    pub capabilities: Vec<String>,
}

/// The certificate a console had at the first contact. The console's id is part of the key, since
/// two sites can use the same private address.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct KnownPin {
    pub address: Ipv4Addr,
    pub console: String,
    /// The site whose removal takes the pin along.
    pub site: SiteId,
    pub pin: Pin,
}
