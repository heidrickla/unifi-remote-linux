//! A small program to try the account library: login, logout, status, refresh. For tests; the real
//! command line belongs to the service.
//!
//!     account [--machine] [--root <folder>] [--mock <servers.json>] <command>
//!       login <organization name>     or a link, read from the input when the argument is `-`
//!       logout <site> | refresh <site> | status
//!
//! Codes, passwords and return links are read from the input, never from arguments.

use account::{
    Account, Accounts, Answer, Caller, Error, Owner, Platform, Secret, SiteId, Start, Step,
    desktop_key, machine_key,
};
use rustls::pki_types::CertificateDer;
use std::{
    collections::HashMap,
    env, fs, io,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

/// Goes to the mock's addresses and nowhere else.
struct Mocked {
    hosts: HashMap<String, SocketAddr>,
    root: Vec<u8>,
}

impl Platform for Mocked {
    fn connect(&self, host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
        let address = self.hosts.get(&format!("{host}:{port}"));
        let address = address.ok_or(io::ErrorKind::ConnectionRefused)?;
        TcpStream::connect_timeout(address, limit)
    }

    fn gateways(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }

    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        vec![self.root.clone().into()]
    }
}

type Anything<T> = Result<T, Box<dyn std::error::Error>>;

fn mocked(path: &str) -> Anything<Mocked> {
    let servers: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let hosts = servers["hosts"].as_object().ok_or("no hosts")?;
    let root = servers["root"].as_str().ok_or("no root")?;
    Ok(Mocked {
        hosts: hosts
            .iter()
            .map(|(name, address)| {
                let address = address.as_str().unwrap_or_default().parse()?;
                Ok((name.clone(), address))
            })
            .collect::<Anything<_>>()?,
        root: base64::Engine::decode(&base64::engine::general_purpose::STANDARD, root)?,
    })
}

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
    let mut machine = false;
    let mut root = None;
    let mut platform: Arc<dyn Platform> = Arc::new(account::Machine);
    let mut words = Vec::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--machine" => machine = true,
            "--root" => root = args.next().map(PathBuf::from),
            "--mock" => platform = Arc::new(mocked(&args.next().ok_or("--mock needs a file")?)?),
            _ => words.push(arg),
        }
    }
    let uid = nix::unistd::geteuid().as_raw();
    let owner = if machine {
        Owner::Machine
    } else {
        Owner::User(uid)
    };
    let caller = Caller {
        uid,
        administrator: uid == 0,
    };
    let root = match root {
        Some(root) => root,
        None => PathBuf::from(env::var_os("HOME").ok_or("no home folder")?)
            .join(".local/share/unifi-remote-linux/accounts"),
    };
    let accounts = Accounts::new(root.clone(), platform);
    let in_use = accounts.in_use(caller, owner)?;
    let key = if machine {
        let (key, kept) = machine_key(&root.join("keys"), in_use)?;
        eprintln!("key: {kept:?}");
        key
    } else {
        desktop_key(in_use)?
    };
    let account = accounts.unlock(caller, owner, &key)?;
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["login", "-"] => {
            let link = ask("Link")?;
            login(&account, Start::Link(link.expose()))
        }
        ["login", name] => login(&account, Start::Organization(name)),
        ["logout", site] => {
            println!("{:?}", account.sign_out(&SiteId((*site).into()))?);
            Ok(())
        }
        ["refresh", site] => {
            println!("{:?}", account.refresh(&SiteId((*site).into()))?);
            Ok(())
        }
        ["status"] => {
            println!("{}", serde_json::to_string_pretty(&account.status())?);
            Ok(())
        }
        _ => Err("commands: login <name or ->, logout <site>, refresh <site>, status".into()),
    }
}

fn login(account: &Account, start: Start) -> Anything<()> {
    let mut step = account.sign_in(start);
    loop {
        let answered = match step? {
            Step::Done { site } => {
                println!("signed in to {site}");
                return Ok(());
            }
            Step::Code => {
                let code = ask("Four digit code")?;
                account.answer(Answer::Code(&code))
            }
            Step::Password { organization } => {
                eprintln!("Sign in to {organization}");
                let username = ask("User name")?;
                let password = ask("Password")?;
                account.answer(Answer::Password {
                    username: username.expose(),
                    password: &password,
                })
            }
            Step::Browser { url, .. } => {
                eprintln!("Open this address in a browser: {url}");
                let link = ask("Paste the link it comes back with")?;
                account.answer(Answer::ReturnLink(&link))
            }
        };
        step = answered;
    }
}

fn ask(what: &str) -> Anything<Secret> {
    eprint!("{what}: ");
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err(Box::new(Error::Cancelled));
    }
    Ok(Secret::new(line.trim_end_matches(['\r', '\n'])))
}
