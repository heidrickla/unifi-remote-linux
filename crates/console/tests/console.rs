//! A console driven over its socket, with its frames decoded again.

use console::{Program, start};
use openh264::{decoder::Decoder, formats::YUVSource};
use source::{Button, Codec, Command, Event, FromSource, read_from_source, write_command};
use std::{
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

struct Viewer {
    socket: UnixStream,
    decoder: Decoder,
    size: (usize, usize),
    luma: Vec<u8>,
    frames: usize,
    /// Of all frames together.
    bytes: usize,
    events: Vec<Event>,
}

impl Viewer {
    fn new(script: &str) -> Self {
        let command = ["/bin/sh", "-c", script].map(str::to_owned).to_vec();
        let socket = start(Program::Other(command)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut viewer = Self {
            socket,
            decoder: Decoder::new().unwrap(),
            size: (0, 0),
            luma: Vec::new(),
            frames: 0,
            bytes: 0,
            events: Vec::new(),
        };
        viewer.send(Command::Start {
            control: true,
            clipboard: true,
            codec: Codec::H264,
        });
        viewer
    }

    fn send(&mut self, command: Command) {
        write_command(&mut self.socket, &command).unwrap();
    }

    fn key(&mut self, code: &str) {
        for down in [true, false] {
            self.send(Command::Key {
                code: code.into(),
                down,
                caps_lock: None,
            });
        }
    }

    /// Reads until the condition holds; false when it did not within ten seconds.
    fn until(&mut self, done: impl Fn(&Self) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            if Instant::now() > end || !self.read() {
                return done(self);
            }
        }
        true
    }

    fn read(&mut self) -> bool {
        // The timeout only ever strikes between messages: they are written whole.
        match read_from_source(&mut self.socket) {
            Ok(Some(FromSource::Event(event))) => self.events.push(event),
            Ok(Some(FromSource::Frame(frame))) => {
                let picture = self.decoder.decode(&frame.data).unwrap().unwrap();
                self.size = picture.dimensions();
                let stride = picture.strides().0;
                self.luma = picture
                    .y()
                    .chunks(stride)
                    .take(self.size.1)
                    .flat_map(|row| &row[..self.size.0])
                    .copied()
                    .collect();
                self.frames += 1;
                self.bytes += frame.data.len();
            }
            Ok(None) => return false,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("{error}"),
        }
        true
    }

    /// Reads until the picture has not changed for a while.
    fn quiet(&mut self) {
        let mut since = Instant::now();
        let mut luma = self.luma.clone();
        while since.elapsed() < Duration::from_millis(300) {
            self.read();
            if self.luma != luma {
                luma.clone_from(&self.luma);
                since = Instant::now();
            }
        }
    }

    fn ended(&self) -> bool {
        self.events.iter().any(|e| matches!(e, Event::Ended { .. }))
    }

    /// Whether the middle of the picture is this bright.
    fn middle(&self, luma: u8) -> bool {
        let (width, height) = self.size;
        self.luma
            .get(height / 2 * width + width / 2)
            .is_some_and(|y| y.abs_diff(luma) < 4)
    }
}

#[test]
fn what_is_typed_reaches_the_program_and_the_picture() {
    let mut viewer = Viewer::new(
        r#"read line; [ "$line" = "Hi there" ] && printf '\033[?25l\033[48;2;255;255;255m\033[2J'; sleep 20"#,
    );
    assert!(viewer.until(|v| v.frames > 0));
    viewer.send(Command::Text {
        text: "Hi the".into(),
    });
    viewer.key("KeyR");
    viewer.key("KeyE");
    viewer.key("Enter");
    assert!(
        viewer.until(|v| v.middle(235)),
        "the screen did not turn white"
    );
}

#[test]
fn an_idle_console_keeps_sending_frames_that_cost_little() {
    let mut viewer = Viewer::new("echo ready; sleep 30");
    assert!(viewer.until(|v| v.frames > 0));
    viewer.quiet();
    let (luma, frames, bytes) = (viewer.luma.clone(), viewer.frames, viewer.bytes);
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        viewer.read();
    }
    let (frames, bytes) = (viewer.frames - frames, viewer.bytes - bytes);
    assert!((20..=26).contains(&frames), "{frames}");
    assert!(bytes < 5000, "{bytes}");
    assert_eq!(viewer.luma, luma);
}

