// Mouse, touch and wheel: selection, links, scrolling and the app's reports.

import {
    callBytesExport, callStringExport, mouse_event, mouse_tracking, hyperlink_at,
    pointer_shape, cell_has_text, selected_text, application_cursor, scrollback_len,
} from './wasm.js';
import { showStatus, copyToClipboard } from './status.js';
import {
    canvas, frameHooks, cellH, gridRows, cellFromPoint, pointInGrid, scrollbarEl,
    doScroll, select, dropSelection,
} from './screen.js';
import { send, sendPaste, resetHooks } from './connection.js';
import { sessionMenu } from './menu.js';

// --- Mouse reporting --------------------------------------------------
// Whether the pointer belongs to the application is decided by the
// xterm mouse modes the app enabled (9 / 1000 / 1002 / 1003) — state
// that lives on the vt100 screen inside the wasm module and is
// updated as the app's output is parsed. The page keeps no copy: it
// asks `mouse_tracking()` on every decision and asks `mouse_event()`
// for the report bytes of every event, falling back to its own
// selection/scrolling behaviour when no bytes come back. That split
// mirrors xterm, which disables its selection service outright while
// a protocol is active and offers Shift as the way back to native
// selection.
const MOUSE_PRESS = 0, MOUSE_RELEASE = 1, MOUSE_MOTION = 2, MOUSE_WHEEL = 3;
const MOD_SHIFT = 1, MOD_ALT = 2, MOD_CTRL = 4;
let mousePhase = 'idle'; // 'capture' | 'select' | 'link' | 'idle'
let lastMotion = null;   // motion debounce: one report per cell/button/mods
let selAnchor = null;
let selDragging = false;
let selMoved = false;
resetHooks.push(() => {
    mousePhase = 'idle';
    lastMotion = null;
});

function mouseMods(e) {
    return (e.shiftKey ? MOD_SHIFT : 0) | (e.altKey ? MOD_ALT : 0) | (e.ctrlKey ? MOD_CTRL : 0);
}

// Held button from `e.buttons` (xterm derives the drag button the
// same way): 0/1/2 = left/middle/right, 3 = none.
function heldButton(e) {
    const b = e.buttons || 0;
    if (b & 1) return 0;
    if (b & 4) return 1;
    if (b & 2) return 2;
    return 3;
}

// Send one event to the app, if its protocol wants it.
function sendMouseEvent(kind, button, cell, e) {
    const bytes = callBytesExport(mouse_event, kind, button, cell.col + 1, cell.row + 1, mouseMods(e));
    if (bytes.length === 0) return;
    // A press/release/wheel at a cell invalidates the motion
    // debounce: the next move there carries new information.
    if (kind !== MOUSE_MOTION) lastMotion = null;
    send(bytes);
}

function sendMouseMotion(cell, e, button) {
    const mods = mouseMods(e);
    if (lastMotion && lastMotion.col === cell.col && lastMotion.row === cell.row &&
        lastMotion.button === button && lastMotion.mods === mods) return;
    lastMotion = { col: cell.col, row: cell.row, button, mods };
    sendMouseEvent(MOUSE_MOTION, button, cell, e);
}

// xterm: Shift held on press bypasses mouse reporting and selects
// natively instead (its mac option only affects macOS and defaults
// to off, so Shift is the whole story).
function forceNativeSelection(e) {
    return e.shiftKey;
}

// The link under the last left press, until it is released.
let pressedLink = null;

// Untrusted output can emit `javascript:` or `data:` links, which would
// run script here; only these schemes are ever opened.
function openableUrl(uri) {
    try {
        const parsed = new URL(uri);
        return ['http:', 'https:', 'mailto:'].includes(parsed.protocol) ? parsed.href : null;
    } catch (_) {
        return null;
    }
}

window.addEventListener('mousedown', (e) => {
    if (e.button > 2) return; // back/forward buttons: not reported, no selection
    if (scrollbarEl.contains(e.target)) return; // the scrollbar owns its own drag
    const cell = cellFromPoint(e.clientX, e.clientY);
    // A click on a link is krust's: it opens on release, and an app
    // with the mouse is not told, or it would open the link as well.
    // Shift is left for selecting.
    pressedLink = null;
    if (e.button === 0 && !e.shiftKey && pointInGrid(e.clientX, e.clientY)) {
        const url = openableUrl(callStringExport(hyperlink_at, cell.row, cell.col));
        if (url) pressedLink = { url, cell };
    }
    if (pressedLink && mouse_tracking() === 1) {
        e.preventDefault();
        mousePhase = 'link';
        dropSelection();
        return;
    }
    if (mouse_tracking() === 1 && !forceNativeSelection(e)) {
        e.preventDefault();
        mousePhase = 'capture';
        dropSelection(); // a click in the app dismisses any old highlight
        sendMouseEvent(MOUSE_PRESS, e.button, cell, e);
        return;
    }
    if (e.button !== 0) return;
    dropSelection();
    mousePhase = 'select';
    selDragging = true;
    selMoved = false;
    selAnchor = cell;
});

