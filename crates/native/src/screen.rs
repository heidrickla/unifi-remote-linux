use crate::{logind::Desktop, store::SourceChoice, video::Feed};
use source::{Codec, Command, Event, Frame, FromSource, View, read_from_source, write_command};
use std::{
    io,
    process::{Child, Stdio},
    sync::{Arc, Mutex, mpsc as threads},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
const PATIENCE: Duration = Duration::from_secs(6);
#[derive(Clone)]
pub struct Sources;
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub enum Kind {
    Desktop(Desktop),
    Console,
    LockPage(Desktop),
}
impl Sources {
    pub fn choose(&self, _: SourceChoice) -> Result<Kind, &'static str> {
        Ok(Kind::Desktop(Desktop))
    }
    pub fn lock_page(&self, _: Desktop) -> Result<Kind, &'static str> {
        Err("Local login required")
    }
}
impl Kind {
    pub fn remember_lock(&self, _: bool, _: &mut Option<Desktop>) {}
    pub fn name(&self) -> &'static str {
        "desktop"
    }
}
/// A frame and which source of the session it came from.
#[derive(Debug)]
pub struct Shown {
    /// Counts the session's sources.
    pub source: u32,
    pub codec: Codec,
    pub frame: Frame,
}

/// Startup only retries before any input or video is admitted to the viewer.
const FIRST_KEYFRAME: Duration = Duration::from_secs(4);
const STOP_POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EncoderMode {
    Hardware,
    Software,
}

fn preferred_encoder(arch: &str, intel_model: Option<u32>) -> EncoderMode {
    // Broadwell, unknown Intel CPUs, and Rosetta are conservative. Only known newer
    // Intel models are eligible; VideoToolbox itself must still confirm acceleration.
    if arch == "aarch64"
        || (arch == "x86_64"
            && intel_model
                .is_some_and(|m| matches!(m, 78 | 94 | 142 | 158 | 125 | 126 | 165 | 166 | 167)))
    {
        EncoderMode::Hardware
    } else {
        EncoderMode::Software
    }
}
fn local_encoder() -> EncoderMode {
    let model = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "machdep.cpu.model"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok());
    preferred_encoder(std::env::consts::ARCH, model)
}

#[derive(Default)]
struct Process {
    child: Option<Child>,
    cancelled: bool,
}
struct Worker {
    commands: threads::Sender<Command>,
    packets: threads::Receiver<io::Result<Option<FromSource>>>,
}
impl Worker {
    fn start(
        app: &std::path::Path,
        mode: EncoderMode,
        process: &Mutex<Process>,
    ) -> io::Result<Self> {
        let mut state = process
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.cancelled {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "screen cancelled",
            ));
        }
        let mut child = std::process::Command::new(app)
            .arg("--display")
            .arg(match mode {
                EncoderMode::Hardware => "--hardware-encoder",
                EncoderMode::Software => "--software-encoder",
            })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut socket = child.stdout.take().unwrap();
        let mut writer = child.stdin.take().unwrap();
        state.child = Some(child);
        let (commands, to_write) = threads::channel();
        thread::spawn(move || {
            for command in to_write {
                if write_command(&mut writer, &command).is_err() {
                    break;
                }
            }
        });
        let (send, packets) = threads::sync_channel(4);
        thread::spawn(move || {
            loop {
                let packet = read_from_source(&mut socket);
                let done = !matches!(&packet, Ok(Some(_)));
                if send.send(packet).is_err() || done {
                    break;
                }
            }
        });
        Ok(Self { commands, packets })
    }
}

