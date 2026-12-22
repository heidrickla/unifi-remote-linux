//! What a viewer and this device write to each other, from "Signaling" and "Control" in section 6
//! of the specification. A message with a missing or wrong field is no message.

use crate::clock;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_MESSAGE: usize = 128 * 1024;
const MAX_SDP: usize = 64 * 1024;
const MAX_CANDIDATE: usize = 1024;
/// On the input channel.
const MAX_INPUT: usize = 4096;
const MAX_CODE: usize = 32;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub candidate: String,
    pub mid: Option<String>,
    pub line: Option<u16>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Request {
    pub name: String,
    pub role: String,
    pub reason: String,
    pub minutes: u32,
    pub requested_at: i64,
}

#[derive(Debug, PartialEq)]
pub(crate) enum FromViewer {
    Ping,
    Request(Request),
    RequestCancel,
    ExtendCancel,
    ControlCancel,
    Answer(String),
    Candidate(Candidate),
    Extend { minutes: u32 },
    ControlRequest,
    ControlRelease,
    End { by_viewer: bool },
}

/// Reads a message, and which device it is meant for if it says so.
pub(crate) fn read(bytes: &[u8]) -> Option<(FromViewer, Option<String>)> {
    if bytes.len() > MAX_MESSAGE {
        return None;
    }
    let message: Value = serde_json::from_slice(bytes).ok()?;
    let text = |name| message.get(name).and_then(Value::as_str);
    let minutes = || {
        let minutes = message.get("durationMinutes")?.as_f64()?;
        // The cast takes the nearest number there is, and the range is what counts.
        Some(minutes.clamp(1.0, 1440.0) as u32)
    };
    let read = match text("type")? {
        "presencePing" => FromViewer::Ping,
        "sessionRequest" => FromViewer::Request(Request {
            name: shown(text("userName")?, 128),
            role: shown(text("userRole").unwrap_or_default(), 64),
            reason: shown(text("reason")?, 256),
            minutes: minutes()?,
            requested_at: clock::read(text("requestedAt")?)?,
        }),
        "sessionRequestCancel" => FromViewer::RequestCancel,
        "sessionExtendCancel" => FromViewer::ExtendCancel,
        "sessionControlCancel" => FromViewer::ControlCancel,
        "webrtcAnswer" => {
            FromViewer::Answer(text("sdp").filter(|sdp| sdp.len() <= MAX_SDP)?.into())
        }
        "webrtcIceCandidate" => FromViewer::Candidate(Candidate {
            candidate: text("candidate")
                .filter(|text| text.len() <= MAX_CANDIDATE)?
                .into(),
            mid: text("sdpMid").map(|mid| mid.chars().take(64).collect()),
            line: message
                .get("sdpMLineIndex")
                .and_then(Value::as_u64)
                .and_then(|line| line.try_into().ok()),
        }),
        "sessionExtend" => FromViewer::Extend {
            minutes: minutes()?,
        },
        "controlRequest" => FromViewer::ControlRequest,
        "controlRelease" => FromViewer::ControlRelease,
        "sessionEnd" => FromViewer::End {
            by_viewer: text("reason") == Some("viewer_stopped"),
        },
        _ => return None,
    };
    let device = match message.get("targetDeviceId") {
        None | Some(Value::Null) => None,
        // One that is no text cannot be this device's.
        Some(device) => Some(device.as_str().unwrap_or_default().to_owned()),
    };
    Some((read, device))
}

/// Text from a viewer as a person may see it: cut, on one line, and without marks that hide or
/// reorder what is written.
fn shown(text: &str, most: usize) -> String {
    let hidden = |c: &char| {
        matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
    };
    let plain = |c: char| if c.is_control() { ' ' } else { c };
    let clean = text.chars().filter(|c| !hidden(c)).map(plain);
    clean.take(most).collect::<String>().trim().to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WheelUnit {
    Pixel,
    Line,
    Page,
}

/// Something the viewer did. Places are fractions of the picture, 0 to 1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Input {
    Move {
        x: f64,
        y: f64,
    },
    Button {
        button: Button,
        down: bool,
        x: f64,
        y: f64,
    },
    Wheel {
        dx: f64,
        dy: f64,
        unit: WheelUnit,
        x: f64,
        y: f64,
    },
    /// `code` as in KeyboardEvent.code; `key` is what the viewer's keyboard made of it.
    Key {
        code: String,
        key: Option<String>,
        down: bool,
    },
}

impl Input {
    /// Reads a message of the input channel, whether or not it counts now.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        read_input(bytes).map(|typed| typed.input)
    }
}

/// Input, and whether the viewer says that Super, or Ctrl and Alt, are held with it.
#[derive(Debug, PartialEq)]
pub(crate) struct Typed {
    pub input: Input,
    pub meta: bool,
    pub ctrl_alt: bool,
}

