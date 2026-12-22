# Session menu

## Intent

Switch between the terminals running on a krust server without remembering
codes like `?s=61ax`.

## Behaviour

- A floating ☰ button sits in the top right, clear of the scrollbar and the
  status messages.
- Opening it lists the running terminals, most recently active first. Exited
  shells are left out.
- Each row shows the terminal's name, its code, and how long ago it was active.
- The current terminal is highlighted.
- Clicking a row switches to that terminal in the same browser tab, keeping the
  `clipboard` URL setting.
- Clicking outside or pressing Escape closes the menu. While it is open,
  keystrokes don't reach the shell.
- The list refreshes every 2 seconds while open. Nothing is fetched while closed.
- The order is set when the menu opens and holds until it is opened again. New
  terminals join at the bottom.
- The button is hidden when krust is embedded in another page (Grit).

## Definitions

- **Name:** the title set by the shell or app (OSC 0/2), else the current folder
  name (OSC 7), else `terminal`.
- **Activity:** the last time the terminal printed output.

## How

- New `GET /sessions` returns `[{ "id", "title", "idle_secs" }]`, sorted.
- The server's mirror parser records title and folder through `vt100` callbacks.
- The PTY reader thread records the time of the last output.
- The menu is plain HTML, CSS and JavaScript in `client/res/server.html`.
  The WASM client and WebSocket protocol don't change.

## Access

- `/sessions` gets no CORS headers, so other websites can't read it.
- While krust is bound to localhost, `/sessions` also rejects requests whose
  `Host` isn't a localhost name, which blocks DNS rebinding.
- With LAN access on, anyone on the network can see the list and join any
  terminal in it. They can already open a new shell, but the list also shows
  them your running ones.

## Approaches

- **A. Fetch the list when the menu is open (chosen).** Small, and leaves the
  terminal connection alone.
- **B. Push updates over the WebSocket.** Always current and could mark new
  output, but adds protocol and rate limiting near the resync code.

## Out of scope

- Closing or renaming terminals from the menu.
- Expiring idle terminals.
- The eviction bug: at 32 sessions, an arbitrary one is removed even if in use
  (`server/src/session.rs`).

## Testing

- Server tests: sort order, exited shells left out, name fallback, no CORS
  headers, `Host` rejection.
- Manual browser check: open, switch, close, and confirm typing works afterwards.
