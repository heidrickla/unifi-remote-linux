//! Signing in and out, and showing the sign-ins.

use super::{
    Done, Whose,
    client::{Answer, Client, Watching},
};
use crate::{
    ask::{line, secret},
    session,
    words::{self, text},
};
use nix::{
    poll::{PollFd, PollFlags, PollTimeout, poll},
    unistd::Uid,
};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, IsTerminal},
    os::fd::AsFd,
    path::Path,
};

pub(super) fn login(control: &Path, organization: Option<String>, whose: Whose) -> Done {
    if organization.as_ref().is_some_and(|name| name.contains(':')) {
        return Err("Do not give a link here, where other users could see it. Run \"unifi-remote login\" and paste it.".into());
    }
    let mut client = Client::start(control)?;
    let given = match organization {
        Some(name) => name,
        None if io::stdin().is_terminal() => {
            println!("Paste the link from your invitation, or type your organization's name.");
            line("Link or name: ")?
        }
        None => line("")?,
    };
    let start = match given.contains(':') {
        true => json!({"command": "login", "link": given, "computer": whose.computer}),
        false => json!({"command": "login", "organization": given, "computer": whose.computer}),
    };
    let first = client.have(start)?;
    go_through(control, &mut client, first, whose)
}

/// Asks what each step needs, until the sign-in is done.
fn go_through(control: &Path, client: &mut Client, first: Answer, whose: Whose) -> Done {
    let mut next = first["next"].clone();
    loop {
        let answer = match next["step"].as_str() {
            Some("code") => {
                let code = question(&format!("{}: ", words::DIGITS))?;
                json!({"command": "answer", "code": code, "computer": whose.computer})
            }
            Some("password") => {
                println!("Sign in to {}.", text(&next["organization"]));
                let username = question("User name: ")?;
                let password = secret("Password: ")?;
                json!({"command": "answer", "username": username, "password": password,
                    "computer": whose.computer})
            }
            Some("browser") => {
                let url = text(&next["url"]);
                let done = |account: &Value| account["waiting"].is_null();
                match come_back(control, &url, whose, done)? {
                    Some(link) => {
                        json!({"command": "return", "link": link, "computer": whose.computer})
                    }
                    None => return signed_in(client, None, whose),
                }
            }
            Some("done") => return signed_in(client, next["site"].as_str(), whose),
            _ => return Err("The service asked for something this program does not know.".into()),
        };
        match client.try_to(answer) {
            Ok(answer) => next = answer["next"].clone(),
            // The same step still waits.
            Err(refused) if io::stdin().is_terminal() && !refused.is("noSignInWaiting") => {
                println!("{}", String::from(refused));
            }
            Err(refused) => return Err(refused.into()),
        }
    }
}

fn question(prompt: &str) -> Result<String, String> {
    line(if io::stdin().is_terminal() {
        prompt
    } else {
        ""
    })
}

fn has_desktop() -> bool {
    let there = |name| env::var_os(name).is_some_and(|value| !value.is_empty());
    !Uid::effective().is_root() && (there("WAYLAND_DISPLAY") || there("DISPLAY"))
}

/// Shows a page to sign in on and waits until that is done: either its link is pasted here, or this
/// computer opened it and `done` says that the service has it already, which gives `None`.
pub(super) fn come_back(
    control: &Path,
    url: &str,
    whose: Whose,
    done: impl Fn(&Value) -> bool,
) -> Result<Option<String>, String> {
    println!("Sign in with a browser, on this computer or another:");
    println!();
    println!("    {url}");
    println!();
    if has_desktop() && session::browse(url).is_ok() {
        println!("It was opened for you. At the end it asks to open this app: say yes.");
    }
    println!("Or copy the link that it ends with, and paste it here.");
    let mut watch = Watching::start(control, whose)?;
    let stdin = io::stdin();
    loop {
        let mut ends = [
            PollFd::new(stdin.as_fd(), PollFlags::POLLIN),
            PollFd::new(watch.client.lines.stream().as_fd(), PollFlags::POLLIN),
        ];
        poll(&mut ends, PollTimeout::NONE).map_err(|error| error.to_string())?;
        let ready = ends.map(|end| end.any().unwrap_or(true));
        if ready[1] && done(&watch.next()?) {
            return Ok(None);
        }
        if ready[0] {
            return line("").map(Some);
        }
    }
}

