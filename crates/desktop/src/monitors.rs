//! Which monitors there are, which of them are shown, and what comes after them.

use source::View;

/// A place on the desktop, in the units Mutter lays monitors out in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// The smallest one that covers both.
    fn with(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub connector: String,
    pub primary: bool,
    pub place: Rect,
    /// The pixels it shows, which are more than its place has units when it is scaled.
    pub pixels: (i32, i32),
}

/// A monitor in a picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub connector: String,
    pub place: Rect,
    pub pixels: (i32, i32),
}

/// How far into a monitor GNOME's top bar and hot corners reach at the most, in units of the desktop.
const EDGE: f64 = 100.0;

impl Part {
    /// The nearest pixel that is not close to an edge.
    pub fn clear_of_edges(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let inside = |at: f64, length: i32, pixels: i32| {
            let pixels = f64::from(pixels);
            let edge = (EDGE * pixels / f64::from(length.max(1))).min(pixels / 2.0);
            at.clamp(edge, pixels - edge)
        };
        (
            inside(x, self.place.width, self.pixels.0),
            inside(y, self.place.height, self.pixels.1),
        )
    }
}

/// What one screen cast records. A cast of another one has to replace it.
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    /// The part of the desktop in the picture.
    pub area: Rect,
    /// The monitors in it, all there are or a single one. That one's place starts at 0, 0 wherever it is:
    /// Mutter follows a monitor that moves.
    pub parts: Vec<Part>,
}

impl Shot {
    /// The monitor at a place given as fractions of the picture, and the pixel of it there. A place
    /// that no monitor covers is the nearest one on a monitor.
    pub fn aim(&self, x: f64, y: f64) -> Option<(usize, (f64, f64))> {
        let along = |start: i32, length: i32, fraction: f64| {
            f64::from(start) + f64::from(length) * fraction.clamp(0.0, 1.0)
        };
        let x = along(self.area.x, self.area.width, x);
        let y = along(self.area.y, self.area.height, y);
        let places = self.parts.iter().map(|part| part.place);
        let (index, (dx, dy)) = places
            .map(|place| (off(x, place.x, place.width), off(y, place.y, place.height)))
            .enumerate()
            .min_by(|(_, a), (_, b)| a.0.hypot(a.1).total_cmp(&b.0.hypot(b.1)))?;
        let Part { place, pixels, .. } = &self.parts[index];
        let pixel = |at: f64, start: i32, length: i32, pixels: i32| {
            (at - f64::from(start)) * f64::from(pixels) / f64::from(length.max(1))
        };
        let at = (
            pixel(x + dx, place.x, place.width, pixels.0),
            pixel(y + dy, place.y, place.height, pixels.1),
        );
        Some((index, at))
    }
}

/// How far it is from `at` to a stretch of the desktop, with a sign; zero inside it. The far edge itself
/// belongs to what comes after it.
fn off(at: f64, start: i32, length: i32) -> f64 {
    let (start, length) = (f64::from(start), f64::from(length));
    let end = start + (length - 1.0 / 256.0).max(0.0);
    at.clamp(start, end) - at
}

/// What a view means with these monitors: one that is gone is the primary, and all of one is that one.
/// `None` without any monitor.
pub fn shot(monitors: &[Monitor], view: &View) -> Option<Shot> {
    let part = |monitor: &Monitor| Part {
        connector: monitor.connector.clone(),
        place: monitor.place,
        pixels: monitor.pixels,
    };
    let mut parts: Vec<Part> = match view {
        View::All => monitors.iter().map(part).collect(),
        _ => vec![part(shown(monitors, view)?)],
    };
    if let [only] = &mut parts[..] {
        (only.place.x, only.place.y) = (0, 0);
    }
    let area = parts.iter().map(|part| part.place).reduce(Rect::with)?;
    Some(Shot { area, parts })
}

fn shown<'a>(monitors: &'a [Monitor], view: &View) -> Option<&'a Monitor> {
    let named =
        |monitor: &&Monitor| matches!(view, View::Monitor(name) if *name == monitor.connector);
    monitors
        .iter()
        .find(named)
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())
}

