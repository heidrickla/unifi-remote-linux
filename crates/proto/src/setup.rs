//! Pairing and registration over HTTPS.

use crate::{IceServer, Malformed, Secret, is_name, malformed};
use serde::{Deserialize, Serialize};

pub const PLATFORM: &str = if cfg!(target_os = "macos") {
    "macos"
} else {
    "linux"
};
const LINK_PATH: &str = "/s/remote-desktop";

/// The one-use code from Site Manager, given as it is or as the link that carries it.
pub fn setup_code(text: &str) -> Result<Secret, Malformed> {
    let text = text.trim();
    let code = match text.split_once("://") {
        None => text,
        Some((_, rest)) => {
            let rest = rest.split('#').next().unwrap_or_default();
            let (address, query) = rest
                .split_once('?')
                .ok_or_else(|| malformed("the link has no code"))?;
            let path = address.find('/').map_or("", |at| &address[at..]);
            if path.trim_end_matches('/') != LINK_PATH {
                return Err(malformed("not a UniFi Remote Desktop link"));
            }
            query
                .split('&')
                .find_map(|part| part.strip_prefix("code="))
                .ok_or_else(|| malformed("the link has no code"))?
        }
    };
    if !(16..=128).contains(&code.len()) || !is_name(code) {
        return Err(malformed(
            "a setup code is 16 to 128 letters, digits, _ and -",
        ));
    }
    Ok(Secret(code.into()))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Redeem<'a> {
    pub code: &'a Secret,
    pub platform: &'static str,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    pub mac_addresses: &'a [String],
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Redeemed {
    pub registration_token: Secret,
    pub access_key_required: bool,
}

impl Redeemed {
    pub fn check(self) -> Result<Self, Malformed> {
        let token = &self.registration_token.0;
        if token.len() != 43 || !is_name(token) {
            return Err(malformed("registrationToken"));
        }
        Ok(self)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Register<'a> {
    pub registration_token: &'a Secret,
    pub agent: Agent,
    pub capabilities: Capabilities,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    pub mac_addresses: &'a [String],
    pub access_key_required: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub version: String,
    pub platform: &'static str,
    pub os_version: String,
    pub arch: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub desktop: bool,
    pub input: bool,
    pub clipboard: bool,
    pub privileged_control: bool,
}

/// The digits and dots a version field allows, or `0` when there are none.
pub fn version_field(text: &str) -> String {
    let kept: String = text
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .take(32)
        .collect();
    let kept = kept.trim_matches('.');
    if kept.is_empty() { "0" } else { kept }.into()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registered {
    pub device_id: String,
    pub host_id: Option<String>,
    pub site_id: Option<String>,
    pub credential: Credential,
    pub relay: Relay,
    #[serde(default)]
    pub ice_servers: Vec<IceServer>,
    pub access_key_required: bool,
}

#[derive(Debug, Deserialize)]
pub struct Credential {
    #[serde(rename = "type")]
    pub kind: String,
    pub token: Secret,
}

#[derive(Debug, Deserialize)]
pub struct Relay {
    pub url: String,
}

impl Registered {
    /// `loopback` also allows a plain `ws` relay on this machine, for tests.
    pub fn check(mut self, loopback: bool) -> Result<Self, Malformed> {
        self.device_id = mac_address(&self.device_id).ok_or_else(|| malformed("deviceId"))?;
        let token = &self.credential.token.0;
        if self.credential.kind != "bearer"
            || !(1..=4096).contains(&token.len())
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(malformed("credential"));
        }
        relay_url(&self.relay.url, loopback)?;
        Ok(self)
    }
}

/// A MAC address in the form the backend uses: lower case with colons.
pub fn mac_address(text: &str) -> Option<String> {
    let parts: Vec<&str> = text.split([':', '-']).collect();
    let good = parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()));
    good.then(|| parts.join(":").to_ascii_lowercase())
}

