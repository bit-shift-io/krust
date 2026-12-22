// Client text-selection helpers.
//
// Positions are `(line, col)`, where `line` is a `vt100::Screen::line` number:
// rows below the top of the view, negative in history.

pub(crate) type Pos = (i64, u16);

/// Normalize selection coordinates into text-flow order so that `start`
/// always comes before `end` (selection direction does not matter).
pub(crate) fn normalized_bounds(start: Pos, end: Pos) -> (Pos, Pos) {
    if start <= end {
        (start, end)
    } else {
        (end, start)
    }
}

/// The inclusive columns of `line` inside the line-based (text-flow) selection
/// between `start` and `end`.
///
/// This is not a box selection: the first row runs from its column to the end,
/// intermediate rows are selected in full, and the last row runs from column 0
/// to its column.
pub(crate) fn row_span(start: Pos, end: Pos, line: i64, cols: u16) -> Option<(u16, u16)> {
    let ((sr, sc), (er, ec)) = normalized_bounds(start, end);
    if line < sr || line > er {
        return None;
    }
    let last = cols.saturating_sub(1);
    let from = if line == sr { sc } else { 0 };
    let to = if line == er { ec.min(last) } else { last };
    (from <= to).then_some((from, to))
}

/// Whether a grid cell carries a glyph a selection could include.
///
/// A never-written cell and a cell holding a space are both blank, but they do
/// not look the same to `vt100`: a printed space reports contents `" "` while an
/// unwritten one reports `""`. Testing for emptiness alone would therefore put
/// the text cursor over every space in a `ls -l` listing, so the contents have
/// to be trimmed as well.
///
/// The trailing half of a wide character reports empty contents but is still
/// part of a glyph the user can see, so it counts as text too — otherwise the
/// cursor would vanish over the right half of every CJK cell.
pub(crate) fn cell_holds_text(cell: &vt100::Cell) -> bool {
    !cell.contents().trim().is_empty() || cell.is_wide_continuation()
}

