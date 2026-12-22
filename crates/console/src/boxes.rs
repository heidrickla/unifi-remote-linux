//! Lines, blocks and dots that have to meet the ones in the next cell, which a font drawn at a
//! rounded size does not do: U+2500 to U+259F and Braille.

use crate::font::CellSize;

const NONE: u8 = 0;
const LIGHT: u8 = 1;
const HEAVY: u8 = 2;
const DOUBLE: u8 = 3;

/// U+2500 to U+257F: the weight of the arm to the left, up, right and down. The dashed ones and the
/// diagonals have their arms here too, or none.
const ARMS: [&[u8; 64]; 8] = [
    // ─ ━ │ ┃ ┄ ┅ ┆ ┇ ┈ ┉ ┊ ┋ ┌ ┍ ┎ ┏
    b"1010202001010202101020200101020210102020010102020011002100120022",
    // ┐ ┑ ┒ ┓ └ ┕ ┖ ┗ ┘ ┙ ┚ ┛ ├ ┝ ┞ ┟
    b"1001200110022002011001200210022011002100120022000111012102110112",
    // ┠ ┡ ┢ ┣ ┤ ┥ ┦ ┧ ┨ ┩ ┪ ┫ ┬ ┭ ┮ ┯
    b"0212022101220222110121011201110212022201210222021011201110212021",
    // ┰ ┱ ┲ ┳ ┴ ┵ ┶ ┷ ┸ ┹ ┺ ┻ ┼ ┽ ┾ ┿
    b"1012201210222022111021101120212012102210122022201111211111212121",
    // ╀ ╁ ╂ ╃ ╄ ╅ ╆ ╇ ╈ ╉ ╊ ╋ ╌ ╍ ╎ ╏
    b"1211111212122211122121121122222121222212122222221010202001010202",
    // ═ ║ ╒ ╓ ╔ ╕ ╖ ╗ ╘ ╙ ╚ ╛ ╜ ╝ ╞ ╟
    b"3030030300310013003330011003300301300310033031001300330001310313",
    // ╠ ╡ ╢ ╣ ╤ ╥ ╦ ╧ ╨ ╩ ╪ ╫ ╬ ╭ ╮ ╯
    b"0333310113033303303110133033313013103330313113133333001110011100",
    // ╰ ╱ ╲ ╳ ╴ ╵ ╶ ╷ ╸ ╹ ╺ ╻ ╼ ╽ ╾ ╿
    b"0110000000000000100001000010000120000200002000021020010220100201",
];

/// The mask of such a character, or `None` for any other.
pub fn mask(c: char, cell: CellSize) -> Option<Vec<u8>> {
    let mut canvas = Canvas {
        mask: vec![0; cell.width * cell.height],
        cell,
    };
    match c {
        // The font's diagonals reach their corners well enough.
        '\u{2571}'..='\u{2573}' => return None,
        '\u{256d}'..='\u{2570}' => canvas.arc(arms(c)),
        '\u{2500}'..='\u{257f}' => {
            canvas.arms(arms(c));
            if let Some((dashes, across)) = dashes(c) {
                canvas.cut(dashes, across);
            }
        }
        '\u{2580}'..='\u{259f}' => canvas.block(c),
        '\u{2800}'..='\u{28ff}' => canvas.dots(c as u32 & 0xff),
        _ => return None,
    }
    Some(canvas.mask)
}

fn arms(c: char) -> [u8; 4] {
    let at = c as usize & 0x7f;
    let row = &ARMS[at / 16][at % 16 * 4..];
    [row[0], row[1], row[2], row[3]].map(|digit| digit - b'0')
}

