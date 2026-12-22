//! The terminal as an I420 picture. Only cells that look different are drawn again.

use crate::font::{CellSize, Font};
use alacritty_terminal::{
    Term,
    event::EventListener,
    grid::Dimensions,
    term::{RenderableContent, cell::Flags, color::Colors, point_to_viewport},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};
use openh264::formats::YUVSource;

const FOREGROUND: Rgb = rgb(0xd8, 0xdc, 0xe2);
const BACKGROUND: Rgb = rgb(0x12, 0x16, 0x1c);
const PALETTE: [Rgb; 16] = [
    rgb(0x24, 0x29, 0x31),
    rgb(0xe0, 0x5a, 0x5a),
    rgb(0x6c, 0xbf, 0x5f),
    rgb(0xd9, 0xa4, 0x41),
    rgb(0x5a, 0x9c, 0xe8),
    rgb(0xc0, 0x79, 0xdb),
    rgb(0x4d, 0xb9, 0xc4),
    rgb(0xc3, 0xc8, 0xd0),
    rgb(0x6b, 0x73, 0x80),
    rgb(0xff, 0x7b, 0x7b),
    rgb(0x8e, 0xe0, 0x80),
    rgb(0xf7, 0xc8, 0x67),
    rgb(0x82, 0xb8, 0xff),
    rgb(0xdb, 0x9a, 0xf5),
    rgb(0x74, 0xdb, 0xe5),
    rgb(0xff, 0xff, 0xff),
];

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// Everything that decides how one cell looks.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Look {
    c: char,
    foreground: Rgb,
    background: Rgb,
    flags: Flags,
    /// A bar or an underline drawn over the cell. A block changes the colours instead.
    cursor: Option<CursorShape>,
}

pub struct Picture {
    width: usize,
    height: usize,
    cell: CellSize,
    pub columns: usize,
    pub lines: usize,
    font: Font,
    planes: [Vec<u8>; 3],
    /// What each cell shows now; `None` before the first drawing.
    shown: Vec<Option<Look>>,
}

