//! The console source: a login on a pseudo-terminal, drawn and encoded here, so a machine without
//! any graphics can be used from a browser.

mod boxes;
mod encoder;
mod font;
mod keys;
mod picture;
mod pty;

pub use pty::Program;

use alacritty_terminal::{
    Term,
    event::{Event as TermEvent, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Point, Side},
    selection::{Selection, SelectionType},
    term::{Config, TermMode, viewport_to_point},
    vte::ansi::{Processor, StdSyncHandler},
};
use encoder::Encoder;
use keys::{Keyboard, Press};
use picture::{Picture, default_colour};
use pty::Terminal;
use source::{
    Button, Codec, Command, Event, Frame, SHOW_AGAIN, read_command, write_event, write_frame,
};
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel},
    thread,
    time::{Duration, Instant},
};

/// The reasons a console gives when its program ended by itself: well, or with an error.
pub const FINISHED: &str = "finished";
pub const FAILED: &str = "failed";

const SCROLLBACK: usize = 10_000;
/// The picture until the viewer says how large its window is.
const FIRST_WINDOW: (u32, u32) = (1280, 720);
const FIRST_TARGET: (u32, u32) = (4_000_000, 30);
/// A program draws a screen in several writes: wait for a pause this long, but not for ever.
const QUIET: Duration = Duration::from_millis(1);
const PATIENCE: Duration = Duration::from_millis(8);
/// A window being dragged changes size all the time.
const RESIZE_EVERY: Duration = Duration::from_millis(250);
const REPEAT_AFTER: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(33);
/// How often to look whether the program ended, and whether a closed terminal is open again.
const LOOK_EVERY: Duration = Duration::from_millis(500);
const REOPEN_AFTER: Duration = Duration::from_millis(20);

/// Starts a console and gives the service's end of its socket.
pub fn start(program: Program) -> io::Result<UnixStream> {
    let (service, own) = UnixStream::pair()?;
    thread::Builder::new()
        .name("console".into())
        .spawn(move || {
            if let Err(error) = run(&own, &program) {
                log::warn!("console: {error}");
                let failed = Event::Failed {
                    code: "captureUnavailable".into(),
                    message: error.to_string(),
                };
                // The service may be gone already, and then nobody needs to know.
                let _ = write_event(&mut &own, &failed);
            }
            let _ = own.shutdown(Shutdown::Both);
        })?;
    Ok(service)
}

enum Wake {
    Command(Command),
    ServiceGone,
    Output(Vec<u8>),
    /// Nothing has the terminal open. `login` does this for a moment when it starts.
    HungUp,
}

fn run(mut socket: &UnixStream, program: &Program) -> io::Result<()> {
    let Some(Command::Start {
        control, clipboard, ..
    }) = read_command(&mut socket)?
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the first command is not start",
        ));
    };
    // Bounded, so a program that prints without end waits for the picture.
    let (wakes, inbox) = sync_channel(64);
    let commands = socket.try_clone()?;
    let sender = wakes.clone();
    thread::spawn(move || forward_commands(commands, &sender));
    Console::new(socket, program, wakes, control, clipboard)?.serve(&inbox)
}

fn forward_commands(mut socket: UnixStream, to: &SyncSender<Wake>) {
    loop {
        let wake = match read_command(&mut socket) {
            Ok(Some(command)) => Wake::Command(command),
            Ok(None) => Wake::ServiceGone,
            Err(error) => {
                log::warn!("console: reading a command: {error}");
                Wake::ServiceGone
            }
        };
        let last = matches!(wake, Wake::ServiceGone);
        if to.send(wake).is_err() || last {
            return;
        }
    }
}

fn forward_output(mut terminal: impl Read, to: &SyncSender<Wake>) {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        match terminal.read(&mut buffer) {
            Ok(n) if n > 0 => {
                if to.send(Wake::Output(buffer[..n].into())).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            _ => {
                let _ = to.send(Wake::HungUp);
                return;
            }
        }
    }
}

