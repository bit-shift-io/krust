# Architecture

krust is a web terminal in one binary. A Rust server runs a shell in a PTY and
streams its raw output over a WebSocket; a WASM client parses it and draws the
grid on a `<canvas>`. No grid state crosses the wire, only bytes.

`AGENTS.md` has the protocol, the WASM exports and the reasons behind the
less obvious behaviour. This file is the map.

## Layout

```text
server/             Axum server (crate `krust`)
  build.rs          builds the client for wasm32 into target/wasm/ when stale
  src/main.rs       router and HTTP tests
  src/handlers.rs   pages, scripts, /sessions, the WebSocket and resync
  src/session.rs    PTY, its threads, the mirror parser, attach and eviction
  src/history.rs    retained output, cut only between sequences
  src/replay.rs     the screen image sent after a reset
  src/info.rs       titles for the session menu
  src/config.rs     config file, origin and framing rules
client/src/         WASM terminal (crate `terminal-client`)
  exports.rs        the functions the page calls
  ffi.rs            the functions the page provides (`krust` import module)
  core.rs           parser, scrollback view, selection; no DOM, host-tested
  callbacks.rs      titles, links, clipboard, bell, query replies
  cursor.rs         cursor styles and the synchronized-output gate
  frame.rs          the visible cells and how each is styled
  renderer.rs       WebGL2 (primary)
  canvas.rs         Canvas 2D (fallback)
  state.rs          the core plus whichever renderer
  input.rs mouse.rs links.rs selection.rs query.rs color.rs graphics.rs measure.rs
client/res/         the page, embedded in the server binary
  server.html       markup and style
  krust_runtime.js  the `krust` import module
  js/               the page's scripts (ES modules, served from /js/)
  browser-check.ts  browser tests
vendor/vt100/       patched `vt100`; changes listed in KRUST.md
```

## The page

| Script | Does |
|---|---|
| `main.js` | starts the terminal, refits on resize and pixel-ratio change |
| `wasm.js` | loads the module; copies and frees what exports return |
| `screen.js` | grid fit, drawing, scrollbar, selection, WebGL recovery |
| `connection.js` | WebSocket, `Reset`/`Live`/`Exit`, replies, title, sending input |
| `keyboard.js` | keys, IME textarea, paste |
| `pointer.js` | mouse reports and selection, links, pointer shape, touch, wheel |
| `menu.js` | the session menu |
| `status.js` | status toast, clipboard writes, error logging |

Adding a script means adding it to `SCRIPTS` in `handlers.rs`; a server test
fails otherwise.

## Data flow

1. `GET /` serves the page, which loads the runtime, the scripts and the wasm,
   all embedded in the binary.
2. The page connects to `/ws?s=<id>[&dir=<path>]` and sends `Resize`. The
   server starts the shell for that id if there is none.
3. The server sends `Reset`, the retained output, an image of the current
   screen and `Live`, then live output.
4. The page feeds output to `process_bytes`, sends back `take_replies()`, and
   calls `render()` on the next animation frame.
5. Keys go through `key_to_bytes` and paste through `paste_bytes` to the PTY.
6. When the shell exits the server sends `Exit`, closes, and forgets the
   session. A dropped connection leaves the session running.

## Bounds

- 512 KB of retained output per session, replayed in 16 KB frames.
- 32 sessions. Only one with no connection is evicted, least recently active
  first.
- A client that falls behind is sent the missing tail; one that keeps falling
  behind is reset.
- 1024 rows of scrollback in the client; terminal sizes 2 to 1000.

## Testing

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build && client/res/browser-check.ts   # needs deno and Firefox
```
