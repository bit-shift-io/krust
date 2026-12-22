# Session Menu Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A floating menu that lists running krust terminals by recent activity and switches between them.

**Architecture:** The server's mirror parser records each session's title, folder and last output time. `GET /sessions` returns them sorted, and `server.html` renders them in a menu that polls only while open.

**Tech Stack:** Rust, axum 0.7, vt100 0.16.2, plain HTML/CSS/JS. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-22-session-menu-design.md`

## Global Constraints

- No new dependencies. The WASM client and WebSocket protocol don't change.
- **The user is running krust while this is built.** Test instances use port 3999 and their own config. Never `pkill`/`killall` krust; stop only the PID you started. Never edit `~/.config/bitshift/krust/config.json`.
- `/sessions` gets no CORS headers.

## Review Focus

1. A title containing `;` (e.g. `make; make test`) appears whole. (Task 1)
2. A title containing HTML (`<img src=x onerror=alert(1)>`) is shown as text. (Task 3)
3. Scrolling or clicking inside the menu doesn't scroll, click or type into the terminal. (Task 3)
4. A selection drag that ends over the button still finishes. (Task 3)
5. The fetch fails (server restarted): the menu says so and doesn't show a stale list. (Task 3)

---

### Task 1: Track name and activity per session

**Files:**
- Create: `server/src/info.rs` (with tests)
- Modify: `server/src/session.rs` (`Mirror`, reader thread), `server/src/main.rs` (`mod info;`)

**Interfaces:**
- Produces:
  - `#[derive(Default)] pub(crate) struct SessionInfo` implementing `vt100::Callbacks`, with `pub(crate) fn name(&self) -> String`
  - `Mirror { parser: Parser<SessionInfo>, upto: StreamOffset, last_output: std::time::Instant }`

- [ ] **Step 1: Write failing tests** in `info.rs`, using this helper:

```rust
fn name_after(bytes: &[u8]) -> String {
    let mut p = vt100::Parser::new_with_callbacks(24, 80, 0, SessionInfo::default());
    p.process(bytes);
    p.callbacks().name()
}

assert_eq!(name_after(b""), "terminal");
assert_eq!(name_after(b"\x1b]0;vim main.rs\x07"), "vim main.rs");
assert_eq!(name_after(b"\x1b]2;htop\x1b\\"), "htop");
assert_eq!(name_after(b"\x1b]2;make; make test\x07"), "make; make test");
assert_eq!(name_after(b"\x1b]7;file://host/home/a/My%20App/\x07"), "My App");
assert_eq!(name_after(b"\x1b]7;file://host/\x07"), "/");
assert_eq!(name_after(b"\x1b]2;t\x07\x1b]7;file://host/tmp\x07"), "t");
assert_eq!(name_after(b"\x1b]7;file://host/tmp\x07\x1b]2;\x07"), "tmp");
```

- [ ] **Step 2:** Run `cargo test -p krust info`. Expected: FAIL to compile (`SessionInfo` missing).
- [ ] **Step 3: Implement** `SessionInfo`. Title comes from `set_window_title`, and from `unhandled_osc` when `params[0]` is `0` or `2` (vt100 sends titles containing `;` there; rejoin with `;`). Folder comes from `unhandled_osc` with `params[0] == b"7"`: last path segment, percent-decoded. Cap stored strings at 200 chars.
- [ ] **Step 4:** Switch `Mirror` to `Parser::new_with_callbacks`, initialise `last_output` at spawn, and set it in the reader thread inside the existing mirror lock.
- [ ] **Step 5:** Run `cargo test -p krust`. Expected: PASS.
- [ ] **Step 6:** Commit `server: track session name and last output`.

### Task 2: `GET /sessions`

**Files:**
- Modify: `server/src/info.rs`, `server/src/handlers.rs`, `server/src/main.rs`

**Interfaces:**
- Consumes: `SessionInfo::name`, `Mirror::last_output`
- Produces:
  - `#[derive(serde::Serialize)] pub(crate) struct SessionSummary { id: String, title: String, idle_secs: u64 }`
  - `pub(crate) async fn list_sessions(State<AppState>, HeaderMap) -> Response` in `handlers.rs`
  - `fn app(state: session::AppState) -> Router` in `main.rs`, used by `main()` and the tests. `/sessions` is added **after** `.layer(CorsLayer::permissive())`.
  - `pub(crate) fn is_loopback_host(host: &str) -> bool`: true for `localhost`, `127.0.0.1`, `[::1]`, each with or without a port.