pub(crate) fn read_input(bytes: &[u8]) -> Option<Typed> {
    if bytes.len() > MAX_INPUT {
        return None;
    }
    // Numbers that are too large to be finite are no JSON to this parser.
    let message: Value = serde_json::from_slice(bytes).ok()?;
    let number = |name| message.get(name).and_then(Value::as_f64);
    let place = |name| number(name).map(|part| part.clamp(0.0, 1.0));
    let text = |name| message.get(name).and_then(Value::as_str);
    let held = |name| message.pointer(name).and_then(Value::as_bool) == Some(true);
    let kind = text("type")?;
    let input = match kind {
        "mouseMove" => Input::Move {
            x: place("x")?,
            y: place("y")?,
        },
        "mouseButton" => Input::Button {
            button: match text("button")? {
                "left" => Button::Left,
                "right" => Button::Right,
                "middle" => Button::Middle,
                _ => return None,
            },
            down: message.get("down")?.as_bool()?,
            x: place("x")?,
            y: place("y")?,
        },
        "wheel" => Input::Wheel {
            dx: number("dx")?,
            dy: number("dy")?,
            unit: match message.get("deltaMode")?.as_u64()? {
                0 => WheelUnit::Pixel,
                1 => WheelUnit::Line,
                2 => WheelUnit::Page,
                _ => return None,
            },
            x: place("x")?,
            y: place("y")?,
        },
        "keyDown" | "keyUp" => {
            let code = text("code")?;
            let good = (1..=MAX_CODE).contains(&code.len())
                && code.bytes().all(|b| b.is_ascii_alphanumeric());
            Input::Key {
                code: good.then(|| code.to_owned())?,
                key: text("key")
                    .filter(|key| key.len() <= MAX_CODE)
                    .map(str::to_owned),
                down: kind == "keyDown",
            }
        }
        _ => return None,
    };
    Some(Typed {
        input,
        meta: held("/modifiers/meta"),
        ctrl_alt: held("/modifiers/ctrl") && held("/modifiers/alt"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(value: Value) -> Option<(FromViewer, Option<String>)> {
        read(value.to_string().as_bytes())
    }

    #[test]
    fn a_request_is_cut_and_cleaned() {
        let request = |change: Value| {
            let mut all = json!({"type": "sessionRequest", "userName": "Ann", "reason": "help",
                "durationMinutes": 30, "requestedAt": "2027-01-01T00:00:00.000Z"});
            for (name, value) in change.as_object().unwrap() {
                all[name] = value.clone();
            }
            message(all)
        };
        let good = |change| match request(change) {
            Some((FromViewer::Request(request), _)) => request,
            other => panic!("{other:?}"),
        };
        let long = "\u{e4}".repeat(5000);
        let cut = good(json!({"userName": long, "userRole": long, "reason": long}));
        let lengths = [&cut.name, &cut.role, &cut.reason].map(|text| text.chars().count());
        assert_eq!(lengths, [128, 64, 256]);
        let name = good(json!({"userName": "\u{202e}nnA\n\u{200b}Allow"})).name;
        assert_eq!(name, "nnA Allow");
        for (minutes, held) in [
            (json!(0), 1),
            (json!(-5), 1),
            (json!(1e300), 1440),
            (json!(2.9), 2),
        ] {
            assert_eq!(good(json!({"durationMinutes": minutes})).minutes, held);
        }
        for wrong in [
            json!({"userName": null}),
            json!({"reason": 5}),
            json!({"durationMinutes": "30"}),
            json!({"requestedAt": "yesterday"}),
        ] {
            assert_eq!(request(wrong), None);
        }
        assert_eq!(
            request(json!({"targetDeviceId": 7})).unwrap().1,
            Some(String::new())
        );
        assert_eq!(request(json!({"targetDeviceId": null})).unwrap().1, None);
    }

    #[test]
    fn input_has_all_its_fields_and_only_finite_numbers() {
        let input = |text: &str| read_input(text.as_bytes()).map(|typed| typed.input);
        assert_eq!(
            input(r#"{"type":"mouseMove","x":-3,"y":0.5}"#),
            Some(Input::Move { x: 0.0, y: 0.5 })
        );
        for wrong in [
            r#"{"type":"mouseMove","x":0.5}"#,
            r#"{"type":"mouseMove","x":1e999,"y":0}"#,
            r#"{"type":"mouseMove","x":NaN,"y":0}"#,
            r#"{"type":"mouseButton","button":"fourth","down":true,"x":0,"y":0}"#,
            r#"{"type":"mouseButton","button":"left","x":0,"y":0}"#,
            r#"{"type":"wheel","dx":0,"dy":1,"deltaMode":3,"x":0,"y":0}"#,
            r#"{"type":"keyDown","code":""}"#,
            r#"{"type":"keyDown","code":"../../x"}"#,
            r#"{"type":"keyDown"}"#,
            "[]",
        ] {
            assert_eq!(input(wrong), None, "{wrong}");
        }
        let long = format!(
            r#"{{"type":"mouseMove","x":0,"y":0,"z":"{}"}}"#,
            "z".repeat(4096)
        );
        assert_eq!(input(&long), None);
    }
}
