// Client graphic-glyph geometry.
//
// Block elements (U+2580..U+2593) and box-drawing (U+2500..U+257F) are painted
// as solid rectangles instead of font text. Font glyphs paint slightly smaller
// than their cell, which leaves ~1px horizontal / ~2px vertical background
// seams between adjacent block and border cells. Geometry covers the cell
// exactly, so grids and borders tile seamlessly.

/// Fractional rect + alpha for a block element, in cell units.
pub(crate) fn block_geometry(c: char) -> Option<(f64, f64, f64, f64, f64)> {
    let g = match c {
        '\u{2580}' => (0.0, 0.0, 1.0, 0.5, 1.0),  // ▀ upper half
        '\u{2584}' => (0.0, 0.5, 1.0, 1.0, 1.0),  // ▄ lower half
        '\u{2588}' => (0.0, 0.0, 1.0, 1.0, 1.0),  // █ full block
        '\u{258C}' => (0.0, 0.0, 0.5, 1.0, 1.0),  // ▌ left half
        '\u{2590}' => (0.5, 0.0, 1.0, 1.0, 1.0),  // ▐ right half
        '\u{2591}' => (0.0, 0.0, 1.0, 1.0, 0.25), // ░ light shade
        '\u{2592}' => (0.0, 0.0, 1.0, 1.0, 0.5),  // ▒ medium shade
        '\u{2593}' => (0.0, 0.0, 1.0, 1.0, 0.75), // ▓ dark shade
        _ => return None,
    };
    Some(g)
}

/// Line weights of the four arms of a box-drawing glyph: 0 none, 1 light,
/// 2 heavy, 3 double.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Arms {
    up: u8,
    down: u8,
    left: u8,
    right: u8,
}

/// Arms of `U+2500..=U+257F`, eight to a line, each `up down left right`.
/// Zero entries (the diagonals) are left to the font.
#[rustfmt::skip]
const BOX_ARMS: [u16; 128] = [
    11, 22, 1100, 2200, 11, 22, 1100, 2200,
    11, 22, 1100, 2200, 101, 102, 201, 202,
    110, 120, 210, 220, 1001, 1002, 2001, 2002,
    1010, 1020, 2010, 2020, 1101, 1102, 2101, 1201,
    2201, 2102, 1202, 2202, 1110, 1120, 2110, 1210,
    2210, 2120, 1220, 2220, 111, 121, 112, 122,
    211, 221, 212, 222, 1011, 1021, 1012, 1022,
    2011, 2021, 2012, 2022, 1111, 1121, 1112, 1122,
    2111, 1211, 2211, 2121, 2112, 1221, 1212, 2122,
    1222, 2221, 2212, 2222, 11, 22, 1100, 2200,
    33, 3300, 103, 301, 303, 130, 310, 330,
    1003, 3001, 3003, 1030, 3010, 3030, 1103, 3301,
    3303, 1130, 3310, 3330, 133, 311, 333, 1033,
    3011, 3033, 1133, 3311, 3333, 101, 110, 1010,
    1001, 0, 0, 0, 10, 1000, 1, 100,
    20, 2000, 2, 200, 12, 1200, 21, 2100,
];

pub(crate) fn box_arms(c: char) -> Option<Arms> {
    let index = u32::from(c).checked_sub(0x2500)?;
    let code = *BOX_ARMS.get(index as usize)?;
    (code != 0).then_some(Arms {
        up: (code / 1000) as u8,
        down: (code / 100 % 10) as u8,
        left: (code / 10 % 10) as u8,
        right: (code % 10) as u8,
    })
}

/// How many dashes a dashed line is broken into.
fn dashes(c: char) -> Option<u32> {
    match c {
        '\u{254c}'..='\u{254f}' => Some(2),
        '\u{2504}'..='\u{2507}' => Some(3),
        '\u{2508}'..='\u{250b}' => Some(4),
        _ => None,
    }
}

/// Maximum rects a single graphic glyph expands to: four arms of two lines.
pub(crate) const MAX_GRAPHIC_RECTS: usize = 8;

/// The `(x, y, w, h, alpha)` rects that paint one graphic glyph, backed by a
/// fixed array so building the geometry allocates nothing. Derefs to the valid
/// `[..len]` slice.
pub(crate) struct GraphicCellRects {
    rects: [(f64, f64, f64, f64, f64); MAX_GRAPHIC_RECTS],
    len: usize,
}

