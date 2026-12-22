// What the parser reports besides the screen: bells, links, titles, clipboard
// requests, the modes `vt100` does not model, and replies to device queries.

use std::collections::VecDeque;

use crate::color;
use crate::cursor::CursorStyle;
use crate::query::{self, ModeReport};

/// Links remembered; cells keep only an id into this table.
const MAX_LINKS: usize = 2048;
/// Longest link target kept.
const MAX_URI: usize = 4096;
/// Replies held for the page to take; past this it is not taking them.
const MAX_REPLIES: usize = 64 * 1024;

/// CSS cursor names an app may request. `default` is left out on purpose: it
/// means "no request", so the page's own rules still apply.
const POINTER_SHAPES: &[&str] = &[
    "pointer",
    "text",
    "vertical-text",
    "crosshair",
    "move",
    "grab",
    "grabbing",
    "help",
    "wait",
    "progress",
    "not-allowed",
    "no-drop",
    "cell",
    "context-menu",
    "alias",
    "copy",
    "none",
    "col-resize",
    "row-resize",
    "n-resize",
    "s-resize",
    "e-resize",
    "w-resize",
    "ne-resize",
    "nw-resize",
    "se-resize",
    "sw-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "zoom-in",
    "zoom-out",
    "all-scroll",
];

/// Targets of `OSC 8` links by the id stored in their cells.
#[derive(Default)]
struct Links {
    last_id: u16,
    uris: VecDeque<(u16, String)>,
}

impl Links {
    fn intern(&mut self, uri: String) -> u16 {
        if let Some((id, _)) = self.uris.iter().rev().take(32).find(|(_, u)| *u == uri) {
            return *id;
        }
        self.last_id = self.last_id.checked_add(1).unwrap_or(1);
        self.uris.push_back((self.last_id, uri));
        if self.uris.len() > MAX_LINKS {
            self.uris.pop_front();
        }
        self.last_id
    }

    fn get(&self, id: u16) -> Option<&str> {
        if id == 0 {
            return None;
        }
        let found = self.uris.iter().rev().find(|(i, _)| *i == id)?;
        Some(&found.1)
    }
}

#[derive(Default)]
pub(crate) struct TerminalCallbacks {
    /// A bell (audible or visual) has rung since the page last took it.
    pub(crate) bell_pending: bool,
    /// Base64 payload from the last `OSC 52` copy request not yet taken.
    pub(crate) clipboard: Option<String>,
    /// Working directory from the last `OSC 7` sequence, not yet taken.
    pub(crate) cwd: Option<String>,
    /// Last `OSC 133` prompt mark (`A`/`B`/`C`/`D`), not yet taken.
    pub(crate) prompt_mark: Option<u8>,
    /// Latest `OSC 0`/`OSC 2` window title, not yet taken.
    pub(crate) title: Option<String>,
    /// Pointer shape the app asked for with `OSC 22`, as a CSS cursor name.
    pub(crate) pointer_shape: Option<&'static str>,
    /// Bytes to send back to the program, not yet taken.
    pub(crate) replies: Vec<u8>,
    /// Cursor shape/blink requested via DECSCUSR.
    pub(crate) cursor_style: CursorStyle,
    /// DECSET 1004.
    pub(crate) focus_reporting: bool,
    links: Links,
}

impl TerminalCallbacks {
    /// The `OSC 8` target of a cell tagged `id`.
    pub(crate) fn link(&self, id: u16) -> Option<&str> {
        self.links.get(id)
    }

    fn reply(&mut self, bytes: &[u8]) {
        if self.replies.len() + bytes.len() <= MAX_REPLIES {
            self.replies.extend_from_slice(bytes);
        }
    }
}

fn join(params: &[&[u8]]) -> String {
    String::from_utf8_lossy(&params.join(&b';')).into_owned()
}

