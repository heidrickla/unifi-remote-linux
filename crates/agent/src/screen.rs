//! What the viewer sees: this machine's desktop or a console. Either is a socket to a source.

use crate::{
    lock::Guard,
    logind::{Desktop, Logind},
    store::SourceChoice,
};
use console::Program;
use nix::{
    libc,
    unistd::{Uid, User, getgrouplist, setgid, setgroups, setuid},
};
use source::{Codec, Command, Event, Frame, FromSource, View, read_from_source, write_command};
use std::{
    ffi::{CString, OsString},
    io,
    net::Shutdown,
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::PathBuf,
    process::{Child, Stdio},
    sync::{Arc, mpsc as threads},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

/// The desktop helper, which a package puts beside this program.
pub const HELPER: &str = "unifi-remote-agent-desktop";
/// Where the desktop helper finds its socket.
const HELPER_SOCKET: i32 = 3;
/// How long a source gets to release its keys and leave.
const PATIENCE: Duration = Duration::from_secs(6);

/// The program of a desktop that the helper can show, and whether it can show it locked. GNOME ends
/// every remote session at the lock, so a page of ours asks for the password. Hyprland goes on showing
/// its lock screen, and that asks.
const DESKTOPS: [(&str, bool); 2] = [("gnome-shell", false), ("Hyprland", true)];

/// Whether this person has a program of that name running.
fn runs(name: &str, person: Uid) -> bool {
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return false;
    };
    let (name, person) = (format!("Name:\t{name}\n"), format!("\nUid:\t{person}\t"));
    processes.flatten().any(|process| {
        let status = std::fs::read_to_string(process.path().join("status"));
        status.is_ok_and(|status| status.starts_with(&name) && status.contains(&person))
    })
}

/// How this machine starts its sources.
#[derive(Clone, Debug)]
pub struct Sources {
    pub console: Program,
    pub helper: PathBuf,
    pub logind: Logind,
    pub guard: Arc<Guard>,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Console,
    Desktop(Desktop),
    /// The page that opens a locked desktop.
    LockPage(Desktop),
}

impl Kind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Desktop(_) | Self::LockPage(_) => "desktop",
        }
    }
}

impl Sources {
    /// What to show a viewer who connects now. With nobody signed in there is no desktop to show,
    /// and the console's login is the way in. So it is in a desktop that the helper cannot show.
    pub fn choose(&self, choice: SourceChoice) -> Result<Kind, &'static str> {
        let helper = self.helper.exists();
        match choice {
            SourceChoice::Console => Ok(Kind::Console),
            SourceChoice::Desktop if !helper => {
                Err("this computer has no program that can show its desktop")
            }
            SourceChoice::Auto | SourceChoice::Desktop => {
                let shown = self
                    .logind
                    .desktop()
                    .filter(|_| helper)
                    .and_then(|desktop| {
                        let runs = |(name, _): &(&str, bool)| runs(name, desktop.user.uid);
                        let (_, when_locked) = DESKTOPS.into_iter().find(runs)?;
                        Some((desktop, when_locked))
                    });
                match shown {
                    None => Ok(Kind::Console),
                    Some((desktop, false)) if desktop.locked => self.lock_page(desktop),
                    Some((desktop, _)) => Ok(Kind::Desktop(desktop)),
                }
            }
        }
    }

    pub fn lock_page(&self, desktop: Desktop) -> Result<Kind, &'static str> {
        if self.guard.open() {
            Ok(Kind::LockPage(desktop))
        } else {
            Err("too many wrong passwords for the locked screen; try again in a few minutes")
        }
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

/// A running source.
pub struct Screen {
    commands: threads::Sender<Command>,
    gone: oneshot::Receiver<()>,
}

impl Screen {
    /// Events and frames go to the two channels until the source ends. `source` numbers the
    /// session's sources, and a desktop starts with `view`. Dropping this ends the source as well.
    pub fn start(
        sources: &Sources,
        kind: &Kind,
        view: &View,
        source: u32,
        events: mpsc::Sender<Option<Event>>,
        frames: mpsc::Sender<Shown>,
    ) -> io::Result<Self> {
        let (socket, child) = match kind {
            Kind::Console => (console::start(sources.console.clone())?, None),
            Kind::LockPage(desktop) => (console::start(lock_page(&desktop.user)?)?, None),
            Kind::Desktop(desktop) => {
                let (socket, child) = start_helper(sources, &desktop.user, view)?;
                (socket, Some(child))
            }
        };
        let (commands, to_write) = threads::channel();
        let mut writer = socket.try_clone()?;
        thread::spawn(move || {
            for command in to_write {
                if write_command(&mut writer, &command).is_err() {
                    break;
                }
            }
            let _ = writer.shutdown(Shutdown::Write);
        });
        let (gone_now, gone) = oneshot::channel();
        thread::spawn(move || {
            forward(socket, source, &events, &frames);
            if let Some(Err(error)) = child.map(reap) {
                log::warn!("the desktop helper: {error}");
            }
            let _ = gone_now.send(());
        });
        Ok(Self { commands, gone })
    }