/// Passes on what the terminal emulator asks for while it reads output.
struct Asks(Sender<TermEvent>);

impl EventListener for Asks {
    fn send_event(&self, event: TermEvent) {
        let _ = self.0.send(event);
    }
}

struct Size {
    columns: usize,
    lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

struct Console<'a> {
    socket: &'a UnixStream,
    started: Instant,
    control: bool,
    clipboard_allowed: bool,

    terminal: Terminal,
    /// Written by a thread of its own: a program that does not read must not stop the picture.
    typed: Sender<Vec<u8>>,
    wakes: SyncSender<Wake>,
    reopen_at: Option<Instant>,

    term: Term<Asks>,
    asks: Receiver<TermEvent>,
    parser: Processor<StdSyncHandler>,

    picture: Picture,
    encoder: Encoder,
    /// When the oldest and the newest change not yet drawn arrived.
    changed: Option<(Instant, Instant)>,
    /// When the last frame went out.
    shown: Option<Instant>,
    keyframe: bool,
    window: Option<(u32, u32)>,
    resized_at: Option<Instant>,

    keyboard: Keyboard,
    /// The key being held and when it types again.
    repeat: Option<(String, Instant)>,
    pointer: Pointer,
    clipboard: String,
}

#[derive(Default)]
struct Pointer {
    column: usize,
    line: usize,
    right_half: bool,
    held: Option<Button>,
    /// Wheel movement not yet used, 120 a notch.
    wheel: i32,
}

impl<'a> Console<'a> {
    fn new(
        socket: &'a UnixStream,
        program: &Program,
        wakes: SyncSender<Wake>,
        control: bool,
        clipboard_allowed: bool,
    ) -> io::Result<Self> {
        let picture = Picture::new(FIRST_WINDOW).ok_or_else(|| failure("no font"))?;
        let encoder = Encoder::new(FIRST_TARGET.0, FIRST_TARGET.1).map_err(failure)?;
        let terminal = Terminal::start(program, picture.columns, picture.lines)?;
        let (typed, to_type) = channel::<Vec<u8>>();
        let mut writer = terminal.handle()?;
        thread::spawn(move || {
            for bytes in to_type {
                if writer.write_all(&bytes).is_err() {
                    log::debug!("console: the terminal took no input");
                }
            }
        });
        let (asks_to, asks) = channel();
        let config = Config {
            scrolling_history: SCROLLBACK,
            ..Config::default()
        };
        let size = Size {
            columns: picture.columns,
            lines: picture.lines,
        };
        let now = Instant::now();
        let console = Self {
            socket,
            started: now,
            control,
            clipboard_allowed,
            terminal,
            typed,
            wakes,
            reopen_at: Some(now),
            term: Term::new(config, &size, Asks(asks_to)),
            asks,
            parser: Processor::new(),
            picture,
            encoder,
            changed: Some((now, now)),
            shown: None,
            keyframe: true,
            window: None,
            resized_at: None,
            keyboard: Keyboard::default(),
            repeat: None,
            pointer: Pointer::default(),
            clipboard: String::new(),
        };
        let (width, height) = console.picture.size();
        console.tell(&Event::Ready {
            width,
            height,
            input: control,
            codec: Codec::H264,
            encoder: "OpenH264".into(),
        })?;
        Ok(console)
    }

