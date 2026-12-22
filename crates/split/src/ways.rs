//! Which way each address goes, and what the kernel is told about it.
//!
//! | Rule | Why |
//! |---|---|
//! | a site's mark: that site's table | a connection stays where it began, and our own questions reach the site they are for |
//! | WireGuard's packets: skip ours | a tunnel cannot run through itself |
//! | names asked at the machine's usual servers: skip ours | they never enter a tunnel, even if a rule holds the server's address |
//! | from an address of this machine: skip ours | connections that began outside go on, SSH before all |
//! | IPv6 instead: TCP from a port that something listens on | where a route leads nowhere the kernel asks once more with an address of the machine |
//! | table of the split | networks and the addresses of names, the most exact first |
//! | from a tunnel's address: that site's table | what belongs into a tunnel never leaves another way |
//!
//! An address is chosen for a connection before a firewall sees its first packet. So the addresses
//! of names are routes: with an nftables set and marks each connection would need its address
//! translated, and a strict reverse path filter would drop the answers. nftables only remembers
//! which site a connection belongs to.
//!
//! Each route into a tunnel has another behind it that leads nowhere, as in the crate `vpn`.

use crate::{
    forward::Way as Asked,
    rules::{Goal, Group, NameRule, Plan, SITES},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    net::IpAddr,
    process::{Command, Stdio},
    time::Duration,
};
use vpn::{
    Net, Reason,
    kernel::MARK,
    plan::{Act, Device, Route, Rule, Space, TCP, UDP, Way},
};

const FIRST: u32 = 20_120;
const LAST: u32 = 20_130;
/// The networks and names. The table of each site comes behind it.
const TABLE: u32 = 75_760;
pub const SPACE: Space = Space {
    tables: (TABLE, TABLE + SITES as u32),
    first: FIRST,
    last: LAST,
};

/// The addresses of names that are kept. More than this no person's programs ask for in minutes.
const ADDRESSES: usize = 4096;
/// A program can use an address a little longer than its record lasts.
const LONGER: Duration = Duration::from_secs(300);

/// The mark of a site's packets and connections. In the bits that are ours, next to WireGuard's.
pub fn mark(number: u8) -> u32 {
    MARK + 16 + u32::from(number)
}

fn table(number: u8) -> u32 {
    TABLE + u32::from(number)
}

/// A tunnel that is there, whether it works or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tunnel {
    pub number: u8,
    pub addresses: Vec<IpAddr>,
}

impl Tunnel {
    fn takes(&self, v6: bool) -> bool {
        self.addresses.iter().any(|ip| ip.is_ipv6() == v6)
    }
}

/// An address that a name led to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Named {
    name: String,
    until: Duration,
}

#[derive(Clone, Debug, Default)]
pub struct Ways {
    pub plan: Plan,
    /// By the id of the VPN.
    pub tunnels: BTreeMap<String, Tunnel>,
    /// The site that takes the traffic of each group now.
    pub chosen: BTreeMap<Group, String>,
    /// The sites whose tunnels work.
    pub up: BTreeSet<String>,
    /// The networks this machine is part of.
    pub direct: Vec<Net>,
    named: BTreeMap<IpAddr, Named>,
}

impl Ways {
    pub fn new(plan: Plan) -> Self {
        Self {
            plan,
            ..Self::default()
        }
    }

    pub fn site(&self, group: &Group) -> Option<&str> {
        self.chosen.get(group).map(String::as_str)
    }

