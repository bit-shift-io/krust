# krust 🦐

A fast, single-binary web terminal emulator built in Rust. It runs a shell in a
PTY and streams its output over a WebSocket to a Rust/WASM client that draws
the terminal with WebGL2, or Canvas 2D where that is unavailable.

> **Name origin:** A blend of **kr**ill (small sea crustaceans) and R**ust**.

## Features

* **Terminals persist:** closing or reloading the page leaves the shell running,
  and a menu lists the running ones.
* **Rendering:** truecolor, text attributes, wide characters, emoji, box
  drawing, cursor styles and synchronized output.
* **Input:** xterm key and mouse reporting, IME and dead keys, bracketed paste,
  touch (swipe to scroll, long press to select).
* **Integration:** tab titles, `OSC 8` and plain links, `OSC 52` copy (turn off
  with `?clipboard=0`), focus reporting.
* **No wasm-bindgen CLI:** the raw WASM module is loaded by a small hand-written
  runtime, and everything is embedded in one binary.

## Quick start

Needs Rust with the `wasm32-unknown-unknown` target
(`rustup target add wasm32-unknown-unknown`).

```bash
git clone https://github.com/bit-shift-io/krust.git
cd krust
cargo build --release
./target/release/krust
```

Open <http://localhost:3000>. `?s=<name>` picks a terminal, `?dir=<path>` sets
where a new one starts, `?r=gl` or `?r=2d` forces a renderer.

Copying and middle-click paste use the browser's clipboard API, which exists
only over https or on localhost. Ctrl+V and Ctrl+Shift+V paste everywhere.

## Configuration

krust reads `$XDG_CONFIG_HOME/bitshift/krust/config.json` (falling back to
`~/.config/bitshift/krust/config.json`):

```json
{
  "host": "127.0.0.1",
  "port": 3000,
  "allowed_origins": ["http://localhost:3000", "http://127.0.0.1:3000", "http://localhost:5000"]
}
```

All three fields are optional and default to the values above. **This file is
the only source of `host` and `port`**: the `HOST` and `PORT` environment
variables are not consulted, because `HOST` is set by default in some shells.
Grit's settings page maintains `host` for you, and the "LAN access" switch at the
bottom of the session menu (shown only on this machine) changes it while krust
runs. Above it, "New tab" opens another terminal and "Close tab" ends this one.

`host` is the security boundary: `127.0.0.1` restricts krust to this machine,
while `0.0.0.0` makes the terminal, a shell, reachable by anything on the
network. There is no authentication.

A web page may open a terminal only if its origin is in `allowed_origins`, is
this machine on the configured port, or (on a non-loopback `host`) is the page
krust itself served. `allowed_origins` also says which sites may frame it.

## Development

See [ARCHITECTURE.md](ARCHITECTURE.md) for the layout.

```bash
cargo run --release              # build.rs rebuilds the WASM client when stale
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build && client/res/browser-check.ts   # browser tests: deno and Firefox
```
