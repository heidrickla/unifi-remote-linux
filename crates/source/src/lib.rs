//! What a screen source is told and what it answers, and how the two travel between the service and
//! the desktop helper. A source is a console the agent draws or the signed-in user's desktop, and
//! the service holds one end of a socket to either.
//!
//! On the socket each message is a 4-byte big-endian length, one kind byte, and the payload. The
//! length counts the kind byte and the payload.

mod view;

use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    time::Duration,
};
pub use view::View;

/// The largest message either side accepts: a keyframe of a large desktop fits well inside.
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;

/// A picture that stands still goes out again this often, as a frame that changes nothing. Site Manager's
/// page takes a pause of a few seconds for a lost connection, and after 20 it leaves and connects anew
/// (seen 2026-12-22). The vendor's agent never pauses for longer than this.
pub const SHOW_AGAIN: Duration = Duration::from_millis(200);

const COMMAND: u8 = 1;
const EVENT: u8 = 2;
const FRAME: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// How the picture is encoded. Every source knows H.264 constrained baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Codec {
    /// H.264 constrained baseline.
    #[default]
    H264,
    /// H.264 constrained high.
    H264High,
    /// H.265 main.
    H265,
    /// AV1 main.
    Av1,
}

/// From the service to a source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Command {
    /// The first command. `control` false means input commands will not come.
    Start {
        control: bool,
        clipboard: bool,
        /// One of those `Codecs` listed.
        #[serde(default)]
        codec: Codec,
    },
    /// Encode at this rate from now on.
    Target {
        bitrate: u32,
        frame_rate: u32,
    },
    /// The viewer's window in pixels, or `None` when unknown.
    Viewport {
        size: Option<(u32, u32)>,
    },
    /// Send a keyframe as soon as possible.
    Keyframe,
    /// Fractions of the picture, 0 to 1.
    PointerMove {
        x: f64,
        y: f64,
    },
    PointerButton {
        button: Button,
        down: bool,
    },
    /// 120 a notch; positive `dy` scrolls down.
    Wheel {
        dx: i32,
        dy: i32,
    },
    /// A W3C `KeyboardEvent.code` name. `caps_lock` is the viewer's lock state when it sent one.
    Key {
        code: String,
        down: bool,
        caps_lock: Option<bool>,
    },
    Text {
        text: String,
    },
    /// Put this text on the clipboard.
    SetClipboard {
        text: String,
    },
    CtrlAltDel,
    /// Show the next monitor, or all of them after the last, and say so with `View`. A source with one
    /// screen does nothing.
    NextView,
    /// Release every key and button and end. The source closes its side when done.
    Stop,
}

/// From a source to the service.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    /// What this source can encode, found by trying. It may come before `Start` was sent. A source
    /// that never says so has only H.264 constrained baseline.
    Codecs {
        codecs: Vec<Codec>,
    },
    /// The picture works; `input` says whether keys and pointer do. `encoder` names what encodes it,
    /// for the journal.
    Ready {
        width: u32,
        height: u32,
        input: bool,
        #[serde(default)]
        codec: Codec,
        #[serde(default)]
        encoder: String,
    },
    Resized {
        width: u32,
        height: u32,
    },
    /// Text copied on this side.
    Clipboard {
        text: String,
    },
    CtrlAltDel {
        shown: bool,
    },
    /// What `NextView` led to, for the next source of the session to start with.
    View {
        view: View,
    },
    /// The source ended by itself: the user logged out, or the login shell exited.
    Ended {
        reason: String,
    },
    /// The source cannot go on. `code` is letters and digits, for the relay's status detail.
    Failed {
        code: String,
        message: String,
    },
}

/// One encoded picture in the codec `Ready` named: an H.264 or H.265 access unit in Annex B form, or an
/// AV1 temporal unit in the low-overhead format. A keyframe carries its parameter sets: SPS and PPS,
/// with VPS for H.265, or the sequence header for AV1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub keyframe: bool,
    /// Microseconds on the source's own steady clock.
    pub at: u64,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FromSource {
    Event(Event),
    Frame(Frame),
}

pub fn write_command(to: &mut impl Write, command: &Command) -> io::Result<()> {
    write(to, COMMAND, &serde_json::to_vec(command)?)
}

pub fn write_event(to: &mut impl Write, event: &Event) -> io::Result<()> {
    write(to, EVENT, &serde_json::to_vec(event)?)
}

pub fn write_frame(to: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let mut body = Vec::with_capacity(9 + frame.data.len());
    body.push(u8::from(frame.keyframe));
    body.extend_from_slice(&frame.at.to_be_bytes());
    body.extend_from_slice(&frame.data);
    write(to, FRAME, &body)
}

