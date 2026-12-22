//! Ctrl+Alt+Shift+D in the viewer's window shows the next monitor. The screen source never sees the keys.
//!
//! Browsers and the viewer's own system leave these keys to the page. GNOME has nothing on them: Ubuntu
//! uses Ctrl+Alt+D, and GNOME uses Ctrl+Alt+Shift with the arrows, Tab, Escape and R. D is in the same place on
//! the usual Latin keyboards, which matters because a page names a key by its place, and laptops have it.

use source::Command;
use std::time::Duration;
use tokio::time::Instant;

const KEY: &str = "KeyD";
/// On many layouts the right Alt key types characters, so it does not count.
const ALT: &str = "AltLeft";
const CTRL: [&str; 2] = ["ControlLeft", "ControlRight"];
const SHIFT: [&str; 2] = ["ShiftLeft", "ShiftRight"];
/// With one of these down it is another shortcut.
const FOREIGN: [&str; 3] = ["AltRight", "MetaLeft", "MetaRight"];
/// A modifier that is held for longer goes to the source: something there may wait for just that.
const KEEP_FOR: Duration = Duration::from_millis(700);

/// Stands between the viewer's input and the source. Ctrl, Alt and Shift are kept back until what comes
/// next shows what they are for.
#[derive(Default)]
pub struct Shortcut {
    /// Modifiers that are down and that the source does not know of, the first pressed first.
    kept: Vec<Command>,
    /// They were for the shortcut, so letting go of them is no news to the source either.
    used: bool,
    /// When they go to the source all the same.
    due: Option<Instant>,
    /// The keys the source was told are down.
    told: Vec<String>,
    /// The shortcut's own key is still down.
    caught: bool,
    /// Mouse buttons that are down. A modifier changes what dragging does, so then none is kept back.
    buttons: usize,
}

impl Shortcut {
    /// What the source gets for this input: usually the same, sometimes nothing yet, or `NextView`.
    pub fn take(&mut self, command: Command, now: Instant) -> Vec<Command> {
        match &command {
            Command::Key { code, down, .. } => {
                let code = code.clone();
                if *down {
                    self.pressed(code, command, now)
                } else {
                    self.released(&code, command)
                }
            }
            Command::PointerMove { .. } => vec![command],
            Command::PointerButton { down, .. } => {
                self.buttons = if *down {
                    self.buttons + 1
                } else {
                    self.buttons.saturating_sub(1)
                };
                self.with_kept(command)
            }
            _ => self.with_kept(command),
        }
    }

    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// What was kept back, for the source to know from now on.
    pub fn give_up(&mut self) -> Vec<Command> {
        self.due = None;
        self.used = false;
        self.told.extend(self.kept.iter().map(code_of));
        std::mem::take(&mut self.kept)
    }

    fn with_kept(&mut self, command: Command) -> Vec<Command> {
        let mut all = self.give_up();
        all.push(command);
        all
    }

    fn pressed(&mut self, code: String, command: Command, now: Instant) -> Vec<Command> {
        if code == KEY && (self.caught || self.complete()) {
            if self.caught {
                // The browser repeats a key that is held.
                return Vec::new();
            }
            self.caught = true;
            return self.catch();
        }
        if self.told.contains(&code) {
            return vec![command];
        }
        if !is_modifier(&code) || self.buttons > 0 {
            let all = self.with_kept(command);
            self.told.push(code);
            return all;
        }
        if !self.kept.iter().any(|kept| code_of(kept) == code) {
            self.kept.push(command);
            if !self.used {
                self.due.get_or_insert(now + KEEP_FOR);
            }
        }
        Vec::new()
    }

    fn released(&mut self, code: &str, command: Command) -> Vec<Command> {
        if code == KEY && std::mem::take(&mut self.caught) {
            return Vec::new();
        }
        let kept = self.kept.iter().position(|kept| code_of(kept) == code);
        if let Some(at) = kept.filter(|_| self.used) {
            self.kept.remove(at);
            self.used = !self.kept.is_empty();
            return Vec::new();
        }
        let all = if kept.is_some() {
            // Pressed and let go by itself.
            self.with_kept(command)
        } else {
            vec![command]
        };
        self.told.retain(|told| told != code);
        all
    }

    fn complete(&self) -> bool {
        let down = |code: &str| {
            self.told.iter().any(|told| told == code)
                || self.kept.iter().any(|kept| code_of(kept) == code)
        };
        CTRL.into_iter().any(down)
            && SHIFT.into_iter().any(down)
            && down(ALT)
            && !FOREIGN.into_iter().any(down)
    }

    /// Takes back the modifiers that the source knows of, and asks for the next view.
    fn catch(&mut self) -> Vec<Command> {
        let (back, told) = std::mem::take(&mut self.told)
            .into_iter()
            .partition(|code| is_modifier(code));
        self.told = told;
        self.used = true;
        self.due = None;
        let key = |code: &String, down| Command::Key {
            code: code.clone(),
            down,
            caps_lock: None,
        };
        let back: Vec<String> = back;
        let mut all: Vec<Command> = back.iter().rev().map(|code| key(code, false)).collect();
        self.kept
            .splice(..0, back.iter().map(|code| key(code, true)));
        all.push(Command::NextView);
        all
    }
}

fn is_modifier(code: &str) -> bool {
    code == ALT || CTRL.contains(&code) || SHIFT.contains(&code)
}

