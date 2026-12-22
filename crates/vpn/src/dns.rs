//! Names. The VPN's servers are given to systemd-resolved for our interface alone, which forgets
//! them with the interface; no file is changed. Without systemd-resolved nothing is set.

use crate::kernel;
use nix::sys::socket::SockType;
use serde::Serialize;
use std::{
    fmt, fs,
    hash::{BuildHasher, Hasher, RandomState},
    net::{IpAddr, Ipv4Addr, UdpSocket},
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Dns {
    /// Not connected.
    #[default]
    Off,
    /// The VPN's servers are asked.
    Set,
    /// The VPN names no server.
    NotGiven,
    /// This machine does not use systemd-resolved.
    NoResolved,
    /// systemd-resolved is there and refused.
    Refused,
}

impl fmt::Display for Dns {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Off | Self::Set => "",
            Self::NotGiven => {
                "The VPN has no DNS server of its own, so names are looked up as before, and the usual DNS server sees which names are asked."
            }
            Self::NoResolved => {
                "This computer does not use systemd-resolved, so names are looked up as before: names inside the site do not work, and the usual DNS server sees which names are asked. Install and start systemd-resolved to change that."
            }
            Self::Refused => {
                "systemd-resolved did not take the VPN's DNS servers, so names are looked up as before, and the usual DNS server sees which names are asked."
            }
        })
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.resolve1.Manager",
    default_service = "org.freedesktop.resolve1",
    default_path = "/org/freedesktop/resolve1"
)]
trait Resolved {
    #[zbus(name = "SetLinkDNS")]
    fn set_link_dns(&self, link: i32, servers: &[(i32, Vec<u8>)]) -> zbus::Result<()>;
    fn set_link_domains(&self, link: i32, domains: &[(String, bool)]) -> zbus::Result<()>;
    fn set_link_default_route(&self, link: i32, on: bool) -> zbus::Result<()>;
    #[zbus(name = "SetLinkDNSSEC")]
    fn set_link_dnssec(&self, link: i32, mode: &str) -> zbus::Result<()>;
    fn flush_caches(&self) -> zbus::Result<()>;
    #[zbus(name = "SetLinkDNSOverTLS")]
    fn set_link_dns_over_tls(&self, link: i32, mode: &str) -> zbus::Result<()>;
    #[zbus(property, name = "DNS")]
    fn dns(&self) -> zbus::Result<Vec<(i32, i32, Vec<u8>)>>;
    #[zbus(property)]
    fn domains(&self) -> zbus::Result<Vec<(i32, String, bool)>>;
}

const RESOLVED: &str = "/run/systemd/resolve";
const RESOLV_CONF: &str = "/etc/resolv.conf";

/// Whether programs on this machine ask systemd-resolved, which running alone does not mean.
pub fn uses_resolved() -> bool {
    let linked = fs::canonicalize(RESOLV_CONF).is_ok_and(|path| path.starts_with(RESOLVED));
    let text = fs::read_to_string(RESOLV_CONF).unwrap_or_default();
    let stubs = [Ipv4Addr::new(127, 0, 0, 53), Ipv4Addr::new(127, 0, 0, 54)];
    let servers = name_servers(&text);
    let asks = !servers.is_empty() && servers.iter().all(|ip| stubs.iter().any(|s| ip == s));
    Path::new(RESOLVED).exists() && (linked || asks)
}

fn name_servers(text: &str) -> Vec<IpAddr> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .filter_map(|rest| rest.trim().split('%').next()?.parse().ok())
        .collect()
}

/// What systemd-resolved is told about one interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    pub servers: Vec<IpAddr>,
    /// Names that are asked there, and with `false` also tried behind short names.
    pub domains: Vec<(String, bool)>,
    /// Names nobody else is responsible for are asked there too.
    pub rest: bool,
    /// The servers there make answers of their own, which no signature can cover.
    pub unsigned: bool,
}

