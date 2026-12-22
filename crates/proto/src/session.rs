//! The messages of a session's three data channels.

use crate::{Malformed, Operation, malformed, strict};
use serde::{Deserialize, Serialize};
use source::Button;

/// The most UTF-16 units in one clipboard part.
const CLIPBOARD_PART: usize = 8192;

/// On `control`, from the agent.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ToViewer {
    Hello {
        protocol: u32,
        agent_version: String,
        operations: Vec<Operation>,
        ctrl_alt_del: CtrlAltDel,
    },
    VideoTarget {
        #[serde(rename = "bitrate")]
        bits_per_second: u32,
        frame_rate: u32,
    },
    CtrlAltDelResult {
        outcome: CtrlAltDelOutcome,
    },
    DesktopSwitching {
        to: Switch,
        seconds: u32,
    },
    DesktopSwitched,
    SessionEnded {
        reason: EndReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        blocked_seconds: Option<u64>,
    },
}

/// What a viewer sees next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Switch {
    Account,
    LoginWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CtrlAltDel {
    Available,
    BlockedByPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CtrlAltDelOutcome {
    Shown,
    NoEffect,
    NotNow,
    Unavailable,
    NotAllowed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EndReason {
    LocalStop,
    LocalClose,
    Revoked,
    ServiceStopping,
    RelayLost,
    Error,
}

/// On `control`, from the viewer.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Control {
    Quality {
        max_bitrate: u32,
        max_frame_rate: u32,
    },
    Viewport {
        width: u32,
        height: u32,
    },
    CtrlAltDel,
    End,
    #[serde(other)]
    Unknown,
}

impl Control {
    pub fn parse(text: &str) -> Result<Self, Malformed> {
        let message = strict::parse(text)?;
        let good = match message {
            Self::Quality {
                max_bitrate,
                max_frame_rate,
            } => {
                (100_000..=50_000_000).contains(&max_bitrate) && (1..=60).contains(&max_frame_rate)
            }
            Self::Viewport { width, height } => {
                width <= 16384 && height <= 16384 && (width == 0) == (height == 0)
            }
            _ => true,
        };
        ranged(good, message)
    }
}

/// On `input`, from the viewer. `x` and `y` are fractions of the picture.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Input {
    PointerMove {
        x: f64,
        y: f64,
    },
    PointerButton {
        x: f64,
        y: f64,
        button: Button,
        down: bool,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Key {
        code: String,
        down: bool,
        caps_lock: Option<bool>,
    },
    Text {
        text: String,
    },
    #[serde(other)]
    Unknown,
}

impl Input {
    pub fn parse(text: &str) -> Result<Self, Malformed> {
        let inside = |v: &f64| (0.0..=1.0).contains(v);
        let turn = |v: &f64| (-1200.0..=1200.0).contains(v);
        let message = strict::parse(text)?;
        let good = match &message {
            Self::PointerMove { x, y } | Self::PointerButton { x, y, .. } => inside(x) && inside(y),
            Self::Wheel { x, y, dx, dy } => inside(x) && inside(y) && turn(dx) && turn(dy),
            Self::Key { code, .. } => {
                (1..=32).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric())
            }
            Self::Text { text } => text.encode_utf16().count() <= 4096,
            Self::Unknown => true,
        };
        ranged(good, message)
    }
}

fn ranged<T>(good: bool, message: T) -> Result<T, Malformed> {
    if good {
        Ok(message)
    } else {
        Err(malformed("a field out of range"))
    }
}