    /// Who is asked for a name.
    pub fn servers(&self, name: &str) -> Asked {
        let Some(NameRule {
            goal: Goal::Sites(group),
            own_servers,
        }) = self.plan.name(name)
        else {
            return Asked::Usual;
        };
        let through = |ip: IpAddr, site: &str| {
            let tunnel = self.tunnels.get(site)?;
            self.up.contains(site).then(|| (ip, mark(tunnel.number)))
        };
        let Some(site) = self.site(group) else {
            return Asked::Site(Vec::new());
        };
        let shared = self.plan.dns.iter().filter(|_| !own_servers);
        let mut found: Vec<_> = shared
            .filter_map(|(ip, holder)| through(*ip, holder.as_deref().unwrap_or(site)))
            .collect();
        let own = self.plan.sites.get(site).map_or(&[][..], |site| &site.dns);
        found.extend(own.iter().filter_map(|ip| through(*ip, site)));
        // While the site is away, another site's servers would only give useless addresses.
        if !self.up.contains(site) {
            found.clear();
        }
        Asked::Site(found)
    }

    /// Takes the addresses of a name. When two names share one, the last one asked for wins, but a
    /// name that goes outside takes nothing out of a tunnel. Gives `None` when there is no room,
    /// else whether something is new.
    pub fn take(&mut self, name: &str, found: &[IpAddr], ttl: u32, now: Duration) -> Option<bool> {
        let Some(rule) = self.plan.name(name) else {
            return Some(false);
        };
        let direct = rule.goal == Goal::Direct;
        let until = now + Duration::from_secs(ttl.into()) + LONGER;
        let mut new = false;
        for ip in found {
            if direct && !self.may_leave(*ip) {
                continue;
            }
            match self.named.get_mut(ip) {
                Some(known) if known.name == name => known.until = known.until.max(until),
                known => {
                    if known.is_none() && self.named.len() >= ADDRESSES {
                        return None;
                    }
                    let name = name.to_owned();
                    self.named.insert(*ip, Named { name, until });
                    new = true;
                }
            }
        }
        Some(new)
    }

    /// The machine's usual DNS server says which addresses such a name has, and could name one of a
    /// site. So only what goes through the VPN for want of a rule can be let out.
    fn may_leave(&self, ip: IpAddr) -> bool {
        let named = self.named.get(&ip).and_then(|known| {
            let rule = self.plan.name(&known.name)?;
            Some(rule.goal != Goal::Direct)
        });
        let rest = self
            .plan
            .address(ip)
            .is_some_and(|(net, _)| net.length() == 0);
        rest && named != Some(true)
    }

    /// Forgets addresses whose time is over or whose name has no rule any more. Connections to them
    /// go on.
    pub fn forget(&mut self, now: Duration) {
        let plan = &self.plan;
        self.named
            .retain(|_, named| named.until > now && plan.name(&named.name).is_some());
    }

    pub fn addresses(&self) -> usize {
        self.named.len()
    }

    pub fn routes(&self) -> Vec<Route> {
        let mut goals = BTreeMap::new();
        for (net, goal) in &self.plan.nets {
            // Inside a site the local network is the better way.
            if !self.direct.iter().any(|own| own.holds(net)) {
                goals.insert(*net, goal);
            }
        }
        let holes = self.direct.iter().filter(|own| {
            let mut wider = goals.keys().filter(|net| net.holds(own));
            wider.next().is_some()
        });
        let holes: Vec<_> = holes.copied().collect();
        goals.extend(holes.into_iter().map(|own| (own, &Goal::Direct)));
        for (ip, named) in &self.named {
            if let Some(rule) = self.plan.name(&named.name) {
                goals.insert(Net::host(*ip), &rule.goal);
            }
        }
        let mut all = Vec::new();
        for (net, goal) in goals {
            let group = match goal {
                Goal::Sites(group) => group,
                Goal::Direct => {
                    all.push(route(TABLE, net, Way::Local));
                    continue;
                }
            };
            all.push(route(TABLE, net, Way::Nowhere));
            let tunnel = self.site(group).and_then(|site| self.tunnels.get(site));
            if let Some(tunnel) = tunnel.filter(|tunnel| tunnel.takes(net.is_v6())) {
                let device = Device::Site(tunnel.number);
                all.push(route(TABLE, net, Way::Tunnel(device)));
            }
        }
        for tunnel in self.tunnels.values() {
            for net in [Net::ALL_V4, Net::ALL_V6] {
                let table = table(tunnel.number);
                all.push(route(table, net, Way::Nowhere));
                if tunnel.takes(net.is_v6()) {
                    all.push(route(table, net, Way::Tunnel(Device::Site(tunnel.number))));
                }
            }
        }
        all
    }