// Where the mouse last was over the terminal, so the pointer can follow
// Shift and the app's output while the mouse is still.
let lastPointer = null;

// First match wins: the shape the app asked for, a hand over a link,
// the arrow (or Shift's selection I-beam) while the app has the mouse,
// else the I-beam over glyphs only. The grid is centered and normally
// narrower than the window, so most of the surface is not terminal text
// at all: an I-beam over all of that reads as a broken page.
function cursorFor({ x, y, shift }) {
    const shape = callStringExport(pointer_shape);
    if (shape) return shape;
    if (!pointInGrid(x, y)) return '';
    const cell = cellFromPoint(x, y);
    if (callStringExport(hyperlink_at, cell.row, cell.col)) return 'pointer';
    if (mouse_tracking() === 1 && !shift) return '';
    return cell_has_text(cell.row, cell.col) === 1 ? 'text' : '';
}

function updateCursor() {
    if (lastPointer) canvas.style.cursor = cursorFor(lastPointer);
}
// Output can change what is under a still pointer.
frameHooks.push(updateCursor);
window.addEventListener('blur', () => {
    // The Shift key up goes elsewhere.
    if (!lastPointer) return;
    lastPointer.shift = false;
    updateCursor();
});

for (const type of ['keydown', 'keyup']) {
    window.addEventListener(type, (e) => {
        if (e.key !== 'Shift' || !lastPointer) return;
        lastPointer.shift = type === 'keydown';
        updateCursor();
    }, true);
}

window.addEventListener('mousemove', (e) => {
    // Hovering the session menu is not hovering the terminal; a drag
    // that wanders over it still is.
    if (mousePhase === 'idle' && sessionMenu.contains(e.target)) return;
    const cell = cellFromPoint(e.clientX, e.clientY);
    lastPointer = { x: e.clientX, y: e.clientY, shift: e.shiftKey };
    updateCursor();
    // Dragging off the link makes it an ordinary drag, so hand the app
    // the press it has not seen yet.
    if (mousePhase === 'link' && (cell.row !== pressedLink.cell.row || cell.col !== pressedLink.cell.col)) {
        mousePhase = 'capture';
        sendMouseEvent(MOUSE_PRESS, 0, pressedLink.cell, e);
        pressedLink = null;
    }
    if (mousePhase === 'link') return;
    if (mousePhase === 'capture') {
        // Report motion only while a button is actually held; the
        // protocol filter in wasm drops it if the app did not ask
        // for drag/hover reports.
        if (e.buttons) sendMouseMotion(cell, e, heldButton(e));
        return;
    }
    if (mousePhase === 'select') {
        if (!selAnchor) return;
        if (cell.row !== selAnchor.row || cell.col !== selAnchor.col) selMoved = true;
        if (selMoved) select(selAnchor, cell);
        return;
    }
    // Hover: reported only when the app enabled any-motion tracking
    // (1003); the wasm side drops it under every other protocol.
    if (mouse_tracking() === 1) sendMouseMotion(cell, e, 3);
});

window.addEventListener('mouseup', (e) => {
    if (pressedLink && e.button === 0) {
        const { url } = pressedLink;
        pressedLink = null;
        // A drag that selected text is not a click.
        if (!selMoved) window.open(url, '_blank', 'noopener,noreferrer');
        if (mousePhase === 'link') {
            mousePhase = 'idle';
            return;
        }
    }
    if (mousePhase === 'capture') {
        sendMouseEvent(MOUSE_RELEASE, e.button, cellFromPoint(e.clientX, e.clientY), e);
        // Keep capturing while other buttons are still held down.
        if (!e.buttons) mousePhase = 'idle';
        return;
    }
    if (e.button !== 0 || !selDragging) return;
    selDragging = false;
    mousePhase = 'idle';
    if (!selMoved) {
        dropSelection();
        selAnchor = null;
        return;
    }
    selMoved = false;
    const end = cellFromPoint(e.clientX, e.clientY);
    select(selAnchor, end);
    selAnchor = null;
    const text = callStringExport(selected_text);
    copyToClipboard(text);
});

