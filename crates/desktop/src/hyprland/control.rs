//! The virtual keyboard supplies its own modifier masks. Let XKB compute them
//! from the same keymap and physical positions as the user's keyboard.

use super::{Remote, State, error};
use crate::{keymap, micros, monitors::Shot};
use rustix::fs::{MemfdFlags, memfd_create};
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use wayland_client::delegate_noop;
use wayland_client::protocol::{
    wl_pointer::{Axis, AxisSource, ButtonState},
    wl_seat::WlSeat,
};
pub(super) use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1 as Keyboards;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1 as Keyboard;
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 as Pointers,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1 as Pointer,
};
use xkbcommon::xkb;

delegate_noop!(State: ignore Keyboards);
delegate_noop!(State: ignore Keyboard);
delegate_noop!(State: ignore Pointers);
delegate_noop!(State: ignore Pointer);

pub struct Controls {
    keyboard: Keyboard,
    map: File,
    map_size: u32,
    state: xkb::State,
    pointers: Vec<Pointer>,
    shot: Shot,
    active: usize,
}

fn time() -> u32 {
    (micros() / 1000) as u32
}

fn map_file(text: &str) -> Result<File, String> {
    let mut file = File::from(memfd_create("keymap", MemfdFlags::CLOEXEC).map_err(error)?);
    file.write_all(text.as_bytes()).map_err(error)?;
    file.write_all(&[0]).map_err(error)?;
    Ok(file)
}

fn mask(map: &xkb::Keymap, name: &str) -> u32 {
    1u32.checked_shl(map.mod_get_index(name))
        .unwrap_or_default()
}

#[derive(Debug, PartialEq)]
struct Modifiers {
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
}

impl Modifiers {
    fn read(state: &xkb::State) -> Self {
        Self {
            depressed: state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            latched: state.serialize_mods(xkb::STATE_MODS_LATCHED),
            locked: state.serialize_mods(xkb::STATE_MODS_LOCKED),
            group: state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        }
    }
    fn send(&self, keyboard: &Keyboard) {
        keyboard.modifiers(self.depressed, self.latched, self.locked, self.group);
    }
}

fn update(state: &mut xkb::State, code: u32, down: bool) -> Modifiers {
    state.update_key(
        xkb::Keycode::new(code + 8),
        if down {
            xkb::KeyDirection::Down
        } else {
            xkb::KeyDirection::Up
        },
    );
    Modifiers::read(state)
}

fn symbol_map(symbol: u32) -> String {
    format!(
        r#"xkb_keymap {{
        xkb_keycodes "k" {{ minimum = 8; maximum = 255; <TEXT> = 255; }};
        xkb_types "t" {{ type "ONE_LEVEL" {{ modifiers = None; level_name[Level1] = "Base"; }}; }};
        xkb_compatibility "c" {{}};
        xkb_symbols "s" {{ key <TEXT> {{ [ 0x{symbol:x} ] }}; }};
    }};"#
    )
}

impl Controls {
    pub fn new(s: &mut State, seat: &WlSeat, shot: &Shot) -> Result<Self, String> {
        let text = keymap::read(&s.instance.socket).ok_or("no Wayland keyboard map")?;
        let map = xkb::Keymap::new_from_string(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            text.clone(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or("invalid keyboard map")?;
        let mut state = xkb::State::new(&map);
        if let Some(kb) = s.instance.keyboard() {
            let group = (0..map.num_layouts())
                .find(|i| kb["active_keymap"] == map.layout_get_name(*i))
                .unwrap_or(0);
            let mut locked = 0;
            if kb["capsLock"] == true {
                locked |= mask(&map, xkb::MOD_NAME_CAPS);
            }
            if kb["numLock"] == true {
                locked |= mask(&map, xkb::MOD_NAME_NUM);
            }
            state.update_mask(0, 0, locked, 0, 0, group);
        }
        let file = map_file(&text)?;
        // The keyboard manager has no destructor. Reuse it across views.
        let keyboards = match &s.keyboards {
            Some(manager) => manager,
            None => s
                .keyboards
                .insert(s.globals.bind(&s.qh, 1..=1, ()).map_err(error)?),
        };
        let manager: Pointers = s.globals.bind(&s.qh, 2..=2, ()).map_err(error)?;
        let mut pointers = Vec::new();
        for part in &shot.parts {
            let output = s
                .outputs
                .values()
                .find(|o| o.name == part.connector)
                .ok_or("output disappeared")?;
            pointers.push(manager.create_virtual_pointer_with_output(
                Some(seat),
                Some(&output.wl),
                &s.qh,
                (),
            ));
        }
        manager.destroy();
        let keyboard = keyboards.create_virtual_keyboard(seat, &s.qh, ());
        keyboard.keymap(1, file.as_fd(), text.len() as u32 + 1);
        Modifiers::read(&state).send(&keyboard);
        Ok(Self {
            keyboard,
            map: file,
            map_size: text.len() as u32 + 1,
            state,
            pointers,
            shot: shot.clone(),
            active: 0,
        })
    }

    pub fn caps_lock(&self) -> bool {
        self.state
            .mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_LOCKED)
    }

    fn key(&mut self, code: u32, down: bool) {
        let before = Modifiers::read(&self.state);
        self.keyboard.key(time(), code, u32::from(down));
        let after = update(&mut self.state, code, down);
        if before != after {
            after.send(&self.keyboard);
        }
    }

    // A text command comes in taps. Use the normal map when possible, and
    // restore it immediately after a character that needs a different one.
    fn tap(&self, symbol: u32) -> Result<(), String> {
        let mods = Modifiers::read(&self.state);
        let key = (1..=127).find(|code| {
            self.state
                .key_get_one_sym(xkb::Keycode::new(code + 8))
                .raw()
                == symbol
        });
        let code = if let Some(code) = key {
            code
        } else {
            let text = symbol_map(symbol);
            let file = map_file(&text)?;
            self.keyboard.keymap(1, file.as_fd(), text.len() as u32 + 1);
            self.keyboard.modifiers(0, 0, 0, 0);
            247
        };
        self.keyboard.key(time(), code, 1);
        self.keyboard.key(time(), code, 0);
        if key.is_none() {
            self.keyboard.keymap(1, self.map.as_fd(), self.map_size);
            mods.send(&self.keyboard);
        }
        Ok(())
    }

    fn axis(&self, axis: Axis, distance: f64, steps: Option<i32>) {
        let pointer = &self.pointers[self.active];
        if let Some(n) = steps {
            pointer.axis_discrete(time(), axis, distance, n);
            pointer.axis_source(AxisSource::Wheel);
        } else {
            pointer.axis(time(), axis, distance);
            pointer.axis_source(AxisSource::Continuous);
        }
        pointer.frame();
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.keyboard.destroy();
        for pointer in &self.pointers {
            pointer.destroy();
        }
    }
}

impl Remote {
    fn input(&self, f: impl FnOnce(&mut Controls) + Send + 'static) {
        let _ = self.0.post(move |s| {
            if let Some(c) = &mut s.controls {
                f(c);
            }
        });
    }