    /// `own` are the machine's addresses, `listening` its TCP ports with a server behind them, and
    /// `usual` the DNS servers it asks without us.
    pub fn rules(&self, own: &[IpAddr], listening: &BTreeSet<u16>, usual: &[IpAddr]) -> Vec<Rule> {
        let mut all = Vec::new();
        for v6 in [false, true] {
            let rule = |step, act| Rule::new(v6, FIRST + step, act);
            // The end comes first, so that nothing ever skips into nowhere.
            all.push(Rule::new(v6, LAST, Act::Land));
            all.extend(self.tunnels.values().map(|tunnel| Rule {
                mark: Some(mark(tunnel.number)),
                ..rule(0, Act::Table(table(tunnel.number)))
            }));
            all.push(Rule {
                mark: Some(MARK),
                ..rule(1, Act::Skip)
            });
            // When all traffic goes through the VPN, so do these.
            let usual = usual
                .iter()
                .filter(|ip| ip.is_ipv6() == v6 && !self.plan.all);
            for server in usual {
                let ports = [(UDP, 53), (TCP, 53), (TCP, 853)];
                all.extend(ports.map(|(protocol, port)| Rule {
                    protocol: Some(protocol),
                    to: Some(*server),
                    to_port: Some(port),
                    ..rule(1, Act::Skip)
                }));
            }
            all.extend(listening.iter().filter(|_| v6).map(|port| Rule {
                protocol: Some(TCP),
                from_port: Some((*port, *port)),
                ..rule(1, Act::Skip)
            }));
            let own = own.iter().filter(|ip| ip.is_ipv4() && !v6);
            all.extend(own.map(|ip| Rule {
                from: Some(*ip),
                ..rule(1, Act::Skip)
            }));
            all.push(rule(2, Act::Table(TABLE)));
            for tunnel in self.tunnels.values() {
                let from = tunnel.addresses.iter().filter(|ip| ip.is_ipv6() == v6);
                all.extend(from.map(|ip| Rule {
                    from: Some(*ip),
                    ..rule(3, Act::Table(table(tunnel.number)))
                }));
            }
        }
        let mut known = BTreeSet::new();
        all.retain(|rule| known.insert(*rule));
        all
    }
}

fn route(table: u32, net: Net, way: Way) -> Route {
    let metric = if way == Way::Nowhere { 20 } else { 10 };
    Route {
        table,
        net,
        way,
        metric,
    }
}

/// The site for a group: the fastest that is up, but the one in use stays while no other is clearly
/// faster, and also while none is up. `sites` are in the administrator's order, each with whether it
/// is up and how many milliseconds its way takes.
pub fn choose(now: Option<&str>, sites: &[(String, bool, Option<u32>)]) -> Option<String> {
    let time = |time: Option<u32>| time.unwrap_or(u32::MAX);
    let best = sites.iter().filter(|(_, up, _)| *up);
    let Some((best, _, fastest)) = best.min_by_key(|(_, _, ms)| time(*ms)) else {
        let known = sites.iter().find(|(id, ..)| Some(id.as_str()) == now);
        return known.or(sites.first()).map(|(id, ..)| id.clone());
    };
    let current = sites
        .iter()
        .find(|(id, up, _)| *up && Some(id.as_str()) == now);
    if let Some((id, _, ms)) = current {
        let ms = time(*ms);
        if time(*fastest).saturating_add(10 + time(*fastest) / 4) >= ms {
            return Some(id.clone());
        }
    }
    Some(best.clone())
}

// ---- Which site a connection belongs to ----

const NAME: &str = "inet uur_split";

