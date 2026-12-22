# Design notes

Why krust is the way it is, where the code alone does not say.

## A reset sends a screen image, not just the log

Replaying a trimmed byte log into a stateful VT parser cannot reconstruct the
screen: once a session has produced more than the retained 512 KB, every cell
drawn before the window and never repainted comes back blank. It looked like a
rendering fault (large blank regions after switching tabs, surviving a refresh)
but was not one. The server therefore keeps a mirror parser per session and
ends every replay with an image of its screen (`server/src/replay.rs`). The log
before it only supplies scrollback.

## Resync sends only what is missing

The client's parser needs a contiguous stream with no repeats. Dropping queued
output and replaying history on top of what was already parsed restarted the
parser mid-sequence and painted escape tails such as `;255m` into the grid.

## The browser is reached without wasm-bindgen

The client's only dependency is `vt100` (vendored, with fixes). The browser API
it needs is small and written by hand in `krust_runtime.js`.

## Clipboard

`OSC 52` is on by default because the program writing to the clipboard is the
user's own, and dropping it silently broke every TUI's copy.

## Open question: slow first prompt

In September 2026 the first page load sometimes showed the cursor at once but
the prompt only after 10 to 20 seconds. Spawning shells in a PTY took
milliseconds, and the delay only reproduced with the server run from a Python
process in a test sandbox. No cause was found. If it returns, `strace -f -e
trace=fork,execve,openat` the server and see whether the wait is before the
first PTY read or before the shell's first write.
