//! A small program to try split VPN with the machine's account. For tests; the real one is the
//! service.
//!
//!     split --root <folder> [--mock <servers.json>] up [--unattended]
//!     split clean
//!
//! Sign in first with the account library's test program and the same folder. Prints an event as
//! JSON on each line. Reads commands: `status`, `refresh`, `renew`, `open <resource>`, `down`, or a
//! link from a browser. Ends when the split VPN does. `--mock` trusts the invented servers'
//! authority.

use account::{Accounts, Caller, Owner, Platform, machine_key};
use rustls::pki_types::CertificateDer;
use serde_json::{Value, json};
use split::{Event, Request, Split, Way};
use std::{env, fs, io, path::PathBuf, process::ExitCode, sync::Arc, thread, time::Duration};
use vpn::Phase;

type Anything<T> = Result<T, Box<dyn std::error::Error>>;

struct Tried(Option<Vec<u8>>);

impl Platform for Tried {
    fn connect(&self, host: &str, port: u16, limit: Duration) -> io::Result<std::net::TcpStream> {
        split::connect(host, port, limit)
    }

    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        self.0.iter().map(|root| root.clone().into()).collect()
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
    let (mut folder, mut root, mut words) = (PathBuf::new(), None, Vec::new());
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => folder = args.next().ok_or("--root needs a folder")?.into(),
            "--mock" => {
                let text = fs::read(args.next().ok_or("--mock needs a file")?)?;
                let servers: Value = serde_json::from_slice(&text)?;
                let text = servers["root"].as_str().ok_or("no root")?;
                let engine = &base64::engine::general_purpose::STANDARD;
                root = Some(base64::Engine::decode(engine, text)?);
            }
            _ => words.push(arg),
        }
    }
    let unattended = match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["clean"] => return Ok(split::clean_up()?),
        ["up"] => false,
        ["up", "--unattended"] => true,
        _ => return Err("commands: up [--unattended], clean".into()),
    };
    let split = Arc::new(Split::new()?);
    let accounts = Accounts::new(folder.clone(), Arc::new(Tried(root)));
    let in_use = accounts.in_use(ROOT, Owner::Machine)?;
    let (key, _) = machine_key(&folder.join("keys"), in_use)?;
    let account = accounts.unlock(ROOT, Owner::Machine, &key)?;
    let sites = account.status();
    let site = sites.first().ok_or("not signed in")?.site.clone();
    let request = Request {
        site: site.clone(),
        mtu: None,
        unattended,
    };
    split.connect(&account, Owner::Machine, request)?;

    let (asked, known) = (split.clone(), account.clone());
    thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            let done = match line.trim() {
                "status" => Ok(serde_json::to_value(asked.status()).unwrap_or_default()),
                "refresh" => known
                    .refresh(&site)
                    .map(|_| json!({"refreshed": true}))
                    .map_err(|error| error.to_string()),
                "renew" => asked
                    .renew(ROOT)
                    .map(|()| Value::Null)
                    .map_err(|e| e.to_string()),
                "down" => asked
                    .disconnect(ROOT)
                    .map(|()| Value::Null)
                    .map_err(|e| e.to_string()),
                other => match other.strip_prefix("open ") {
                    Some(name) => {
                        let status = asked.status();
                        let mut all = status.resources.iter();
                        let way = match status.phase {
                            Phase::Connected => Way::Split,
                            _ => Way::Busy,
                        };
                        let found = all.find(|resource| resource.name == name);
                        let click = found.map(|resource| resource.click(&way));
                        Ok(json!({"click": click}))
                    }
                    None => {
                        let answered = asked.answer(ROOT, other);
                        answered.map(|()| Value::Null).map_err(|e| e.to_string())
                    }
                },
            };
            match done {
                Ok(Value::Null) => {}
                Ok(value) => println!("{value}"),
                Err(error) => println!("{}", json!({"error": error})),
            }
        }
    });
    thread::spawn(move || {
        loop {
            account.run_due();
            account.take_events();
            thread::sleep(Duration::from_secs(1));
        }
    });
    loop {
        for event in split.events(Duration::from_secs(1)) {
            println!("{}", serde_json::to_string(&event)?);
            let Event::Changed { status } = event else {
                continue;
            };
            if status.phase == Phase::Off {
                // A service lives on, so what its threads still do has to be seen.
                thread::sleep(Duration::from_secs(2));
                return match status.reason {
                    Some("disconnected") => Ok(()),
                    _ => Err(status.message.into()),
                };
            }
        }
    }
}
