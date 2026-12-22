use std::{fmt, net::Ipv4Addr, path::PathBuf};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why it did not work, as a sentence for the person. None carries a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The check of who answers failed, so nothing was sent to that address.
    NotChecked(account::Error),
    Unavailable(crate::Unavailable),
    /// The workspace's data cannot be used; what is wrong with it.
    Unusable(&'static str),
    Unreachable(Ipv4Addr),
    Refused,
    NoSuchFolder,
    /// A program is missing; the package that has it.
    NeedsPackage(&'static str),
    /// Programs still use files on the drive.
    Busy,
    /// Something else is at the place where the drive belongs.
    PlaceTaken(PathBuf),
    NotMounted,
    TimedOut,
    Storage(&'static str),
    /// The system's own error number or message.
    System(String),
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotChecked(why) => write!(f, "{why} Your password was not sent."),
            Self::Unavailable(why) => why.fmt(f),
            Self::Unusable(what) => {
                write!(
                    f,
                    "The workspace's settings cannot be used: {what}. Ask your administrator."
                )
            }
            Self::Unreachable(address) => write!(
                f,
                "The drive at {address} cannot be reached. Join its network or connect the VPN."
            ),
            Self::Refused => f.write_str("The drive did not accept your user name or password."),
            Self::NoSuchFolder => f.write_str("The drive does not have this folder any more."),
            Self::NeedsPackage(name) => {
                write!(f, "This needs the package {name}, which is not installed.")
            }
            Self::Busy => f.write_str("Programs still use files on this drive. Close them first."),
            Self::PlaceTaken(path) => {
                write!(
                    f,
                    "Something else is at {}. It was left alone.",
                    path.display()
                )
            }
            Self::NotMounted => f.write_str("This drive is not connected."),
            Self::TimedOut => f.write_str("The drive did not answer in time."),
            Self::Storage(what) => {
                write!(f, "The list of connected drives cannot be used: {what}.")
            }
            Self::System(what) => write!(f, "The drive could not be connected ({what})."),
        }
    }
}