impl vt100::Callbacks for TerminalCallbacks {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell_pending = true;
    }

    fn visual_bell(&mut self, _: &mut vt100::Screen) {
        self.bell_pending = true;
    }

    fn reset(&mut self, _: &mut vt100::Screen) {
        color::reset_palette();
        self.cursor_style = CursorStyle::default();
        self.focus_reporting = false;
        self.pointer_shape = None;
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = Some(String::from_utf8_lossy(title).into_owned());
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, _ty: &[u8], data: &[u8]) {
        // `vt100` hands us a base64 payload; keep it encoded so the page can
        // decode it with `atob` (which knows the browser's text conventions).
        self.clipboard = Some(String::from_utf8_lossy(data).into_owned());
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, i2, c) {
            (None, _, 'c') if first == 0 => self.reply(b"\x1b[?1;2c"),
            (Some(b'>'), _, 'c') => self.reply(b"\x1b[>0;1;0c"),
            (Some(b'='), _, 'c') => self.reply(b"\x1bP!|00000000\x1b\\"),
            (None, _, 'n') if first == 5 => self.reply(b"\x1b[0n"),
            (None, _, 'n') if first == 6 => {
                let (row, col) = screen.cursor_report();
                self.reply(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            (Some(b'>'), _, 'q') => self.reply(&query::xtversion()),
            (Some(b' '), _, 'q') => {
                self.cursor_style = CursorStyle::from_decscusr(u32::from(first));
            }
            // Kitty keyboard query: flags 0, "legacy keys only".
            (Some(b'?'), None, 'u') => self.reply(b"\x1b[?0u"),
            (Some(b'?'), Some(b'$'), 'p') | (Some(b'$'), None, 'p') => {
                let modes = ModeReport::new(screen, self.focus_reporting);
                self.reply(&query::decrqm(first, i1 == Some(b'?'), &modes));
            }
            (Some(b'?'), None, 'h' | 'l') if params.iter().any(|p| *p == [1004]) => {
                self.focus_reporting = c == 'h';
            }
            _ => {}
        }
    }

    fn dcs(&mut self, _: &mut vt100::Screen, intermediates: &[u8], action: char, data: &[u8]) {
        if intermediates == b"+" && action == 'q' {
            if let Some(reply) = query::xtgettcap(data) {
                self.reply(&reply);
            }
        }
    }

    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        let Some((&kind, rest)) = params.split_first() else {
            return;
        };
        match (kind, rest) {
            (b"10" | b"11", [b"?"]) => {
                let rgb = if kind == b"10" {
                    color::default_fg()
                } else {
                    color::default_bg()
                };
                self.reply(&query::osc_color(kind, rgb));
            }
            (b"4" | b"10" | b"11" | b"104" | b"110" | b"111", _) => {
                color::apply_dynamic_color(params);
            }
            // vt100 only handles titles without a `;` in them.
            (b"0" | b"2", [_, ..]) => self.title = Some(join(rest)),
            // OSC 7 ; file://host/path ST reports the shell's working directory.
            (b"7", _) => self.cwd = Some(join(rest)),
            // OSC 133 ; A|B|C|D marks prompt/command boundaries.
            (b"133", [mark, ..]) => {
                if let Some(mark) = mark.first() {
                    self.prompt_mark = Some(*mark);
                }
            }
            // OSC 22 ; [=|>]name ST sets the pointer shape (kitty protocol).
            (b"22", _) => {
                let name = rest.first().copied().unwrap_or_default();
                let name = name
                    .strip_prefix(b"=")
                    .or_else(|| name.strip_prefix(b">"))
                    .unwrap_or(name);
                self.pointer_shape = POINTER_SHAPES
                    .iter()
                    .copied()
                    .find(|shape| shape.as_bytes() == name);
            }
            // OSC 8 ; params ; uri ST opens a link, an empty uri closes it.
            (b"8", _) => {
                let mut uri = join(rest.get(1..).unwrap_or_default());
                let mut end = uri.len().min(MAX_URI);
                while !uri.is_char_boundary(end) {
                    end -= 1;
                }
                uri.truncate(end);
                let id = if uri.is_empty() {
                    0
                } else {
                    self.links.intern(uri)
                };
                screen.set_hyperlink(id);
            }
            _ => {}
        }
    }
}
