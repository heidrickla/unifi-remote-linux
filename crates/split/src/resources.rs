//! Private resources: names inside the network that the administrator publishes to certain people.
//! What a person may reach is decided by the console; this list is only for showing and opening.

use crate::rules::{SITES_OF_A_RULE, addresses, can_connect, shown};
use account::{ResourceAccess, Services};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeSet, net::IpAddr};

const MOST: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Resource {
    pub id: String,
    /// The real host name. Show it under the title, which can say anything.
    pub name: String,
    pub title: String,
    pub icon: Icon,
    pub online: Option<bool>,
    /// `applied`, `pending` or `failed`, in the server's word.
    pub status: String,
    /// The address to open; `None` when there is nothing to open and only the name is of use.
    pub address: Option<String>,
    /// The VPNs that lead to it.
    pub vpn_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Icon {
    Nas,
    Server,
    Other,
}

/// What the VPN is doing when somebody wants to open a resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Way {
    /// Connecting or disconnecting.
    Busy,
    Split,
    /// A full tunnel to the site of this VPN.
    Full(String),
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Click {
    Nothing,
    Open {
        address: String,
    },
    /// Ask whether to switch to this VPN, then open.
    AskToSwitch {
        vpn: String,
    },
    /// Ask whether to connect, then open.
    AskToConnect {
        vpn: String,
    },
}

/// The resources this person may see, checked.
pub fn list(services: &Services) -> Vec<Resource> {
    let mut known = BTreeSet::new();
    let all = services.resources.iter();
    all.filter_map(|access| read(services, access))
        .filter(|resource| known.insert(resource.name.clone()))
        .take(MOST)
        .collect()
}

fn read(services: &Services, access: &ResourceAccess) -> Option<Resource> {
    let resource = &access.resource;
    let serves = |id: &&String| {
        let mut vpns = services.vpn.iter();
        vpns.any(|vpn| {
            let dns = addresses(&vpn.server.dns.0);
            vpn.server.id == **id && can_connect(vpn) && dns.into_iter().any(|ip| ip.is_ipv4())
        })
    };
    let vpn_ids: Vec<_> = resource.vpn_ids.iter().filter(serves).cloned().collect();
    if vpn_ids.is_empty() || !is_host(&resource.name) {
        return None;
    }
    let title = shown(&resource.display_name);
    Some(Resource {
        id: resource.id.clone(),
        title: if title.is_empty() {
            resource.name.clone()
        } else {
            title
        },
        icon: icon(resource.fingerprint.as_ref()),
        online: access.online,
        status: shown(&access.status),
        address: address(&resource.name, resource.launch.as_ref()),
        name: resource.name.clone(),
        vpn_ids: vpn_ids.into_iter().take(SITES_OF_A_RULE).collect(),
    })
}

/// A host name in lower case that is not an address.
fn is_host(name: &str) -> bool {
    let label = |label: &str| {
        let inner = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        (1..=63).contains(&label.len())
            && label.bytes().all(inner)
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    let last = name.rsplit('.').next().unwrap_or_default();
    name.len() <= 253
        && name.split('.').all(label)
        && !last.bytes().all(|b| b.is_ascii_digit())
        && name.parse::<IpAddr>().is_err()
}

fn icon(fingerprint: Option<&Value>) -> Icon {
    let kind = fingerprint.and_then(|print| print.get("dev_cat").or_else(|| print.get("devCat")));
    let number = kind.and_then(|kind| kind.as_i64().or_else(|| kind.as_str()?.parse().ok()));
    match number {
        Some(18) => Icon::Nas,
        Some(56) => Icon::Server,
        _ => Icon::Other,
    }
}

/// Without a `launch` it is a web page; a broken one means that there is nothing to open.
fn address(name: &str, launch: Option<&Value>) -> Option<String> {
    let launch = match launch {
        None | Some(Value::Null) => return Some(format!("https://{name}/")),
        Some(launch) => launch,
    };
    let scheme = launch.get("scheme")?.as_str()?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let port = match launch.get("port") {
        None | Some(Value::Null) => String::new(),
        Some(port) => {
            let port = u16::try_from(port.as_u64()?)
                .ok()
                .filter(|port| *port > 0)?;
            format!(":{port}")
        }
    };
    Some(format!("{scheme}://{name}{port}/"))
}

impl Resource {
    /// What a click on it does.
    pub fn click(&self, way: &Way) -> Click {
        let (Some(address), Some(vpn)) = (self.address.clone(), self.vpn_ids.first().cloned())
        else {
            return Click::Nothing;
        };
        match way {
            Way::Busy => Click::Nothing,
            Way::Split => Click::Open { address },
            Way::Full(vpn) if self.vpn_ids.contains(vpn) => Click::Open { address },
            Way::Full(_) => Click::AskToSwitch { vpn },
            Way::Down => Click::AskToConnect { vpn },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Goal, Plan, tests::services};
    use serde_json::json;

    fn resource(id: &str, name: &str, vpn_ids: &[&str]) -> ResourceAccess {
        ResourceAccess {
            resource: account::Resource {
                id: id.into(),
                name: name.into(),
                vpn_ids: vpn_ids.iter().map(|id| (*id).to_owned()).collect(),
                ..Default::default()
            },
            status: "applied".into(),
            online: Some(true),
        }
    }

    #[test]
    fn only_whole_resources_with_a_way_to_them_are_shown() {
        let mut services = services();
        services.resources = vec![
            resource("1", "wiki.internal", &["a"]),
            resource("2", "wiki.internal", &["b"]),
            resource("3", "Upper.internal", &["a"]),
            resource("4", "10.0.0.1", &["a"]),
            resource("5", "-x.internal", &["a"]),
            resource("6", "nas", &["not mine", "b"]),
            resource("7", "gone.internal", &["not mine"]),
            resource("8", "a..b", &["a"]),
        ];
        let ids = |services: &Services| {
            let all = list(services).into_iter();
            all.map(|resource| resource.id).collect::<Vec<_>>()
        };
        assert_eq!(ids(&services), ["1", "6"]);
        assert_eq!(list(&services)[1].vpn_ids, ["b"]);
        services.vpn[1].server.dns.0 = vec!["127.0.0.1".into(), "fd00::53".into()];
        assert_eq!(ids(&services), ["1"], "no DNS server that could be asked");
        services.vpn[0].server.server_endpoint = "nowhere".into();
        assert!(ids(&services).is_empty());
    }

    #[test]
    fn they_come_before_all_other_rules() {
        let mut services = services();
        services.resources = vec![resource("1", "x.b.corp.example", &["a"])];
        let plan = Plan::read(&services).unwrap();
        let rule = plan.name("x.b.corp.example").unwrap();
        assert_eq!(rule.goal, Goal::Sites(vec!["a".into()]));
        assert!(rule.own_servers);
    }

    #[test]
    fn only_web_pages_are_opened() {
        let open = |launch: Option<Value>| address("nas.lan", launch.as_ref());
        assert_eq!(open(None).unwrap(), "https://nas.lan/");
        assert_eq!(open(Some(Value::Null)).unwrap(), "https://nas.lan/");
        let port = json!({"scheme": "http", "port": 8080});
        assert_eq!(open(Some(port)).unwrap(), "http://nas.lan:8080/");
        for bad in [
            json!({"scheme": "ssh"}),
            json!({"scheme": "javascript"}),
            json!({"port": 80}),
            json!({"scheme": "http", "port": 70000}),
            json!({"scheme": "http", "port": 0}),
            json!("http"),
        ] {
            assert_eq!(open(Some(bad.clone())), None, "{bad}");
        }
    }

    #[test]
    fn a_click_depends_on_the_vpn() {
        let mut services = services();
        services.resources = vec![resource("1", "wiki.internal", &["a"])];
        let wiki = list(&services).remove(0);
        let address = "https://wiki.internal/".to_owned();
        let vpn = || "a".to_owned();
        let open = Click::Open { address };
        assert_eq!(wiki.click(&Way::Busy), Click::Nothing);
        assert_eq!(wiki.click(&Way::Split), open);
        assert_eq!(wiki.click(&Way::Full("a".into())), open);
        let other = wiki.click(&Way::Full("b".into()));
        assert_eq!(other, Click::AskToSwitch { vpn: vpn() });
        assert_eq!(wiki.click(&Way::Down), Click::AskToConnect { vpn: vpn() });
        assert_eq!(icon(Some(&json!({"devCat": "18"}))), Icon::Nas);
    }
}
