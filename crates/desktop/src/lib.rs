//! The signed-in user's desktop as a screen source, encoded by GStreamer.

mod capture;
mod clipboard;
mod compositor;
mod encode;
mod hyprland;
mod input;
mod keymap;
mod keys;
mod monitors;
mod mutter;
mod pace;

use capture::{Capture, Memory};
use compositor::{Bus, Fault, Session, Signal};
use encode::{Encoder, Way, Working};
use gstreamer as gst;
use input::Input;
use monitors::Shot;
use pace::{Turns, fit};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use source::{Codec, Command, Event, Frame, View};
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// Bits and frames a second until the service says.
const FIRST_TARGET: (u32, u32) = (4_000_000, 30);
/// Frames written but not yet taken by the service. Beyond this, pictures wait and the newest wins.
const UNREAD_FRAMES: usize = 2;
/// A window being resized sends many sizes; the encoder starts anew once they stop.
const RESIZE_AFTER: Duration = Duration::from_millis(200);
/// Monitors come and go in several steps.
const MONITORS_SETTLE: Duration = Duration::from_millis(700);
const FIRST_PICTURE_WITHIN: Duration = Duration::from_secs(5);
const FIRST_FRAME_WITHIN: Duration = Duration::from_secs(4);
/// How often in a row the screen cast may break before it is given up.
const REOPENINGS: u32 = 5;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// What to show first.
    pub view: View,
    /// Use only this encoder.
    pub encoder: Option<String>,
}

/// Everything the main loop hears about.
#[derive(Debug)]
pub(crate) enum Msg {
    Command(Command),
    /// The service closed its side, or the program was told to end.
    ServiceGone,
    Written,
    Signal(Signal),
    Captured {
        number: u64,
    },
    CaptureFailed {
        number: u64,
        message: String,
    },
    Encoded {
        number: u64,
        frame: Frame,
    },
    EncoderFailed {
        number: u64,
        message: String,
    },
    /// Text copied on the desktop.
    Copied(String),
}

/// Why the source is done.
enum End {
    /// The service asked for it, or is gone.
    Asked,
    /// `Ended` with this reason.
    Itself(&'static str),
    /// `Failed` with this code and message.
    Failed(&'static str, String),
}

const NO_CAPTURE: &str = "captureUnavailable";
const NO_ENCODER: &str = "encoderUnavailable";
/// GNOME allows no remote session while its lock screen is up; the service has it unlocked first.
const SCREEN_LOCKED: &str = "screenLocked";

impl From<Fault> for End {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Locked => End::Itself(SCREEN_LOCKED),
            Fault::Bus(message) => End::Failed(NO_CAPTURE, message),
        }
    }
}

/// The monitors' connector names, the primary marked, for choosing one.
pub fn monitors() -> Result<Vec<(String, bool)>, String> {
    let (to, _) = channel();
    let monitors = Bus::connect(to)
        .and_then(|bus| bus.monitors())
        .map_err(|fault| format!("{fault:?}"))?;
    Ok(monitors
        .into_iter()
        .map(|monitor| (monitor.connector, monitor.primary))
        .collect())
}

/// Shows the desktop to the service on the other end of `socket` until either side ends it.
pub fn run(socket: UnixStream, options: Options) -> io::Result<()> {
    let (to, from) = channel();
    let out = Out::start(socket.try_clone()?, to.clone())?;
    let reader = to.clone();
    std::thread::Builder::new()
        .name("commands".into())
        .spawn(move || read_commands(socket, &reader))?;
    leave_on_signals(to.clone())?;
    match show(&options, to, &from, &out) {
        End::Asked => {}
        End::Itself(reason) => out.event(Event::Ended {
            reason: reason.into(),
        }),
        End::Failed(code, message) => {
            eprintln!("{code}: {message}");
            out.event(Event::Failed {
                code: code.into(),
                message,
            });
        }
    }
    out.finish();
    Ok(())
}

/// Ends the session in order when the program is told to end: what is pressed is let go first.
fn leave_on_signals(to: Sender<Msg>) -> io::Result<()> {
    let mut signals = Signals::new([SIGINT, SIGTERM])?;
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            for _ in signals.forever() {
                if to.send(Msg::ServiceGone).is_err() {
                    return;
                }
            }
        })?;
    Ok(())
}

