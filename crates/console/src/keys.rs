//! Keys by their place on a US keyboard, as the bytes a terminal sends.

use std::collections::HashSet;

/// What pressing a key does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    Bytes(Vec<u8>),
    Paste,
    PageUp,
    PageDown,
    Nothing,
}

/// The keys that are down and the lock state.
#[derive(Debug, Default)]
pub struct Keyboard {
    down: HashSet<String>,
    caps_lock: bool,
}

impl Keyboard {
    /// A key went down. `application` is the terminal's cursor key mode. A key that is already down
    /// is not pressed again: holding it is the caller's to repeat.
    pub fn press(&mut self, code: &str, caps_lock: Option<bool>, application: bool) -> Press {
        let new = self.down.insert(code.to_owned());
        match caps_lock {
            Some(on) => self.caps_lock = on,
            None if new && code == "CapsLock" => self.caps_lock = !self.caps_lock,
            None => {}
        }
        if new {
            self.meaning(code, application)
        } else {
            Press::Nothing
        }
    }

    pub fn release(&mut self, code: &str) {
        self.down.remove(code);
    }

    fn either(&self, left: &str, right: &str) -> bool {
        self.down.contains(left) || self.down.contains(right)
    }

    /// What this key does with the modifiers held now.
    pub fn meaning(&self, code: &str, application: bool) -> Press {
        let shift = self.either("ShiftLeft", "ShiftRight");
        let control = self.either("ControlLeft", "ControlRight");
        let alt = self.either("AltLeft", "AltRight");
        let meta = self.either("MetaLeft", "MetaRight");
        match code {
            "KeyV" if meta || (control && shift) => return Press::Paste,
            "Insert" if shift => return Press::Paste,
            "PageUp" if shift => return Press::PageUp,
            "PageDown" if shift => return Press::PageDown,
            // Copying happens when the selection is made. Not an interrupt.
            "KeyC" if meta || (control && shift) => return Press::Nothing,
            _ if meta => return Press::Nothing,
            _ => {}
        }
        let modifiers = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
        if let Some(bytes) = named(code, modifiers, application) {
            return Press::Bytes(bytes);
        }
        let Some((plain, shifted)) = character(code) else {
            return Press::Nothing;
        };
        let upper = shift != (self.caps_lock && plain.is_ascii_lowercase());
        let c = if upper { shifted } else { plain };
        let byte = if control { controlled(c, plain) } else { c };
        Press::Bytes(if alt { vec![0x1b, byte] } else { vec![byte] })
    }
}

/// The control character a key gives, or the key itself when it has none.
fn controlled(c: u8, plain: u8) -> u8 {
    match (c, plain) {
        (b'@'..=b'_' | b'a'..=b'z', _) => c & 0x1f,
        (b' ', _) | (_, b'2') => 0,
        (b'?', _) => 0x7f,
        (_, b'/' | b'-') => 0x1f,
        (_, b'6') => 0x1e,
        _ => c,
    }
}

/// Keys that send a sequence. `modifiers` is 1 plus 1 for Shift, 2 for Alt and 4 for Control.
fn named(code: &str, modifiers: u8, application: bool) -> Option<Vec<u8>> {
    let held = modifiers - 1;
    let (shift, alt, control) = (held & 1 != 0, held & 2 != 0, held & 4 != 0);
    let simple = |byte: u8| Some(if alt { vec![0x1b, byte] } else { vec![byte] });
    let letter = |letter: char, single_shift: bool| {
        Some(match (modifiers, single_shift) {
            (1, true) => format!("\x1bO{letter}"),
            (1, false) => format!("\x1b[{letter}"),
            _ => format!("\x1b[1;{modifiers}{letter}"),
        })
    };
    let sequence = match code {
        "Enter" | "NumpadEnter" => return simple(b'\r'),
        "Escape" => return simple(0x1b),
        "Backspace" if control => return simple(0x08),
        "Backspace" => return simple(0x7f),
        "Tab" if shift => Some("\x1b[Z".into()),
        "Tab" => return simple(b'\t'),
        "ArrowUp" => letter('A', application),
        "ArrowDown" => letter('B', application),
        "ArrowRight" => letter('C', application),
        "ArrowLeft" => letter('D', application),
        "Home" => letter('H', application),
        "End" => letter('F', application),
        "F1" => letter('P', true),
        "F2" => letter('Q', true),
        "F3" => letter('R', true),
        "F4" => letter('S', true),
        _ => {
            let number = match code {
                "Insert" => 2,
                "Delete" => 3,
                "PageUp" => 5,
                "PageDown" => 6,
                "F5" => 15,
                "F6" => 17,
                "F7" => 18,
                "F8" => 19,
                "F9" => 20,
                "F10" => 21,
                "F11" => 23,
                "F12" => 24,
                _ => return None,
            };
            Some(match modifiers {
                1 => format!("\x1b[{number}~"),
                _ => format!("\x1b[{number};{modifiers}~"),
            })
        }
    };
    sequence.map(String::into_bytes)
}

