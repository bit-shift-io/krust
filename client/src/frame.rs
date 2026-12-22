// The visible part of the terminal as both renderers draw it: the cells of
// each row with the selection and cursor on it.

use crate::color::{cell_visual, CellOverride};
use crate::core::Core;
use crate::cursor::{CursorShape, CursorStyle};

#[derive(PartialEq)]
pub(crate) struct Row {
    pub(crate) cells: Vec<vt100::Cell>,
    /// Inclusive selected columns, covering whole characters.
    pub(crate) selected: Option<(u16, u16)>,
    /// The cursor's column (the first of a wide character) and style.
    pub(crate) cursor: Option<(u16, CursorStyle)>,
}

#[derive(PartialEq)]
pub(crate) struct Frame {
    pub(crate) rows: Vec<Row>,
}

/// How one character of a row is painted, the same for both renderers.
pub(crate) struct CellStyle<'a> {
    /// Columns covered: 2 for a wide character.
    pub(crate) cols: u16,
    /// Empty when there is no glyph to draw.
    pub(crate) text: &'a str,
    pub(crate) fg: u32,
    pub(crate) bg: u32,
    /// Bold is bit 0, italic bit 1.
    pub(crate) font: u8,
    pub(crate) underline: bool,
    pub(crate) strike: bool,
    /// An underline or bar cursor, drawn in `fg` over the cell. A block cursor
    /// is already in `fg`/`bg`.
    pub(crate) cursor_strip: Option<CursorShape>,
}

impl Row {
    /// The characters of the row with the column each starts in.
    pub(crate) fn styles(
        &self,
        default_fg: u32,
        default_bg: u32,
    ) -> impl Iterator<Item = (u16, CellStyle<'_>)> {
        let mut covered = 0;
        (0u16..).zip(&self.cells).filter_map(move |(col, cell)| {
            if col < covered {
                return None;
            }
            let wide = cell.is_wide() && usize::from(col) + 1 < self.cells.len();
            let cols = if wide { 2 } else { 1 };
            covered = col + cols;
            let cursor = self.cursor.filter(|c| c.0 == col).map(|c| c.1);
            let selected = self.selected.is_some_and(|(a, b)| col >= a && col <= b);
            let over = if cursor.is_some_and(|c| c.is_block()) {
                CellOverride::Cursor
            } else if selected {
                CellOverride::Selected
            } else {
                CellOverride::Normal
            };
            let (fg, bg) = cell_visual(Some(cell), default_fg, default_bg, over);
            let text = cell.contents();
            Some((
                col,
                CellStyle {
                    cols,
                    text: if text == " " { "" } else { text },
                    fg,
                    bg,
                    font: u8::from(cell.bold()) | u8::from(cell.italic()) << 1,
                    underline: cell.underline(),
                    strike: cell.strikethrough(),
                    cursor_strip: cursor.filter(|c| !c.is_block()).map(|c| c.shape),
                },
            ))
        })
    }
}

/// The underline and strike-through rects of a character box. `px` is the size
/// of a CSS pixel in the box's unit.
pub(crate) fn decorations(
    style: &CellStyle,
    (x, y, w, h): (f64, f64, f64, f64),
    px: f64,
) -> impl Iterator<Item = (f64, f64, f64, f64)> {
    let thick = px.round().max(1.0);
    [
        style
            .underline
            .then_some((x, y + h - 2.0 * thick, w, thick)),
        style.strike.then_some((x, y + (h * 0.5).round(), w, thick)),
    ]
    .into_iter()
    .flatten()
}

/// Extend an inclusive span so it does not cut a wide character in half.
fn whole_chars(cells: &[vt100::Cell], (mut lo, mut hi): (u16, u16)) -> (u16, u16) {
    let cell = |c: u16| cells.get(usize::from(c));
    if lo > 0 && cell(lo).is_some_and(vt100::Cell::is_wide_continuation) {
        lo -= 1;
    }
    if cell(hi).is_some_and(vt100::Cell::is_wide) {
        hi += 1;
    }
    (lo, hi.min((cells.len() as u16).saturating_sub(1)))
}

impl Frame {
    pub(crate) fn capture(core: &Core) -> Self {
        let screen = core.screen();
        let (rows, cols) = screen.size();
        let cursor = core.painted_cursor();
        let rows = (0..rows)
            .map(|r| {
                // History rows keep the width they were written at.
                let mut cells = screen
                    .line(i64::from(r))
                    .map_or(&[][..], |l| l.cells)
                    .to_vec();
                cells.resize(usize::from(cols), vt100::Cell::default());
                let selected = core.selection_on_row(r).map(|s| whole_chars(&cells, s));
                let cursor = cursor
                    .filter(|c| c.0 == r)
                    .map(|(_, col, style)| (whole_chars(&cells, (col, col)).0, style));
                Row {
                    cells,
                    selected,
                    cursor,
                }
            })
            .collect();
        Self { rows }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(output: &str) -> Core {
        let mut core = Core::new(3, 10);
        core.process(output.as_bytes());
        core
    }

    fn styles(frame: &Frame) -> Vec<(u16, u16, String, u32, u32)> {
        frame.rows[0]
            .styles(1, 2)
            .map(|(c, s)| (c, s.cols, s.text.to_string(), s.fg, s.bg))
            .collect()
    }

    #[test]
    fn styles_cover_wide_characters_once() {
        let got = styles(&Frame::capture(&core("中a\x1b[2;1H")));
        assert_eq!(got.len(), 9);
        assert_eq!((got[0].0, got[0].1, got[0].2.as_str()), (0, 2, "中"));
        assert_eq!((got[1].0, got[1].2.as_str()), (2, "a"));
    }

    #[test]
    fn the_cursor_and_selection_take_the_whole_character() {
        let mut core = core("中a\x1b[1;2H");
        let frame = Frame::capture(&core);
        assert_eq!(styles(&frame)[0].3, 2, "block cursor on the wide character");
        core.process(b"\x1b[4 q");
        let frame = Frame::capture(&core);
        let (_, style) = frame.rows[0].styles(1, 2).next().unwrap();
        assert_eq!((style.fg, style.bg), (1, 2));
        assert_eq!(style.cursor_strip, Some(CursorShape::Underline));
        core.set_selection((0, 1), (0, 1));
        assert_eq!(Frame::capture(&core).rows[0].selected, Some((0, 1)));
    }

    #[test]
    fn styles_carry_text_attributes() {
        let frame = Frame::capture(&core("\x1b[1;3;4;9mx\x1b[0m \x1b[2;1H"));
        let (_, style) = frame.rows[0].styles(1, 2).next().unwrap();
        assert_eq!((style.font, style.underline, style.strike), (3, true, true));
        assert_eq!(decorations(&style, (0.0, 0.0, 8.0, 18.0), 1.0).count(), 2);
        assert_eq!(frame.rows[0].styles(1, 2).nth(1).unwrap().1.text, "");
    }

    #[test]
    fn scrolled_view_reads_narrow_history_rows() {
        let mut core = Core::new(2, 4);
        core.process(b"old\r\n\n\n");
        core.resize(2, 8);
        core.scroll_to(usize::MAX);
        let frame = Frame::capture(&core);
        assert_eq!(frame.rows[0].cells.len(), 8);
        assert_eq!(frame.rows[0].cells[0].contents(), "o");
    }
}