    pub fn key(&self, code: u32, down: bool) {
        self.input(move |c| c.key(code, down));
    }

    pub fn caps_lock(&self) -> Option<bool> {
        self.0
            .call(|s| s.controls.as_ref().map(Controls::caps_lock))
            .ok()
            .flatten()
    }

    pub fn set_caps_lock(&self, on: bool) {
        self.input(move |c| {
            if c.caps_lock() != on {
                let mut mods = Modifiers::read(&c.state);
                mods.locked ^= mask(&c.state.get_keymap(), xkb::MOD_NAME_CAPS);
                c.state
                    .update_mask(mods.depressed, mods.latched, mods.locked, 0, 0, mods.group);
                mods.send(&c.keyboard);
            }
        });
    }

    pub fn keysym(&self, symbol: u32, down: bool) {
        // Bound the number of temporary maps queued by a long paste.
        if down && symbol != 0 {
            let _ = self.0.call(move |s| {
                if let Some(c) = &s.controls
                    && let Err(e) = c.tap(symbol)
                {
                    eprintln!("cannot type a character: {e}");
                }
            });
        }
    }

    pub fn pointer(&self, monitor: usize, (x, y): (f64, f64)) {
        self.input(move |c| {
            let Some(pointer) = c.pointers.get(monitor) else {
                return;
            };
            c.active = monitor;
            let (w, h) = c.shot.parts[monitor].pixels;
            // Keep fractions even on outputs with a fractional scale.
            pointer.motion_absolute(
                time(),
                (x * 256.) as u32,
                (y * 256.) as u32,
                w as u32 * 256,
                h as u32 * 256,
            );
            pointer.frame();
        });
    }

    pub fn button(&self, code: i32, down: bool) {
        self.input(move |c| {
            let pointer = &c.pointers[c.active];
            pointer.button(
                time(),
                code as u32,
                if down {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
            );
            pointer.frame();
        });
    }

    pub fn wheel_notches(&self, axis: u32, n: i32) {
        self.input(move |c| {
            let axis = if axis == 0 {
                Axis::VerticalScroll
            } else {
                Axis::HorizontalScroll
            };
            c.axis(axis, f64::from(n) * 10., Some(n));
        });
    }

    pub fn wheel_smooth(&self, dx: f64, dy: f64) {
        self.input(move |c| {
            if dx != 0. {
                c.axis(Axis::HorizontalScroll, dx, None);
            }
            if dy != 0. {
                c.axis(Axis::VerticalScroll, dy, None);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys;

    #[test]
    fn modifiers_follow_both_shift_keys_and_locks() {
        let map =
            xkb::Keymap::new_from_names(&xkb::Context::new(0), "", "", "us", "", None, 0).unwrap();
        let mut state = xkb::State::new(&map);
        let shift = mask(&map, xkb::MOD_NAME_SHIFT);
        assert_eq!(update(&mut state, 42, true).depressed, shift);
        update(&mut state, 54, true);
        assert_eq!(update(&mut state, 42, false).depressed, shift);
        assert_eq!(update(&mut state, 54, false).depressed, 0);
        for locked in [mask(&map, xkb::MOD_NAME_CAPS), 0] {
            update(&mut state, keys::CAPS_LOCK, true);
            assert_eq!(update(&mut state, keys::CAPS_LOCK, false).locked, locked);
        }
    }

    #[test]
    fn a_temporary_map_types_a_character_outside_the_layout() {
        let symbol = keymap::keysym('中');
        let map =
            xkb::Keymap::new_from_string(&xkb::Context::new(0), symbol_map(symbol), 1, 0).unwrap();
        assert_eq!(
            xkb::State::new(&map)
                .key_get_one_sym(xkb::Keycode::new(255))
                .raw(),
            symbol
        );
    }
}