/// How many dashes a dashed line has, and whether it runs across.
fn dashes(c: char) -> Option<(usize, bool)> {
    match c {
        '\u{2504}' | '\u{2505}' => Some((3, true)),
        '\u{2506}' | '\u{2507}' => Some((3, false)),
        '\u{2508}' | '\u{2509}' => Some((4, true)),
        '\u{250a}' | '\u{250b}' => Some((4, false)),
        '\u{254c}' | '\u{254d}' => Some((2, true)),
        '\u{254e}' | '\u{254f}' => Some((2, false)),
        _ => None,
    }
}

struct Canvas {
    mask: Vec<u8>,
    cell: CellSize,
}

impl Canvas {
    fn fill(&mut self, across: (usize, usize), down: (usize, usize), alpha: u8) {
        for y in down.0..down.1.min(self.cell.height) {
            for x in across.0..across.1.min(self.cell.width) {
                self.mask[y * self.cell.width + x] = alpha;
            }
        }
    }

    /// The width of a light line.
    fn thin(&self) -> usize {
        (self.cell.width / 8).max(1)
    }

    /// Where a line of this width that runs through the middle of a length begins and ends.
    fn middle(length: usize, width: usize) -> (usize, usize) {
        let from = (length - width) / 2;
        (from, from + width)
    }

    fn arms(&mut self, arms: [u8; 4]) {
        let CellSize { width, height } = self.cell;
        let [left, up, right, down] = arms;
        // Each arm is drawn as if it ran to the right of a cell `long` by `wide`, then turned.
        let turns: [(u8, [u8; 3], usize, usize, Turn); 4] = [
            (left, [up, right, down], width, height, |a, b, w, _| {
                ((w - a.1, w - a.0), b)
            }),
            (right, [up, left, down], width, height, |a, b, _, _| (a, b)),
            (up, [left, down, right], height, width, |a, b, _, h| {
                (b, (h - a.1, h - a.0))
            }),
            (down, [left, up, right], height, width, |a, b, _, _| (b, a)),
        ];
        for (weight, [before, opposite, after], long, wide, turn) in turns {
            for (along, aside) in self.arm(weight, [before, opposite, after], long, wide) {
                let (across, down) = turn(along, aside, width, height);
                self.fill(across, down, 255);
            }
        }
    }

    /// The bars of one arm, as (along, aside) from the middle to the far edge. `before` and `after`
    /// are the weights of the arms at right angles to it.
    fn arm(
        &self,
        weight: u8,
        [before, opposite, after]: [u8; 3],
        long: usize,
        wide: usize,
    ) -> Vec<((usize, usize), (usize, usize))> {
        let thin = self.thin();
        // The two bars of a double line lie this far from its middle.
        let gap = thin + thin.div_ceil(2);
        let centre = Self::middle(long, thin).0;
        let side = Self::middle(wide, thin);
        let crossing = before.max(after);
        let bar = |from: usize, aside: (usize, usize)| ((from, long), aside);
        match weight {
            NONE => vec![],
            DOUBLE => {
                // A bar starts at the near bar of a double line on its own side, at the far one of a
                // double line on the other side only, and in the middle otherwise.
                let start = |own: u8, other: u8| match (own, other) {
                    (DOUBLE, _) => centre + gap,
                    (_, DOUBLE) if opposite != DOUBLE => centre.saturating_sub(gap),
                    _ => centre,
                };
                vec![
                    bar(start(before, after), (side.0 - gap, side.1 - gap)),
                    bar(start(after, before), (side.0 + gap, side.1 + gap)),
                ]
            }
            _ => {
                let width = if weight == HEAVY { 2 * thin } else { thin };
                let from = match crossing {
                    // Ends on a double line instead of running into it.
                    DOUBLE if opposite == NONE => centre + gap,
                    HEAVY => Self::middle(long, 2 * thin).0,
                    _ => Self::middle(long, width).0,
                };
                vec![bar(from, Self::middle(wide, width))]
            }
        }
    }

