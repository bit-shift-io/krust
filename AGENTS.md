# AGENTS.md — Krust Terminal Project Context

This document is the shared context for AI coding agents working on the krust
project. It describes the architecture, conventions, and key files.

---

## Project Overview

Krust is a Rust terminal emulator with a two-crate workspace:

- **`server/`** — Axum WebSocket server that spawns a system shell in a
  `portable-pty` PTY and streams raw bytes to clients.
- **`client/`** — WASM client compiled to raw WebAssembly. No `wasm-bindgen`,
  `web-sys`, or `js-sys`: the browser DOM/Canvas/WebGL APIs are reached through
  raw `extern "C"` imports from a single hand-written JS FFI module (`krust`).
  Parses VT100 ANSI bytes via the `vt100` crate and renders on a Canvas 2D
  surface (with a WebGL2 fast path).

---

## Key Files

| File | Purpose |
|---|---|
| `server/src/main.rs` | Axum router + CORS layer, tests |
| `server/src/session.rs` | PTY session management (spawn, scrollback history, broadcast fan-out) |
| `server/src/history.rs` | Retained output log, sequence-boundary splitting, resync planning |
| `server/src/handlers.rs` | HTTP/WS handler layer; embeds the client HTML, runtime JS, and WASM |
| `server/src/lan.rs` | LAN access switch: `/lan`, saves `host`, turns other machines away when off |
| `server/src/info.rs` | Session name/list types for the session menu (title and folder from OSC, loopback `Host` check) |
| `server/src/replay.rs` | Builds the mirrored-screen ANSI image used on resets (`replay_image`) |
| `client/src/lib.rs` | WASM terminal: VT100 parser, Canvas 2D renderer, input mapping, selection, tests |
| `client/src/core.rs` | The terminal without a DOM: parser, sync gate, scrollback view, selection |
| `client/src/callbacks.rs` | Parser callbacks: OSC, links, modes and query replies |
| `client/src/frame.rs` | The visible cells and how each is styled, shared by both renderers |
| `vendor/vt100/` | Patched `vt100` 0.16.2; changes listed in `KRUST.md` |
| `client/src/links.rs` | Finds plain-text `http(s)://` addresses under a cell |
| `client/src/ffi.rs` | Raw `extern "C"` imports from the `krust` JS module + safe wrappers |
| `client/res/krust_runtime.js` | Browser-side FFI runtime (`window.KRUST_RUNTIME`); embedded into the server binary (`include_str!` in `handlers.rs`) |
| `client/res/server.html` | Page markup and style served by the server (embedded via `include_str!`) |
| `client/res/js/` | The page's scripts, ES modules served from `/js/`; `ARCHITECTURE.md` says what each does. A new file goes in `SCRIPTS` in `handlers.rs` |
| `client/res/browser-check.ts` | Browser tests: real server, headless Firefox over WebDriver BiDi (deno) |
| `target/wasm/wasm32-unknown-unknown/release/terminal_client.wasm` | Raw WASM build output; embedded into the server binary (`include_bytes!` in `handlers.rs`) |
| `Cargo.toml` | Workspace manifest (`server`, `client`) |
| `TASKS.md` | Open work |
| `NOTES.md` | Design rationale and key decisions |

---

## Conventions

- **Async runtime:** Tokio on the server, with features listed explicitly
  (`macros`, `rt-multi-thread`, `net`, `sync`) rather than `full`. Do not
  widen this without checking what it pulls in — `full` adds `parking_lot`,
  `signal-hook-registry`, `lock_api`, and friends for code that is not here.
- **Dependencies are deliberately minimal.** The client's only dependency is
  `vt100`; the four JSON payloads crossing the FFI boundary are built and
  parsed by the `json_string` / `json_f64` / `json_number_field` helpers in
  `client/src/exports.rs` rather than by `serde_json`, which cost ~50 KB of
  the shipped `.wasm` (16.5%) to format them. The server keeps `serde_json` and
  `serde`, which it genuinely needs for `ClientMessage`. Note `axum`'s `ws`
  feature already depends on `tokio-tungstenite`, so the server does not
  declare it.
- **WebSocket protocol:** Binary frames (`ArrayBuffer`) for PTY output.
  JSON messages (`{"type":"Input","data":...}` and `{"type":"Resize",...}`)
  for client→server control. The server also accepts raw binary input frames.
- **PTY:** `portable-pty` crate. Shell comes from `$SHELL` or `/bin/sh`.
  `TERM=xterm-256color`, `COLORTERM=truecolor`.
