//! Turns the viewer's input into the desktop's. It runs on its own thread, since typing a character the
//! layout lacks takes pauses that must not hold up the picture.

use crate::compositor::Remote;
use crate::keymap::{self, keysym};
use crate::keys;
use crate::monitors::Shot;
use source::{Button, Command};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

const NOTCH: i32 = 120;
/// GTK and Mutter take ten units of smooth scrolling for a notch.
const UNITS_A_NOTCH: f64 = 10.0;
/// META_REMOTE_DESKTOP_NOTIFY_AXIS_FLAGS_SOURCE_WHEEL.
const FROM_A_WHEEL: u32 = 1 << 1;
/// Input methods work asynchronously: at full speed they lose the place between characters.
const INPUT_METHOD_PAUSE: Duration = Duration::from_millis(30);
/// Shift, Ctrl and AltGr: held, they would change what a typed character means.
const CHANGES_TEXT: [u32; 5] = [42, 54, keys::LEFT_CTRL, 97, 100];

/// Handles input until dropped, then lets go of every key and button.
pub struct Input {
    to: Option<Sender<Command>>,
    stop: Arc<AtomicBool>,
    caps_lock: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Input {
    /// `shot` is what the viewer's positions are fractions of, and `caps_lock` how the desktop's lock is
    /// now.
    pub fn start(remote: Remote, shot: Shot, caps_lock: bool) -> std::io::Result<Self> {
        let (to, from) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let caps_lock = Arc::new(AtomicBool::new(caps_lock));
        let hands = Hands {
            desk: remote,
            shot,
            on: None,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            caps_at_start: caps_lock.load(Ordering::Relaxed),
            caps_lock: caps_lock.clone(),
            caps_tried: None,
            stop: stop.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("input".into())
            .spawn(move || hands.work(&from))?;
        Ok(Self {
            to: Some(to),
            stop,
            caps_lock,
            thread: Some(thread),
        })
    }

    pub fn send(&self, command: Command) {
        if let Some(to) = &self.to {
            // The thread ends only when this is dropped.
            let _ = to.send(command);
        }
    }

    /// The desktop's Caps Lock changed.
    pub fn caps_lock(&self, on: bool) {
        self.caps_lock.store(on, Ordering::Relaxed);
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.to = None;
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            eprintln!("the input thread broke");
        }
    }
}

/// Where the hands press: the compositor, or a list in tests.
trait Desk {
    fn key(&self, code: u32, down: bool);
    fn keysym(&self, keysym: u32, down: bool);
    fn button(&self, code: i32, down: bool);
    fn pointer(&self, monitor: usize, at: (f64, f64));
    fn wheel_notches(&self, axis: u32, notches: i32);
    fn wheel_smooth(&self, dx: f64, dy: f64);
    /// Whether the current layout can type a keysym.
    fn typable(&self) -> Box<dyn Fn(u32) -> bool>;
    fn caps_lock(&self) -> Option<bool> {
        None
    }
    fn set_caps_lock(&self, _on: bool) -> bool {
        false
    }
    fn avoid_edges(&self) -> bool {
        true
    }
    fn pause(&self, time: Duration);
    /// Returns once everything before has arrived.
    fn settle(&self);
}

impl Desk for Remote {
    fn key(&self, code: u32, down: bool) {
        match self {
            Self::Mutter(remote) => remote.key(code, down),
            Self::Hyprland(remote) => remote.key(code, down),
        }
    }
    fn keysym(&self, keysym: u32, down: bool) {
        match self {
            Self::Mutter(remote) => remote.keysym(keysym, down),
            Self::Hyprland(remote) => remote.keysym(keysym, down),
        }
    }
    fn button(&self, code: i32, down: bool) {
        match self {
            Self::Mutter(remote) => remote.button(code, down),
            Self::Hyprland(remote) => remote.button(code, down),
        }
    }
    fn pointer(&self, monitor: usize, at: (f64, f64)) {
        match self {
            Self::Mutter(remote) => remote.pointer(monitor, at),
            Self::Hyprland(remote) => remote.pointer(monitor, at),
        }
    }
    fn wheel_notches(&self, axis: u32, notches: i32) {
        match self {
            Self::Mutter(remote) => remote.wheel_notches(axis, notches),
            Self::Hyprland(remote) => remote.wheel_notches(axis, notches),
        }
    }
    fn wheel_smooth(&self, dx: f64, dy: f64) {
        match self {
            Self::Mutter(remote) => remote.wheel_smooth(dx, dy, FROM_A_WHEEL),
            Self::Hyprland(remote) => remote.wheel_smooth(dx, dy),
        }
    }
    fn typable(&self) -> Box<dyn Fn(u32) -> bool> {
        let Self::Mutter(remote) = self else {
            return Box::new(|_| true);
        };
        match remote.layout().and_then(|name| keymap::typable(&name)) {
            Some(symbols) => Box::new(move |symbol| symbols.contains(&symbol)),
            // Every Latin layout has ASCII, Enter and Tab.
            None => Box::new(|symbol| {
                (0x20..0x7f).contains(&symbol) || [0xff0d, 0xff09].contains(&symbol)
            }),
        }
    }
    fn caps_lock(&self) -> Option<bool> {
        match self {
            Self::Mutter(_) => None,
            Self::Hyprland(remote) => remote.caps_lock(),
        }
    }
    fn set_caps_lock(&self, on: bool) -> bool {
        if let Remote::Hyprland(remote) = self {
            remote.set_caps_lock(on);
            return true;
        }
        false
    }
    fn avoid_edges(&self) -> bool {
        matches!(self, Remote::Mutter(_))
    }
    fn pause(&self, time: Duration) {
        std::thread::sleep(time);
    }
    fn settle(&self) {
        match self {
            Self::Mutter(remote) => remote.settle(),
            Self::Hyprland(remote) => remote.settle(),
        }
    }
}

struct Hands<D: Desk> {
    desk: D,
    shot: Shot,
    /// The monitor the pointer was put on last.
    on: Option<usize>,
    keys: BTreeSet<u32>,
    buttons: BTreeSet<i32>,
    caps_at_start: bool,
    caps_lock: Arc<AtomicBool>,
    /// The state last asked for by pressing Caps Lock. A layout may have made that key something
    /// else, so it is pressed once for each change and not until it works.
    caps_tried: Option<bool>,
    stop: Arc<AtomicBool>,
}

impl<D: Desk> Hands<D> {
    fn work(mut self, from: &Receiver<Command>) {
        while let Ok(command) = from.recv() {
            if self.stopping() {
                break;
            }
            self.carry_out(command);
        }
        self.let_go();
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn carry_out(&mut self, command: Command) {
        match command {
            Command::PointerMove { x, y } => self.point(x, y),
            Command::PointerButton { button, down } => {
                let code = button_code(button);
                if down {
                    self.buttons.insert(code);
                } else if !self.buttons.remove(&code) {
                    return;
                }
                self.desk.button(code, down);
            }
            Command::Wheel { dx, dy } => self.wheel(dx, dy),
            Command::Key {
                code,
                down,
                caps_lock,
            } => self.key(&code, down, caps_lock),
            Command::Text { text } => self.text(&text),
            Command::CtrlAltDel => {
                let chord = [keys::LEFT_CTRL, keys::LEFT_ALT, keys::DELETE];
                for key in chord {
                    self.desk.key(key, true);
                }
                for key in chord.into_iter().rev() {
                    self.desk.key(key, false);
                    self.keys.remove(&key);
                }
            }
            _ => {}
        }
    }

    fn point(&mut self, x: f64, y: f64) {
        let Some((monitor, at)) = self.shot.aim(x, y) else {
            return;
        };
        if self.on != Some(monitor) && self.desk.avoid_edges() {
            // GNOME stops a pointer that leaves a monitor beside the top bar or a hot corner, also one
            // that is told where to be. It stops it once on the way to a place clear of the edges.
            let clear = self.shot.parts[monitor].clear_of_edges(at);
            self.desk.pointer(monitor, clear);
            self.desk.pointer(monitor, clear);
            self.on = Some(monitor);
        }
        self.desk.pointer(monitor, at);
    }

    fn wheel(&self, dx: i32, dy: i32) {
        if dx % NOTCH == 0 && dy % NOTCH == 0 {
            for (axis, distance) in [(0, dy), (1, dx)] {
                if distance != 0 {
                    self.desk.wheel_notches(axis, distance / NOTCH);
                }
            }
        } else {
            let units = |distance| f64::from(distance) * UNITS_A_NOTCH / f64::from(NOTCH);
            self.desk.wheel_smooth(units(dx), units(dy));
        }
    }

    fn key(&mut self, name: &str, down: bool, viewer_caps: Option<bool>) {
        let Some(code) = keys::evdev(name) else {
            return;
        };
        if let Some(on) = viewer_caps {
            // The viewer's lock already changed; pressing its key here too would undo that. Browsers
            // disagree on the state a press reports, so only its release counts.
            if code == keys::CAPS_LOCK {
                if !down {
                    self.set_caps_lock(on);
                }
                return;
            }
            if down {
                self.set_caps_lock(on);
            }
        }
        if down {
            // The desktop repeats a held key itself.
            if !self.keys.insert(code) {
                return;
            }
        } else if !self.keys.remove(&code) {
            return;
        }
        self.desk.key(code, down);
    }

    fn set_caps_lock(&mut self, on: bool) {
        if self.desk.set_caps_lock(on) {
            self.caps_lock.store(on, Ordering::Relaxed);
        } else if self.caps_lock.load(Ordering::Relaxed) == on {
            self.caps_tried = None;
        } else if self.caps_tried != Some(on) {
            self.caps_tried = Some(on);
            self.desk.key(keys::CAPS_LOCK, true);
            self.desk.key(keys::CAPS_LOCK, false);
        }
    }

    fn text(&mut self, text: &str) {
        let caps_lock = self
            .desk
            .caps_lock()
            .unwrap_or_else(|| self.caps_lock.load(Ordering::Relaxed));
        self.set_caps_lock(false);
        let held: Vec<u32> = CHANGES_TEXT
            .into_iter()
            .filter(|key| self.keys.contains(key))
            .collect();
        for key in &held {
            self.desk.key(*key, false);
        }
        let typable = self.desk.typable();
        let numbers = "U0123456789abcdef "
            .chars()
            .all(|needed| typable(keysym(needed)));
        let mut missed = 0;
        for character in text.chars() {
            if self.stopping() {
                break;
            }
            let symbol = keysym(character);
            if typable(symbol) {
                self.tap(symbol);
            } else if numbers && !character.is_control() {
                self.by_number(character);
            } else {
                missed += 1;
            }
        }
        if missed > 0 {
            eprintln!("{missed} characters of a text are not on the keyboard layout in use");
        }
        for key in &held {
            self.desk.key(*key, true);
        }
        self.set_caps_lock(caps_lock);
    }

    fn tap(&self, symbol: u32) {
        self.desk.keysym(symbol, true);
        self.desk.keysym(symbol, false);
    }

    /// Ctrl+Shift+U, the character's number and a space: how GTK and IBus enter any character.
    fn by_number(&self, character: char) {
        const CTRL: u32 = 0xffe3;
        const SHIFT: u32 = 0xffe1;
        self.desk.pause(INPUT_METHOD_PAUSE);
        self.desk.keysym(CTRL, true);
        self.desk.keysym(SHIFT, true);
        self.tap(keysym('U'));
        self.desk.keysym(SHIFT, false);
        self.desk.keysym(CTRL, false);
        self.desk.pause(INPUT_METHOD_PAUSE);
        for digit in format!("{:x}", u32::from(character)).chars() {
            self.tap(keysym(digit));
        }
        self.tap(keysym(' '));
        self.desk.pause(INPUT_METHOD_PAUSE);
    }

    fn let_go(&mut self) {
        for button in std::mem::take(&mut self.buttons) {
            self.desk.button(button, false);
        }
        for key in std::mem::take(&mut self.keys) {
            self.desk.key(key, false);
        }
        self.set_caps_lock(self.caps_at_start);
        self.desk.settle();
    }
}

fn button_code(button: Button) -> i32 {
    match button {
        Button::Left => 0x110,
        Button::Right => 0x111,
        Button::Middle => 0x112,
        Button::Back => 0x113,
        Button::Forward => 0x114,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitors::{shot, tests::monitor};
    use source::View;
    use std::cell::RefCell;

    #[derive(Default)]
    struct List {
        done: RefCell<Vec<String>>,
        caps_lock: Arc<AtomicBool>,
        cyrillic: bool,
    }

    impl List {
        fn add(&self, what: String) {
            self.done.borrow_mut().push(what);
        }
    }

    impl Desk for List {
        fn key(&self, code: u32, down: bool) {
            if code == keys::CAPS_LOCK && down {
                self.caps_lock.fetch_xor(true, Ordering::Relaxed);
            }
            self.add(format!("{}{code}", if down { '+' } else { '-' }));
        }
        fn keysym(&self, keysym: u32, down: bool) {
            if down {
                self.add(format!("{keysym:x}"));
            }
        }
        fn button(&self, code: i32, down: bool) {
            self.add(format!("{}b{code:x}", if down { '+' } else { '-' }));
        }
        fn pointer(&self, monitor: usize, (x, y): (f64, f64)) {
            self.add(format!("{monitor}:{x:.1},{y:.1}"));
        }
        fn wheel_notches(&self, axis: u32, notches: i32) {
            self.add(format!("notch{axis}:{notches}"));
        }
        fn wheel_smooth(&self, dx: f64, dy: f64) {
            self.add(format!("smooth{dx},{dy}"));
        }
        fn typable(&self) -> Box<dyn Fn(u32) -> bool> {
            let latin = !self.cyrillic;
            Box::new(move |symbol| symbol < if latin { 0x80 } else { 0x40 })
        }
        fn pause(&self, _: Duration) {}
        fn settle(&self) {}
    }

    fn after(commands: impl IntoIterator<Item = Command>, caps_lock: bool) -> Vec<String> {
        done(List::default(), commands, caps_lock)
    }

    fn done(
        desk: List,
        commands: impl IntoIterator<Item = Command>,
        caps_lock: bool,
    ) -> Vec<String> {
        desk.caps_lock.store(caps_lock, Ordering::Relaxed);
        let caps_lock = desk.caps_lock.clone();
        let two = [
            monitor("DP-1", true, (0, 0, 1000, 500)),
            monitor("DP-2", false, (1000, 0, 1000, 500)),
        ];
        let mut hands = Hands {
            desk,
            shot: shot(&two, &View::All).unwrap(),
            on: None,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            caps_at_start: caps_lock.load(Ordering::Relaxed),
            caps_lock,
            caps_tried: None,
            stop: Arc::default(),
        };
        for command in commands {
            hands.carry_out(command);
        }
        hands.let_go();
        hands.desk.done.take()
    }

    fn key(code: &str, down: bool, caps_lock: Option<bool>) -> Command {
        Command::Key {
            code: code.into(),
            down,
            caps_lock,
        }
    }

    #[test]
    fn whatever_is_down_is_let_go() {
        let button = |down| Command::PointerButton {
            button: Button::Right,
            down,
        };
        let left = after(
            [
                key("ShiftLeft", true, None),
                key("KeyA", true, None),
                key("KeyA", true, None),
                key("KeyB", false, None),
                button(true),
            ],
            false,
        );
        assert_eq!(left, ["+42", "+30", "+b111", "-b111", "-30", "-42"]);
        let nothing = after([button(true), button(false), button(false)], false);
        assert_eq!(nothing, ["+b111", "-b111"]);
    }

    #[test]
    fn caps_lock_follows_the_viewer_and_goes_back() {
        let typed = after(
            [
                key("CapsLock", true, Some(false)),
                key("CapsLock", false, Some(true)),
                key("KeyA", true, Some(true)),
                key("KeyA", false, Some(true)),
            ],
            false,
        );
        assert_eq!(typed, ["+58", "-58", "+30", "-30", "+58", "-58"]);
    }

    #[test]
    fn text_is_typed_without_the_held_modifiers_or_caps_lock() {
        let typed = after(
            [
                key("ShiftLeft", true, None),
                Command::Text {
                    text: "aé\n\u{7}".into(),
                },
            ],
            true,
        );
        assert_eq!(
            typed.join(" "),
            "+42 +58 -58 -42 61 ffe3 ffe1 55 65 39 20 +42 +58 -58 -42"
        );
    }

    #[test]
    fn a_layout_without_latin_letters_types_only_what_it_has() {
        let desk = List {
            cyrillic: true,
            ..List::default()
        };
        let text = "1a é2".into();
        assert_eq!(
            done(desk, [Command::Text { text }], false),
            ["31", "20", "32"]
        );
    }

    #[test]
    fn the_pointer_gets_to_another_monitor_past_the_top_bar() {
        let to = |x, y| Command::PointerMove { x, y };
        let moved = after(
            [to(0.25, 0.5), to(0.4, 0.0), to(0.6, 0.02), to(0.7, 0.02)],
            false,
        );
        assert_eq!(
            moved,
            [
                "0:500.0,250.0",
                "0:500.0,250.0",
                "0:500.0,250.0",
                "0:800.0,0.0",
                "1:200.0,100.0",
                "1:200.0,100.0",
                "1:200.0,10.0",
                "1:400.0,10.0",
            ]
        );
    }

    #[test]
    fn wheel_notches_stay_whole() {
        let moved = after(
            [
                Command::Wheel { dx: 0, dy: 240 },
                Command::Wheel { dx: -120, dy: 0 },
                Command::Wheel { dx: 0, dy: 30 },
            ],
            false,
        );
        assert_eq!(moved, ["notch0:2", "notch1:-1", "smooth0,2.5"]);
    }
}
