//! A small program to try the VPN with the machine's account. For tests; the real one is the
//! service.
//!
//!     vpn --root <folder> [--mock <servers.json>] up <vpn id> [--unattended] [--only <network>]
//!     vpn clean
//!
//! Sign in first with the account library's test program and the same folder. Prints an event as
//! JSON on each line. Reads commands: `status`, `refresh`, `renew`, `down`, or a link from a browser. Ends
//! when the VPN does. `--mock` trusts the invented servers' authority; names are looked up as usual.

use account::{Accounts, Caller, Owner, Platform, machine_key};
use rustls::pki_types::CertificateDer;
use std::{
    env, fs, io, net::TcpStream, path::PathBuf, process::ExitCode, sync::Arc, thread,
    time::Duration,
};
use vpn::{Changes, Linux, Phase, Request, Traffic, Vpn};

type Anything<T> = Result<T, Box<dyn std::error::Error>>;

struct Tried {
    linux: Arc<Linux>,
    root: Option<Vec<u8>>,
}

impl Platform for Tried {
    fn connect(&self, host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
        self.linux.connect(host, port, limit)
    }

    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        self.root.iter().map(|root| root.clone().into()).collect()
    }
}

const ROOT: Caller = Caller {
    uid: 0,
    administrator: true,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Anything<()> {
    let (mut folder, mut root) = (PathBuf::new(), None);
    let (mut unattended, mut only) = (false, Vec::new());
    let mut words = Vec::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => folder = args.next().ok_or("--root needs a folder")?.into(),
            "--mock" => {
                let text = fs::read(args.next().ok_or("--mock needs a file")?)?;
                let servers: serde_json::Value = serde_json::from_slice(&text)?;
                let text = servers["root"].as_str().ok_or("no root")?;
                let engine = &base64::engine::general_purpose::STANDARD;
                root = Some(base64::Engine::decode(engine, text)?);
            }
            "--unattended" => unattended = true,
            "--only" => only.push(args.next().ok_or("--only needs a network")?.parse()?),
            _ => words.push(arg),
        }
    }
    let vpn_id = match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["clean"] => return Ok(vpn::clean_up()?),
        ["up", id] => id.to_owned(),
        _ => return Err("commands: up <vpn id>, clean".into()),
    };
    let linux = Arc::new(Linux::new());
    let vpn = Arc::new(Vpn::new(linux.clone())?);
    let accounts = Accounts::new(folder.clone(), Arc::new(Tried { linux, root }));
    let in_use = accounts.in_use(ROOT, Owner::Machine)?;
    let (key, _) = machine_key(&folder.join("keys"), in_use)?;
    let account = accounts.unlock(ROOT, Owner::Machine, &key)?;
    let site = account
        .status()
        .first()
        .ok_or("not signed in")?
        .site
        .clone();
    let known_site = site.clone();
    let request = Request {
        site,
        vpn: vpn_id,
        traffic: (!only.is_empty()).then_some(Traffic::Only(only)),
        mtu: None,
        unattended,
    };
    vpn.connect(&account, Owner::Machine, request)?;

    let (asked, refreshed, known) = (vpn.clone(), account.clone(), account.clone());
    thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            let done = match line.trim() {
                "status" => serde_json::to_string(&asked.status())
                    .map(|status| println!("{status}"))
                    .map_err(|error| error.to_string()),
                "refresh" => known
                    .refresh(&known_site)
                    .map(|_| println!("{}", serde_json::json!({"refreshed": true})))
                    .map_err(|error| error.to_string()),
                "renew" => asked.renew(ROOT).map_err(|error| error.to_string()),
                "down" => asked.disconnect(ROOT).map_err(|error| error.to_string()),
                link => asked.answer(ROOT, link).map_err(|error| error.to_string()),
            };
            if let Err(error) = done {
                println!("{}", serde_json::json!({"error": error}));
            }
        }
    });
    // The account has a thread of its own, since a hub that does not answer must not hold up the
    // VPN.
    thread::spawn(move || {
        loop {
            refreshed.run_due();
            refreshed.take_events();
            thread::sleep(Duration::from_secs(1));
        }
    });
    let changes = Changes::new()?;
    loop {
        vpn.run_due();
        for event in vpn.take_events() {
            println!("{}", serde_json::to_string(&event)?);
        }
        let status = vpn.status();
        if status.phase == Phase::Off {
            return match status.reason {
                Some("disconnected") => Ok(()),
                _ => Err(status.message.into()),
            };
        }
        let left = vpn.next_due().unwrap_or_default();
        if changes.wait(left.min(Duration::from_secs(1))) {
            vpn.network_changed();
            thread::sleep(Duration::from_millis(20));
        }
    }
}
