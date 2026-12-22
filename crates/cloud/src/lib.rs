//! UniFi's cloud for a signed-in site: the short-lived credentials, the message broker that
//! screen sharing is arranged over, and single requests to a console that is somewhere else. How
//! the service uses it is in docs/cloud-share-trust-api.md; the behavior follows section 0 and 6 of
//! the specification.
//!
//! Nothing here prints or logs a secret, and every name that is ours to choose is our own.

mod blocks;
mod broker;
mod channel;
mod error;
mod link;
mod mqtt;
mod pass;
mod sign;
mod wake;

pub use channel::{Answer, Candidate, Peer, PeerEvent, Who, ask_console};
pub use error::{Error, Result};
pub use link::{Address, Event, SiteLink};
pub use pass::IceServer;
pub use wake::Waker;

/// What this app calls itself wherever the vendor's app gives a name of its own.
pub const CLIENT: &str = "unifi-remote-linux";

/// The parsers that read what others send, for tests with random input.
#[doc(hidden)]
pub mod fuzz {
    pub fn packets(bytes: &[u8]) {
        crate::mqtt::fuzz(bytes);
    }

    pub fn blocks(bytes: &[u8]) {
        crate::blocks::fuzz(bytes);
    }

    pub fn signal(bytes: &[u8]) {
        crate::channel::fuzz(bytes);
    }
}