    pub fn send(&self, command: Command) {
        // A source that has ended says so as an event.
        let _ = self.commands.send(command);
    }

    /// Has the source release everything and waits until it is gone.
    pub async fn stop(self) {
        self.send(Command::Stop);
        let Self { commands, gone } = self;
        // Closes our side once everything is written.
        drop(commands);
        let left = tokio::time::timeout(PATIENCE, gone).await;
        if left.is_err() {
            log::warn!("the screen source did not stop in time");
        }
    }
}

fn forward(
    mut socket: UnixStream,
    source: u32,
    events: &mpsc::Sender<Option<Event>>,
    frames: &mpsc::Sender<Shown>,
) {
    let mut codec = Codec::default();
    loop {
        // A session that is over drops its ends. Read on, so that the source can finish.
        match read_from_source(&mut socket) {
            Ok(Some(FromSource::Event(event))) => {
                if let Event::Ready { codec: used, .. } = event {
                    codec = used;
                }
                let _ = events.blocking_send(Some(event));
            }
            Ok(Some(FromSource::Frame(frame))) => {
                let _ = frames.blocking_send(Shown {
                    source,
                    codec,
                    frame,
                });
            }
            Ok(None) => break,
            // A helper that ends without having read everything it was sent.
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => break,
            Err(error) => {
                log::warn!("reading from the screen source: {error}");
                break;
            }
        }
    }
    let _ = events.blocking_send(None);
}

