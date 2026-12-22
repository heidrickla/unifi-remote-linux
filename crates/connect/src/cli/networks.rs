//! The commands for WiFi and wired networks.

use super::{
    Done, WifiTask, WiredTask,
    client::{Client, each_site},
};
use crate::{
    ask::yes,
    words::{CUTS, CUTS_WIRED, names, text},
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::Path,
};

pub(super) fn wifi(control: &Path, what: Option<WifiTask>) -> Done {
    let mut client = Client::connect(control)?;
    match what {
        None => show_wifi(&mut client),
        Some(WifiTask::Join {
            name,
            interrupt,
            at,
        }) => {
            let site = client.site(at.site.as_deref(), at.whose)?;
            let request = |interrupt| {
                json!({"command": "wifiJoin", "site": site["site"], "name": name,
                    "interrupt": interrupt, "computer": at.whose.computer})
            };
            let joined = match client.try_to(request(interrupt)) {
                Err(refused) if refused.is("inUse") => {
                    let words = String::from(refused);
                    if !may_cut(&words)? {
                        println!("Nothing was changed.");
                        return Ok(());
                    }
                    client.have(request(true))?
                }
                other => other?,
            };
            println!("Connected to {}.", text(&joined["joined"]));
            Ok(())
        }
        Some(WifiTask::Leave { at }) => {
            let site = client.site(at.site.as_deref(), at.whose)?;
            client.have(json!({"command": "wifiLeave", "site": site["site"],
                "computer": at.whose.computer}))?;
            println!(
                "This computer no longer joins the WiFi of {}.",
                text(&site["name"])
            );
            Ok(())
        }
    }
}

/// Only a person can say that a connection may go.
fn may_cut(words: &str) -> Result<bool, String> {
    if !io::stdin().is_terminal() {
        return Err(format!("{words} To do it anyway, add --interrupt."));
    }
    println!("{words}");
    println!("{CUTS}");
    yes("Go on?", false)
}

pub(super) fn wired(control: &Path, what: Option<WiredTask>) -> Done {
    let mut client = Client::connect(control)?;
    let (at, interrupt) = match what {
        None => return show_wired(&mut client),
        Some(WiredTask::Off { at }) => {
            let site = client.site(at.site.as_deref(), at.whose)?;
            client.have(json!({"command": "wiredOff", "site": site["site"],
                "computer": at.whose.computer}))?;
            println!("Wired sign-in is off.");
            return Ok(());
        }
        Some(WiredTask::On { interrupt, at }) => (at, interrupt),
    };
    let site = client.site(at.site.as_deref(), at.whose)?;
    let mut turn_on = |interrupt| {
        let request = json!({"command": "wiredOn", "site": site["site"],
            "interrupt": interrupt, "computer": at.whose.computer});
        client.have(request).map(|answer| answer["ports"].clone())
    };
    let mut ports = turn_on(interrupt)?;
    let used = names(&ports, |port| port["inUse"] == true);
    if !interrupt && !used.is_empty() && io::stdin().is_terminal() {
        println!(
            "Wired sign-in is on. {used} is in use and signs in when it is connected the next time."
        );
        if may_cut(CUTS_WIRED)? {
            ports = turn_on(true)?;
        }
    }
    for port in ports.as_array().into_iter().flatten() {
        let name = text(&port["name"]);
        match port["problem"].as_str() {
            Some(problem) => println!("{name}: {problem}"),
            None if port["signedIn"] == true => println!("{name} is signed in."),
            None => println!("{name} signs in when it is connected the next time."),
        }
    }
    Ok(())
}

fn show_wifi(client: &mut Client) -> Done {
    each_site(client, |site| {
        let all = site["wifi"].as_array().into_iter().flatten();
        for one in all.clone() {
            let state = match (&one["connected"], &one["chosen"]) {
                (Value::Bool(true), _) => ": connected",
                (_, Value::Bool(true)) => ": joined when it is in range",
                _ => "",
            };
            println!("  {}{state}", text(&one["name"]));
        }
        if all.count() == 0 {
            println!("  No WiFi network is offered.");
        }
    })?;
    println!("Join one with: unifi-remote wifi join");
    Ok(())
}

fn show_wired(client: &mut Client) -> Done {
    each_site(client, |site| {
        let wired = &site["wired"];
        let (signed_in, waiting) = (
            names(&wired["ports"], |port| port["signedIn"] == true),
            names(&wired["ports"], |port| port["signedIn"] != true),
        );
        match (&wired["offered"], &wired["chosen"]) {
            (_, Value::Bool(true)) => println!("  Wired sign-in is on."),
            (Value::Bool(true), _) => {
                println!("  Wired sign-in is off. Turn it on with: unifi-remote wired on");
            }
            _ => println!("  Wired sign-in is not offered."),
        }
        if !signed_in.is_empty() {
            println!("  Signed in: {signed_in}");
        }
        if !waiting.is_empty() {
            println!("  Not signed in now: {waiting}");
        }
    })
}
