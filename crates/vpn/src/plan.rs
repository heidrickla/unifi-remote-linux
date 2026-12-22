//! What a tunnel consists of, and which routes and rules send traffic into it. Nothing here touches
//! the machine, so every decision can be tested without one.
//!
//! The rules in their order, all marked with our protocol number:
//!
//! | Rule | Why |
//! |---|---|
//! | from the VPN's address: the VPN's tables | someone who came through the tunnel is answered through it |
//! | TCP from a port this machine listens on: skip ours | answers go back the way the question came, so an SSH connection survives |
//! | our mark, and WireGuard's own packets: skip ours | the tunnel cannot run through itself |
//! | table of the VPN's networks | the site, its DNS servers and its gateway |
//! | DNS ports: table of everything | no question reaches a DNS server on the local network |
//! | the machine's main table without its default route | the local network stays reachable |
//! | table of everything | the rest |
//! | where the skipped traffic goes on | whatever rules others have made still count for it |
//!
//! Each route into the tunnel has an "unreachable" twin behind it. If the interface goes, traffic
//! fails instead of going out in the clear.

use crate::{kernel::MARK, reason::Reason};
use account::{Secret, VpnAccess};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    str::FromStr,
};
use zeroize::Zeroize;

/// Networks of the site.
pub const SITE: u32 = 75_750;
/// Everything else.
pub const REST: u32 = 75_751;
/// The priorities of our rules.
pub const FIRST: u32 = 20_100;
pub const LAST: u32 = 20_110;
pub const SPACE: Space = Space {
    tables: (SITE, REST),
    first: FIRST,
    last: LAST,
};

/// The routing tables and rule priorities of one kind of VPN, from the first to the last. The full
/// tunnel and the split VPN have their own, and neither touches the other's.
pub struct Space {
    pub tables: (u32, u32),
    pub first: u32,
    pub last: u32,
}

/// The interfaces that are ours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Device {
    Vpn,
    /// Carries the address and the settings of the split VPN's name server.
    Names,
    /// The tunnel to one site of a split VPN.
    Site(u8),
}

impl Device {
    pub fn name(self) -> String {
        match self {
            Self::Vpn => "uur-vpn".into(),
            Self::Names => "uur-split".into(),
            Self::Site(number) => format!("uur-site{number}"),
        }
    }

    pub fn of(name: &str) -> Option<Self> {
        let number = || name.strip_prefix("uur-site")?.parse().ok();
        [Self::Vpn, Self::Names]
            .into_iter()
            .chain(number().map(Self::Site))
            .find(|device| device.name() == name)
    }
}
/// Longer lists are cut: no real site has them, and one netlink message has to hold them.
const MOST: usize = 256;

/// A network, or one host.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Net {
    address: IpAddr,
    length: u8,
}

impl Net {
    pub const ALL_V4: Self = Self::host_bits(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    pub const ALL_V6: Self = Self::host_bits(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), 0);

    const fn host_bits(address: IpAddr, length: u8) -> Self {
        Self { address, length }
    }

    /// `None` when the length does not fit. Bits behind the length are dropped.
    pub fn new(address: IpAddr, length: u8) -> Option<Self> {
        let address = match address {
            IpAddr::V4(v4) if length <= 32 => {
                let mask = u32::MAX.checked_shl(32 - u32::from(length)).unwrap_or(0);
                IpAddr::V4((v4.to_bits() & mask).into())
            }
            IpAddr::V6(v6) if length <= 128 => {
                let mask = u128::MAX.checked_shl(128 - u32::from(length)).unwrap_or(0);
                IpAddr::V6((v6.to_bits() & mask).into())
            }
            _ => return None,
        };
        Some(Self { address, length })
    }

    pub fn host(address: IpAddr) -> Self {
        Self::host_bits(address, if address.is_ipv4() { 32 } else { 128 })
    }

    pub fn address(&self) -> IpAddr {
        self.address
    }

    pub fn length(&self) -> u8 {
        self.length
    }

    pub fn is_v6(&self) -> bool {
        self.address.is_ipv6()
    }

