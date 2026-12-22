//! GNOME's side: one remote desktop session with a screen cast of one monitor or of all of them linked to
//! it, over the user's session bus. A program in the user's own session needs no permission dialog for this.

use crate::Msg;
use crate::monitors::{Monitor, Rect, Shot};
use gio::prelude::*;
use glib::Variant;
use gstreamer::glib;
use std::io;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::mpsc::Sender;

const REMOTE_DESKTOP: &str = "org.gnome.Mutter.RemoteDesktop";
const REMOTE_DESKTOP_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const SCREEN_CAST: &str = "org.gnome.Mutter.ScreenCast";
const SCREEN_CAST_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const SCREEN_CAST_STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";
const DISPLAY_CONFIG: &str = "org.gnome.Mutter.DisplayConfig";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const REPLY_WITHIN_MS: i32 = 10_000;
/// Mutter draws the pointer into the picture, so the encoder needs to know nothing about it.
const CURSOR_EMBEDDED: u32 = 1;

#[derive(Debug)]
pub enum Fault {
    /// Mutter refuses screen casts while the lock screen is up.
    Locked,
    Bus(String),
}

impl From<glib::Error> for Fault {
    fn from(error: glib::Error) -> Self {
        if error.message().contains("Session creation inhibited") {
            Fault::Locked
        } else {
            Fault::Bus(error.message().to_owned())
        }
    }
}