impl Picture {
    /// A picture for a window of this size, which it fills to the nearest even pixel.
    pub fn new(window: (u32, u32)) -> Option<Self> {
        let width = window.0.clamp(320, 3840) as usize & !1;
        let height = window.1.clamp(192, 2160) as usize & !1;
        let cell = CellSize::for_window(width, height);
        let (columns, lines) = (width / cell.width, height / cell.height);
        let (y, u, v) = to_yuv(BACKGROUND);
        Some(Self {
            width,
            height,
            cell,
            columns,
            lines,
            font: Font::new(cell)?,
            planes: [
                vec![y; width * height],
                vec![u; width * height / 4],
                vec![v; width * height / 4],
            ],
            shown: vec![None; columns * lines],
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width as u32, self.height as u32)
    }

    /// The cell under a point given as fractions of the picture, and whether it is in its right half.
    pub fn cell_at(&self, x: f64, y: f64) -> (usize, usize, bool) {
        let x = x * self.width as f64 / self.cell.width as f64;
        let y = y * self.height as f64 / self.cell.height as f64;
        let column = (x as usize).min(self.columns - 1);
        (
            column,
            (y as usize).min(self.lines - 1),
            x - column as f64 >= 0.5,
        )
    }

    /// Brings the picture up to date and says whether anything changed.
    pub fn update<T: EventListener>(&mut self, term: &Term<T>) -> bool {
        let content = term.renderable_content();
        let cursor = point_to_viewport(content.display_offset, content.cursor.point)
            .map(|point| (point.line, point.column.0, content.cursor.shape));
        let columns = self.columns.min(term.columns());
        let lines = self.lines.min(term.screen_lines());
        let RenderableContent {
            display_iter,
            selection,
            colors,
            display_offset,
            ..
        } = content;
        let mut changed = false;
        for item in display_iter {
            let Some(point) = point_to_viewport(display_offset, item.point) else {
                continue;
            };
            let (line, column) = (point.line, point.column.0);
            if line >= lines || column >= columns {
                continue;
            }
            let cell = item.cell;
            let flags = cell.flags;
            let mut foreground = colour(cell.fg, colors, flags);
            let mut background = colour(cell.bg, colors, Flags::empty());
            let selected = selection.is_some_and(|range| range.contains(item.point));
            if flags.contains(Flags::INVERSE) != selected {
                std::mem::swap(&mut foreground, &mut background);
            }
            let mut over = None;
            match cursor {
                Some((l, c, shape)) if (l, c) == (line, column) => match shape {
                    CursorShape::Hidden => {}
                    CursorShape::Block | CursorShape::HollowBlock => {
                        std::mem::swap(&mut foreground, &mut background);
                    }
                    shape => over = Some(shape),
                },
                _ => {}
            }
            // The right half of a wide character is drawn from the cell before it.
            let spacer = flags.contains(Flags::WIDE_CHAR_SPACER) && column > 0;
            let c = if spacer {
                term.grid()[item.point.line][item.point.column - 1].c
            } else if flags.contains(Flags::HIDDEN) || cell.c.is_control() {
                ' '
            } else {
                cell.c
            };
            let look = Look {
                c,
                foreground,
                background,
                flags,
                cursor: over,
            };
            let at = line * self.columns + column;
            if self.shown[at] != Some(look) {
                self.shown[at] = Some(look);
                self.draw(line, column, look);
                changed = true;
            }
        }
        changed
    }

    fn draw(&mut self, line: usize, column: usize, look: Look) {
        let CellSize { width, height } = self.cell;
        let spacer = look.flags.contains(Flags::WIDE_CHAR_SPACER);
        let wide = spacer || look.flags.contains(Flags::WIDE_CHAR);
        let mask = self
            .font
            .mask(look.c, look.flags.contains(Flags::BOLD), wide);
        let stride = if wide { width * 2 } else { width };
        let from = if spacer { width } else { 0 };
        let rule = (height / 14).max(1);
        let covered = |x: usize, y: usize| {
            let below = height - y;
            let line = (look.flags.intersects(Flags::ALL_UNDERLINES)
                && (rule + 1..=2 * rule + 1).contains(&below))
                || (look.flags.contains(Flags::STRIKEOUT) && (y * 2 / height == 1) && {
                    let middle = height.div_ceil(2);
                    (middle..middle + rule).contains(&y)
                })
                || match look.cursor {
                    Some(CursorShape::Beam) => x < 2,
                    Some(CursorShape::Underline) => below <= 2,
                    _ => false,
                };
            if line {
                255
            } else {
                mask[y * stride + from + x]
            }
        };

        let front = to_yuv(look.foreground);
        let back = to_yuv(look.background);
        let mix = |front: u8, back: u8, alpha: u32| {
            ((u32::from(front) * alpha + u32::from(back) * (255 - alpha) + 127) / 255) as u8
        };
        let [luma, blue, red] = &mut self.planes;
        let (left, top) = (column * width, line * height);
        for y in (0..height).step_by(2) {
            for x in (0..width).step_by(2) {
                let mut sum = 0;
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let alpha = u32::from(covered(x + dx, y + dy));
                    luma[(top + y + dy) * self.width + left + x + dx] = mix(front.0, back.0, alpha);
                    sum += alpha;
                }
                let at = (top + y) / 2 * (self.width / 2) + (left + x) / 2;
                blue[at] = mix(front.1, back.1, sum / 4);
                red[at] = mix(front.2, back.2, sum / 4);
            }
        }
    }
}

impl YUVSource for Picture {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }

    fn y(&self) -> &[u8] {
        &self.planes[0]
    }

    fn u(&self) -> &[u8] {
        &self.planes[1]
    }

    fn v(&self) -> &[u8] {
        &self.planes[2]
    }
}

