//! Finding plain-text web addresses on the screen.

/// Characters that end an address: ones URLs cannot hold unencoded, the
/// box-drawing and block characters TUIs frame their panels with, and the
/// ideographic and full-width punctuation that ends a CJK sentence.
fn ends_url(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}'
            | '\u{2500}'..='\u{259f}'
            | '\u{3000}'..='\u{303f}'
            | '\u{ff01}'..='\u{ff0f}'
            | '\u{ff1a}'..='\u{ff20}'
            | '\u{ff3b}'..='\u{ff40}'
            | '\u{ff5b}'..='\u{ff65}')
}

/// Drop punctuation that belongs to the sentence around an address. A closing
/// bracket stays when the address opened it (Wikipedia-style `A_(b)`).
fn trimmed_len(url: &[char]) -> usize {
    let count = |c: char| url.iter().filter(|&&x| x == c).count() as isize;
    // Closing brackets with no partner, kept up to date as they are dropped.
    let mut parens = count(')') - count('(');
    let mut brackets = count(']') - count('[');
    let mut len = url.len();
    while len > 0 {
        match url[len - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => {}
            ')' if parens > 0 => parens -= 1,
            ']' if brackets > 0 => brackets -= 1,
            _ => break,
        }
        len -= 1;
    }
    len
}

/// Rows either side of the pointer that an address may span.
const MAX_ROWS: i64 = 64;

/// Whether the text of `line` really runs on into the row below. The wrap flag
/// alone can outlive the text it described, so the row must reach its last
/// column, or have left it blank for a wide character.
fn joins(screen: &vt100::Screen, line: i64) -> bool {
    let (Some(this), Some(next)) = (screen.line(line), screen.line(line + 1)) else {
        return false;
    };
    let wide_next = next.cells.first().is_some_and(vt100::Cell::is_wide);
    this.wrapped
        && this
            .cells
            .last()
            .is_some_and(|c| c.has_contents() || c.is_wide_continuation() || wide_next)
}

