// Replies to device queries. The queries themselves arrive through the parser
// callbacks (`callbacks.rs`).
//
// The DCS and `CSI ?` ones matter most in practice: bash 5.2+ and fish block
// at startup until the terminal answers `CSI ? u` and `DCS + q`, so leaving
// them unanswered makes the terminal look dead.

/// Terminal name reported for XTVERSION and the `TN` capability.
const TERM_NAME: &str = "krust";
const TERM_VERSION: &str = "0.1.0";

/// The subset of terminal modes krust can report through `DECRQM`.
#[derive(Clone, Copy, Default)]
pub(crate) struct ModeReport {
    pub(crate) application_cursor: bool,
    pub(crate) hide_cursor: bool,
    pub(crate) bracketed_paste: bool,
    pub(crate) alternate_screen: bool,
    pub(crate) focus_reporting: bool,
    pub(crate) mouse_tracking: bool,
}

impl ModeReport {
    pub(crate) fn new(screen: &vt100::Screen, focus_reporting: bool) -> Self {
        Self {
            application_cursor: screen.application_cursor(),
            hide_cursor: screen.hide_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            alternate_screen: screen.alternate_screen(),
            focus_reporting,
            mouse_tracking: screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None,
        }
    }
}

pub(crate) fn xtversion() -> Vec<u8> {
    format!("\x1bP>|{TERM_NAME}({TERM_VERSION})\x1b\\").into_bytes()
}

/// The reply to `OSC 10 ; ?` / `OSC 11 ; ?`.
pub(crate) fn osc_color(kind: &[u8], rgb: u32) -> Vec<u8> {
    let kind = String::from_utf8_lossy(kind);
    let (r, g, b) = ((rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff);
    format!("\x1b]{kind};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\").into_bytes()
}

/// Hex-encoded XTGETTCAP names we can answer with a real value. Anything else
/// still gets an (empty) reply so a blocking requester moves on.
fn xtgettcap_value(name: &str) -> &'static str {
    match name {
        "544e" => TERM_NAME,   // TN  termname
        "436f" => "256",       // Co  number of colours
        "6d78" => "1000",      // mx  maximum right keypad
        "6d79" => "1000",      // my  maximum top keypad
        "4d4d" => "\x1b",      // KM  key modifier escape
        "524742" => "8/8/8",   // RGB direct colour model
        "5463" => "rgb",       // Tc  true colour
        "6b6d" => "\x1b[>4;m", // km  modifyOtherKeys
        _ => "",
    }
}

/// Build the `DCS 0 + r name=value;... ST` reply for the hex names of a
/// `DCS + q` request. A malformed request gets no reply rather than a garbled
/// one.
pub(crate) fn xtgettcap(payload: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(payload).ok()?;
    let mut out = b"\x1bP0+r".to_vec();
    let mut names = 0;
    for hex in text.split_whitespace() {
        if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        if names > 0 {
            out.push(b';');
        }
        names += 1;
        out.extend_from_slice(hex.as_bytes());
        out.push(b'=');
        out.extend_from_slice(xtgettcap_value(hex).as_bytes());
    }
    out.extend_from_slice(b"\x1b\\");
    (names > 0).then_some(out)
}

/// Build a `DECRQM` reply: `CSI [?] Ps ; Pm $ y`, where `Pm` is 0 = not
/// recognized, 1 = set, 2 = reset. Modes krust does not model answer 0.
pub(crate) fn decrqm(ps: u16, private: bool, m: &ModeReport) -> Vec<u8> {
    let known = || match ps {
        1 => Some(m.application_cursor),
        25 => Some(!m.hide_cursor),
        1004 => Some(m.focus_reporting),
        2004 => Some(m.bracketed_paste),
        1049 => Some(m.alternate_screen),
        // Any of the mouse tracking modes; we do not distinguish them.
        1000 | 1002 | 1003 | 1005 | 1006 => Some(m.mouse_tracking),
        // Auto-wrap is always enabled and cannot be turned off here.
        7 => Some(true),
        _ => None,
    };
    let set = if private { known() } else { None };
    let pm = set.map_or(0, |set| if set { 1 } else { 2 });
    let q = if private { "?" } else { "" };
    format!("\x1b[{q}{ps};{pm}$y").into_bytes()
}
