//! What a viewer does with mouse and keys, as the screen's source takes it.

use crate::shortcut::Shortcut;
use share::{Button, Input, WheelUnit};
use source::Command;
use tokio::time::Instant;

/// A browser counts a notch of the wheel as this many pixels or lines.
const PIXELS: f64 = 100.0;
const LINES: f64 = 3.0;
const NOTCH: f64 = 120.0;

/// Keeps what is down, and the shortcut for the next monitor.
#[derive(Default)]
pub struct Hands {
    shortcut: Shortcut,
    down: Vec<Command>,
}

impl Hands {
    /// What the source gets for this. `NextView` may be among it.
    pub fn take(&mut self, input: Input) -> Vec<Command> {
        let mut all = Vec::new();
        for command in commands(input) {
            all.extend(self.shortcut.take(command, Instant::now()));
        }
        self.remember(&all);
        all
    }

    pub fn due(&self) -> Option<Instant> {
        self.shortcut.due()
    }

    pub fn give_up(&mut self) -> Vec<Command> {
        let kept = self.shortcut.give_up();
        self.remember(&kept);
        kept
    }

    fn remember(&mut self, commands: &[Command]) {
        for command in commands {
            let (Some(up), down) = released(command) else {
                continue;
            };
            self.down.retain(|other| *other != up);
            if down {
                self.down.push(up);
            }
        }
    }

    /// Lets go of everything, the last pressed first.
    pub fn release(&mut self) -> Vec<Command> {
        self.shortcut = Shortcut::default();
        let mut all = std::mem::take(&mut self.down);
        all.reverse();
        all
    }
}

/// The command that lets go of the same key or button, and whether this one pressed it.
fn released(command: &Command) -> (Option<Command>, bool) {
    match command {
        Command::Key { code, down, .. } => {
            let code = code.clone();
            let up = Command::Key {
                code,
                down: false,
                caps_lock: None,
            };
            (Some(up), *down)
        }
        Command::PointerButton { button, down } => {
            let button = *button;
            let up = Command::PointerButton {
                button,
                down: false,
            };
            (Some(up), *down)
        }
        _ => (None, false),
    }
}

fn commands(input: Input) -> Vec<Command> {
    match input {
        Input::Move { x, y } => vec![Command::PointerMove { x, y }],
        Input::Button { button, down, x, y } => {
            let button = match button {
                Button::Left => source::Button::Left,
                Button::Right => source::Button::Right,
                Button::Middle => source::Button::Middle,
            };
            vec![
                Command::PointerMove { x, y },
                Command::PointerButton { button, down },
            ]
        }
        Input::Wheel { dx, dy, unit, x, y } => {
            let notch = |by: f64| {
                let notches = match unit {
                    WheelUnit::Pixel => by / PIXELS,
                    WheelUnit::Line => by / LINES,
                    WheelUnit::Page => by,
                };
                (notches * NOTCH).clamp(-10.0 * NOTCH, 10.0 * NOTCH).round() as i32
            };
            vec![
                Command::PointerMove { x, y },
                Command::Wheel {
                    dx: notch(dx),
                    dy: notch(dy),
                },
            ]
        }
        Input::Key { code, down, .. } => vec![Command::Key {
            code,
            down,
            caps_lock: None,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: &str, down: bool) -> Input {
        Input::Key {
            code: code.into(),
            key: None,
            down,
        }
    }

    #[test]
    fn everything_that_is_down_is_let_go_of() {
        let mut hands = Hands::default();
        hands.take(key("KeyA", true));
        hands.take(key("KeyB", true));
        hands.take(key("KeyA", false));
        hands.take(Input::Button {
            button: Button::Left,
            down: true,
            x: 0.5,
            y: 0.5,
        });
        let up = hands.release();
        assert_eq!(
            up,
            [
                Command::PointerButton {
                    button: source::Button::Left,
                    down: false
                },
                Command::Key {
                    code: "KeyB".into(),
                    down: false,
                    caps_lock: None
                }
            ]
        );
        assert!(hands.release().is_empty());
    }

    #[test]
    fn a_notch_of_the_wheel_is_one_in_every_unit() {
        let wheel = |dy, unit| {
            let (dx, x, y) = (0.0, 0.1, 0.2);
            commands(Input::Wheel { dx, dy, unit, x, y })[1].clone()
        };
        for (dy, unit) in [
            (100.0, WheelUnit::Pixel),
            (3.0, WheelUnit::Line),
            (1.0, WheelUnit::Page),
        ] {
            assert_eq!(wheel(dy, unit), Command::Wheel { dx: 0, dy: 120 });
        }
        assert_eq!(
            wheel(1e12, WheelUnit::Page),
            Command::Wheel { dx: 0, dy: 1200 }
        );
    }

    #[test]
    fn the_shortcut_for_the_next_monitor_works_here_too() {
        let mut hands = Hands::default();
        let mut got = Vec::new();
        for code in ["ControlLeft", "AltLeft", "ShiftLeft", "KeyD"] {
            got.extend(hands.take(key(code, true)));
        }
        assert_eq!(got, [Command::NextView]);
    }
}