/// What Mutter says without being asked. `session` is the object path it is about.
#[derive(Debug)]
pub enum Signal {
    Closed {
        session: String,
    },
    Node {
        stream: String,
        node: u32,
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

#[derive(Clone)]
pub struct Bus(gio::DBusConnection);

impl Bus {
    /// Connects to the session bus and passes Mutter's signals on from a thread of their own.
    pub fn connect(to: Sender<Msg>) -> Result<Self, Fault> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let connection = bus.clone();
        let (listening, heard) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("mutter-signals".into())
            .spawn(move || {
                let context = glib::MainContext::new();
                let listened = context.with_thread_default(|| {
                    let subscriptions = subscribe(&connection, &to);
                    // The receiver is gone only if connect() gave up.
                    let _ = listening.send(());
                    glib::MainLoop::new(Some(&context), false).run();
                    drop(subscriptions);
                });
                if let Err(error) = listened {
                    eprintln!("cannot listen to Mutter: {error}");
                }
            })
            .map_err(|error| Fault::Bus(error.to_string()))?;
        heard
            .recv()
            .map_err(|_| Fault::Bus("cannot listen to Mutter".into()))?;
        Ok(Self(bus))
    }

    fn call(
        &self,
        name: &str,
        path: &str,
        interface: &str,
        method: &str,
        arguments: Option<Variant>,
    ) -> Result<Variant, glib::Error> {
        self.0.call_sync(
            Some(name),
            path,
            interface,
            method,
            arguments.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            REPLY_WITHIN_MS,
            gio::Cancellable::NONE,
        )
    }

    /// Keeps the desktop from going dark and locking itself for as long as this program runs:
    /// someone who only watches sends no input, so GNOME would think that nobody is there.
    pub fn stay_awake(&self) {
        const WHILE_IDLE: u32 = 8;
        let arguments = (
            "unifi-remote",
            0_u32,
            "Someone sees this screen over UniFi Remote Desktop",
            WHILE_IDLE,
        );
        let asked = self.call(
            "org.gnome.SessionManager",
            "/org/gnome/SessionManager",
            "org.gnome.SessionManager",
            "Inhibit",
            Some(arguments.to_variant()),
        );
        if let Err(error) = asked {
            eprintln!("the screen may lock itself during the session: {error}");
        }
    }

    /// The monitors that show something, in Mutter's order.
    pub fn monitors(&self) -> Result<Vec<Monitor>, Fault> {
        let state = self.call(
            DISPLAY_CONFIG,
            "/org/gnome/Mutter/DisplayConfig",
            DISPLAY_CONFIG,
            "GetCurrentState",
            None,
        )?;
        parse_monitors(&state).ok_or_else(|| Fault::Bus("an unknown monitor list".into()))
    }

    /// Whether the lock screen is up, or `None` when GNOME Shell no longer answers. Mutter refuses
    /// sessions from the moment it ends the running ones for the lock; the screen saver interface
    /// tells only after the lock screen has slid in.
    pub fn locked(&self) -> Option<bool> {
        match self.create_session() {
            Ok(path) => {
                // Only a question: the session goes away unused.
                let _ = self.call(REMOTE_DESKTOP, &path, REMOTE_DESKTOP_SESSION, "Stop", None);
                Some(false)
            }
            Err(Fault::Locked) => Some(true),
            Err(Fault::Bus(_)) => None,
        }
    }

    fn create_session(&self) -> Result<String, Fault> {
        object(self.call(
            REMOTE_DESKTOP,
            "/org/gnome/Mutter/RemoteDesktop",
            REMOTE_DESKTOP,
            "CreateSession",
            None,
        )?)
    }
}

/// `(serial, monitors, logical monitors, properties)`; a logical monitor is
/// `(x, y, scale, transform, primary, [(connector, vendor, product, serial)], properties)`.
fn parse_monitors(state: &Variant) -> Option<Vec<Monitor>> {
    /// The layout mode in which a place counts pixels and not what is left of them after scaling.
    const PHYSICAL: u32 = 2;
    let mode = glib::VariantDict::new(Some(&state.try_child_value(3)?)).lookup("layout-mode");
    let physical = mode.ok()? == Some(PHYSICAL);
    let mut found = Vec::new();
    for logical in state.try_child_value(2)?.iter() {
        let connector: String = logical
            .try_child_value(5)?
            .try_child_value(0)?
            .try_child_value(0)?
            .get()?;
        let scale: f64 = logical.try_child_value(2)?.get()?;
        let turned = logical.try_child_value(3)?.get::<u32>()? % 2 == 1;
        let (width, height) = mode_size(&state.try_child_value(1)?, &connector)?;
        let side = |pixels: i32| {
            if physical {
                pixels
            } else {
                (f64::from(pixels) / scale).round() as i32
            }
        };
        let (width, height) = if turned {
            (height, width)
        } else {
            (width, height)
        };
        found.push(Monitor {
            connector,
            primary: logical.try_child_value(4)?.get()?,
            place: Rect {
                x: logical.try_child_value(0)?.get()?,
                y: logical.try_child_value(1)?.get()?,
                width: side(width),
                height: side(height),
            },
            pixels: (width, height),
        });
    }
    Some(found)
}

/// The pixels a monitor shows, from a list of `((connector, ...), [(id, width, height, ..., properties)],
/// properties)`.
fn mode_size(monitors: &Variant, connector: &str) -> Option<(i32, i32)> {
    let is_it = |monitor: &Variant| {
        let name = monitor.try_child_value(0)?.try_child_value(0)?;
        Some(name.str()? == connector)
    };
    let monitor = monitors.iter().find(|m| is_it(m) == Some(true))?;
    let current = |mode: &Variant| {
        let about = glib::VariantDict::new(Some(&mode.try_child_value(6)?));
        about.lookup("is-current").ok()?
    };
    let modes = monitor.try_child_value(1)?;
    let mode = modes.iter().find(|mode| current(mode) == Some(true))?;
    Some((
        mode.try_child_value(1)?.get()?,
        mode.try_child_value(2)?.get()?,
    ))
}

fn subscribe(bus: &gio::DBusConnection, to: &Sender<Msg>) -> Vec<gio::SignalSubscription> {
    [
        (REMOTE_DESKTOP_SESSION, None),
        (SCREEN_CAST_STREAM, None),
        (DISPLAY_CONFIG, None),
        (PROPERTIES, Some(REMOTE_DESKTOP_SESSION)),
    ]
    .into_iter()
    .map(|(interface, first_argument)| {
        let to = to.clone();
        bus.subscribe_to_signal(
            None,
            Some(interface),
            None,
            None,
            first_argument,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let Some(signal) =
                    parse_signal(signal.object_path, signal.signal_name, signal.parameters)
                {
                    // The main loop is gone only when the program is ending.
                    let _ = to.send(Msg::Mutter(signal));
                }
            },
        )
    })
    .collect()
}

