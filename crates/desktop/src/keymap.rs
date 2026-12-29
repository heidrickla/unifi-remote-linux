//! Which characters the user's keyboard layout can type, read from the compositor's keymap.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use xkbcommon::xkb;

/// The largest keymap read; a full one is about 70 KiB.
const LARGEST_KEYMAP: u32 = 4 * 1024 * 1024;

/// Mutter types what is on a key alone, with Shift and with AltGr, and gets anything further wrong.
const LEVELS: u32 = 3;

/// The keysym that stands for a character of typed text.
pub fn keysym(character: char) -> u32 {
    match character {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        other => xkb::utf32_to_keysym(u32::from(other)).raw(),
    }
}

/// Every keysym Mutter can type with the layout called `name`, or `None` when the compositor tells no keymap.
pub fn typable(name: &str) -> Option<HashSet<u32>> {
    let text = compositor_keymap()?;
    symbols(&text, name)
}

fn symbols(text: &str, name: &str) -> Option<HashSet<u32>> {
    let keymap = xkb::Keymap::new_from_string(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        text.to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )?;
    let layout = (0..keymap.num_layouts()).find(|index| keymap.layout_get_name(*index) == name)?;
    // Mutter takes the first key that has it, whether or not another has it on a lower level.
    let mut found = HashMap::new();
    keymap.key_for_each(|keymap, key| {
        for level in 0..keymap.num_levels_for_key(key, layout) {
            // A level with several keysyms at once types more than one character.
            if let [symbol] = keymap.key_get_syms_by_level(key, layout, level) {
                found.entry(symbol.raw()).or_insert(level);
            }
        }
    });
    Some(
        found
            .into_iter()
            .filter_map(|(symbol, level)| (level < LEVELS).then_some(symbol))
            .collect(),
    )
}

#[derive(Default)]
struct Reader {
    keymap: Option<String>,
    keyboard: bool,
}

fn compositor_keymap() -> Option<String> {
    let mut socket = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    // An absolute WAYLAND_DISPLAY replaces the directory.
    socket.push(std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into()));
    read(&socket)
}

pub fn read(socket: &Path) -> Option<String> {
    let connection = Connection::from_socket(UnixStream::connect(socket).ok()?).ok()?;
    let (globals, mut queue) = registry_queue_init::<Reader>(&connection).ok()?;
    let handle = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=5, ()).ok()?;
    let mut reader = Reader::default();
    queue.roundtrip(&mut reader).ok()?;
    if !reader.keyboard {
        return None;
    }
    seat.get_keyboard(&handle, ());
    queue.roundtrip(&mut reader).ok()?;
    reader.keymap
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Reader {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Reader {
    fn event(
        reader: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            reader.keyboard = capabilities.contains(wl_seat::Capability::Keyboard);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Reader {
    fn event(
        reader: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap {
            format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
            fd,
            size,
        } = event
            && size <= LARGEST_KEYMAP
        {
            let mut text = vec![0; size as usize];
            if std::fs::File::from(fd).read_exact_at(&mut text, 0).is_ok() {
                // The size counts the closing zero.
                text.truncate(text.iter().position(|b| *b == 0).unwrap_or(text.len()));
                reader.keymap = String::from_utf8(text).ok();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "k" { minimum = 8; maximum = 20; <A> = 10; <B> = 11; <C> = 12; };
        xkb_types "t" { type "TWO_LEVEL" { modifiers = Shift; map[Shift] = Level2;
            level_name[Level1] = "Base"; level_name[Level2] = "Shift"; };
            type "FOUR_LEVEL" { modifiers = Shift+Mod5; map[Shift] = Level2;
            map[Mod5] = Level3; map[Shift+Mod5] = Level4; }; };
        xkb_compatibility "c" { };
        xkb_symbols "s" { name[Group1] = "Latin"; name[Group2] = "Cyrillic";
            key <A> { type = "TWO_LEVEL", [ a, A ], [ Cyrillic_ef, Cyrillic_EF ] };
            key <B> { type = "TWO_LEVEL", [ b, dead_acute ], [ Cyrillic_i, Cyrillic_I ] };
            key <C> { type = "FOUR_LEVEL", [ 9, parenright, bracketright, plusminus ] }; };
    };"#;

    #[test]
    fn the_layout_in_use_decides() {
        let latin = symbols(KEYMAP, "Latin").unwrap();
        assert!(latin.contains(&keysym('A')) && latin.contains(&keysym('b')));
        assert!(!latin.contains(&keysym('B')) && !latin.contains(&keysym('ф')));
        assert!(latin.contains(&keysym(']')) && !latin.contains(&keysym('±')));
        let cyrillic = symbols(KEYMAP, "Cyrillic").unwrap();
        assert!(cyrillic.contains(&keysym('ф')) && !cyrillic.contains(&keysym('a')));
        assert!(symbols(KEYMAP, "Greek").is_none());
        assert!(symbols("nonsense", "Latin").is_none());
    }

    #[test]
    fn characters_have_keysyms() {
        assert_eq!(keysym('a'), 0x61);
        assert_eq!(keysym('\n'), 0xff0d);
        assert_eq!(keysym('中'), 0x0100_4e2d);
    }
}
