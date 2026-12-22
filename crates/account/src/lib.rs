//! Signing in to a UniFi workspace and keeping that sign-in: links, requests to the console, the
//! hub and the cloud, credentials, refresh, expiry, sign-out and storage. How the service uses it
//! is in docs/account-api.md; the behavior follows the specification.
//!
//! Every call that reaches the network blocks and has a time limit. Nothing here prints or logs a
//! secret: secrets are [`Secret`], and errors carry only codes.

mod account;
mod client;
mod credential;
mod crypto;
mod error;
mod fields;
mod host;
mod http;
mod key;
mod line;
mod link;
mod notice;
mod owner;
mod platform;
mod record;
mod secret;
mod socket;
mod store;
mod tls;

pub use account::{Account, Answer, Refreshed, SignedOut, Start, Step};
pub use client::Protocol;
pub use credential::*;
pub use error::{Error, Result, ServerCode};
pub use host::CloudHost;
pub use http::{CLIENT_TYPE, Cancel, Method, Peer};
pub use key::{
    CREDENTIAL, KeptIn, desktop_key, forget_desktop_key, forget_machine_key, machine_key,
};
pub use line::{Line, Lost, Messages, read_answer};
pub use link::{CloudImport, ConsoleLink, Link, OrganizationLink, SCHEME, Via, organization_name};
pub use owner::{Accounts, Caller, Owner};
pub use platform::{Machine, Platform};
pub use record::{Ended, Event, SiteId, SiteStatus};
pub use secret::Secret;
pub use store::MasterKey;
pub use tls::Pin;

/// The parsers that read what others send, for the fuzz targets.
#[doc(hidden)]
pub mod fuzz;