#[test]
fn the_terminal_follows_the_window() {
    let mut viewer = Viewer::new(
        r#"trap 'set -- $(stty size); [ "$2" = 80 ] && printf "\033[?25l\033[47;107m\033[2J"' WINCH; while :; do sleep 0.05; done"#,
    );
    assert!(viewer.until(|v| v.frames > 0));
    viewer.send(Command::Viewport {
        size: Some((641, 401)),
    });
    assert!(viewer.until(|v| v.size == (640, 400) && v.middle(235)));
    assert!(viewer.events.contains(&Event::Resized {
        width: 640,
        height: 400
    }));
}

#[test]
fn a_paste_is_bracketed_when_the_program_asks() {
    // The paste arrives as ESC [200~ two lines ESC [201~, sixteen bytes and no carriage return.
    let mut viewer = Viewer::new(
        r#"stty raw -echo; printf '\033[?2004h.'; got=$(head -c 15 | od -An -tx1 | tr -d ' \n'); [ "$got" = 1b5b3230307e610a621b5b3230317e ] && printf '\033[?25l\033[107m\033[2J'; sleep 20"#,
    );
    assert!(viewer.until(|v| v.frames > 0));
    viewer.quiet();
    viewer.send(Command::SetClipboard {
        text: "a\n\x1bb".into(),
    });
    viewer.send(Command::Key {
        code: "ShiftLeft".into(),
        down: true,
        caps_lock: None,
    });
    viewer.key("Insert");
    assert!(viewer.until(|v| v.middle(235)));
}

#[test]
fn a_selection_is_copied() {
    let mut viewer = Viewer::new("printf 'pick this out'; sleep 20");
    assert!(viewer.until(|v| v.frames > 0));
    viewer.quiet();
    let (width, height) = viewer.size;
    // Cells are 10 by 20 in the first window: "this" is columns 5 to 8.
    let at = |x: f64| Command::PointerMove {
        x: x / width as f64,
        y: 10.0 / height as f64,
    };
    let button = |down| Command::PointerButton {
        button: Button::Left,
        down,
    };
    for command in [at(51.0), button(true), at(88.0), button(false)] {
        viewer.send(command);
    }
    let copied = Event::Clipboard {
        text: "this".into(),
    };
    assert!(viewer.until(|v| v.events.contains(&copied)));
}

#[test]
fn the_wheel_shows_what_scrolled_away() {
    let mut viewer = Viewer::new(
        r#"printf '\033[?25l\033[107m\033[2J\033[0m'; i=0; while [ $i -lt 300 ]; do echo; i=$((i+1)); done; sleep 20"#,
    );
    assert!(viewer.until(|v| v.frames > 0));
    viewer.quiet();
    assert!(!viewer.middle(235));
    for _ in 0..12 {
        viewer.send(Command::Wheel { dx: 0, dy: -1200 });
    }
    assert!(viewer.until(|v| v.middle(235)));
}

#[test]
fn the_session_ends_with_the_program_and_the_program_with_the_session() {
    let mut viewer = Viewer::new("exit 0");
    assert!(viewer.until(Viewer::ended));

    let mark = std::env::temp_dir().join(format!("console-hangup-{}", std::process::id()));
    let _ = std::fs::remove_file(&mark);
    let script = format!(
        "trap 'echo > {}; exit' HUP; echo ready; while :; do sleep 0.05; done",
        mark.display()
    );
    let mut viewer = Viewer::new(&script);
    assert!(viewer.until(|v| v.frames > 0));
    viewer.quiet();
    viewer.send(Command::Stop);
    while viewer.read() {}
    assert!(mark.exists(), "the program was not hung up");
    std::fs::remove_file(&mark).unwrap();
}

#[test]
fn a_held_key_repeats_until_it_is_released() {
    let mut viewer = Viewer::new(
        r#"stty raw -echo; echo; head -c 8 >/dev/null; printf '\033[?25l\033[107m\033[2J'; sleep 20"#,
    );
    assert!(viewer.until(|v| v.frames > 0));
    viewer.send(Command::Key {
        code: "KeyA".into(),
        down: true,
        caps_lock: None,
    });
    assert!(viewer.until(|v| v.middle(235)));
}

#[test]
fn a_flood_neither_stops_the_picture_nor_the_keys() {
    let mut viewer = Viewer::new("trap 'exit 0' INT; while :; do echo flood; done");
    assert!(viewer.until(|v| v.frames > 5));
    viewer.send(Command::Key {
        code: "ControlLeft".into(),
        down: true,
        caps_lock: None,
    });
    viewer.key("KeyC");
    assert!(viewer.until(Viewer::ended));
}
