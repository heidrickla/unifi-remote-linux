//! Plays the service for `unifi-remote-agent-desktop` in a private GNOME session and checks what comes
//! back: the picture by decoding it, the input by asking the window it reaches. Start it with
//! `run.sh`, never on a desktop somebody uses.
//!
//! usage: private_session <helper> <target.js> [--codec <name>] [--encoder <name>] [--monitor <view>]
//!        <test>...

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use serde_json::Value;
use source::{Button, Codec, Command, Event, Frame, FromSource};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

type Outcome = Result<String, String>;

fn main() {
    // The variable is run.sh's; elsewhere this would type into somebody's windows.
    assert!(
        std::env::var_os("PRIVATE").is_some(),
        "start this with run.sh"
    );
    gst::init().expect("GStreamer");
    let mut arguments = std::env::args().skip(1);
    let helper = arguments.next().expect("the helper");
    let target = arguments.next().expect("target.js");
    let mut setup = Setup {
        helper,
        codec: Codec::H264,
        encoder: None,
        monitor: None,
    };
    let mut tests = Vec::new();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--codec" => {
                let name = arguments.next().expect("a codec");
                setup.codec = serde_json::from_value(Value::String(name)).expect("a known codec");
            }
            "--encoder" => setup.encoder = arguments.next(),
            "--monitor" => setup.monitor = arguments.next(),
            _ => tests.push(argument),
        }
    }
    let mut window = Window::open(&target);
    let mut failed = 0;
    for name in &tests {
        let test = find(name);
        window.reset();
        let (word, text) = match test(&setup, &mut window) {
            Ok(text) => ("pass", text),
            Err(text) => {
                failed += 1;
                ("FAIL", text)
            }
        };
        println!("{word} {name}: {text}");
    }
    std::process::exit(i32::from(failed > 0));
}

type Test = fn(&Setup, &mut Window) -> Outcome;

fn find(name: &str) -> Test {
    match name {
        "picture" => picture,
        "still" => still,
        "keyframe" => keyframe,
        "bitrate" => bitrate,
        "rate" => rate,
        "latency" => latency,
        "cost" => cost,
        "typing" => typing,
        "capslock" => caps_lock,
        "unicode" => unicode,
        "pointer" => pointer,
        "buttons" => buttons,
        "clipboard" => clipboard,
        "viewport" => viewport,
        "release" => release,
        "killed" => killed,
        "terminated" => terminated,
        "stopped" => stopped,
        "locked" => locked,
        "monitors" => monitors,
        "views" => views,
        "aim" => aim,
        "across" => across,
        "switches" => switches,
        _ => panic!("no test called {name}"),
    }
}

struct Setup {
    helper: String,
    codec: Codec,
    encoder: Option<String>,
    /// What to show first.
    monitor: Option<String>,
}

/// The helper as the service sees it.
struct Helper {
    child: Child,
    socket: UnixStream,
    from: Receiver<(Instant, u64, FromSource)>,
    size: (u32, u32),
    encoder: String,
    started: Duration,
    decoder: Decoder,
    /// The part of the picture that the target's window fills.
    window: Part,
}

/// Left, top, width and height as fractions of a picture.
type Part = [f64; 4];

const WHOLE: Part = [0.0, 0.0, 1.0, 1.0];

/// Where the target's window is on the whole desktop.
fn window_part() -> Result<Part, String> {
    let [x, y, width, height, all, high] = numbers(&shell(
        "(() => { const w = global.get_window_actors().map(a => a.meta_window).find(w => w.fullscreen); \
         const r = w.get_frame_rect(); \
         return [r.x, r.y, r.width, r.height, global.screen_width, global.screen_height].join(); })()",
    ))[..] else {
        return Err("no window that fills a monitor".into());
    };
    Ok([x / all, y / high, width / all, height / high])
}

/// The numbers in what the shell answers.
fn numbers(text: &str) -> Vec<f64> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter_map(|part| part.parse().ok())
        .collect()
}

impl Helper {
    fn start(setup: &Setup) -> Result<Self, String> {
        let begun = Instant::now();
        let (ours, theirs) = UnixStream::pair().map_err(text)?;
        let mut command = std::process::Command::new("sh");
        // The service passes the socket as descriptor 3; a shell does that without unsafe code.
        command
            .args(["-c", "exec \"$0\" \"$@\" 3<&0 0</dev/null", &setup.helper])
            .stdin(Stdio::from(OwnedFd::from(theirs)));
        if let Some(encoder) = &setup.encoder {
            command.args(["--encoder", encoder]);
        }
        if let Some(monitor) = &setup.monitor {
            command.args(["--monitor", monitor]);
        }
        let child = command.spawn().map_err(text)?;
        drop(command);
        let (to, from) = channel();
        let mut reader = BufReader::new(ours.try_clone().map_err(text)?);
        std::thread::spawn(move || {
            while let Ok(Some(message)) = source::read_from_source(&mut reader) {
                if to.send((Instant::now(), micros(), message)).is_err() {
                    break;
                }
            }
        });
        let mut helper = Self {
            child,
            socket: ours,
            from,
            size: (0, 0),
            encoder: String::new(),
            started: Duration::ZERO,
            decoder: Decoder::new(setup.codec)?,
            window: if setup.monitor.as_deref() == Some("all") {
                window_part()?
            } else {
                WHOLE
            },
        };
        helper.send(&Command::Start {
            control: true,
            clipboard: true,
            codec: setup.codec,
        });
        let mut codecs = Vec::new();
        loop {
            match helper.event(Duration::from_secs(20))? {
                Event::Codecs { codecs: found } => codecs = found,
                Event::Ready {
                    width,
                    height,
                    input,
                    codec,
                    encoder,
                } => {
                    if !input || codec != setup.codec || !codecs.contains(&codec) {
                        return Err(format!("ready with {codec:?}, input {input}, {codecs:?}"));
                    }
                    helper.size = (width, height);
                    helper.encoder = encoder;
                    helper.started = begun.elapsed();
                    return Ok(helper);
                }
                other => return Err(format!("{other:?} instead of ready")),
            }
        }
    }

    fn send(&mut self, command: &Command) {
        // A helper that is gone shows in what is read next.
        let _ = source::write_command(&mut self.socket, command);
    }

    fn next(&self, within: Duration) -> Option<(Instant, u64, FromSource)> {
        self.from.recv_timeout(within).ok()
    }

    /// The next event that is not about the clipboard.
    fn event(&mut self, within: Duration) -> Result<Event, String> {
        loop {
            match self.any_event(within)? {
                Event::Clipboard { .. } => {}
                event => return Ok(event),
            }
        }
    }

    /// The next event; frames before it are decoded and dropped.
    fn any_event(&mut self, within: Duration) -> Result<Event, String> {
        let until = Instant::now() + within;
        while let Some((_, _, message)) = self.next(until.saturating_duration_since(Instant::now()))
        {
            match message {
                FromSource::Event(event) => return Ok(event),
                FromSource::Frame(frame) => {
                    self.decoder.decode(&frame)?;
                }
            }
        }
        Err("no event came".into())
    }

