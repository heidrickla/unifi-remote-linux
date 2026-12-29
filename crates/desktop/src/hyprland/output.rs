//! The output mode counts pixels. xdg-output gives the exact logical size at fractional scales.

use super::State;
use crate::compositor::Signal;
use crate::monitors::{Monitor, Rect};
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_output::{self, Transform, WlOutput},
    wl_registry,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

wayland_client::delegate_noop!(State: ignore ZxdgOutputManagerV1);

pub struct Output {
    pub wl: WlOutput,
    xdg: ZxdgOutputV1,
    pub name: String,
    real: bool,
    mode: (i32, i32),
    place: Rect,
    pub transform: Transform,
}

pub fn turned(transform: Transform) -> bool {
    matches!(
        transform,
        Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270
    )
}

impl Output {
    fn monitor(&self) -> Option<Monitor> {
        let (w, h) = self.mode;
        if self.name.is_empty()
            || w <= 0
            || h <= 0
            || self.place.width <= 0
            || self.place.height <= 0
        {
            return None;
        }
        Some(Monitor {
            connector: self.name.clone(),
            primary: false,
            place: self.place,
            pixels: if turned(self.transform) {
                (h, w)
            } else {
                (w, h)
            },
        })
    }
}

impl State {
    fn invalidate(&mut self, wl: &WlOutput) {
        if self.capture.as_ref().is_some_and(|screen| screen.uses(wl)) {
            self.capture = None;
        }
    }

    pub fn monitors(&self) -> Vec<Monitor> {
        let mut found: Vec<_> = self
            .outputs
            .values()
            .filter_map(|o| Some((!o.real, o.monitor()?)))
            .collect();
        found.sort_by_key(|(headless, m)| (*headless, m.place.x, m.place.y));
        if let Some((_, m)) = found.first_mut() {
            m.primary = true;
        }
        found.into_iter().map(|(_, m)| m).collect()
    }

    pub fn add(&mut self, name: u32, version: u32) {
        if version < 4 {
            return;
        }
        let wl = self.globals.registry().bind(name, 4, &self.qh, name);
        let xdg = self.xdg.get_xdg_output(&wl, &self.qh, name);
        self.outputs.insert(
            name,
            Output {
                wl,
                xdg,
                name: String::new(),
                real: false,
                mode: (0, 0),
                place: Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                transform: Transform::Normal,
            },
        );
    }
}

// Pack the native pictures side by side. The same rectangles drive pointer mapping.
pub fn pack(monitors: &mut [Monitor]) {
    monitors.sort_by_key(|m| (m.place.x, m.place.y));
    let mut x = 0;
    for m in monitors {
        let (width, height) = m.pixels;
        m.place = Rect {
            x,
            y: 0,
            width,
            height,
        };
        x += width;
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        s: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_output" => s.add(name, version),
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(output) = s.outputs.remove(&name) {
                    s.invalidate(&output.wl);
                    output.xdg.destroy();
                    output.wl.release();
                    s.signal(Signal::MonitorsChanged);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for State {
    fn event(
        s: &mut Self,
        wl: &WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = s.outputs.get_mut(id) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => o.name = name,
            wl_output::Event::Geometry {
                make,
                model,
                physical_width,
                physical_height,
                transform: WEnum::Value(t),
                ..
            } => {
                // Aquamarine's headless outputs can have any name, but have no panel.
                o.real = physical_width > 0 && physical_height > 0
                    || !make.is_empty()
                    || !model.is_empty();
                if o.transform != t {
                    o.transform = t;
                    s.invalidate(wl);
                }
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => o.mode = (width, height),
            wl_output::Event::Done if !s.path.is_empty() => s.signal(Signal::MonitorsChanged),
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for State {
    fn event(
        s: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = s.outputs.get_mut(id) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => (o.place.x, o.place.y) = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                (o.place.width, o.place.height) = (width, height)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitors::{shot, tests::monitor};
    use source::View;

    #[test]
    fn the_gap_does_not_cost_pixels_or_move_the_pointer() {
        let mut outputs = [
            monitor("AGENT", false, (20000, 0, 1920, 1080)),
            Monitor {
                pixels: (3840, 1080),
                ..monitor("HDMI-A-1", true, (0, 0, 2560, 720))
            },
        ];
        pack(&mut outputs);
        let shot = shot(&outputs, &View::All).unwrap();
        assert_eq!(shot.area.width, 5760);
        assert_eq!(shot.aim(1.0 / 3.0, 0.5), Some((0, (1920., 540.))));
        assert_eq!(shot.aim(5.0 / 6.0, 0.5), Some((1, (960., 540.))));
    }
}
