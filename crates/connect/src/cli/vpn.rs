//! The commands for the VPN.

use super::{
    Done, VpnTask, Whose,
    client::{Client, Watching},
    sign_in::come_back,
};
use crate::words::{self, offers, text};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn vpn(control: &Path, what: Option<VpnTask>) -> Done {
    let mut client = Client::connect(control)?;
    match what {
        None => show_vpns(&mut client),
        Some(VpnTask::Connect {
            vpn,
            split,
            everything,
            only_site,
            at,
        }) => {
            let site = client.site(at.site.as_deref(), at.whose)?;
            let vpn = vpn.map(|name| vpn_named(&site, &name)).transpose()?;
            let everything = (everything || only_site).then_some(everything);
            client.have(
                json!({"command": "vpnConnect", "site": site["site"], "vpn": vpn,
                "split": split, "everything": everything, "computer": at.whose.computer}),
            )?;
            follow_vpn(control, at.whose)
        }
        Some(VpnTask::Disconnect) => {
            client.have(json!({"command": "vpnDisconnect"}))?;
            println!("The VPN is disconnected.");
            Ok(())
        }
        Some(VpnTask::Renew { whose }) => {
            client.have(json!({"command": "vpnRenew", "computer": whose.computer}))?;
            let before = Watching::start(control, whose)?.next()?["vpn"]["session_ends_at"].clone();
            let mut watch = Watching::start(control, whose)?;
            let url = loop {
                if let Some(url) = watch.next()?["vpn"]["signInUrl"].as_str() {
                    break url.to_owned();
                }
            };
            let done = |account: &Value| {
                account["vpn"]["signInUrl"].is_null() || account["vpn"]["session_ends_at"] != before
            };
            answer_for_vpn(control, &url, whose, done)?;
            println!("The VPN session was renewed.");
            Ok(())
        }
    }
}

fn vpn_named(site: &Value, name: &str) -> Result<Value, String> {
    let all = site["vpns"].as_array();
    let named = |one: &&Value| {
        text(&one["name"]).eq_ignore_ascii_case(name)
            || text(&one["place"]).eq_ignore_ascii_case(name)
            || one["id"] == name
    };
    let mut found = all.into_iter().flatten().filter(named);
    match (found.next(), found.next()) {
        (Some(one), None) => Ok(one["id"].clone()),
        (None, _) => Err("There is no such VPN. \"unifi-remote vpn\" lists them.".into()),
        _ => Err(
            "Several VPNs have this name. Give the id that \"unifi-remote account --json\" shows."
                .into(),
        ),
    }
}

/// Tells how the connection comes up, until it is there or was given up.
pub(super) fn follow_vpn(control: &Path, whose: Whose) -> Done {
    let mut watch = Watching::start(control, whose)?;
    let mut before = Value::Null;
    loop {
        let account = watch.next()?;
        let vpn = &account["vpn"];
        if vpn["phase"] == before && vpn["phase"] != "sign_in" {
            continue;
        }
        before = vpn["phase"].clone();
        match vpn["phase"].as_str() {
            Some("connected") => {
                println!("{}", words::vpn(vpn).join("\n"));
                return Ok(());
            }
            Some("connecting") => println!("Connecting..."),
            Some("sign_in") => {
                let Some(url) = vpn["signInUrl"].as_str() else {
                    continue;
                };
                let done = |account: &Value| account["vpn"]["phase"] != "sign_in";
                answer_for_vpn(control, url, whose, done)?;
                watch = Watching::start(control, whose)?;
            }
            Some("reconnecting") => {}
            _ => {
                let why = text(&vpn["message"]);
                return Err(match why.is_empty() {
                    true => "The VPN is not connected.".into(),
                    false => why,
                });
            }
        }
    }
}

fn answer_for_vpn(control: &Path, url: &str, whose: Whose, done: impl Fn(&Value) -> bool) -> Done {
    if let Some(link) = come_back(control, url, whose, done)? {
        let mut client = Client::connect(control)?;
        let request = json!({"command": "return", "link": link, "computer": whose.computer});
        client.have(request)?;
    }
    Ok(())
}

fn show_vpns(client: &mut Client) -> Done {
    let status = client.status()?;
    for account in status["status"]["accounts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let vpn = &account["vpn"];
        if vpn["mine"] == true && vpn["phase"] != "off" {
            println!("{}", words::vpn(vpn).join("\n"));
        } else if vpn["mine"] == true && !text(&vpn["message"]).is_empty() {
            println!("Not connected. {}", text(&vpn["message"]));
        }
        for site in account["sites"].as_array().into_iter().flatten() {
            println!("{} has:", text(&site["name"]));
            for one in site["vpns"].as_array().into_iter().flatten() {
                let place = text(&one["place"]);
                let place = if place.is_empty() {
                    place
                } else {
                    format!(", {place}")
                };
                let off = if one["usable"] == true {
                    ""
                } else {
                    " (not running)"
                };
                println!("  {}{place}{off}", text(&one["name"]));
            }
            if offers(site, "split_vpn") {
                println!("  Split VPN: add --split to send only what the organization chose");
            }
            for one in site["resources"].as_array().into_iter().flatten() {
                println!(
                    "  Reachable through it: {} ({})",
                    text(&one["title"]),
                    text(&one["name"])
                );
            }
        }
    }
    println!("Connect with: unifi-remote vpn connect");
    Ok(())
}