    /// Whether `other` lies inside, or is the same.
    pub fn holds(&self, other: &Self) -> bool {
        self.length <= other.length && Self::new(other.address, self.length) == Some(*self)
    }

    /// A network that can lie behind a VPN.
    pub fn is_usable(&self) -> bool {
        self.length > 0 && is_unicast(self.address)
    }
}

impl FromStr for Net {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const WRONG: &str = "not a network such as 10.0.0.0/8";
        let (address, length) = match text.split_once('/') {
            Some((address, length)) => (address, Some(length.parse().map_err(|_| WRONG)?)),
            None => (text, None),
        };
        let address = address.parse().map_err(|_| WRONG)?;
        match length {
            Some(length) => Self::new(address, length).ok_or(WRONG),
            None => Ok(Self::host(address)),
        }
    }
}

impl TryFrom<String> for Net {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Net> for String {
    fn from(net: Net) -> Self {
        net.to_string()
    }
}

impl fmt::Display for Net {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.length)
    }
}

impl fmt::Debug for Net {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{self}")
    }
}

/// Whether it can be the address of one machine that is not this one.
pub fn is_unicast(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            !(v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_multicast()
                || v4.is_link_local()
                || v4.is_broadcast())
        }
        IpAddr::V6(v6) => {
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || v6.is_unicast_link_local())
        }
    }
}

/// A WireGuard key. It is not printed, and wiped when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; 32]);

impl Key {
    /// Exactly 32 bytes in base64, which is 44 characters.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = STANDARD.decode(text).ok()?;
        bytes.try_into().ok().map(Self)
    }

    pub fn bytes(&self) -> [u8; 32] {
        self.0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("<key>")
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Which traffic goes through the VPN.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Traffic {
    All,
    /// The networks the site names.
    Site,
    /// Exactly these, and the VPN's DNS servers and gateway. For split VPN, which has its own crate.
    Only(Vec<Net>),
}

/// A checked configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tunnel {
    pub key: Key,
    pub addresses: Vec<IpAddr>,
    pub mtu: u32,
    pub server_key: Key,
    pub preshared: Option<Key>,
    pub host: String,
    pub port: u16,
    pub dns: Vec<IpAddr>,
    pub search: Vec<String>,
    pub gateway: Option<IpAddr>,
    /// The gateway may be asked whether it is there.
    pub ask_gateway: bool,
    pub all: bool,
    /// Without the default routes.
    pub networks: Vec<Net>,
}

impl Tunnel {
    /// Checks every value, since all of it came from a server. What is needed and wrong is an
    /// error; a wrong entry in a list is left out.
    pub fn new(
        access: &VpnAccess,
        organization: bool,
        wanted: Option<&Traffic>,
        mtu: Option<u32>,
        preshared: Option<&Secret>,
    ) -> Result<Self, Reason> {
        let (server, client) = (&access.server, &access.client);
        let (host, port) = endpoint(&server.server_endpoint)
            .ok_or(Reason::Broken("the server's address is missing or wrong"))?;
        let addresses: Vec<_> = client
            .address
            .0
            .iter()
            .filter_map(|text| text.split('/').next()?.parse().ok())
            .filter(|address| is_unicast(*address))
            .collect();
        if addresses.is_empty() {
            return Err(Reason::Broken("it has no address for this computer"));
        }
        let mut networks: Vec<Net> = usable(&server.subnets.0);
        // In an organization everything goes through the VPN. On a single console the person can
        // choose, as soon as it says which networks it has.
        let site_only = !organization && !networks.is_empty();
        let all = match wanted {
            Some(Traffic::Only(list)) => {
                networks = list.iter().copied().filter(Net::is_usable).collect();
                false
            }
            Some(Traffic::Site) => !site_only,
            Some(Traffic::All) => true,
            None => !(site_only && server.is_intranet_mode),
        };
        let mut dns: Vec<IpAddr> = server
            .dns
            .0
            .iter()
            .filter_map(|text| text.parse().ok())
            .filter(|address| is_unicast(*address))
            .collect();
        dns.dedup();
        dns.truncate(8);
        networks.sort();
        networks.dedup();
        networks.truncate(MOST);
        let key = |text: &str, what| Key::parse(text).ok_or(Reason::Broken(what));
        Ok(Self {
            key: key(client.private_key.expose(), "its private key is wrong")?,
            addresses,
            mtu: mtu.unwrap_or(1280).clamp(1280, 1420),
            server_key: key(&server.server_public_key, "the server's key is wrong")?,
            preshared: match preshared {
                Some(text) => Some(Key::parse(text.expose()).ok_or(Reason::SessionDamaged)?),
                None => None,
            },
            host,
            port,
            dns,
            search: server
                .domain_suffix
                .0
                .iter()
                .map(|name| name.trim_matches('.').to_ascii_lowercase())
                .filter(|name| is_domain(name))
                .take(16)
                .collect(),
            gateway: server.gateway_ip.parse().ok().filter(|ip| is_unicast(*ip)),
            ask_gateway: !server.do_not_http_ping,
            all,
            networks,
        })
    }