impl std::ops::Deref for GraphicCellRects {
    type Target = [(f64, f64, f64, f64, f64)];
    fn deref(&self) -> &Self::Target {
        &self.rects[..self.len]
    }
}

impl GraphicCellRects {
    fn new() -> Self {
        Self {
            rects: [(0.0, 0.0, 0.0, 0.0, 0.0); MAX_GRAPHIC_RECTS],
            len: 0,
        }
    }

    fn push(&mut self, rect: (f64, f64, f64, f64, f64)) {
        debug_assert!(self.len < MAX_GRAPHIC_RECTS, "graphic rect overflow");
        self.rects[self.len] = rect;
        self.len += 1;
    }
}

/// Compute the pixel rects that paint a graphic glyph (block element or
/// box-drawing) inside a cell whose top-left origin is `(ox, oy)`. `cw`/`ch`
/// are the cell size in the caller's pixel unit and `scale` multiplies the
/// CSS-derived constants (overdraw epsilon, box line widths): `1.0` for the
/// Canvas 2D path, the device pixel ratio for WebGL2. Returns `(x, y, w, h,
/// alpha)` rects, or `None` when `c` is not a graphic glyph. Both renderers
/// share this geometry so block/box cells paint identically on either path.
pub(crate) fn graphic_cell_rects(
    c: char,
    ox: f64,
    oy: f64,
    cw: f64,
    ch: f64,
    scale: f64,
) -> Option<GraphicCellRects> {
    if let Some((fx0, fy0, fx1, fy1, alpha)) = block_geometry(c) {
        let x = ox + fx0 * cw;
        let y = oy + fy0 * ch;
        let w = (fx1 - fx0) * cw;
        let h = (fy1 - fy0) * ch;
        let mut out = GraphicCellRects::new();
        out.push((x, y, w, h, alpha));
        return Some(out);
    }
    // ▣ U+25A3 (white square containing black small square) is synthesized as a
    // hollow square frame plus a centered filled square. Some monospace fonts
    // (e.g. Noto Sans Mono) render it double-width, so the font path would clip
    // it across a single cell; geometry keeps it square and centered on both
    // renderers.
    if c == '\u{25A3}' {
        let side = (cw.min(ch) * 0.8).max(1.0);
        let (x0, y0) = (ox + (cw - side) * 0.5, oy + (ch - side) * 0.5);
        let x1 = x0 + side;
        let y1 = y0 + side;
        let t = (side * 0.16).max(1.0);
        let cx = ox + cw * 0.5;
        let cy = oy + ch * 0.5;
        let inner = side * 0.34;
        let mut out = GraphicCellRects::new();
        out.push((x0, y0, side, t, 1.0));
        out.push((x0, y1 - t, side, t, 1.0));
        out.push((x0, y0, t, side, 1.0));
        out.push((x1 - t, y0, t, side, 1.0));
        out.push((cx - inner * 0.5, cy - inner * 0.5, inner, inner, 1.0));
        return Some(out);
    }
    let arms = box_arms(c)?;
    let cx = ox + cw * 0.5;
    let cy = oy + ch * 0.5;
    let mut out = GraphicCellRects::new();
    let thickness = |w: u8| box_line_width(w) * scale;

    if let Some(n) = dashes(c) {
        let t = thickness(arms.left.max(arms.up));
        let horizontal = arms.left > 0;
        let step = if horizontal { cw } else { ch } / f64::from(n);
        let gap = (step * 0.3).max(scale);
        for i in 0..n {
            let at = f64::from(i) * step + gap * 0.5;
            if horizontal {
                out.push((ox + at, cy - t * 0.5, step - gap, t, 1.0));
            } else {
                out.push((cx - t * 0.5, oy + at, t, step - gap, 1.0));
            }
        }
        return Some(out);
    }

    // Distance of each line of a double pair from the cell's centre.
    let d = 2.0 * scale;
    // (weight, horizontal, towards the far edge)
    for (w, horizontal, positive) in [
        (arms.up, false, false),
        (arms.down, false, true),
        (arms.left, true, false),
        (arms.right, true, true),
    ] {
        if w == 0 {
            continue;
        }
        let t = thickness(w);
        // The perpendicular arms before and after the line, and the arm that
        // would carry this one straight through.
        let (before, after) = if horizontal {
            (arms.up, arms.down)
        } else {
            (arms.left, arms.right)
        };
        let through = match (horizontal, positive) {
            (true, true) => arms.left,
            (true, false) => arms.right,
            (false, true) => arms.up,
            (false, false) => arms.down,
        };
        let offsets: &[f64] = if w == 3 { &[-d, d] } else { &[0.0] };
        for &off in offsets {
            // Where the line starts, measured outwards from the centre.
            let start = if before == 3 || after == 3 {
                let same = if off < 0.0 { before } else { after };
                if w != 3 && before == after && through > 0 {
                    // A single line crossing a double one runs through.
                    0.0
                } else {
                    let inner = if w == 3 { same == 3 } else { before == after };
                    (if inner { d } else { -d }) - thickness(3) * 0.5
                }
            } else {
                -thickness(before.max(after)) * 0.5
            };
            let (lo, len) = if horizontal { (ox, cw) } else { (oy, ch) };
            let centre = lo + len * 0.5;
            let (from, to) = if positive {
                (centre + start, lo + len)
            } else {
                (lo, centre - start)
            };
            out.push(if horizontal {
                (from, cy + off - t * 0.5, to - from, t, 1.0)
            } else {
                (cx + off - t * 0.5, from, t, to - from, 1.0)
            });
        }
    }
    Some(out)
}

