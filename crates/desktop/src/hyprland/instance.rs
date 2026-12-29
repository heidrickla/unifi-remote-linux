//! Find the user's compositor even when the service knows only the runtime directory.

use crate::compositor::Fault;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone)]
pub struct Instance {
    pub socket: PathBuf,
    ipc: PathBuf,
    pid: i32,
}

pub fn discover() -> Result<Option<Instance>, Fault> {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return Ok(None);
    };
    let runtime = Path::new(&runtime);
    let display = std::env::var_os("WAYLAND_DISPLAY").map(|name| runtime.join(name));
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE");
    let Ok(entries) = fs::read_dir(runtime.join("hypr")) else {
        return Ok(None);
    };
    let mut found = None;
    for entry in entries.flatten() {
        if signature
            .as_ref()
            .is_some_and(|name| *name != entry.file_name())
        {
            continue;
        }
        let Ok(lock) = fs::read_to_string(entry.path().join("hyprland.lock")) else {
            continue;
        };
        let Some((pid, name)) = parse(&lock) else {
            continue;
        };
        let socket = runtime.join(name);
        if display.as_ref().is_some_and(|path| *path != socket) || !socket.exists() {
            continue;
        }
        // A stale lock may name a process whose PID has been reused. The kernel hides the path of a
        // compositor with more rights than ours, but never its name. connect() checks that the socket
        // is really that process's.
        let is_it = match fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(exe) => hyprland(&exe),
            Err(_) => fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|name| name.trim_end() == "Hyprland"),
        };
        if !is_it {
            continue;
        }
        if found.is_some() {
            return Err(Fault::Bus(
                "several Hyprland sessions, set WAYLAND_DISPLAY".into(),
            ));
        }
        found = Some(Instance {
            socket,
            ipc: entry.path().join(".socket.sock"),
            pid,
        });
    }
    Ok(found)
}

fn parse(lock: &str) -> Option<(i32, &str)> {
    let mut lines = lock.lines();
    let pid = lines.next()?.parse().ok()?;
    let name = lines.next()?;
    (pid > 0 && Path::new(name).file_name() == Some(OsStr::new(name))).then_some((pid, name))
}

fn hyprland(exe: &Path) -> bool {
    // The running binary can outlive an upgrade.
    matches!(
        exe.file_name().and_then(OsStr::to_str),
        Some("Hyprland" | "Hyprland (deleted)")
    )
}

impl Instance {
    pub fn connect(&self) -> std::io::Result<UnixStream> {
        let socket = UnixStream::connect(&self.socket)?;
        if rustix::net::sockopt::socket_peercred(&socket)?
            .pid
            .as_raw_pid()
            != self.pid
        {
            return Err(std::io::Error::other(
                "the Wayland socket belongs to another process",
            ));
        }
        Ok(socket)
    }

    // wl_keyboard only sends modifiers to a focused surface.
    pub fn keyboard(&self) -> Option<serde_json::Value> {
        let mut stream = UnixStream::connect(&self.ipc).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
        stream.write_all(b"j/devices").ok()?;
        let mut reply = Vec::new();
        stream.take(1024 * 1024).read_to_end(&mut reply).ok()?;
        let devices: serde_json::Value = serde_json::from_slice(&reply).ok()?;
        devices["keyboards"]
            .as_array()?
            .iter()
            .find(|kb| kb["main"] == true)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_names_one_process_and_a_local_socket() {
        assert_eq!(parse("1754\nwayland-1\n"), Some((1754, "wayland-1")));
        for bad in [
            "0\nwayland-1",
            "-2\nx",
            "3",
            "x\ny",
            "2\n",
            "2\n../x",
            "3\n/tmp/foo",
            "3\n..",
        ] {
            assert_eq!(parse(bad), None);
        }
        assert!(hyprland(Path::new("/usr/bin/Hyprland (deleted)")));
        assert!(!hyprland(Path::new("/usr/bin/start-hyprland")));
    }
}