/// The next command, or `None` when the service closed the socket between messages.
pub fn read_command(from: &mut impl Read) -> io::Result<Option<Command>> {
    match read(from)? {
        None => Ok(None),
        Some((COMMAND, body)) => Ok(Some(serde_json::from_slice(&body)?)),
        Some((kind, _)) => Err(invalid(format!("kind {kind} is not a command"))),
    }
}

/// The next event or frame, or `None` when the source closed the socket between messages.
pub fn read_from_source(from: &mut impl Read) -> io::Result<Option<FromSource>> {
    match read(from)? {
        None => Ok(None),
        Some((EVENT, body)) => Ok(Some(FromSource::Event(serde_json::from_slice(&body)?))),
        Some((FRAME, body)) => {
            let (head, data) = body
                .split_at_checked(9)
                .ok_or_else(|| invalid("a frame without its header".into()))?;
            let mut at = [0; 8];
            at.copy_from_slice(&head[1..]);
            Ok(Some(FromSource::Frame(Frame {
                keyframe: head[0] != 0,
                at: u64::from_be_bytes(at),
                data: data.to_vec(),
            })))
        }
        Some((kind, _)) => Err(invalid(format!("kind {kind} is not from a source"))),
    }
}

fn write(to: &mut impl Write, kind: u8, body: &[u8]) -> io::Result<()> {
    let length = body.len() + 1;
    if length > MAX_MESSAGE {
        return Err(invalid(format!("a message of {length} bytes")));
    }
    let mut out = Vec::with_capacity(4 + length);
    out.extend_from_slice(&(length as u32).to_be_bytes());
    out.push(kind);
    out.extend_from_slice(body);
    to.write_all(&out)?;
    to.flush()
}

fn read(from: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut length = [0; 4];
    // A clean end is only an end before the first byte.
    loop {
        match from.read(&mut length[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    from.read_exact(&mut length[1..])?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_MESSAGE {
        return Err(invalid(format!("a message of {length} bytes")));
    }
    let mut kind = [0];
    from.read_exact(&mut kind)?;
    let mut body = vec![0; length - 1];
    from.read_exact(&mut body)?;
    Ok(Some((kind[0], body)))
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_come_back_as_they_went() {
        let mut wire = Vec::new();
        let frame = Frame {
            keyframe: true,
            at: 1 << 40,
            data: vec![0, 0, 0, 1, 0x67],
        };
        let event = Event::Ready {
            width: 1920,
            height: 1080,
            input: true,
            codec: Codec::H265,
            encoder: "nvh265enc".into(),
        };
        write_event(&mut wire, &event).unwrap();
        write_frame(&mut wire, &frame).unwrap();
        let mut from = wire.as_slice();
        assert_eq!(
            read_from_source(&mut from).unwrap(),
            Some(FromSource::Event(event))
        );
        assert_eq!(
            read_from_source(&mut from).unwrap(),
            Some(FromSource::Frame(frame))
        );
        assert_eq!(read_from_source(&mut from).unwrap(), None);

        let key = Command::Key {
            code: "KeyA".into(),
            down: true,
            caps_lock: None,
        };
        let mut wire = Vec::new();
        write_command(&mut wire, &key).unwrap();
        assert_eq!(read_command(&mut wire.as_slice()).unwrap(), Some(key));
        assert!(read_from_source(&mut wire.as_slice()).is_err());
    }

    #[test]
    fn a_message_without_a_codec_means_constrained_baseline() {
        let start = r#"{"type":"start","control":true,"clipboard":false}"#;
        assert_eq!(
            serde_json::from_str::<Command>(start).unwrap(),
            Command::Start {
                control: true,
                clipboard: false,
                codec: Codec::H264,
            }
        );
        let ready = r#"{"type":"ready","width":800,"height":600,"input":true}"#;
        assert_eq!(
            serde_json::from_str::<Event>(ready).unwrap(),
            Event::Ready {
                width: 800,
                height: 600,
                input: true,
                codec: Codec::H264,
                encoder: String::new(),
            }
        );
        let codecs = Event::Codecs {
            codecs: vec![Codec::H264, Codec::H264High, Codec::Av1],
        };
        assert_eq!(
            serde_json::to_string(&codecs).unwrap(),
            r#"{"type":"codecs","codecs":["h264","h264High","av1"]}"#
        );
    }

    #[test]
    fn a_cut_or_oversized_message_is_an_error() {
        let mut wire = Vec::new();
        write_command(&mut wire, &Command::Keyframe).unwrap();
        assert!(read_command(&mut &wire[..wire.len() - 1]).is_err());
        assert!(read_command(&mut &wire[..2]).is_err());
        assert!(read_command(&mut &[0xff, 0xff, 0xff, 0xff, 1][..]).is_err());
        assert!(read_command(&mut &[0, 0, 0, 0][..]).is_err());
    }
}
