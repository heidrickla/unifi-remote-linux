//! The certificate authority a workspace may ask for, so that its gateway can read encrypted web
//! traffic, and the settings an administrator can fix. How the service uses it is in
//! docs/cloud-share-trust-api.md; the behavior follows the specification.
//!
//! Such a certificate affects every program and every user of the machine. It is installed only
//! after an administrator said yes to this one, and only ours is ever removed.

mod authority;
mod managed;
mod report;
mod store;

pub use authority::{Authority, Unfit, offers};
pub use managed::{Flag, Managed, Setting, Unusable};
pub use report::{PATH, Reporter, Way, body, fingerprints};
pub use store::{Administrator, Error, Question, Store};
