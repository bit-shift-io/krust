# Audit fixes

Every finding from the 2026-12-22 audit. Three workstreams with separate file
ownership: **S** (server) and **C** (client) run in parallel, **P** (page and
project) follows once both are merged.

Already fixed: URL test hooks that typed into the shell; paste escaping the
bracketed-paste markers.

## Rules

- Test first: see each bug fail, then fix it. Commit per fix or small group.
- Never touch ports 3000 or 3999 (the user's running servers) and never
  `pkill`/`killall`. Test instances use their own port and
  `XDG_CONFIG_HOME`; stop only PIDs you started.
- No new dependencies, except vendoring `vt100`.
- Update `AGENTS.md` only for behaviour your change makes wrong.

## Interfaces between workstreams

Server to page (text frames):
- `{"type":"Reset"}`, replayed history, then `{"type":"Live"}`. Sent on attach
  and on every forced reset. The page suppresses query replies, clipboard and
  bell between `Reset` and `Live`.
- `{"type":"Exit"}` when the shell exits, then the server closes the socket and
  drops the session. The page does not auto-reconnect; Enter starts a new shell.

Terminal size is clamped to 2..=1000 rows and columns on both sides.

Client exports to page:
- `render()`: draw only what changed. `repaint()` stays a full redraw.
- `take_replies()` -> boxed bytes: query replies produced while parsing.
  Replaces `query_replies`, and must also cover output released by
  `flush_sync`.
- `take_title()` -> boxed string: latest OSC 0/2 title not yet taken, else "".
- `rebuild_webgl()` frees the previous GL objects and JS handles.
- `handle_resize` picks up a changed device pixel ratio.
- `key_to_bytes` keeps its signature and reads cursor-key mode itself. It
  returns nothing for keys the browser should keep (any `meta` chord; Ctrl with
  `+`, `-`, `=`, `0`).

## S: server (`server/**`; not the root `Cargo.toml`)

1. A panic in the mirror parser must not poison the server: clamp sizes,
   `catch_unwind` around `process`/`set_size` and rebuild the parser, recover
   poisoned locks, clear `is_alive` with a drop guard.
2. At 32 sessions evict only sessions with no connections, least recently
   active first; refuse the new one if all are connected. Keep the `Child`,
   kill and wait for it, and never let dropping the writer submit a half-typed
   line.
3. Reap exited shells (no zombies).
4. Send `Exit` on shell exit and remove the session.
5. Don't leak the other task and socket when one side of a connection ends.
6. Two simultaneous first connects share one shell.
7. LAN mode: an `Origin` must match the request `Host` or `allowed_origins`.
   Loopback origins on the configured port are always allowed.
8. `/` sends `frame-ancestors` for self and the allowed origins (Grit embeds it).
9. Send `Live` after every replay.
10. Replay must never cut mid escape sequence or mid UTF-8 character.
11. The reset image keeps focus reporting and cursor style. (Scroll region and
    origin mode are C's, inside `vt100`.)
12. Resize the mirror immediately, and take the new client's first `Resize`
    before replaying (with a timeout for clients that send none).
13. `build.rs`: fail the build when the WASM build fails; rebuild when the
    client manifest, `Cargo.lock` or `vendor/` change.
14. Return spawn errors to the client instead of panicking; don't spawn while
    blocking an async worker under the write lock.
15. A stalled PTY write must not block resize handling.
16. Log an invalid config file.
17. Performance: remove `ByteBudget`; trim history with slack or a `VecDeque`;
    remove needless frame copies.
18. Fix empty or vacuous tests and the test that reads the real user config;
    remove dead code; use `workspace = true` dependencies.

## C: client (`client/src/**`, `client/Cargo.toml`, `vendor/`, root `Cargo.toml`)

1. Vendor `vt100` 0.16.2 under `vendor/vt100` with `[patch.crates-io]` and a
   note listing our changes:
   - no panic when a resize splits a wide character, or on tiny sizes
   - shrinking keeps the cursor row, pushing top rows to scrollback
   - wrapped-line flags survive a resize where the text still wraps
   - `CSI f`, `CSI b`, `CSI Z/I/a/\``, `ESC D`, `ESC E`, DEC line drawing
     (`ESC ( 0`), `?1047`
   - screen state dumps include scroll region and origin mode
2. Render reverse video.
3. Box drawing is upside down (and its test expects the bug); fix dashed and
   mixed-weight entries.
4. Wide characters draw at full width in both renderers, cursor included.
5. Underline, italic, strikethrough and dim; bold in WebGL.
6. Combining marks and joined emoji; colour emoji in WebGL.
7. Cursor stays visible in pending-wrap.
8. Scrolled-back view stays put while output arrives (`screen.scrollback()` as
   the only source of truth).
9. Selection follows its text when output scrolls.
10. OSC 8 links follow their text instead of being dropped once scrolled.
11. Query replies come from parser callbacks: correct cursor position, split
    queries, BEL-terminated OSC, `CSI 5n`.
12. Keys: modifiers on arrows/Home/End/paging/F-keys, application cursor mode,
    F1-F4 as `ESC O P..S`, Alt+Backspace, Ctrl+Space, Ctrl+/.
13. OSC 104/110/111/112; full state reset on `ESC c` (palette, cursor style,
    focus reporting, pointer shape).
14. Plain addresses: full-width punctuation ends them, a wide character at the
    edge doesn't, a stale wrap flag or an address cut by the viewport doesn't
    give a wrong URL; linear punctuation trimming.
15. Performance: real incremental rendering (`render()`), no full screen and
    scrollback clone per frame, atlas rebuilt only when cell size or DPR
    changes, no re-snapping of an already snapped cell size. Measure before and
    after.
16. Tests that re-implement the code under test: make them call it. Split a
    pure core out of `TerminalState` so scroll, selection and resize are tested.
    Remove dead code.

## P: page and project (`client/res/**`, docs, scripts, packaging)

1. Use `render()`, `take_replies()`, `take_title()`; handle `Live` and `Exit`.
2. Repaint on blink only when `blink_tick()` says so.
3. Rebuild WebGL only when the context is lost; refit on a DPR change.
4. Fix the `boxPtr` and `handle_click` leaks.
5. Ctrl+Shift+C copies; leave zoom and Cmd shortcuts to the browser; AltGr
   characters are sent as typed; Ctrl+wheel is not swallowed.
6. Hidden textarea for IME, dead keys and mobile keyboards.
7. Typing or pasting returns to the bottom and clears the selection.
8. Clipboard paste works or explains itself over plain HTTP.
9. Touch: swipe scrolls, a moved finger cancels long-press, `touchcancel`.
10. Sync-output stall timer restarts per frame; Shift state cleared on blur.
11. Split `server.html`'s script into embedded files with one shared WASM
    helper.
12. Fix `smoke-test.sh` and `render-check.sh`; drop unused test files.
13. `README.md`, `ARCHITECTURE.md`, `NOTES.md`, `TASKS.md`, `AGENTS.md` match
    the code; remove the finished `AUDIT.md`.
14. Fix or remove `krust.spec`; size-optimised release profile; CI running
    tests and clippy.