/// Gives systemd-resolved our servers, unless it has them.
pub fn set(names: &Names, link: u32) -> Dns {
    match zbus::block_on(tell(names, link)) {
        Ok(()) => Dns::Set,
        Err(error) => {
            log::warn!("systemd-resolved refused the VPN's DNS servers: {error}");
            Dns::Refused
        }
    }
}

/// Lets systemd-resolved forget the answers it has.
pub fn forget_answers() {
    let forget = async {
        let bus = bus().await?;
        ResolvedProxy::new(&bus).await?.flush_caches().await
    };
    if let Err(error) = zbus::block_on(forget) {
        log::warn!("systemd-resolved keeps its old answers: {error}");
    }
}

async fn bus() -> zbus::Result<zbus::Connection> {
    zbus::connection::Builder::system()
        .method_timeout(Duration::from_secs(5))
        .build()
        .await
}

async fn tell(names: &Names, link: u32) -> zbus::Result<()> {
    let link = i32::try_from(link).map_err(|_| zbus::Error::Unsupported)?;
    let bus = bus().await?;
    let resolved = ResolvedProxy::new(&bus).await?;
    let family = |ip: &IpAddr| if ip.is_ipv4() { 2 } else { 10 };
    let bytes = |ip: &IpAddr| match ip {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    };
    let servers: Vec<_> = names
        .servers
        .iter()
        .map(|ip| (family(ip), bytes(ip)))
        .collect();
    let known: Vec<_> = resolved.dns().await?;
    let known_domains = resolved.domains().await?;
    let same = known
        .into_iter()
        .filter(|(index, ..)| *index == link)
        .map(|(_, family, bytes)| (family, bytes))
        .eq(servers.iter().cloned())
        && known_domains
            .into_iter()
            .filter(|(index, ..)| *index == link)
            .map(|(_, name, routing)| (name, routing))
            .eq(names.domains.iter().cloned());
    if same {
        return Ok(());
    }
    // The way there is encrypted already, and a site's own server rarely speaks TLS.
    resolved.set_link_dns_over_tls(link, "no").await?;
    if names.unsigned {
        resolved.set_link_dnssec(link, "no").await?;
    }
    resolved.set_link_default_route(link, names.rest).await?;
    resolved.set_link_domains(link, &names.domains).await?;
    resolved.set_link_dns(link, &servers).await
}

/// The DNS servers this machine asks without a VPN of ours, whose servers are in `not`.
pub fn usual_servers(not: &[IpAddr]) -> Vec<IpAddr> {
    let text = fs::read_to_string(format!("{RESOLVED}/resolv.conf"))
        .or_else(|_| fs::read_to_string(RESOLV_CONF))
        .unwrap_or_default();
    let mut found = name_servers(&text);
    found.retain(|ip| !not.contains(ip));
    found.truncate(3);
    found
}

/// Asks the machine's usual DNS servers, past the tunnel. Only for our own servers' names while the
/// tunnel is down and holds everything else back.
pub fn ask_outside(host: &str, not: &[IpAddr]) -> Vec<IpAddr> {
    if let Ok(address) = host.parse() {
        return vec![address];
    }
    for server in usual_servers(not) {
        let ask = |kind| ask_one(server, host, kind).unwrap_or_default();
        let found = [ask(A), ask(AAAA)].concat();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

const A: u16 = 1;
const AAAA: u16 = 28;

fn ask_one(server: IpAddr, host: &str, kind: u16) -> std::io::Result<Vec<IpAddr>> {
    // Few ports to guess from, but a false answer gains nothing: whoever is at that address still
    // has to prove itself, with WireGuard or a certificate.
    let socket: UdpSocket = kernel::outside(server, SockType::Datagram)?.into();
    socket.connect((server, 53))?;
    let id = RandomState::new().build_hasher().finish() as u16;
    socket.send(&question(id, host, kind))?;
    let end = Instant::now() + Duration::from_secs(2);
    let mut answer = [0; 1500];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        socket.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        let length = socket.recv(&mut answer)?;
        if let Some(found) = read_answer(&answer[..length], id, kind) {
            return Ok(found);
        }
    }
}

fn question(id: u16, host: &str, kind: u16) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    // Recursion wanted, one question.
    out.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.trim_end_matches('.').split('.') {
        out.push(u8::try_from(label.len()).unwrap_or(0));
        out.extend(label.bytes());
    }
    out.push(0);
    out.extend(kind.to_be_bytes());
    out.extend([0, 1]);
    out
}