fn signed_in(client: &mut Client, site: Option<&str>, whose: Whose) -> Done {
    let sites = client.sites(whose)?;
    let current = |one: &&Value| match site {
        Some(site) => one["site"] == site,
        None => one["current"] == true,
    };
    let site = sites
        .iter()
        .find(current)
        .ok_or("The sign-in did not finish.")?;
    println!(
        "Signed in to {} as {}.",
        text(&site["name"]),
        text(&site["person"])
    );
    if !whose.is_computer() && has_desktop() {
        session::start();
    }
    println!("{}", offers(site));
    Ok(())
}

pub(super) fn logout(client: &mut Client, site: Option<String>, whose: Whose) -> Done {
    let site = client.site(site.as_deref(), whose)?;
    let name = text(&site["name"]);
    let done = client.have(json!({"command": "logout", "site": site["site"],
        "computer": whose.computer}))?;
    println!("{}", words::signed_out(&name, &done["signedOut"]));
    Ok(())
}

pub(super) fn account(control: &Path, json: bool) -> Done {
    let mut client = Client::connect(control)?;
    let status = client.status()?;
    if json {
        println!("{}", status["status"]);
        return Ok(());
    }
    let accounts = status["status"]["accounts"].as_array();
    let mut nobody = true;
    for account in accounts.into_iter().flatten() {
        let computer = account["computer"] == true;
        if account["locked"] == true {
            nobody = false;
            println!(
                "Your sign-ins are locked. They open when you sign in to the desktop, or with your next command here."
            );
        }
        for site in account["sites"].as_array().into_iter().flatten() {
            nobody = false;
            println!("{}", describe(site, computer));
        }
        for notice in account["notices"].as_array().into_iter().flatten() {
            println!("Note: {}{}", text(&notice["message"]), remedy(notice));
        }
    }
    if let Some(problem) = status["status"]["managed"]["problem"].as_str() {
        println!("Nobody can sign in: {problem}");
    }
    if nobody {
        println!("Nobody is signed in. Sign in with: unifi-remote login");
    }
    Ok(())
}

/// The command for what a notice asks for.
fn remedy(notice: &Value) -> String {
    let command = match notice["kind"].as_str() {
        Some("ended" | "expired" | "expiresSoon") => "login",
        Some("sessionEndsSoon") => "vpn renew",
        Some("certificateOffered") => "certificate",
        Some("certificateChanged") => &format!("trust-console {}", text(&notice["address"])),
        _ => return String::new(),
    };
    format!(" Run: unifi-remote {command}")
}

fn describe(site: &Value, computer: bool) -> String {
    let who = if computer { ", for this computer" } else { "" };
    let mut lines = vec![format!(
        "{}: signed in as {}{who}.",
        text(&site["name"]),
        text(&site["person"])
    )];
    if !site["ended"].is_null() {
        lines[0] = format!(
            "{}: your sign-in has ended. Sign in again with: unifi-remote login",
            text(&site["name"])
        );
        return lines.remove(0);
    }
    if let Some(trouble) = site["trouble"].as_str() {
        lines.push(format!("  {trouble}"));
    }
    lines.push(format!("  {}", offers(site)));
    lines.join("\n")
}

/// What a site offers and the command for it.
fn offers(site: &Value) -> String {
    let services = site["services"].as_array();
    let known = |name: &Value| {
        Some(match name.as_str()? {
            "vpn" => "VPN (unifi-remote vpn)",
            "split_vpn" => "split VPN (unifi-remote vpn connect --split)",
            "wifi" => "WiFi (unifi-remote wifi)",
            "wired" => "wired sign-in (unifi-remote wired)",
            "files" => "drives (unifi-remote drives)",
            "inspection" => "a certificate (unifi-remote certificate)",
            _ => return None,
        })
    };
    let offered: Vec<_> = services.into_iter().flatten().filter_map(known).collect();
    if offered.is_empty() {
        return "It offers nothing to this account at the moment.".into();
    }
    format!("It offers: {}.", offered.join(", "))
}