// A right-click is reported to the app while a protocol is active, so
// keep the browser's context menu out of the way. Without a protocol
// the menu is harmless and stays.
window.addEventListener('contextmenu', (e) => {
    // Also a long press that is selecting.
    if (mouse_tracking() === 1 || finger?.mode === 'select') e.preventDefault();
});

window.addEventListener('auxclick', (e) => {
    if (e.button !== 1) return;
    e.preventDefault();
    // Middle press/release already went to the app as mouse reports.
    if (mouse_tracking() === 1) return;
    // Reading the clipboard is https/localhost only, and may be refused.
    if (!navigator.clipboard?.readText) {
        showStatus('paste here needs https or localhost - use Ctrl+Shift+V');
        return;
    }
    navigator.clipboard.readText().then(sendPaste).catch((err) => {
        console.warn('krust: clipboard read rejected', err);
        showStatus('paste failed - use Ctrl+Shift+V');
    });
});

// Touch: a swipe scrolls, a long press starts a selection.
const TOUCH_SLOP = 8;  // px a finger may wander and still be pressing
const LONG_PRESS_MS = 450;
let finger = null;     // { x, y, lastY, mode: 'press'|'swipe'|'select', anchor, timer }

function liftFinger() {
    clearTimeout(finger?.timer);
    finger = null;
}

// Fling: a swipe let go while still moving keeps scrolling and slows down.
const FLING_WINDOW_MS = 100;    // only the end of the swipe sets the speed
const FLING_MIN_SPEED = 0.3;    // px/ms below which the swipe just stops
const FLING_MAX_SPEED = 12;     // px/ms
const FLING_GAIN = 1.5;         // a flick goes further than the finger did
const FLING_FRICTION = 0.0015;  // per ms: speed falls to 1/e in ~670 ms
const FLING_STOP_SPEED = 0.02;  // px/ms
let fling = null;               // { id, speed, rem, cell, e }

function stopFling() {
    if (fling) cancelAnimationFrame(fling.id);
    fling = null;
}

// Scroll by whole rows; a negative count goes forward, as when swiping up.
function scrollRows(rows, cell, e) {
    if (mouse_tracking() !== 1 && scrollback_len() > 0) doScroll(rows);
    else turnWheel(-rows / (mouse_tracking() === 1 ? WHEEL_LINES_PER_REPORT : 1), cell, e);
}

function startFling(speed, cell, e) {
    stopFling();
    const state = { id: 0, speed, rem: 0, cell, e };
    let last = performance.now();
    const step = (now) => {
        const dt = Math.min(now - last, 50);
        last = now;
        state.rem += state.speed * dt;
        state.speed *= Math.exp(-FLING_FRICTION * dt);
        const rows = Math.trunc(state.rem / cellH);
        if (rows !== 0) {
            state.rem -= rows * cellH;
            scrollRows(rows, state.cell, state.e);
        }
        if (Math.abs(state.speed) < FLING_STOP_SPEED || document.hidden) {
            fling = null;
            return;
        }
        state.id = requestAnimationFrame(step);
    };
    state.id = requestAnimationFrame(step);
    fling = state;
}

window.addEventListener('touchstart', (e) => {
    stopFling();
    liftFinger();
    if (e.touches.length !== 1 || scrollbarEl.contains(e.target)) return;
    const { clientX: x, clientY: y } = e.touches[0];
    const pressed = { x, y, lastY: y, mode: 'press', samples: [] };
    pressed.timer = setTimeout(() => {
        pressed.mode = 'select';
        pressed.anchor = cellFromPoint(x, y);
        dropSelection();
        navigator.vibrate?.(20);
    }, LONG_PRESS_MS);
    finger = pressed;
}, { passive: true });

window.addEventListener('touchmove', (e) => {
    if (!finger || e.touches.length !== 1) return;
    const { clientX: x, clientY: y } = e.touches[0];
    if (finger.mode === 'press') {
        if (Math.hypot(x - finger.x, y - finger.y) < TOUCH_SLOP) return;
        clearTimeout(finger.timer);
        finger.mode = 'swipe';
    }
    e.preventDefault();
    const cell = cellFromPoint(x, y);
    if (finger.mode === 'select') {
        select(finger.anchor, cell);
        return;
    }
    const now = performance.now();
    finger.samples.push({ t: now, y });
    while (finger.samples.length > 1 && now - finger.samples[0].t > FLING_WINDOW_MS) finger.samples.shift();
    // The text follows the finger: down goes back in history.
    const rows = Math.trunc((y - finger.lastY) / cellH);
    if (rows === 0) return;
    finger.lastY += rows * cellH;
    scrollRows(rows, cell, e);
}, { passive: false });

