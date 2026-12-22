//! The drives a workspace gives a person: which there are, whether the machine at an address
//! really is the drive, and mounting them, through GVFS in a desktop session or by the kernel for
//! the whole machine. docs/net-files-api.md says how the service uses it; the behavior follows
//! the specification.
//!
//! The password goes through pipes only, never into an argument, a variable or a file, and only
//! after the check has passed. Calls block, but none waits for a drive that went away: whatever
//! may hang has a time limit.

mod desktop;
mod drive;
mod error;
mod kernel;
mod mounts;
mod wait;

pub use drive::{Check, Drive, DriveKind, Packed, Unavailable, drives};
pub use error::{Error, Result};
pub use kernel::Access;
pub use mounts::{Mounted, Mounts};