/// The key's character without and with Shift.
fn character(code: &str) -> Option<(u8, u8)> {
    if let Some([letter @ b'A'..=b'Z']) = code.strip_prefix("Key").map(str::as_bytes) {
        return Some((letter.to_ascii_lowercase(), *letter));
    }
    if let Some([digit @ b'0'..=b'9']) = code.strip_prefix("Digit").map(str::as_bytes) {
        return Some((*digit, b")!@#$%^&*("[usize::from(digit - b'0')]));
    }
    if let Some([digit @ b'0'..=b'9']) = code.strip_prefix("Numpad").map(str::as_bytes) {
        return Some((*digit, *digit));
    }
    let same = |c| Some((c, c));
    match code {
        "Space" => same(b' '),
        "Minus" => Some((b'-', b'_')),
        "Equal" => Some((b'=', b'+')),
        "BracketLeft" => Some((b'[', b'{')),
        "BracketRight" => Some((b']', b'}')),
        "Backslash" | "IntlBackslash" => Some((b'\\', b'|')),
        "Semicolon" => Some((b';', b':')),
        "Quote" => Some((b'\'', b'"')),
        "Backquote" => Some((b'`', b'~')),
        "Comma" => Some((b',', b'<')),
        "Period" => Some((b'.', b'>')),
        "Slash" => Some((b'/', b'?')),
        "NumpadAdd" => same(b'+'),
        "NumpadSubtract" => same(b'-'),
        "NumpadMultiply" => same(b'*'),
        "NumpadDivide" => same(b'/'),
        "NumpadDecimal" => same(b'.'),
        "NumpadEqual" => same(b'='),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(held: &[&str], caps: bool, code: &str) -> Press {
        let mut keyboard = Keyboard::default();
        for key in held {
            keyboard.press(key, Some(caps), false);
        }
        keyboard.press(code, Some(caps), false)
    }

    fn sends(held: &[&str], code: &str, bytes: &[u8]) {
        assert_eq!(
            with(held, false, code),
            Press::Bytes(bytes.into()),
            "{held:?} {code}"
        );
    }

    #[test]
    fn plain_and_shifted_characters() {
        sends(&[], "KeyA", b"a");
        sends(&["ShiftLeft"], "KeyA", b"A");
        sends(&[], "Digit2", b"2");
        sends(&["ShiftRight"], "Digit2", b"@");
        sends(&["ShiftLeft"], "Slash", b"?");
        sends(&[], "Space", b" ");
        sends(&[], "Numpad7", b"7");
    }

    #[test]
    fn caps_lock_turns_letters_only() {
        assert_eq!(with(&[], true, "KeyA"), Press::Bytes(b"A".into()));
        assert_eq!(
            with(&["ShiftLeft"], true, "KeyA"),
            Press::Bytes(b"a".into())
        );
        assert_eq!(with(&[], true, "Digit1"), Press::Bytes(b"1".into()));
        let mut keyboard = Keyboard::default();
        keyboard.press("CapsLock", None, false);
        keyboard.release("CapsLock");
        assert_eq!(
            keyboard.press("KeyA", None, false),
            Press::Bytes(b"A".into())
        );
    }

    #[test]
    fn control_and_alt() {
        sends(&["ControlLeft"], "KeyC", &[3]);
        sends(&["ControlLeft"], "BracketLeft", &[0x1b]);
        sends(&["ControlLeft"], "Space", &[0]);
        sends(&["ControlLeft"], "Digit2", &[0]);
        sends(&["ControlLeft"], "Slash", &[0x1f]);
        sends(&["ControlLeft"], "Backslash", &[0x1c]);
        sends(&["AltLeft"], "KeyB", b"\x1bb");
        sends(&["ControlLeft", "AltLeft"], "KeyB", b"\x1b\x02");
        sends(&["ControlLeft"], "Backspace", &[8]);
    }

    #[test]
    fn named_keys() {
        sends(&[], "ArrowUp", b"\x1b[A");
        sends(&["ControlLeft"], "ArrowRight", b"\x1b[1;5C");
        sends(&[], "F1", b"\x1bOP");
        sends(&["ShiftLeft"], "F5", b"\x1b[15;2~");
        sends(&[], "Delete", b"\x1b[3~");
        sends(&["ShiftLeft"], "Tab", b"\x1b[Z");
        sends(&[], "Backspace", &[0x7f]);
        let mut keyboard = Keyboard::default();
        assert_eq!(
            keyboard.press("ArrowUp", None, true),
            Press::Bytes(b"\x1bOA".into())
        );
    }

    #[test]
    fn shortcuts_of_the_console_itself() {
        assert_eq!(with(&["ShiftLeft"], false, "Insert"), Press::Paste);
        assert_eq!(
            with(&["ControlLeft", "ShiftLeft"], false, "KeyV"),
            Press::Paste
        );
        assert_eq!(
            with(&["ControlLeft", "ShiftLeft"], false, "KeyC"),
            Press::Nothing
        );
        assert_eq!(with(&["ShiftLeft"], false, "PageUp"), Press::PageUp);
        assert_eq!(with(&["MetaLeft"], false, "KeyQ"), Press::Nothing);
    }

    #[test]
    fn a_held_key_is_pressed_once() {
        let mut keyboard = Keyboard::default();
        assert_eq!(
            keyboard.press("KeyA", None, false),
            Press::Bytes(b"a".into())
        );
        assert_eq!(keyboard.press("KeyA", None, false), Press::Nothing);
        keyboard.release("KeyA");
        assert_eq!(
            keyboard.press("KeyA", None, false),
            Press::Bytes(b"a".into())
        );
    }
}