fn show(options: &Options, to: Sender<Msg>, from: &Receiver<Msg>, out: &Out) -> End {
    if let Err(error) = gst::init() {
        return End::Failed(NO_ENCODER, error.to_string());
    }
    let working = encode::self_test(options.encoder.as_deref());
    out.event(Event::Codecs {
        codecs: working.iter().map(|(codec, _)| *codec).collect(),
    });
    let Some(start) = first_command(from) else {
        return End::Asked;
    };
    match Desktop::new(options, start, &working, to, out) {
        Ok(mut desktop) => {
            desktop.bus.stay_awake();
            desktop.work(from)
        }
        Err(end) => end,
    }
}

fn read_commands(socket: UnixStream, to: &Sender<Msg>) {
    let mut from = BufReader::new(socket);
    loop {
        let message = match source::read_command(&mut from) {
            Ok(Some(command)) => Msg::Command(command),
            Ok(None) => Msg::ServiceGone,
            Err(error) => {
                eprintln!("cannot read the service's commands: {error}");
                Msg::ServiceGone
            }
        };
        let last = matches!(message, Msg::ServiceGone);
        if to.send(message).is_err() || last {
            return;
        }
    }
}

/// What the session is and may do.
#[derive(Clone, Copy)]
struct Allowed {
    control: bool,
    clipboard: bool,
    codec: Codec,
}

