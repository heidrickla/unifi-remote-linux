//! Why the VPN is not connected, or not allowed to, in words a person can act on.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The person's own wish.
    Disconnected,
    /// This person has no such VPN here.
    NotOffered,
    Paused,
    Deleted,
    /// The server has no address left to give.
    AddressesUsedUp,
    NotRunning,
    /// The configuration cannot be used; what is wrong with it.
    Broken(&'static str),
    /// It needs a sign-in each time, and nobody is there.
    MfaUnattended,
    SignInToConnect,
    SignInTimedOut,
    NoSignInWaiting,
    NotAVpnLink,
    OtherHub,
    SessionEnded,
    SessionDamaged,
    NoSession,
    NoNetwork,
    /// The server's name has no address.
    ServerUnknown(String),
    NoAnswer,
    /// It was connected and stopped answering.
    Outage,
    NoWireguard,
    /// Split VPN needs the program `nft`.
    NoNftables,
    /// The organization has no split VPN, or this person has no part in it.
    NoSplit,
    NotRoot,
    /// There is an interface with our name that we did not make.
    NameTaken,
    /// The kernel refused something; what, and its own words.
    Kernel(&'static str, String),
    Account(account::Error),
    OtherPerson,
    InUse,
    NotAllowed,
    NotConnected,
}

impl Reason {
    /// A fixed name for programs.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::NotOffered => "not_offered",
            Self::Paused => "paused",
            Self::Deleted => "deleted",
            Self::AddressesUsedUp => "addresses_used_up",
            Self::NotRunning => "not_running",
            Self::Broken(_) => "broken",
            Self::MfaUnattended => "mfa_unattended",
            Self::SignInToConnect => "sign_in_to_connect",
            Self::SignInTimedOut => "sign_in_timed_out",
            Self::NoSignInWaiting => "no_sign_in_waiting",
            Self::NotAVpnLink => "not_a_vpn_link",
            Self::OtherHub => "other_hub",
            Self::SessionEnded => "session_ended",
            Self::SessionDamaged => "session_damaged",
            Self::NoSession => "no_session",
            Self::NoNetwork => "no_network",
            Self::ServerUnknown(_) => "server_unknown",
            Self::NoAnswer => "no_answer",
            Self::Outage => "outage",
            Self::NoWireguard => "no_wireguard",
            Self::NoNftables => "no_nftables",
            Self::NoSplit => "no_split",
            Self::NotRoot => "not_root",
            Self::NameTaken => "name_taken",
            Self::Kernel(..) => "kernel",
            Self::Account(_) => "account",
            Self::OtherPerson => "other_person",
            Self::InUse => "in_use",
            Self::NotAllowed => "not_allowed",
            Self::NotConnected => "not_connected",
        }
    }
}

impl std::error::Error for Reason {}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Disconnected => "Disconnected.",
            Self::NotOffered => "This VPN is not offered to you here. Ask your administrator.",
            Self::Paused => "The administrator has paused this VPN.",
            Self::Deleted => "The administrator has removed this VPN.",
            Self::AddressesUsedUp => {
                "The VPN has no free address for this computer. Ask your administrator."
            }
            Self::NotRunning => "The VPN server is not running at the moment. Try again later.",
            Self::Broken(what) => {
                return write!(f, "The VPN's settings cannot be used: {what}. Ask your administrator.");
            }
            Self::MfaUnattended => {
                "This VPN needs a person to sign in for each session, so it cannot run unattended. Sign in for it now, or ask your administrator for a VPN without that requirement."
            }
            Self::SignInToConnect => "Sign in to connect.",
            Self::SignInTimedOut => "Nobody signed in within 15 minutes. Connect again to retry.",
            Self::NoSignInWaiting => "No VPN sign-in is waiting for this link. Connect again.",
            Self::NotAVpnLink => "This link does not belong to a VPN sign-in.",
            Self::OtherHub => "This link belongs to another organization than the VPN that is waiting.",
            Self::SessionEnded => "The VPN session has ended. Sign in to connect again.",
            Self::SessionDamaged => {
                "The server sent a VPN session this app cannot use. Ask your administrator."
            }
            Self::NoSession => "This VPN has no sessions that could be renewed.",
            Self::NoNetwork => "This computer has no network. The VPN connects when it is back.",
            Self::ServerUnknown(host) => {
                return write!(f, "The address of the VPN server {host} could not be found.");
            }
            Self::NoAnswer => "No answer from the VPN server.",
            Self::Outage => "The site cannot be reached through the VPN. Trying again.",
            Self::NoWireguard => {
                "This computer's kernel has no WireGuard. Install the kernel's extra modules, or use Linux 5.6 or newer."
            }
            Self::NoNftables => "Split VPN needs nftables. Install the package nftables.",
            Self::NoSplit => "Your organization has no split VPN set up for you.",
            Self::NotRoot => "The VPN needs administrator rights. The service has to run as root.",
            Self::NameTaken => {
                "There is a network interface with a name of this app (uur-vpn, uur-split or uur-site with a number) that this app did not make. Remove or rename it first."
            }
            Self::Kernel(what, why) => return write!(f, "The kernel refused {what}: {why}."),
            Self::Account(error) => return error.fmt(f),
            Self::OtherPerson => "Another person signed in to this site.",
            Self::InUse => "Another user of this computer is using the VPN.",
            Self::NotAllowed => "Only the person who connected the VPN, or an administrator, can do this.",
            Self::NotConnected => "The VPN is not connected.",
        })
    }
}

impl From<account::Error> for Reason {
    fn from(error: account::Error) -> Self {
        Self::Account(error)
    }
}