    /// Frames for this long, each with when it came.
    fn watch(&mut self, time: Duration) -> Result<Vec<Seen>, String> {
        let until = Instant::now() + time;
        let mut seen = Vec::new();
        while let Some((_, came, message)) =
            self.next(until.saturating_duration_since(Instant::now()))
        {
            if let FromSource::Frame(frame) = message {
                let mut picture = self.decoder.decode(&frame)?;
                picture.window = self.window;
                if let Some(Seen { picture, .. }) = seen.last_mut() {
                    picture.data = Vec::new();
                }
                seen.push(Seen {
                    came,
                    frame,
                    clock: picture.clock(),
                    picture,
                });
            }
        }
        Ok(seen)
    }

    fn stop(mut self) -> Result<(), String> {
        self.send(&Command::Stop);
        self.gone(Duration::from_secs(5))
    }

    /// Waits for the helper to end and checks that it did so cleanly.
    fn gone(&mut self, within: Duration) -> Result<(), String> {
        let until = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().map_err(text)? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("the helper ended with {status}"))
                };
            }
            if Instant::now() > until {
                return Err("the helper does not end".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Seen {
    came: u64,
    frame: Frame,
    /// The clock in the picture.
    clock: u64,
    /// Empty in all but the last of several: together they would not fit in memory.
    picture: Picture,
}

/// Red, green and blue of every pixel.
struct Picture {
    width: usize,
    height: usize,
    stride: usize,
    data: Vec<u8>,
    window: Part,
}

impl Picture {
    /// The colour at a place given as fractions of the target's window, averaged over five by five pixels.
    fn at(&self, x: f64, y: f64) -> [i32; 3] {
        let place = |f: f64, length: usize| ((f * length as f64) as usize).clamp(2, length - 3);
        let [left, top, width, height] = self.window;
        let (x, y) = (left + x * width, top + y * height);
        let (x, y) = (place(x, self.width), place(y, self.height));
        let mut sum = [0; 3];
        for row in y - 2..=y + 2 {
            for column in x - 2..=x + 2 {
                let pixel = &self.data[row * self.stride + column * 3..][..3];
                for (sum, part) in sum.iter_mut().zip(pixel) {
                    *sum += i32::from(*part);
                }
            }
        }
        sum.map(|sum| sum / 25)
    }

    /// The clock the target drew when it drew this picture.
    fn clock(&self) -> u64 {
        (0..32).fold(0, |bits, bit| {
            let white = self.at((f64::from(bit) + 0.5) / 32.0, 5.0 / 16.0)[1] > 127;
            bits << 1 | u64::from(white)
        })
    }
}

struct Decoder {
    pipeline: gst::Pipeline,
    input: gst_app::AppSrc,
    output: gst_app::AppSink,
}

impl Decoder {
    fn new(codec: Codec) -> Result<Self, String> {
        let (caps, elements) = match codec {
            Codec::H264 | Codec::H264High => (
                "video/x-h264,stream-format=byte-stream,alignment=au",
                "h264parse ! avdec_h264 thread-type=slice",
            ),
            Codec::H265 => (
                "video/x-h265,stream-format=byte-stream,alignment=au",
                "h265parse ! avdec_h265 thread-type=slice",
            ),
            Codec::Av1 => (
                "video/x-av1,stream-format=obu-stream,alignment=tu",
                "av1parse ! av1dec",
            ),
        };
        let pipeline = gst::parse::launch(&format!(
            "appsrc name=in format=time caps={caps} ! {elements} ! videoconvert ! \
             video/x-raw,format=RGB ! appsink name=out sync=false"
        ))
        .map_err(text)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "no pipeline")?;
        let input = pipeline.by_name("in").and_then(|e| e.downcast().ok());
        let output = pipeline.by_name("out").and_then(|e| e.downcast().ok());
        pipeline.set_state(gst::State::Playing).map_err(text)?;
        Ok(Self {
            pipeline,
            input: input.ok_or("no input")?,
            output: output.ok_or("no output")?,
        })
    }

    fn decode(&self, frame: &Frame) -> Result<Picture, String> {
        let mut buffer = gst::Buffer::from_slice(frame.data.clone());
        buffer
            .get_mut()
            .ok_or("a shared buffer")?
            .set_pts(gst::ClockTime::from_useconds(frame.at));
        self.input.push_buffer(buffer).map_err(text)?;
        let sample = self
            .output
            .try_pull_sample(gst::ClockTime::from_seconds(3))
            .ok_or("a frame does not decode")?;
        let caps = sample
            .caps()
            .and_then(|c| c.structure(0))
            .ok_or("no caps")?;
        let side = |name| {
            caps.get::<i32>(name)
                .map(|side| side as usize)
                .map_err(text)
        };
        let data = sample
            .buffer()
            .ok_or("no buffer")?
            .map_readable()
            .map_err(text)?;
        let (width, height) = (side("width")?, side("height")?);
        Ok(Picture {
            width,
            height,
            stride: data.len() / height,
            data: data.to_vec(),
            window: WHOLE,
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// The window in the private session that draws the pictures and tells what input it gets.
struct Window {
    child: Child,
    to: ChildStdin,
    from: Receiver<Value>,
}

impl Window {
    fn open(script: &str) -> Self {
        let mut child = std::process::Command::new("gjs")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("gjs");
        let lines = BufReader::new(child.stdout.take().expect("its output")).lines();
        let (to, from) = channel();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str(&line)
                    && to.send(value).is_err()
                {
                    break;
                }
            }
        });
        let mut window = Self {
            to: child.stdin.take().expect("its input"),
            child,
            from,
        };
        window
            .wait("ready", Duration::from_secs(20))
            .expect("a window");
        shell("Main.messageTray.getSources().forEach(s => s.destroy())");
        std::thread::sleep(Duration::from_millis(1500));
        window
    }

    fn tell(&mut self, line: &str) {
        writeln!(self.to, "{line}").expect("the window reads");
        self.wait("done", Duration::from_secs(5))
            .expect("the window answers");
    }

    fn reset(&mut self) {
        self.tell("mode still");
        self.tell("clear");
        std::thread::sleep(Duration::from_millis(300));
        while self.from.try_recv().is_ok() {}
    }

    /// The next message with this field.
    fn wait(&mut self, field: &str, within: Duration) -> Option<Value> {
        let until = Instant::now() + within;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let value = self.from.recv_timeout(left).ok()?;
            if value.get(field).is_some() {
                return Some(value);
            }
        }
    }

    /// Everything it says until it has been quiet for this long.
    fn all(&mut self, quiet: Duration) -> Vec<Value> {
        std::iter::from_fn(|| self.from.recv_timeout(quiet).ok()).collect()
    }

    fn typed(&mut self) -> String {
        self.all(Duration::from_millis(700))
            .iter()
            .rev()
            .find_map(|value| value["text"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Runs a script in the private GNOME Shell and returns what it evaluates to.
fn shell(script: &str) -> String {
    let output = std::process::Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.gnome.Shell"])
        .args(["--object-path", "/org/gnome/Shell"])
        .args(["--method", "org.gnome.Shell.Eval", script])
        .output()
        .expect("gdbus");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Runs a script there that has to work.
fn act(script: &str) {
    let answer = shell(script);
    assert!(answer.starts_with("(true"), "{script}: {answer}");
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn micros() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1000
}

fn check(holds: bool, otherwise: impl FnOnce() -> String) -> Result<(), String> {
    if holds { Ok(()) } else { Err(otherwise()) }
}

const BARS: [[i32; 3]; 8] = [
    [255, 0, 0],
    [0, 255, 0],
    [0, 0, 255],
    [255, 255, 255],
    [0, 0, 0],
    [255, 255, 0],
    [0, 255, 255],
    [255, 0, 255],
];

/// The largest difference in any colour of the bars the target draws across the top.
fn colour_error(picture: &Picture) -> i32 {
    let mut worst = 0;
    for (index, bar) in BARS.iter().enumerate() {
        let seen = picture.at((index as f64 + 0.5) / 8.0, 1.0 / 16.0);
        for (seen, drawn) in seen.iter().zip(bar) {
            worst = worst.max((seen - drawn).abs());
        }
    }
    worst
}

/// The NAL unit types in an Annex B frame.
fn units(codec: Codec, data: &[u8]) -> Vec<u8> {
    let start = |at: &usize| data[*at..].starts_with(&[0, 0, 1]);
    (0..data.len().saturating_sub(3))
        .filter(start)
        .map(|at| match codec {
            Codec::H265 => data[at + 3] >> 1 & 0x3f,
            _ => data[at + 3] & 0x1f,
        })
        .collect()
}

/// Whether a keyframe carries what a decoder needs to begin with it.
fn complete(codec: Codec, data: &[u8]) -> bool {
    let has = |wanted: &[u8]| {
        let units = units(codec, data);
        wanted.iter().all(|unit| units.contains(unit))
    };
    match codec {
        Codec::H264 | Codec::H264High => has(&[7, 8, 5]),
        Codec::H265 => has(&[32, 33, 34]),
        // A temporal delimiter, then a sequence header (OBU type 1).
        Codec::Av1 => data.get(2).is_some_and(|header| header >> 3 & 0xf == 1),
    }
}

fn picture(setup: &Setup, _: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    let seen = helper.watch(Duration::from_secs(2))?;
    let first = seen.first().ok_or("no frame")?;
    let last = seen.last().ok_or("no frame")?;
    check(
        first.frame.keyframe && complete(setup.codec, &first.frame.data),
        || {
            format!(
                "the first frame has units {:?}",
                units(setup.codec, &first.frame.data)
            )
        },
    )?;
    let size = (last.picture.width as u32, last.picture.height as u32);
    check(size == helper.size, || {
        format!("{size:?}, not {:?}", helper.size)
    })?;
    let error = colour_error(&last.picture);
    check(error <= 12, || format!("a colour is off by {error}"))?;
    let result = format!(
        "{size:?} from {}, ready after {:?}, colours within {error}, first frame {} bytes",
        helper.encoder,
        helper.started,
        first.frame.data.len()
    );
    helper.stop()?;
    Ok(result)
}

fn still(setup: &Setup, _: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    helper.watch(Duration::from_secs(2))?;
    let seen = helper.watch(Duration::from_secs(4))?;
    helper.stop()?;
    let bytes: usize = seen.iter().map(|seen| seen.frame.data.len()).sum();
    let told = format!(
        "{} frames, {bytes} bytes in 4 s of a still screen",
        seen.len()
    );
    check((15..=22).contains(&seen.len()) && bytes < 20_000, || {
        told.clone()
    })?;
    Ok(told)
}

fn keyframe(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    let mut result = Vec::new();
    for mode in ["still", "clock"] {
        window.tell(&format!("mode {mode}"));
        helper.watch(Duration::from_secs(2))?;
        let mut times = Vec::new();
        for _ in 0..10 {
            helper.send(&Command::Keyframe);
            let asked = micros();
            let seen = helper.watch(Duration::from_millis(400))?;
            let keys: Vec<&Seen> = seen.iter().filter(|seen| seen.frame.keyframe).collect();
            check(
                keys.len() == 1 && complete(setup.codec, &keys[0].frame.data),
                || format!("{} keyframes for one asked, {mode}", keys.len()),
            )?;
            times.push(keys[0].came.saturating_sub(asked));
        }
        result.push(format!("{mode} {}", spread(times)));
    }
    helper.stop()?;
    Ok(result.join(", "))
}

fn bitrate(setup: &Setup, window: &mut Window) -> Outcome {
    window.tell("mode noise");
    let mut helper = Helper::start(setup)?;
    let mut result = Vec::new();
    let mut within = true;
    for wanted in [4_000_000, 1_000_000, 8_000_000, 2_000_000] {
        helper.send(&Command::Target {
            bitrate: wanted,
            frame_rate: 30,
        });
        let changed = helper.watch(Duration::from_secs(1))?;
        let seen = helper.watch(Duration::from_secs(4))?;
        let keys = changed
            .iter()
            .chain(&seen)
            .filter(|s| s.frame.keyframe)
            .count();
        let bits: usize = seen.iter().map(|seen| seen.frame.data.len() * 8).sum();
        let largest = seen.iter().map(|seen| seen.frame.data.len()).max();
        let measured = bits as f64 / 4.0;
        result.push(format!(
            "{:.1} asked {:.2} made ({} frames, {keys} keyframes, largest {} bytes)",
            f64::from(wanted) / 1e6,
            measured / 1e6,
            seen.len(),
            largest.unwrap_or(0)
        ));
        within &= measured < f64::from(wanted) * 1.15;
    }
    check(within, || result.join("; "))?;
    // The service raises the bitrate in small steps, which must not cost a keyframe each.
    let mut keys = 0;
    for step in 0..6 {
        helper.send(&Command::Target {
            bitrate: 2_000_000 + step * 160_000,
            frame_rate: 30 - step,
        });
        let seen = helper.watch(Duration::from_millis(300))?;
        keys += seen.iter().filter(|seen| seen.frame.keyframe).count();
    }
    result.push(format!("{keys} keyframes in 6 small steps"));
    check(keys <= 2, || result.join("; "))?;
    helper.stop()?;
    Ok(format!("Mb/s: {}", result.join("; ")))
}

fn rate(setup: &Setup, window: &mut Window) -> Outcome {
    window.tell("mode clock");
    let mut helper = Helper::start(setup)?;
    let mut result = Vec::new();
    for wanted in [30, 15, 10, 60] {
        helper.send(&Command::Target {
            bitrate: 4_000_000,
            frame_rate: wanted,
        });
        helper.watch(Duration::from_millis(500))?;
        let seen = helper.watch(Duration::from_secs(4))?;
        let measured = seen.len() as f64 / 4.0;
        result.push(format!("{wanted} asked {measured:.1} made"));
        // Mutter gives fewer pictures than the monitor shows when asked for all of them.
        let least = if wanted == 60 { 0.5 } else { 0.85 };
        let near = (least..=1.05).contains(&(measured / f64::from(wanted)));
        check(near, || result.join(", "))?;
    }
    helper.stop()?;
    Ok(result.join(", "))
}

/// Middle, 95th percentile and largest of microseconds, in milliseconds.
fn spread(mut times: Vec<u64>) -> String {
    times.sort_unstable();
    let at = |part: usize| times[(times.len() - 1) * part / 100] as f64 / 1000.0;
    format!(
        "{:.1}/{:.1}/{:.1} ms (median/95%/max)",
        at(50),
        at(95),
        at(100)
    )
}

fn latency(setup: &Setup, window: &mut Window) -> Outcome {
    window.tell("mode clock");
    let mut helper = Helper::start(setup)?;
    let mut result = vec![helper.encoder.clone()];
    for frame_rate in [30, 60] {
        helper.send(&Command::Target {
            bitrate: 8_000_000,
            frame_rate,
        });
        helper.watch(Duration::from_secs(1))?;
        let mut seen = helper.watch(Duration::from_secs(5))?;
        // A picture repeated to sharpen it says nothing about how long the first took.
        seen.dedup_by_key(|seen| seen.clock);
        let since = |seen: &Seen, clock: u64| {
            // The target draws the clock's lower 32 bits.
            (seen.came as u32).wrapping_sub(clock as u32)
        };
        let whole: Vec<u64> = seen
            .iter()
            .map(|seen| u64::from(since(seen, seen.clock)))
            .collect();
        let encoding = seen.iter().map(|seen| seen.came - seen.frame.at).collect();
        check(whole.len() > 50, || format!("only {} frames", whole.len()))?;
        let wild = whole.iter().filter(|time| **time > 500_000).count();
        check(wild == 0, || format!("{wild} clocks were misread"))?;
        // When the compositor says each picture was on the screen.
        let shown: HashMap<u64, u64> = window
            .from
            .try_iter()
            .filter_map(|value| Some((value["clock"].as_u64()?, value["shown"].as_u64()?)))
            .collect();
        let glass: Vec<u64> = seen
            .iter()
            .filter_map(|seen| Some(seen.came.saturating_sub(*shown.get(&seen.clock)?)))
            .collect();
        check(glass.len() > 50, || {
            format!("only {} times on screen", glass.len())
        })?;
        result.push(format!(
            "{frame_rate}/s: drawn to received {}, on screen to received {}, encoding {}",
            spread(whole),
            spread(glass),
            spread(encoding)
        ));
    }
    helper.stop()?;
    Ok(result.join("; "))
}

/// Processor and NVIDIA card time the helper takes, each for five seconds.
fn cost(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    let process = helper.child.id();
    let mut result = vec![helper.encoder.clone()];
    for (mode, frame_rate) in [("still", 30), ("clock", 30), ("noise", 30), ("noise", 60)] {
        window.tell(&format!("mode {mode}"));
        helper.send(&Command::Target {
            bitrate: 8_000_000,
            frame_rate,
        });
        helper.watch(Duration::from_secs(2))?;
        let card = std::process::Command::new("nvidia-smi")
            .args(["pmon", "-s", "u", "-c", "4"])
            .stdout(std::process::Stdio::piped())
            .spawn();
        let before = processor_time(process)?;
        let seen = helper.watch(Duration::from_secs(5))?.len();
        let used = processor_time(process)? - before;
        let card = card
            .and_then(std::process::Child::wait_with_output)
            .map(|output| card_use(&String::from_utf8_lossy(&output.stdout), process))
            .unwrap_or_default();
        result.push(format!(
            "{mode} {frame_rate}/s: {seen} frames, {:.1}% of a core{card}",
            used / 5.0 * 100.0
        ));
    }
    result.push(resident(process)?);
    helper.stop()?;
    Ok(result.join("; "))
}

/// The memory a process holds.
fn resident(process: u32) -> Result<String, String> {
    let status = std::fs::read_to_string(format!("/proc/{process}/status")).map_err(text)?;
    let line = status.lines().find(|line| line.starts_with("VmRSS"));
    Ok(line.unwrap_or_default().replace('\t', " "))
}

/// Seconds a process has run on a processor.
fn processor_time(process: u32) -> Result<f64, String> {
    let stat =
        std::fs::read_to_string(format!("/proc/{process}/stat")).map_err(|e| e.to_string())?;
    // The name, in brackets, may hold spaces. Times are in hundredths of a second.
    let after_name = stat.rsplit(')').next().unwrap_or_default();
    let parts: Vec<f64> = after_name
        .split_whitespace()
        .skip(11)
        .take(2)
        .filter_map(|part| part.parse().ok())
        .collect();
    Ok(parts.iter().sum::<f64>() / 100.0)
}

/// A process's share of the card in what `nvidia-smi pmon` prints.
fn card_use(text: &str, process: u32) -> String {
    let process = process.to_string();
    let rows: Vec<Vec<&str>> = text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|row| row.get(1) == Some(&process.as_str()))
        .collect();
    let mean = |column: usize| {
        let sum = rows
            .iter()
            .filter_map(|row| row.get(column)?.parse::<f64>().ok())
            .fold(0.0, |sum, part| sum + part);
        sum / rows.len().max(1) as f64
    };
    format!(", card {:.1}%, its encoder {:.1}%", mean(3), mean(5))
}

fn press(helper: &mut Helper, code: &str, caps_lock: Option<bool>) {
    for down in [true, false] {
        helper.send(&Command::Key {
            code: code.into(),
            down,
            caps_lock,
        });
    }
}

fn hold(helper: &mut Helper, code: &str, down: bool) {
    helper.send(&Command::Key {
        code: code.into(),
        down,
        caps_lock: None,
    });
}

/// A headless session has no keyboard and no pointer until the first key and the first move, which only
/// announce them.
fn wake(helper: &mut Helper, window: &mut Window) {
    press(helper, "ShiftLeft", None);
    helper.send(&Command::PointerMove { x: 0.9, y: 0.4 });
    window.tell("focus");
    window.all(Duration::from_millis(500));
}

fn typing(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    wake(&mut helper, window);
    for code in ["KeyH", "KeyI", "Space", "Digit4", "Minus", "Backspace"] {
        press(&mut helper, code, Some(false));
    }
    hold(&mut helper, "ShiftLeft", true);
    press(&mut helper, "Digit1", None);
    press(&mut helper, "KeyZ", None);
    hold(&mut helper, "ShiftLeft", false);
    press(&mut helper, "IntlBackslash", None);
    let typed = window.typed();
    helper.stop()?;
    check(typed == "hi 4!Z<", || format!("typed {typed:?}"))?;
    Ok(format!("{typed:?}"))
}

fn caps_lock(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    wake(&mut helper, window);
    press(&mut helper, "KeyA", Some(true));
    std::thread::sleep(Duration::from_millis(100));
    press(&mut helper, "KeyB", Some(true));
    helper.send(&Command::Text { text: "mix".into() });
    std::thread::sleep(Duration::from_millis(100));
    press(&mut helper, "KeyC", Some(true));
    press(&mut helper, "KeyD", Some(false));
    std::thread::sleep(Duration::from_millis(100));
    press(&mut helper, "CapsLock", Some(true));
    press(&mut helper, "KeyE", Some(true));
    let typed = window.typed();
    helper.stop()?;
    // The lock goes back to how it was, so a plain key is small again.
    let mut helper = Helper::start(setup)?;
    wake(&mut helper, window);
    press(&mut helper, "KeyF", None);
    let after = window.typed();
    helper.stop()?;
    check(typed == "ABmixCdE" && after == "ABmixCdEf", || {
        format!("typed {typed:?}, then {after:?}")
    })?;
    Ok(format!("{typed:?}, after the end {after:?}"))
}

fn unicode(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    wake(&mut helper, window);
    let wanted = "Grüße, naïve café; 中文 ±½ Привет 😀\nline 2\t{}[]|\\~`";
    let begun = Instant::now();
    helper.send(&Command::Text {
        text: wanted.into(),
    });
    let typed = window.typed();
    let took = begun.elapsed();
    helper.stop()?;
    check(typed == wanted, || format!("typed {typed:?}"))?;
    Ok(format!(
        "{} characters in under {took:?}",
        wanted.chars().count()
    ))
}

fn pointer(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    let screen = shell("JSON.stringify([global.screen_width, global.screen_height])");
    let digits: Vec<f64> = screen
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect();
    let [width, height] = digits[..] else {
        return Err(format!("no screen size in {screen}"));
    };
    wake(&mut helper, window);
    let mut worst = 0f64;
    let mut places = 0;
    for column in 0..12 {
        for row in 0..8 {
            // Every pixel's middle is as good as another; these reach the edges.
            let x = (f64::from(column) / 11.0 * (width - 1.0)).floor() + 0.5;
            let y = (f64::from(row) / 7.0 * (height - 1.0)).floor() + 0.5;
            helper.send(&Command::PointerMove {
                x: x / width,
                y: y / height,
            });
            let Some(seen) = window.wait("x", Duration::from_millis(500)) else {
                return Err(format!("nothing moved for {x},{y}"));
            };
            let off = |name: &str, wanted: f64| {
                seen[name]
                    .as_f64()
                    .map_or(f64::MAX, |seen| (seen - wanted).abs())
            };
            worst = worst.max(off("x", x)).max(off("y", y));
            places += 1;
        }
    }
    helper.stop()?;
    check(worst < 0.5, || format!("off by {worst} pixels"))?;
    Ok(format!(
        "{places} places on {width}x{height}, at most {worst:.3} pixels off"
    ))
}

fn buttons(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    wake(&mut helper, window);
    helper.send(&Command::PointerMove { x: 0.3, y: 0.6 });
    window.all(Duration::from_millis(400));
    let mut seen = Vec::new();
    for button in [Button::Left, Button::Middle, Button::Back, Button::Forward] {
        for down in [true, false] {
            helper.send(&Command::PointerButton { button, down });
        }
        for value in window.all(Duration::from_millis(200)) {
            if let Some(number) = value["button"].as_u64() {
                seen.push((number, value["down"] == true));
            }
        }
    }
    let wanted: Vec<(u64, bool)> = [1, 2, 8, 9]
        .into_iter()
        .flat_map(|number| [(number, true), (number, false)])
        .collect();
    check(seen == wanted, || format!("buttons {seen:?}"))?;
    let mut turned = Vec::new();
    for (dx, dy) in [(0, 120), (0, -240), (120, 0), (0, 30)] {
        helper.send(&Command::Wheel { dx, dy });
        let (mut x, mut y) = (0.0, 0.0);
        for value in window.all(Duration::from_millis(300)) {
            x += value["dx"].as_f64().unwrap_or(0.0);
            y += value["dy"].as_f64().unwrap_or(0.0);
        }
        turned.push((x, y));
    }
    helper.stop()?;
    check(
        turned[..3] == [(0.0, 1.0), (0.0, -2.0), (1.0, 0.0)] && turned[3].1 > 0.0,
        || format!("wheel {turned:?}"),
    )?;
    Ok(format!("left, middle, back, forward; wheel {turned:?}"))
}

fn clipboard(setup: &Setup, window: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    wake(&mut helper, window);
    // What the clipboard held before.
    let _ = helper.any_event(Duration::from_millis(500));
    let long = "é中😀 ".repeat(50_000);
    for wanted in ["plain", "Zwölf ± 中文 😀\nsecond line", &long] {
        helper.send(&Command::SetClipboard {
            text: wanted.into(),
        });
        let got = window.wait("clipboard", Duration::from_secs(5));
        let got = got.as_ref().and_then(|value| value["clipboard"].as_str());
        check(got == Some(wanted), || {
            format!("{} bytes arrived as {:?}", wanted.len(), got.map(str::len))
        })?;
        let copied = format!("from here: {wanted}");
        window.tell(&format!("copy {}", Value::from(copied.as_str())));
        match helper.any_event(Duration::from_secs(5))? {
            Event::Clipboard { text } if text == copied => {}
            Event::Clipboard { text } => return Err(format!("{} bytes came back", text.len())),
            other => return Err(format!("{other:?} instead of the clipboard")),
        }
    }
    helper.stop()?;
    Ok(format!("both ways, up to {} bytes", long.len()))
}

fn viewport(setup: &Setup, _: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    let full = helper.size;
    let mut result = Vec::new();
    for size in [Some((1280, 1000)), Some((641, 361)), None] {
        // A window dragged through many sizes ends in one change.
        for step in 0..10 {
            let size = size.map(|(width, height)| (width + 10 * (9 - step), height));
            helper.send(&Command::Viewport { size });
            std::thread::sleep(Duration::from_millis(10));
        }
        let asked = Instant::now();
        let resized = helper.event(Duration::from_secs(5))?;
        let took = asked.elapsed();
        let Event::Resized { width, height } = resized else {
            return Err(format!("{resized:?} instead of a new size"));
        };
        helper.decoder = Decoder::new(setup.codec)?;
        let seen = helper.watch(Duration::from_secs(1))?;
        let (first, last) = (
            seen.first().ok_or("no frame")?,
            seen.last().ok_or("no frame")?,
        );
        let shown = (last.picture.width as u32, last.picture.height as u32);
        let error = colour_error(&last.picture);
        check(
            first.frame.keyframe && shown == (width, height) && error <= 16,
            || format!("{shown:?} for {width}x{height}, colours off by {error}"),
        )?;
        result.push(format!("{width}x{height} after {} ms", took.as_millis()));
    }
    check(
        result[2].starts_with(&format!("{}x{} ", full.0, full.1)),
        || result.join(", "),
    )?;
    helper.stop()?;
    Ok(result.join(", "))
}

/// Presses a key and a button, ends the helper and tells what the window saw let go.
fn let_go(
    setup: &Setup,
    window: &mut Window,
    end: impl FnOnce(Helper) -> Result<(), String>,
) -> Outcome {
    // As beside a real keyboard: with the last one gone, the window would only lose the focus.
    let mut other = Helper::start(setup)?;
    wake(&mut other, window);
    let mut helper = Helper::start(setup)?;
    helper.send(&Command::PointerMove { x: 0.3, y: 0.6 });
    hold(&mut helper, "ControlLeft", true);
    hold(&mut helper, "KeyG", true);
    helper.send(&Command::PointerButton {
        button: Button::Left,
        down: true,
    });
    window.all(Duration::from_millis(400));
    end(helper)?;
    let seen = window.all(Duration::from_millis(500));
    let up = |field: &str, value: u64| {
        seen.iter()
            .any(|seen| seen[field] == value && seen["down"] == false)
    };
    check(up("key", 29) && up("key", 34) && up("button", 1), || {
        format!("only {seen:?}")
    })?;
    Ok("Ctrl, G and the left button were let go".into())
}

fn release(setup: &Setup, window: &mut Window) -> Outcome {
    let_go(setup, window, Helper::stop)
}

fn killed(setup: &Setup, window: &mut Window) -> Outcome {
    let_go(setup, window, |mut helper| {
        helper.child.kill().map_err(text)
    })
}

/// As systemd ends what is left of a service.
fn terminated(setup: &Setup, window: &mut Window) -> Outcome {
    let_go(setup, window, |mut helper| {
        std::process::Command::new("kill")
            .arg(helper.child.id().to_string())
            .status()
            .map_err(text)?;
        helper.gone(Duration::from_secs(5))
    })
}

/// The reason in the event that ends a helper, once it has ended cleanly.
fn ended(helper: &mut Helper) -> Outcome {
    loop {
        if let Event::Ended { reason } = helper.event(Duration::from_secs(5))? {
            helper.gone(Duration::from_secs(5))?;
            return Ok(reason);
        }
    }
}

/// Needs `MONITORS=1280x720` beside a 1920x1080 one.
fn monitors(setup: &Setup, _: &mut Window) -> Outcome {
    let main = ["--logical-monitor", "--monitor", "Meta-0"];
    let plain = [&main[..], &["--scale", "1"]].concat();
    let second = ["--logical-monitor", "--monitor", "Meta-1"];
    let beside = ["--right-of", "Meta-0"];
    // What to set, the picture's size then, a place in it and where the pointer should be.
    let steps = [
        (
            [&plain[..], &second, &beside, &["--primary"]].concat(),
            (1280, 720),
            (0.5, 0.5),
            (2560, 360),
        ),
        (
            [&main[..], &["--scale", "2", "--primary"], &second, &beside].concat(),
            (1920, 1080),
            (0.25, 0.75),
            (240, 405),
        ),
        (
            [&second[..], &["--primary"]].concat(),
            (1280, 720),
            (0.25, 0.5),
            (320, 360),
        ),
        (
            [
                &main[..],
                &["--scale", "1.5", "--primary"],
                &second,
                &beside,
            ]
            .concat(),
            (1920, 1080),
            (0.5, 0.5),
            (640, 360),
        ),
    ];
    lay_out(&BESIDE)?;
    let mut helper = Helper::start(setup)?;
    check(helper.size == (1920, 1080), || {
        format!("{:?} at first", helper.size)
    })?;
    helper.send(&Command::PointerMove { x: 0.1, y: 0.1 });
    let mut result = Vec::new();
    for (arguments, size, (x, y), place) in steps {
        let set = std::process::Command::new("gdctl")
            .arg("set")
            .args(&arguments)
            .status()
            .map_err(text)?;
        check(set.success(), || format!("gdctl {arguments:?}: {set}"))?;
        let changed = Instant::now();
        let event = helper.event(Duration::from_secs(5))?;
        let took = changed.elapsed().as_millis();
        let wanted = Event::Resized {
            width: size.0,
            height: size.1,
        };
        check(event == wanted, || format!("{event:?} after {arguments:?}"))?;
        helper.decoder = Decoder::new(setup.codec)?;
        let seen = helper.watch(Duration::from_millis(700))?;
        check(seen.first().is_some_and(|seen| seen.frame.keyframe), || {
            "no keyframe after the change".into()
        })?;
        helper.send(&Command::PointerMove { x, y });
        std::thread::sleep(Duration::from_millis(200));
        let there = shell("global.get_pointer().slice(0, 2).join()");
        check(there.contains(&format!("{},{}", place.0, place.1)), || {
            format!("the pointer is at {there}, not {place:?}, after {arguments:?}")
        })?;
        result.push(format!("{}x{} after {took} ms", size.0, size.1));
    }
    helper.stop()?;
    Ok(result.join(", "))
}

/// The second monitor to the right of the first, for `gdctl`.
const BESIDE: [&str; 11] = [
    "--logical-monitor",
    "--monitor",
    "Meta-0",
    "--scale",
    "1",
    "--primary",
    "--logical-monitor",
    "--monitor",
    "Meta-1",
    "--right-of",
    "Meta-0",
];

/// Lays the monitors out as `gdctl` names them and waits until the shell has followed.
fn lay_out(arguments: &[&str]) -> Result<(), String> {
    let set = std::process::Command::new("gdctl")
        .arg("set")
        .args(arguments)
        .status()
        .map_err(text)?;
    check(set.success(), || format!("gdctl {arguments:?}: {set}"))?;
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// Moves the target's window to a monitor, which it fills.
fn put_window(monitor: usize) {
    act(&format!(
        "global.get_window_actors().map(a => a.meta_window).find(w => w.fullscreen) \
         .move_to_monitor({monitor})"
    ));
    std::thread::sleep(Duration::from_millis(700));
}

/// Paints a monitor whole, in front of everything, or takes the paint away again.
fn paint_monitor(index: usize, colour: Option<&str>) {
    let paint = colour.map_or(String::new(), |colour| {
        format!(
            "const m = Main.layoutManager.monitors[{index}]; \
             global.paint = new imports.gi.St.Widget({{style: 'background-color: {colour}', \
             x: m.x, y: m.y, width: m.width, height: m.height}}); \
             Main.uiGroup.add_child(global.paint);"
        )
    });
    act(&format!(
        "(() => {{ global.paint?.destroy(); global.paint = null; {paint} return true; }})()"
    ));
}

/// Asks for the next view and gives its name, the picture's size and a picture of it.
fn step(helper: &mut Helper, setup: &Setup) -> Result<(String, Picture, Duration), String> {
    let asked = Instant::now();
    helper.send(&Command::NextView);
    let event = helper.event(Duration::from_secs(5))?;
    let Event::View { view } = event else {
        return Err(format!("{event:?} instead of a view"));
    };
    let Event::Resized { width, height } = helper.event(Duration::from_secs(5))? else {
        return Err(format!("no new size for {view}"));
    };
    let took = asked.elapsed();
    helper.size = (width, height);
    helper.decoder = Decoder::new(setup.codec)?;
    let mut seen = helper.watch(Duration::from_millis(500))?;
    check(seen.first().is_some_and(|seen| seen.frame.keyframe), || {
        format!("no keyframe for {view}")
    })?;
    let last = seen.pop().ok_or("no frame")?;
    Ok((view.to_string(), last.picture, took))
}

/// Needs `MONITORS=1280x720` beside a 1920x1080 one: steps through the views, with a monitor that goes
/// away and comes back in each.
fn views(setup: &Setup, _: &mut Window) -> Outcome {
    let first = &BESIDE[..6];
    lay_out(&BESIDE)?;
    put_window(0);
    paint_monitor(1, Some("#ff8000"));
    let mut helper = Helper::start(setup)?;
    let mut result = Vec::new();
    let orange = |picture: &Picture, x: f64, y: f64| {
        let [red, green, blue] = picture.at(x, y);
        red > 235 && (110..=146).contains(&green) && blue < 20
    };
    for (name, size) in [
        ("Meta-1", (1280, 720)),
        ("all", (3200, 1080)),
        ("Meta-0", (1920, 1080)),
    ] {
        let (view, mut picture, took) = step(&mut helper, setup)?;
        check(view == name && helper.size == size, || {
            format!("{view} at {:?} instead of {name}", helper.size)
        })?;
        let right = match name {
            "Meta-1" => orange(&picture, 0.02, 0.02) && orange(&picture, 0.98, 0.98),
            "Meta-0" => colour_error(&picture) <= 12,
            _ => {
                // Right of the first monitor's edge, down to where the second one ends.
                let second = orange(&picture, 0.605, 0.01) && orange(&picture, 0.99, 0.65);
                let gap = picture.at(0.8, 0.9);
                picture.window = [0.0, 0.0, 0.6, 1.0];
                second && gap.iter().all(|part| *part < 12) && colour_error(&picture) <= 12
            }
        };
        check(right, || format!("{view} shows something else"))?;
        result.push(format!("{view} after {} ms", took.as_millis()));
        // The same layout set again must not leave the picture standing still.
        lay_out(&BESIDE)?;
        put_window(0);
        let shown = usize::from(name == "Meta-1");
        paint_monitor(shown, Some("#00ff80"));
        let seen = helper.watch(Duration::from_millis(1200))?;
        let follows = seen.last().is_some_and(|seen| {
            let [red, green, blue] = seen.picture.at(0.02, 0.5);
            red < 20 && green > 235 && (110..=146).contains(&blue)
        });
        paint_monitor(1, Some("#ff8000"));
        check(follows, || {
            format!("{view} stands still after the same layout")
        })?;
    }
    // From here on the monitor beside goes away and comes back, in the view of it and in that of all.
    for (name, size) in [("Meta-1", (1280, 720)), ("all", (3200, 1080))] {
        step(&mut helper, setup)?;
        for (layout, wanted) in [(first, (1920, 1080)), (&BESIDE[..], size)] {
            lay_out(layout)?;
            let event = helper.event(Duration::from_secs(5))?;
            let resized = Event::Resized {
                width: wanted.0,
                height: wanted.1,
            };
            check(event == resized, || {
                format!("{event:?}, not {wanted:?}, in {name}")
            })?;
            helper.decoder = Decoder::new(setup.codec)?;
            helper.watch(Duration::from_millis(300))?;
        }
        result.push(format!("{name} without it and with it again"));
    }
    // With one monitor a step does nothing.
    lay_out(first)?;
    helper.event(Duration::from_secs(5))?;
    helper.send(&Command::NextView);
    helper.decoder = Decoder::new(setup.codec)?;
    let nothing = helper.event(Duration::from_millis(1200));
    lay_out(&BESIDE)?;
    paint_monitor(1, None);
    check(nothing.is_err(), || format!("{nothing:?} with one monitor"))?;
    helper.stop()?;
    Ok(result.join(", "))
}

/// Needs a second monitor: asks for the next view faster than there is a picture of any, then many times
/// more, and looks at the helper's memory.
fn switches(setup: &Setup, _: &mut Window) -> Outcome {
    lay_out(&BESIDE)?;
    let mut helper = Helper::start(setup)?;
    let process = helper.child.id();
    let mut sizes = Vec::new();
    for round in 0..4 {
        for _ in 0..12 {
            helper.send(&Command::NextView);
            let pause = if round == 0 { 0 } else { 600 };
            std::thread::sleep(Duration::from_millis(pause));
        }
        // Whatever comes last, there are pictures of it.
        helper.decoder = Decoder::new(setup.codec)?;
        while helper.any_event(Duration::from_secs(1)).is_ok() {
            helper.decoder = Decoder::new(setup.codec)?;
        }
        let seen = helper.watch(Duration::from_secs(1))?.len();
        check(seen >= 3, || format!("{seen} frames after round {round}"))?;
        sizes.push(resident(process)?);
    }
    helper.stop()?;
    Ok(format!("48 switches; {}", sizes.join(", ")))
}

/// The middle of the violet mark in a picture, as fractions of it.
fn mark(picture: &Picture) -> Option<(f64, f64)> {
    let (mut x, mut y, mut count) = (0.0, 0.0, 0.0);
    for row in 0..picture.height {
        for column in 0..picture.width {
            let pixel = &picture.data[row * picture.stride + column * 3..][..3];
            // Its edges blend with what is beside them, evenly on all sides.
            if (90..170).contains(&pixel[0]) && pixel[1] < 60 && pixel[2] > 200 {
                x += column as f64 + 0.5;
                y += row as f64 + 0.5;
                count += 1.0;
            }
        }
    }
    (count > 100.0).then(|| {
        (
            x / count / picture.width as f64,
            y / count / picture.height as f64,
        )
    })
}

/// Needs a second monitor. In several layouts and in every view, points at marks where the picture shows
/// them and asks the shell where the pointer is.
fn aim(setup: &Setup, _: &mut Window) -> Outcome {
    let layouts: [&[&str]; 5] = [
        &BESIDE,
        // The primary is not at the origin.
        &[
            "--logical-monitor",
            "--monitor",
            "Meta-1",
            "--logical-monitor",
            "--monitor",
            "Meta-0",
            "--primary",
            "--right-of",
            "Meta-1",
            "--y",
            "300",
        ],
        &[
            "--logical-monitor",
            "--monitor",
            "Meta-0",
            "--scale",
            "2",
            "--primary",
            "--logical-monitor",
            "--monitor",
            "Meta-1",
            "--right-of",
            "Meta-0",
        ],
        &[
            "--logical-monitor",
            "--monitor",
            "Meta-0",
            "--scale",
            "1.5",
            "--primary",
            "--logical-monitor",
            "--monitor",
            "Meta-1",
            "--below",
            "Meta-0",
        ],
        &[
            "--logical-monitor",
            "--monitor",
            "Meta-0",
            "--primary",
            "--logical-monitor",
            "--monitor",
            "Meta-1",
            "--transform",
            "90",
            "--left-of",
            "Meta-0",
        ],
    ];
    let mut result = Vec::new();
    for layout in layouts {
        lay_out(layout)?;
        act(
            "global.mark = new imports.gi.St.Widget({style: 'background-color: #8000ff', width: 24, height: 24}); \
               Main.uiGroup.add_child(global.mark)",
        );
        let places = numbers(&shell(
            "Main.layoutManager.monitors.map(m => [m.x, m.y, m.width, m.height].join()).join(' ')",
        ));
        let mut helper = Helper::start(setup)?;
        // The first move only makes the pointer known.
        helper.send(&Command::PointerMove { x: 0.5, y: 0.5 });
        let mut sizes = Vec::new();
        let mut worst = 0f64;
        for _ in 0..3 {
            let (view, ..) = step(&mut helper, setup)?;
            sizes.push(format!("{view} {}x{}", helper.size.0, helper.size.1));
            let mut found = 0;
            for monitor in places.as_chunks::<4>().0 {
                for (x, y) in [(0.0, 0.0), (0.37, 0.61), (1.0, 1.0)] {
                    let x = (monitor[0] + x * (monitor[2] - 24.0)).floor();
                    let y = (monitor[1] + y * (monitor[3] - 24.0)).floor();
                    act(&format!("global.mark.set_position({x}, {y})"));
                    let seen = helper.watch(Duration::from_millis(400))?;
                    let Some((at_x, at_y)) = seen.last().and_then(|seen| mark(&seen.picture))
                    else {
                        // On the other monitor.
                        continue;
                    };
                    found += 1;
                    helper.send(&Command::PointerMove { x: at_x, y: at_y });
                    std::thread::sleep(Duration::from_millis(60));
                    let there = numbers(&shell("global.get_pointer().slice(0, 2).join()"));
                    // The answer is in whole units, and the mark's middle lies between two of them.
                    let off = (there[0] + 0.5 - x - 12.0)
                        .abs()
                        .max((there[1] + 0.5 - y - 12.0).abs());
                    worst = worst.max(off);
                }
            }
            check(found == if view == "all" { 6 } else { 3 }, || {
                format!("{found} marks seen in {view} of {places:?}")
            })?;
        }
        helper.stop()?;
        act("global.mark.destroy()");
        result.push(format!(
            "{places:?} {}: at most {worst:.2} off",
            sizes.join(", ")
        ));
        check(worst <= 1.0, || result.join("; "))?;
    }
    lay_out(layouts[0])?;
    Ok(result.join("; "))
}

/// Needs `MONITORS=1280x720` beside a 1920x1080 one: scrolls on the second monitor and drags over the
/// edge between the two, in the view of both.
fn across(setup: &Setup, window: &mut Window) -> Outcome {
    let setup = &Setup {
        helper: setup.helper.clone(),
        codec: setup.codec,
        encoder: setup.encoder.clone(),
        monitor: Some("all".into()),
    };
    lay_out(&BESIDE)?;
    put_window(0);
    let mut helper = Helper::start(setup)?;
    wake(&mut helper, window);
    let at = |x: f64, y: f64| Command::PointerMove {
        x: x / 3200.0,
        y: y / 1080.0,
    };
    helper.send(&at(1700.5, 500.5));
    let button = |down| Command::PointerButton {
        button: Button::Left,
        down,
    };
    helper.send(&button(true));
    window.all(Duration::from_millis(300));
    let mut path = Vec::new();
    for x in (1700..2300).step_by(50) {
        helper.send(&at(f64::from(x) + 0.5, 500.5));
        let seen = window.wait("x", Duration::from_millis(500));
        path.push(seen.and_then(|seen| seen["x"].as_f64()).unwrap_or(-1.0) as i32);
    }
    helper.send(&button(false));
    let end = window.all(Duration::from_millis(300));
    let up = end
        .iter()
        .any(|seen| seen["button"] == 1 && seen["down"] == false);
    let wanted: Vec<i32> = (1700..2300).step_by(50).collect();
    // The first place is where the pointer was already.
    check(up && path[1..] == wanted[1..], || {
        format!("dragged along {path:?}, let go {up}")
    })?;
    // Beside the top bar, where GNOME holds up a pointer that leaves the monitor.
    for x in [1900, 1940] {
        helper.send(&at(f64::from(x) + 0.5, 5.5));
        std::thread::sleep(Duration::from_millis(100));
        let there = shell("global.get_pointer().slice(0, 2).join()");
        check(there.contains(&format!("{x},5")), || {
            format!("the pointer is at {there}, not {x},5")
        })?;
    }
    // The window goes to the second monitor, whole.
    put_window(1);
    helper.send(&at(2560.5, 360.5));
    let there = window.all(Duration::from_millis(400));
    helper.send(&Command::Wheel { dx: 0, dy: 240 });
    let turned: f64 = window
        .all(Duration::from_millis(400))
        .iter()
        .filter_map(|seen| seen["dy"].as_f64())
        .sum();
    let part = window_part()?;
    put_window(0);
    helper.stop()?;
    let last = there
        .iter()
        .rev()
        .find_map(|seen| Some((seen["x"].as_f64()?, seen["y"].as_f64()?)));
    check(part[0] == 0.6 && turned == 2.0, || {
        format!("{turned} notches at {last:?} in {part:?}")
    })?;
    Ok(format!(
        "dragged to {:?}, then {turned} notches at {last:?} on the second",
        path.last()
    ))
}

fn stopped(setup: &Setup, _: &mut Window) -> Outcome {
    let mut helper = Helper::start(setup)?;
    // What the sharing button in the top bar does.
    shell("Main.panel.statusArea.screenSharing._stopSharing()");
    let reason = ended(&mut helper)?;
    check(reason == "stoppedOnDesktop", || reason.clone())?;
    Ok(reason)
}

/// Asks the private logind of `system.js`, as `loginctl` asks the real one.
fn logind(method: &str) -> Result<(), String> {
    let status = std::process::Command::new("gdbus")
        .args(["call", "--system", "--dest", "org.freedesktop.login1"])
        .args(["--object-path", "/org/freedesktop/login1", "--method"])
        .arg(format!("org.freedesktop.login1.Manager.{method}"))
        .arg("auto")
        .stdout(Stdio::null())
        .status()
        .map_err(text)?;
    check(status.success(), || format!("{method}: {status}"))
}

fn locked(setup: &Setup, _: &mut Window) -> Outcome {
    // GNOME Shell leaves remote sessions alone on a headless machine. This one passes for a machine
    // with a screen; everything after that is the shell's own code.
    shell("global.backend.is_headless = () => false");
    let mut helper = Helper::start(setup)?;
    let locking = Instant::now();
    logind("LockSession")?;
    let mode = shell("Main.sessionMode.currentMode");
    let reason = ended(&mut helper)?;
    let told = locking.elapsed();
    check(
        reason == "screenLocked" && mode.contains("unlock-dialog"),
        || format!("{reason} in {mode}"),
    )?;
    let refused = match Helper::start(setup) {
        Ok(_) => return Err("a session started behind the lock screen".into()),
        Err(why) => why,
    };
    check(refused.contains("screenLocked"), || refused.clone())?;
    logind("UnlockSession")?;
    let unlocked = Instant::now();
    let mut helper = Helper::start(setup)?;
    let ready = unlocked.elapsed();
    let seen = helper.watch(Duration::from_secs(1))?;
    let error = seen.last().map(|seen| colour_error(&seen.picture));
    helper.stop()?;
    Ok(format!(
        "told {reason} {} ms after the lock; while locked a start is refused ({refused}); ready {} ms \
         after the unlock, colours within {error:?}",
        told.as_millis(),
        ready.as_millis()
    ))
}
