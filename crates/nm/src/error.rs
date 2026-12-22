use std::fmt;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why it did not work, as a sentence for the person. None carries a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    NoNetworkManager,
    /// There is no such adapter, or NetworkManager may not use it.
    NoAdapter(&'static str),
    WifiOff,
    NetworkNotFound(String),
    /// Going on would cut the connection with this name on this interface.
    InUse {
        interface: String,
        connection: String,
    },
    /// Another workspace or person has the wired sign-in on this computer.
    OtherWorkspace {
        owner: String,
        site: String,
    },
    /// The workspace's data cannot be used; what is wrong with it.
    Unusable(&'static str),
    /// Whoever answered has another certificate or name than the workspace's server.
    ServerNotTrusted,
    /// The server was the right one and did not accept the user name or password.
    Refused,
    /// Signed in, but the network gave no address.
    NoAddress,
    TimedOut,
    /// Signed out or left while it was connecting.
    Cancelled,
    UnknownUser(u32),
    Certificates(&'static str),
    /// NetworkManager said no; the name of its error.
    NetworkManager(String),
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NoNetworkManager => f.write_str(
                "NetworkManager is not running on this computer. WiFi and wired sign-in need it.",
            ),
            Self::NoAdapter(kind) => {
                write!(f, "There is no {kind} adapter that NetworkManager may use.")
            }
            Self::WifiOff => f.write_str("WiFi is turned off. Turn it on and try again."),
            Self::NetworkNotFound(ssid) => write!(f, "The network \"{ssid}\" is not in range."),
            Self::InUse { interface, connection } => write!(
                f,
                "{interface} is connected with \"{connection}\". Signing in would cut that connection."
            ),
            Self::OtherWorkspace { site, .. } => write!(
                f,
                "The wired sign-in belongs to another workspace ({site}). Turn it off there first."
            ),
            Self::Unusable(what) => {
                write!(f, "The workspace's settings cannot be used: {what}. Ask your administrator.")
            }
            Self::ServerNotTrusted => f.write_str(
                "The network's certificate is not the workspace's. Your password was not sent. Someone may be imitating the network, or its certificate was replaced.",
            ),
            Self::Refused => f.write_str("The network did not accept your user name or password."),
            Self::NoAddress => f.write_str("Signed in, but the network gave no address."),
            Self::TimedOut => f.write_str("The network did not answer in time."),
            Self::Cancelled => f.write_str("Cancelled."),
            Self::UnknownUser(uid) => write!(f, "There is no user with the number {uid}."),
            Self::Certificates(what) => write!(f, "The certificate cannot be stored: {what}."),
            Self::NetworkManager(name) => write!(f, "NetworkManager refused this ({name})."),
        }
    }
}