/// The `http(s)://` address covering `(row, col)` of the view, joining rows
/// the terminal wrapped, including ones outside the view.
pub(crate) fn url_at(screen: &vt100::Screen, row: u16, col: u16) -> Option<String> {
    let (rows, cols) = screen.size();
    if row >= rows || col >= cols {
        return None;
    }
    let (row, col) = (i64::from(row), usize::from(col));
    screen.line(row)?;
    let mut first = row;
    while row - first < MAX_ROWS && joins(screen, first - 1) {
        first -= 1;
    }
    let mut last = row;
    while last - row < MAX_ROWS && joins(screen, last) {
        last += 1;
    }

    let mut text: Vec<char> = Vec::new();
    let mut target = 0;
    for r in first..=last {
        let cells = screen.line(r)?.cells;
        // History rows keep the width they were written at. A blank before a
        // wrap is the gap a wide character left, not a space.
        let gap = r < last
            && cells
                .last()
                .is_some_and(|c| !c.has_contents() && !c.is_wide_continuation());
        let width = cells.len() - usize::from(gap);
        for c in 0..width.max(col + 1) {
            if let Some(cell) = cells.get(c).filter(|_| c < width) {
                // The second half of a wide glyph is the same character.
                if !cell.is_wide_continuation() {
                    text.push(cell.contents().chars().next().unwrap_or(' '));
                }
            }
            if r == row && c == col {
                target = text.len().saturating_sub(1);
            }
        }
    }

    for start in 0..=target {
        let Some(scheme) = ["http://", "https://"].iter().find(|scheme| {
            scheme.chars().enumerate().all(|(i, c)| {
                text.get(start + i)
                    .is_some_and(|t| t.eq_ignore_ascii_case(&c))
            })
        }) else {
            continue;
        };
        let end = text[start..]
            .iter()
            .position(|&c| ends_url(c))
            .map_or(text.len(), |n| start + n);
        let len = trimmed_len(&text[start..end]);
        if len > scheme.len() && target < start + len {
            return Some(text[start..start + len].iter().collect());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::url_at;
    use vt100::Parser;

    fn screen(cols: u16, text: &str) -> Parser {
        let mut p = Parser::new(6, cols, 0);
        p.process(text.as_bytes());
        p
    }

    fn at(p: &Parser, row: u16, col: u16) -> Option<String> {
        url_at(p.screen(), row, col)
    }

    #[test]
    fn finds_an_address_under_any_of_its_cells_only() {
        let p = screen(60, "see https://a.io/x now");
        assert_eq!(at(&p, 0, 3), None);
        assert_eq!(at(&p, 0, 4).as_deref(), Some("https://a.io/x"));
        assert_eq!(at(&p, 0, 17).as_deref(), Some("https://a.io/x"));
        assert_eq!(at(&p, 0, 18), None);
    }

    #[test]
    fn needs_a_scheme_and_something_after_it() {
        assert_eq!(at(&screen(60, "a.io/x"), 0, 1), None);
        assert_eq!(at(&screen(60, "http:// x"), 0, 1), None);
        assert_eq!(
            at(&screen(60, "http://localhost:3000/?s=61ax"), 0, 0).as_deref(),
            Some("http://localhost:3000/?s=61ax")
        );
    }

    #[test]
    fn drops_trailing_punctuation_but_keeps_balanced_brackets() {
        let p = screen(60, "(see https://a.io/x).");
        assert_eq!(at(&p, 0, 6).as_deref(), Some("https://a.io/x"));
        let p = screen(60, "https://w.org/A_(b), ok");
        assert_eq!(at(&p, 0, 0).as_deref(), Some("https://w.org/A_(b)"));
        let p = screen(60, "\"https://a.io\"│");
        assert_eq!(at(&p, 0, 2).as_deref(), Some("https://a.io"));
    }

    #[test]
    fn joins_an_address_the_terminal_wrapped() {
        let p = screen(10, "https://example.com/abc def");
        for (row, col) in [(0, 0), (1, 5), (2, 1)] {
            assert_eq!(
                at(&p, row, col).as_deref(),
                Some("https://example.com/abc"),
                "{row},{col}"
            );
        }
    }

    #[test]
    fn does_not_join_separate_lines() {
        let p = screen(20, "https://a.io/\r\nnext");
        assert_eq!(at(&p, 0, 0).as_deref(), Some("https://a.io/"));
        assert_eq!(at(&p, 1, 0), None);
    }

    #[test]
    fn reads_history_rows_narrower_than_the_screen() {
        let mut p = Parser::new(3, 20, 100);
        p.process(b"https://a.io\r\n\n\n\n");
        p.screen_mut().set_size(3, 40);
        p.screen_mut().set_scrollback(usize::MAX);
        assert_eq!(at(&p, 0, 2).as_deref(), Some("https://a.io"));
    }

    #[test]
    fn counts_columns_correctly_after_wide_characters() {
        let p = screen(40, "中中 https://a.io");
        assert_eq!(at(&p, 0, 4), None);
        assert_eq!(at(&p, 0, 5).as_deref(), Some("https://a.io"));
        assert_eq!(at(&p, 0, 16).as_deref(), Some("https://a.io"));
        assert_eq!(at(&p, 0, 17), None);
    }

    #[test]
    fn full_width_punctuation_ends_an_address() {
        for p in ['。', '，', '）', '」', '、', '！', '　'] {
            let s = screen(60, &format!("https://a.io/x{p}next"));
            assert_eq!(at(&s, 0, 0).as_deref(), Some("https://a.io/x"), "{p}");
        }
    }

    #[test]
    fn a_wide_character_wrapping_early_does_not_cut_an_address() {
        let p = screen(16, "https://a.io/ab中");
        assert_eq!(at(&p, 0, 0).as_deref(), Some("https://a.io/ab中"));
    }

    #[test]
    fn a_stale_wrap_flag_does_not_join_unrelated_text() {
        let p = screen(12, "https://a.ioXY\x1b[2;1H\x1b[Jmore");
        assert_eq!(at(&p, 0, 0).as_deref(), Some("https://a.io"));
    }

    #[test]
    fn an_address_cut_by_the_viewport_is_read_whole() {
        let mut p = Parser::new(3, 10, 100);
        p.process(b"https://example.com/abcdefgh\r\n\n");
        // The first row has scrolled away: what is left must not pass for it.
        assert_eq!(
            at(&p, 0, 0).as_deref(),
            Some("https://example.com/abcdefgh")
        );
        p.screen_mut().set_scrollback(usize::MAX);
        p.screen_mut().set_size(2, 10);
        assert_eq!(
            at(&p, 0, 0).as_deref(),
            Some("https://example.com/abcdefgh")
        );
    }
}