fn parse_signal(path: &str, name: &str, arguments: &Variant) -> Option<Signal> {
    let session = path.to_owned();
    let first = || arguments.try_child_value(0);
    Some(match name {
        "Closed" => Signal::Closed { session },
        "PipeWireStreamAdded" => Signal::Node {
            stream: session,
            node: first()?.get()?,
        },
        "MonitorsChanged" => Signal::MonitorsChanged,
        "PropertiesChanged" => Signal::CapsLock {
            session,
            on: glib::VariantDict::new(Some(&arguments.try_child_value(1)?))
                .lookup("CapsLockState")
                .ok()??,
        },
        "SelectionOwnerChanged" => {
            let options = glib::VariantDict::new(Some(&first()?));
            // Mutter wraps the list in a tuple.
            let types = options
                .lookup_value("mime-types", None)
                .and_then(|types| {
                    types
                        .get::<(Vec<String>,)>()
                        .map(|(types,)| types)
                        .or_else(|| types.get::<Vec<String>>())
                })
                .unwrap_or_default();
            Signal::SelectionOwner {
                session,
                types,
                ours: options.lookup("session-is-owner").ok()?.unwrap_or(false),
            }
        }
        "SelectionTransfer" => {
            // All the types offered are the same UTF-8 text.
            let (_, serial): (String, u32) = arguments.get()?;
            Signal::SelectionTransfer { session, serial }
        }
        _ => return None,
    })
}

/// A running remote desktop session and its screen cast. Dropping it stops both, and Mutter lets go
/// of whatever is still pressed.
pub struct Session {
    bus: Bus,
    path: String,
    /// The one whose pictures are taken.
    stream: String,
    /// One stream for each monitor shown. A position belongs to one of them, which takes fractions of a
    /// pixel; the stream of an area would round to whole units of the desktop. One whose pictures
    /// nobody takes records nothing.
    monitors: Arc<[String]>,
}

impl Session {
    pub fn open(bus: &Bus, shot: &Shot, clipboard: bool) -> Result<Self, Fault> {
        let path = bus.create_session()?;
        let mut session = Self {
            bus: bus.clone(),
            path,
            stream: String::new(),
            monitors: Arc::default(),
        };
        let id: String = session
            .property("SessionId")
            .ok_or_else(|| Fault::Bus("a session without an id".into()))?;
        let options = glib::VariantDict::new(None);
        options.insert("remote-desktop-session-id", id);
        let cast = object(bus.call(
            SCREEN_CAST,
            "/org/gnome/Mutter/ScreenCast",
            SCREEN_CAST,
            "CreateSession",
            Some(Variant::tuple_from_iter([options.end()])),
        )?)?;
        let record = |method: &str, what: Vec<Variant>| {
            let options = glib::VariantDict::new(None);
            options.insert("cursor-mode", CURSOR_EMBEDDED);
            let arguments = what.into_iter().chain([options.end()]);
            object(bus.call(
                SCREEN_CAST,
                &cast,
                SCREEN_CAST_SESSION,
                method,
                Some(Variant::tuple_from_iter(arguments)),
            )?)
        };
        let monitors: Result<Vec<String>, Fault> = shot
            .parts
            .iter()
            .map(|part| record("RecordMonitor", vec![part.connector.to_variant()]))
            .collect();
        session.monitors = monitors?.into();
        session.stream = match &session.monitors[..] {
            [only] => only.clone(),
            _ => {
                let area = shot.area;
                let sides = [area.x, area.y, area.width, area.height];
                record("RecordArea", sides.map(|side| side.to_variant()).to_vec())?
            }
        };
        if clipboard {
            let none = glib::VariantDict::new(None).end();
            session.call("EnableClipboard", Some(Variant::tuple_from_iter([none])))?;
        }
        session.call("Start", None)?;
        Ok(session)
    }

