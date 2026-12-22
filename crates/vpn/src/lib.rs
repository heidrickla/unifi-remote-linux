//! The VPN of a UniFi workspace: a WireGuard tunnel in the kernel with its routes and DNS, kept up
//! over sleep and changing networks, with sessions where the organization asks for MFA. How the
//! service uses it is in docs/vpn-api.md; the behavior follows the specification.
//!
//! Everything it adds to the machine is marked as ours and nothing else is touched. No key is
//! printed or logged. The modules are open for the crate `split`, which runs one tunnel for each site.

pub mod dns;
pub mod kernel;
pub mod plan;
mod reason;
mod session;
pub mod system;
mod vpn;

pub use dns::Dns;
pub use kernel::{Changes, Peer};
pub use plan::{Key, Net, Traffic, Tunnel};
pub use reason::Reason;
pub use system::{Linux, System};
pub use vpn::{Event, Phase, Request, Status, Vpn};

/// Removes whatever an earlier run left behind. Safe to call at any time while no VPN runs, and
/// what the unit calls when the service has died.
pub fn clean_up() -> Result<(), Reason> {
    kernel::remove()
}