- **WASM client:** Single-threaded via `thread_local!` `RefCell<Option<TerminalState>>`.
  Public API exported with `#[no_mangle] pub extern "C" fn` (raw WASM ABI).
  Browser access is via `#[link(wasm_import_module = "krust")] extern "C"`
  imports in `client/src/ffi.rs`; the import object is provided by
  `client/res/krust_runtime.js` (`window.KRUST_RUNTIME.imports`). Every page
  must call `window.KRUST_RUNTIME.install(instance.exports.memory)` immediately
  after instantiation, before any wasm call. Strings/bytes cross the boundary
  as `(ptr, len)` pairs allocated with `alloc` and freed with `free_string` /
  `free_result`; the runtime keeps `i32` handles into a heap registry
  (0 = null).
- **Panics must stay visible.** A wasm panic reaches JS as a bare
  `RuntimeError: unreachable` with no message, and the page catches errors
  around drawing and goes on, so a panic in the render path used to be silent
  while the WebGL framebuffer kept presenting the last finished frame (stale
  text that no longer matches the terminal state). `install_panic_hook` in
  `client/src/exports.rs` logs message + source location through
  `krust_console_log` on every wasm build; `init` also panics with the
  underlying `TerminalState::new` error rather than a generic string. Keep new
  entry points calling `install_panic_hook`, and keep real error text in
  `unwrap_or_else`/`expect` messages.
- **Glyph atlas:** no font is embedded and no font crate is linked. The
  WebGL2 atlas is RGBA (colour emoji) and baked with the browser's own Canvas
  2D `fillText`: fixed Unicode ranges in regular style at init, plus
  least-recently-used pools for everything else (bold, italic, grapheme
  clusters, wide characters), rasterized on demand (`renderer.rs`). Block and
  box characters (`graphics.rs`) and braille are synthesized.
- **Grid geometry is device-pixel-exact.** `measure::Layout::fit` rounds the
  measured CSS cell to whole device pixels (`device_pitch = ceil(css * dpr)`) and
  the CSS pitch is derived back as `device_pitch / dpr`, so browser zoom
  produces slightly fractional CSS cell sizes on purpose — never re-round those,
  or the grid drifts off the pixel grid. `grid_metrics` exports the grid origin
  *and* the cell box (`cw`/`ch`) so the page can center the grid inside the
  canvas and hit-test against the same pitch it was fitted at; `syncGrid()`
  must refresh `cellW`/`cellH` from it on every fit. Caching them from `init()`
  drifts the moment `handle_resize` re-measures and re-snaps them, which makes
  `cellFromPoint` map clicks to the wrong column/row — every cell off by a few
  CSS pixels is enough to select the wrong word.
  `window_dpr` only floors at 1.0; the page must not clamp DPR independently
  (a `Math.min(3, ...)` once made the JS cell size and the Rust buffer size
  disagree above 3x).
- **Rendering while hidden, and after a resync.** `scheduleRender` returns
  early when `document.hidden`; the parser still consumes every byte (pausing
  it would deepen the very lag it is avoiding, and the PTY can stall), only the
  canvas work is skipped. `document.hidden` and `document.visibilityState`
  disagree in the background tab, so the former is the one to test. Coming
  back (`visibilitychange`, `focus`, or an `IntersectionObserver` fire) calls
  `repaintOnReturn()`, which rebuilds WebGL and `repaint()`s, then again at
  50 and 150 ms. The rebuild is unconditional on purpose: screens have come
  back garbled with the context never reported lost. A `Reset`
  control frame calls `reset_terminal`, which replaces the whole `Core`;
  without that the replayed log lands on top of the old screen. Until `Live`
  the page throws away query replies, clipboard requests and bells: they are
  old output's.
- **Only changes are drawn.** `TerminalState` keeps the last frame it drew
  and what else it depended on (layout, canvas size, palette version).
  `render()` draws nothing when neither differs, and Canvas 2D repaints only
  the rows that do, each clipped to its own box so no glyph leaks into a row
  that is left alone. Anything that clears the canvas or recreates its objects
  must call `invalidate()`; anything new that affects how cells look belongs in
  `Frame` or `Look`. The page calls `repaint()` when the content may be lost.
  The glyph atlas is baked again only when the cell size or pixel ratio
  changes.
- **Exit is not a disconnect.** After `Exit` the page must not reconnect, or it
  would start a new shell behind the user's back; Enter does.
