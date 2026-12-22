//! Behaviour krust patches into the vendored `vt100` (see `vendor/vt100/KRUST.md`).

use vt100::Parser;

fn text(p: &Parser) -> Vec<String> {
    let (_, cols) = p.screen().size();
    p.screen().rows(0, cols).collect()
}

fn run(rows: u16, cols: u16, bytes: &str) -> Parser {
    let mut p = Parser::new(rows, cols, 100);
    p.process(bytes.as_bytes());
    p
}

#[test]
fn resize_that_splits_a_wide_character_does_not_panic() {
    let mut p = run(3, 6, "abcd中");
    p.screen_mut().set_size(3, 5);
    // Every operation that walks the half that is left used to index past it.
    p.process("\x1b[1;5Hx\x1b[1;5H中\x1b[1;5H\x1b[K\x1b[1;4H\x1b[P\x1b[@".as_bytes());
    assert!(!p.screen().cell(0, 4).unwrap().is_wide());
}

#[test]
fn tiny_sizes_do_not_panic() {
    for (rows, cols) in [(0, 0), (1, 1), (1, 2), (2, 1), (0, 80), (24, 0)] {
        let mut p = Parser::new(rows, cols, 10);
        p.process("ab中\r\n\x1b[2;5r\x1b[9;9Hx\x1b[1J\x1b[L\x1b[M\x1b[5b\x1b[Z\x1b[I".as_bytes());
        p.screen_mut().set_size(rows, cols);
        p.screen_mut().set_size(5, 5);
        p.screen_mut().set_size(rows, cols);
        p.process("中中".as_bytes());
    }
}

#[test]
fn shrinking_keeps_the_cursor_row_and_pushes_the_top_into_scrollback() {
    let mut p = run(5, 10, "1\r\n2\r\n3\r\n4\r\n5");
    p.screen_mut().set_size(3, 10);
    assert_eq!(text(&p), ["3", "4", "5"]);
    assert_eq!(p.screen().cursor_position(), (2, 1));
    p.screen_mut().set_scrollback(usize::MAX);
    assert_eq!(p.screen().scrollback(), 2);
    assert_eq!(text(&p), ["1", "2", "3"]);
}

#[test]
fn shrinking_with_the_cursor_high_up_drops_the_bottom() {
    let mut p = run(5, 10, "1\r\n2\r\n3\r\n4\r\n5\x1b[2;1H");
    p.screen_mut().set_size(3, 10);
    assert_eq!(text(&p), ["1", "2", "3"]);
}

#[test]
fn wrap_flags_survive_a_resize_that_leaves_the_text_wrapping() {
    let mut p = run(4, 4, "abcdef");
    p.screen_mut().set_size(6, 4);
    assert!(p.screen().row_wrapped(0), "rows-only resize lost the wrap");
    p.screen_mut().set_size(6, 8);
    assert!(
        !p.screen().row_wrapped(0),
        "row 0 no longer reaches the edge"
    );
}

#[test]
fn a_wide_character_that_does_not_fit_wraps_the_line() {
    let p = run(3, 5, "abcd中");
    assert!(p.screen().row_wrapped(0));
}

#[test]
fn erasing_a_continuation_row_unwraps_the_row_above() {
    for erase in ["\x1b[2;1H\x1b[J", "\x1b[2;1H\x1b[K", "\x1b[2;1H\x1b[2K"] {
        let p = run(3, 4, &format!("abcdef{erase}"));
        assert!(!p.screen().row_wrapped(0), "{erase:?}");
    }
}

#[test]
fn csi_f_positions_the_cursor() {
    assert_eq!(run(5, 10, "\x1b[3;4f").screen().cursor_position(), (2, 3));
}

#[test]
fn csi_b_repeats_the_last_character() {
    assert_eq!(text(&run(2, 10, "a-\x1b[3b"))[0], "a----");
    // A huge count is bounded, not looped 65535 times per row.
    assert_eq!(text(&run(2, 4, "x\x1b[65535b")), ["xxxx", "x"]);
}

#[test]
fn tab_and_relative_movement_sequences() {
    let col = |s: &str| run(2, 40, s).screen().cursor_position().1;
    assert_eq!(col("\x1b[20G\x1b[Z"), 16);
    assert_eq!(col("\x1b[20G\x1b[2Z"), 8);
    assert_eq!(col("\x1b[3G\x1b[Z"), 0);
    assert_eq!(col("\x1b[2I"), 16);
    assert_eq!(col("\x1b[3G\x1b[4a"), 6);
    assert_eq!(col("\x1b[12`"), 11);
}

#[test]
fn index_and_next_line() {
    assert_eq!(run(3, 10, "ab\x1bDc").screen().cursor_position(), (1, 3));
    assert_eq!(run(3, 10, "ab\x1bEc").screen().cursor_position(), (1, 1));
}

#[test]
fn csi_s_and_u_save_and_restore_the_cursor() {
    let p = run(5, 10, "\x1b[2;3H\x1b[s\x1b[4;5H\x1b[u");
    assert_eq!(p.screen().cursor_position(), (1, 2));
}

#[test]
fn dec_line_drawing_through_g0_and_shift_out() {
    assert_eq!(text(&run(2, 20, "\x1b(0lqk x\x1b(Bq"))[0], "┌─┐ │q");
    assert_eq!(text(&run(2, 20, "\x1b)0a\x0eq\x0fq"))[0], "a─q");
}

