//! Split VPN: only what the administrator names goes through the tunnels to the sites, by address
//! and by domain, and private resources open through them. How the service uses it is in
//! docs/split-api.md; the behavior follows the specification.
//!
//! Everything it adds to the machine is marked as ours and nothing else is touched.

#[doc(hidden)]
pub mod forward;
#[doc(hidden)]
pub mod message;
mod resources;
mod rules;
mod site;
mod split;
mod ways;

use account::Platform;
use std::{io, net::TcpStream, time::Duration};

pub use resources::{Click, Icon, Resource, Way, list as resources};
pub use rules::Refused;
pub use split::{Event, Request, SiteStatus, Split, Status, clean_up};

/// How the account library reaches its servers while a split VPN may run: the usual way, and past
/// every tunnel when that fails. A rule can lead a hub into a tunnel that is down, and then a
/// changed server address could never arrive.
pub fn connect(host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
    let half = limit / 2;
    account::Machine
        .connect(host, port, half)
        .or_else(|_| vpn::system::connect_past(host, port, half, &[forward::PLACE.into()]))
}