fn reap(mut child: Child) -> io::Result<()> {
    let end = Instant::now() + Duration::from_secs(2);
    while child.try_wait()?.is_none() {
        if Instant::now() > end {
            child.kill()?;
            child.wait()?;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// This program again, as the page that asks for the password of a locked desktop.
fn lock_page(user: &User) -> io::Result<Program> {
    let own = std::env::current_exe()?.display().to_string();
    Ok(Program::Other(vec![
        own,
        "lock-page".into(),
        user.name.clone(),
    ]))
}

/// Where this process's own desktop session is, when it is that person's. It knows better than the
/// usual places.
fn own_session(user: &User) -> impl Iterator<Item = (&'static str, OsString)> {
    let names = [
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "WAYLAND_DISPLAY",
    ];
    let own = Uid::effective() == user.uid && !user.uid.is_root();
    let known = names.into_iter().filter(move |_| own);
    known.filter_map(|name| Some((name, std::env::var_os(name)?)))
}

/// Starts the desktop helper as the person whose desktop it is, with the environment of a program
/// in their session and nothing of the service's own.
fn start_helper(sources: &Sources, user: &User, view: &View) -> io::Result<(UnixStream, Child)> {
    let (socket, theirs) = UnixStream::pair()?;
    let runtime = format!("/run/user/{}", user.uid);
    let mut command = std::process::Command::new(&sources.helper);
    command
        .args(["--monitor", &view.to_string()])
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", &user.dir)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("SHELL", &user.shell)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={runtime}/bus"),
        )
        .env("XDG_RUNTIME_DIR", runtime)
        .envs(std::env::var("LANG").ok().map(|lang| ("LANG", lang)))
        .envs(own_session(user))
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null());

    let (uid, gid) = (user.uid, user.gid);
    let change = Uid::effective() != uid;
    let name = CString::new(user.name.as_bytes())?;
    let groups = if change {
        getgrouplist(&name, gid)?
    } else {
        Vec::new()
    };
    let theirs_fd = theirs.as_raw_fd();
    // SAFETY: only async-signal-safe calls between fork and exec, on values made before.
    unsafe {
        command.pre_exec(move || {
            let placed = if theirs_fd == HELPER_SOCKET {
                libc::fcntl(HELPER_SOCKET, libc::F_SETFD, 0)
            } else {
                libc::dup2(theirs_fd, HELPER_SOCKET)
            };
            if placed < 0 {
                return Err(io::Error::last_os_error());
            }
            if change {
                setgroups(&groups)?;
                setgid(gid)?;
                setuid(uid)?;
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    Ok((socket, child))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for the desktop helper: a shell that speaks the wire format on descriptor 3.
    fn helper(name: &str, script: &str) -> Sources {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("uur-helper-{name}-{}", std::process::id()));
        std::fs::write(&path, format!("#!/bin/bash\n{script}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Sources {
            console: Program::Login,
            helper: path,
            logind: nobody(),
            guard: Arc::default(),
        }
    }

    fn nobody() -> Logind {
        Logind {
            program: "/nonexistent".into(),
        }
    }

    fn me(locked: bool) -> Desktop {
        Desktop {
            session: "1".into(),
            user: User::from_uid(Uid::effective()).unwrap().unwrap(),
            locked,
        }
    }

    // Says one event and one frame, then waits for "stop" and writes down what it was given.
    const GOOD: &str = r#"
say() { printf "\\x00\\x00\\x00\\x$(printf %02x $((${#2} + 1)))\\x$1%s" "$2" >&3; }
say 02 '{"type":"ready","width":640,"height":400,"input":true}'
printf '\x00\x00\x00\x0c\x03\x01\0\0\0\0\0\0\0\x07hi' >&3
got=$(timeout 5 cat <&3 | tr -d '\0' | grep -a -o '"type":"[a-z]*"' | tr -d '\n')
env | cut -d= -f1 | sort | tr '\n' ' ' > "$0.env"
echo "$@" > "$0.args"
echo "$got" > "$0.got"
"#;

    #[tokio::test(flavor = "multi_thread")]
    async fn the_helper_is_started_told_and_stopped() {
        let sources = helper("good", GOOD);
        let (events, mut said) = mpsc::channel(8);
        let (frames, mut shown) = mpsc::channel(8);
        let view = View::Monitor("DP-1".into());
        let desktop = Kind::Desktop(me(false));
        let screen = Screen::start(&sources, &desktop, &view, 1, events, frames).unwrap();
        assert_eq!(
            said.recv().await.unwrap(),
            Some(Event::Ready {
                width: 640,
                height: 400,
                input: true,
                codec: Codec::H264,
                encoder: String::new()
            })
        );
        let Shown { source, frame, .. } = shown.recv().await.unwrap();
        assert_eq!(source, 1);
        assert_eq!(
            (frame.keyframe, frame.at, frame.data),
            (true, 7, b"hi".into())
        );
        screen.send(Command::Start {
            control: true,
            clipboard: false,
            codec: Codec::H264,
        });
        // Dropping the commands ends the helper's input, as the end of a session does.
        let base = sources.helper.display().to_string();
        screen.stop().await;
        assert_eq!(said.recv().await, Some(None));
        let read = |end: &str| std::fs::read_to_string(format!("{base}.{end}")).unwrap();
        assert_eq!(read("got").trim(), r#""type":"start""type":"stop""#);
        assert_eq!(read("args").trim(), "--monitor DP-1");
        let env = read("env");
        assert!(env.contains("XDG_RUNTIME_DIR") && env.contains("DBUS_SESSION_BUS_ADDRESS"));
        assert!(
            !env.contains("CARGO"),
            "the service's own environment: {env}"
        );
        for end in ["", ".got", ".env", ".args"] {
            std::fs::remove_file(format!("{base}{end}")).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_helper_that_dies_is_noticed() {
        let sources = helper("dead", "exit 1");
        let (events, mut said) = mpsc::channel(8);
        let (frames, _shown) = mpsc::channel(8);
        let desktop = Kind::Desktop(me(false));
        let screen = Screen::start(&sources, &desktop, &View::Primary, 1, events, frames).unwrap();
        assert_eq!(said.recv().await, Some(None));
        screen.stop().await;
        std::fs::remove_file(&sources.helper).unwrap();
    }

    #[test]
    fn a_program_counts_only_for_the_person_who_runs_it() {
        let own = std::fs::read_to_string("/proc/self/comm").unwrap();
        let (own, me) = (own.trim_end(), Uid::effective());
        assert!(runs(own, me));
        assert!(!runs(own, Uid::from_raw(me.as_raw() + 1)));
        assert!(!runs("no-such-program", me));
    }

    #[test]
    fn what_is_shown_follows_the_setting_and_who_is_there() {
        let mut sources = Sources {
            console: Program::Login,
            helper: "/nonexistent".into(),
            logind: nobody(),
            guard: Arc::default(),
        };
        let name = |sources: &Sources, choice| sources.choose(choice).map(|kind| kind.name());
        assert_eq!(name(&sources, SourceChoice::Auto), Ok("console"));
        assert_eq!(name(&sources, SourceChoice::Console), Ok("console"));
        assert!(sources.choose(SourceChoice::Desktop).is_err());
        sources.helper = "/bin/sh".into();
        assert_eq!(name(&sources, SourceChoice::Desktop), Ok("console"));

        assert!(matches!(sources.lock_page(me(true)), Ok(Kind::LockPage(_))));
        sources.guard.shut();
        assert!(sources.lock_page(me(true)).is_err());
    }
}