/// The addresses in an answer, `None` when it does not belong to this question. The server follows
/// aliases itself, so every address in it is one of the host's.
fn read_answer(bytes: &[u8], id: u16, kind: u16) -> Option<Vec<IpAddr>> {
    let word = |at: usize| Some(u16::from_be_bytes(*bytes.get(at..)?.first_chunk()?));
    if word(0)? != id || bytes.get(2)? & 0x80 == 0 {
        return None;
    }
    let mut at = 12;
    for _ in 0..word(4)? {
        at = after_name(bytes, at)? + 4;
    }
    let mut found = Vec::new();
    for _ in 0..word(6)? {
        let start = after_name(bytes, at)?;
        let length = usize::from(word(start + 8)?);
        let data = bytes.get(start + 10..start + 10 + length)?;
        if word(start)? == kind {
            if let Ok(v4) = <[u8; 4]>::try_from(data) {
                found.push(v4.into());
            } else if let Ok(v6) = <[u8; 16]>::try_from(data) {
                found.push(v6.into());
            }
        }
        at = start + 10 + length;
    }
    Some(found)
}

fn after_name(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *bytes.get(at)? {
            0 => return Some(at + 1),
            pointer if pointer >= 0xc0 => return Some(at + 2),
            length => at += usize::from(length) + 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(id: u16, records: &[(u16, &[u8])]) -> Vec<u8> {
        let mut out = question(id, "vpn.example", A);
        out[2] |= 0x80;
        out[7] = records.len() as u8;
        for (kind, data) in records {
            out.extend([0xc0, 12]);
            out.extend(kind.to_be_bytes());
            out.extend([0, 1, 0, 0, 0, 60, 0, data.len() as u8]);
            out.extend(*data);
        }
        out
    }

    #[test]
    fn addresses_are_read_past_aliases() {
        let alias: &[u8] = &[1, b'x', 0];
        let bytes = answer(
            7,
            &[(5, alias), (A, &[198, 51, 100, 5]), (A, &[198, 51, 100, 6])],
        );
        let found = read_answer(&bytes, 7, A).unwrap();
        assert_eq!(
            found,
            ["198.51.100.5", "198.51.100.6"].map(|ip| ip.parse::<IpAddr>().unwrap())
        );
        assert_eq!(read_answer(&bytes, 8, A), None, "another question's answer");
        assert_eq!(
            read_answer(&question(7, "vpn.example", A), 7, A),
            None,
            "a question"
        );
    }

    #[test]
    fn a_broken_answer_is_no_answer_and_ends() {
        let whole = answer(7, &[(A, &[198, 51, 100, 5])]);
        for length in 0..whole.len() {
            assert_eq!(read_answer(&whole[..length], 7, A), None, "{length}");
        }
        let mut endless = whole;
        endless[12..].fill(0xff);
        assert_eq!(read_answer(&endless, 7, A), None);
    }

    #[test]
    fn servers_are_read_from_resolv_conf() {
        let text =
            "# nameserver 1.1.1.1\nnameserver 192.0.2.1\nnameserver fe80::1%eth0\nsearch x\n";
        assert_eq!(
            name_servers(text),
            ["192.0.2.1", "fe80::1"].map(|ip| ip.parse::<IpAddr>().unwrap())
        );
    }
}
