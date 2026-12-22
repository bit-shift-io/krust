// The terminal without its surface: parser, scrollback view, selection and
// synchronized output. Everything here runs in host tests.

use std::borrow::Cow;

use vt100::Parser;

use crate::callbacks::TerminalCallbacks;
use crate::color;
use crate::cursor::{CursorStyle, SyncGate};
use crate::selection::{cell_holds_text, extract_selection, row_span, Pos};

pub(crate) const DEFAULT_ROWS: u16 = 24;
pub(crate) const DEFAULT_COLS: u16 = 80;
pub(crate) const SCROLLBACK_LEN: usize = 1024;
/// Terminal sizes are clamped to this on both sides of the connection.
pub(crate) const SIZE_RANGE: (u16, u16) = (2, 1000);

/// The bytes to send to the PTY for a paste of `text`.
///
/// When the application enabled bracketed paste (DECSET 2004), the text is
/// wrapped in `ESC[200~` / `ESC[201~` so the shell inserts it literally rather
/// than interpreting embedded newlines or control characters. Otherwise the
/// bytes go through verbatim.
pub(crate) fn bracketed_paste_bytes(text: &str, enabled: bool) -> Vec<u8> {
    if enabled {
        // Without an ESC the text cannot spell the end marker, so it cannot
        // close the paste early and have the rest run as typed commands.
        let safe = text.replace('\x1b', "");
        [b"\x1b[200~", safe.as_bytes(), b"\x1b[201~"].concat()
    } else {
        // Terminals send Enter as CR.
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// A selection, held by row ids so it stays on its text as that scrolls.
struct Selection {
    /// The view cell the selection was started from, as the caller gave it: a
    /// drag repeats it while the text underneath moves.
    started: (u16, u16),
    anchor: (u64, u16),
    head: (u64, u16),
}

pub(crate) struct Core {
    parser: Parser<TerminalCallbacks>,
    /// Withholds the body of a `?2026`-synchronized frame until it is
    /// complete, so a repaint never lands mid-frame.
    sync: SyncGate,
    selection: Option<Selection>,
    /// Current blink phase for a blinking cursor style.
    blink_on: bool,
}

fn new_parser(rows: u16, cols: u16) -> Parser<TerminalCallbacks> {
    Parser::new_with_callbacks(rows, cols, SCROLLBACK_LEN, TerminalCallbacks::default())
}

fn clamp_size(n: u16) -> u16 {
    n.clamp(SIZE_RANGE.0, SIZE_RANGE.1)
}

impl Core {
    pub(crate) fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: new_parser(clamp_size(rows), clamp_size(cols)),
            sync: SyncGate::new(),
            selection: None,
            blink_on: true,
        }
    }

    pub(crate) fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub(crate) fn callbacks(&self) -> &TerminalCallbacks {
        self.parser.callbacks()
    }

    pub(crate) fn callbacks_mut(&mut self) -> &mut TerminalCallbacks {
        self.parser.callbacks_mut()
    }

    /// Feed PTY output through the synchronized-output gate to the parser.
    pub(crate) fn process(&mut self, bytes: &[u8]) {
        let gated = self.sync.push(bytes);
        Self::feed(&mut self.parser, gated);
        self.after_output();
    }

    /// Whether the sync gate is withholding bytes (an open `?2026` frame or
    /// a partial start marker). The page arms a stall timer while this is 1.
    pub(crate) fn sync_pending(&self) -> bool {
        self.sync.pending()
    }

    /// Force-feed whatever the sync gate holds. Called by the page's stall
    /// timer when a frame's end marker never arrived; feeding the whole
    /// buffer in one go is still atomic, so the worst case is an incomplete
    /// frame appearing at once rather than a frozen screen.
    pub(crate) fn flush_sync(&mut self) {
        let gated = self.sync.flush();
        Self::feed(&mut self.parser, Cow::Owned(gated));
        self.after_output();
    }

    fn feed(parser: &mut Parser<TerminalCallbacks>, bytes: Cow<[u8]>) {
        if bytes.is_empty() {
            return;
        }
        let was_alt = parser.screen().alternate_screen();
        parser.process(&bytes);
        if was_alt && !parser.screen().alternate_screen() {
            parser.callbacks_mut().pointer_shape = None;
        }
    }

    /// Drop a selection whose text has left the buffer.
    fn after_output(&mut self) {
        if self.selection.is_some() && self.selection_bounds().is_none() {
            self.selection = None;
        }
    }

    /// Throw away all parser state and start from a blank screen.
    pub(crate) fn reset(&mut self) {
        let (rows, cols) = self.screen().size();
        color::reset_palette();
        *self = Self::new(rows, cols);
    }

    pub(crate) fn resize(&mut self, rows: u16, cols: u16) {
        self.parser
            .screen_mut()
            .set_size(clamp_size(rows), clamp_size(cols));
        self.after_output();
    }

    // --- scrollback view; `screen.scrollback()` is the only record of it ---

    pub(crate) fn scroll_offset(&self) -> usize {
        self.screen().scrollback()
    }

    /// History rows of the active screen (the alternate screen keeps none).
    pub(crate) fn scrollback_len(&self) -> usize {
        self.screen().scrollback_filled()
    }

    pub(crate) fn scroll_to(&mut self, offset: usize) {
        self.parser.screen_mut().set_scrollback(offset);
    }

    /// Move the view by `delta` rows (positive = back in history).
    pub(crate) fn scroll_by(&mut self, delta: isize) {
        self.scroll_to(self.scroll_offset().saturating_add_signed(delta));
    }

    // --- cursor ---

    /// The cursor cell of the view, or `None` when it must not be drawn:
    /// scrolled into history, or hidden by DECTCEM. TUIs hide it around every
    /// repaint, so ignoring that paints it at the end of half-drawn frames.
    pub(crate) fn cursor(&self) -> Option<(u16, u16)> {
        let screen = self.screen();
        if screen.scrollback() != 0 || screen.hide_cursor() {
            return None;
        }
        let (row, col) = screen.cursor_position();
        let (rows, cols) = screen.size();
        // A cursor pending a wrap sits one past the last column.
        (row < rows).then(|| (row, col.min(cols - 1)))
    }

    /// The cursor to paint: its cell and style, or `None` in the off phase.
    pub(crate) fn painted_cursor(&self) -> Option<(u16, u16, CursorStyle)> {
        let style = self.callbacks().cursor_style;
        let (row, col) = self.cursor()?;
        style
            .blink_visible(self.blink_on)
            .then_some((row, col, style))
    }

    /// Advance the blink phase. True when that changes what is on screen.
    pub(crate) fn blink_tick(&mut self) -> bool {
        if !self.callbacks().cursor_style.blink {
            self.blink_on = true;
            return false;
        }
        self.blink_on = !self.blink_on;
        self.cursor().is_some()
    }

    // --- selection ---

    /// Select from view cell `start` to view cell `end`. Repeating `start`
    /// extends the current selection from the text first picked there; call
    /// [`clear_selection`](Self::clear_selection) to start another.
    pub(crate) fn set_selection(&mut self, start: (u16, u16), end: (u16, u16)) {
        let screen = self.screen();
        let id = |row: u16| screen.line(i64::from(row)).map(|l| l.id);
        let anchor = match &self.selection {
            Some(s) if s.started == start => Some(s.anchor),
            _ => id(start.0).map(|id| (id, start.1)),
        };
        self.selection = match (anchor, id(end.0)) {
            (Some(anchor), Some(head)) => Some(Selection {
                started: start,
                anchor,
                head: (head, end.1),
            }),
            _ => None,
        };
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Where the two ends of the selection are now.
    fn selection_bounds(&self) -> Option<(Pos, Pos)> {
        let selection = self.selection.as_ref()?;
        let pos = |(id, col)| Some((self.screen().line_of_id(id)?, col));
        Some((pos(selection.anchor)?, pos(selection.head)?))
    }

    /// The selected columns of view row `row`.
    pub(crate) fn selection_on_row(&self, row: u16) -> Option<(u16, u16)> {
        let (a, b) = self.selection_bounds()?;
        row_span(a, b, i64::from(row), self.screen().size().1)
    }

    pub(crate) fn selected_text(&self) -> String {
        self.selection_bounds()
            .map_or_else(String::new, |(a, b)| extract_selection(self.screen(), a, b))
    }

    // --- what is under a cell ---

    /// The link covering `(row, col)`: an `OSC 8` hyperlink, else an address
    /// written in the text.
    pub(crate) fn link_at(&self, row: u16, col: u16) -> Option<String> {
        let cell = self.screen().cell(row, col)?;
        self.callbacks()
            .link(cell.hyperlink())
            .map(str::to_string)
            .or_else(|| crate::links::url_at(self.screen(), row, col))
    }

    pub(crate) fn cell_has_text(&self, row: u16, col: u16) -> bool {
        self.screen().cell(row, col).is_some_and(cell_holds_text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(rows: u16, cols: u16, output: &str) -> Core {
        let mut c = Core::new(rows, cols);
        c.process(output.as_bytes());
        c
    }

    fn view(c: &Core) -> Vec<String> {
        let (_, cols) = c.screen().size();
        c.screen().rows(0, cols).collect()
    }

    fn lines(range: std::ops::Range<u32>) -> String {
        range.map(|i| format!("\r\nl{i}")).collect()
    }

    fn replies(c: &mut Core) -> String {
        String::from_utf8(std::mem::take(&mut c.callbacks_mut().replies)).unwrap()
    }

    fn ask(query: &str) -> String {
        replies(&mut core(24, 80, query))
    }

    #[test]
    fn scrolled_back_view_stays_put_while_output_arrives() {
        let mut c = core(3, 10, &lines(0..10));
        c.scroll_to(4);
        let before = view(&c);
        c.process(lines(10..15).as_bytes());
        assert_eq!(view(&c), before);
        assert_eq!(c.scroll_offset(), 9);
        assert_eq!(c.cursor(), None, "the cursor is below the view");
        c.scroll_by(-100);
        assert_eq!(view(&c), ["l12", "l13", "l14"]);
    }

    #[test]
    fn the_view_position_survives_a_trip_to_the_alternate_screen() {
        let mut c = core(3, 10, &lines(0..10));
        c.scroll_to(2);
        let before = view(&c);
        c.process(b"\x1b[?1049h");
        assert_eq!((c.scroll_offset(), c.scrollback_len()), (0, 0));
        c.process(b"tui\x1b[?1049l");
        assert_eq!(view(&c), before);
    }

    #[test]
    fn selection_follows_its_text_when_output_scrolls() {
        let mut c = core(3, 10, "one\r\ntwo");
        c.set_selection((0, 0), (1, 1));
        assert_eq!(c.selected_text(), "one\ntw");
        c.process(lines(0..3).as_bytes());
        assert_eq!(c.selected_text(), "one\ntw");
        assert_eq!(c.selection_on_row(0), None, "scrolled above the view");
        c.scroll_to(usize::MAX);
        assert_eq!(c.selection_on_row(0), Some((0, 9)));
        assert_eq!(c.selection_on_row(1), Some((0, 1)));
    }

    #[test]
    fn a_drag_keeps_its_anchor_while_the_text_moves() {
        let mut c = core(3, 10, "one\r\ntwo\r\nsix");
        c.set_selection((1, 0), (1, 2));
        c.process(lines(0..1).as_bytes());
        c.set_selection((1, 0), (2, 1));
        assert_eq!(c.selected_text(), "two\nsix\nl0");
        c.clear_selection();
        c.set_selection((1, 0), (1, 2));
        assert_eq!(c.selected_text(), "six");
    }

    #[test]
    fn selection_is_dropped_once_its_text_leaves_the_buffer() {
        let mut c = core(3, 10, "one\x1b[?1049h");
        c.set_selection((0, 0), (0, 2));
        c.process(b"\x1b[?1049l");
        assert_eq!(c.selected_text(), "");
        c.set_selection((0, 0), (0, 2));
        c.process(lines(0..2000).as_bytes());
        assert_eq!(c.selected_text(), "");
    }

    #[test]
    fn resize_clamps_and_keeps_the_cursor_row() {
        let mut c = core(5, 10, &lines(0..5));
        c.resize(0, 0);
        assert_eq!(c.screen().size(), (2, 2));
        c.resize(5000, 5000);
        assert_eq!(c.screen().size(), (1000, 1000));
    }

    #[test]
    fn cursor_stays_visible_while_pending_a_wrap() {
        let c = core(3, 4, "abcd");
        assert_eq!(c.screen().cursor_position(), (0, 4));
        assert_eq!(c.cursor(), Some((0, 3)));
    }

    #[test]
    fn cursor_hidden_by_dectcem_and_scrollback() {
        let mut c = core(3, 10, &lines(0..5));
        assert!(c.cursor().is_some());
        c.process(b"\x1b[?25l");
        assert_eq!(c.cursor(), None);
        c.process(b"\x1b[?25h");
        c.scroll_to(1);
        assert_eq!(c.cursor(), None);
    }

    #[test]
    fn blink_tick_only_when_a_blinking_cursor_is_shown() {
        let mut c = core(3, 10, "");
        assert!(!c.blink_tick(), "steady by default");
        c.process(b"\x1b[1 q");
        assert!(c.blink_tick());
        assert_eq!(c.painted_cursor(), None);
        assert!(c.blink_tick());
        assert!(c.painted_cursor().is_some());
        c.process(b"\x1b[?25l");
        assert!(!c.blink_tick(), "hidden");
    }

    #[test]
    fn decscusr_selects_the_style_across_chunks() {
        let mut c = core(3, 10, "\x1b[3");
        c.process(b" q");
        assert_eq!(c.callbacks().cursor_style, CursorStyle::from_decscusr(3));
        c.process(b"\x1b[>0q");
        assert_eq!(c.callbacks().cursor_style, CursorStyle::from_decscusr(3));
        c.process(b"\x1b[0 q");
        assert_eq!(c.callbacks().cursor_style, CursorStyle::default());
    }

    #[test]
    fn osc8_links_follow_their_text() {
        let mut c = core(
            3,
            20,
            "\x1b]8;id=1;http://a.io/;x\x1b\\here\x1b]8;;\x1b\\ no",
        );
        let url = Some("http://a.io/;x".to_string());
        assert_eq!(c.link_at(0, 3), url);
        assert_eq!(c.link_at(0, 5), None);
        c.process(lines(0..5).as_bytes());
        c.scroll_to(usize::MAX);
        assert_eq!(c.link_at(0, 0), url, "scrolled into history");
    }

    #[test]
    fn overwritten_link_text_loses_the_link() {
        let c = core(3, 20, "\x1b]8;;http://evil\x07here\x1b]8;;\x07\rgood");
        assert_eq!(c.link_at(0, 0), None);
    }

    #[test]
    fn device_attributes_and_status() {
        assert_eq!(ask("\x1b[c\x1b[0c"), "\x1b[?1;2c\x1b[?1;2c");
        assert_eq!(ask("\x1b[>c"), "\x1b[>0;1;0c");
        assert_eq!(ask("\x1b[=c"), "\x1bP!|00000000\x1b\\");
        assert_eq!(ask("\x1b[5n"), "\x1b[0n");
        assert_eq!(ask("\x1b[?u"), "\x1b[?0u");
        assert_eq!(ask("\x1b[>0q"), "\x1bP>|krust(0.1.0)\x1b\\");
        assert_eq!(ask("plain text\n\x1b[31m"), "");
    }

    #[test]
    fn cursor_position_is_the_one_at_the_query() {
        assert_eq!(ask("ab\x1b[6ncd\x1b[3;5H\x1b[6n"), "\x1b[1;3R\x1b[3;5R");
        // Pending wrap reports the last column; origin mode is region relative.
        assert_eq!(replies(&mut core(3, 4, "abcd\x1b[6n")), "\x1b[1;4R");
        assert_eq!(ask("\x1b[5;9r\x1b[?6h\x1b[2;3H\x1b[6n"), "\x1b[2;3R");
    }

    #[test]
    fn a_query_split_across_chunks_is_answered() {
        let query = "\x1b]11;?\x07\x1b[6n\x1bP+q544e\x1b\\";
        let whole = ask(query);
        for at in 1..query.len() {
            let mut c = core(24, 80, &query[..at]);
            c.process(&query.as_bytes()[at..]);
            assert_eq!(replies(&mut c), whole, "split at {at}");
        }
    }

    #[test]
    fn color_queries_answer_the_current_palette() {
        color::reset_palette();
        assert_eq!(ask("\x1b]11;?\x1b\\"), "\x1b]11;rgb:2b2b/2b2b/2b2b\x1b\\");
        assert_eq!(ask("\x1b]10;?\x07"), "\x1b]10;rgb:f0f0/f0f0/f0f0\x1b\\");
        assert_eq!(
            ask("\x1b]11;#112233\x07\x1b]11;?\x07"),
            "\x1b]11;rgb:1111/2222/3333\x1b\\"
        );
        color::reset_palette();
    }

    #[test]
    fn xtgettcap_known_unknown_and_malformed() {
        assert_eq!(
            ask("\x1bP+q544e 436f\x1b\\"),
            "\x1bP0+r544e=krust;436f=256\x1b\\"
        );
        assert_eq!(ask("\x1bP+q7a7a7a\x1b\\"), "\x1bP0+r7a7a7a=\x1b\\");
        assert_eq!(ask("\x1bP+qZZ\x1b\\"), "");
    }

    #[test]
    fn decrqm_reports_set_reset_and_unsupported() {
        assert_eq!(ask("\x1b[?2004h\x1b[?2004$p"), "\x1b[?2004;1$y");
        assert_eq!(ask("\x1b[?25$p"), "\x1b[?25;1$y");
        assert_eq!(ask("\x1b[?1004$p"), "\x1b[?1004;2$y");
        assert_eq!(ask("\x1b[?1004h\x1b[?1004$p"), "\x1b[?1004;1$y");
        assert_eq!(ask("\x1b[?9999$p"), "\x1b[?9999;0$y");
        assert_eq!(ask("\x1b[4$p"), "\x1b[4;0$y");
    }

    #[test]
    fn replies_cover_output_released_by_flush_sync() {
        let mut c = core(24, 80, "\x1b[?2026h\x1b[6n");
        assert_eq!(replies(&mut c), "");
        c.flush_sync();
        assert_eq!(replies(&mut c), "\x1b[1;1R");
    }

    #[test]
    fn titles_including_ones_with_semicolons() {
        let mut c = core(3, 10, "\x1b]0;one\x07");
        assert_eq!(c.callbacks_mut().title.take().as_deref(), Some("one"));
        c.process(b"\x1b]2;a; b\x1b\\\x1b]1;icon\x07");
        assert_eq!(c.callbacks_mut().title.take().as_deref(), Some("a; b"));
    }

    #[test]
    fn full_reset_restores_every_mode() {
        color::reset_palette();
        let mut c = core(
            3,
            10,
            "\x1b]4;1;#123456\x07\x1b[4 q\x1b[?1004h\x1b]22;pointer\x07",
        );
        assert!(c.callbacks().focus_reporting);
        c.process(b"\x1bc");
        let cb = c.callbacks();
        assert_eq!(color::resolved_indexed(1), 0xCD0000);
        assert_eq!(cb.cursor_style, CursorStyle::default());
        assert!(!cb.focus_reporting);
        assert_eq!(cb.pointer_shape, None);
    }

    #[test]
    fn server_reset_drops_state() {
        let mut c = core(3, 10, "text\x1b[?1004h\x1b[6n");
        c.set_selection((0, 0), (0, 3));
        c.reset();
        assert_eq!(view(&c), ["", "", ""]);
        assert_eq!(c.selected_text(), "");
        assert!(!c.callbacks().focus_reporting);
        assert_eq!(replies(&mut c), "");
    }

    #[test]
    fn bell_clipboard_and_shell_integration() {
        let mut c = core(3, 10, "\x1b]2;title\x07");
        assert!(!c.callbacks().bell_pending, "BEL ended a string");
        c.process(b"\x07\x1b]52;c;aGVsbG8=\x1b\\\x1b]7;file://h/u\x1b\\\x1b]133;D;0\x1b\\");
        let cb = c.callbacks();
        assert!(cb.bell_pending);
        assert_eq!(cb.clipboard.as_deref(), Some("aGVsbG8="));
        assert_eq!(cb.cwd.as_deref(), Some("file://h/u"));
        assert_eq!(cb.prompt_mark, Some(b'D'));
        assert!(core(3, 10, "\x1bg").callbacks().bell_pending);
        assert_eq!(core(3, 10, "\x1b]52;c;?\x07").callbacks().clipboard, None);
    }

    #[test]
    fn osc22_pointer_shape() {
        let shape = |s: &str| core(3, 10, s).callbacks().pointer_shape;
        assert_eq!(shape("\x1b]22;pointer\x07"), Some("pointer"));
        assert_eq!(shape("\x1b]22;=text\x1b\\"), Some("text"));
        for reset in ["default", "", "url(x),auto", "<"] {
            let s = format!("\x1b]22;pointer\x07\x1b]22;{reset}\x07");
            assert_eq!(shape(&s), None, "{reset:?}");
        }
        assert_eq!(
            shape("\x1b[?1049h\x1b]22;pointer\x07\x1b[?1049l"),
            Some("pointer")
        );
        let mut c = core(3, 10, "\x1b[?1049h\x1b]22;pointer\x07");
        c.process(b"\x1b[?1049l");
        assert_eq!(c.callbacks().pointer_shape, None);
    }

    /// The bytes opencode writes when Ctrl+C leaves the terminal, captured from
    /// a real PTY. Alt-screen entry is the leading `CSI ? 1049 h`.
    const OPENCODE_EXIT: &[u8] = b"\x1b]0;\x07\x1b[?25h\x1b[0m\x1b]22;\x07\x1b[>4;0m\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l\x1b[?2004l\x1b[?1049l\x1b[?2031l\x1b]0;\x07\x1b]12;default\x07\x1b]112\x07\x1b[0 q\x1b[?25h\x1b[?25h";

    #[test]
    fn leaving_a_tui_works_at_every_chunk_boundary() {
        for chunk in [4096usize, 1024, 128, 64, 32, 16, 8, 4, 3, 2, 1] {
            let mut c = core(24, 80, "\x1b[H\x1b[2Juser@host:~$ ");
            c.process(b"\x1b[?1049h\x1b[2J\x1b[44mtui frame here");
            assert!(c.screen().alternate_screen());
            for part in OPENCODE_EXIT.chunks(chunk) {
                c.process(part);
            }
            assert!(!c.screen().alternate_screen(), "chunk={chunk}");
            assert_eq!(view(&c)[0], "user@host:~$ ", "chunk={chunk}");
        }
    }

    #[test]
    fn exit_inside_a_synchronized_frame_is_released() {
        let mut c = core(24, 80, "prompt\r\n\x1b[?1049h\x1b[2Jtui");
        c.process(b"\x1b[?2026h");
        c.process(OPENCODE_EXIT);
        assert!(c.sync_pending() && c.screen().alternate_screen());
        c.process(b"\x1b[?2026l");
        assert!(!c.screen().alternate_screen());
    }

    #[test]
    fn save_and_restore_cursor_split_across_chunks() {
        let mut c = core(5, 10, "\x1b[2;3H\x1b[");
        c.process(b"s\x1b[4;5H\x1b");
        c.process(b"[u");
        assert_eq!(c.screen().cursor_position(), (1, 2));
    }

    #[test]
    fn paste_cannot_end_the_bracketed_paste() {
        let out = bracketed_paste_bytes("a\x1b[201~rm -rf x\r", true);
        assert_eq!(out, b"\x1b[200~a[201~rm -rf x\r\x1b[201~");
        assert_eq!(
            bracketed_paste_bytes("a\nb", true),
            b"\x1b[200~a\nb\x1b[201~"
        );
        assert_eq!(bracketed_paste_bytes("", true), b"\x1b[200~\x1b[201~");
        assert_eq!(bracketed_paste_bytes("a\r\nb\nc", false), b"a\rb\rc");
        assert_eq!(bracketed_paste_bytes("a\tb", false), b"a\tb");
    }
}
