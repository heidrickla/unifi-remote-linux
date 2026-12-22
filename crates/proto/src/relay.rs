//! The relay's frames, both ways.

use crate::{IceServer, Malformed, Operation, is_name, malformed, strict};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Viewer candidates taken for one session.
pub const MAX_CANDIDATES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct SessionId(String);

impl SessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SessionId {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        match text.strip_prefix("ses_") {
            Some(name) if !name.is_empty() && text.len() <= 128 && is_name(name) => Ok(Self(text)),
            _ => Err("session"),
        }
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FromRelay {
    Welcome {
        device_id: String,
        heartbeat_seconds: u64,
    },
    Request(Request),
    Answer {
        session: SessionId,
        sdp: String,
    },
    Candidate {
        session: SessionId,
        candidate: String,
        mid: String,
    },
    Bye {
        session: SessionId,
        reason: ByeReason,
    },
    Disconnect {
        reason: DisconnectReason,
    },
    Uninstall,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub session: SessionId,
    pub ops: Vec<Operation>,
    pub viewer: Viewer,
    pub ice_servers: Option<Vec<IceServer>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Viewer {
    pub id: String,
    pub name: Option<String>,
    pub address: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ByeReason {
    ViewerLeft,
    Revoked,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DisconnectReason {
    Removed,
}

/// A frame that could not be read. A bad `request` that names its session gets an answer.
#[derive(Debug, PartialEq)]
pub struct BadFrame {
    pub request: Option<SessionId>,
    pub why: Malformed,
}

impl FromRelay {
    pub fn parse(text: &str) -> Result<Self, BadFrame> {
        let object = strict::object(text).map_err(|why| BadFrame { request: None, why })?;
        let request = (object.get("type").and_then(|t| t.as_str()) == Some("request"))
            .then(|| object.get("session").cloned())
            .flatten()
            .and_then(|session| serde_json::from_value(session).ok());
        strict::typed::<Self>(object)
            .and_then(Self::check)
            .map_err(|why| BadFrame { request, why })
    }

    fn check(self) -> Result<Self, Malformed> {
        let good = match &self {
            Self::Welcome {
                heartbeat_seconds, ..
            } => (1..=3600).contains(heartbeat_seconds),
            Self::Request(request) => {
                let ops = &request.ops;
                !ops.is_empty() && (1..ops.len()).all(|i| !ops[..i].contains(&ops[i]))
            }
            Self::Answer { sdp, .. } => sdp.len() <= 60_000,
            Self::Candidate { candidate, mid, .. } => candidate.len() <= 2048 && mid.len() <= 64,
            _ => true,
        };
        if good {
            Ok(self)
        } else {
            Err(malformed("a field out of range"))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToRelay {
    Status(Status),
    Ready {
        session: SessionId,
    },
    Declined {
        session: SessionId,
        #[serde(flatten)]
        reason: Declined,
    },
    Offer {
        session: SessionId,
        sdp: String,
    },
    Candidate {
        session: SessionId,
        candidate: String,
        mid: String,
    },
    Ended {
        session: SessionId,
        reason: EndedReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Status {
    Ok,
    Limited { detail: Detail },
    Blocked { retry_after: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Detail {
    EncoderUnavailable,
    CaptureUnavailable,
    /// The picture works, but keys and pointer do not.
    AccessibilityNotGranted,
    ClosedLocally,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "reason",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Declined {
    Busy,
    NotReady,
    Blocked { retry_after: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EndedReason {
    LocalStop,
    AgentError,
    AccountChanged,
    AccessKeyRefused,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Secret;
    use serde_json::json;

    fn request(change: impl Fn(&mut serde_json::Value)) -> Result<FromRelay, BadFrame> {
        let mut frame = json!({"type": "request", "session": "ses_a-1", "ops": ["view", "control"],
            "viewer": {"id": "u1", "name": "Jo"},
            "iceServers": [{"urls": ["turn:t:1"], "username": "u", "credential": "c"}]});
        change(&mut frame);
        FromRelay::parse(&frame.to_string())
    }

    #[test]
    fn a_request_is_read() {
        let Ok(FromRelay::Request(request)) = request(|_| ()) else {
            panic!("not a request");
        };
        assert_eq!(request.session.as_str(), "ses_a-1");
        assert_eq!(request.ops, [Operation::View, Operation::Control]);
        assert_eq!(request.viewer.name.as_deref(), Some("Jo"));
        let servers = request.ice_servers.unwrap();
        assert_eq!(servers[0].credential, Some(Secret("c".into())));
    }

    #[test]
    fn a_bad_request_still_names_its_session() {
        for (field, value) in [
            ("ops", json!([])),
            ("ops", json!(["view", "view"])),
            ("ops", json!(["fly"])),
            ("viewer", json!(null)),
        ] {
            let bad = request(|frame| frame[field] = value.clone()).unwrap_err();
            assert_eq!(bad.request.unwrap().as_str(), "ses_a-1", "{field}");
        }
        for session in ["ses_", "a", "ses_a b", &format!("ses_{}", "a".repeat(125))] {
            let bad = request(|frame| frame["session"] = json!(session)).unwrap_err();
            assert_eq!(bad.request, None, "{session}");
        }
    }

    #[test]
    fn limits_hold_and_unknown_types_pass() {
        let parse = |value: serde_json::Value| FromRelay::parse(&value.to_string());
        let welcome =
            |n: u64| parse(json!({"type": "welcome", "deviceId": "d", "heartbeatSeconds": n}));
        assert!(welcome(1).is_ok() && welcome(3600).is_ok());
        assert!(welcome(0).is_err() && welcome(3601).is_err());
        let candidate = |n: usize| {
            parse(
                json!({"type": "candidate", "session": "ses_1", "candidate": "c".repeat(n), "mid": "video"}),
            )
        };
        assert!(candidate(2048).is_ok() && candidate(2049).is_err());
        let answer =
            |n: usize| parse(json!({"type": "answer", "session": "ses_1", "sdp": "s".repeat(n)}));
        assert!(answer(60_000).is_ok() && answer(60_001).is_err());
        assert_eq!(
            parse(json!({"type": "news", "x": 1})),
            Ok(FromRelay::Unknown)
        );
        assert_eq!(
            parse(json!({"type": "uninstall"})),
            Ok(FromRelay::Uninstall)
        );
        assert!(parse(json!({"x": 1})).is_err());
        assert!(parse(json!({"type": "disconnect", "reason": "removed"})).is_ok());
    }

    #[test]
    fn frames_are_written_as_the_relay_reads_them() {
        let session = SessionId::try_from("ses_1".to_owned()).unwrap();
        let written = |frame: &ToRelay| serde_json::to_value(frame).unwrap();
        assert_eq!(
            written(&ToRelay::Status(Status::Ok)),
            json!({"type": "status", "state": "ok"})
        );
        assert_eq!(
            written(&ToRelay::Status(Status::Limited {
                detail: Detail::ClosedLocally
            })),
            json!({"type": "status", "state": "limited", "detail": "closedLocally"})
        );
        assert_eq!(
            written(&ToRelay::Status(Status::Blocked { retry_after: 9 })),
            json!({"type": "status", "state": "blocked", "retryAfter": 9})
        );
        assert_eq!(
            written(&ToRelay::Declined {
                session: session.clone(),
                reason: Declined::Blocked { retry_after: 9 }
            }),
            json!({"type": "declined", "session": "ses_1", "reason": "blocked", "retryAfter": 9})
        );
        assert_eq!(
            written(&ToRelay::Ended {
                session,
                reason: EndedReason::AccessKeyRefused
            }),
            json!({"type": "ended", "session": "ses_1", "reason": "accessKeyRefused"})
        );
    }
}
