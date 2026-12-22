# vt100 0.16.2, with krust's changes

Vendored through `[patch.crates-io]` in the workspace `Cargo.toml`, so the
server's mirror and the browser client parse identically. Tests for everything
listed here are in `client/tests/vt100_patches.rs`.

Fixes:

- No panic when a resize splits a wide character, or on tiny (even zero) sizes;
  sizes are at least 1x1, and a wide character on a one column screen is
  dropped. Huge `CSI @`/`L`/`T` counts are bounded.
- Shrinking keeps the cursor row, pushing top rows into the scrollback.
- Wrapped-line flags survive a resize that keeps the width, are set when a wide
  character does not fit in the last column, and are cleared when the
  continuation is erased or moved.
- Entering the alternate screen no longer resets the normal screen's
  scrollback view.

Added sequences: `CSI f`, `b`, `Z`, `I`, `a`, `` ` ``, `s`, `u`; `ESC D`,
`ESC E`; DEC line drawing (`ESC ( 0`, `ESC ) 0`, SO/SI); `?1047`; SGR 9/29 and
`4:n`; joined emoji and skin tones stay in one cell (28 bytes of text per cell,
cells are 40 bytes).

Screen dumps (`state_formatted`, `state_diff`, ...) include the scroll region,
origin mode and character sets.

Added API: `Screen::{line, line_of_id, scrollback_filled, cursor_report,
set_hyperlink}`, `Line`, `Cell::{hyperlink, strikethrough}`,
`Callbacks::{reset, dcs}`, `Cell: Default`.

Upstream's dev-dependencies are removed from `Cargo.toml`.