    /// Cuts a line into dashes, with a gap at the end of each.
    fn cut(&mut self, dashes: usize, across: bool) {
        let CellSize { width, height } = self.cell;
        let long = if across { width } else { height };
        let gap = (long / dashes / 3).max(1);
        for dash in 1..=dashes {
            let end = long * dash / dashes;
            if across {
                self.fill((end - gap, end), (0, height), 0);
            } else {
                self.fill((0, width), (end - gap, end), 0);
            }
        }
    }

    /// A rounded corner between two light arms.
    fn arc(&mut self, [left, up, ..]: [u8; 4]) {
        let CellSize { width, height } = self.cell;
        let thin = self.thin();
        let middle = |length| {
            let (from, to) = Self::middle(length, thin);
            (from + to) as f32 / 2.0
        };
        let (x0, y0) = (middle(width), middle(height));
        let radius = (width.min(height) / 2) as f32;
        let (sx, sy) = (
            if left == LIGHT { -1.0 } else { 1.0 },
            if up == LIGHT { -1.0 } else { 1.0 },
        );
        for y in 0..height {
            for x in 0..width {
                // From the corner, with both arms pointing to positive.
                let dx = (x as f32 + 0.5 - x0) * sx;
                let dy = (y as f32 + 0.5 - y0) * sy;
                let off = if dx >= radius {
                    dy.abs()
                } else if dy >= radius {
                    dx.abs()
                } else {
                    ((dx - radius).hypot(dy - radius) - radius).abs()
                };
                let cover = (thin as f32 / 2.0 + 0.5 - off).clamp(0.0, 1.0);
                self.mask[y * width + x] = (cover * 255.0).round() as u8;
            }
        }
    }

    fn block(&mut self, c: char) {
        let CellSize { width, height } = self.cell;
        let (all_across, all_down) = ((0, width), (0, height));
        let eighths = |length: usize, n: usize| (length * n + 4) / 8;
        match c as usize {
            0x2580 => self.fill(all_across, (0, height / 2), 255),
            n @ 0x2581..=0x2588 => {
                let from = height - eighths(height, n - 0x2580);
                self.fill(all_across, (from, height), 255);
            }
            n @ 0x2589..=0x258f => self.fill((0, eighths(width, 0x2590 - n)), all_down, 255),
            0x2590 => self.fill((width / 2, width), all_down, 255),
            n @ 0x2591..=0x2593 => {
                self.fill(all_across, all_down, (64 * (n - 0x2590)) as u8);
            }
            0x2594 => self.fill(all_across, (0, eighths(height, 1)), 255),
            0x2595 => self.fill((width - eighths(width, 1), width), all_down, 255),
            n => {
                // Upper left, upper right, lower left and lower right, from the lowest bit.
                const QUARTERS: [u8; 10] = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14];
                let quarters = QUARTERS[n - 0x2596];
                let halves = |length: usize| [(0, length / 2), (length / 2, length)];
                for (bit, (row, column)) in [(0, 0), (0, 1), (1, 0), (1, 1)].iter().enumerate() {
                    if quarters >> bit & 1 == 1 {
                        self.fill(halves(width)[*column], halves(height)[*row], 255);
                    }
                }
            }
        }
    }

    /// Braille: bits 0 to 2 and 6 are the left column downwards, 3 to 5 and 7 the right one.
    fn dots(&mut self, bits: u32) {
        let CellSize { width, height } = self.cell;
        let size = (width / 4).max(2);
        for (row, pair) in [[0, 3], [1, 4], [2, 5], [6, 7]].iter().enumerate() {
            for (column, bit) in pair.iter().enumerate() {
                if bits >> bit & 1 == 1 {
                    let x = (width * (2 * column + 1) / 4).saturating_sub(size / 2);
                    let y = (height * (2 * row + 1) / 8).saturating_sub(size / 2);
                    self.fill((x, x + size), (y, y + size), 255);
                }
            }
        }
    }
}

/// Lays an arm that runs to the right into the direction it has.
type Turn = fn((usize, usize), (usize, usize), usize, usize) -> ((usize, usize), (usize, usize));

