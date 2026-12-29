//! The links that start or finish a sign-in. A link holds everything needed to use it, so its
//! secret parts are [`Secret`] and no error quotes it.

use crate::{
    crypto,
    error::{Error, Result},
    host::{CloudHost, is_label},
    secret::Secret,
};
use std::net::Ipv4Addr;

pub const SCHEME: &str = "identity-standard";
const MAX_LINK: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// An invitation to a single console.
    Console(ConsoleLink),
    /// An invitation to an organization.
    Organization(OrganizationLink),
    /// A browser sign-in that `hub` finished.
    Return {
        hub: CloudHost,
        id: Secret,
        code: Secret,
    },
    /// A browser sign-in for a VPN session.
    VpnSession {
        hub: CloudHost,
        id: Secret,
        code: Secret,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConsoleLink {
    pub cloud: CloudHost,
    pub id: Secret,
    pub code: Option<Secret>,
    /// The share link token, decrypted.
    pub token: Secret,
    /// The console's id, without which it cannot be recognized on the network.
    pub console: Option<String>,
    pub address: Option<Ipv4Addr>,
    /// The sign-in has to happen on this WiFi network.
    pub wifi: Option<String>,
    pub cloud_http: Option<CloudImport>,
    /// The console answers on port 443 below `/proxy/users/public`.
    pub public_proxy: bool,
    /// The invitation is a bare code, which is never confirmed.
    pub by_code: bool,
}

/// What an import through the cloud needs on top.
#[derive(Clone, Debug, PartialEq)]
pub struct CloudImport {
    pub exchange_key: Secret,
    pub device_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrganizationLink {
    pub via: Via,
    pub id: Secret,
    pub code: Option<Secret>,
}

/// Where to ask for the organization's identity hub.
#[derive(Clone, Debug, PartialEq)]
pub enum Via {
    Hub(CloudHost),
    Lookup { host: CloudHost, name: String },
}

impl Link {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.len() > MAX_LINK {
            return Err(Error::Link("it is too long"));
        }
        let text = decode(text).ok_or(Error::Link("it is damaged"))?;
        if text.expose().contains(char::is_control) {
            return Err(Error::Link("it is damaged"));
        }
        let (scheme, rest) = text
            .expose()
            .split_once("://")
            .ok_or(Error::Link("it does not begin with identity-standard://"))?;
        if !scheme.eq_ignore_ascii_case(SCHEME) {
            return Err(Error::Link("it does not begin with identity-standard://"));
        }
        let (path, query) = rest
            .split_once('?')
            .ok_or(Error::Link("nothing follows the address"))?;
        let mut parts = path.trim_end_matches('/').splitn(2, '/');
        if !parts
            .next()
            .unwrap_or_default()
            .eq_ignore_ascii_case(SCHEME)
        {
            return Err(Error::Link("the address is not for this app"));
        }
        let path = parts.next().unwrap_or_default();

        // The inner link is everything after `url=`, with its own `&` and `=`.
        let (outer, inner) = match query.strip_prefix("url=") {
            Some(inner) => ("", Some(inner)),
            None => match query.split_once("&url=") {
                Some((outer, inner)) => (outer, Some(inner)),
                None => (query, None),
            },
        };
        let outer = Params::parse(outer)?;
        let Some(inner) = inner else {
            return match path {
                "vpn-session" => vpn_session(&outer),
                _ => Err(Error::Link("it has no invitation in it")),
            };
        };
        let is_vpn = |link: &str| {
            let path = link.split('?').next().unwrap_or_default();
            path.trim_end_matches('/').ends_with("/vpn-session")
        };
        let (_, query) = inner
            .split_once('?')
            .ok_or(Error::Link("the invitation in it is empty"))?;
        let returned = outer.get("dn");
        let inner_params = Params::parse(query)?;
        if path == "vpn-session" || is_vpn(inner) {
            return vpn_session(&inner_params);
        }
        match (path, returned) {
            ("idp", Some(dn)) => {
                let hub = CloudHost::parse_hub(dn)?;
                if CloudHost::parse_hub(inner_params.need("a")?)? != hub {
                    return Err(Error::HostNotAllowed);
                }
                Ok(Self::Return {
                    hub,
                    id: inner_params.token("id")?,
                    code: inner_params.token("code")?,
                })
            }
            ("idp", None) => Err(Error::Link("it does not say who sent it")),
            (_, Some(_)) => Err(Error::Link("it says who sent it in the wrong place")),
            (_, None) => setup(&inner_params),
        }
    }
}

fn vpn_session(params: &Params) -> Result<Link> {
    Ok(Link::VpnSession {
        hub: CloudHost::parse_hub(params.need("a")?)?,
        id: params.token("id")?,
        code: params.token("code")?,
    })
}

fn setup(params: &Params) -> Result<Link> {
    if params.get("src") == Some("ucs") || params.get("oa").is_some() {
        let via = match params.get("oa") {
            Some(host) => Via::Lookup {
                host: CloudHost::parse(host)?,
                name: organization_name(params.need("org")?)?,
            },
            None => Via::Hub(CloudHost::parse_hub(params.need("a")?)?),
        };
        return Ok(Link::Organization(OrganizationLink {
            via,
            id: params.token("id")?,
            code: params.optional_token("code")?,
        }));
    }
    let cloud = CloudHost::parse(params.need("a")?)?;
    let id = params.token("id")?;
    let sealed = params.get("t").ok_or(Error::NeedsNewInvitation)?;
    let token = crypto::open_link_value(sealed, &id)?;
    let features: u32 = match params.get("ft") {
        Some(bits) => bits
            .parse()
            .map_err(|_| Error::Link("its feature number is wrong"))?,
        None => 0,
    };
    // Some consoles announce the way through the cloud and leave out what it needs. Such a link still
    // works on the console's own network.
    let cloud_http = if features & 1 == 0 || (params.empty("tek") && params.empty("did")) {
        None
    } else {
        Some(CloudImport {
            exchange_key: crypto::open_link_value(params.need("tek")?, &id)?,
            device_id: device_id(params.need("did")?)?,
        })
    };
    let console = match params.get("sid") {
        Some(id) => Some(plain(id, 256)?),
        None => None,
    };
    Ok(Link::Console(ConsoleLink {
        cloud,
        code: params.optional_token("code")?,
        id,
        token,
        console,
        address: params.get("ip").and_then(private_address),
        wifi: match params.get("wifi") {
            // An SSID has at most 32 bytes.
            Some(name) if !name.is_empty() => Some(plain(name, 32)?),
            _ => None,
        },
        cloud_http,
        public_proxy: features & 4 != 0,
        by_code: params.get("type") == Some("code"),
    }))
}

/// Four digits, as a person types them.
pub(crate) fn verification_code(text: &str) -> Result<Secret> {
    let four = text.len() == 4 && text.bytes().all(|b| b.is_ascii_digit());
    four.then(|| Secret::new(text)).ok_or(Error::CodeForm)
}

/// `acme` or `acme.ui.com`, in lower case.
pub fn organization_name(text: &str) -> Result<String> {
    let name = text.trim().to_ascii_lowercase();
    let name = name.strip_suffix(".ui.com").unwrap_or(&name);
    is_label(name)
        .then(|| name.to_owned())
        .ok_or(Error::OrganizationName)
}

/// An address outside the private ranges is dropped, as if the link had none: the import then
/// looks for the console at the default gateways.
fn private_address(text: &str) -> Option<Ipv4Addr> {
    text.parse().ok().filter(Ipv4Addr::is_private)
}

fn device_id(text: &str) -> Result<String> {
    let bytes = crypto::base64(text).ok_or(Error::Link("its console number is damaged"))?;
    let text =
        String::from_utf8(bytes).map_err(|_| Error::Link("its console number is damaged"))?;
    plain(&text, 256)
}

fn plain(text: &str, longest: usize) -> Result<String> {
    let good = !text.is_empty() && text.len() <= longest && !text.contains(char::is_control);
    good.then(|| text.to_owned())
        .ok_or(Error::Link("a value in it is empty or too long"))
}

struct Params(Vec<(String, Secret)>);

impl Params {
    fn parse(query: &str) -> Result<Self> {
        let mut found: Vec<(String, Secret)> = Vec::new();
        let query = query.split('#').next().unwrap_or_default();
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            if found.iter().any(|(known, _)| known == name) {
                return Err(Error::Link("it says the same thing twice"));
            }
            // The inner link is a URL of its own. A network name may hold a bare percent sign.
            let value = decode(value).unwrap_or_else(|| Secret::new(value));
            if value.expose().contains(char::is_control) {
                return Err(Error::Link("it is damaged"));
            }
            found.push((name.to_owned(), value));
        }
        Ok(Self(found))
    }

    fn get(&self, name: &str) -> Option<&str> {
        let (_, value) = self.0.iter().find(|(known, _)| known == name)?;
        Some(value.expose())
    }

    fn empty(&self, name: &str) -> bool {
        self.get(name).is_none_or(str::is_empty)
    }

    fn need(&self, name: &'static str) -> Result<&str> {
        self.get(name)
            .filter(|value| !value.is_empty())
            .ok_or(Error::Link("a part of it is missing"))
    }

    /// An id or code: printable ASCII without spaces.
    fn token(&self, name: &'static str) -> Result<Secret> {
        let value = self.need(name)?;
        let good = value.len() <= 1024 && value.bytes().all(|b| b.is_ascii_graphic());
        good.then(|| Secret::new(value))
            .ok_or(Error::Link("a part of it is damaged"))
    }

    fn optional_token(&self, name: &'static str) -> Result<Option<Secret>> {
        match self.get(name) {
            None | Some("") => Ok(None),
            Some(_) => self.token(name).map(Some),
        }
    }
}

/// Percent decoding. `None` for a broken escape or bytes that are not UTF-8.
fn decode(text: &str) -> Option<Secret> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()?
        } else {
            byte
        });
    }
    String::from_utf8(out).ok().map(Secret::new)
}

/// Percent encoding for one part of a path or one value of a query.
pub(crate) fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
