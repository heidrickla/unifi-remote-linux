//! Characters as masks the size of a cell, from the bundled DejaVu Sans Mono and, where cells have
//! to join, drawn here.

use crate::boxes;
use std::collections::HashMap;
use swash::{
    FontRef,
    scale::{Render, ScaleContext, Source},
    zeno::Format,
};

static REGULAR: &[u8] = include_bytes!("../fonts/DejaVuSansMono.ttf");
static BOLD: &[u8] = include_bytes!("../fonts/DejaVuSansMono-Bold.ttf");

/// Masks kept before starting over: a screen shows far fewer different characters.
const CACHE: usize = 4096;

/// A cell in pixels. Both are even, so that every cell has its own chroma samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellSize {
    pub width: usize,
    pub height: usize,
}

impl CellSize {
    /// A cell that gives a window of this size a readable text, and 80 columns where they fit.
    pub fn for_window(width: usize, height: usize) -> Self {
        let mut cell = match height {
            0..600 => 8,
            600..1000 => 10,
            1000..1300 => 12,
            1300..1800 => 16,
            _ => 20,
        };
        while cell > 8 && width / cell < 80 {
            cell -= 2;
        }
        // The font is 1.164 em high and 0.602 em wide.
        let height = (cell as f32 * 1.164 / 0.602).ceil() as usize;
        Self {
            width: cell,
            height: height.next_multiple_of(2),
        }
    }
}

pub struct Font {
    regular: FontRef<'static>,
    bold: FontRef<'static>,
    context: ScaleContext,
    cell: CellSize,
    masks: HashMap<(char, bool, bool), Vec<u8>>,
}

impl Font {
    pub fn new(cell: CellSize) -> Option<Self> {
        Some(Self {
            regular: FontRef::from_index(REGULAR, 0)?,
            bold: FontRef::from_index(BOLD, 0)?,
            context: ScaleContext::new(),
            cell,
            masks: HashMap::new(),
        })
    }

    /// Coverage, row by row, of a cell or, for a wide character, of two side by side.
    pub fn mask(&mut self, c: char, bold: bool, wide: bool) -> &[u8] {
        if self.masks.len() >= CACHE {
            self.masks.clear();
        }
        let key = (c, bold, wide);
        if !self.masks.contains_key(&key) {
            let mask = self.draw(c, bold, wide);
            self.masks.insert(key, mask);
        }
        &self.masks[&key]
    }

    fn draw(&mut self, c: char, bold: bool, wide: bool) -> Vec<u8> {
        let CellSize { width, height } = self.cell;
        let columns = if wide { width * 2 } else { width };
        let mut mask = vec![0; columns * height];
        if c == ' ' {
            return mask;
        }
        if !wide && let Some(drawn) = boxes::mask(c, self.cell) {
            return drawn;
        }
        let font = if bold { self.bold } else { self.regular };
        // Glyph 0 is the box that stands for a character the font lacks.
        let glyph = font.charmap().map(c);
        let em = font.metrics(&[]).units_per_em;
        let advance = font
            .glyph_metrics(&[])
            .advance_width(font.charmap().map('0'));
        let size = width as f32 * f32::from(em) / advance;
        let metrics = font.metrics(&[]).scale(size);
        let line = metrics.ascent + metrics.descent;
        let baseline = (metrics.ascent + (height as f32 - line) / 2.0).round() as i32;

        let mut scaler = self.context.builder(font).size(size).hint(true).build();
        let image = Render::new(&[Source::Outline])
            .format(Format::Alpha)
            .render(&mut scaler, glyph);
        let Some(image) = image else {
            return mask;
        };
        let (w, h) = (
            image.placement.width as usize,
            image.placement.height as usize,
        );
        let indent = if wide { width as i32 / 2 } else { 0 };
        for row in 0..h {
            let y = baseline - image.placement.top + row as i32;
            if !(0..height as i32).contains(&y) {
                continue;
            }
            for column in 0..w {
                let x = indent + image.placement.left + column as i32;
                if (0..columns as i32).contains(&x) {
                    mask[y as usize * columns + x as usize] = image.data[row * w + column];
                }
            }
        }
        mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_follow_the_window() {
        let cell = |w, h| CellSize::for_window(w, h);
        assert_eq!(
            cell(1280, 720),
            CellSize {
                width: 10,
                height: 20
            }
        );
        assert_eq!(
            cell(1920, 1080),
            CellSize {
                width: 12,
                height: 24
            }
        );
        assert_eq!(cell(3840, 2160).width, 20);
        assert_eq!(cell(700, 720).width, 8);
        for height in [100, 700, 1100, 1500, 2100] {
            let cell = cell(4000, height);
            assert!(cell.width.is_multiple_of(2) && cell.height.is_multiple_of(2));
        }
    }

    #[test]
    fn common_characters_are_in_the_font() {
        let font = FontRef::from_index(REGULAR, 0).unwrap();
        for c in "aZ09éßñøžŁЖЯαΩ●○✓✗→←↑↓⇒≤≥≠∞√…€£“”╱╲╳".chars()
        {
            assert_ne!(font.charmap().map(c), 0, "{c}");
        }
    }
}