window.addEventListener('touchend', (e) => {
    if (finger?.mode === 'select') {
        // No emulated click, which would clear what was just selected.
        e.preventDefault();
        copyToClipboard(callStringExport(selected_text));
    } else if (finger?.mode === 'swipe') {
        const now = performance.now();
        const s = finger.samples;
        const first = s[0], end = s[s.length - 1];
        // A finger that paused before lifting leaves nothing to carry on.
        if (end && first !== end && now - end.t < FLING_WINDOW_MS) {
            const speed = FLING_GAIN * (end.y - first.y) / (end.t - first.t);
            if (Math.abs(speed) >= FLING_MIN_SPEED) {
                const clamped = Math.sign(speed) * Math.min(Math.abs(speed), FLING_MAX_SPEED);
                startFling(clamped, cellFromPoint(finger.x, end.y), e);
            }
        }
    }
    liftFinger();
}, { passive: false });
window.addEventListener('touchcancel', () => {
    stopFling();
    liftFinger();
});

// Wheel deltas are not one-event-per-notch everywhere: clicky mice send a
// single event per detent, but high-resolution wheels and trackpads send a
// burst of small-delta events for the same physical rotation. A terminal
// app scrolls 3 lines per button-64/65 report, so forwarding every event
// verbatim turns one notch into a screenful on those devices. Accumulate
// deltas into *detents* and emit one report per whole detent, carrying the
// fractional remainder into the next event so slow scrolling still
// advances one report at a time.
//
// Detents, not cell heights: measuring the delta against the cell height
// made the scroll rate a function of the font — Chrome's 100px wheel unit
// is ~6 cells tall, so one notch scrolled ~6 lines instead of 3. Detents
// come from the browser's own units, so a notch is a notch at any size.
const WHEEL_LINES_PER_REPORT = 3;
const WHEEL_PIXELS_PER_DETENT = 100;
const WHEEL_MAX_REPORTS = 5;
let wheelAccDetents = 0;

function wheelDetents(e) {
    if (e.deltaMode === 1) return e.deltaY / WHEEL_LINES_PER_REPORT;      // DOM_DELTA_LINE
    if (e.deltaMode === 2) return e.deltaY * gridRows / WHEEL_LINES_PER_REPORT; // DOM_DELTA_PAGE
    return e.deltaY / WHEEL_PIXELS_PER_DETENT;                              // DOM_DELTA_PIXEL
}

// Act on a turn of the wheel over `cell`; negative is up.
function turnWheel(detents, cell, e) {
    wheelAccDetents += detents;
    wheelAccDetents = Math.max(-WHEEL_MAX_REPORTS, Math.min(WHEEL_MAX_REPORTS, wheelAccDetents));
    const reports = Math.trunc(wheelAccDetents);
    if (reports === 0) return;
    wheelAccDetents -= reports;
    if (mouse_tracking() === 1) {
        // The app asked for the pointer: one button-64/65 report per
        // detent. The wasm side drops wheel reports under protocols
        // that do not want them (X10).
        const dir = reports < 0 ? 0 : 1; // 0 = up, 1 = down
        for (let i = 0; i < Math.abs(reports); i++) {
            sendMouseEvent(MOUSE_WHEEL, dir, cell, e);
        }
        return;
    }
    if (scrollback_len() > 0) {
        // No protocol: scroll our own scrollback, the way xterm
        // scrolls its viewport. Positive delta = back in history.
        doScroll(-reports * WHEEL_LINES_PER_REPORT);
        return;
    }
    // Nothing to scroll locally (a full-screen app that did not opt
    // into mouse reporting): turn the wheel into arrow keys, exactly
    // as xterm does — DECCKM picks the application-cursor form.
    const arrow = (application_cursor() === 1 ? '\x1bO' : '\x1b[') + (reports < 0 ? 'A' : 'B');
    send(new TextEncoder().encode(arrow.repeat(Math.abs(reports))));
}

window.addEventListener('wheel', (e) => {
    if (e.ctrlKey) return; // zoom (or a pinch) is the browser's
    e.preventDefault();
    turnWheel(wheelDetents(e), cellFromPoint(e.clientX, e.clientY), e);
}, { passive: false });