fn first_command(from: &Receiver<Msg>) -> Option<Allowed> {
    loop {
        match from.recv() {
            Ok(Msg::Command(Command::Start {
                control,
                clipboard,
                codec,
            })) => {
                return Some(Allowed {
                    control,
                    clipboard,
                    codec,
                });
            }
            // It was only asked what it can do.
            Ok(Msg::Command(Command::Stop)) => return None,
            Ok(Msg::Command(other)) => {
                eprintln!("the first command was not start: {}", kind(&other));
                return None;
            }
            Ok(Msg::ServiceGone) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

/// A command's name without what it carries, which may be private.
fn kind(command: &Command) -> String {
    let text = format!("{command:?}");
    text.split([' ', '{']).next().unwrap_or_default().to_owned()
}

/// Writes to the service from a thread of its own, so a slow reader holds up nothing else.
struct Out {
    to: Sender<Written>,
    unread: Arc<AtomicUsize>,
    thread: std::thread::JoinHandle<()>,
}

enum Written {
    Event(Event),
    Frame(Frame),
}

impl Out {
    fn start(mut socket: UnixStream, tell: Sender<Msg>) -> io::Result<Self> {
        let (to, from) = channel();
        let unread = Arc::new(AtomicUsize::new(0));
        let count = unread.clone();
        let thread = std::thread::Builder::new()
            .name("frames".into())
            .spawn(move || {
                for next in from {
                    let result = match &next {
                        Written::Event(event) => source::write_event(&mut socket, event),
                        Written::Frame(frame) => source::write_frame(&mut socket, frame),
                    };
                    if matches!(next, Written::Frame(_)) {
                        count.fetch_sub(1, Ordering::AcqRel);
                    }
                    let message = match result {
                        Ok(()) => Msg::Written,
                        Err(error) => {
                            eprintln!("cannot write to the service: {error}");
                            Msg::ServiceGone
                        }
                    };
                    if tell.send(message).is_err() {
                        return;
                    }
                }
            })?;
        Ok(Self { to, unread, thread })
    }

    fn event(&self, event: Event) {
        // The thread ends early only with the main loop.
        let _ = self.to.send(Written::Event(event));
    }

    fn frame(&self, frame: Frame) {
        self.unread.fetch_add(1, Ordering::AcqRel);
        let _ = self.to.send(Written::Frame(frame));
    }

    fn full(&self) -> bool {
        self.unread.load(Ordering::Acquire) >= UNREAD_FRAMES
    }

    fn finish(self) {
        drop(self.to);
        if self.thread.join().is_err() {
            eprintln!("the writing thread broke");
        }
    }
}

/// The desktop session and what hangs on it. A changed monitor replaces all of it.
struct Cast {
    // Dropped in this order: keys are let go before the session stops.
    input: Option<Input>,
    capture: Option<Capture>,
    session: Session,
    shot: Shot,
    node: Option<u32>,
    opened: Instant,
}

struct Desktop<'a> {
    /// What the viewer chose. It stays while its monitor is away.
    view: View,
    allowed: Allowed,
    to: Sender<Msg>,
    out: &'a Out,
    bus: Bus,
    cast: Cast,
    reopenings: u32,
    memory: Memory,
    /// Counts captures and encoders, to tell late messages of old ones apart.
    number: u64,
    capture_number: u64,
    /// The newest picture, kept to encode again when a keyframe is wanted and nothing moves.
    picture: Option<gst::Sample>,
    /// The picture has not been encoded yet.
    fresh: bool,
    keyframe: bool,
    encoder: Option<Running>,
    ways: &'static [Way],
    choice: Choice,
    failures: Vec<String>,
    target: (u32, u32),
    viewport: Option<(u32, u32)>,
    resize_at: Option<Instant>,
    look_at_monitors: Option<Instant>,
    turns: Turns,
    /// The size the service was told last.
    told: Option<(u32, u32)>,
    /// The viewer's text, for whatever pastes it here.
    pasted: Arc<str>,
    /// Text from here to send once the picture works.
    copied: Option<String>,
}

struct Running {
    encoder: Encoder,
    number: u64,
    /// When the picture being encoded went in.
    busy: Option<Instant>,
}

/// How often in a row an encoder that has worked may fail before the next one takes over. A machine
/// that stands still for a while, or a driver that is reset, must not cost a long session its good one.
const CHANCES: u32 = 4;

/// The way to encode that is tried or in use.
#[derive(Debug, Default, PartialEq)]
struct Choice {
    /// An index into `ways`.
    way: usize,
    /// It has made a frame.
    works: bool,
    /// Failures since its last frame.
    failures: u32,
}

impl Choice {
    fn worked(&mut self) {
        self.works = true;
        self.failures = 0;
    }

    fn failed(&mut self) {
        self.failures += 1;
        if !self.works || self.failures >= CHANCES {
            *self = Self {
                way: self.way + 1,
                ..Self::default()
            };
        }
    }
}

impl<'a> Desktop<'a> {
    fn new(
        options: &Options,
        allowed: Allowed,
        working: &Working,
        to: Sender<Msg>,
        out: &'a Out,
    ) -> Result<Self, End> {
        let ways = working
            .iter()
            .find(|(codec, _)| *codec == allowed.codec)
            .map(|(_, ways)| *ways)
            .ok_or_else(|| {
                End::Failed(
                    NO_ENCODER,
                    format!("nothing here makes {:?}", allowed.codec),
                )
            })?;
        let bus = Bus::connect(to.clone())?;
        let cast = open(&bus, &options.view, allowed)?;
        Ok(Self {
            view: options.view.clone(),
            allowed,
            to,
            out,
            bus,
            cast,
            reopenings: 0,
            memory: Memory::Any,
            number: 0,
            capture_number: 0,
            picture: None,
            fresh: false,
            keyframe: false,
            encoder: None,
            ways,
            choice: Choice::default(),
            failures: Vec::new(),
            target: FIRST_TARGET,
            viewport: None,
            resize_at: None,
            look_at_monitors: None,
            turns: Turns::new(FIRST_TARGET),
            told: None,
            pasted: Arc::from(""),
            copied: None,
        })
    }

    fn work(&mut self, from: &Receiver<Msg>) -> End {
        loop {
            let wait = match self.step(Instant::now()) {
                Ok(wait) => wait,
                Err(end) => return end,
            };
            let message = match wait {
                Some(wait) => from.recv_timeout(wait),
                None => from.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let done = match message {
                Ok(message) => self.hear(message),
                Err(RecvTimeoutError::Timeout) => Ok(()),
                Err(RecvTimeoutError::Disconnected) => Err(End::Asked),
            };
            if let Err(end) = done {
                return end;
            }
        }
    }

    /// Does what is due and says how long there is nothing more to do.
    fn step(&mut self, now: Instant) -> Result<Option<Duration>, End> {
        let mut wait = Wait(None);
        if let Some(at) = self.look_at_monitors
            && wait.until(at, now)
        {
            self.look_at_monitors = None;
            self.follow_monitors()?;
        }
        if self.picture.is_none() && wait.until(self.cast.opened + FIRST_PICTURE_WITHIN, now) {
            return Err(End::Failed(
                NO_CAPTURE,
                "the screen cast shows nothing".into(),
            ));
        }
        if let Some(at) = self.resize_at
            && wait.until(at, now)
        {
            self.resize_at = None;
            self.replace_if_unfit();
        }
        if self.encoder.is_none() {
            self.start_encoder()?;
        }
        if let Some(since) = self.encoder.as_ref().and_then(|running| running.busy) {
            if wait.until(since + FIRST_FRAME_WITHIN, now) {
                self.encoder_failed("no frame came out".into())?;
                return Ok(Some(Duration::ZERO));
            }
        } else if self.picture.is_some() && !self.out.full() {
            let pause = if self.keyframe {
                Some(Duration::ZERO)
            } else {
                self.turns.wait(self.fresh, now)
            };
            if let Some(pause) = pause {
                if pause.is_zero() {
                    self.encode(now)?;
                    return Ok(Some(Duration::ZERO));
                }
                wait.at_most(pause);
            }
        }
        Ok(wait.0)
    }

    fn hear(&mut self, message: Msg) -> Result<(), End> {
        match message {
            Msg::Command(command) => return self.obey(command),
            Msg::ServiceGone => return Err(End::Asked),
            Msg::Written => {}
            Msg::Signal(signal) => return self.hear_signal(signal),
            Msg::Captured { number } if number == self.capture_number => {
                if let Some(sample) = self.cast.capture.as_ref().and_then(Capture::take) {
                    self.picture = Some(sample);
                    self.fresh = true;
                    self.turns.came(Instant::now());
                    self.reopenings = 0;
                    self.replace_if_unfit();
                }
            }
            Msg::CaptureFailed { number, message } if number == self.capture_number => {
                return self.reopen(&message);
            }
            Msg::Encoded { number, frame } => self.encoded(number, frame),
            Msg::EncoderFailed { number, message }
                if self.encoder.as_ref().is_some_and(|r| r.number == number) =>
            {
                return self.encoder_failed(message);
            }
            // From a capture or encoder already replaced.
            Msg::Captured { .. } | Msg::CaptureFailed { .. } | Msg::EncoderFailed { .. } => {}
            Msg::Copied(text) if self.told.is_some() => self.out.event(Event::Clipboard { text }),
            // Mutter tells what the clipboard holds as the session starts; `Ready` goes first.
            Msg::Copied(text) => self.copied = Some(text),
        }
        Ok(())
    }

    fn obey(&mut self, command: Command) -> Result<(), End> {
        match command {
            Command::Stop => return Err(End::Asked),
            Command::Start { .. } => {}
            Command::Target {
                bitrate,
                frame_rate,
            } => {
                self.target = (bitrate, frame_rate);
                self.turns.set_target(self.target, Instant::now());
                if let Some(running) = &mut self.encoder {
                    running.encoder.set_target(self.target);
                }
            }
            Command::Viewport { size } => {
                self.viewport = size;
                self.resize_at = Some(Instant::now() + RESIZE_AFTER);
            }
            Command::Keyframe => self.keyframe = true,
            Command::SetClipboard { text } => {
                if self.allowed.clipboard {
                    self.pasted = text.into();
                    if let Err(error) = self
                        .cast
                        .session
                        .remote()
                        .offer(&clipboard::TYPES, self.pasted.clone())
                    {
                        eprintln!("cannot set the clipboard: {error}");
                    }
                }
            }
            Command::CtrlAltDel => {
                let shown = self.cast.input.is_some();
                self.to_input(command);
                self.out.event(Event::CtrlAltDel { shown });
            }
            Command::NextView => return self.next_view(),
            Command::PointerMove { .. }
            | Command::PointerButton { .. }
            | Command::Wheel { .. }
            | Command::Key { .. }
            | Command::Text { .. } => self.to_input(command),
        }
        Ok(())
    }

    fn to_input(&self, command: Command) {
        if let Some(input) = &self.cast.input {
            input.send(command);
        }
    }

    fn hear_signal(&mut self, signal: Signal) -> Result<(), End> {
        let ours = |path: &str| path == self.cast.session.path();
        match signal {
            Signal::Closed { session } if ours(&session) => return Err(self.why_closed()),
            Signal::Closed { session } if session == self.cast.session.stream() => {
                return self.reopen("the monitor's stream closed");
            }
            Signal::Node { stream, node } if stream == self.cast.session.stream() => {
                self.cast.node = node;
                if node.is_none() {
                    self.memory = Memory::Main;
                }
                return self.start_capture(node);
            }
            Signal::CapsLock { session, on } if ours(&session) => {
                if let Some(input) = &self.cast.input {
                    input.caps_lock(on);
                }
            }
            Signal::SelectionOwner {
                session,
                types,
                ours: false,
            } if ours(&session) => {
                if let Some(mime) = clipboard::readable(&types) {
                    self.cast
                        .session
                        .remote()
                        .selection_read(mime, self.to.clone());
                }
            }
            Signal::SelectionTransfer { session, serial } if ours(&session) => {
                self.cast
                    .session
                    .remote()
                    .selection_write(serial, self.pasted.clone());
            }
            Signal::MonitorsChanged => {
                self.look_at_monitors = Some(Instant::now() + MONITORS_SETTLE);
            }
            _ => {}
        }
        Ok(())
    }

    /// GNOME closes the session when the screen locks, when the user presses the sharing button in
    /// the top bar, and with itself.
    fn why_closed(&self) -> End {
        End::Itself(match self.bus.locked() {
            Some(true) => SCREEN_LOCKED,
            Some(false) => "stoppedOnDesktop",
            None => "sessionEnded",
        })
    }

    fn start_capture(&mut self, node: Option<u32>) -> Result<(), End> {
        self.number += 1;
        self.capture_number = self.number;
        // The old one goes first: both would compete for the stream.
        self.cast.capture = None;
        match self
            .cast
            .session
            .capture(node, self.memory, self.number, self.to.clone())
        {
            Ok(capture) => {
                self.cast.capture = Some(capture);
                Ok(())
            }
            Err(error) => self.reopen(&error),
        }
    }

    fn follow_monitors(&mut self) -> Result<(), End> {
        if self.bus.shot(&self.view)?.as_ref() == Some(&self.cast.shot)
            && self.cast.session.current()
        {
            return Ok(());
        }
        self.reopen("the monitors changed")
    }

    fn next_view(&mut self) -> Result<(), End> {
        let Some(view) = monitors::next(&self.bus.monitors()?, &self.view) else {
            return Ok(());
        };
        self.view = view.clone();
        self.out.event(Event::View { view });
        self.replace_cast()
    }

    fn reopen(&mut self, why: &str) -> Result<(), End> {
        self.reopenings += 1;
        if self.reopenings > REOPENINGS {
            return Err(End::Failed(NO_CAPTURE, why.to_owned()));
        }
        eprintln!("opening the screen cast again: {why}");
        self.replace_cast()
    }

    fn replace_cast(&mut self) -> Result<(), End> {
        // Keys are let go and the old session is stopped before the new one starts.
        self.cast.input = None;
        // The picture being encoded goes away with the capture.
        self.encoder.take_if(|running| running.busy.is_some());
        self.cast.capture = None;
        self.cast.session.stop();
        self.cast = open(&self.bus, &self.view, self.allowed)?;
        self.picture = None;
        self.fresh = false;
        self.keyframe = true;
        Ok(())
    }

    /// Drops an encoder made for another picture size or window.
    fn replace_if_unfit(&mut self) {
        let Some(caps) = self.picture.as_ref().and_then(|sample| sample.caps()) else {
            return;
        };
        let Some(screen) = encode::size_of(caps) else {
            return;
        };
        let size = if self.resize_at.is_some() {
            // Not yet: keep the size until the window rests.
            self.encoder.as_ref().map(|running| running.encoder.size)
        } else {
            Some(fit(screen, self.viewport))
        };
        if let Some(running) = &self.encoder
            && (!running.encoder.takes(caps) || size != Some(running.encoder.size))
        {
            self.encoder = None;
        }
    }

    fn start_encoder(&mut self) -> Result<(), End> {
        while let Some(caps) = self.picture.as_ref().and_then(|sample| sample.caps()) {
            let Some(screen) = encode::size_of(caps) else {
                return Err(End::Failed(NO_CAPTURE, "a picture without a size".into()));
            };
            let Some(way) = self.ways.get(self.choice.way) else {
                return self.use_main_memory();
            };
            self.number += 1;
            let size = fit(screen, self.viewport);
            let started =
                Encoder::start(way, caps, size, self.target, self.number, self.to.clone());
            match started {
                Ok(encoder) => {
                    self.encoder = Some(Running {
                        encoder,
                        number: self.number,
                        busy: None,
                    });
                    // Its first frame is a keyframe, of whatever the screen shows now.
                    self.fresh = true;
                    self.keyframe = true;
                    return Ok(());
                }
                Err(error) => {
                    self.failures.push(format!("{}: {error}", way.name));
                    self.choice.failed();
                }
            }
        }
        Ok(())
    }

    /// Every encoder failed. If pictures on the graphics card may be why, all get another try.
    fn use_main_memory(&mut self) -> Result<(), End> {
        if self.memory == Memory::Main {
            return Err(End::Failed(NO_ENCODER, self.failures.join("; ")));
        }
        eprintln!(
            "no encoder works from the card: {}",
            self.failures.join("; ")
        );
        self.memory = Memory::Main;
        self.choice = Choice::default();
        self.picture = None;
        self.fresh = false;
        self.cast.opened = Instant::now();
        match self.cast.node {
            Some(node) => self.start_capture(Some(node)),
            None => Ok(()),
        }
    }

    fn encoder_failed(&mut self, message: String) -> Result<(), End> {
        if let Some(running) = self.encoder.take() {
            let name = running.encoder.name();
            eprintln!("{name} failed: {message}");
            self.failures.push(format!("{name}: {message}"));
            self.choice.failed();
        }
        self.start_encoder()
    }

    fn encode(&mut self, now: Instant) -> Result<(), End> {
        let (Some(running), Some(picture)) = (
            &mut self.encoder,
            self.picture
                .as_ref()
                .and_then(|sample| sample.buffer_owned()),
        ) else {
            return Ok(());
        };
        let result = running.encoder.encode(&picture, micros(), self.keyframe);
        running.busy = Some(now);
        // A keyframe starts over blurred as well.
        self.turns.sent(self.fresh || self.keyframe, now);
        self.fresh = false;
        self.keyframe = false;
        match result {
            Ok(()) => Ok(()),
            Err(error) => self.encoder_failed(error),
        }
    }

    fn encoded(&mut self, number: u64, frame: Frame) {
        let Some(running) = self.encoder.as_mut().filter(|r| r.number == number) else {
            return;
        };
        running.busy = None;
        self.choice.worked();
        self.turns.made(frame.data.len(), Instant::now());
        let size = running.encoder.size;
        let (width, height) = size;
        match self.told {
            None => self.out.event(Event::Ready {
                width,
                height,
                input: self.cast.input.is_some(),
                codec: self.allowed.codec,
                encoder: running.encoder.name().into(),
            }),
            Some(old) if old != size => self.out.event(Event::Resized { width, height }),
            Some(_) => {}
        }
        self.told = Some(size);
        if let Some(text) = self.copied.take() {
            self.out.event(Event::Clipboard { text });
        }
        self.out.frame(frame);
    }
}

fn open(bus: &Bus, view: &View, allowed: Allowed) -> Result<Cast, End> {
    let shot = bus
        .shot(view)?
        .ok_or_else(|| End::Failed(NO_CAPTURE, "there is no monitor".into()))?;
    let session = Session::open(bus, &shot, allowed.control, allowed.clipboard)?;
    let input = allowed
        .control
        .then(|| Input::start(session.remote(), shot.clone(), session.caps_lock()))
        .transpose()
        .map_err(|error| End::Failed(NO_CAPTURE, error.to_string()))?;
    Ok(Cast {
        input,
        capture: None,
        session,
        shot,
        node: None,
        opened: Instant::now(),
    })
}

/// The soonest of several times to wake up at.
struct Wait(Option<Duration>);

impl Wait {
    /// Whether `at` has come; if not, waits no longer than until then.
    fn until(&mut self, at: Instant, now: Instant) -> bool {
        let left = at.saturating_duration_since(now);
        if !left.is_zero() {
            self.at_most(left);
        }
        left.is_zero()
    }

    fn at_most(&mut self, time: Duration) {
        self.0 = Some(self.0.map_or(time, |now| now.min(time)));
    }
}

/// Microseconds on the monotonic clock.
fn micros() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commands_name_tells_nothing_it_carries() {
        let command = Command::Text {
            text: "secret".into(),
        };
        assert_eq!(kind(&command), "Text");
        assert_eq!(kind(&Command::Stop), "Stop");
    }

    #[test]
    fn an_encoder_that_worked_is_not_given_up_at_once() {
        let mut choice = Choice::default();
        choice.failed();
        assert_eq!(choice.way, 1, "one that never worked");
        choice.worked();
        for _ in 0..3 {
            for _ in 1..CHANCES {
                choice.failed();
            }
            assert_eq!(choice.way, 1);
            choice.worked();
        }
        for _ in 0..CHANCES {
            choice.failed();
        }
        assert_eq!(choice.way, 2, "one that stopped working");
        choice.failed();
        assert_eq!(choice.way, 3, "the next has to show that it works");
    }

    #[test]
    fn the_soonest_time_wins() {
        let now = Instant::now();
        let mut wait = Wait(None);
        assert!(wait.until(now, now));
        assert!(!wait.until(now + Duration::from_secs(2), now));
        assert!(!wait.until(now + Duration::from_secs(1), now));
        wait.at_most(Duration::from_secs(3));
        assert_eq!(wait.0, Some(Duration::from_secs(1)));
    }
}