    pub fn has_ipv6(&self) -> bool {
        self.addresses.iter().any(IpAddr::is_ipv6)
    }

    /// The DNS servers and the gateway, which stay reachable whatever the local network looks like.
    fn hosts(&self) -> impl Iterator<Item = Net> {
        self.dns.iter().chain(&self.gateway).copied().map(Net::host)
    }

    /// What WireGuard takes from the server and sends to it.
    pub fn allowed(&self) -> Vec<Net> {
        let mut all: Vec<_> = self.networks.iter().copied().chain(self.hosts()).collect();
        if self.all {
            all.extend([Net::ALL_V4, Net::ALL_V6]);
        }
        all.sort();
        all.dedup();
        all
    }
}

fn usable(list: &[String]) -> Vec<Net> {
    list.iter()
        .filter_map(|text| text.parse().ok())
        .filter(Net::is_usable)
        .collect()
}

/// `host:port` or `[address]:port`.
fn endpoint(text: &str) -> Option<(String, u16)> {
    let (host, port) = text.rsplit_once(':')?;
    let port = port.parse().ok().filter(|port| *port > 0)?;
    if let Some(inner) = host.strip_prefix('[') {
        let address: std::net::Ipv6Addr = inner.strip_suffix(']')?.parse().ok()?;
        return Some((address.to_string(), port));
    }
    is_domain(host).then(|| (host.to_owned(), port))
}