/// The view after this one: each monitor from left to right, then all of them, then the first again.
/// `None` when there is nothing to choose from.
pub fn next(monitors: &[Monitor], view: &View) -> Option<View> {
    if monitors.len() < 2 {
        return None;
    }
    let mut row: Vec<&Monitor> = monitors.iter().collect();
    row.sort_by_key(|monitor| (monitor.place.x, monitor.place.y));
    let after = match view {
        View::All => 0,
        _ => {
            let now = shown(monitors, view)?;
            row.iter().position(|m| m.connector == now.connector)? + 1
        }
    };
    Some(match row.get(after) {
        Some(monitor) => View::Monitor(monitor.connector.clone()),
        None => View::All,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn monitor(connector: &str, primary: bool, place: (i32, i32, i32, i32)) -> Monitor {
        let (x, y, width, height) = place;
        Monitor {
            connector: connector.into(),
            primary,
            place: Rect {
                x,
                y,
                width,
                height,
            },
            pixels: (width, height),
        }
    }

    /// The primary in the middle, listed first.
    fn three() -> [Monitor; 3] {
        [
            monitor("DP-1", true, (1280, 0, 1920, 1080)),
            monitor("HDMI-1", false, (3200, 0, 1280, 720)),
            monitor("DP-2", false, (0, 200, 1280, 720)),
        ]
    }

    fn named(name: &str) -> View {
        View::Monitor(name.into())
    }

    fn connector(monitors: &[Monitor], view: &View) -> String {
        match &shot(monitors, view).unwrap().parts[..] {
            [only] => only.connector.clone(),
            parts => panic!("{parts:?}"),
        }
    }

    #[test]
    fn the_steps_go_from_left_to_right_then_to_all_and_begin_again() {
        let monitors = three();
        let mut view = View::Primary;
        let mut seen = Vec::new();
        for _ in 0..5 {
            view = next(&monitors, &view).unwrap();
            seen.push(view.to_string());
        }
        assert_eq!(seen, ["HDMI-1", "all", "DP-2", "DP-1", "HDMI-1"]);
    }

    #[test]
    fn a_step_from_a_monitor_that_is_gone_goes_on_from_the_primary() {
        let monitors = three();
        assert_eq!(next(&monitors, &named("DP-9")), Some(named("HDMI-1")));
    }

    #[test]
    fn with_one_monitor_there_is_no_step() {
        for view in [View::Primary, named("DP-1"), View::All] {
            assert_eq!(next(&three()[..1], &view), None);
            assert_eq!(next(&[], &view), None);
        }
    }

    #[test]
    fn a_monitor_that_is_gone_is_the_primary_and_all_of_one_is_that_one() {
        let monitors = three();
        assert_eq!(connector(&monitors, &View::Primary), "DP-1");
        assert_eq!(connector(&monitors, &named("HDMI-1")), "HDMI-1");
        assert_eq!(connector(&monitors, &named("DP-9")), "DP-1");
        assert_eq!(connector(&monitors[1..2], &View::All), "HDMI-1");
        assert_eq!(connector(&monitors[1..], &View::Primary), "HDMI-1");
        assert_eq!(shot(&[], &View::All), None);
    }

    #[test]
    fn all_of_them_is_the_area_that_covers_every_one() {
        let monitors = [
            monitor("DP-1", true, (0, 0, 1920, 1080)),
            // Beyond a gap, above and to the left of the origin.
            monitor("DP-2", false, (-1400, -300, 1280, 720)),
            monitor("DP-3", false, (1920, 400, 1080, 1920)),
        ];
        let Shot { area, parts } = shot(&monitors, &View::All).unwrap();
        let covers = Rect {
            x: -1400,
            y: -300,
            width: 4400,
            height: 2620,
        };
        assert_eq!((area, parts.len()), (covers, 3));
    }

    #[test]
    fn only_a_change_to_what_is_shown_needs_a_new_cast() {
        let before = three();
        let mut after = three();
        after[0].place.x += 40;
        after[0].primary = false;
        after[1].primary = true;
        let same = |after: &[Monitor], view: &View| shot(&before, view) == shot(after, view);
        assert!(same(&after, &named("DP-1")) && same(&after, &named("DP-2")));
        assert!(!same(&after, &View::All) && !same(&after, &View::Primary));
        after[0].pixels = (3840, 2160);
        assert!(!same(&after, &named("DP-1")));
    }

    #[test]
    fn a_place_in_the_picture_is_a_pixel_of_the_monitor_there() {
        let monitors = [
            // Twice as many pixels as units, and one and a half times as many.
            Monitor {
                pixels: (3840, 2160),
                ..monitor("DP-1", true, (0, 0, 1920, 1080))
            },
            Monitor {
                pixels: (1920, 1080),
                ..monitor("DP-2", false, (-1400, -300, 1280, 720))
            },
            monitor("DP-3", false, (1920, 400, 1080, 1920)),
        ];
        let all = shot(&monitors, &View::All).unwrap();
        // The place on the desktop, then the monitor and its pixel.
        for (x, y, monitor, pixel) in [
            (0.5, 0.5, 0, (1.0, 1.0)),
            (-1400.0, -300.0, 1, (0.0, 0.0)),
            (-760.0, 60.0, 1, (960.0, 540.0)),
            (1919.5, 700.25, 0, (3839.0, 1400.5)),
            (1920.0, 700.25, 2, (0.0, 300.25)),
            (2999.5, 2319.5, 2, (1079.5, 1919.5)),
            // In the gap left of the first monitor, and below it.
            (-50.0, 500.0, 0, (0.0, 1000.0)),
            (960.0, 1200.0, 0, (1920.0, 2160.0)),
        ] {
            let at = ((x + 1400.0) / 4400.0, (y + 300.0) / 2620.0);
            let (index, seen) = all.aim(at.0, at.1).unwrap();
            let off = (seen.0 - pixel.0).abs().max((seen.1 - pixel.1).abs());
            assert!(index == monitor && off < 0.02, "{x},{y}: {index} {seen:?}");
        }
        let single = shot(&monitors, &named("DP-2")).unwrap();
        assert_eq!(single.aim(0.5, 0.25), Some((0, (960.0, 270.0))));
        for (outside, edge) in [(-3.0, 0.0), (7.0, 1920.0)] {
            let (_, (x, _)) = single.aim(outside, 0.5).unwrap();
            assert!(x <= edge && edge - x < 0.01, "{x}");
        }
    }
}