/// Line thickness in CSS pixels for an arm weight (0 for no arm).
fn box_line_width(weight: u8) -> f64 {
    match weight {
        1 => 2.0,
        2 => 3.5,
        3 => 1.5,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::block_geometry;
    use super::graphic_cell_rects;

    /// `oy` is the pixel y of the cell's TOP edge (top-down convention, shared
    /// with the WebGL2 renderer). Return the midpoint of a rect on that axis.
    fn rect_vcenter(r: &(f64, f64, f64, f64, f64)) -> f64 {
        r.1 + r.3 * 0.5
    }

    #[test]
    fn block_geometry_paints_upward_not_mirrored() {
        let (ox, oy, cw, ch, scale) = (0.0f64, 100.0f64, 8.0f64, 18.0f64, 1.0);
        let mid = oy + ch * 0.5;
        // ▀ upper-half block: rect center must sit in the visual UPPER half.
        let up = graphic_cell_rects('\u{2580}', ox, oy, cw, ch, scale).unwrap();
        assert!(
            rect_vcenter(&up[0]) < mid,
            "▀ (upper half) painted below mid: center {} in the lower half",
            rect_vcenter(&up[0])
        );
        // ▄ lower-half block: rect center must sit in the visual LOWER half.
        let down = graphic_cell_rects('\u{2584}', ox, oy, cw, ch, scale).unwrap();
        assert!(
            rect_vcenter(&down[0]) >= mid,
            "▄ (lower half) painted above mid: center {} in the upper half",
            rect_vcenter(&down[0])
        );
        // █ full block spans the whole cell (centered on the middle).
        let full = graphic_cell_rects('\u{2588}', ox, oy, cw, ch, scale).unwrap();
        assert!((rect_vcenter(&full[0]) - mid).abs() < 1.0);
    }

    #[test]
    fn small_square_in_square_is_a_frame_plus_centered_fill() {
        let (ox, oy, cw, ch, scale) = (0.0f64, 100.0f64, 8.0f64, 18.0f64, 1.0);
        let rects = graphic_cell_rects('\u{25A3}', ox, oy, cw, ch, scale).unwrap();
        assert!(
            rects.len() >= 5,
            "▣ needs a frame (4 bars) plus an inner fill, got {}",
            rects.len()
        );
        let cx = ox + cw * 0.5;
        let cy = oy + ch * 0.5;
        // The last rect is the inner fill: centered and clearly smaller than the
        // cell (so it reads as ▣ rather than a solid block).
        let inner = rects[rects.len() - 1];
        assert!((inner.0 + inner.2 * 0.5 - cx).abs() < 0.5);
        assert!((inner.1 + inner.3 * 0.5 - cy).abs() < 0.5);
        assert!(inner.2 < cw * 0.6 && inner.3 < ch * 0.6);
        // The frame's outer extents stay within the cell (plus the seam eps).
        for r in rects.iter() {
            assert!(r.0 >= ox - 1.0 && r.1 >= oy - 1.0);
            assert!(r.0 + r.2 <= ox + cw + 1.0);
            assert!(r.1 + r.3 <= oy + ch + 1.0);
        }
    }

    /// Every glyph's rect count must fit the fixed buffer.
    #[test]
    fn graphic_rect_counts_fit_the_fixed_buffer() {
        for c in ('\u{2500}'..='\u{25a3}').filter(|&c| c != '\u{2571}') {
            let rects = graphic_cell_rects(c, 0.0, 0.0, 8.0, 18.0, 1.0);
            assert!(
                rects.is_none_or(|r| r.len() <= super::MAX_GRAPHIC_RECTS),
                "{c}"
            );
        }
    }

    /// Whether any rect of `c` in an 8x18 cell covers the point, given as
    /// fractions of the cell.
    fn ink(c: char, fx: f64, fy: f64) -> bool {
        let (x, y) = (fx * 8.0, fy * 18.0);
        graphic_cell_rects(c, 0.0, 0.0, 8.0, 18.0, 1.0)
            .unwrap_or_else(|| panic!("{c} has no geometry"))
            .iter()
            .any(|r| x >= r.0 && x <= r.0 + r.2 && y >= r.1 && y <= r.1 + r.3)
    }

    /// Which of the up, down, left and right edges the glyph reaches.
    fn arms(c: char) -> [bool; 4] {
        let any = |f: &dyn Fn(f64) -> bool| (0..=40).any(|i| f(f64::from(i) / 40.0));
        [
            any(&|x| ink(c, x, 0.01)),
            any(&|x| ink(c, x, 0.99)),
            any(&|y| ink(c, 0.01, y)),
            any(&|y| ink(c, 0.99, y)),
        ]
    }

    #[test]
    fn box_arms_reach_the_edges_their_names_say() {
        for (c, want) in [
            ('┌', "dr"),
            ('┐', "dl"),
            ('└', "ur"),
            ('┘', "ul"),
            ('├', "udr"),
            ('┤', "udl"),
            ('┬', "dlr"),
            ('┴', "ulr"),
            ('┼', "udlr"),
            ('╭', "dr"),
            ('╯', "ul"),
            ('┞', "udr"),
            ('┮', "dlr"),
            ('╃', "udlr"),
            ('╔', "dr"),
            ('╝', "ul"),
            ('╠', "udr"),
            ('╦', "dlr"),
            ('╒', "dr"),
            ('╢', "udl"),
            ('╪', "udlr"),
            ('╴', "l"),
            ('╷', "d"),
            ('╼', "lr"),
        ] {
            let got: String = "udlr"
                .chars()
                .zip(arms(c))
                .filter(|a| a.1)
                .map(|a| a.0)
                .collect();
            assert_eq!(got, want, "{c}");
        }
    }

    #[test]
    fn mixed_weights_thicken_only_their_own_arm() {
        // ┝: light vertical, heavy right arm.
        let height = |c: char, x: f64| {
            (0..180)
                .filter(|i| ink(c, x, f64::from(*i) / 180.0))
                .count()
        };
        assert!(height('┝', 0.9) > height('├', 0.9));
        let width = |c: char, y: f64| (0..80).filter(|i| ink(c, f64::from(*i) / 80.0, y)).count();
        assert_eq!(width('┝', 0.1), width('├', 0.1));
    }

    #[test]
    fn dashed_lines_have_gaps_and_keep_their_direction() {
        for (c, horizontal) in [
            ('┄', true),
            ('┅', true),
            ('┆', false),
            ('┇', false),
            ('┈', true),
            ('┊', false),
            ('╌', true),
            ('╎', false),
        ] {
            let along: Vec<bool> = (0..72)
                .map(|i| {
                    let f = (f64::from(i) + 0.5) / 72.0;
                    if horizontal {
                        ink(c, f, 0.5)
                    } else {
                        ink(c, 0.5, f)
                    }
                })
                .collect();
            assert!(along.iter().any(|&b| b) && along.iter().any(|&b| !b), "{c}");
        }
    }

    #[test]
    fn double_corners_leave_the_middle_open() {
        assert!(!ink('╬', 0.5, 0.5));
        assert!(!ink('╠', 0.5, 0.5));
        assert!(ink('╪', 0.5, 0.5), "the single line runs through");
    }

    #[test]
    fn block_elements() {
        assert_eq!(block_geometry('\u{2588}'), Some((0.0, 0.0, 1.0, 1.0, 1.0)));
        assert_eq!(block_geometry('\u{2580}').map(|g| g.3), Some(0.5));
        assert_eq!(block_geometry('\u{2592}').map(|g| g.4), Some(0.5));
        assert_eq!(block_geometry('A'), None);
        assert!(graphic_cell_rects('A', 0.0, 0.0, 8.0, 18.0, 1.0).is_none());
    }
}
