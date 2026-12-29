//! The parts of the desktop that depend on the compositor.

use crate::monitors::{Monitor, Shot};
use crate::{
    Msg,
    capture::{Capture, Memory},
    clipboard, hyprland, monitors, mutter,
};
use source::View;
use std::sync::{Arc, mpsc::Sender};

#[derive(Debug)]
pub enum Fault {
    /// Mutter refuses screen casts while the lock screen is up.
    Locked,
    Bus(String),
}

/// Changes reported by a compositor.
#[derive(Debug)]
pub enum Signal {
    Closed {
        session: String,
    },
    Node {
        stream: String,
        node: Option<u32>,
    },
    CapsLock {
        session: String,
        on: bool,
    },
    SelectionOwner {
        session: String,
        types: Vec<String>,
        ours: bool,
    },
    SelectionTransfer {
        session: String,
        serial: u32,
    },
    MonitorsChanged,
}

pub enum Bus {
    Mutter(mutter::Bus),
    Hyprland(hyprland::Bus),
}

impl Bus {
    pub fn connect(to: Sender<Msg>) -> Result<Self, Fault> {
        if let Some(instance) = hyprland::discover()? {
            hyprland::Bus::connect(instance, to).map(Self::Hyprland)
        } else {
            mutter::Bus::connect(to).map(Self::Mutter)
        }
    }

    pub fn stay_awake(&self) {
        match self {
            Self::Mutter(bus) => bus.stay_awake(),
            Self::Hyprland(bus) => bus.stay_awake(),
        }
    }

    pub fn monitors(&self) -> Result<Vec<Monitor>, Fault> {
        match self {
            Self::Mutter(bus) => bus.monitors(),
            Self::Hyprland(bus) => bus.monitors(),
        }
    }

    pub fn shot(&self, view: &View) -> Result<Option<Shot>, Fault> {
        let mut monitors = self.monitors()?;
        if matches!(self, Self::Hyprland(_)) && *view == View::All {
            hyprland::pack(&mut monitors);
        }
        Ok(monitors::shot(&monitors, view))
    }

    pub fn locked(&self) -> Option<bool> {
        match self {
            Self::Mutter(bus) => bus.locked(),
            // A lock doesn't close a Wayland connection.
            Self::Hyprland(_) => None,
        }
    }
}

pub enum Session {
    Mutter(mutter::Session),
    Hyprland(hyprland::Session),
}

impl Session {
    pub fn open(bus: &Bus, shot: &Shot, control: bool, clipboard: bool) -> Result<Self, Fault> {
        match bus {
            Bus::Mutter(bus) => mutter::Session::open(bus, shot, clipboard).map(Self::Mutter),
            Bus::Hyprland(bus) => {
                hyprland::Session::open(bus, shot, control, clipboard).map(Self::Hyprland)
            }
        }
    }

    pub fn capture(
        &self,
        node: Option<u32>,
        memory: Memory,
        number: u64,
        to: Sender<Msg>,
    ) -> Result<Capture, String> {
        match self {
            Self::Mutter(_) => {
                Capture::start(node.ok_or("missing PipeWire node")?, memory, number, to)
            }
            Self::Hyprland(session) => session.capture(number),
        }
    }

    pub fn remote(&self) -> Remote {
        match self {
            Self::Mutter(session) => Remote::Mutter(session.remote()),
            Self::Hyprland(session) => Remote::Hyprland(session.remote()),
        }
    }

    pub fn path(&self) -> &str {
        match self {
            Self::Mutter(session) => session.path(),
            Self::Hyprland(session) => &session.path,
        }
    }

    pub fn stream(&self) -> &str {
        match self {
            Self::Mutter(session) => session.stream(),
            Self::Hyprland(session) => &session.path,
        }
    }

    pub fn caps_lock(&self) -> bool {
        match self {
            Self::Mutter(session) => session.caps_lock(),
            Self::Hyprland(session) => session.caps_lock,
        }
    }

    pub fn current(&self) -> bool {
        match self {
            Self::Mutter(_) => true,
            Self::Hyprland(session) => session.current(),
        }
    }

    pub fn stop(&self) {
        match self {
            Self::Mutter(session) => session.stop(),
            Self::Hyprland(session) => session.stop(),
        }
    }
}

pub enum Remote {
    Mutter(mutter::Remote),
    Hyprland(hyprland::Remote),
}

impl Remote {
    // Only Mutter signals a transfer by serial. Wayland supplies the pipe
    // together with the offer it belongs to.
    pub fn selection_read(self, mime: &'static str, to: Sender<Msg>) {
        if let Self::Mutter(remote) = self {
            clipboard::fetch(move || remote.selection_read(mime), to);
        }
    }

    pub fn selection_write(self, serial: u32, text: Arc<str>) {
        if let Self::Mutter(remote) = self {
            let writer = remote.clone();
            clipboard::deliver(
                move || writer.selection_write(serial),
                text,
                move |whole| {
                    if let Err(error) = remote.selection_written(serial, whole) {
                        eprintln!("cannot finish handing over the clipboard: {error}");
                    }
                },
            );
        }
    }

    pub fn offer(&self, types: &[&str], text: Arc<str>) -> Result<(), String> {
        match self {
            Self::Mutter(remote) => remote.offer(types).map_err(|e| e.to_string()),
            Self::Hyprland(remote) => remote.offer(text),
        }
    }
}
