//! What the administrator's lists say, checked and in one form. Nothing here touches the machine.
//!
//! The most exact rule wins: a longer prefix before a shorter one, a whole name before an ending,
//! a longer ending before a shorter one. Between equals the order is private resources, tunnel
//! rules, bypass rules, networks of the sites.

use crate::resources::{self, Resource};
use account::{Services, SplitRule, VpnAccess};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};
use vpn::{
    Net, Traffic, Tunnel,
    plan::{is_domain, is_unicast},
};

/// So many sites can take the traffic of one rule.
pub const SITES_OF_A_RULE: usize = 5;
/// So many tunnels can be up at the same time.
pub const SITES: usize = 16;
/// systemd-resolved takes so many domains for one interface, and none at all when there are more.
const DOMAINS: usize = 256;
const NAMES: usize = 1000;
const NETS: usize = 1000;
const NO_DOT: &str = "systemd-resolved does not ask for names without a dot";

/// The sites that may take some traffic, by the ids of their VPNs, in the administrator's order.
pub type Group = Vec<String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Goal {
    /// Not through a VPN.
    Direct,
    Sites(Group),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameRule {
    pub goal: Goal,
    /// A private resource is asked for at the DNS servers of its own site.
    pub own_servers: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Site {
    pub name: String,
    pub dns: Vec<IpAddr>,
    /// The name of its VPN server, which has to be found without the VPN.
    server: String,
}

/// A rule that is not followed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Refused {
    pub rule: String,
    pub why: &'static str,
}

/// All of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// The sites that some rule uses, by the id of their VPN.
    pub sites: BTreeMap<String, Site>,
    pub nets: BTreeMap<Net, Goal>,
    whole: BTreeMap<String, NameRule>,
    /// The empty name stands for all names.
    endings: BTreeMap<String, NameRule>,
    /// The DNS servers for the names of rules, each with the site it belongs to.
    pub dns: Vec<(IpAddr, Option<String>)>,
    /// Where the way through a site is measured: host and port.
    pub test: Option<(String, u16)>,
    /// Everything goes through the VPN, except what a bypass rule names.
    pub all: bool,
    pub refused: Vec<Refused>,
    pub resources: Vec<Resource>,
}

impl Plan {
    /// `None` when the organization has no split VPN, or this person has no part in it.
    pub fn read(services: &Services) -> Option<Self> {
        let splitting = services.splitting.as_ref().filter(|split| split.enabled)?;
        let mut reader = Reader {
            vpns: &services.vpn,
            plan: Self {
                all: splitting.kind != "tunnel",
                test: host_and_port(&splitting.test_url),
                resources: resources::list(services),
                ..Self::default()
            },
        };
        for resource in reader.plan.resources.clone() {
            if !resource.name.contains('.') {
                reader.refuse(&format!("resource {}", resource.name), NO_DOT);
                continue;
            }
            let rule = NameRule {
                goal: Goal::Sites(resource.vpn_ids),
                own_servers: true,
            };
            reader.plan.whole.entry(resource.name).or_insert(rule);
        }
        for rule in &splitting.tunnel {
            let goal = match reader.group(&rule.vpn_ids) {
                Some(group) => Ok(Goal::Sites(group)),
                None => Err("it belongs to a VPN that is not offered to you"),
            };
            reader.rule(rule, goal);
        }
        for rule in &splitting.bypass {
            reader.rule(rule, Ok(Goal::Direct));
        }
        let mut networks = Vec::new();
        for entry in &splitting.site_networks {
            let site = services.vpn.iter().find(|vpn| {
                let of_site = entry.vpn_id.is_empty() && vpn.server.site_id == entry.site_id;
                vpn.server.id == entry.vpn_id || of_site
            });
            // The list names everybody's sites, also those this person has no VPN to.
            let Some(site) = site else { continue };
            for text in &entry.subnets.0 {
                match text.parse::<Net>() {
                    Ok(net) if net.is_usable() => {
                        networks.push((net, site.server.id.clone()));
                        reader.net(net, Goal::Sites(vec![site.server.id.clone()]));
                    }
                    _ => reader.refuse(text, "it is not a network that can lie behind a VPN"),
                }
            }
        }
        if reader.plan.all
            && let Some(group) = reader.group(&[])
        {
            for net in [Net::ALL_V4, Net::ALL_V6] {
                reader.net(net, Goal::Sites(group.clone()));
            }
            // These never leave the local network.
            let near = ["169.254.0.0/16", "224.0.0.0/3", "fe80::/10", "ff00::/8"];
            for net in near.iter().filter_map(|net| net.parse().ok()) {
                reader.net(net, Goal::Direct);
            }
            let rule = NameRule {
                goal: Goal::Sites(group),
                own_servers: false,
            };
            reader.plan.endings.entry(String::new()).or_insert(rule);
        }
        let Reader { mut plan, .. } = reader;
        let holder = |ip: IpAddr| {
            let holding = networks.iter().filter(|(net, _)| net.holds(&Net::host(ip)));
            // The first of the longest ones.
            let best = holding.rev().max_by_key(|(net, _)| net.length());
            best.map(|(_, site)| site.clone())
        };
        plan.dns = addresses(&splitting.dns.0)
            .map(|ip| (ip, holder(ip)))
            .collect();
        let used: BTreeSet<_> = plan.groups().into_iter().flatten().cloned().collect();
        for vpn in services.vpn.iter().filter(|v| used.contains(&v.server.id)) {
            let site = Site::read(vpn);
            if plan.sites.len() < SITES {
                plan.sites.insert(vpn.server.id.clone(), site);
            } else {
                let why = "there are too many sites, and its traffic is held back";
                let rule = site.name;
                plan.refused.push(Refused { rule, why });
            }
        }
        (!plan.sites.is_empty()).then_some(plan)
    }

