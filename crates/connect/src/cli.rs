//! The commands a person types for everything that comes with a sign-in.

mod certificates;
pub mod client;
mod drives;
mod networks;
mod sharing;
mod sign_in;
mod vpn;

use crate::{CONTROL, MakePeer, Options, session, session::ShowScreen};
use clap::Subcommand;
use client::Client;
use nix::unistd::Uid;
use serde_json::json;
use std::{net::Ipv4Addr, path::PathBuf};

#[derive(clap::Args)]
pub struct Place {
    /// Where the service for sign-ins listens
    #[arg(long, global = true, hide = true, default_value = CONTROL)]
    connect_control: PathBuf,
}

#[derive(Subcommand)]
pub enum Task {
    /// Sign in to a UniFi site, for VPN, WiFi, wired sign-in and drives. Sign in to as many as you like
    Login {
        /// The organization's name. Without it you are asked, and can paste an invitation link
        organization: Option<String>,
        #[command(flatten)]
        whose: Whose,
    },
    /// Sign out of a site and remove everything that came from it
    Logout {
        /// The site's name; not needed when there is one
        site: Option<String>,
        #[command(flatten)]
        whose: Whose,
    },
    /// Show the sites you are signed in to and what they offer
    Account {
        /// One JSON object, for programs
        #[arg(long)]
        json: bool,
    },
    /// Connect this computer to a site's network, and show whether it is
    Vpn {
        #[command(subcommand)]
        what: Option<VpnTask>,
    },
    /// Join a site's WiFi with your sign-in, and show what there is
    Wifi {
        #[command(subcommand)]
        what: Option<WifiTask>,
    },
    /// Sign in on wired networks that ask for it, and show where this computer does
    Wired {
        #[command(subcommand)]
        what: Option<WiredTask>,
    },
    /// Connect your UniFi drives, and show which there are
    Drives {
        #[command(subcommand)]
        what: Option<DriveTask>,
    },
    /// Let your sites ask to see your screen. You answer each one, and can stop it at any time
    Sharing {
        #[command(subcommand)]
        what: Option<SharingTask>,
    },
    /// Show the certificate with which a site inspects encrypted traffic, install or remove it
    Certificate {
        #[command(subcommand)]
        what: Option<CertificateTask>,
    },
    /// Trust the new certificate of a console that was replaced or reset
    TrustConsole {
        address: Ipv4Addr,
        #[command(flatten)]
        whose: Whose,
    },
    /// Run the service for sign-ins. systemd does this
    #[command(hide = true)]
    Connect(Options),
    /// Remove what a killed service left. systemd does this
    #[command(hide = true)]
    CleanUp {
        /// Also what stays while the service rests, because the package is being removed
        #[arg(long)]
        removal: bool,
    },
    /// Connect the computer's own drives for the service. systemd does this
    #[command(hide = true)]
    MountDrives,
    /// Run what a signed-in desktop needs. systemd does this
    #[command(hide = true)]
    Session,
}

#[derive(Subcommand)]
pub enum VpnTask {
    /// Connect. It stays connected, also after a restart, until you disconnect
    Connect {
        /// The VPN's name; not needed when the site has one
        vpn: Option<String>,
        /// Send only what the organization chose through the VPN, to several places at once
        #[arg(long, conflicts_with_all = ["vpn", "everything", "only_site"])]
        split: bool,
        /// Send all traffic through the VPN, where the site leaves the choice
        #[arg(long, conflicts_with = "only_site")]
        everything: bool,
        /// Send only what is for the site's networks, where the site leaves the choice
        #[arg(long)]
        only_site: bool,
        #[command(flatten)]
        at: At,
    },
    Disconnect,
    /// Sign in for another session before this one ends
    Renew {
        #[command(flatten)]
        whose: Whose,
    },
}

#[derive(Subcommand)]
pub enum WifiTask {
    /// Join a network. This computer joins it again by itself until you leave it
    Join {
        /// The network's name; without it the best one is taken
        name: Option<String>,
        /// Cut a connection that is in use without asking. Remote sessions over it drop
        #[arg(long)]
        interrupt: bool,
        #[command(flatten)]
        at: At,
    },
    /// Leave the site's networks and forget them
    Leave {
        #[command(flatten)]
        at: At,
    },
}

