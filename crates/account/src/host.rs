//! Which hosts this app will ever contact by name.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;

const HUBS: &str = ".ui.direct";
const CLOUD: &str = ".ui.com";
/// Where the message broker may be: AWS IoT, or a name of UniFi's own in front of it.
const BROKERS: [&str; 2] = [".amazonaws.com", CLOUD];

/// A host under `ui.com` or `ui.direct`, so a stored or received name is checked again each time it
/// is read. The only others are the public settings file's and the message broker's, which are never
/// stored.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CloudHost(String);

impl CloudHost {
    /// Takes a bare host or an http(s) URL.
    pub fn parse(text: &str) -> Result<Self> {
        let host = host_of(text).ok_or(Error::HostNotAllowed)?;
        let allowed = [HUBS, CLOUD]
            .iter()
            .any(|suffix| host.len() > suffix.len() && host.ends_with(suffix));
        allowed.then_some(Self(host)).ok_or(Error::HostNotAllowed)
    }

    /// The same for a place where only an organization's identity hub may stand.
    pub fn parse_hub(text: &str) -> Result<Self> {
        let host = Self::parse(text)?;
        host.0
            .ends_with(HUBS)
            .then_some(host)
            .ok_or(Error::HostNotAllowed)
    }

    /// The public file that names the message broker.
    pub(crate) fn settings() -> Self {
        Self("config.ubnt.com".into())
    }

    /// The message broker, as that file names it.
    pub fn parse_broker(text: &str) -> Result<Self> {
        let host = host_of(text).ok_or(Error::HostNotAllowed)?;
        let allowed = BROKERS
            .iter()
            .any(|suffix| host.len() > suffix.len() && host.ends_with(suffix));
        allowed.then_some(Self(host)).ok_or(Error::HostNotAllowed)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CloudHost {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        Self::parse(&text)
    }
}

impl From<CloudHost> for String {
    fn from(host: CloudHost) -> Self {
        host.0
    }
}

impl fmt::Display for CloudHost {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for CloudHost {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The lower-case ASCII host name. Names in other scripts are refused: nothing under the two
/// domains uses them, and converting them is where look-alikes come from.
fn host_of(text: &str) -> Option<String> {
    let bad = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '@');
    if text.contains(bad) {
        return None;
    }
    let host = match text.split_once("://") {
        Some((scheme, rest)) => {
            if !["http", "https"]
                .iter()
                .any(|s| scheme.eq_ignore_ascii_case(s))
            {
                return None;
            }
            rest.split(['/', '?', '#']).next()?
        }
        None if text.contains(['/', '?', '#']) => return None,
        None => text,
    };
    let host = match host.split_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => host,
        Some(_) => return None,
        None => host,
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    is_host_name(host).then(|| host.to_ascii_lowercase())
}

/// Labels of letters, digits and inner dashes.
pub(crate) fn is_host_name(host: &str) -> bool {
    host.len() <= 253 && host.split('.').all(is_label)
}

pub(crate) fn is_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_domains_pass() {
        for (text, host) in [
            ("acme.ui.direct", "acme.ui.direct"),
            ("ACME.UI.Direct.", "acme.ui.direct"),
            ("acme.ui.direct:443", "acme.ui.direct"),
            (
                "https://a.b.ui.com/x?y=@".trim_end_matches('@'),
                "a.b.ui.com",
            ),
            ("HTTP://a.ui.com:8443", "a.ui.com"),
        ] {
            assert_eq!(CloudHost::parse(text).unwrap().as_str(), host, "{text}");
        }
        for text in [
            "",
            "ui.com",
            ".ui.com",
            "evilui.com",
            "ui.com.evil.example",
            "a.uidpreview.com",
            "a.ui.com..",
            "a..ui.com",
            "a.ui.com/x",
            "a.ui.com#.ui.com",
            "evil.example\\.ui.com",
            "evil.example?.ui.com",
            "evil@a.ui.com",
            "https://a.ui.com@evil.example/",
            "https://evil.example/a.ui.com",
            "https://evil.example#a.ui.com",
            "ftp://a.ui.com",
            "a.ui.com:x",
            "a.ui.com:443:1",
            " a.ui.com",
            "a.ui.com\n",
            "a_b.ui.com",
            "-a.ui.com",
            "\u{430}.ui.com",
            "a.ui\u{3002}com",
            "192.168.1.1",
            "[::1]",
        ] {
            assert!(CloudHost::parse(text).is_err(), "{text:?}");
        }
        assert!(CloudHost::parse_hub("a.ui.direct").is_ok());
        assert!(CloudHost::parse_hub("a.ui.com").is_err());
        for (text, good) in [
            ("abc-ats.iot.eu-west-1.amazonaws.com", true),
            ("mqtt.ui.com", true),
            ("amazonaws.com", false),
            ("evilamazonaws.com", false),
            ("a.amazonaws.com.evil.example", false),
            ("a.ui.direct", false),
        ] {
            assert_eq!(CloudHost::parse_broker(text).is_ok(), good, "{text}");
        }
        assert!(CloudHost::parse("a.iot.eu-west-1.amazonaws.com").is_err());
    }

    #[test]
    fn a_stored_host_is_checked_when_read() {
        assert!(serde_json::from_str::<CloudHost>("\"a.ui.com\"").is_ok());
        assert!(serde_json::from_str::<CloudHost>("\"evil.example\"").is_err());
    }
}