    /// Every set of sites that some rule names.
    pub fn groups(&self) -> BTreeSet<&Group> {
        let names = self.whole.values().chain(self.endings.values());
        self.nets
            .values()
            .chain(names.map(|rule| &rule.goal))
            .filter_map(|goal| match goal {
                Goal::Sites(group) => Some(group),
                Goal::Direct => None,
            })
            .collect()
    }

    /// The rule for this name, in lower case and without a dot at the end. `None` means that it is
    /// nobody's business here.
    pub fn name(&self, name: &str) -> Option<&NameRule> {
        // A tunnel cannot be the way to its own server's name.
        if self.sites.values().any(|site| site.server == name) {
            return None;
        }
        if let Some(rule) = self.whole.get(name) {
            return Some(rule);
        }
        let mut rest = name;
        loop {
            if let Some(rule) = self.endings.get(rest) {
                return Some(rule);
            }
            if rest.is_empty() {
                return None;
            }
            rest = rest.split_once('.').map_or("", |(_, rest)| rest);
        }
    }

    /// The rule for this address.
    pub fn address(&self, ip: IpAddr) -> Option<(&Net, &Goal)> {
        let host = Net::host(ip);
        let holding = self.nets.iter().filter(|(net, _)| net.holds(&host));
        holding.max_by_key(|(net, _)| net.length())
    }

    /// The domains whose names have to come to our own server. When there are more than
    /// systemd-resolved takes, wider ones stand for them; the names in between are then asked at the
    /// machine's usual servers from here.
    pub fn domains(&self) -> Vec<String> {
        let ours = |(name, rule): (&String, &NameRule)| {
            matches!(rule.goal, Goal::Sites(_)).then(|| name.clone())
        };
        let mut found: BTreeSet<_> = self.whole.iter().filter_map(ours).collect();
        found.extend(self.endings.iter().filter_map(ours));
        let labels = |name: &String| name.split('.').count();
        let mut depth = found.iter().map(labels).max().unwrap_or_default();
        loop {
            let wider = |name: &str| {
                let mut rest = name;
                while !rest.is_empty() {
                    rest = rest.split_once('.').map_or("", |(_, rest)| rest);
                    if found.contains(rest) {
                        return true;
                    }
                }
                false
            };
            let outer: Vec<_> = found.iter().filter(|n| !wider(n)).cloned().collect();
            if outer.len() <= DOMAINS {
                return outer;
            }
            depth -= 1;
            if depth == 0 {
                return vec![String::new()];
            }
            let shorter = |name: String| {
                let more = labels(&name).saturating_sub(depth);
                name.splitn(more + 1, '.')
                    .last()
                    .unwrap_or_default()
                    .to_owned()
            };
            found = outer.into_iter().map(shorter).collect();
        }
    }
}

