//! The invented servers as a program: `mock-console <folder>`. Writes `servers.json` there, which
//! the account test program takes with `--mock`, and runs until its input is closed.

use mock_console::{Clock, Kind, Mock, NAS, codes, names, seal};
use serde_json::{Map, Value, json};
use std::{
    env, fs, io,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

fn main() -> ExitCode {
    let Some(folder) = env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: mock-console <folder>");
        return ExitCode::FAILURE;
    };
    let mock = Mock::with_clock(Clock::real());
    let links = mock.world(|world| {
        json!({
            "organization": world.organization_link(true),
            "console": world.console_link(|_| {}),
            "return": (0..4).map(|_| world.return_link()).collect::<Vec<_>>(),
        })
    });
    let password = mock.world(|world| world.organization.passwords[names::PERSON].clone());
    let mut servers = json!({
        "root": seal::base64(&mock.root()),
        "links": links,
        "organization": names::ORGANIZATION,
        "username": names::PERSON,
        "password": password,
    });
    let mut write = |mock: &Mock| {
        let named = |(name, address): (String, SocketAddr)| (name, address.to_string().into());
        let hosts: Map<String, Value> = mock.directory().into_iter().map(named).collect();
        servers["hosts"] = hosts.into();
        fs::write(folder.join("servers.json"), servers.to_string())
    };
    if let Err(error) = write(&mock) {
        eprintln!("cannot write servers.json: {error}");
        return ExitCode::FAILURE;
    }
    println!("running");
    // Commands, so that a script can change what the servers do.
    for line in io::stdin().lines().map_while(Result::ok) {
        if let Some(change) = line.strip_prefix("vpn ") {
            change_vpn(&mock, change);
            continue;
        }
        if let Some(change) = line.strip_prefix("places ") {
            let change = serde_json::from_str(change).unwrap_or_default();
            mock.world(|world| world.change_places(Kind::Organization, &change));
            println!("changed");
            continue;
        }
        if let Some(change) = line.strip_prefix("drive ") {
            offer_drive(&mock, change);
            println!(
                "{}",
                if write(&mock).is_ok() {
                    "changed"
                } else {
                    "failed"
                }
            );
            continue;
        }
        if let Some(path) = line.strip_prefix("seen ") {
            let bodies: Vec<_> = mock
                .seen(path)
                .iter()
                .map(|request| request.json())
                .collect();
            println!("{}", json!(bodies));
            continue;
        }
        if let Some(what) = line.strip_prefix("viewer ") {
            view(&mock, what);
            continue;
        }
        let protocol = match line.trim() {
            "link" => {
                println!("{}", mock.world(|world| world.organization_link(true)));
                continue;
            }
            "secrets" => {
                println!("{}", json!(mock.world(|world| world.secrets())));
                continue;
            }
            "vpn-link" => {
                println!("{}", mock.world(|world| world.vpn_link()));
                continue;
            }
            "expire" => {
                mock.world(|world| {
                    for issued in world.issued.values_mut() {
                        issued.ended = Some(codes::USELESS[0].into());
                    }
                });
                println!("expired");
                continue;
            }
            "password" => "delegated",
            "browser" => "saml",
            _ => continue,
        };
        mock.world(|world| world.organization.protocols = vec![protocol]);
        println!("{line}");
    }
    ExitCode::SUCCESS
}

/// `{"peer": "p1", "request": "r1", "message": {..}}` sends a message as somebody who asks for a
/// screen. With `"first": true` what comes back is written too, as lines with the same names.
fn view(mock: &Mock, what: &str) {
    let what: Value = serde_json::from_str(what).unwrap_or_default();
    let name = |name: &str| what[name].as_str().unwrap_or_default().to_owned();
    let (peer, request) = (name("peer"), name("request"));
    let viewer = mock.viewer(&peer, &request);
    if what["first"] == true {
        let mut heard = mock.viewer(&peer, &request);
        std::thread::spawn(move || {
            loop {
                if let Some(message) = heard.next(Duration::from_secs(3600)) {
                    println!(
                        "{}",
                        json!({"peer": peer, "request": request, "message": message})
                    );
                }
            }
        });
    }
    viewer.send(&what["message"]);
    println!("changed");
}

/// `{"kind": "console", "server": {..}, "client": {..}, "mfa": true, "seconds": 90,
/// "preshared_key": ".."}`, each of them optional. Answers `changed`.
fn change_vpn(mock: &Mock, change: &str) {
    let change: Value = serde_json::from_str(change).unwrap_or_default();
    let kind = match change["kind"].as_str() {
        Some("console") => Kind::Console,
        _ => Kind::Organization,
    };
    mock.world(|world| {
        world.change_vpn(kind, &change);
        if let Some(seconds) = change["seconds"].as_i64() {
            world.vpn.seconds = seconds;
        }
        if let Some(key) = change["preshared_key"].as_str() {
            world.vpn.preshared = Some(key.into());
        }
    });
    println!("changed");
}

/// `{"address": "10.73.0.20", "password": ".."}`: a UniFi drive there, which `servers.json` names
/// from then on. The organization's own console answers at its address as well.
fn offer_drive(mock: &Mock, change: &str) {
    let change: Value = serde_json::from_str(change).unwrap_or_default();
    let address = change["address"].as_str().and_then(|one| one.parse().ok());
    let address = address.unwrap_or(Ipv4Addr::LOCALHOST);
    mock.set_consoles(vec![names::CONSOLE, address]);
    mock.world(|world| {
        world.set_console_at(address, NAS);
        world.set_console_at(names::CONSOLE, "std-org-0001");
        world.change(|world| {
            world.offer_drive(&[address], 445, &["Shared Docs"]);
            let user = world.user.get_mut("organization").expect("a credential");
            let smb = &mut user["services"]["drive"]["list"][0]["smb"];
            smb["password"] = change["password"].clone();
        });
    });
}