#[derive(Subcommand)]
pub enum WiredTask {
    /// Sign in on every wired port, now and whenever a cable is connected
    On {
        /// Cut connections that are in use without asking. Remote sessions over them drop
        #[arg(long)]
        interrupt: bool,
        #[command(flatten)]
        at: At,
    },
    Off {
        #[command(flatten)]
        at: At,
    },
}

#[derive(Subcommand)]
pub enum DriveTask {
    /// Connect a drive. It is connected again after a restart, until you disconnect it
    Mount {
        /// The drive's name; not needed when the site has one
        drive: Option<String>,
        /// For the computer's own drives: the user who may use the files, instead of root alone
        #[arg(long)]
        for_user: Option<String>,
        /// For the computer's own drives: the group that may use the files
        #[arg(long, conflicts_with = "for_user")]
        for_group: Option<String>,
        #[command(flatten)]
        at: At,
    },
    /// Disconnect a drive
    Unmount {
        /// The drive's name; not needed when one is connected
        drive: Option<String>,
        #[command(flatten)]
        at: At,
    },
}

#[derive(Subcommand)]
pub enum SharingTask {
    /// Let sites ask. Nobody sees your screen without a question on it
    On,
    Off,
    /// Choose what happens when nobody answers the question for 30 seconds
    Silence {
        means: SilenceMeans,
    },
    /// Stop showing your screen now, or refuse the question that is open
    Stop,
    /// Take the mouse and the keyboard back. The viewer goes on watching
    TakeBack,
}

#[derive(clap::ValueEnum, Clone, Copy)]
pub enum SilenceMeans {
    /// The viewer gets in
    Allow,
    /// The viewer is refused
    Refuse,
}

#[derive(Subcommand)]
pub enum CertificateTask {
    /// Look at it and decide. An administrator has to confirm it
    Install {
        #[command(flatten)]
        at: At,
    },
    Remove {
        #[command(flatten)]
        at: At,
    },
}

/// Which sign-in a command is about.
#[derive(clap::Args)]
pub struct At {
    /// The site's name; not needed when you are signed in to one
    #[arg(long)]
    site: Option<String>,
    #[command(flatten)]
    whose: Whose,
}

#[derive(clap::Args, Clone, Copy)]
pub struct Whose {
    /// For the computer itself: works before anyone signs in, and on a server. Root always means this
    #[arg(long)]
    computer: bool,
}

impl Task {
    /// One that systemd runs, whose words go to the journal.
    pub fn is_service(&self) -> bool {
        matches!(
            self,
            Self::Connect(_) | Self::CleanUp { .. } | Self::MountDrives | Self::Session
        )
    }
}

type Done = Result<(), String>;

/// `peer` and `screen` need more than this crate has, so the program brings them.
pub fn perform(task: Task, place: &Place, peer: MakePeer, screen: ShowScreen) -> Done {
    let control = &place.connect_control;
    match task {
        Task::Connect(options) => crate::serve(&options, control, peer).map_err(|e| e.to_string()),
        Task::CleanUp { removal } => crate::clean_up(removal),
        Task::Session => session::run(control, screen),
        Task::Login {
            organization,
            whose,
        } => sign_in::login(control, organization, whose),
        Task::Logout { site, whose } => {
            sign_in::logout(&mut Client::connect(control)?, site, whose)
        }
        Task::Account { json } => sign_in::account(control, json),
        Task::Vpn { what } => vpn::vpn(control, what),
        Task::Wifi { what } => networks::wifi(control, what),
        Task::Wired { what } => networks::wired(control, what),
        Task::Drives { what } => drives::drives(control, what),
        Task::Sharing { what } => sharing::sharing(control, what),
        Task::MountDrives => crate::mounter::run(control),
        Task::Certificate { what } => certificates::certificate(control, what),
        Task::TrustConsole { address, whose } => {
            let mut client = Client::connect(control)?;
            client.have(json!({"command": "trustConsole", "address": address,
                "computer": whose.computer}))?;
            println!("The console at {address} is trusted again.");
            Ok(())
        }
    }
}

impl Whose {
    fn is_computer(self) -> bool {
        self.computer || Uid::effective().is_root()
    }
}
