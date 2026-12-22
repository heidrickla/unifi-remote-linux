//! WiFi and wired 802.1X with what a workspace gives a person, through NetworkManager's D-Bus
//! interface. Runs as root. docs/net-files-api.md says how the service uses it; the behavior
//! follows the specification.
//!
//! Profiles this crate made carry a mark and are the only ones it ever changes or deletes. The
//! password goes to NetworkManager as a system secret, over the bus and nowhere else.

mod bus;
mod error;
mod manager;
mod settings;

pub use error::{Error, Result};
pub use manager::{Interrupt, Nm, Port, PortState, Ports, Profile, Who};
pub use settings::{Kind, choose};

/// Where the certificates belong that NetworkManager checks servers with. SELinux lets it read
/// certificates below `/etc/pki`.
pub const CERTIFICATES: &str = "/etc/pki/unifi-remote-linux";