/// Marks for every number a site can have, so that this never changes.
fn table_text() -> String {
    let numbers = 1..=SITES as u8;
    let each = |line: &dyn Fn(String, u32) -> String| {
        let lines = numbers.clone();
        let lines = lines.map(|n| line(Device::Site(n).name(), mark(n)));
        lines.collect::<String>()
    };
    let came =
        each(&|name, mark| format!("iifname \"{name}\" ct state new ct mark set {mark:#x}\n"));
    let went =
        each(&|name, mark| format!("oifname \"{name}\" ct state new ct mark set {mark:#x}\n"));
    let ours = format!(
        "ct mark {:#x}-{:#x} meta mark set ct mark",
        mark(1),
        mark(SITES as u8)
    );
    format!(
        "table {NAME}\ndelete table {NAME}\ntable {NAME} {{
        chain came {{ type filter hook prerouting priority mangle; policy accept;\n{came}{ours}\n}}
        chain sent {{ type route hook output priority mangle; policy accept;\n{ours}\n}}
        chain went {{ type filter hook postrouting priority mangle; policy accept;\n{went}}}\n}}\n"
    )
}

fn nft(text: &str) -> Result<(), Reason> {
    let refused = |why: String| Reason::Kernel("the split VPN's firewall table", why);
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Reason::NoNftables)?;
    if let Some(mut input) = child.stdin.take() {
        // When it does not read, its own words say why.
        let _ = input.write_all(text.as_bytes());
    }
    let said = child
        .wait_with_output()
        .map_err(|e| refused(e.to_string()))?;
    let why = String::from_utf8_lossy(&said.stderr);
    said.status
        .success()
        .then_some(())
        .ok_or_else(|| refused(why.lines().next().unwrap_or_default().to_owned()))
}