#[cfg(test)]
mod tests {
    use super::*;

    const CELLS: [CellSize; 5] = [
        CellSize {
            width: 8,
            height: 16,
        },
        CellSize {
            width: 10,
            height: 20,
        },
        CellSize {
            width: 12,
            height: 24,
        },
        CellSize {
            width: 16,
            height: 32,
        },
        CellSize {
            width: 20,
            height: 40,
        },
    ];

    /// The inked pixels of each edge: left, top, right and bottom.
    fn edges(mask: &[u8], cell: CellSize) -> [Vec<usize>; 4] {
        let inked = |length: usize, at: &dyn Fn(usize) -> usize| {
            (0..length).filter(|i| mask[at(*i)] > 128).collect()
        };
        let CellSize { width, height } = cell;
        [
            inked(height, &|y| y * width),
            inked(width, &|x| x),
            inked(height, &|y| y * width + width - 1),
            inked(width, &|x| (height - 1) * width + x),
        ]
    }

    #[test]
    fn every_arm_meets_the_same_arm_of_the_next_cell() {
        for cell in CELLS {
            let line = |c| edges(&mask(c, cell).unwrap(), cell);
            // What an arm of each weight looks like at the edge it reaches.
            let across = ['─', '━', '═'].map(|c| line(c)[0].clone());
            let down = ['│', '┃', '║'].map(|c| line(c)[1].clone());
            for c in ('\u{2500}'..='\u{257f}').filter(|c| dashes(*c).is_none()) {
                if ('\u{2571}'..='\u{2573}').contains(&c) {
                    continue;
                }
                let edges = line(c);
                for (i, weight) in arms(c).into_iter().enumerate() {
                    let of = if i % 2 == 0 { &across } else { &down };
                    let expected: &[usize] = match weight {
                        NONE => &[],
                        weight => &of[usize::from(weight) - 1],
                    };
                    assert_eq!(edges[i], expected, "{c} edge {i} {cell:?}");
                }
            }
        }
    }

    #[test]
    fn every_line_is_in_one_piece() {
        let cell = CELLS[2];
        for c in ('\u{2500}'..='\u{254b}').filter(|c| dashes(*c).is_none()) {
            let mask = mask(c, cell).unwrap();
            let start = mask.iter().position(|a| *a > 0).unwrap();
            let mut seen = vec![false; mask.len()];
            let mut open = vec![start];
            while let Some(at) = open.pop() {
                if std::mem::replace(&mut seen[at], true) {
                    continue;
                }
                let (x, y) = (at % cell.width, at / cell.width);
                let near = [
                    (x > 0).then(|| at - 1),
                    (x + 1 < cell.width).then(|| at + 1),
                    (y > 0).then(|| at - cell.width),
                    (y + 1 < cell.height).then(|| at + cell.width),
                ];
                open.extend(near.into_iter().flatten().filter(|at| mask[*at] > 0));
            }
            let inked = mask.iter().filter(|a| **a > 0).count();
            assert_eq!(seen.iter().filter(|s| **s).count(), inked, "{c}");
        }
    }

    #[test]
    fn blocks_and_dots_cover_what_they_should() {
        let cell = CELLS[0];
        let inked = |c| {
            let mask = mask(c, cell).unwrap();
            mask.iter().filter(|a| **a == 255).count()
        };
        assert_eq!(inked('█'), 128);
        for half in ['▀', '▄', '▌', '▐', '▚', '▞'] {
            assert_eq!(inked(half), 64, "{half}");
        }
        assert_eq!(inked('▁'), 16);
        assert_eq!(inked('▙'), 96);
        assert_eq!(mask('▒', cell).unwrap(), vec![128; 128]);
        assert_eq!(inked('\u{2800}'), 0);
        assert_eq!(inked('⣿'), 8 * 4);
        assert_eq!(mask('a', cell), None);
    }
}