/// BT.709, limited range, as the encoder's stream says.
fn to_yuv(colour: Rgb) -> (u8, u8, u8) {
    let [r, g, b] = [colour.r, colour.g, colour.b].map(|c| f32::from(c) / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    (
        (16.0 + 219.0 * y).round() as u8,
        (128.0 + 224.0 * (b - y) / 1.8556).round() as u8,
        (128.0 + 224.0 * (r - y) / 1.5748).round() as u8,
    )
}

fn colour(colour: Color, set: &Colors, flags: Flags) -> Rgb {
    let index = match colour {
        Color::Spec(rgb) => return dim(rgb, flags),
        Color::Indexed(index) => usize::from(index),
        Color::Named(name) => name as usize,
    };
    dim(set[index].unwrap_or_else(|| default_colour(index)), flags)
}

fn dim(colour: Rgb, flags: Flags) -> Rgb {
    if !flags.contains(Flags::DIM) {
        return colour;
    }
    let [r, g, b] = [colour.r, colour.g, colour.b].map(|c| (u16::from(c) * 2 / 3) as u8);
    rgb(r, g, b)
}

/// The colour of a palette entry that no program has changed.
pub fn default_colour(index: usize) -> Rgb {
    const BACK: usize = NamedColor::Background as usize;
    match index {
        0..=15 => PALETTE[index],
        16..=231 => {
            let level = |n: usize| if n == 0 { 0 } else { (55 + 40 * n) as u8 };
            let n = index - 16;
            rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        232..=255 => {
            let grey = (8 + 10 * (index - 232)) as u8;
            rgb(grey, grey, grey)
        }
        BACK => BACKGROUND,
        _ => FOREGROUND,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        event::VoidListener,
        term::{Config, test::TermSize},
        vte::ansi::Processor,
    };

    fn screen(picture: &Picture, text: &str) -> Term<VoidListener> {
        let size = TermSize::new(picture.columns, picture.lines);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new()
            .advance(&mut term, text.as_bytes());
        term
    }

    fn pixel(picture: &Picture, x: usize, y: usize) -> (u8, u8, u8) {
        let chroma = y / 2 * (picture.width / 2) + x / 2;
        (
            picture.planes[0][y * picture.width + x],
            picture.planes[1][chroma],
            picture.planes[2][chroma],
        )
    }

    #[test]
    fn colours_reach_the_picture() {
        let mut picture = Picture::new((640, 400)).unwrap();
        let text = "\x1b[?25l\x1b[48;2;255;0;0m  \x1b[48;5;21m  \x1b[0;7m  ";
        let term = screen(&picture, text);
        assert!(picture.update(&term));
        assert_eq!(pixel(&picture, 4, 4), to_yuv(rgb(255, 0, 0)));
        assert_eq!(pixel(&picture, 20, 4), to_yuv(rgb(0, 0, 255)));
        assert_eq!(pixel(&picture, 36, 4), to_yuv(FOREGROUND));
        assert_eq!(pixel(&picture, 100, 4), to_yuv(BACKGROUND));
        assert_eq!(to_yuv(rgb(255, 255, 255)), (235, 128, 128));
        assert_eq!(to_yuv(rgb(0, 0, 0)), (16, 128, 128));
        assert!(!picture.update(&term), "nothing changed");
    }

    #[test]
    fn a_wide_character_fills_both_halves() {
        let mut picture = Picture::new((640, 400)).unwrap();
        let term = screen(&picture, "\x1b[?25l漢 x");
        picture.update(&term);
        let back = to_yuv(BACKGROUND).0;
        let inked = |from: usize| {
            (from..from + 8).any(|x| (0..16).any(|y| pixel(&picture, x, y).0 != back))
        };
        assert!(inked(0) && inked(8));
        assert!(!inked(16) && inked(24));
    }

    #[test]
    fn a_point_finds_its_cell() {
        let picture = Picture::new((640, 400)).unwrap();
        assert_eq!((picture.columns, picture.lines), (80, 25));
        assert_eq!(picture.cell_at(0.0, 0.0), (0, 0, false));
        assert_eq!(picture.cell_at(1.0, 1.0), (79, 24, true));
        assert_eq!(picture.cell_at(12.0 / 640.0, 17.0 / 400.0), (1, 1, true));
    }

    #[test]
    fn any_window_gives_an_encodable_picture() {
        for window in [(1, 1), (333, 777), (16384, 16384), (1921, 1081)] {
            let (width, height) = Picture::new(window).unwrap().size();
            assert!(width <= 3840 && height <= 2160);
            assert!(width.is_multiple_of(2) && height.is_multiple_of(2));
        }
    }
}