impl Site {
    fn read(vpn: &VpnAccess) -> Self {
        let server = &vpn.server;
        let names = [&server.name, &server.site_name, &server.id];
        let name = names.into_iter().find(|name| !name.is_empty());
        let host = server.server_endpoint.rsplit_once(':');
        Self {
            name: shown(name.unwrap_or(&server.id)),
            dns: addresses(&server.dns.0).collect(),
            server: host.map_or("", |(host, _)| host).to_ascii_lowercase(),
        }
    }
}

struct Reader<'a> {
    vpns: &'a [VpnAccess],
    plan: Plan,
}

impl Reader<'_> {
    fn refuse(&mut self, rule: &str, why: &'static str) {
        let rule = shown(rule);
        self.plan.refused.push(Refused { rule, why });
    }

    /// Those of these VPNs that the person has; without any named, all of them.
    fn group(&self, ids: &[String]) -> Option<Group> {
        let mut own: Vec<_> = self.vpns.iter().collect();
        // One that does not run now can come back, but takes no place from one that does.
        own.sort_by_key(|vpn| !can_connect(vpn));
        let own = own.iter().map(|vpn| &vpn.server.id);
        let mut found: Group = match ids {
            [] => own.cloned().collect(),
            ids => own.filter(|id| ids.contains(id)).cloned().collect(),
        };
        found.truncate(SITES_OF_A_RULE);
        (!found.is_empty()).then_some(found)
    }

    fn net(&mut self, net: Net, goal: Goal) {
        self.plan.nets.entry(net).or_insert(goal);
    }

    fn rule(&mut self, rule: &SplitRule, goal: Result<Goal, &'static str>) {
        if let Err(why) = goal.and_then(|goal| self.take(rule, goal)) {
            self.refuse(&format!("{} {}", rule.kind, rule.value), why);
        }
    }

    fn take(&mut self, rule: &SplitRule, goal: Goal) -> Result<(), &'static str> {
        match rule.kind.as_str() {
            "ip_cidr" => {
                let net: Net = rule.value.parse()?;
                // Zeros are the start of "everything" or of a half of it.
                let wide = net.address().is_unspecified() && net.length() < 8;
                if !net.is_usable() && !wide {
                    return Err("it is not a network that can lie behind a VPN");
                }
                if self.plan.nets.len() >= NETS {
                    return Err("there are too many networks");
                }
                self.net(net, goal);
            }
            "domain" => {
                let name = rule.value.trim_start_matches("*.").trim_matches('.');
                let name = name.to_ascii_lowercase();
                if !is_domain(&name) {
                    return Err("it is not a domain name");
                }
                if self.plan.whole.len() + self.plan.endings.len() >= NAMES {
                    return Err("there are too many names");
                }
                let names = match rule.match_type.as_str() {
                    "full" if !name.contains('.') => return Err(NO_DOT),
                    "full" => &mut self.plan.whole,
                    "suffix" => &mut self.plan.endings,
                    _ => return Err("this app knows whole names and endings only"),
                };
                let own_servers = false;
                names.entry(name).or_insert(NameRule { goal, own_servers });
            }
            // The specification knows no rules for programs, and other kinds may come.
            _ => return Err("this app can only tell traffic apart by address and by domain"),
        }
        Ok(())
    }
}

/// Whether there is something to connect to.
pub fn can_connect(vpn: &VpnAccess) -> bool {
    vpn.usable() && Tunnel::new(vpn, true, Some(&Traffic::All), None, None).is_ok()
}

pub fn addresses(list: &[String]) -> impl Iterator<Item = IpAddr> {
    let parsed = list.iter().filter_map(|text| text.parse().ok());
    parsed.filter(|ip| is_unicast(*ip)).take(8)
}