/// On `clipboard`, both ways.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Clipboard {
    ClipboardText {
        id: u64,
        part: u32,
        last: bool,
        text: String,
    },
    ClipboardResult {
        id: u64,
        outcome: ClipboardOutcome,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClipboardOutcome {
    Sent,
    NotAllowed,
    NotNow,
    TooLarge,
}

impl Clipboard {
    pub fn parse(text: &str) -> Result<Self, Malformed> {
        let message = strict::parse(text)?;
        let good = match &message {
            Self::ClipboardText { id, text, .. } => {
                *id >= 1 && text.encode_utf16().count() <= CLIPBOARD_PART
            }
            _ => true,
        };
        ranged(good, message)
    }

    /// A text as the parts that carry it. A `char` is never split, so no surrogate pair is.
    pub fn parts(id: u64, text: &str) -> Vec<Self> {
        let mut pieces = vec![String::new()];
        let mut units = 0;
        for c in text.chars() {
            if units + c.len_utf16() > CLIPBOARD_PART {
                pieces.push(String::new());
                units = 0;
            }
            units += c.len_utf16();
            if let Some(piece) = pieces.last_mut() {
                piece.push(c);
            }
        }
        let last = pieces.len() - 1;
        pieces
            .into_iter()
            .enumerate()
            .map(|(part, text)| Self::ClipboardText {
                id,
                part: part as u32,
                last: part == last,
                text,
            })
            .collect()
    }
}

/// Puts the parts of a viewer's clipboard text back together.
#[derive(Debug, Default)]
pub struct Assembly {
    id: u64,
    next: u32,
    text: String,
    too_large: bool,
}

#[derive(Debug, PartialEq)]
pub enum Assembled {
    /// More parts are to come.
    Partly,
    Text(String),
    TooLarge,
}

impl Assembly {
    /// The most bytes kept of one text.
    pub const LIMIT: usize = 4 * 1024 * 1024;

    pub fn add(
        &mut self,
        id: u64,
        part: u32,
        last: bool,
        text: &str,
    ) -> Result<Assembled, Malformed> {
        if part == 0 {
            *self = Self {
                id,
                ..Self::default()
            };
        } else if id != self.id || part != self.next {
            *self = Self::default();
            return Err(malformed("a clipboard part out of order"));
        }
        self.next = part.saturating_add(1);
        self.too_large |= self.text.len() + text.len() > Self::LIMIT;
        if self.too_large {
            self.text = String::new();
        } else {
            self.text.push_str(text);
        }
        if !last {
            return Ok(Assembled::Partly);
        }
        let whole = std::mem::take(self);
        Ok(if whole.too_large {
            Assembled::TooLarge
        } else {
            Assembled::Text(whole.text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read<T>(
        parse: impl Fn(&str) -> Result<T, Malformed>,
        value: serde_json::Value,
    ) -> Option<T> {
        parse(&value.to_string()).ok()
    }

    #[test]
    fn control_messages_are_ranged() {
        let quality = |b: u64, f: u64| {
            read(
                Control::parse,
                json!({"type": "quality", "maxBitrate": b, "maxFrameRate": f}),
            )
        };
        assert!(quality(100_000, 1).is_some() && quality(50_000_000, 60).is_some());
        for (b, f) in [
            (99_999, 30),
            (50_000_001, 30),
            (1_000_000, 0),
            (1_000_000, 61),
        ] {
            assert!(quality(b, f).is_none(), "{b} {f}");
        }
        let viewport = |w: i64, h: i64| {
            read(
                Control::parse,
                json!({"type": "viewport", "width": w, "height": h}),
            )
        };
        assert!(viewport(0, 0).is_some() && viewport(16384, 1).is_some());
        assert!(viewport(16385, 1).is_none() && viewport(-1, 1).is_none());
        assert!(viewport(0, 1).is_none());
        assert_eq!(
            read(Control::parse, json!({"type": "end"})),
            Some(Control::End)
        );
        assert_eq!(
            read(Control::parse, json!({"type": "new"})),
            Some(Control::Unknown)
        );
    }

    #[test]
    fn input_messages_are_ranged() {
        let input = |value| read(Input::parse, value);
        assert!(input(json!({"type": "pointerMove", "x": 0, "y": 1})).is_some());
        assert!(input(json!({"type": "pointerMove", "x": -0.01, "y": 1})).is_none());
        assert!(input(json!({"type": "wheel", "x": 0, "y": 0, "dx": 0, "dy": -1200})).is_some());
        assert!(input(json!({"type": "wheel", "x": 0, "y": 0, "dx": 0, "dy": 1201})).is_none());
        assert_eq!(
            input(json!({"type": "key", "code": "KeyA", "down": true, "capsLock": true})),
            Some(Input::Key {
                code: "KeyA".into(),
                down: true,
                caps_lock: Some(true)
            })
        );
        assert!(input(json!({"type": "key", "code": "A".repeat(33), "down": true})).is_none());
        // Counted in UTF-16 units, as the viewer counts.
        assert!(input(json!({"type": "text", "text": "é".repeat(4096)})).is_some());
        assert!(input(json!({"type": "text", "text": "😀".repeat(2049)})).is_none());
        assert!(
            input(json!({"type": "pointerButton", "x": 0, "y": 0, "button": "left", "down": true}))
                .is_some()
        );
    }

    #[test]
    fn clipboard_text_survives_its_parts() {
        let text = format!("{}😀{}", "a".repeat(8191), "é".repeat(9000));
        let parts = Clipboard::parts(3, &text);
        assert_eq!(parts.len(), 3);
        let mut assembly = Assembly::default();
        let mut result = Assembled::Partly;
        for part in &parts {
            assert_eq!(result, Assembled::Partly);
            let wire = serde_json::to_string(part).unwrap();
            let Ok(Clipboard::ClipboardText {
                id,
                part,
                last,
                text,
            }) = Clipboard::parse(&wire)
            else {
                panic!("not a part");
            };
            result = assembly.add(id, part, last, &text).unwrap();
        }
        assert_eq!(result, Assembled::Text(text));
        assert_eq!(Clipboard::parts(1, "").len(), 1);
    }

    #[test]
    fn parts_out_of_order_or_too_large_are_not_a_text() {
        let mut assembly = Assembly::default();
        assert!(assembly.add(1, 1, true, "x").is_err());
        assembly.add(1, 0, false, "x").unwrap();
        assert!(assembly.add(2, 1, true, "x").is_err());
        assert!(assembly.add(1, 1, true, "x").is_err());
        let part = "x".repeat(CLIPBOARD_PART);
        let count = (Assembly::LIMIT / CLIPBOARD_PART) as u32;
        for i in 0..count {
            assert_eq!(assembly.add(3, i, false, &part), Ok(Assembled::Partly));
        }
        assert_eq!(assembly.add(3, count, true, "x"), Ok(Assembled::TooLarge));
    }

    #[test]
    fn messages_to_the_viewer_have_their_names() {
        let written = |message: ToViewer| serde_json::to_value(message).unwrap();
        assert_eq!(
            written(ToViewer::Hello {
                protocol: 1,
                agent_version: "0.1.0".into(),
                operations: vec![Operation::View, Operation::CtrlAltDel],
                ctrl_alt_del: CtrlAltDel::BlockedByPolicy
            }),
            json!({"type": "hello", "protocol": 1, "agentVersion": "0.1.0",
                   "operations": ["view", "ctrlAltDel"], "ctrlAltDel": "blockedByPolicy"})
        );
        assert_eq!(
            written(ToViewer::VideoTarget {
                bits_per_second: 1,
                frame_rate: 2
            }),
            json!({"type": "videoTarget", "bitrate": 1, "frameRate": 2})
        );
        assert_eq!(
            written(ToViewer::SessionEnded {
                reason: EndReason::LocalStop,
                blocked_seconds: Some(300)
            }),
            json!({"type": "sessionEnded", "reason": "localStop", "blockedSeconds": 300})
        );
    }
}
