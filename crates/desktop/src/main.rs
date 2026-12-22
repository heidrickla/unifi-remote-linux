//! Shows and controls the signed-in user's GNOME desktop for the service, over the socket it is
//! started with on file descriptor 3.

use desktop::Options;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

const USAGE: &str =
    "usage: unifi-remote-agent-desktop [--monitor primary|all|<connector>] [--encoder <name>]
       unifi-remote-agent-desktop --list-monitors";
const SERVICE: i32 = 3;

fn main() -> ExitCode {
    // OpenGL needs no window here, and must not depend on a display being named.
    for (name, value) in [("GST_GL_PLATFORM", "egl"), ("GST_GL_WINDOW", "surfaceless")] {
        if std::env::var_os(name).is_none() {
            // SAFETY: no other thread runs yet.
            unsafe { std::env::set_var(name, value) };
        }
    }
    match work() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn work() -> Result<(), String> {
    let mut options = Options::default();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--monitor" => options.view = arguments.next().ok_or(USAGE)?.parse()?,
            "--encoder" => options.encoder = Some(arguments.next().ok_or(USAGE)?),
            "--list-monitors" => {
                for (connector, primary) in desktop::monitors()? {
                    println!("{connector}{}", if primary { " (primary)" } else { "" });
                }
                return Ok(());
            }
            _ => return Err(USAGE.into()),
        }
    }
    // SAFETY: the service passes its socket as this descriptor, and nothing else here has opened one
    // yet. Without it the first read fails.
    let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(SERVICE) });
    socket
        .peer_addr()
        .map_err(|error| format!("no service on file descriptor {SERVICE}: {error}"))?;
    desktop::run(socket, options).map_err(|error| error.to_string())
}