fn relay_url(url: &str, loopback: bool) -> Result<(), Malformed> {
    let bad = || malformed("relay url");
    if url.len() > 2048 || !url.bytes().all(|b| b.is_ascii_graphic()) || url.contains(['?', '#']) {
        return Err(bad());
    }
    let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(bad());
    }
    match scheme {
        "wss" => Ok(()),
        "ws" if loopback && is_loopback(authority) => Ok(()),
        _ => Err(bad()),
    }
}

/// Whether `host` or `host:port` is this machine.
pub fn is_loopback(authority: &str) -> bool {
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    };
    matches!(host, "127.0.0.1" | "[::1]" | "localhost")
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessKeyRequired {
    pub access_key_required: bool,
}

/// The body of a refusal: `{"error": code}`.
#[derive(Debug, Deserialize)]
pub struct Refusal {
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strict;
    use serde_json::json;

    #[test]
    fn a_code_comes_plain_or_in_a_link() {
        let code = "Abcdefgh_1234-xyz";
        let link = format!("https://unifi.ui.com/s/remote-desktop?a=1&code={code}#top");
        assert_eq!(setup_code(code).unwrap().0, code);
        assert_eq!(setup_code(&format!(" {link}\n")).unwrap().0, code);
        for bad in [
            "short",
            "has a space in the code",
            "https://unifi.ui.com/s/other?code=Abcdefgh_1234-xyz",
            "https://unifi.ui.com/s/remote-desktop",
            "https://unifi.ui.com/s/remote-desktop?code=Abcdefgh%201234-xyz",
            &"a".repeat(129),
        ] {
            assert!(setup_code(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn redeem_leaves_out_an_empty_address_list() {
        let code = Secret("c".into());
        let mut body = Redeem {
            code: &code,
            platform: PLATFORM,
            mac_addresses: &[],
        };
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            json!({"code": "c", "platform": PLATFORM})
        );
        let addresses = ["aa:bb:cc:dd:ee:ff".to_owned()];
        body.mac_addresses = &addresses;
        assert_eq!(
            serde_json::to_value(&body).unwrap()["macAddresses"],
            json!(addresses)
        );
    }

    fn answer(relay: &str) -> String {
        json!({"deviceId": "AA:BB:CC:DD:EE:FF", "credential": {"type": "bearer", "token": "t0ken"},
               "relay": {"url": relay}, "accessKeyRequired": false})
        .to_string()
    }

    #[test]
    fn a_registration_is_checked() {
        let check = |relay: &str, loopback| {
            strict::parse::<Registered>(&answer(relay)).and_then(|r| r.check(loopback))
        };
        let good = check("wss://relay.example/agent", false).unwrap();
        assert_eq!(good.device_id, "aa:bb:cc:dd:ee:ff");
        assert!(good.ice_servers.is_empty());
        for bad in [
            "ws://relay.example/",
            "wss://user@relay.example/",
            "wss://relay.example/?a=1",
            "wss://relay.example/#a",
            "https://relay.example/",
            "wss://",
            "ws://127.0.0.1:9/",
        ] {
            assert!(check(bad, false).is_err(), "{bad}");
        }
        assert!(check("ws://127.0.0.1:9/", true).is_ok());
        assert!(check("ws://127.0.0.1.example/", true).is_err());
        let spaced = answer("wss://r").replace("t0ken", "t 0ken");
        assert!(
            strict::parse::<Registered>(&spaced)
                .unwrap()
                .check(false)
                .is_err()
        );
    }

    #[test]
    fn version_fields_keep_digits_and_dots() {
        assert_eq!(version_field("26.10"), "26.10");
        assert_eq!(version_field("13 (trixie)"), "13");
        assert_eq!(version_field("rolling"), "0");
        assert_eq!(version_field(&"1".repeat(40)).len(), 32);
    }

    #[test]
    fn secrets_do_not_print() {
        assert_eq!(format!("{:?}", Secret("abc".into())), "Secret(3 bytes)");
    }
}
