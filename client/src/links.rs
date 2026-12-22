//! Finding plain-text web addresses on the screen.

/// Characters that end an address: ones URLs cannot hold unencoded, and the
/// box-drawing and block characters TUIs frame their panels with.
fn ends_url(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}' | '\u{2500}'..='\u{259f}')
}

/// Drop punctuation that belongs to the sentence around an address. A closing
/// bracket stays when the address opened it (Wikipedia-style `A_(b)`).
fn trimmed_len(url: &[char]) -> usize {
    let mut len = url.len();
    while len > 0 {
        let count = |c: char| url[..len].iter().filter(|&&x| x == c).count();
        let drop = match url[len - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => false,
        };
        if !drop {
            break;
        }
        len -= 1;
    }
    len
}

/// The `http(s)://` address covering `(row, col)`, joining rows the terminal
/// wrapped.
pub(crate) fn url_at(screen: &vt100::Screen, row: u16, col: u16) -> Option<String> {
    let (rows, cols) = screen.size();
    if row >= rows || col >= cols {
        return None;
    }
    let mut first = row;
    while first > 0 && screen.row_wrapped(first - 1) {
        first -= 1;
    }
    let mut last = row;
    while last + 1 < rows && screen.row_wrapped(last) {
        last += 1;
    }

    let mut text: Vec<char> = Vec::new();
    let mut target = 0;
    for r in first..=last {
        for c in 0..cols {
            // History rows keep the width they were written at.
            let Some(cell) = screen.cell(r, c) else {
                text.push(' ');
                continue;
            };
            // The second half of a wide glyph is the same character.
            if !cell.is_wide_continuation() {
                match cell.contents().chars().next() {
                    Some(ch) => text.push(ch),
                    None => text.push(' '),
                }
            }
            if (r, c) == (row, col) {
                target = text.len().saturating_sub(1);
            }
        }
    }

    for start in 0..=target {
        let Some(scheme) = ["http://", "https://"].iter().find(|scheme| {
            scheme.chars().enumerate().all(|(i, c)| {
                text.get(start + i).is_some_and(|t| t.eq_ignore_ascii_case(&c))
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
        assert_eq!(at(&screen(60, "http://localhost:3000/?s=61ax"), 0, 0).as_deref(), Some("http://localhost:3000/?s=61ax"));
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
            assert_eq!(at(&p, row, col).as_deref(), Some("https://example.com/abc"), "{row},{col}");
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
}
