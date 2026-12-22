//! The service of a signed-in workspace, beside the one for Remote Desktop and apart from it: it
//! keeps the sign-ins and everything that is connected with them. docs/control.md describes its
//! control socket, docs/design.md why it is a process of its own.

pub mod ask;
pub mod caller;
mod certificates;
mod choices;
pub mod cli;
mod core;
mod drives;
#[cfg(test)]
mod flows;
mod hands;
mod links;
mod mounter;
mod network;
mod networks;
mod refusals;
mod server;
pub mod session;
pub mod sharing;
mod signal;
mod status;
mod tunnels;
mod wire;
pub mod words;

pub use certificates::MakePeer;
pub use session::ShowScreen;
pub use wire::{Lines, write as write_line};

use crate::{core::Core, network::Network};
use nix::unistd::Uid;
use std::{
    io,
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    sync::Arc,
    thread::sleep,
    time::Duration,
};

pub const CONTROL: &str = "/run/unifi-remote-linux/control";
const FOLDER: &str = "/var/lib/unifi-remote-linux";
/// In it, a file for each user who is signed in, by their number. Their desktop looks for it.
const SESSIONS: &str = "sessions";

#[derive(clap::Args)]
pub struct Options {
    #[arg(long, default_value = FOLDER)]
    state_dir: PathBuf,
    /// Talk to these invented servers and no others, for tests
    #[arg(long, hide = true)]
    servers: Option<PathBuf>,
}

/// Runs until there is nothing left to do.
pub fn serve(options: &Options, control: &Path, peer: MakePeer) -> io::Result<()> {
    // A part that fails must not leave the others running half: systemd starts all of it again.
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        usual(panic);
        std::process::abort();
    }));
    let network = Network::new(options.servers.as_deref())?;
    let core = Arc::new(Core::new(&options.state_dir, network, peer)?);
    let listener = server::listen(control)?;
    core.tunnels.start(&core);
    core.networks.start(&core);
    let served = core.clone();
    core::spawn("drives", move || {
        served.drives.start(&served);
        served.drives.keep(&served);
    })?;
    let served = core.clone();
    core::spawn("reports", move || served.certificates.keep(&served))?;
    let served = core.clone();
    core::spawn("adapters", move || served.networks.keep(&served))?;
    core.start();
    let served = core.clone();
    core::spawn("control", move || server::run(&served, &listener))?;
    ready();
    log::info!("the service for sign-ins is running");
    while core.look_around() {
        sleep(Duration::from_secs(5));
    }
    log::info!("nobody is signed in; the service ends");
    let _ = std::fs::remove_file(control);
    Ok(())
}

/// Tells systemd that the socket is there, so that whatever waits for this service can go on.
fn ready() {
    let Some(name) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let told = UnixDatagram::unbound().and_then(|socket| socket.send_to(b"READY=1", name));
    if let Err(error) = told {
        log::warn!("telling systemd that the service is ready: {error}");
    }
}

/// After the service ended, however it did. With `removal` nothing of ours stays connected or
/// trusted; what is only in our own folders goes with them.
fn clean_up(removal: bool) -> Result<(), String> {
    if !Uid::effective().is_root() {
        return Err("Only root can do this.".into());
    }
    let mut problems = Vec::new();
    let mut note = |problem: Option<String>| problems.extend(problem);
    note(tunnels::clean_up().err().map(|error| error.to_string()));
    if removal {
        note(mounter::remove_all().err().map(|error| error.to_string()));
        note(
            certificates::remove_all()
                .err()
                .map(|error| error.to_string()),
        );
        note(networks::remove_all().err().map(|error| error.to_string()));
    }
    match problems.is_empty() {
        true => Ok(()),
        false => Err(problems.join(" ")),
    }
}