- **Cursor visibility, styles, and synchronized output.** Both renderers take
  the cursor from `Core::painted_cursor`, which returns nothing while DECTCEM
  (`CSI ? 25 l`) hides it: TUIs bracket every frame with `?25l`/`?25h`, so
  ignoring the mode paints the cursor wherever a chunk-split frame stopped.
  DECSCUSR (`CSI Ps SP q`) arrives through the parser callbacks and is drawn as
  a full-cell swap (block) or a strip in the cell's fg color (underline/bar),
  with the blink phase toggled by `blink_tick()`. `?2026` synchronized frames
  are withheld by `SyncGate` so a render never lands mid-frame; the page arms a
  300 ms stall timer whenever `sync_pending()` returns 1 and calls
  `flush_sync()` from it. Keep that backstop — a lost end marker otherwise
  freezes the screen.
- **Scrollbar:** shown only when there is real scrollback and the parser is not
  on the alternate screen (`scrollable = max > 0 && !is_alt_screen()`), and it
  is display-gated with `pointer-events: none` so it never eats clicks. Note
  `vt100` builds the alternate grid with `Grid::new(size, 0)`, so alt-mode
  `scrollback_len()` is already 0 — the `is_alt_screen()` check is a readable
  guard on that invariant, not the thing that makes hiding work.
- **Terminal capability replies:** the callbacks must answer what a shell
  probes at startup or the PTY appears dead. It covers DA1/DA2/CPR/OSC-11 plus
  XTVERSION (`CSI > 0 q`), TERM (`DCS > | … ST`), and XTGETTCAP
  (`DCS + q … ST`, answered as `DCS 0 + r … ST`). `TERM_NAME`/`TERM_VERSION`
  in `query.rs` are the single source for those. An unterminated or
  non-hex XTGETTCAP body is deliberately not answered, rather than guessed at.
- **Copying to the clipboard is the browser's, not ours.** `copyToClipboard`
  in `js/status.js` is the single writer for every copy path (selection drag,
  touchend, Ctrl+C, and OSC 52), and it is deliberately not `try`/`catch`:
  `navigator.clipboard.writeText` returns a *promise that rejects* instead of
  throwing, so the old bare `try { writeText(); showStatus(...) }` fired the
  "copied N chars" toast while the write was still pending (or had already
  failed) and the paste produced whatever was in the clipboard before. The
  rejection handler is the guard against that class of silent failure, and the
  secure-context check below it is the second one: the Clipboard API only
  exists on https/localhost, so reaching krust by IP over plain http leaves
  `navigator.clipboard` undefined and a raw `TypeError` where the toast used
  to appear. A background tab or an unfocused iframe (krust is embedded by the
  Grit UI) rejects every write for the same reason, which is why the toast says
  to click the page first — do not "fix" that by writing the clipboard without
  a user gesture.
- **OSC 52 is how TUIs copy, and it is on by default** (`?clipboard=0` opts
  out). It used to be opt-in on the reasoning that a hostile program in the PTY
  could clobber a password you just copied — but krust is a local terminal and
  that program is the user's own, so gating it only broke the copy path every
  TUI uses: opencode's yank, vim's `"+y`. Those apps emit the sequence and show
  their own "copied" toast with no way to learn the terminal discarded the
  payload, which is exactly the silent-failure class above. When the payload
  *is* dropped, the page still says so (`app requested clipboard copy - reopen
  with ?clipboard=1`) rather than letting the app's toast stand unchallenged.
  The base64 payload is kept encoded on purpose: `atob` and `TextDecoder` in
  the page know the browser's text conventions, and `from_utf8_lossy` on the
  Rust side would mangle binary clipboard content.
- **Pointer shape (`cursorFor` in `js/pointer.js`).** First match wins: the
  app's `OSC 22` request (`default` counts as none; cleared on alt-screen exit
  and reset), a hand over a link (`OSC 8`, else `url_at` in `links.rs`), the
  arrow while the app tracks the mouse (I-beam with Shift), else the I-beam
  over glyphs only.
- **A click on a link is krust's.** It opens on release (`http`, `https`,
  `mailto` only) and a mouse-tracking app never sees it, or it would open the
  link too. Dragging off the link hands the app the withheld press.
- **Leave the browser its keys.** Paste (Ctrl+V, Ctrl+Shift+V, Shift+Insert,
  Cmd+V) must reach the browser so its `paste` event fires: that needs no
  clipboard permission and works over plain http. `key_to_bytes` returns
  nothing for Meta chords and the zoom keys, and Ctrl+wheel zooms. IME, dead
  keys and mobile keyboards type into the hidden `#keyboard` textarea.
