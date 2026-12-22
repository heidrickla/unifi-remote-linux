//! A small program to try the library. For tests; the real command line belongs to the service.
//!
//!     nm [--user <uid>] [--interrupt] <command>
//!       join [<network>] | wired [<interface>...] | update | leave | sign-out | clean | list
//!
//! Reads the credential from its input, as `{"kind": ..., "user": ..., "global": ...}`: it has
//! secrets, which do not belong into arguments.

use account::{Credential, Kind, Owner, Secret, SiteId};
use nm::{Interrupt, Nm, Ports, Who, choose};
use serde_json::Value;
use std::{env, io, path::Path, process::ExitCode};

type Anything<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn credential() -> Anything<Credential> {
    let all: Value = serde_json::from_reader(io::stdin().lock())?;
    let kind: Kind = serde_json::from_value(all["kind"].clone())?;
    let part = |name: &str| Secret::new(all[name].to_string());
    Ok(Credential::read(kind, &part("user"), &part("global"))?)
}

fn run() -> Anything<()> {
    let (mut owner, mut interrupt) = (Owner::Machine, Interrupt::No);
    let mut words = Vec::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--user" => owner = Owner::User(args.next().ok_or("--user needs a number")?.parse()?),
            "--interrupt" => interrupt = Interrupt::Yes,
            _ => words.push(arg),
        }
    }
    let nm = Nm::new(Path::new(nm::CERTIFICATES))?;
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["list"] => {
            println!("{}", serde_json::to_string_pretty(&nm.profiles()?)?);
            return Ok(());
        }
        ["clean"] => return Ok(nm.clean_up(&[])?),
        _ => {}
    }
    let credential = credential()?;
    let services = credential.services();
    let site = SiteId(credential.global.standard_id.clone());
    let who = Who { owner, site };
    match words.as_slice() {
        ["join"] => {
            let network = choose(&services.wifi).ok_or("the workspace has no WiFi")?;
            nm.join(&who, network, interrupt)?;
        }
        ["join", name] => {
            let mut all = services.wifi.iter();
            let network = all.find(|access| access.network.ssid == *name);
            let network = network.ok_or("the workspace has no such network")?;
            nm.join(&who, network, interrupt)?;
        }
        ["wired", names @ ..] => {
            let access = services.wired.as_ref();
            let access = access.ok_or("the workspace has no wired sign-in")?;
            let ports = match names {
                [] => Ports::All,
                names => Ports::Named(names.iter().map(|name| (*name).to_owned()).collect()),
            };
            for port in nm.wired(&who, access, &ports, interrupt)? {
                match port.state {
                    Ok(state) => println!("{}: {state:?}", port.interface),
                    Err(error) => println!("{}: {error}", port.interface),
                }
            }
        }
        ["update"] => nm.update(&who, &services)?,
        ["leave"] => nm.leave(&who, nm::Kind::Wifi)?,
        ["sign-out"] => nm.sign_out(&who)?,
        _ => return Err("commands: join, wired, update, leave, sign-out, clean, list".into()),
    }
    Ok(())
}
