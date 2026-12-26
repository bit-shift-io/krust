// The WebSocket to the shell: what arrives on it, and what the user sends.

import {
    mem, callBytesExport, callStringExport, withString, process_bytes, take_replies,
    take_title, take_bell, take_clipboard, take_cwd, take_prompt_mark, sync_pending,
    flush_sync, reset_terminal, scroll_offset, focus_reporting, paste_bytes, alloc, dealloc,
} from './wasm.js';
import { showStatus, copyToClipboard } from './status.js';
import {
    gridCols, gridRows, scheduleRender, flashBell, updateScrollbar, doScrollBottom,
    dropSelection,
} from './screen.js';

function newId() {
    return Math.random().toString(36).substring(2, 6);
}

const params = new URLSearchParams(location.search);
export const sid = params.get('s') || params.get('session') || newId();
const startDir = params.get('dir');
// OSC 52 lets an application replace the system clipboard. It used to
// be opt-in (?clipboard=1) because a hostile program could clobber a
// password you just copied — but krust is a local terminal emulator and
// the program in the PTY is the user's own, so gating it only broke the
// copy path every TUI uses (opencode's yank, vim's "+y): the app emits
// the sequence, shows its own "copied" toast, and has no way to know
// the terminal threw the payload away. Default on, opt out with
// ?clipboard=0 for the paranoid case.
export const clipboardOptIn = params.get('clipboard') !== '0';

const reflected = params.get('s') || params.get('session');
if (reflected !== sid) {
    const newUrl = new URL(window.location);
    newUrl.searchParams.set('s', sid);
    newUrl.searchParams.delete('session');
    window.history.replaceState({}, '', newUrl);
}

function buildWsUrl(path) {
    const wsParams = new URLSearchParams({ s: sid });
    if (startDir) wsParams.set('dir', startDir);
    return path + '?' + wsParams.toString();
}

// Between `Reset` and `Live` the server replays old output: whatever it asks
// for was answered, copied or rung the first time round.
let replaying = false;
// The shell has exited; Enter starts another.
let exited = false;
let ws = null;
let reconnectAttempts = 0;
// Stall timer for ?2026 synchronized output (see handleWsData).
let syncFlushTimer = null;
let bytesIn = 0;
// Throttle for the parent-activity ping (see pingParentActivity):
// PTY output arrives in bursts, and one ping per 250ms is enough for
// an embedding page that only shows a "there is new output" mark.
let lastActivityPing = 0;
let lastTitle = 'krust | terminal';
// Set once "Close tab" has asked for the shell to end.
let closing = false;
/** Run when a replay resets the terminal, and its mouse modes with it. */
export const resetHooks = [];

export function send(bytes) {
    if (ws && ws.readyState === 1) ws.send(bytes);
}

export function sendResize() {
    if (!ws || ws.readyState !== 1) return;
    // A collapsed frame has no size worth telling the shell about.
    if (!window.innerWidth || !window.innerHeight) return;
    const msg = { type: 'Resize', cols: gridCols, rows: gridRows, pixel_width: window.innerWidth, pixel_height: window.innerHeight };
    ws.send(JSON.stringify(msg));
}

// Route one inbound WebSocket payload. Control frames arrive as text;
// PTY output as binary.
function handleIncoming(data) {
    if (typeof data !== 'string') {
        handleWsData(data);
        return;
    }
    let type = null;
    try { type = JSON.parse(data).type; } catch (_) {}
    if (type === 'Reset') {
        // A replay follows, to be parsed from a blank terminal. The
        // app's modes go too, so any pointer capture ends here.
        replaying = true;
        resetHooks.forEach((hook) => hook());
        reset_terminal();
        scheduleRender();
    } else if (type === 'Live') {
        // A frame left open by the replay would hold the screen back.
        if (sync_pending()) flush_sync();
        drainOutput();
        replaying = false;
        scheduleRender();
    } else if (type === 'Exit') {
        exited = true;
        showStatus('shell exited - press Enter for a new one', true);
        if (closing) leave();
        closing = false;
    }
}

/** A link to terminal `id`, keeping the clipboard choice. */
export const terminalUrl = (id) =>
    '?s=' + encodeURIComponent(id) + (clipboardOptIn ? '' : '&clipboard=0');

export const newTerminalId = newId;

/** End this terminal's shell, then close its tab. */
export function closeTerminal() {
    if (exited) {
        leave();
    } else if (ws && ws.readyState === 1) {
        closing = true;
        ws.send(JSON.stringify({ type: 'Close' }));
    } else {
        showStatus("can't reach server");
    }
}

// Scripts may only close a tab a script opened. Otherwise move to the most
// recently used of the other terminals, or stay on the exit message.
function leave() {
    window.close();
    setTimeout(async () => {
        try {
            const list = await (await fetch('/sessions', { cache: 'no-store' })).json();
            const next = list.find((s) => s.id !== sid);
            if (next) location.replace(terminalUrl(next.id));
        } catch (_) {}
    }, 200);
}