/// Extract the text between two positions as a line-based (text-flow)
/// selection, including rows outside the view.
///
/// Both ends are inclusive, matching [`row_span`]. Rows are joined on newlines
/// except where the terminal wrapped the line, and trailing newlines are
/// trimmed so a selection ending on an empty row carries no stray `\n`.
pub(crate) fn extract_selection(screen: &vt100::Screen, start: Pos, end: Pos) -> String {
    let ((sr, sc), (er, ec)) = normalized_bounds(start, end);
    let mut out = String::new();
    for line in sr..=er {
        let Some(row) = screen.line(line) else {
            continue;
        };
        let mut from = if line == sr { usize::from(sc) } else { 0 };
        let to = if line == er {
            (usize::from(ec) + 1).min(row.cells.len())
        } else {
            row.cells.len()
        };
        // Starting on the right half of a wide character takes all of it.
        if row
            .cells
            .get(from)
            .is_some_and(vt100::Cell::is_wide_continuation)
        {
            from -= 1;
        }
        let mut blanks = 0;
        for cell in row.cells.get(from..to).unwrap_or_default() {
            if cell.is_wide_continuation() {
                continue;
            }
            if cell.has_contents() {
                out.extend(std::iter::repeat_n(' ', blanks));
                out.push_str(cell.contents());
                blanks = 0;
            } else {
                blanks += 1;
            }
        }
        if line != er && !row.wrapped {
            out.push('\n');
        }
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{DEFAULT_COLS, DEFAULT_ROWS, SCROLLBACK_LEN};
    use vt100::Parser;

    #[test]
    fn row_span_follows_the_text_in_either_direction() {
        let (a, b) = ((0, 3), (2, 5));
        for (start, end) in [(a, b), (b, a)] {
            assert_eq!(row_span(start, end, 0, 80), Some((3, 79)));
            assert_eq!(row_span(start, end, 1, 80), Some((0, 79)));
            assert_eq!(row_span(start, end, 2, 80), Some((0, 5)));
            assert_eq!(row_span(start, end, 3, 80), None);
            assert_eq!(row_span(start, end, -1, 80), None);
        }
        assert_eq!(row_span((2, 2), (2, 2), 2, 80), Some((2, 2)));
    }

    #[test]
    fn extract_selection_reads_cells_in_order() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"hello\r\nworld");
        let out = extract_selection(parser.screen(), (0, 0), (1, 10));
        assert!(out.contains("hello"));
        assert!(out.contains("world"));
    }

    #[test]
    fn extract_selection_copies_across_lines() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"hello\r\nworld");
        let out = extract_selection(parser.screen(), (0, 0), (1, 5));
        assert_eq!(out, "hello\nworld");
    }

    #[test]
    fn extract_selection_copies_middle_rows_in_full() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour");
        let out = extract_selection(parser.screen(), (0, 0), (3, 4));
        assert_eq!(out, "one\ntwo\nthree\nfour");
    }

    #[test]
    fn extract_selection_backwards_equals_forward() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"abcdef");
        let screen = parser.screen();
        let forward = extract_selection(screen, (0, 1), (0, 4));
        let backward = extract_selection(screen, (0, 4), (0, 1));
        assert_eq!(forward, backward);
        assert_eq!(forward, "bcde");
    }

    #[test]
    fn extract_selection_single_cell_copies_contents() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"abcdef");
        let screen = parser.screen();
        assert_eq!(extract_selection(screen, (0, 2), (0, 2)), "c");
    }

    #[test]
    fn extract_selection_trims_trailing_newline() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"hello\r\nworld\r\n");
        let out = extract_selection(parser.screen(), (0, 0), (2, 0));
        assert_eq!(out, "hello\nworld");
    }

    #[test]
    fn extract_selection_joins_wrapped_lines_without_newline() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        let mut feed = String::new();
        for _ in 0..DEFAULT_COLS {
            feed.push('a');
        }
        feed.push_str("hello");
        parser.process(feed.as_bytes());
        let out = extract_selection(parser.screen(), (0, 0), (1, 5));
        assert!(!out.contains('\n'));
        assert!(out.starts_with('a'));
        assert!(out.ends_with("hello"));
    }

    // --- Edge-of-grid selection -------------------------------------------------
    //
    // A drag to the right or bottom edge of the terminal has an end coordinate
    // on the last row/column. `contents_between` treats its end column as
    // exclusive and clamps it to the grid, so the inclusive-to-exclusive `+1`
    // below must still land on the last cell: a whole row or the entire visible
    // grid has to come out in full, not empty.

    /// Feed `text` onto the final row of a fresh `DEFAULT_ROWS`-tall screen.
    fn parser_with_text_on_last_row(text: &[u8]) -> Parser {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        let mut feed = Vec::new();
        for _ in 0..DEFAULT_ROWS - 1 {
            feed.extend_from_slice(b"\r\n");
        }
        feed.extend_from_slice(text);
        parser.process(&feed);
        parser
    }

    #[test]
    fn extract_selection_to_the_last_column_copies_the_row() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"abcdefghij");
        let last_col = DEFAULT_COLS - 1;
        assert_eq!(
            extract_selection(parser.screen(), (0, 0), (0, last_col)),
            "abcdefghij"
        );
    }

    #[test]
    fn extract_selection_of_the_whole_visible_grid_is_not_empty() {
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        parser.process(b"abcdefghij");
        let last_col = DEFAULT_COLS - 1;
        let out = extract_selection(
            parser.screen(),
            (0, 0),
            (i64::from(DEFAULT_ROWS) - 1, last_col),
        );
        assert!(out.contains("abcdefghij"), "got {out:?}");
    }

    #[test]
    fn extract_selection_on_the_last_row_copies_its_text() {
        let parser = parser_with_text_on_last_row(b"abcdefghij");
        let out = extract_selection(
            parser.screen(),
            (i64::from(DEFAULT_ROWS) - 1, 0),
            (i64::from(DEFAULT_ROWS) - 1, DEFAULT_COLS - 1),
        );
        assert_eq!(out, "abcdefghij");
    }

    #[test]
    fn extract_selection_anchored_on_the_last_cell_still_yields_it() {
        // Fill the final row edge to edge so the bottom-right cell is the last
        // written glyph, then select that one cell.
        let mut parser = Parser::new(DEFAULT_ROWS, DEFAULT_COLS, SCROLLBACK_LEN);
        let mut feed = Vec::new();
        for _ in 0..DEFAULT_ROWS - 1 {
            feed.extend_from_slice(b"\r\n");
        }
        feed.extend(std::iter::repeat_n(b'x', DEFAULT_COLS as usize));
        parser.process(&feed);
        let corner = (i64::from(DEFAULT_ROWS) - 1, DEFAULT_COLS - 1);
        assert_eq!(extract_selection(parser.screen(), corner, corner), "x");
    }

    // --- Which cells the text cursor belongs over -------------------------------

    #[test]
    fn cell_holds_text_distinguishes_glyphs_from_blanks_and_spaces() {
        let mut parser = Parser::new(2, 8, 0);
        parser.process(b"ab c");
        let screen = parser.screen();
        // Glyphs count.
        assert!(cell_holds_text(screen.cell(0, 0).unwrap()));
        // A printed space is blank to the user, even though vt100 gives it
        // contents " ".
        assert!(!cell_holds_text(screen.cell(0, 2).unwrap()));
        // A never-written cell is blank.
        assert!(!cell_holds_text(screen.cell(0, 5).unwrap()));
        // ...and so is a cell on a row nothing was ever written to.
        assert!(!cell_holds_text(screen.cell(1, 0).unwrap()));
    }

    #[test]
    fn cell_holds_text_covers_both_halves_of_a_wide_glyph() {
        let mut parser = Parser::new(2, 8, 0);
        parser.process("中".as_bytes());
        let screen = parser.screen();
        // The leading half carries the glyph.
        assert!(cell_holds_text(screen.cell(0, 0).unwrap()));
        // The trailing half reports empty contents but is still visible, so the
        // cursor must not vanish there.
        assert!(cell_holds_text(screen.cell(0, 1).unwrap()));
    }
}