fn code_of(command: &Command) -> String {
    match command {
        Command::Key { code, .. } => code.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use source::Button;

    /// Presses (`+`) and releases (`-`) keys and tells what the source gets, in the same way. `~` waits
    /// until what is kept back is due, `*` steps, `[` and `]` are the mouse button, `m` a move and `w` the
    /// wheel.
    fn given(shortcut: &mut Shortcut, input: &str) -> String {
        let now = Instant::now();
        let mut got = Vec::new();
        for word in input.split_whitespace() {
            let button = |down| Command::PointerButton {
                button: Button::Left,
                down,
            };
            let command = match word {
                "~" => {
                    if shortcut.due().is_some() {
                        got.extend(shortcut.give_up());
                    }
                    continue;
                }
                "[" => button(true),
                "]" => button(false),
                "m" => Command::PointerMove { x: 0.5, y: 0.5 },
                "w" => Command::Wheel { dx: 0, dy: 120 },
                key => Command::Key {
                    code: key[1..].into(),
                    down: key.starts_with('+'),
                    caps_lock: None,
                },
            };
            got.extend(shortcut.take(command, now));
        }
        let words = got.iter().map(|command| match command {
            Command::Key { code, down, .. } => {
                format!("{}{code}", if *down { '+' } else { '-' })
            }
            Command::PointerButton { down: true, .. } => "[".into(),
            Command::PointerButton { .. } => "]".into(),
            Command::PointerMove { .. } => "m".into(),
            Command::Wheel { .. } => "w".into(),
            Command::NextView => "*".into(),
            other => format!("{other:?}"),
        });
        words.collect::<Vec<_>>().join(" ")
    }

    fn after(input: &str) -> String {
        given(&mut Shortcut::default(), input)
    }

    /// Every order of these words.
    fn orders(words: &[&str]) -> Vec<String> {
        if words.is_empty() {
            return vec![String::new()];
        }
        let mut all = Vec::new();
        for (i, first) in words.iter().enumerate() {
            let rest = [&words[..i], &words[i + 1..]].concat();
            all.extend(orders(&rest).iter().map(|rest| format!("{first} {rest}")));
        }
        all
    }

    /// The keys that are down for a source that got this.
    fn left_down(got: &str) -> Vec<&str> {
        let mut down = Vec::new();
        for word in got.split_whitespace() {
            match word.split_at(1) {
                ("+", key) => down.push(key),
                ("-", key) => down.retain(|other| *other != key),
                _ => {}
            }
        }
        down
    }

    #[test]
    fn the_source_sees_nothing_of_the_shortcut_in_any_order() {
        for pressed in orders(&["+ControlLeft", "+AltLeft", "+ShiftLeft"]) {
            for released in orders(&["-ControlLeft", "-AltLeft", "-ShiftLeft", "-KeyD"]) {
                let input = format!("{pressed} m +KeyD +KeyD {released} +KeyA -KeyA");
                assert_eq!(after(&input), "m * +KeyA -KeyA", "{input}");
            }
        }
        assert_eq!(after("+ControlRight +ShiftRight +AltLeft +KeyD"), "*");
    }

    #[test]
    fn nothing_stays_down_when_the_source_knew_of_the_modifiers() {
        for wait in 0..4 {
            for released in orders(&["-ControlLeft", "-AltLeft", "-ShiftLeft", "-KeyD"]) {
                let mut words = vec!["+ControlLeft", "+AltLeft", "+ShiftLeft", "+KeyD"];
                words.insert(wait, "~");
                let got = after(&format!("{} {released}", words.join(" ")));
                assert!(left_down(&got).is_empty() && !got.contains("KeyD"), "{got}");
                // They are up before the view changes.
                let before = got.split('*').next().unwrap();
                assert!(left_down(before).is_empty(), "{got}");
            }
        }
    }

    #[test]
    fn it_steps_again_while_the_modifiers_are_held_and_they_still_work_for_others() {
        let mut shortcut = Shortcut::default();
        let held = "+ControlLeft +AltLeft +ShiftLeft +KeyD -KeyD +KeyD -KeyD ~";
        assert_eq!(given(&mut shortcut, held), "* *");
        assert_eq!(
            given(
                &mut shortcut,
                "-ShiftLeft +KeyT -KeyT -AltLeft -ControlLeft"
            ),
            "+ControlLeft +AltLeft +KeyT -KeyT -AltLeft -ControlLeft"
        );
    }

    #[test]
    fn everything_else_arrives_as_it_was_typed() {
        for input in [
            "+ShiftLeft +KeyD -KeyD -ShiftLeft",
            "+ControlLeft +AltLeft +KeyD -KeyD -AltLeft -ControlLeft",
            "+ControlLeft +AltLeft +ShiftLeft +ArrowUp -ArrowUp -ShiftLeft -AltLeft -ControlLeft",
            // AltGr on Windows, and a shortcut with the Windows key.
            "+ControlLeft +AltRight +ShiftLeft +KeyD -KeyD -ShiftLeft -AltRight -ControlLeft",
            "+MetaLeft +ControlLeft +AltLeft +ShiftLeft +KeyD -KeyD",
            "+AltLeft -AltLeft",
            "+ControlLeft +ShiftLeft -ControlLeft -ShiftLeft",
            "+ControlLeft [ ] -ControlLeft",
            "+ControlLeft w -ControlLeft",
            "[ +ShiftLeft m -ShiftLeft ]",
            "+KeyA +KeyA -KeyA -KeyB",
        ] {
            assert_eq!(after(input), input);
        }
    }

    #[test]
    fn a_modifier_held_by_itself_arrives_after_a_moment() {
        let mut shortcut = Shortcut::default();
        assert_eq!(given(&mut shortcut, "+AltLeft"), "");
        let due = shortcut.due().unwrap().duration_since(Instant::now());
        assert!(due <= KEEP_FOR);
        assert_eq!(given(&mut shortcut, "~ -AltLeft"), "+AltLeft -AltLeft");
        assert_eq!(shortcut.due(), None);
    }
}