/// Text of somebody else's, without characters that change how the rest is shown.
pub fn shown(text: &str) -> String {
    let odd = |c: char| {
        c.is_control()
            || matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let kept: String = text.chars().filter(|c| !odd(*c)).take(128).collect();
    kept.trim().to_owned()
}

fn host_and_port(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let usual = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let place = rest.split(['/', '?', '#']).next()?;
    let (host, port) = match place.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (place, usual),
    };
    is_domain(host).then(|| (host.to_ascii_lowercase(), port))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use account::{Secret, SiteNetwork, Splitting, Texts};

    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn texts(list: &[&str]) -> Texts {
        Texts(list.iter().map(|text| (*text).to_owned()).collect())
    }

    pub fn vpn(id: &str, dns: &[&str]) -> VpnAccess {
        let mut vpn = VpnAccess {
            server: Default::default(),
            client: Default::default(),
            mfa: false,
        };
        let server = &mut vpn.server;
        server.id = id.into();
        server.site_id = format!("site-{id}");
        server.enable = true;
        server.health.available = true;
        server.health.running = true;
        server.health.configured = true;
        server.server_endpoint = format!("{id}.corp.example:51820");
        server.server_public_key = KEY.into();
        server.dns = texts(dns);
        vpn.client.private_key = Secret::new(KEY);
        vpn.client.address = texts(&["10.9.0.2"]);
        vpn
    }

    fn rule(kind: &str, value: &str, how: &str, vpns: &[&str]) -> SplitRule {
        SplitRule {
            kind: kind.into(),
            value: value.into(),
            match_type: how.into(),
            vpn_ids: vpns.iter().map(|id| (*id).to_owned()).collect(),
            ..SplitRule::default()
        }
    }

    /// Sites `a` and `b` with the same network, and a rule of each kind.
    pub fn services() -> Services {
        let network = |id: &str| SiteNetwork {
            vpn_id: id.into(),
            subnets: texts(&["10.20.0.0/24"]),
            ..SiteNetwork::default()
        };
        Services {
            vpn: vec![vpn("a", &["10.20.0.53"]), vpn("b", &["10.30.0.53"])],
            splitting: Some(Splitting {
                enabled: true,
                kind: "tunnel".into(),
                tunnel: vec![
                    rule("domain", "Corp.Example", "suffix", &["a"]),
                    rule("domain", "b.corp.example", "suffix", &["b"]),
                    rule("domain", "one.example", "full", &["a", "b"]),
                    rule("ip_cidr", "198.18.0.0/16", "", &["b"]),
                ],
                bypass: vec![
                    rule("domain", "public.corp.example", "suffix", &[]),
                    rule("ip_cidr", "198.18.5.0/24", "", &[]),
                ],
                site_networks: vec![network("a"), network("b"), network("nobody")],
                dns: texts(&["10.20.0.53"]),
                test_url: "https://test.example/204".into(),
                ..Splitting::default()
            }),
            ..Services::default()
        }
    }

    fn sites(list: &[&str]) -> Goal {
        Goal::Sites(list.iter().map(|id| (*id).to_owned()).collect())
    }

    #[test]
    fn the_most_exact_rule_wins() {
        let plan = Plan::read(&services()).unwrap();
        let goal = |name: &str| plan.name(name).map(|rule| rule.goal.clone());
        assert_eq!(goal("corp.example"), Some(sites(&["a"])));
        assert_eq!(goal("deep.wiki.corp.example"), Some(sites(&["a"])));
        assert_eq!(goal("x.b.corp.example"), Some(sites(&["b"])));
        assert_eq!(goal("x.public.corp.example"), Some(Goal::Direct));
        assert_eq!(goal("one.example"), Some(sites(&["a", "b"])));
        for other in ["x.one.example", "notcorp.example", "example", ""] {
            assert_eq!(goal(other), None, "{other}");
        }
        assert_eq!(goal("a.corp.example"), None, "the VPN's own server");
        let at = |ip: &str| plan.address(ip.parse().unwrap()).map(|(_, g)| g.clone());
        assert_eq!(at("198.18.9.9"), Some(sites(&["b"])));
        assert_eq!(at("198.18.5.9"), Some(Goal::Direct));
        assert_eq!(at("10.20.0.9"), Some(sites(&["a"])), "the first of two");
        assert_eq!(at("192.0.2.1"), None);
        assert_eq!(plan.domains(), ["corp.example", "one.example"]);
        let dns = "10.20.0.53".parse().unwrap();
        assert_eq!(plan.dns, [(dns, Some("a".into()))]);
        assert_eq!(plan.test, Some(("test.example".into(), 443)));
    }

    #[test]
    fn what_cannot_be_done_is_refused_and_said() {
        let mut services = services();
        let bad = [
            rule("app", "/usr/bin/firefox", "", &["a"]),
            rule("domain", "not a name", "suffix", &["a"]),
            rule("domain", "x.example", "regex", &["a"]),
            rule("domain", "nas", "full", &["a"]),
            rule("ip_cidr", "127.0.0.0/8", "", &["a"]),
            rule("ip_cidr", "10.0.0.0/40", "", &["a"]),
            rule("domain", "other.example", "full", &["somebody-elses"]),
        ];
        services.splitting.as_mut().unwrap().tunnel = bad.to_vec();
        let plan = Plan::read(&services).unwrap();
        assert_eq!(plan.refused.len(), bad.len());
        assert_eq!(plan.refused[0].rule, "app /usr/bin/firefox");
        assert!(plan.refused[0].why.contains("by address and by domain"));
        assert!(plan.domains().is_empty());
    }

    #[test]
    fn everything_but_the_bypass_rules() {
        let mut services = services();
        services.splitting.as_mut().unwrap().kind = "bypass".into();
        let plan = Plan::read(&services).unwrap();
        assert!(plan.all);
        assert_eq!(plan.domains(), [""]);
        assert_eq!(plan.name("any.thing").unwrap().goal, sites(&["a", "b"]));
        assert_eq!(plan.name("public.corp.example").unwrap().goal, Goal::Direct);
        let at = |ip: &str| plan.address(ip.parse().unwrap()).unwrap().1.clone();
        assert_eq!(at("203.0.113.1"), sites(&["a", "b"]));
        assert_eq!(at("2001:db8::1"), sites(&["a", "b"]));
        assert_eq!(at("224.0.0.251"), Goal::Direct);
    }

    #[test]
    fn without_split_vpn_there_is_no_plan() {
        let mut off = services();
        off.splitting.as_mut().unwrap().enabled = false;
        assert_eq!(Plan::read(&off), None);
        let mut nobody = services();
        nobody.vpn.clear();
        assert_eq!(Plan::read(&nobody), None);
    }

    #[test]
    fn a_site_that_does_not_run_keeps_its_rules() {
        let mut services = services();
        services.vpn[0].server.enable = false;
        let plan = Plan::read(&services).unwrap();
        assert_eq!(plan.name("corp.example").unwrap().goal, sites(&["a"]));
        assert_eq!(plan.name("one.example").unwrap().goal, sites(&["b", "a"]));
    }

    #[test]
    fn a_long_list_of_names_fits_into_systemd_resolved() {
        let domains = |names: &mut dyn Iterator<Item = String>| {
            let rule = NameRule {
                goal: Goal::Sites(vec!["a".into()]),
                own_servers: false,
            };
            let whole = names.map(|name| (name, rule.clone())).collect();
            let plan = Plan {
                whole,
                ..Plan::default()
            };
            plan.domains()
        };
        let exact = domains(&mut (0..DOMAINS).map(|n| format!("n{n}.x.example")));
        assert_eq!(exact.len(), DOMAINS);
        let mixed = (0..DOMAINS).map(|n| format!("n{n}.x.example"));
        let mixed = domains(&mut mixed.chain(["corp.example".into(), "nas".into()]));
        assert_eq!(mixed, ["corp.example", "nas", "x.example"]);
        assert_eq!(domains(&mut (0..999).map(|n| format!("n{n}"))), [""]);
    }

    #[test]
    fn text_from_outside_cannot_change_how_the_rest_is_shown() {
        assert_eq!(shown("a\u{202e}b\n\u{200f}c "), "abc");
        assert_eq!(shown(&"x".repeat(500)).len(), 128);
    }
}