// What parsing produced besides the screen: query replies, a bell, an
// OSC 52 copy. All of it is dropped while replaying.
function drainOutput() {
    const replies = callBytesExport(take_replies);
    const bell = take_bell() === 1;
    const b64 = callStringExport(take_clipboard);
    if (replaying) return;
    if (replies.length) send(replies);
    if (bell) flashBell();
    if (!b64) return;
    // A TUI shows its own "copied" message, so a dropped copy has to be
    // said out loud or the user pastes something else.
    if (!clipboardOptIn) {
        showStatus('app requested clipboard copy - reopen with ?clipboard=1');
        return;
    }
    try {
        const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
        copyToClipboard(new TextDecoder().decode(bytes));
    } catch (_) {
        // Not base64: nothing to copy.
    }
}

// The tab title: the app's `OSC 0`/`2`, else the folder from `OSC 7`.
function updateTitle() {
    let name = callStringExport(take_title);
    const cwd = callStringExport(take_cwd);
    if (!name && cwd) {
        name = cwd;
        try {
            const path = new URL(cwd).pathname.replace(/\/+$/, '');
            name = path.slice(path.lastIndexOf('/') + 1) || '/';
        } catch (_) {}
    }
    if (!name) return;
    lastTitle = name + ' | terminal';
    document.title = lastTitle;
}

function handleWsData(ev) {
    bytesIn += ev.byteLength;
    const data = new Uint8Array(ev);
    const ptr = alloc(data.length);
    new Uint8Array(mem.buffer, ptr, data.length).set(data);
    process_bytes(ptr, data.length);
    dealloc(ptr, data.length);
    drainOutput();
    updateTitle();
    scheduleRender();
    // ?2026 synchronized output: wasm holds a frame's bytes until its
    // end marker arrives so a render never lands mid-frame. If that
    // marker never comes, force-feed after 300 ms instead of freezing.
    if (sync_pending()) {
        // A frame ended in this chunk, so what is held now is a new one
        // with its own 300 ms.
        if (new TextDecoder().decode(data).includes('\x1b[?2026l')) {
            clearTimeout(syncFlushTimer);
            syncFlushTimer = null;
        }
        if (syncFlushTimer === null) {
            syncFlushTimer = setTimeout(() => {
                syncFlushTimer = null;
                flush_sync();
                drainOutput();
                updateTitle();
                console.log('krust sync stall flush');
                scheduleRender();
            }, 300);
        }
    } else if (syncFlushTimer !== null) {
        clearTimeout(syncFlushTimer);
        syncFlushTimer = null;
    }
    take_prompt_mark();
    updateScrollbar();
    pingParentActivity();
}

// Tell an embedding page that this session produced output. Used by
// Grit's tab bar to mark a terminal with unseen output; the throttle
// keeps a busy session (build logs, `top`) from flooding the parent,
// and the ping carries no payload the parent must trust — it is a
// "something happened since you last looked" hint, nothing more.
// No-op when the page is not framed (standalone krust usage).
function pingParentActivity() {
    if (window.parent === window) return;
    const now = performance.now();
    if (now - lastActivityPing < 250) return;
    lastActivityPing = now;
    let origin = '*';
    try { origin = new URL(document.referrer).origin; } catch (_) {}
    try {
        parent.postMessage({ type: 'krust:activity', bytes: bytesIn }, origin);
    } catch (_) {}
}

export function connect() {
    const socket = new WebSocket(buildWsUrl('/ws'));
    ws = socket;
    socket.binaryType = 'arraybuffer';
    socket.onopen = () => {
        reconnectAttempts = 0;
        // At once: the server lays its replay out at this size.
        sendResize();
    };
    socket.onmessage = (ev) => handleIncoming(ev.data);
    socket.onclose = () => {
        // An exited shell's session is gone; reconnecting would start a
        // new one behind the user's back. Nor may a socket already replaced
        // start a second one.
        if (exited || socket !== ws) return;
        const delay = Math.min(1000 * Math.pow(2, reconnectAttempts++), 8000);
        showStatus('reconnecting in ' + delay + 'ms');
        setTimeout(connect, delay);
    };
}

// What the user typed or pasted.
export function sendInput(data) {
    const bytes = typeof data === 'string' ? new TextEncoder().encode(data) : data;
    if (bytes.length === 0) return;
    if (exited) {
        if (bytes.length === 1 && bytes[0] === 13) {
            exited = false;
            showStatus('starting a new shell');
            connect();
        }
        return;
    }
    if (scroll_offset() > 0) doScrollBottom();
    dropSelection();
    send(bytes);
}

// Paste goes out as a single frame. WebSocket/TCP already provide flow
// control, so interposing a timer only costs time: the old 4 KB-per-16 ms
// throttle stretched a 1 MB paste to roughly four seconds. The wrapper
// (ESC[200~/ESC[201~) is applied by the wasm module when the app enabled
// bracketed paste, so embedded newlines are inserted literally.
export function sendPaste(text) {
    if (!text) return;
    sendInput(withString(text, (ptr, len) => callBytesExport(paste_bytes, ptr, len)));
}

// Focus in/out reports (DECSET 1004). Sent as ESC[I / ESC[O only when
// the running app asked for them; harmless otherwise.
function sendFocusReport(focused) {
    if (focus_reporting() === 1) send(new TextEncoder().encode(focused ? '\x1b[I' : '\x1b[O'));
}
window.addEventListener('blur', () => sendFocusReport(false));
window.addEventListener('focus', () => {
    document.title = lastTitle;
    sendFocusReport(true);
});
