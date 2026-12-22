//! A stand-in for the desktop helper: the wire format on descriptor 3, with a console painted green
//! for a desktop, or a clip of the same green when another codec is asked for.
//! Making the file /run/uur-logind/lock-now locks its "screen". Its arguments and every command it gets
//! go, as text, to the file /run/uur-logind/commands. The next view is always the monitor on DP-2.

use console::Program;
use source::{
    Codec, Command, Event, Frame, FromSource, View, read_command, read_from_source, write_command,
    write_event, write_frame,
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::fd::{FromRawFd, OwnedFd},
    os::unix::net::UnixStream,
    path::Path,
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

const LOCK_NOW: &str = "/run/uur-logind/lock-now";
const COMMANDS: &str = "/run/uur-logind/commands";
const DESKTOP: &str = r"printf '\033[?25l\033[48;2;0;160;0m\033[2J'; while :; do sleep 1; done";

const AV1: &[u8] = include_bytes!("../../clips/green.obu");
/// What an AV1 temporal unit begins with.
const TEMPORAL_DELIMITER: [u8; 2] = [0x12, 0];

fn main() -> io::Result<()> {
    // SAFETY: the service passes its socket as descriptor 3 and nothing else here uses it.
    let service = UnixStream::from(unsafe { OwnedFd::from_raw_fd(3) });
    let codecs = vec![Codec::H264, Codec::H265, Codec::Av1];
    write_event(&mut &service, &Event::Codecs { codecs })?;
    let Some(start) = read_command(&mut &service)? else {
        return Ok(());
    };
    match start {
        Command::Start {
            codec: Codec::Av1, ..
        } => play(&service),
        start => show(&service, &start),
    }
}

/// Sends the clip over and over, until the service has enough.
fn play(service: &UnixStream) -> io::Result<()> {
    let mut commands = service.try_clone()?;
    thread::spawn(move || {
        while matches!(read_command(&mut commands), Ok(Some(c)) if c != Command::Stop) {}
    });
    let ready = Event::Ready {
        width: 640,
        height: 400,
        input: true,
        codec: Codec::Av1,
        encoder: "a clip".into(),
    };
    write_event(&mut &*service, &ready)?;
    let starts: Vec<usize> = (0..AV1.len() - 1)
        .filter(|at| AV1[*at..][..2] == TEMPORAL_DELIMITER)
        .chain([AV1.len()])
        .collect();
    let began = Instant::now();
    loop {
        for (i, unit) in starts.windows(2).enumerate() {
            let frame = Frame {
                keyframe: i == 0,
                at: began.elapsed().as_micros() as u64,
                data: AV1[unit[0]..unit[1]].into(),
            };
            write_frame(&mut &*service, &frame)?;
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn note(what: impl std::fmt::Debug) {
    let log = OpenOptions::new().append(true).open(COMMANDS);
    let _ = log.and_then(|mut log| writeln!(log, "{what:?}"));
}

/// Writes one message at a time, whichever thread it comes from.
fn say(service: &UnixStream, message: &FromSource) -> io::Result<()> {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    match message {
        FromSource::Event(event) => write_event(&mut &*service, event),
        FromSource::Frame(frame) => write_frame(&mut &*service, frame),
    }
}

fn show(service: &UnixStream, start: &Command) -> io::Result<()> {
    let command = ["/bin/bash", "-c", DESKTOP].map(str::to_owned).to_vec();
    let mut desktop = console::start(Program::Other(command))?;
    write_command(&mut desktop, start)?;
    note(std::env::args().skip(1).collect::<Vec<_>>());
    note(start);

    let (mut commands, mut to_desktop) = (service.try_clone()?, desktop.try_clone()?);
    let answers = service.try_clone()?;
    thread::spawn(move || {
        while let Ok(Some(command)) = read_command(&mut commands) {
            note(&command);
            if command == Command::NextView {
                let view = View::Monitor("DP-2".into());
                let _ = say(&answers, &FromSource::Event(Event::View { view }));
            }
            if write_command(&mut to_desktop, &command).is_err() {
                break;
            }
        }
        // The service left without a word: end with it.
        let _ = to_desktop.shutdown(std::net::Shutdown::Both);
    });
    let lock = service.try_clone()?;
    thread::spawn(move || {
        while !Path::new(LOCK_NOW).exists() {
            thread::sleep(Duration::from_millis(50));
        }
        let _ = File::open(LOCK_NOW).and_then(|_| std::fs::remove_file(LOCK_NOW));
        let locked = Event::Ended {
            reason: "screenLocked".into(),
        };
        let _ = say(&lock, &FromSource::Event(locked));
        std::process::exit(0);
    });
    while let Some(message) = read_from_source(&mut desktop)? {
        say(service, &message)?;
    }
    Ok(())
}
