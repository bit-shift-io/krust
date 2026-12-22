// Client keyboard input mapping.
//
// Maps browser keyboard events to raw bytes written to the PTY. Follows the
// mapping table in `NOTES.md`: Ctrl+letter → control code, arrows → CSI
// sequences, F-keys → `CSI N~`, Alt+char → `ESC char`.

/// Encode the standard xterm modifier parameter (1 + shift 1 + alt 2 + ctrl 4).
///
/// Returns `None` when no application modifiers are active.
pub(crate) fn xterm_modifier_param(ctrl: bool, alt: bool, shift: bool) -> Option<u8> {
    let mut param = 1u8;
    let mut any = false;
    if shift {
        param += 1;
        any = true;
    }
    if alt {
        param += 2;
        any = true;
    }
    if ctrl {
        param += 4;
        any = true;
    }
    any.then_some(param)
}

/// Map a browser keyboard event to the raw bytes to write to the PTY.
///
/// Follows xterm: Ctrl+letter is a control code, modified navigation and
/// function keys carry a modifier parameter, `app_cursor` (DECCKM) picks the
/// `ESC O` form of unmodified arrows/Home/End, and Alt prefixes `ESC`. An
/// empty result means the key is the browser's: any Meta chord, and Ctrl with
/// the zoom keys.
pub(crate) fn map_key(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    app_cursor: bool,
) -> Vec<u8> {
    if meta || (ctrl && matches!(key, "+" | "-" | "=" | "0")) {
        return Vec::new();
    }
    let modifier = xterm_modifier_param(ctrl, alt, shift);
    let with_alt = |byte: u8| if alt { vec![0x1b, byte] } else { vec![byte] };

    // `ESC [ 1 ; m X`, or unmodified `ESC [ X` / `ESC O X`.
    let letter = |last: char, ss3: bool| match modifier {
        Some(m) => format!("\x1b[1;{m}{last}").into_bytes(),
        None => format!("\x1b{}{last}", if ss3 { 'O' } else { '[' }).into_bytes(),
    };
    let tilde = |n: u8| match modifier {
        Some(m) => format!("\x1b[{n};{m}~").into_bytes(),
        None => format!("\x1b[{n}~").into_bytes(),
    };

    match key {
        "Enter" => {
            return match modifier {
                _ if shift => vec![0x1b, 0x0d],
                Some(m) => format!("\x1b[13;{m}u").into_bytes(),
                None => vec![0x0d],
            };
        }
        "Tab" => {
            return if shift {
                b"\x1b[Z".to_vec()
            } else {
                vec![0x09]
            }
        }
        "Escape" => return vec![0x1b],
        "Backspace" => return with_alt(if ctrl { 0x08 } else { 0x7f }),
        "ArrowUp" => return letter('A', app_cursor),
        "ArrowDown" => return letter('B', app_cursor),
        "ArrowRight" => return letter('C', app_cursor),
        "ArrowLeft" => return letter('D', app_cursor),
        "Home" => return letter('H', app_cursor),
        "End" => return letter('F', app_cursor),
        "Insert" => return tilde(2),
        "Delete" => return tilde(3),
        "PageUp" => return tilde(5),
        "PageDown" => return tilde(6),
        "F1" => return letter('P', true),
        "F2" => return letter('Q', true),
        "F3" => return letter('R', true),
        "F4" => return letter('S', true),
        "F5" => return tilde(15),
        "F6" => return tilde(17),
        "F7" => return tilde(18),
        "F8" => return tilde(19),
        "F9" => return tilde(20),
        "F10" => return tilde(21),
        "F11" => return tilde(23),
        "F12" => return tilde(24),
        _ => {}
    }

    let mut chars = key.chars();
    // Named keys ("Shift", "CapsLock") have no bytes; only "Space" does.
    let c = match (chars.next(), chars.next()) {
        (Some(c), None) => c,
        _ if key == "Space" => ' ',
        _ => return Vec::new(),
    };
    if ctrl {
        let code = match c {
            'a'..='z' | 'A'..='Z' => Some(c.to_ascii_lowercase() as u8 - b'a' + 1),
            ' ' | '@' => Some(0x00),
            '[' => Some(0x1b),
            '\\' => Some(0x1c),
            ']' => Some(0x1d),
            '^' => Some(0x1e),
            '_' | '/' => Some(0x1f),
            '?' => Some(0x7f),
            _ => None,
        };
        if let Some(code) = code {
            return with_alt(code);
        }
    }
    if c.is_control() {
        return Vec::new();
    }
    let mut out = if alt { vec![0x1b] } else { Vec::new() };
    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accented_characters_encode_as_utf8() {
        assert_eq!(
            map_key("é", false, false, false, false, false),
            vec![0xc3, 0xa9]
        );
        assert_eq!(
            map_key("ü", false, false, false, false, false),
            vec![0xc3, 0xbc]
        );
        assert_eq!(
            map_key("ñ", false, false, false, false, false),
            vec![0xc3, 0xb1]
        );
        assert_eq!(
            map_key("à", false, false, false, false, false),
            vec![0xc3, 0xa0]
        );
    }

    #[test]
    fn cyrillic_characters_encode_as_utf8() {
        assert_eq!(
            map_key("а", false, false, false, false, false),
            vec![0xd0, 0xb0]
        );
        assert_eq!(
            map_key("б", false, false, false, false, false),
            vec![0xd0, 0xb1]
        );
        assert_eq!(
            map_key("ж", false, false, false, false, false),
            vec![0xd0, 0xb6]
        );
    }

    #[test]
    fn cjk_ideographs_encode_as_utf8() {
        assert_eq!(
            map_key("中", false, false, false, false, false),
            vec![0xe4, 0xb8, 0xad]
        );
        assert_eq!(
            map_key("字", false, false, false, false, false),
            vec![0xe5, 0xad, 0x97]
        );
        assert_eq!(
            map_key("元", false, false, false, false, false),
            vec![0xe5, 0x85, 0x83]
        );
    }

    #[test]
    fn emoji_encode_as_utf8() {
        // Emoji are single-character codepoints; encode to UTF-8.
        assert_eq!(
            map_key("😀", false, false, false, false, false),
            vec![0xf0, 0x9f, 0x98, 0x80]
        );
    }

    #[test]
    fn alt_accented_character_prefixed_with_esc() {
        let mut buf = [0u8; 4];
        let mut expected = Vec::with_capacity(5);
        expected.push(0x1b);
        expected.extend_from_slice('\u{e9}'.encode_utf8(&mut buf).as_bytes());
        assert_eq!(map_key("é", false, true, false, false, false), expected);
    }

    #[test]
    fn control_characters_are_dropped() {
        assert_eq!(
            map_key("\x00", false, false, false, false, false),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn tab_still_returns_control_sequence() {
        assert_eq!(
            map_key("Tab", false, false, false, false, false),
            vec![0x09]
        );
    }

    fn key(k: &str, mods: &str) -> Vec<u8> {
        let has = |c| mods.contains(c);
        map_key(k, has('c'), has('a'), has('s'), has('m'), false)
    }

    #[test]
    fn modifiers_on_navigation_and_function_keys() {
        assert_eq!(key("ArrowUp", "c"), b"\x1b[1;5A");
        assert_eq!(key("ArrowLeft", "a"), b"\x1b[1;3D");
        assert_eq!(key("Home", "s"), b"\x1b[1;2H");
        assert_eq!(key("End", "cs"), b"\x1b[1;6F");
        assert_eq!(key("PageUp", "c"), b"\x1b[5;5~");
        assert_eq!(key("Delete", "s"), b"\x1b[3;2~");
        assert_eq!(key("F1", "s"), b"\x1b[1;2P");
        assert_eq!(key("F5", "c"), b"\x1b[15;5~");
    }

    #[test]
    fn f1_to_f4_are_ss3() {
        for (k, f) in [("F1", "P"), ("F2", "Q"), ("F3", "R"), ("F4", "S")] {
            assert_eq!(key(k, ""), format!("\x1bO{f}").into_bytes());
        }
    }

    #[test]
    fn control_and_alt_specials() {
        assert_eq!(key("Backspace", "a"), b"\x1b\x7f");
        assert_eq!(key(" ", "c"), [0]);
        assert_eq!(key("/", "c"), [0x1f]);
        assert_eq!(key("c", "ca"), b"\x1b\x03");
    }

    #[test]
    fn keys_the_browser_keeps_produce_nothing() {
        for k in ["c", "v", "r", "ArrowLeft"] {
            assert!(key(k, "m").is_empty(), "meta+{k}");
        }
        for k in ["+", "-", "=", "0"] {
            assert!(key(k, "c").is_empty(), "ctrl+{k}");
        }
    }

    #[test]
    fn application_cursor_mode_changes_only_unmodified_cursor_keys() {
        assert_eq!(
            map_key("ArrowUp", false, false, false, false, true),
            b"\x1bOA"
        );
        assert_eq!(map_key("End", false, false, false, false, true), b"\x1bOF");
        assert_eq!(
            map_key("ArrowUp", true, false, false, false, true),
            b"\x1b[1;5A"
        );
        assert_eq!(
            map_key("PageUp", false, false, false, false, true),
            b"\x1b[5~"
        );
    }

    #[test]
    fn modifier_parameter_encoding() {
        for (mods, want) in [
            ((false, false, false), None),
            ((false, false, true), Some(2)),
            ((false, true, false), Some(3)),
            ((true, false, false), Some(5)),
            ((false, true, true), Some(4)),
            ((true, false, true), Some(6)),
            ((true, true, false), Some(7)),
        ] {
            assert_eq!(super::xterm_modifier_param(mods.0, mods.1, mods.2), want);
        }
    }
}
