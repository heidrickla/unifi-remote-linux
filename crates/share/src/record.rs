//! What is written down about a session, for the journal: facts, no pictures, keys or places. Each
//! is handed over when it is known, so a session that lasts for days takes no more memory.

use crate::ask::By;
use serde::Serialize;

/// Why a session ended, exactly. The viewer hears less: see [`End::for_viewer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    UserStopped,
    ViewerStopped,
    DurationExpired,
    CredentialRemoved,
    TransportDisconnected,
    Timeout,
    CaptureUnavailable,
}

impl End {
    pub(crate) fn for_viewer(self) -> &'static str {
        match self {
            Self::UserStopped => "user_stopped",
            Self::ViewerStopped => "viewer_stopped",
            Self::DurationExpired => "duration_expired",
            Self::CredentialRemoved => "credential_removed",
            Self::TransportDisconnected | Self::Timeout | Self::CaptureUnavailable => "error",
        }
    }
}

/// Why input is not used for the moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pause {
    LocalInput,
    ConsentDialogOpen,
    WrongWindow,
    WrongMonitor,
}

impl Pause {
    pub(crate) fn for_viewer(self) -> &'static str {
        match self {
            Self::LocalInput => "local_input",
            Self::ConsentDialogOpen => "consent_dialog_open",
            Self::WrongWindow => "wrong_window",
            Self::WrongMonitor => "wrong_monitor",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlEnd {
    Released,
    UserToggle,
    ChannelClosed,
    SessionEnding,
}

/// Which request, on which site, by whom.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Viewer {
    pub site: String,
    pub peer: String,
    pub request: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum Record {
    Session {
        viewer: Viewer,
        name: String,
        role: String,
        reason: String,
        allowed_by: By,
        /// What the picker or the desktop called it; empty when nothing was picked.
        what: String,
        started: Option<String>,
        ended: String,
        why: End,
        dropped_input: u64,
    },
    Control {
        viewer: Viewer,
        name: String,
        allowed_by: By,
        started: String,
        ended: String,
        why: ControlEnd,
        dropped_input: u64,
    },
    Paused {
        viewer: Viewer,
        at: String,
        why: Pause,
    },
    /// The viewer said just after the end that it was the one who stopped.
    Correction { viewer: Viewer, why: End },
}