/// A running source. Dropping it cancels the supervisor and terminates its current worker.
pub struct Screen {
    process: Arc<Mutex<Process>>,
    commands: Arc<threads::Sender<Command>>,
    gone: oneshot::Receiver<()>,
}
impl Screen {
    pub fn start(
        sources: &Sources,
        kind: &Kind,
        view: &View,
        source: u32,
        events: mpsc::Sender<Option<Event>>,
        frames: Feed,
    ) -> io::Result<Self> {
        let _ = (sources, kind, view);
        let app = std::env::current_exe()?.with_file_name("Northstar");
        let mode = local_encoder();
        let process = Arc::new(Mutex::new(Process::default()));
        let worker = Worker::start(&app, mode, &process)?;
        let (commands, to_write) = threads::channel();
        let commands = Arc::new(commands);
        frames.select(source, Arc::downgrade(&commands));
        let (gone_now, gone) = oneshot::channel();
        let state = Arc::clone(&process);
        thread::spawn(move || {
            supervise(
                &app,
                mode,
                worker,
                &state,
                to_write,
                source,
                &events,
                &frames,
                FIRST_KEYFRAME,
            );
            if let Err(error) = reap(&state) {
                log::warn!("the desktop helper: {error}");
            }
            let _ = events.blocking_send(None);
            let _ = gone_now.send(());
        });
        Ok(Self {
            process,
            commands,
            gone,
        })
    }
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
    pub async fn stop(mut self) {
        self.send(Command::Stop);
        if tokio::time::timeout(PATIENCE, &mut self.gone)
            .await
            .is_err()
        {
            log::warn!("the screen source did not stop in time");
        }
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let mut state = self
            .process
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.cancelled = true;
        if let Err(error) = terminate(&mut state) {
            log::warn!("terminating the screen source: {error}");
        }
    }
}

// Accept only a keyframe with SPS/PPS/IDR; a callback with no usable picture is not success.
fn first_keyframe(frame: &Frame) -> bool {
    if !frame.keyframe {
        return false;
    }
    let mut found = [false; 3];
    for bytes in frame.data.windows(4) {
        if bytes[..3] == [0, 0, 1] {
            match bytes[3] & 31 {
                7 => found[0] = true,
                8 => found[1] = true,
                5 => found[2] = true,
                _ => {}
            }
        }
    }
    found.into_iter().all(|v| v)
}