- [ ] **Step 1: Write failing tests** in `main.rs` against `app(state)`:
  - `sessions_are_listed_most_recent_first`: create two sessions with `get_or_create_session`, set their `last_output` to 60 s and 5 s ago, assert the id order and `idle_secs >= 5`. The shell prints at startup, so wait for output to settle before setting the times, and run it with `SHELL=/bin/sh`-independent assertions (order and ids only).
  - `exited_sessions_are_not_listed`: set `is_alive` to false; its id is absent.
  - `sessions_has_no_cors_headers`: request with `Origin: http://evil.example`; no `access-control-allow-origin`.
  - `sessions_rejects_a_foreign_host_on_loopback`: `Host: evil.example` → 403; `Host: localhost:3999` → 200.
  - `sessions_accepts_any_host_on_lan`: config host `0.0.0.0`, `Host: 192.168.1.9:3000` → 200.
- [ ] **Step 2:** Run `cargo test -p krust sessions`. Expected: FAIL.
- [ ] **Step 3: Implement.** Skip dead sessions, sort by `last_output` descending then `id`, respond with `Cache-Control: no-store`. Apply the `Host` check only when `!config.is_lan()`; a missing `Host` is rejected.
- [ ] **Step 4:** Run `cargo test -p krust`. Expected: PASS.
- [ ] **Step 5:** Commit `server: add /sessions`.

### Task 3: The menu

**Files:**
- Modify: `client/res/server.html`, `AGENTS.md` (Key Files: `info.rs`; a short note on `/sessions` and why it has no CORS)

**Interfaces:**
- Consumes: `GET /sessions` → `[{id,title,idle_secs}]`; page globals `sid`, `clipboardOptIn`

- [ ] **Step 1: Markup and style.** `#session-menu` holds a `☰` button (`aria-label="Terminals"`) and a hidden panel. Fixed at `top: 8px; right: 16px`, `z-index: 11`; panel `max-height: 70vh; overflow-y: auto`. `#status` moves left of the button while the button is shown. Remove `#session-menu` entirely when `window.parent !== window`.
- [ ] **Step 2: Behaviour.**
  - Rows are `<a href>` to `?s=<encodeURIComponent(id)>`, plus `&clipboard=0` when opted out. All text is set with `textContent`.
  - Each row shows title, code, and age (`now` under 5 s, then `12s`, `3m`, `2h`, `4d`). The row for `sid` is highlighted.
  - Fetch on open and every 2 s; clear the timer on close. Ignore a response that arrives after close. On failure show `can't reach server`.
- [ ] **Step 3: Keep events out of the terminal.**
  - On the menu root, `stopPropagation` for `mousedown`, `auxclick`, `contextmenu`, `wheel`, `touchstart`. Not `mouseup`, so drags still finish. `preventDefault` on the button's `mousedown` keeps focus off it.
  - The window `mousemove` handler returns early when `mousePhase === 'idle'` and the target is inside the menu.
  - While open, capture-phase `keydown` and `paste` listeners call `stopImmediatePropagation`; `Escape` closes. A `mousedown` outside closes.
- [ ] **Step 4:** Run `cargo test`. Expected: PASS.
- [ ] **Step 5:** Commit `client: add session menu`.

### Task 4: Browser check on port 3999

**Files:** none in the repo. Scripts and config live in `/tmp/opencode/krust-menu/`.

- [ ] **Step 1:** Confirm 3999 is free (`ss -ltn`). Write `/tmp/opencode/krust-menu/config/bitshift/krust/config.json`:

```json
{"host":"127.0.0.1","port":3999,"allowed_origins":["http://localhost:3999"]}
```

- [ ] **Step 2:** `cargo build`, then start `XDG_CONFIG_HOME=/tmp/opencode/krust-menu/config target/debug/krust` in the background and note its PID.
- [ ] **Step 3:** Drive headless Firefox (its own profile, WebDriver BiDi from a `deno` script) through:
  - two tabs on different codes, each with its own title set by `printf`
  - open the menu: both listed, most recent first, current highlighted
  - HTML in a title shows as text
  - click the other row: the URL changes and typing reaches that shell
  - Escape closes, then typing works
  - wheel over the panel leaves the terminal's scroll position alone
  - drag-select ending on the button finishes the selection
- [ ] **Step 4:** Screenshot the open menu and look at it.
- [ ] **Step 5:** Stop only the PID from Step 2 and confirm the user's instance on 3000 still answers.
