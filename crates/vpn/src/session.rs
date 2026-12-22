//! VPN sessions with MFA: a browser sign-in opens one, the hub gives a key for it, and the server
//! takes the tunnel only while it lasts.

use crate::{plan::Key, reason::Reason};
use account::{Account, Error, Method, Secret, SiteId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

const API: &str = "/proxy/ucs/public/user/api/v1/vpn/session";
const CONFLICT: &str = "CODE_VPN_SESSION_CONFLICT";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    /// Seconds since 1970, by the server.
    pub created_at: i64,
    pub ends_at: i64,
    pub preshared: Secret,
}

/// What a browser came back with.
pub struct Proof {
    pub id: Secret,
    pub code: Secret,
}

impl Session {
    /// `None` when the server knows no active session. A key that cannot be one is an error.
    fn read(data: &Value) -> Result<Option<Self>, Reason> {
        let text = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or_default();
        let number = |name: &str| data.get(name).and_then(Value::as_i64).unwrap_or_default();
        let id = text("session_id");
        if id.is_empty() || data.get("active").and_then(Value::as_bool) == Some(false) {
            return Ok(None);
        }
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
        let session = Self {
            id: id.into(),
            created_at: number("created_at"),
            ends_at: number("expires_at"),
            preshared: Secret::new(text("preshared_key")),
        };
        // The id becomes part of a path.
        let good = id.len() <= 128
            && id.bytes().all(plain)
            && !id.starts_with('.')
            && session.ends_at > session.created_at;
        good.then_some(Some(session)).ok_or(Reason::SessionDamaged)
    }

    fn with_key(self) -> Result<Self, Reason> {
        let good = Key::parse(self.preshared.expose()).is_some();
        good.then_some(self).ok_or(Reason::SessionDamaged)
    }

    pub fn left(&self, wall: i64) -> i64 {
        self.ends_at - wall
    }

    /// With less than this left the person is asked to sign in again: half the session, but at
    /// least a minute and at most half an hour.
    pub fn threshold(&self) -> i64 {
        ((self.ends_at - self.created_at) / 2).clamp(60, 1800)
    }

    pub fn needs_renewal(&self, wall: i64) -> bool {
        self.left(wall) < self.threshold()
    }
}

/// How long a sign-in may take.
pub const SIGN_IN: Duration = Duration::from_secs(15 * 60);

pub fn stored(account: &Account, site: &SiteId) -> Result<Option<Session>, Reason> {
    let text = account.vpn_session(site)?;
    Ok(text.and_then(|text| serde_json::from_str(text.expose()).ok()))
}

pub fn store(account: &Account, site: &SiteId, session: Option<&Session>) -> Result<(), Reason> {
    let text = session.and_then(|session| serde_json::to_string(session).ok());
    Ok(account.set_vpn_session(site, text.map(Secret::new))?)
}

/// What the hub says about the session we have. `None` when it is over, or another one took its
/// place.
pub fn check(account: &Account, site: &SiteId, known: &Session) -> Result<Option<Session>, Reason> {
    let now = status(account, site)?.filter(|now| now.id == known.id);
    Ok(now.map(|now| match now.clone().with_key() {
        Ok(now) => now,
        // Not every answer has to repeat the key.
        Err(_) => Session {
            preshared: known.preshared.clone(),
            ..now
        },
    }))
}

fn status(account: &Account, site: &SiteId) -> Result<Option<Session>, Reason> {
    let data = account.call_hub(site, Method::Get, &format!("{API}/status"), None)?;
    Session::read(&data)
}

/// Opens a session, or renews one. If the hub refuses to renew, a new one is opened with the same
/// sign-in; if another one is in the way, it is ended first. Each of the two happens once.
pub fn open(
    account: &Account,
    site: &SiteId,
    renew: Option<&str>,
    proof: &Proof,
) -> Result<Session, Reason> {
    let body = json!({"credential_id": proof.id.expose(), "code": proof.code.expose()});
    let post = |path: &str| {
        let data = account.call_hub(site, Method::Post, path, Some(&body));
        data.map_err(Reason::from).and_then(|data| {
            let session = Session::read(&data)?.ok_or(Reason::SessionDamaged)?;
            session.with_key()
        })
    };
    if let Some(id) = renew {
        match post(&format!("{API}/{id}/renew")) {
            Err(Reason::Account(Error::Server { code: Some(_), .. })) => {}
            other => return other,
        }
    }
    match post(API) {
        Err(Reason::Account(error)) if error.code().is_some_and(|c| c.as_str() == CONFLICT) => {
            if let Some(other) = status(account, site)? {
                account.call_hub(site, Method::Delete, &format!("{API}/{}", other.id), None)?;
            }
            post(API)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn data(id: &str, ends_at: i64) -> Value {
        json!({"session_id": id, "created_at": 1000, "expires_at": ends_at, "active": true,
            "preshared_key": KEY})
    }

    #[test]
    fn only_a_whole_session_is_taken() {
        let good = Session::read(&data("s-1", 4600)).unwrap().unwrap();
        assert_eq!((good.id.as_str(), good.left(1600)), ("s-1", 3000));
        assert!(good.with_key().is_ok());
        assert_eq!(Session::read(&Value::Null), Ok(None));
        let mut over = data("s-1", 4600);
        over["active"] = false.into();
        assert_eq!(Session::read(&over), Ok(None));
        for bad in [
            data("../credential", 4600),
            data("..", 4600),
            data("s-1", 1000),
        ] {
            assert_eq!(Session::read(&bad), Err(Reason::SessionDamaged), "{bad}");
        }
        for key in ["", "short", &KEY[1..], &format!("{KEY}AAAA")] {
            let mut bad = data("s-1", 4600);
            bad["preshared_key"] = key.into();
            let session = Session::read(&bad).unwrap().unwrap();
            assert_eq!(session.with_key(), Err(Reason::SessionDamaged), "{key}");
        }
    }

    #[test]
    fn the_threshold_is_half_the_session_between_a_minute_and_half_an_hour() {
        for (length, threshold) in [(60, 60), (600, 300), (3600, 1800), (86400, 1800)] {
            let session = Session::read(&data("s", 1000 + length)).unwrap().unwrap();
            assert_eq!(session.threshold(), threshold, "{length}");
            assert!(!session.needs_renewal(session.ends_at - threshold));
            assert!(session.needs_renewal(session.ends_at - threshold + 1));
        }
    }
}