pub fn is_domain(name: &str) -> bool {
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    name.len() <= 253 && name.split('.').all(label)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Way {
    Tunnel(Device),
    /// Goes on with the machine's own routes.
    Local,
    Nowhere,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Route {
    pub table: u32,
    pub net: Net,
    pub way: Way,
    pub metric: u32,
}

/// `direct` are the networks this machine is part of.
pub fn routes(tunnel: &Tunnel, direct: &[Net]) -> Vec<Route> {
    let mut all = Vec::new();
    let mut lead = |table, net: Net| {
        for (way, metric) in [(Way::Tunnel(Device::Vpn), 10), (Way::Nowhere, 20)] {
            if way == Way::Nowhere || !net.is_v6() || tunnel.has_ipv6() {
                all.push(Route {
                    table,
                    net,
                    way,
                    metric,
                });
            }
        }
    };
    let hosts: BTreeSet<_> = tunnel.hosts().collect();
    for net in &hosts {
        lead(SITE, *net);
    }
    // Inside the site the local network is the better way, and the only one that works.
    let networks: Vec<_> = tunnel
        .networks
        .iter()
        .filter(|net| !hosts.contains(net) && !direct.iter().any(|own| own.holds(net)))
        .collect();
    for net in &networks {
        lead(SITE, **net);
    }
    if tunnel.all {
        lead(REST, Net::ALL_V4);
        lead(REST, Net::ALL_V6);
    }
    let local = direct
        .iter()
        .filter(|own| !hosts.contains(own) && networks.iter().any(|net| net.holds(own)));
    all.extend(local.map(|own| Route {
        table: SITE,
        net: *own,
        way: Way::Local,
        metric: 10,
    }));
    all.sort();
    all.dedup();
    all
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Act {
    /// Go on behind our rules.
    Skip,
    Table(u32),
    /// The main table, unless only a default route matches there. Anything up to /7 counts as one:
    /// a DHCP server can hand out halves and quarters of the internet as routes, to catch traffic
    /// that was meant for a VPN.
    MainWithoutDefault,
    /// Where `Skip` lands.
    Land,
}

pub const TCP: u8 = 6;
pub const UDP: u8 = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rule {
    pub v6: bool,
    pub priority: u32,
    pub act: Act,
    /// Only packets with this mark.
    pub mark: Option<u32>,
    pub from: Option<IpAddr>,
    pub protocol: Option<u8>,
    /// From the first to the last.
    pub from_port: Option<(u16, u16)>,
    pub to: Option<IpAddr>,
    pub to_port: Option<u16>,
}

impl Rule {
    pub fn new(v6: bool, priority: u32, act: Act) -> Self {
        Self {
            v6,
            priority,
            act,
            mark: None,
            from: None,
            protocol: None,
            from_port: None,
            to: None,
            to_port: None,
        }
    }
}

/// Where our own connections past the tunnel come from. The mark is not on the answers, and a
/// strict reverse path filter asks how one would reply to those. Below the ports that the system
/// gives to other programs.
pub const OUTSIDE: (u16, u16) = (20100, 20163);

/// `port` is the one WireGuard sends from, `listening` are the TCP ports with a server behind them.
/// `ours_only` says that names are asked at the VPN's servers and nowhere else.
pub fn rules(
    tunnel: &Tunnel,
    server: SocketAddr,
    port: u16,
    listening: &BTreeSet<u16>,
    ours_only: bool,
) -> Vec<Rule> {
    let mut all = Vec::new();
    for v6 in [false, true] {
        let rule = |priority, act| Rule::new(v6, priority, act);
        // The end comes first, so that nothing ever skips into nowhere.
        all.push(rule(LAST, Act::Land));
        for own in tunnel.addresses.iter().filter(|own| own.is_ipv6() == v6) {
            all.extend([SITE, REST].map(|table| Rule {
                from: Some(*own),
                ..rule(FIRST, Act::Table(table))
            }));
        }
        all.push(Rule {
            mark: Some(MARK),
            ..rule(FIRST + 1, Act::Skip)
        });
        all.extend([(UDP, 53), (TCP, 443)].map(|(protocol, port)| Rule {
            protocol: Some(protocol),
            from_port: Some(OUTSIDE),
            to_port: Some(port),
            ..rule(FIRST + 1, Act::Skip)
        }));
        // Without the interface there is no port.
        if server.is_ipv6() == v6 && port != 0 {
            // The mark is not on what comes in, and a strict reverse path filter asks how the
            // answer would leave.
            all.push(Rule {
                protocol: Some(UDP),
                from_port: Some((port, port)),
                to: Some(server.ip()),
                to_port: Some(server.port()),
                ..rule(FIRST + 1, Act::Skip)
            });
        }
        all.extend(listening.iter().map(|port| Rule {
            protocol: Some(TCP),
            from_port: Some((*port, *port)),
            ..rule(FIRST + 1, Act::Skip)
        }));
        all.push(rule(FIRST + 2, Act::Table(SITE)));
        if tunnel.all {
            if ours_only {
                all.extend([(UDP, 53), (TCP, 53), (UDP, 853), (TCP, 853)].map(
                    |(protocol, port)| Rule {
                        protocol: Some(protocol),
                        to_port: Some(port),
                        ..rule(FIRST + 3, Act::Table(REST))
                    },
                ));
            }
            all.push(rule(FIRST + 4, Act::MainWithoutDefault));
            all.push(rule(FIRST + 5, Act::Table(REST)));
        }
    }
    all
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use account::Texts;

    const TUNNEL: Way = Way::Tunnel(Device::Vpn);
    pub const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn access(change: impl FnOnce(&mut VpnAccess)) -> VpnAccess {
        let mut access = VpnAccess {
            server: Default::default(),
            client: Default::default(),
            mfa: false,
        };
        let texts = |list: &[&str]| Texts(list.iter().map(|t| (*t).to_owned()).collect());
        access.client.private_key = Secret::new(KEY);
        access.client.address = texts(&["10.9.0.2/24"]);
        access.server.server_public_key = KEY.into();
        access.server.server_endpoint = "vpn.example:51820".into();
        access.server.dns = texts(&["10.20.0.53"]);
        access.server.gateway_ip = "10.20.0.1".into();
        access.server.subnets = texts(&["10.20.0.0/16", "0.0.0.0/0"]);
        change(&mut access);
        access
    }

    pub fn tunnel(change: impl FnOnce(&mut VpnAccess)) -> Tunnel {
        Tunnel::new(&access(change), true, None, None, None).unwrap()
    }

    fn nets(list: &[&str]) -> Vec<Net> {
        list.iter().map(|text| text.parse().unwrap()).collect()
    }

    fn text(list: &[Net]) -> Vec<String> {
        list.iter().map(Net::to_string).collect()
    }

    #[test]
    fn networks_are_cut_to_their_length_and_compared() {
        let net: Net = "10.20.30.40/16".parse().unwrap();
        assert_eq!(net.to_string(), "10.20.0.0/16");
        assert!(net.holds(&net) && net.holds(&"10.20.1.0/24".parse().unwrap()));
        assert!(!net.holds(&"10.0.0.0/8".parse().unwrap()));
        assert!(Net::ALL_V4.holds(&net) && !Net::ALL_V6.holds(&net));
        assert_eq!(
            "fd00::1/64".parse::<Net>().unwrap().to_string(),
            "fd00::/64"
        );
        for bad in [
            "",
            "10.0.0.0/33",
            "fd00::/129",
            "10.0.0/8",
            "10.0.0.0/",
            "x/8",
        ] {
            assert!(bad.parse::<Net>().is_err(), "{bad}");
        }
    }

    #[test]
    fn what_is_needed_has_to_be_right() {
        let wrong = |change: fn(&mut VpnAccess)| {
            let made = Tunnel::new(&access(change), true, None, None, None);
            assert!(matches!(made, Err(Reason::Broken(_))), "{made:?}");
        };
        wrong(|a| a.client.private_key = Secret::new("short"));
        wrong(|a| a.server.server_public_key = String::new());
        wrong(|a| a.client.address.0.clear());
        wrong(|a| a.client.address.0 = vec!["127.0.0.1".into()]);
        for endpoint in [
            "",
            "vpn.example",
            "vpn.example:0",
            "vpn.example:70000",
            ":51820",
            "a b:1",
            "[x]:1",
        ] {
            let mut access = access(|_| {});
            access.server.server_endpoint = endpoint.into();
            assert!(
                Tunnel::new(&access, true, None, None, None).is_err(),
                "{endpoint}"
            );
        }
        let long = Secret::new(format!("{KEY}AAAA"));
        let made = Tunnel::new(&access(|_| {}), true, None, None, Some(&long));
        assert_eq!(made, Err(Reason::SessionDamaged));
    }

    #[test]
    fn a_wrong_entry_in_a_list_is_left_out() {
        let tunnel = tunnel(|a| {
            a.server.dns.0 = ["10.20.0.53", "127.0.0.1", "224.0.0.1", "x"]
                .map(String::from)
                .into();
            a.server.domain_suffix.0 = ["Acme.Lan", "bad name", ""].map(String::from).into();
            a.server.subnets.0 = ["10.20.0.0/16", "127.0.0.0/8", "::/0", "junk"]
                .map(String::from)
                .into();
            a.server.server_endpoint = "[2001:db8::5]:443".into();
        });
        assert_eq!(tunnel.dns, ["10.20.0.53".parse::<IpAddr>().unwrap()]);
        assert_eq!(tunnel.search, ["acme.lan"]);
        assert_eq!(text(&tunnel.networks), ["10.20.0.0/16"]);
        assert_eq!(
            (tunnel.host.as_str(), tunnel.port, tunnel.mtu),
            ("2001:db8::5", 443, 1280)
        );
    }

    #[test]
    fn who_decides_what_goes_through() {
        let all = |organization, intranet, wanted: Option<Traffic>| {
            let access = access(|a| a.server.is_intranet_mode = intranet);
            let made = Tunnel::new(&access, organization, wanted.as_ref(), None, None);
            made.unwrap().all
        };
        assert!(
            all(true, true, Some(Traffic::Site)),
            "an organization: everything"
        );
        assert!(all(false, false, None));
        assert!(!all(false, true, None), "the console's own default");
        assert!(all(false, true, Some(Traffic::All)));
        assert!(!all(false, false, Some(Traffic::Site)));
        let only = Traffic::Only(nets(&["192.168.5.0/24", "0.0.0.0/0"]));
        let made = Tunnel::new(&access(|_| {}), true, Some(&only), None, None).unwrap();
        assert!(!made.all);
        assert_eq!(
            text(&made.allowed()),
            ["10.20.0.1/32", "10.20.0.53/32", "192.168.5.0/24"]
        );
    }

    #[test]
    fn the_local_network_wins_over_the_site() {
        let find = |list: &[Route], net: &str| {
            let net = net.parse().unwrap();
            let ways = list.iter().filter(|r| r.table == SITE && r.net == net);
            ways.map(|route| route.way).collect::<Vec<_>>()
        };
        let tunnel = tunnel(|a| a.server.subnets.0.push("10.30.1.0/24".into()));
        let away = routes(&tunnel, &nets(&["192.0.2.0/24"]));
        assert_eq!(find(&away, "10.20.0.0/16"), [TUNNEL, Way::Nowhere]);
        // A machine inside the site: one of its networks is the site's, one is around another.
        let inside = routes(&tunnel, &nets(&["10.20.0.0/24", "10.30.0.0/16"]));
        assert_eq!(find(&inside, "10.20.0.0/16"), [TUNNEL, Way::Nowhere]);
        assert_eq!(find(&inside, "10.20.0.0/24"), [Way::Local]);
        assert_eq!(find(&inside, "10.30.1.0/24"), []);
        let hosts = ["10.20.0.53/32", "10.20.0.1/32"];
        assert!(hosts.iter().all(|host| find(&inside, host).len() == 2));
    }

    #[test]
    fn everything_has_a_way_that_leads_nowhere_behind_it() {
        let all = routes(&tunnel(|_| {}), &[]);
        for route in all.iter().filter(|route| route.way == TUNNEL) {
            let twin = Route {
                way: Way::Nowhere,
                metric: 20,
                ..*route
            };
            assert!(all.contains(&twin), "{route:?}");
        }
        // Without an IPv6 address there is no IPv6 through the tunnel, and none around it.
        let v6: Vec<_> = all.iter().filter(|route| route.net.is_v6()).collect();
        assert_eq!(v6.len(), 1);
        assert_eq!(
            (v6[0].net, v6[0].way, v6[0].table),
            (Net::ALL_V6, Way::Nowhere, REST)
        );
    }

    #[test]
    fn rules_are_in_the_order_that_keeps_connections_and_names() {
        let server = "198.51.100.5:51820".parse().unwrap();
        let tunnel = tunnel(|_| {});
        let v4 = |ours_only| {
            let mut all = rules(&tunnel, server, 40000, &[22].into(), ours_only);
            all.retain(|rule| !rule.v6);
            assert_eq!(all[0].act, Act::Land, "the landing place comes first");
            all.sort_by_key(|rule| rule.priority);
            all
        };
        let all = v4(true);
        let at = |found: &dyn Fn(&Rule) -> bool| all.iter().position(found).unwrap();
        let ssh = at(&|r| r.from_port == Some((22, 22)) && r.protocol == Some(TCP));
        let site = at(&|r| r.act == Act::Table(SITE) && r.from.is_none());
        let names = at(&|r| r.to_port == Some(53) && r.act != Act::Skip);
        let main = at(&|r| r.act == Act::MainWithoutDefault);
        let rest = at(&|r| r.act == Act::Table(REST) && r.from.is_none() && r.to_port.is_none());
        assert!(ssh < site && site < names && names < main && main < rest);
        let asks = |rule: &Rule| rule.to_port == Some(53) && rule.act != Act::Skip;
        assert!(!v4(false).iter().any(asks));
    }
}
