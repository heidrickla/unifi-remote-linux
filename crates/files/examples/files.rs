//! A small program to try the library against the mock's servers and a real drive. For tests; the
//! real command line belongs to the service.
//!
//!     files --mock <servers.json> [--desktop] <command>
//!       list | mount <drive> | update | mounted | unmount <drive> | sign-out | clean
//!
//! It signs in anew each time, with a link that it reads from its input. Addresses that the mock
//! does not know are real ones. Without `--desktop` it mounts for the machine, as root.

use account::{Accounts, Caller, MasterKey, Owner, Platform, Start, Step};
use files::{Access, Mounts, drives};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::{
    collections::HashMap,
    env, fs, io,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

type Anything<T> = Result<T, Box<dyn std::error::Error>>;

struct Mocked {
    hosts: HashMap<String, SocketAddr>,
    root: CertificateDer<'static>,
}

impl Platform for Mocked {
    fn connect(&self, host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
        let known = self.hosts.get(&format!("{host}:{port}"));
        let address = known.ok_or(io::ErrorKind::ConnectionRefused)?;
        TcpStream::connect_timeout(address, limit)
    }

    fn gateways(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }

    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        vec![self.root.clone()]
    }
}

fn mocked(path: &str) -> Anything<Mocked> {
    let servers: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let hosts = servers["hosts"].as_object().ok_or("no hosts")?;
    let hosts = hosts.iter().map(|(name, address)| {
        let address = address.as_str().unwrap_or_default().parse()?;
        Ok((name.clone(), address))
    });
    let root = servers["root"].as_str().ok_or("no root")?;
    let root = format!("-----BEGIN CERTIFICATE-----\n{root}\n-----END CERTIFICATE-----\n");
    Ok(Mocked {
        hosts: hosts.collect::<Anything<_>>()?,
        root: CertificateDer::from_pem_slice(root.as_bytes())?,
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
    let (mut desktop, mut platform) = (false, None);
    let mut words = Vec::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--desktop" => desktop = true,
            "--mock" => platform = Some(mocked(&args.next().ok_or("--mock needs a file")?)?),
            _ => words.push(arg),
        }
    }
    let run = if desktop {
        PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("no desktop session")?)
    } else {
        PathBuf::from("/var/lib")
    };
    let run = run.join("unifi-remote-linux");
    let list = run.join("drives.json");
    let mounts = if desktop {
        Mounts::for_desktop(&list)
    } else {
        let access = Access {
            uid: 0,
            gid: 0,
            mode: 0o700,
        };
        Mounts::for_machine(Path::new("/mnt/unifi"), &list, access)
    };
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["mounted"] => {
            println!("{}", serde_json::to_string_pretty(&mounts.mounted()?)?);
            return Ok(());
        }
        ["clean"] => return Ok(mounts.clean_up(&[])?),
        _ => {}
    }

    let folder = run.join(format!("try-{}", std::process::id()));
    let done = with_account(
        &folder,
        platform.ok_or("--mock is missing")?,
        &mounts,
        &words,
    );
    // The key is gone with this process, so its files are of no use to anyone.
    fs::remove_dir_all(&folder)?;
    done
}

fn with_account(folder: &Path, mock: Mocked, mounts: &Mounts, words: &[&str]) -> Anything<()> {
    let uid = nix::unistd::geteuid().as_raw();
    let caller = Caller {
        uid,
        administrator: false,
    };
    let accounts = Accounts::new(folder.into(), Arc::new(mock));
    let account = accounts.unlock(caller, Owner::User(uid), &MasterKey::generate()?)?;
    let mut link = String::new();
    io::stdin().read_line(&mut link)?;
    let Step::Done { site } = account.sign_in(Start::Link(link.trim()))? else {
        return Err("this link needs more than itself".into());
    };
    let credential = account.credential(&site)?;
    let all = drives(&credential);
    let check = |address, console: &str| {
        let checked = account.check_console(&site, address, console, false);
        checked.map(drop)
    };
    match words {
        ["list"] => println!("{}", serde_json::to_string_pretty(&all)?),
        ["mount", name] => {
            let drive = all.iter().find(|drive| drive.id == *name);
            let drive = drive.ok_or("the workspace has no such drive")?;
            println!("{}", mounts.mount(&site, drive, &check)?.target);
        }
        ["update"] => {
            for (drive, error) in mounts.update(&site, &all, &check) {
                println!("{drive}: {error}");
            }
        }
        ["unmount", name] => mounts.unmount(&site, name)?,
        ["sign-out"] => mounts.sign_out(&site)?,
        _ => return Err("commands: list, mount, update, mounted, unmount, sign-out, clean".into()),
    }
    Ok(())
}
