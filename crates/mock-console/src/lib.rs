//! Stand-ins for the servers a UniFi client talks to: the organization lookup, an identity hub, the
//! cloud and a console on the network, over real HTTPS on this machine. For tests only.
//!
//! Everything is written from the specification and nothing from the `account` crate, so that the
//! two check each other. All names, people and secrets are invented.
//!
//! To add a service: put its state in [`World`], write a handler that takes `&mut World` and a
//! [`Request`] and gives a [`Reply`], and name it in `routes::answer`. Faults, recording and the
//! clock then work for it as for the others.

pub mod cloud;
pub mod codes;
pub mod machine;
pub mod seal;

mod broker;
mod clock;
mod nas;
mod routes;
mod server;
mod split;
mod vpn;
mod world;

pub use broker::{Broker, Viewer};
pub use clock::Clock;
pub use nas::NAS;
pub use routes::{Reply, Request};
pub use server::{Fault, Mock, Place};
pub use vpn::{Session, Sessions};
pub use world::{ConsoleInvite, Issued, Kind, Organization, World};

/// The invented names.
pub mod names {
    pub const LOOKUP: &str = "enterprise.svc.ui.com";
    pub const HUB: &str = "acme-test.ui.direct";
    pub const CLOUD: &str = "cloud-test.ui.com";
    /// Tokens and keys, the public settings file, and the message broker it names.
    pub const ACCESS: &str = "cloudaccess.svc.ui.com";
    pub const SETTINGS: &str = "config.ubnt.com";
    pub const BROKER: &str = "mock-ats.iot.eu-west-1.amazonaws.com";
    pub const ORGANIZATION: &str = "acme-test";
    pub const CONSOLE: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 168, 77, 1);
    pub const WIFI: &str = "Acme Office 5%";
    pub const PERSON: &str = "pat";
}