- **The text cursor follows glyphs, not the canvas.** `#terminal-canvas` has
  no blanket `cursor: text`; `cursorFor` asks `cell_has_text`
  instead. Two reasons it cannot be simpler: the grid is centered in a canvas
  that is usually larger than it, so most of the surface is outside the grid
  (and `cellFromPoint` *clamps* out-of-range points to the nearest cell, which
  is right for extending a drag and wrong for a cursor — hence `pointInGrid`),
  and a printed space reports contents `" "` to `vt100` while an unwritten cell
  reports `""`, so emptiness alone would put the I-beam over every blank.
  `cell_holds_text` (`selection.rs`) trims and also counts the trailing half of
  a wide glyph, which reports empty contents but is part of a visible glyph.
- **Tests:** Unit tests live alongside code in `#[cfg(test)] mod tests`.
  Server tests use `tower::util::ServiceExt` for one-shot HTTP requests.
- **CORS:** `tower-http::cors::CorsLayer::permissive()` is enabled on all
  routes except `/sessions`, which is added after the layer so other
  websites cannot read the list of running terminals. The krust server
  serves cross-origin requests from the Grit web UI (running on
  `localhost:5000`). Kept deliberately: hand-rolling this saves exactly one
  crate and risks preflight correctness.
- **LAN switch:** `AppState.host`, not `config.host`, is the live address;
  `serve` in `main.rs` rebinds when it changes and accepted connections carry
  on. `/lan` answers only loopback peers naming a loopback `Host`, and changes
  only for its own `Origin`. Keep it outside the CORS layer. Turning it off
  also closes remote sockets.
- **WebSocket `Origin`:** `allowed_origins` and loopback on the configured port
  are always accepted; a LAN bind also accepts an origin matching the request
  `Host`. `/` sends `frame-ancestors` for self and `allowed_origins`.
- **Build:** `server/build.rs` runs `cargo build --release --target wasm32-unknown-unknown`
  into `target/wasm/` (alongside the main workspace target) when stale,
  so a plain `cargo build`/`cargo run` suffices (skip with
  `KRUST_SKIP_WASM_BUILD=1`). No wasm-bindgen CLI or JS glue is required.
  The server embeds all client assets (`server.html`, `js/`,
  `krust_runtime.js`, and the wasm) into the binary, so a single-compiled `krust` executable is fully
  self-contained and needs no extra files at install time. A failed WASM build
  fails the whole build.

---

## WebSocket Protocol

### Client → Server

