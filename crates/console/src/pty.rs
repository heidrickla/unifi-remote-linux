//! A login, or another program, on a new pseudo-terminal.

use nix::{
    fcntl::OFlag,
    libc,
    pty::{Winsize, grantpt, posix_openpt, ptsname_r, unlockpt},
    sys::signal::{Signal, kill},
    unistd::{Pid, Uid, setsid},
};
use std::{
    fs::{File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

/// How long a program gets to leave after its terminal hung up.
const PATIENCE: Duration = Duration::from_secs(2);

/// What runs on the terminal.
#[derive(Clone, Debug)]
pub enum Program {
    /// `/bin/login`, which asks who is there as the machine's own console does. Needs root.
    Login,
    /// Something else, for tests: it runs as whoever runs the agent.
    Other(Vec<String>),
}

pub struct Terminal {
    master: File,
    child: Child,
    /// The systemd unit a login runs in.
    unit: Option<String>,
    ended: Option<bool>,
}

nix::ioctl_write_ptr_bad!(set_size, libc::TIOCSWINSZ, Winsize);
nix::ioctl_write_int_bad!(take_terminal, libc::TIOCSCTTY);

impl Terminal {
    pub fn start(program: &Program, columns: usize, lines: usize) -> io::Result<Self> {
        let master = posix_openpt(OFlag::O_RDWR | OFlag::O_NOCTTY | OFlag::O_CLOEXEC)?;
        grantpt(&master)?;
        unlockpt(&master)?;
        let path = ptsname_r(&master)?;
        let master = File::from(OwnedFd::from(master));
        resize(&master, columns, lines)?;
        let (child, unit) = match program {
            Program::Login if !Uid::effective().is_root() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "only root can start a login",
                ));
            }
            // The login must not inherit the service's restrictions, so systemd starts it.
            Program::Login if Path::new("/run/systemd/system").is_dir() => {
                let unit = unit_name();
                (in_unit(&unit, &path).spawn()?, Some(unit))
            }
            Program::Login => (on_terminal(&["/bin/login".into()], &path)?, None),
            Program::Other(command) => (on_terminal(command, &path)?, None),
        };
        Ok(Self {
            master,
            child,
            unit,
            ended: None,
        })
    }

    /// Another handle on the terminal, to read from or write to it elsewhere.
    pub fn handle(&self) -> io::Result<File> {
        self.master.try_clone()
    }

    pub fn resize(&self, columns: usize, lines: usize) -> io::Result<()> {
        resize(&self.master, columns, lines)
    }

    /// Whether the program has ended, and if so whether well.
    pub fn ended(&mut self) -> Option<bool> {
        if self.ended.is_none() {
            self.ended = match self.child.try_wait() {
                Ok(status) => status.map(|status| status.success()),
                Err(_) => Some(false),
            };
        }
        self.ended
    }

    fn hang_up(&mut self) {
        if let Some(unit) = &self.unit {
            let stopped = Command::new("systemctl")
                .args(["stop", "--quiet", unit])
                .env_clear()
                .stdin(Stdio::null())
                .status();
            if let Err(error) = stopped {
                log::warn!("could not stop {unit}: {error}");
            }
        }
        let pid = Pid::from_raw(self.child.id() as i32);
        let deadline = Instant::now() + PATIENCE;
        let mut signal = Signal::SIGHUP;
        while self.ended().is_none() {
            // It leads its session, so its group is the login and the shell in front of it.
            let _ = kill(Pid::from_raw(-pid.as_raw()), signal).or_else(|_| kill(pid, signal));
            let late = Instant::now().saturating_duration_since(deadline);
            if late > PATIENCE {
                log::warn!("a console program does not end");
                break;
            } else if !late.is_zero() {
                signal = Signal::SIGKILL;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.hang_up();
    }
}

fn resize(master: &File, columns: usize, lines: usize) -> io::Result<()> {
    let size = Winsize {
        ws_row: lines as u16,
        ws_col: columns as u16,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the descriptor is open and the structure is the one this request reads.
    unsafe { set_size(master.as_raw_fd(), &size) }?;
    Ok(())
}

fn on_terminal(command: &[String], path: &str) -> io::Result<Child> {
    let (program, arguments) = command
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no command"))?;
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(path)?;
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .envs(environment())
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        command.pre_exec(|| {
            setsid()?;
            take_terminal(0, 0)?;
            Ok(())
        });
    }
    command.spawn()
}

fn environment() -> Vec<(&'static str, String)> {
    let mut all = vec![
        ("TERM", "xterm-256color".to_owned()),
        ("COLORTERM", "truecolor".to_owned()),
        (
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned(),
        ),
    ];
    all.extend(std::env::var("LANG").ok().map(|lang| ("LANG", lang)));
    all
}

fn unit_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    format!(
        "unifi-remote-console-{}-{count}.service",
        std::process::id()
    )
}

/// The same way systemd's own `getty` units put a login on a terminal.
fn in_unit(unit: &str, path: &str) -> Command {
    let mut command = Command::new("systemd-run");
    command
        .args(["--quiet", "--collect", "--wait", "--service-type=exec"])
        .arg("--description=Login on the UniFi remote console")
        .arg(format!("--unit={unit}"))
        .arg(format!("--property=TTYPath={path}"));
    for property in [
        "StandardInput=tty",
        "StandardOutput=tty",
        "StandardError=tty",
        "TTYReset=yes",
        "IgnoreSIGPIPE=no",
        "SendSIGHUP=yes",
        "TimeoutStopSec=2",
    ] {
        command.arg(format!("--property={property}"));
    }
    for (name, value) in environment() {
        command.arg(format!("--setenv={name}={value}"));
    }
    command
        .args(["--", "/bin/login"])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}