/// Sets our table, unless it is there.
pub fn keep_connections() -> Result<(), Reason> {
    let there = Command::new("nft")
        .args(["list", "table", "inet", "uur_split"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| Reason::NoNftables)?;
    if there.success() {
        return Ok(());
    }
    nft(&table_text())
}

pub fn forget_connections() -> Result<(), Reason> {
    match nft(&format!("table {NAME}\ndelete table {NAME}\n")) {
        // Then it never was there.
        Err(Reason::NoNftables) => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tests::services;

    const NOW: Duration = Duration::from_secs(1000);

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn ways(kind: &str) -> Ways {
        let mut services = services();
        services.splitting.as_mut().unwrap().kind = kind.into();
        let tunnel = |number, address| Tunnel {
            number,
            addresses: vec![ip(address)],
        };
        let mut ways = Ways {
            plan: Plan::read(&services).unwrap(),
            // Both sites gave this machine the same address.
            tunnels: [
                ("a".to_owned(), tunnel(1, "10.9.0.2")),
                ("b".to_owned(), tunnel(2, "10.9.0.2")),
            ]
            .into(),
            ..Ways::default()
        };
        let groups: Vec<Group> = ways.plan.groups().into_iter().cloned().collect();
        for group in groups {
            ways.chosen.insert(group.clone(), group[0].clone());
        }
        ways
    }

    /// Where an address goes, as the kernel would see it.
    fn way(ways: &Ways, to: &str) -> Option<Way> {
        let host = Net::host(ip(to));
        let routes = ways.routes();
        let holding = routes
            .iter()
            .filter(|r| r.table == TABLE && r.net.holds(&host));
        let best = holding.min_by_key(|r| (u8::MAX - r.net.length(), r.metric));
        best.map(|route| route.way)
    }

    fn site(number: u8) -> Option<Way> {
        Some(Way::Tunnel(Device::Site(number)))
    }

    #[test]
    fn an_address_follows_the_last_name_and_a_rule_that_changed() {
        let mut ways = ways("tunnel");
        let shared = [ip("203.0.113.7")];
        assert_eq!(ways.take("x.corp.example", &shared, 5, NOW), Some(true));
        assert_eq!(way(&ways, "203.0.113.7"), site(1));
        assert_eq!(ways.take("x.corp.example", &shared, 5, NOW), Some(false));
        assert_eq!(ways.take("x.b.corp.example", &shared, 5, NOW), Some(true));
        assert_eq!(way(&ways, "203.0.113.7"), site(2));
        // A name beats a network, also the same one at the other site.
        ways.take("x.b.corp.example", &[ip("10.20.0.10")], 5, NOW);
        assert_eq!(way(&ways, "10.20.0.10"), site(2));
        assert_eq!(way(&ways, "10.20.0.11"), site(1));

        let mut services = services();
        services.splitting.as_mut().unwrap().tunnel.remove(1);
        ways.plan = Plan::read(&services).unwrap();
        ways.forget(NOW);
        assert_eq!(way(&ways, "203.0.113.7"), site(1), "the wider rule");
        services.splitting.as_mut().unwrap().tunnel.remove(0);
        ways.plan = Plan::read(&services).unwrap();
        ways.forget(NOW);
        assert_eq!((way(&ways, "203.0.113.7"), ways.addresses()), (None, 0));
    }

    #[test]
    fn a_short_record_is_kept_for_some_minutes() {
        let mut ways = ways("tunnel");
        ways.take("x.corp.example", &[ip("203.0.113.7")], 1, NOW);
        ways.forget(NOW + Duration::from_secs(300));
        assert_eq!(ways.addresses(), 1);
        ways.forget(NOW + Duration::from_secs(302));
        assert_eq!(ways.addresses(), 0);
    }

    #[test]
    fn there_is_a_limit_and_nothing_old_leaves_for_something_new() {
        let mut ways = ways("tunnel");
        let many: Vec<_> = (0..ADDRESSES as u32)
            .map(|n| IpAddr::from((0x0100_0000 + n).to_be_bytes()))
            .collect();
        assert_eq!(ways.take("x.corp.example", &many, 5, NOW), Some(true));
        let one = [ip("203.0.113.7")];
        assert_eq!(ways.take("x.corp.example", &one, 5, NOW), None);
        assert_eq!(way(&ways, "1.0.0.0"), site(1));
    }

    #[test]
    fn a_name_outside_takes_nothing_out_of_a_tunnel() {
        let mut ways = ways("all");
        let direct = "public.corp.example";
        ways.take(direct, &[ip("203.0.113.8"), ip("2001:db8::8")], 5, NOW);
        assert_eq!(way(&ways, "203.0.113.8"), Some(Way::Local));
        assert_eq!(way(&ways, "2001:db8::8"), Some(Way::Local));
        assert_eq!(way(&ways, "203.0.113.9"), site(1));
        assert_eq!(
            way(&ways, "2001:db8::9"),
            Some(Way::Nowhere),
            "no IPv6 there"
        );
        // The server lies: these are a site's own address and one that a tunnel name has.
        ways.take("x.corp.example", &[ip("203.0.113.7")], 5, NOW);
        ways.take(direct, &[ip("10.20.0.9"), ip("203.0.113.7")], 5, NOW);
        assert_eq!(way(&ways, "10.20.0.9"), site(1));
        assert_eq!(way(&ways, "203.0.113.7"), site(1));
    }

    #[test]
    fn the_local_network_wins_over_networks_but_not_over_names() {
        let mut ways = ways("tunnel");
        ways.direct = vec![
            "10.20.0.0/25".parse().unwrap(),
            "198.18.0.0/15".parse().unwrap(),
        ];
        assert_eq!(way(&ways, "10.20.0.10"), Some(Way::Local));
        assert_eq!(way(&ways, "10.20.0.200"), site(1));
        assert_eq!(way(&ways, "198.18.9.9"), None);
        ways.take("x.corp.example", &[ip("10.20.0.10")], 5, NOW);
        assert_eq!(way(&ways, "10.20.0.10"), site(1));
    }

    #[test]
    fn without_its_tunnel_an_address_leads_nowhere() {
        let mut ways = ways("tunnel");
        ways.take("x.corp.example", &[ip("203.0.113.7")], 5, NOW);
        ways.tunnels.clear();
        assert_eq!(way(&ways, "203.0.113.7"), Some(Way::Nowhere));
        assert_eq!(way(&ways, "10.20.0.9"), Some(Way::Nowhere));
    }

    #[test]
    fn names_are_asked_through_sites_that_are_up() {
        let mut ways = ways("tunnel");
        assert_eq!(ways.servers("other.example"), Asked::Usual);
        assert_eq!(ways.servers("public.corp.example"), Asked::Usual);
        assert_eq!(ways.servers("x.corp.example"), Asked::Site(vec![]));
        ways.up.insert("b".into());
        let own = (ip("10.30.0.53"), mark(2));
        assert_eq!(ways.servers("x.b.corp.example"), Asked::Site(vec![own]));
        ways.up.insert("a".into());
        let shared = (ip("10.20.0.53"), mark(1));
        let both = Asked::Site(vec![shared, own]);
        assert_eq!(ways.servers("x.b.corp.example"), both);
    }

    #[test]
    fn rules_keep_connections_before_they_look_at_addresses() {
        let ways = ways("tunnel");
        let own = [ip("192.0.2.10"), ip("2001:db8:1::10")];
        let (v6, mut all): (Vec<_>, Vec<_>) = ways
            .rules(&own, &[22].into(), &[ip("192.0.2.1")])
            .into_iter()
            .partition(|rule| rule.v6);
        assert!(v6.iter().all(|r| r.from.is_none()), "IPv6 would get out");
        let ssh = |r: &Rule| r.from_port == Some((22, 22)) && r.act == Act::Skip;
        assert!(v6.iter().any(ssh) && !all.iter().any(ssh));
        assert_eq!(all[0].act, Act::Land, "the landing place comes first");
        all.sort_by_key(|rule| rule.priority);
        let at = |found: &dyn Fn(&Rule) -> bool| all.iter().position(found).unwrap();
        let site = at(&|r| r.mark == Some(mark(2)) && r.act == Act::Table(TABLE + 2));
        let own = at(&|r| r.from == Some(ip("192.0.2.10")) && r.act == Act::Skip);
        let split = at(&|r| r.act == Act::Table(TABLE));
        let back = at(&|r| r.from == Some(ip("10.9.0.2")));
        assert!(site < own && own < split && split < back);
        assert!((1..=SITES as u8).all(|n| mark(n) != MARK));
    }

    #[test]
    fn the_fastest_site_is_taken_and_kept() {
        let sites = |a: (bool, Option<u32>), b: (bool, Option<u32>)| {
            [("a".to_owned(), a.0, a.1), ("b".to_owned(), b.0, b.1)]
        };
        let pick = |now, a, b| choose(now, &sites(a, b)).unwrap();
        assert_eq!(pick(None, (true, Some(50)), (true, Some(20))), "b");
        assert_eq!(pick(None, (true, None), (true, None)), "a", "the first");
        assert_eq!(pick(Some("a"), (true, Some(30)), (true, Some(20))), "a");
        assert_eq!(pick(Some("a"), (true, Some(90)), (true, Some(20))), "b");
        assert_eq!(pick(Some("a"), (true, None), (true, Some(20))), "b");
        assert_eq!(pick(Some("b"), (true, None), (true, None)), "b");
        assert_eq!(pick(Some("a"), (false, Some(1)), (true, None)), "b");
        assert_eq!(
            pick(Some("b"), (false, None), (false, None)),
            "b",
            "it waits"
        );
        assert_eq!(choose(None, &[]), None);
    }

    #[test]
    fn the_firewall_table_is_only_ours() {
        let text = table_text();
        assert!(text.starts_with("table inet uur_split\ndelete table inet uur_split\n"));
        assert!(text.contains("iifname \"uur-site16\" ct state new ct mark set 0x75750095"));
        assert!(!text.contains("flush"));
    }
}
