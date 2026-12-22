//! What GTK leaves to the desktop: staying above other windows without taking the keyboard, whether
//! the person can see a window, and waking a screen that sleeps.

use gdk4_x11::{X11Display, X11Surface};
use gtk4::{gio, glib, prelude::*};
use std::time::Duration;
use x11rb::{
    connection::Connection,
    protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask},
    rust_connection::RustConnection,
};

/// How long the desktop may take to answer.
const LIMIT: i32 = 1000;
/// Between the top of the monitor and the window.
const FROM_TOP: i32 = 48;
/// `_NET_WM_STATE`: put it there. And the message comes from a program, not from a taskbar.
const ADD: u32 = 1;
const FROM_A_PROGRAM: u32 = 1;
/// `_NET_MOVERESIZE_WINDOW`: the place is that of the frame's top left corner, and both x and y are given.
const PLACE: u32 = 1 | 1 << 8 | 1 << 9 | FROM_A_PROGRAM << 12;

#[derive(Clone, Copy)]
pub enum Place {
    Middle,
    /// On the right, where it is less in the way.
    Corner,
}

/// Shows the window at the top of the primary monitor, above all others and on every workspace. It
/// does not get the keyboard: a user time of 0 asks for just that.
pub fn place(window: &gtk4::Window, place: Place) {
    WidgetExt::realize(window);
    let surface = window.surface().and_downcast::<X11Surface>();
    let Some(surface) = surface else {
        return;
    };
    surface.set_user_time(0);
    // For a window it does not list, the desktop shows no notification that says it is ready, which would
    // cover the top of this one. Listed again below, it can be reached with Alt+Tab.
    surface.set_skip_taskbar_hint(true);
    // `present` would ask for the keyboard.
    window.set_visible(true);
    let id = surface.xid() as u32;
    let window = window.clone();
    glib::timeout_add_local_once(Duration::from_millis(50), move || {
        surface.set_skip_taskbar_hint(false);
        if let Err(error) = keep_above(id, corner(&window, place)) {
            eprintln!("the window may be behind others: {error}");
        }
    });
}

/// Where the window's left top corner goes on the primary monitor.
fn corner(window: &gtk4::Window, place: Place) -> (i32, i32) {
    let display = WidgetExt::display(window);
    let monitor = display
        .downcast_ref::<X11Display>()
        .map(X11Display::primary_monitor);
    let area = monitor.map(|monitor| monitor.geometry());
    let factor = window.scale_factor();
    area.map_or((0, 0), |area| {
        let free = area.width() - window.width();
        let x = match place {
            Place::Middle => free / 2,
            Place::Corner => free - FROM_TOP,
        };
        ((area.x() + x) * factor, (area.y() + FROM_TOP) * factor)
    })
}

fn keep_above(window: u32, (x, y): (i32, i32)) -> Result<(), Box<dyn std::error::Error>> {
    let (server, screen) = RustConnection::connect(None)?;
    let root = server.setup().roots[screen].root;
    let atom = |name: &str| -> Result<u32, Box<dyn std::error::Error>> {
        Ok(server.intern_atom(false, name.as_bytes())?.reply()?.atom)
    };
    let ask = |kind, data: [u32; 5]| {
        let message = ClientMessageEvent::new(32, window, kind, data);
        let to = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        server.send_event(false, root, to, message)
    };
    let (above, sticky) = (atom("_NET_WM_STATE_ABOVE")?, atom("_NET_WM_STATE_STICKY")?);
    ask(
        atom("_NET_WM_STATE")?,
        [ADD, above, sticky, FROM_A_PROGRAM, 0],
    )?;
    let place = atom("_NET_MOVERESIZE_WINDOW")?;
    ask(place, [PLACE, x as u32, y as u32, 0, 0])?;
    // An answer shows that the server has read all of it.
    server.get_input_focus()?.reply()?;
    Ok(())
}

/// Whether the window is on the screen: the desktop has put a picture of it on a monitor, and no
/// screen shield hides it.
pub fn is_seen(window: &gtk4::Window) -> bool {
    let presented = window.frame_clock().is_some_and(|clock| {
        let now = clock.frame_counter();
        (clock.history_start()..=now).any(|frame| {
            let timings = clock.timings(frame);
            timings.is_some_and(|timings| timings.is_complete())
        })
    });
    window.is_mapped() && presented && !is_shielded()
}

fn call(
    bus: &gio::DBusConnection,
    name: &str,
    path: &str,
    method: (&str, &str),
    arguments: Option<&glib::Variant>,
) -> Result<glib::Variant, glib::Error> {
    let (interface, method) = method;
    bus.call_sync(
        Some(name),
        path,
        interface,
        method,
        arguments,
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        LIMIT,
        gio::Cancellable::NONE,
    )
}

fn session_bus() -> Result<gio::DBusConnection, glib::Error> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
}

/// GNOME puts a shield over everything when nobody was there for a while, also without a lock.
fn is_shielded() -> bool {
    let active = session_bus().and_then(|bus| {
        call(
            &bus,
            "org.gnome.ScreenSaver",
            "/org/gnome/ScreenSaver",
            ("org.gnome.ScreenSaver", "GetActive"),
            None,
        )
    });
    active.is_ok_and(|active| active.child_value(0).get() == Some(true))
}

/// Wakes a sleeping screen as a touch of the mouse does. The screen shield has a call that goes too
/// far: it would open a locked screen.
pub fn wake() {
    if let Err(error) = touch_the_mouse() {
        eprintln!("the screen could not be woken: {error}");
    }
}

fn touch_the_mouse() -> Result<(), glib::Error> {
    const NAME: &str = "org.gnome.Mutter.RemoteDesktop";
    let bus = session_bus()?;
    let path = "/org/gnome/Mutter/RemoteDesktop";
    let made = call(&bus, NAME, path, (NAME, "CreateSession"), None)?;
    let session = made.child_value(0);
    let session = session.str().unwrap_or_default();
    let kind = format!("{NAME}.Session");
    let ask = |method, arguments: Option<&glib::Variant>| {
        call(&bus, NAME, session, (kind.as_str(), method), arguments)
    };
    ask("Start", None)?;
    for step in [1.0_f64, -1.0] {
        let step = (step, 0.0_f64).to_variant();
        ask("NotifyPointerMotionRelative", Some(&step))?;
    }
    ask("Stop", None).map(drop)
}
