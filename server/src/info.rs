// What the session menu knows about a terminal.

/// One row of `GET /sessions`.
#[derive(serde::Serialize)]
pub(crate) struct SessionSummary {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) idle_secs: u64,
}

/// Whether a `Host` header names this machine. A page on another domain that
/// DNS-rebinds to 127.0.0.1 still sends its own name here.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

/// Longest title or folder name kept, in characters.
const MAX_NAME_CHARS: usize = 200;

/// The name an app or shell has given its terminal, collected from the OSC
/// sequences the mirror parser sees.
#[derive(Default)]
pub(crate) struct SessionInfo {
    title: Option<String>,
    folder: Option<String>,
    pub(crate) modes: Modes,
}

/// Modes `vt100` does not model, so its screen dumps leave them out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Modes {
    /// `CSI ? 1004 h`
    pub(crate) focus_reporting: bool,
    /// DECSCUSR `CSI Ps SP q`; 0 is the default style.
    pub(crate) cursor_style: u16,
}

impl Modes {
    /// Append the sequences that put a client into these modes.
    pub(crate) fn restore(&self, out: &mut Vec<u8>) {
        let focus = if self.focus_reporting { 'h' } else { 'l' };
        let style = self.cursor_style;
        out.extend_from_slice(format!("\x1b[?1004{focus}\x1b[{style} q").as_bytes());
    }
}

impl SessionInfo {
    /// The title if one is set, else the current folder, else `terminal`.
    pub(crate) fn name(&self) -> String {
        self.title
            .as_ref()
            .or(self.folder.as_ref())
            .cloned()
            .unwrap_or_else(|| "terminal".to_string())
    }
}

/// `None` for an empty name, so clearing a title falls back to the folder.
fn clean(bytes: &[u8]) -> Option<String> {
    let text: String = String::from_utf8_lossy(bytes)
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Last path segment of an OSC 7 `file://host/path` URL.
fn folder_name(url: &[u8]) -> Option<String> {
    let rest = url.strip_prefix(b"file://")?;
    let path = &rest[rest.iter().position(|&b| b == b'/')?..];
    match path.split(|&b| b == b'/').rfind(|part| !part.is_empty()) {
        Some(last) => clean(&percent_decode(last)),
        None => Some("/".to_string()),
    }
}

impl vt100::Callbacks for SessionInfo {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = clean(title);
    }

    fn unhandled_csi(
        &mut self,
        _: &mut vt100::Screen,
        i1: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        match (i1, c) {
            (Some(b'?'), 'h' | 'l') if params.iter().any(|p| p == &[1004]) => {
                self.modes.focus_reporting = c == 'h';
            }
            (Some(b' '), 'q') => {
                let style = params.first().and_then(|p| p.first());
                self.modes.cursor_style = style.copied().unwrap_or(0);
            }
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        match params {
            #[cfg(test)]
            [b"krust-test-panic"] => panic!("test panic in the mirror parser"),
            // vt100 splits on `;` and only reports a title of exactly one
            // part, so a title containing `;` arrives here.
            [b"0" | b"2", parts @ ..] => self.title = clean(&parts.join(&b';')),
            [b"7", parts @ ..] => {
                if let Some(folder) = folder_name(&parts.join(&b';')) {
                    self.folder = Some(folder);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name_after(bytes: &[u8]) -> String {
        let mut p = vt100::Parser::new_with_callbacks(24, 80, 0, SessionInfo::default());
        p.process(bytes);
        p.callbacks().name()
    }

    #[test]
    fn name_is_terminal_before_the_shell_says_anything() {
        assert_eq!(name_after(b""), "terminal");
    }

    #[test]
    fn name_is_the_title_set_by_osc_0_or_2() {
        assert_eq!(name_after(b"\x1b]0;vim main.rs\x07"), "vim main.rs");
        assert_eq!(name_after(b"\x1b]2;htop\x1b\\"), "htop");
    }

    #[test]
    fn a_title_containing_semicolons_is_kept_whole() {
        assert_eq!(name_after(b"\x1b]2;make; make test\x07"), "make; make test");
    }

    #[test]
    fn name_falls_back_to_the_current_folder() {
        assert_eq!(
            name_after(b"\x1b]7;file://host/home/a/My%20App/\x07"),
            "My App"
        );
        assert_eq!(name_after(b"\x1b]7;file://host/\x07"), "/");
    }

    #[test]
    fn a_title_wins_over_the_folder_until_it_is_cleared() {
        assert_eq!(name_after(b"\x1b]2;t\x07\x1b]7;file://host/tmp\x07"), "t");
        assert_eq!(name_after(b"\x1b]7;file://host/tmp\x07\x1b]2;\x07"), "tmp");
    }
}