#[allow(clippy::too_many_arguments)]
fn supervise(
    app: &std::path::Path,
    mut mode: EncoderMode,
    mut worker: Worker,
    process: &Mutex<Process>,
    commands: threads::Receiver<Command>,
    source: u32,
    events: &mpsc::Sender<Option<Event>>,
    frames: &Feed,
    first_keyframe_within: Duration,
) {
    let mut start = None;
    let mut target = None;
    let mut ready = None;
    let mut deadline = None;
    let mut running = false;
    let mut stopping = false;
    let mut said_codecs = false;
    loop {
        if process
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancelled
        {
            return;
        }
        // Do not replay input, and do not grant it until a valid first frame arrives.
        // Limit each iteration so a busy input queue cannot starve the startup timer.
        for _ in 0..64 {
            match commands.try_recv() {
                Ok(Command::Stop) => {
                    stopping = true;
                    deadline = None;
                    let _ = worker.commands.send(Command::Stop);
                    break;
                }
                Ok(command) if !stopping => {
                    match &command {
                        Command::Start { .. } if start.is_none() => {
                            start = Some(command.clone());
                            deadline = Some(Instant::now() + first_keyframe_within);
                        }
                        Command::Start { .. } => continue,
                        Command::Target { .. } => target = Some(command.clone()),
                        Command::Keyframe | Command::Viewport { .. } => {}
                        _ if !running => continue,
                        _ => {}
                    }
                    let _ = worker.commands.send(command);
                }
                Ok(_) => {}
                Err(threads::TryRecvError::Empty) => break,
                Err(threads::TryRecvError::Disconnected) => return,
            }
        }
        let retry = match worker.packets.recv_timeout(STOP_POLL) {
            Ok(Ok(Some(FromSource::Event(Event::Codecs { codecs })))) => {
                if !said_codecs {
                    said_codecs = true;
                    let _ = events.blocking_send(Some(Event::Codecs { codecs }));
                }
                false
            }
            Ok(Ok(Some(FromSource::Event(event @ Event::Ready { .. })))) if !running => {
                ready = Some(event);
                false
            }
            Ok(Ok(Some(FromSource::Event(Event::Failed { ref code, .. }))))
                if !running
                    && !stopping
                    && start.is_some()
                    && mode == EncoderMode::Hardware
                    && code == "encoder" =>
            {
                true
            }
            Ok(Ok(Some(FromSource::Event(
                event @ (Event::Failed { .. } | Event::Ended { .. }),
            )))) => {
                let _ = events.blocking_send(Some(event));
                return;
            }
            Ok(Ok(Some(FromSource::Event(event)))) => {
                let _ = events.blocking_send(Some(event));
                false
            }
            Ok(Ok(Some(FromSource::Frame(frame)))) => {
                if !running
                    && !stopping
                    && first_keyframe(&frame)
                    && let Some(event) = ready.take()
                {
                    if events.blocking_send(Some(event)).is_err() {
                        return;
                    }
                    running = true;
                    deadline = None;
                }
                if running && !stopping {
                    frames.push(Shown {
                        source,
                        codec: Codec::H264,
                        frame,
                    });
                }
                false
            }
            Err(threads::RecvTimeoutError::Timeout) => false,
            // No fallback after a permission failure, exit, or stop. Only the explicit encoder
            // failure and the first-keyframe deadline are eligible.
            _ => return,
        };
        if !stopping && !running && (retry || deadline.is_some_and(|end| Instant::now() >= end)) {
            if mode == EncoderMode::Software {
                let _ = events.blocking_send(Some(Event::Failed {
                    code: "encoder".into(),
                    message: "No usable H.264 first keyframe before deadline".into(),
                }));
                return;
            }
            log::warn!(
                "Northstar hardware encoder did not deliver a first keyframe; retrying software"
            );
            if terminate(
                &mut process
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
            .is_err()
            {
                return;
            }
            mode = EncoderMode::Software;
            ready = None;
            let Ok(next) = Worker::start(app, mode, process) else {
                return;
            };
            worker = next;
            if let Some(command) = start.clone() {
                let _ = worker.commands.send(command);
            }
            if let Some(command) = target.clone() {
                let _ = worker.commands.send(command);
            }
            deadline = Some(Instant::now() + first_keyframe_within);
        }
    }
}

fn terminate(state: &mut Process) -> io::Result<()> {
    if let Some(child) = state.child.as_mut()
        && child.try_wait()?.is_none()
    {
        child.kill()?;
        child.wait()?;
    }
    state.child = None;
    Ok(())
}
fn reap(process: &Mutex<Process>) -> io::Result<()> {
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        {
            let mut state = process
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(child) = state.child.as_mut() {
                if child.try_wait()?.is_some() {
                    state.child = None;
                    return Ok(());
                }
            } else {
                return Ok(());
            }
            if Instant::now() > end {
                return terminate(&mut state);
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoder_policy_is_conservative() {
        for m in [61, 71, 79, 86, 0, 999] {
            assert_eq!(preferred_encoder("x86_64", Some(m)), EncoderMode::Software);
        }
        assert_eq!(preferred_encoder("x86_64", None), EncoderMode::Software);
        assert_eq!(
            preferred_encoder("x86_64", Some(158)),
            EncoderMode::Hardware
        );
        assert_eq!(preferred_encoder("aarch64", None), EncoderMode::Hardware);
    }
    #[test]
    fn first_frame_requires_parameter_sets_and_idr() {
        let mut f = Frame {
            keyframe: true,
            at: 1,
            data: vec![0, 0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 0xff],
        };
        assert!(first_keyframe(&f));
        f.keyframe = false;
        assert!(!first_keyframe(&f));
        f.keyframe = true;
        f.data.truncate(9);
        assert!(!first_keyframe(&f));
    }
    // Exercise the real supervisor and subprocess protocol without screen capture or credentials.
    #[test]
    fn stalled_hardware_restarts_software_without_replaying_input() {
        exercise_supervisor("stall");
    }
    #[test]
    fn encoder_creation_failure_retries_software() {
        exercise_supervisor("encoder");
    }
    #[test]
    fn permission_failure_is_not_retried() {
        exercise_supervisor("display");
    }
    #[test]
    fn hardware_success_does_not_restart() {
        exercise_supervisor("success");
    }
    #[test]
    fn software_timeout_ends_without_retry_loop() {
        exercise_supervisor("both-stall");
    }
    #[test]
    fn stopping_before_first_keyframe_does_not_retry() {
        exercise_supervisor("stop");
    }
    fn exercise_supervisor(scenario: &str) {
        use std::os::unix::fs::PermissionsExt;
        // Serialize executable fixture creation and subprocess startup (Linux can
        // transiently report ETXTBSY when another fixture forks during creation).
        static FIXTURE_LOCK: Mutex<()> = Mutex::new(());
        let _serial = FIXTURE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let folder = std::env::temp_dir().join(format!(
            "northstar-encoder-{}-{scenario}",
            std::process::id()
        ));
        std::fs::create_dir(&folder).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(folder.clone());
        let app = folder.join("fixture");
        std::fs::write(
            &app,
            r#"#!/usr/bin/env python3
import json, struct, sys
scenario = "SCENARIO"
hardware = "--hardware-encoder" in sys.argv
def packet(kind, payload):
    sys.stdout.buffer.write(struct.pack(">I", len(payload) + 1) + bytes([kind]) + payload)
    sys.stdout.buffer.flush()
def event(**data):
    packet(2, json.dumps(data).encode())
def read():
    length = sys.stdin.buffer.read(4)
    if not length:
        return {"type":"stop"}
    return json.loads(sys.stdin.buffer.read(struct.unpack(">I",length)[0])[1:])
event(type="codecs", codecs=["h264"])
assert read()["type"] == "start"
if hardware and scenario in ("encoder", "display"):
    event(type="failed", code=scenario, message="fixture")
    sys.exit(0)
event(type="ready", width=64, height=64, input=True, encoder="hardware" if hardware else "software")
if (not hardware and scenario != "both-stall") or scenario == "success":
    assert read()["type"] == "target"
    packet(3, bytes([1]) + struct.pack(">Q", 1) + b"\0\0\0\1\x67")
    packet(3, bytes([1]) + struct.pack(">Q", 2) + b"\0\0\0\1\x67\0\0\1\x68\0\0\1\x65\xff")
while read()["type"] != "stop":
    pass
"#
            .replace("SCENARIO", scenario),
        )
        .unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o700)).unwrap();
        let process = Arc::new(Mutex::new(Process::default()));
        let worker = Worker::start(&app, EncoderMode::Hardware, &process).unwrap();
        let (sender, receiver) = threads::channel();
        let sender = Arc::new(sender);
        let (events, mut results) = mpsc::channel(10);
        let (feed, mut frames) = crate::video::channel(crate::Priority::Balanced);
        feed.select(1, Arc::downgrade(&sender));
        let state = Arc::clone(&process);
        let join = thread::spawn(move || {
            supervise(
                &app,
                EncoderMode::Hardware,
                worker,
                &state,
                receiver,
                1,
                &events,
                &feed,
                Duration::from_secs(6),
            );
            reap(&state).unwrap();
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            assert!(matches!(tokio::time::timeout(Duration::from_secs(20), results.recv()).await.unwrap(), Some(Some(Event::Codecs { .. }))));
            sender
                .send(Command::Start {
                    control: true,
                    clipboard: false,
                    codec: Codec::H264,
                })
                .unwrap();
            sender
                .send(Command::Text {
                    text: "must not replay".into(),
                })
                .unwrap();
            sender
                .send(Command::Target {
                    bitrate: 3000000,
                    frame_rate: 20,
                })
                .unwrap();
            if scenario == "stop" {
                sender.send(Command::Stop).unwrap();
            }
            let verdict = tokio::time::timeout(Duration::from_secs(20), results.recv()).await.unwrap();
            if scenario == "stop" {
                assert!(verdict.is_none());
            } else if scenario == "both-stall" {
                assert!(matches!(verdict, Some(Some(Event::Failed { ref code, .. })) if code == "encoder"));
            } else if scenario == "display" {
                assert!(matches!(verdict, Some(Some(Event::Failed { ref code, .. })) if code == "display"));
            } else {
                let expected = if scenario == "success" { "hardware" } else { "software" };
                assert!(matches!(verdict, Some(Some(Event::Ready { ref encoder, .. })) if encoder == expected));
                let picture = tokio::time::timeout(Duration::from_secs(10), frames.next()).await.unwrap();
                assert!(matches!(picture, Some(crate::video::Next::Frame(ref shown)) if shown.frame.at == 2));
            }
        });
        let _ = sender.send(Command::Stop);
        drop(sender);
        join.join().unwrap();
        assert!(process.lock().unwrap().child.is_none());
    }
    #[test]
    fn dropping_screen_reaps_an_unresponsive_worker() {
        let child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let process = Arc::new(Mutex::new(Process {
            child: Some(child),
            cancelled: false,
        }));
        let (commands, _reader) = threads::channel();
        let (_done, gone) = oneshot::channel();
        let screen = Screen {
            process: Arc::clone(&process),
            commands: Arc::new(commands),
            gone,
        };
        drop(screen);
        let state = process.lock().unwrap();
        assert!(state.child.is_none());
        assert!(state.cancelled);
    }
}
