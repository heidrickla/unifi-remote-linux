//! One module list for both hosts. Each crate supplies its own machine,
//! screen and login adapters. Keep Linux service dependencies outside this module.

#[path = "../backend.rs"]
pub(crate) mod backend;
#[path = "../codec.rs"]
pub(crate) mod codec;
#[path = "../link.rs"]
pub(crate) mod link;
#[path = "../network.rs"]
pub(crate) mod network;
#[path = "../peer.rs"]
pub(crate) mod peer;
#[path = "../rate.rs"]
pub(crate) mod rate;
#[path = "../service.rs"]
pub(crate) mod service;
#[path = "../session.rs"]
pub(crate) mod session;
#[path = "../shortcut.rs"]
pub(crate) mod shortcut;
#[path = "../store.rs"]
pub(crate) mod store;
#[path = "../tls.rs"]
pub(crate) mod tls;
#[path = "../video.rs"]
pub(crate) mod video;