#[test]
fn mode_1047_uses_the_alternate_screen_and_clears_it_on_exit() {
    let mut p = run(2, 10, "main\x1b[?1047h");
    assert!(p.screen().alternate_screen());
    p.process(b"\x1b[Halt\x1b[?1047l");
    assert!(!p.screen().alternate_screen());
    assert_eq!(text(&p)[0], "main");
    p.process(b"\x1b[?47h");
    assert_eq!(text(&p)[0], "");
}

#[test]
fn strikethrough_and_colon_underline_attributes() {
    let p = run(1, 10, "\x1b[9ma\x1b[29m\x1b[4:3mb\x1b[4:0mc");
    let cell = |c| p.screen().cell(0, c).unwrap();
    assert!(cell(0).strikethrough());
    assert!(!cell(1).strikethrough() && cell(1).underline());
    assert!(!cell(2).underline());
}

#[test]
fn joined_emoji_and_skin_tones_stay_in_one_cell() {
    let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    let p = run(1, 20, &format!("{family}|👍🏽|"));
    assert_eq!(p.screen().cell(0, 0).unwrap().contents(), family);
    assert_eq!(p.screen().cell(0, 2).unwrap().contents(), "|");
    assert_eq!(p.screen().cell(0, 3).unwrap().contents(), "👍🏽");
    assert_eq!(p.screen().cell(0, 5).unwrap().contents(), "|");
}

#[test]
fn state_dumps_carry_scroll_region_origin_mode_and_charset() {
    let source = || run(10, 20, "top\x1b[3;8r\x1b[?6h\x1b[2;4Hmid\x1b(0");
    let fresh = Parser::new(10, 20, 0);
    for dump in [
        source().screen().state_formatted(),
        source().screen().state_diff(fresh.screen()),
    ] {
        let mut a = source();
        let mut b = Parser::new(10, 20, 0);
        b.process(&dump);
        assert_eq!(text(&b), text(&a));
        assert_eq!(b.screen().cursor_position(), a.screen().cursor_position());
        // Behaviour after the dump matches too: the line drawing set,
        // origin-relative positioning and scrolling inside the region.
        for probe in ["q", "\x1b[1;1Hq", "\x1b[99;1H\n\nz"] {
            a.process(probe.as_bytes());
            b.process(probe.as_bytes());
            assert_eq!(text(&b), text(&a), "{probe:?}");
        }
    }
}

#[test]
fn state_diff_from_a_parser_with_a_region_paints_the_whole_screen() {
    let target = run(6, 10, "1\r\n2\r\n3\r\n4\r\n5\r\n6");
    let stale = run(6, 10, "\x1b[2;4r\x1b[?6h\x1b(0xx");
    let mut client = run(6, 10, "\x1b[2;4r\x1b[?6h\x1b(0xx");
    client.process(&target.screen().state_diff(stale.screen()));
    assert_eq!(text(&client), text(&target));
    assert_eq!(client.screen().cursor_position(), (5, 1));
    client.process(b"\x1b[1;1Hq");
    assert_eq!(text(&client)[0], "q");
}

/// Random mixes of the sequences above, wide text and resizes down to nothing.
#[test]
fn random_input_and_resizes_do_not_panic() {
    const PARTS: &[&str] = &[
        "a",
        "中",
        "👨\u{200d}",
        "👩",
        "\u{301}",
        " ",
        "\r",
        "\n",
        "\t",
        "\x08",
        "\x1b7",
        "\x1b8",
        "\x1bD",
        "\x1bE",
        "\x1bM",
        "\x1bc",
        "\x1b(0",
        "\x0e",
        "\x0f",
        "\x1b[H",
        "\x1b[J",
        "\x1b[1J",
        "\x1b[2J",
        "\x1b[K",
        "\x1b[1K",
        "\x1b[2K",
        "\x1b[?6h",
        "\x1b[?6l",
        "\x1b[?1047h",
        "\x1b[?1047l",
        "\x1b[?1049h",
        "\x1b[?1049l",
        "\x1b[r",
    ];
    const FINALS: &[u8] = b"@ABCDEFGHLMPSTXIZab`dfr";
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for _ in 0..400 {
        let mut p = Parser::new(next(6) as u16, next(8) as u16, next(4) as usize);
        for _ in 0..200 {
            match next(10) {
                0 => p.screen_mut().set_size(next(6) as u16, next(8) as u16),
                1 => p.screen_mut().set_scrollback(next(5) as usize),
                2..=4 => {
                    let f = FINALS[next(FINALS.len() as u64) as usize] as char;
                    p.process(format!("\x1b[{};{}{f}", next(12), next(12)).as_bytes());
                }
                _ => p.process(PARTS[next(PARTS.len() as u64) as usize].as_bytes()),
            }
        }
        let (rows, cols) = p.screen().size();
        for row in 0..rows {
            let _ = (
                p.screen().cell(row, cols - 1),
                p.screen().line(i64::from(row)),
            );
        }
        let fresh = Parser::new(rows, cols, 0);
        let _ = p.screen().state_diff(fresh.screen());
        let _ = p.screen().state_formatted();
        let _ = p.screen().contents_between(0, 0, rows - 1, cols);
    }
}