| Message | Format | Purpose |
|---|---|---|
| `Input` | JSON `{"type":"Input","data":"..."}` | Keyboard input (UTF-8 string) |
| `Resize` | JSON `{"type":"Resize","cols":N,"rows":M,"pixel_width":W,"pixel_height":H}` | Terminal resize |
| `Close` | JSON `{"type":"Close"}` | End the shell (the menu's "Close tab"); `Exit` follows |
| Binary | Raw bytes | Alternative raw input path |

### Server → Client

- Binary frames (`ArrayBuffer`) containing raw PTY output bytes.
- On connect, the server sends `{"type":"Reset"}`, then replays the session's
  scrollback history (up to 512 KB) as a sequence of ≤16 KB binary frames,
  then a **screen image** (see below) that repaints the true visible screen,
  then `{"type":"Live"}` (on a session's first attach `Live` comes straight
  after `Reset`, so the shell's startup queries are answered). The server first waits up to 500 ms for the client's
  `Resize`, so the replay is laid out at the right size.
- `{"type":"Exit"}` (text frame) means the shell exited: the server closes the
  socket and drops the session. Spawn failures and a full session table are
  reported the same way, with the reason as terminal output.
- Sizes are clamped to 2..=1000 rows and columns. At 32 sessions only one with
  no connection is evicted, least recently active first.
- `{"type":"Reset"}` (text frame) tells the client to drop its parser state
  before the log that follows. See the resync notes below.
- **Mirror + screen image, not log replay.** Replaying a *trimmed* byte log
  into a stateful VT parser cannot reconstruct the true screen — a mid-stream
  cut loses every cell the app drew before the window, which is exactly the
  blank-region glitch that appeared after tab-switch/resets. The session keeps
  a mirror `vt100::Parser` (`session.rs`, single writer = the PTY reader
  thread, `mirror.upto` advanced under the same lock). On reset the server
  sends `replay_image` (`server/src/replay.rs`): `mirror.screen().state_diff`
  of a parser fed exactly the bytes the client will have re-parsed, plus an
  `ESC[?1049h/l` prelude (DECSET 1049 always clears the alt grid, DECRST is a
  no-op on the normal screen) and a final CUP pinning the cursor. The image is
  plain ANSI — no client or protocol changes. Tail resyncs still replay the
  log; only full resets use the image.
- **Resync, not replay.** The client's `vt100` parser is stateful, so it can
  only consume a contiguous, duplicate-free byte stream. The server tags every
  frame with the absolute `StreamOffset` it starts at and tracks a per-client
  `sent_upto`; any gap (a dropped broadcast frame, a `Lagged` receiver) is healed by resending only the missing tail from the
  512 KB log, never the whole log. The old behavior — drop the queue, then
  replay all of history on top of what the client already parsed — both
  duplicated bytes and restarted the parser mid-escape-sequence, which is what
  painted literal tails like `;255m` and `25h` into the grid. Never reintroduce
  it. `History::resync` decides between
  `UpToDate`/`Tail`/`FullReset`.
- **A client that never catches up gets restarted.** A stalled tab cannot be
  brought up to date with tails forever: each catch-up is overtaken by new
  output, so it would spin and re-copy the log indefinitely. After
  `MAX_CONSECUTIVE_RESYNCS` consecutive catch-ups that actually sent bytes,
  `ResyncStreak` escalates to `FullReset` — `{"type":"Reset"}` plus a screen
  image, which is bounded and always leaves the client parsing a stream
  consistent with its own state. A no-op `UpToDate` pass never increments the
  streak, so bookkeeping alone cannot force a healthy client to reset.
- The reset path advances `sent_upto` to the mirror's `upto` (the log tail
  path by the tail's length), keeping the subsequent live frames contiguous with
  the image — bytes between the two are delivered live, never duplicated.
- Output is published, and the log trimmed, only between escape sequences and
  UTF-8 characters (`history.rs`), so no replay cuts one in half.
- `subscribe` happens *before* the history snapshot, otherwise output produced
  in between is in neither copy and the client silently loses it.

---

## WASM Client API

All functions below use the raw ABI: `(ptr, len)` pairs for strings/bytes,
buffers allocated/owned by the caller, `i32` (`JsHandle`) object handles into
the `krust` FFI registry.

| Function | Purpose |
|---|---|
| `init(canvas_id_ptr, canvas_id_len)` | Initialize terminal, return JSON config (boxed pair) |
| `process_bytes(bytes_ptr, bytes_len)` | Feed PTY output to the parser; draws nothing (i32) |
| `take_replies()` | Query replies produced while parsing (boxed pair) |
| `take_title()` | Latest `OSC 0`/`2` title not yet taken, else "" (boxed pair) |
| `render()` / `repaint()` | Draw what changed / everything (`repaint` when the canvas may have lost its content) |
| `rebuild_webgl()` | Free and recreate the WebGL2 renderer (i32 result) |
| `blink_tick()` | Advance the blink phase; `1` when the screen should change (i32) |
| `sync_pending()` | `1` while the `?2026` sync gate withholds bytes (i32) |
| `flush_sync()` | Force-feed the gate's held bytes (stall-timer backstop) |
| `handle_resize(w, h)` | Refit the canvas (CSS px) at the current device pixel ratio and draw |
| `key_to_bytes(key_ptr, key_len, ctrl, alt, shift, meta)` | Map keyboard event to PTY bytes (boxed pair) |
| `set_selection(start_row, start_col, end_row, end_col)` | Set selection range |
| `selected_text()` | Extract selected text (boxed pair) |
| `clear_selection()` | Clear active selection |
| `handle_click(x, y)` | Clear selection, return clicked cell (boxed pair; unused by the page) |
| `hyperlink_at(row, col)` | Link under a cell: `OSC 8`, else a plain address (boxed pair) |
| `pointer_shape()` | CSS cursor name requested by `OSC 22`, or "" (boxed pair) |
| `cell_has_text(row, col)` | `1` when the cell holds a glyph (i32) |
| `scroll_to*`, `scroll_offset`, `scrollback_len` | Scrollback introspection |
| `is_alt_screen()` | `1` while the parser owns the alternate screen (alt buffer) |
| `grid_metrics()` | Grid origin, cell box (`cw`/`ch`), and row/col counts as JSON (boxed pair) |
| `version()` | Module version string (boxed pair) |

Memory: `alloc`/`dealloc` (caller buffers), `free_memory`, `free_string`,
`free_result` (free boxed-pair payload / pair allocation).

---

## Testing

```bash
cargo test                    # all workspace tests
cargo test -p krust  # server only
cargo test -p terminal-client   # WASM client only
```

WASM client host unit tests run with plain `cargo test -p terminal-client`.
The page has browser tests, which start their own server (port 3997) and
headless Firefox (debugging port 9336):

```bash
cargo build && client/res/browser-check.ts [name filter]
```

---

## Open work

See `TASKS.md`.