    fn serve(mut self, inbox: &Receiver<Wake>) -> io::Result<()> {
        loop {
            let now = Instant::now();
            let mut wake = match inbox.recv_timeout(self.next_due(now) - now) {
                Ok(wake) => Some(wake),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            while let Some(what) = wake {
                match what {
                    Wake::Command(Command::Stop) | Wake::ServiceGone => return Ok(()),
                    Wake::Command(command) => self.command(command)?,
                    Wake::Output(bytes) => self.output(&bytes)?,
                    Wake::HungUp => self.reopen_at = Some(Instant::now() + REOPEN_AFTER),
                }
                // A flood of output must not keep the picture from being drawn.
                wake = if self.frame_due() <= Some(Instant::now()) {
                    None
                } else {
                    inbox.try_recv().ok()
                };
            }
            self.timers()?;
            if let Some(well) = self.terminal.ended() {
                while let Ok(Wake::Output(bytes)) = inbox.recv_timeout(REOPEN_AFTER) {
                    self.output(&bytes)?;
                }
                self.frame()?;
                return self.tell(&Event::Ended {
                    reason: if well { FINISHED } else { FAILED }.into(),
                });
            }
            if self.frame_due().is_some_and(|due| due <= Instant::now()) {
                self.frame()?;
            }
        }
    }

    fn next_due(&self, now: Instant) -> Instant {
        [
            self.frame_due(),
            self.resize_due(),
            self.repeat.as_ref().map(|(_, at)| *at),
            self.parser.sync_timeout().sync_timeout(),
            self.reopen_at,
        ]
        .into_iter()
        .flatten()
        .fold(now + LOOK_EVERY, Instant::min)
        .max(now)
    }

    fn timers(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let past = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        if past(self.reopen_at) && self.terminal.ended().is_none() {
            self.reopen_at = None;
            let (terminal, wakes) = (self.terminal.handle()?, self.wakes.clone());
            thread::spawn(move || forward_output(terminal, &wakes));
        }
        if past(self.parser.sync_timeout().sync_timeout()) {
            self.parser.stop_sync(&mut self.term);
            self.mark_changed();
        }
        if past(self.resize_due()) {
            self.resize()?;
        }
        if past(self.repeat.as_ref().map(|(_, at)| *at))
            && let Some((code, _)) = self.repeat.take()
        {
            let press = self
                .keyboard
                .meaning(&code, self.mode(TermMode::APP_CURSOR));
            self.press(press);
            self.repeat = Some((code, now + REPEAT_EVERY));
        }
        Ok(())
    }

    // The picture

    fn mark_changed(&mut self) {
        let now = Instant::now();
        let first = self.changed.map_or(now, |(first, _)| first);
        self.changed = Some((first, now));
    }

    fn frame_due(&self) -> Option<Instant> {
        let settled = self
            .changed
            .map(|(first, last)| (last + QUIET).min(first + PATIENCE));
        let due = if self.keyframe {
            Some(settled.unwrap_or(self.started))
        } else {
            let again = self.shown.map(|at| at + SHOW_AGAIN);
            settled.into_iter().chain(again).min()
        };
        due.map(|due| due.max(self.encoder.free_at()))
    }

    fn frame(&mut self) -> io::Result<()> {
        self.changed = None;
        let changed = self.picture.update(&self.term);
        let still = self.shown.is_some_and(|at| at.elapsed() < SHOW_AGAIN);
        if !changed && !self.keyframe && still {
            return Ok(());
        }
        if std::mem::take(&mut self.keyframe) {
            self.encoder.keyframe();
        }
        self.shown = Some(Instant::now());
        let encoded = self.encoder.encode(&self.picture).map_err(failure)?;
        let Some(encoded) = encoded else {
            return Ok(());
        };
        write_frame(
            &mut self.socket,
            &Frame {
                keyframe: encoded.keyframe,
                at: self.started.elapsed().as_micros() as u64,
                data: encoded.data,
            },
        )
    }

    fn resize_due(&self) -> Option<Instant> {
        self.window?;
        Some(self.resized_at.map_or(self.started, |at| at + RESIZE_EVERY))
    }

    fn resize(&mut self) -> io::Result<()> {
        let Some(window) = self.window.take() else {
            return Ok(());
        };
        let picture = Picture::new(window).ok_or_else(|| failure("no font"))?;
        if picture.size() == self.picture.size() {
            return Ok(());
        }
        self.resized_at = Some(Instant::now());
        let (columns, lines) = (picture.columns, picture.lines);
        self.picture = picture;
        self.term.resize(Size { columns, lines });
        self.terminal.resize(columns, lines)?;
        self.keyframe = true;
        self.mark_changed();
        let (width, height) = self.picture.size();
        self.tell(&Event::Resized { width, height })
    }

    // The program's side

    fn output(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.parser.advance(&mut self.term, bytes);
        self.mark_changed();
        while let Ok(ask) = self.asks.try_recv() {
            match ask {
                TermEvent::PtyWrite(text) => self.send(text),
                TermEvent::ColorRequest(index, answer) => {
                    let colour = self.term.colors()[index];
                    self.send(answer(colour.unwrap_or_else(|| default_colour(index))));
                }
                TermEvent::TextAreaSizeRequest(answer) => {
                    let (width, height) = self.picture.size();
                    let (columns, lines) = (self.picture.columns, self.picture.lines);
                    self.send(answer(WindowSize {
                        num_lines: lines as u16,
                        num_cols: columns as u16,
                        cell_width: (width as usize / columns) as u16,
                        cell_height: (height as usize / lines) as u16,
                    }));
                }
                TermEvent::ClipboardStore(_, text) => self.copy(text)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn mode(&self, mode: TermMode) -> bool {
        self.term.mode().intersects(mode)
    }

    fn send(&self, bytes: impl Into<Vec<u8>>) {
        // The writer is gone only when the console is ending.
        let _ = self.typed.send(bytes.into());
    }

    fn tell(&self, event: &Event) -> io::Result<()> {
        write_event(&mut &*self.socket, event)
    }

    // The viewer's side

    fn command(&mut self, command: Command) -> io::Result<()> {
        match command {
            Command::Target {
                bitrate,
                frame_rate,
            } => {
                self.encoder.target(bitrate, frame_rate).map_err(failure)?;
            }
            Command::Viewport { size } => self.window = size.or(self.window),
            Command::Keyframe => self.keyframe = true,
            Command::CtrlAltDel => self.tell(&Event::CtrlAltDel { shown: false })?,
            // There is one screen.
            Command::NextView => {}
            // Handled where the loop ends.
            Command::Start { .. } | Command::Stop => {}
            _ if !self.control => {}
            Command::PointerMove { x, y } => self.pointer_move(x, y),
            Command::PointerButton { button, down } => self.pointer_button(button, down)?,
            Command::Wheel { dy, .. } => self.wheel(dy),
            Command::Key {
                code,
                down,
                caps_lock,
            } => self.key(code, down, caps_lock),
            Command::Text { text } => self.type_in(typed_text(&text)),
            Command::SetClipboard { text } => {
                if self.clipboard_allowed {
                    self.clipboard = text;
                }
            }
        }
        Ok(())
    }

    fn key(&mut self, code: String, down: bool, caps_lock: Option<bool>) {
        if !down {
            self.keyboard.release(&code);
            self.repeat.take_if(|(held, _)| *held == code);
            return;
        }
        let application = self.mode(TermMode::APP_CURSOR);
        let press = self.keyboard.press(&code, caps_lock, application);
        if press != Press::Nothing {
            self.press(press);
            self.repeat = Some((code, Instant::now() + REPEAT_AFTER));
        }
    }

    fn press(&mut self, press: Press) {
        match press {
            Press::Bytes(bytes) => self.type_in(bytes),
            Press::Paste => self.paste(),
            Press::PageUp => self.scroll(Scroll::PageUp),
            Press::PageDown => self.scroll(Scroll::PageDown),
            Press::Nothing => {}
        }
    }

    fn type_in(&mut self, bytes: Vec<u8>) {
        self.term.selection = None;
        self.scroll(Scroll::Bottom);
        self.send(bytes);
    }

    fn paste(&mut self) {
        let text = &self.clipboard;
        let bytes = if self.mode(TermMode::BRACKETED_PASTE) {
            // Without its escapes the text cannot end the paste early.
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
        } else {
            typed_text(text)
        };
        self.type_in(bytes);
    }

    fn copy(&mut self, text: String) -> io::Result<()> {
        if !self.clipboard_allowed || text.is_empty() {
            return Ok(());
        }
        self.clipboard.clone_from(&text);
        self.tell(&Event::Clipboard { text })
    }

    fn scroll(&mut self, scroll: Scroll) {
        self.term.scroll_display(scroll);
        self.mark_changed();
    }

    fn pointer_move(&mut self, x: f64, y: f64) {
        let (column, line, right_half) = self.picture.cell_at(x, y);
        let moved = (column, line) != (self.pointer.column, self.pointer.line);
        self.pointer.column = column;
        self.pointer.line = line;
        self.pointer.right_half = right_half;
        let held = self.pointer.held;
        let reported =
            self.mode(TermMode::MOUSE_MOTION) || held.is_some() && self.mode(TermMode::MOUSE_DRAG);
        if reported {
            if moved {
                self.report(32 + held.map_or(3, button_code), true);
            }
        } else if held == Some(Button::Left) {
            let (point, side) = self.pointed();
            if let Some(selection) = &mut self.term.selection {
                selection.update(point, side);
                self.mark_changed();
            }
        }
    }

    fn pointer_button(&mut self, button: Button, down: bool) -> io::Result<()> {
        self.pointer.held = down.then_some(button);
        if self.mode(TermMode::MOUSE_MODE) {
            self.report(button_code(button), down);
            return Ok(());
        }
        match (button, down) {
            (Button::Left, true) => {
                let (point, side) = self.pointed();
                self.term.selection = Some(Selection::new(SelectionType::Simple, point, side));
                self.mark_changed();
            }
            (Button::Left, false) => {
                if let Some(text) = self.term.selection_to_string() {
                    self.copy(text)?;
                }
            }
            (Button::Middle | Button::Right, true) => self.paste(),
            _ => {}
        }
        Ok(())
    }

    fn pointed(&self) -> (Point, Side) {
        let point = Point::new(self.pointer.line, Column(self.pointer.column));
        let side = if self.pointer.right_half {
            Side::Right
        } else {
            Side::Left
        };
        let offset = self.term.grid().display_offset();
        (viewport_to_point(offset, point), side)
    }

    fn wheel(&mut self, dy: i32) {
        let reported = self.mode(TermMode::MOUSE_MODE);
        // Three lines a notch, unless the program counts notches itself.
        let step = if reported { 120 } else { 40 };
        self.pointer.wheel += dy;
        let steps = self.pointer.wheel / step;
        self.pointer.wheel %= step;
        if steps == 0 {
            return;
        }
        if reported {
            for _ in 0..steps.abs() {
                self.report(if steps < 0 { 64 } else { 65 }, true);
            }
        } else if self.mode(TermMode::ALT_SCREEN) && self.mode(TermMode::ALTERNATE_SCROLL) {
            let key = if steps < 0 { "\x1bOA" } else { "\x1bOB" };
            self.send(key.repeat(steps.unsigned_abs() as usize));
        } else {
            self.scroll(Scroll::Delta(-steps));
        }
    }

    /// Tells the program about the pointer, in whichever of the two forms it asked for.
    fn report(&self, code: u8, down: bool) {
        let (column, line) = (self.pointer.column + 1, self.pointer.line + 1);
        if self.mode(TermMode::SGR_MOUSE) {
            let end = if down { 'M' } else { 'm' };
            self.send(format!("\x1b[<{code};{column};{line}{end}"));
        } else if column < 224 && line < 224 {
            let code = if down { code } else { 3 };
            let place = [code + 32, column as u8 + 32, line as u8 + 32];
            self.send([b"\x1b[M", place.as_slice()].concat());
        }
    }
}

fn button_code(button: Button) -> u8 {
    match button {
        Button::Left => 0,
        Button::Middle => 1,
        Button::Right => 2,
        Button::Back => 128,
        Button::Forward => 129,
    }
}

/// Text as the Enter key and the letters would have typed it.
fn typed_text(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
}

fn failure(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}