    pub fn stop(&self) {
        // Already gone when Mutter closed it first.
        let _ = self.call("Stop", None);
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn stream(&self) -> &str {
        &self.stream
    }

    pub fn remote(&self) -> Remote {
        Remote {
            bus: self.bus.clone(),
            path: self.path.clone(),
            monitors: self.monitors.clone(),
        }
    }

    pub fn caps_lock(&self) -> bool {
        self.property("CapsLockState").unwrap_or(false)
    }

    fn property<T: glib::variant::FromVariant>(&self, name: &str) -> Option<T> {
        self.remote().property(name)?.get()
    }

    fn call(&self, method: &str, arguments: Option<Variant>) -> Result<Variant, glib::Error> {
        self.bus.call(
            REMOTE_DESKTOP,
            &self.path,
            REMOTE_DESKTOP_SESSION,
            method,
            arguments,
        )
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The session's input and clipboard, usable from any thread while the session lives.
#[derive(Clone)]
pub struct Remote {
    bus: Bus,
    path: String,
    monitors: Arc<[String]>,
}

impl Remote {
    pub fn key(&self, code: u32, down: bool) {
        self.post("NotifyKeyboardKeycode", &(code, down).to_variant());
    }

    pub fn keysym(&self, keysym: u32, down: bool) {
        self.post("NotifyKeyboardKeysym", &(keysym, down).to_variant());
    }

    pub fn button(&self, code: i32, down: bool) {
        self.post("NotifyPointerButton", &(code, down).to_variant());
    }

    /// To a pixel of one of the monitors shown.
    pub fn pointer(&self, monitor: usize, (x, y): (f64, f64)) {
        if let Some(stream) = self.monitors.get(monitor) {
            self.post(
                "NotifyPointerMotionAbsolute",
                &(stream.as_str(), x, y).to_variant(),
            );
        }
    }

    pub fn wheel_notches(&self, axis: u32, notches: i32) {
        self.post("NotifyPointerAxisDiscrete", &(axis, notches).to_variant());
    }

    pub fn wheel_smooth(&self, dx: f64, dy: f64, flags: u32) {
        self.post("NotifyPointerAxis", &(dx, dy, flags).to_variant());
    }

    /// The name of the keyboard layout in use, as the keymap spells it.
    pub fn layout(&self) -> Option<String> {
        glib::VariantDict::new(Some(&self.property("CurrentKeymap")?))
            .lookup("name")
            .ok()?
    }

    /// Offers text of these types to the desktop's programs.
    pub fn offer(&self, types: &[&str]) -> Result<(), glib::Error> {
        let options = glib::VariantDict::new(None);
        options.insert("mime-types", types);
        self.call("SetSelection", Variant::tuple_from_iter([options.end()]))?;
        Ok(())
    }

    /// Where to read what the desktop's clipboard holds.
    pub fn selection_read(&self, mime: &str) -> io::Result<OwnedFd> {
        self.call_for_pipe("SelectionRead", &(mime,).to_variant())
    }

    /// Where to write what a program asked to paste.
    pub fn selection_write(&self, serial: u32) -> io::Result<OwnedFd> {
        self.call_for_pipe("SelectionWrite", &(serial,).to_variant())
    }

    pub fn selection_written(&self, serial: u32, whole: bool) -> Result<(), glib::Error> {
        self.call("SelectionWriteDone", (serial, whole).to_variant())?;
        Ok(())
    }

    /// Returns once Mutter has read everything posted before.
    pub fn settle(&self) {
        self.property("SessionId");
    }

    fn property(&self, name: &str) -> Option<Variant> {
        self.bus
            .call(
                REMOTE_DESKTOP,
                &self.path,
                PROPERTIES,
                "Get",
                Some((REMOTE_DESKTOP_SESSION, name).to_variant()),
            )
            .ok()?
            .try_child_value(0)?
            .as_variant()
    }

    fn call(&self, method: &str, arguments: Variant) -> Result<Variant, glib::Error> {
        self.bus.call(
            REMOTE_DESKTOP,
            &self.path,
            REMOTE_DESKTOP_SESSION,
            method,
            Some(arguments),
        )
    }

    /// Sends without waiting for an answer: input is a stream, and the bus keeps its order.
    fn post(&self, method: &str, arguments: &Variant) {
        let message = gio::DBusMessage::new_method_call(
            Some(REMOTE_DESKTOP),
            &self.path,
            Some(REMOTE_DESKTOP_SESSION),
            method,
        );
        message.set_flags(gio::DBusMessageFlags::NO_REPLY_EXPECTED);
        message.set_body(arguments);
        if let Err(error) = self
            .bus
            .0
            .send_message(&message, gio::DBusSendMessageFlags::NONE)
        {
            eprintln!("{method} was not sent: {error}");
        }
    }

    fn call_for_pipe(&self, method: &str, arguments: &Variant) -> io::Result<OwnedFd> {
        let (reply, fds) = self
            .bus
            .0
            .call_with_unix_fd_list_sync(
                Some(REMOTE_DESKTOP),
                &self.path,
                REMOTE_DESKTOP_SESSION,
                method,
                Some(arguments),
                None,
                gio::DBusCallFlags::NONE,
                REPLY_WITHIN_MS,
                gio::UnixFDList::NONE,
                gio::Cancellable::NONE,
            )
            .map_err(io::Error::other)?;
        let index = reply
            .try_child_value(0)
            .and_then(|handle| handle.get::<glib::variant::Handle>())
            .map_or(0, |handle| handle.0);
        fds.ok_or_else(|| io::Error::other("no pipe in the answer"))?
            .get(index)
            .map_err(io::Error::other)
    }
}

fn object(reply: Variant) -> Result<String, Fault> {
    reply
        .try_child_value(0)
        .and_then(|path| path.str().map(str::to_owned))
        .ok_or_else(|| Fault::Bus("an answer without an object".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitors::tests::monitor;

    #[test]
    fn a_monitor_list_is_read() {
        let read = |layout_mode: u32| {
            let text = format!(
                "(uint32 3, [\
                 (('HDMI-1', 'A', 'B', 'C'), [\
                   ('a', 1920, 1080, 60.0, 1.0, [1.0], @a{{sv}} {{}}), \
                   ('b', 3840, 2160, 60.0, 2.0, [1.0], {{'is-current': <true>}})], @a{{sv}} {{}}), \
                 (('DP-2', 'A', 'B', 'D'), [\
                   ('c', 1920, 1080, 60.0, 1.0, [1.0], {{'is-current': <true>}})], {{'x': <1>}})], \
                 [(1080, 0, 1.5, uint32 0, true, [('HDMI-1', 'A', 'B', 'C')], @a{{sv}} {{}}), \
                  (0, 0, 1.0, uint32 1, false, [('DP-2', 'A', 'B', 'D')], @a{{sv}} {{}})], \
                 {{'layout-mode': <uint32 {layout_mode}>}})"
            );
            parse_monitors(&Variant::parse(None, &text).unwrap()).unwrap()
        };
        let upright = monitor("DP-2", false, (0, 0, 1080, 1920));
        let logical = monitor("HDMI-1", true, (1080, 0, 2560, 1440));
        let physical = monitor("HDMI-1", true, (1080, 0, 3840, 2160));
        let scaled = |monitor| Monitor {
            pixels: (3840, 2160),
            ..monitor
        };
        assert_eq!(read(1), [scaled(logical), upright.clone()]);
        assert_eq!(read(2), [scaled(physical), upright]);
        assert_eq!(
            parse_monitors(&Variant::parse(None, "(1, 2)").unwrap()),
            None
        );
    }

    #[test]
    fn signals_are_read() {
        let owner = Variant::parse(
            None,
            "({'mime-types': <(['text/plain'],)>, 'session-is-owner': <false>},)",
        )
        .unwrap();
        assert!(matches!(
            parse_signal("/s", "SelectionOwnerChanged", &owner),
            Some(Signal::SelectionOwner { types, ours: false, .. }) if types == ["text/plain"]
        ));
        let caps = Variant::parse(None, "('i', {'CapsLockState': <true>}, @as [])").unwrap();
        assert!(matches!(
            parse_signal("/s", "PropertiesChanged", &caps),
            Some(Signal::CapsLock { on: true, .. })
        ));
        let other = Variant::parse(None, "('i', {'NumLockState': <true>}, @as [])").unwrap();
        assert!(parse_signal("/s", "PropertiesChanged", &other).is_none());
    }
}
