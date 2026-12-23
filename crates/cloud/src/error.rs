//! What can go wrong, in words a person can act on. Nothing a server or a peer wrote is repeated.

use std::fmt;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Account(account::Error),
    /// The administrator switched remote access to this console off.
    RemoteAccessOff,
    /// UniFi's cloud does not open the organization's console for this person; the HTTP status.
    NotLetIn(u16),
    /// The invitation can no longer be used.
    InvitationExpired,
    /// The broker does not let this app in, or not under its own name.
    AppRefused,
    /// The console answers too many others already.
    TooManyConnections,
    ConsoleOffline,
    /// The other end went away, or never came.
    Lost,
    Timeout,
    /// An answer without what it has to have; what was missing.
    Answer(&'static str),
    Internal(&'static str),
}

impl Error {
    /// Whether another try by itself can help. If not, something has to change first: the sign-in,
    /// the network or a decision.
    pub fn passes(&self) -> bool {
        match self {
            Self::Account(error) => !matches!(
                error,
                account::Error::SignInAgain
                    | account::Error::UnknownSite
                    | account::Error::Locked
                    | account::Error::Cancelled
                    | account::Error::NotOffered(_)
                    | account::Error::AppRefused { .. }
            ),
            Self::RemoteAccessOff
            | Self::NotLetIn(_)
            | Self::InvitationExpired
            | Self::AppRefused => false,
            _ => true,
        }
    }
}

impl std::error::Error for Error {}

impl From<account::Error> for Error {
    fn from(error: account::Error) -> Self {
        Self::Account(error)
    }
}

impl From<account::Lost> for Error {
    fn from(_: account::Lost) -> Self {
        Self::Lost
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Account(error) => error.fmt(f),
            Self::RemoteAccessOff => {
                f.write_str("Remote access to this console is off. Ask your administrator.")
            }
            Self::NotLetIn(status) => write!(
                f,
                "UniFi's cloud does not open this console for your account (HTTP {status}). Ask your administrator.",
            ),
            Self::InvitationExpired => {
                f.write_str("The invitation has expired. Ask for a new one.")
            }
            Self::AppRefused => f.write_str(
                "UniFi's cloud does not accept this app. It may accept only UniFi's own apps. Your account is not the cause.",
            ),
            Self::TooManyConnections => {
                f.write_str("The console has too many connections. Try again later.")
            }
            Self::ConsoleOffline => f.write_str("The console is offline."),
            Self::Lost => f.write_str("The connection was lost."),
            Self::Timeout => f.write_str("The console did not answer in time."),
            Self::Answer(what) => {
                write!(f, "The cloud sent an answer this app does not understand: {what}.")
            }
            Self::Internal(what) => write!(f, "This should not happen: {what}."),
        }
    }
}
