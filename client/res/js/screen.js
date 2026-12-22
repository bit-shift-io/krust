// The canvas: fitting the grid to it, drawing, the scrollbar and the selection.

import {
    callStringExport, withString, init, set_renderer_mode, rebuild_webgl,
    handle_resize, render, repaint, blink_tick, webgl_context_lost, set_selection,
    clear_selection, scroll, scroll_to, scroll_to_bottom, scroll_offset,
    scrollback_len, is_alt_screen, grid_metrics,
} from './wasm.js';
import { showStatus, reportRenderError } from './status.js';

export const canvas = document.getElementById('terminal-canvas');
/** Run after each frame drawn for new output. */
export const frameHooks = [];

let cellW = 8;
export let cellH = 18;
export let gridCols = 80;
export let gridRows = 24;
let gridX = 0;
let gridY = 0;

let scrollbarVisible = false;

// `window.devicePixelRatio` already folds in browser zoom (a 120% zoom
// makes a 1x display report 1.2), and the wasm module reads the same
// value. Do not clamp it here: the canvas backing store and the grid
// fit have to be derived from the same number, or a clamped buffer with
// an unclamped fit lays the grid out wider than the canvas.
const devicePixelRatio = () => Math.max(1, window.devicePixelRatio || 1);

export function fit() {
    // A frame collapsed to nothing would otherwise shrink the shell to 2x2.
    if (!window.innerWidth || !window.innerHeight) return;
    const dpr = devicePixelRatio();
    canvas.width = Math.round(window.innerWidth * dpr);
    canvas.height = Math.round(window.innerHeight * dpr);
    canvas.style.width = window.innerWidth + 'px';
    canvas.style.height = window.innerHeight + 'px';
    handle_resize(window.innerWidth, window.innerHeight);
    syncGrid();
}

// Pull the fitted grid size, centered origin, and cell pitch back from
// the wasm module, which owns the fit so the renderers and the PTY
// agree. The cell pitch is pulled here too, on every fit, instead of
// being cached from `init()`: `handle_resize` re-measures and re-snaps
// it to whole device pixels, so a stale cache maps clicks to the wrong
// column/row as soon as the font resolves, the window resizes, or the
// dpr changes.
function syncGrid() {
    const raw = callStringExport(grid_metrics);
    if (!raw) return;
    const m = JSON.parse(raw);
    gridRows = m.rows;
    gridCols = m.cols;
    gridX = m.x;
    gridY = m.y;
    if (m.cw > 0) cellW = m.cw;
    if (m.ch > 0) cellH = m.ch;
}

export function cellFromPoint(px, py) {
    const rect = canvas.getBoundingClientRect();
    const col = Math.max(0, Math.min(gridCols - 1, Math.floor((px - rect.left - gridX) / cellW)));
    const row = Math.max(0, Math.min(gridRows - 1, Math.floor((py - rect.top - gridY) / cellH)));
    return { row, col };
}

// Whether a point is actually inside the grid rectangle. `cellFromPoint`
// deliberately clamps out-of-range points to the nearest cell so a drag
// that runs past the edge extends the selection to the last cell; the
// grid is also centered in a canvas that is usually wider and taller
// than it, so most of the surface is outside the grid entirely. That is
// the wrong answer for the cursor, which has to distinguish "over a
// text cell" from "over the margin".
export function pointInGrid(px, py) {
    const rect = canvas.getBoundingClientRect();
    const x = px - rect.left - gridX;
    const y = py - rect.top - gridY;
    return x >= 0 && y >= 0 && x < gridCols * cellW && y < gridRows * cellH;
}

// Render loop for frame coalescing
let renderScheduled = false;
// When `renderScheduled` last flipped; the blink interval uses this to
// catch a rAF that the browser throttled or dropped entirely (see below).
let lastScheduleAt = 0;
export function scheduleRender() {
    // Browsers suspend requestAnimationFrame for hidden tabs, so a
    // frame scheduled while hidden paints long after the fact, for
    // nothing. Skip it: the focus/visibilitychange handlers already
    // do a full repaint on the way back. Staying out of the way also
    // leaves the main thread free to drain the WebSocket, and a
    // client that drains promptly is what keeps the server from
    // dropping frames on it.
    if (document.hidden) return;
    if (!renderScheduled) {
        renderScheduled = true;
        lastScheduleAt = performance.now();
        requestAnimationFrame(() => {
            renderScheduled = false;
            try { repaintChecked(); } catch (e) { reportRenderError(e); }
            // Output can change what is under a still pointer.
            try { frameHooks.forEach((hook) => hook()); } catch (_) {}
        });
    }
}

// Repaint, but only after making sure there is a context to paint into.
// A WebGL context can go away with no involvement from the page at all —
// an iframe whose host put it in a `display: none` container, or a GPU
// process that got recycled — and repainting into a lost context is a
// silent no-op. Without this check the screen keeps its last painted
// frame forever while the grid moves on, which looks like a frozen
// terminal, and `webglcontextrestored` may never arrive to rescue it.
function repaintChecked() {
    try {
        if (webgl_context_lost() === 1) rebuild_webgl();
    } catch (e) { reportRenderError(e); }
    try { render(); } catch (e) { reportRenderError(e); }
}

// Recover from WebGL context loss (Firefox drops the context while the
// tab is hidden). `preventDefault()` opts into the browser restoring
// the context; without it the context is lost permanently and the
// terminal freezes as a blank canvas until reload. On restore, the
// browser has invalidated every GL object krust holds, so the whole
// WebGL2 renderer (program, buffers, glyph atlas) must be rebuilt
// before the next frame can paint anything.
canvas.addEventListener('webglcontextlost', (e) => {
    e.preventDefault();
    try { repaint(); } catch (_) {}
});
canvas.addEventListener('webglcontextrestored', () => {
    try { rebuild_webgl(); } catch (_) {}
    try { fit(); } catch (_) {}
});

// Full repaint of everything when the tab comes back. `repaint` is a
// complete redraw from the parser state rather than a diff — which is what we want after a stretch
// where nothing was drawn. Rebuild the renderer first if the WebGL
// context was dropped while hidden: painting into a lost context is a
// silent no-op, so without this the tab can come back blank.
function repaintOnReturn() {
    try { rebuild_webgl(); } catch (e) { reportRenderError(e); }
    try { repaint(); } catch (e) { reportRenderError(e); }
    // Also force another repaint shortly after in case of timing issues
    setTimeout(() => {
        try { repaint(); } catch (e) { reportRenderError(e); }
    }, 50);
    setTimeout(() => {
        try { repaint(); } catch (e) { reportRenderError(e); }
    }, 150);
}

// Visual bell: a brief brightness flash when the app rings BEL (0x07)
// or sends the visual-bell escape. No audio by default — browsers
// block autoplay and an uninvited beep is worse than silence.
let bellTimer = null;
export function flashBell() {
    canvas.classList.remove('bell');
    void canvas.offsetWidth; // restart the animation on rapid bells
    canvas.classList.add('bell');
    if (bellTimer) clearTimeout(bellTimer);
    bellTimer = setTimeout(() => {
        canvas.classList.remove('bell');
        bellTimer = null;
    }, 200);
}

window.addEventListener('focus', () => {
    fit();
    repaintOnReturn();
});

document.addEventListener('visibilitychange', () => {
    if (!document.hidden) {
        fit();
        repaintOnReturn();
    }
});
if ('IntersectionObserver' in window) {
    const observer = new IntersectionObserver((entries) => {
        const entry = entries[entries.length - 1];
        if (entry.isIntersecting && entry.intersectionRatio > 0) {
            fit();
            repaintOnReturn();
        }
    }, { threshold: 0 });
    observer.observe(canvas);
}
setInterval(() => {
    if (!document.hidden) {
        // Flip the DECSCUSR blink phase (no-op unless the app chose
        // a blinking cursor style), then repaint the frame.
        try { blink_tick(); repaintChecked(); } catch (e) { reportRenderError(e); }
        // If a frame was scheduled but its rAF has not fired within
        // well over an interval, the browser dropped or throttled the
        // callback (rAF can stall under frame-rate limiting while the
        // tab stays visible). Run the coalesced repaint here instead —
        // otherwise `renderScheduled` stays set and every future
        // scheduleRender() early-returns, wedging the screen on its
        // last painted frame.
        if (renderScheduled && performance.now() - lastScheduleAt > 400) {
            renderScheduled = false;
            // Clearing the flag above only helps if this repaint can
            // actually draw: a context lost while the frame was not
            // being drawn must be rebuilt first, or the flag is cleared
            // with nothing painted and the screen stays as it was.
            try { repaintChecked(); } catch (e) { reportRenderError(e); }
        }
    }
}, 500);

export const scrollbarEl = document.getElementById('scrollbar');
const scrollbarThumb = document.getElementById('scrollbar-thumb');

export function updateScrollbar() {
    const max = scrollback_len();
    const cur = scroll_offset();
    const total = max + gridRows;
    const viewport = gridRows;
    const thumbH = Math.max(24, viewport / total * 100);
    const trackH = 100 - thumbH;
    const pos = cur === 0 ? 100 - thumbH : (total - viewport - cur) / (total - viewport) * trackH;
    scrollbarThumb.style.height = thumbH + '%';
    scrollbarThumb.style.top = pos + '%';
    scrollbarEl.style.height = 'calc(100% - 2px)';
    // Only offer the scrollbar when there is genuinely something to
    // scroll to, and never while a full-screen TUI owns the alternate
    // screen — those apps manage their own scrolling. (vt100 also builds
    // the alternate grid with zero scrollback, so `max` is already 0
    // there; the explicit check keeps the intent readable and holds if
    // that ever changes.)
    const scrollable = max > 0 && !is_alt_screen();
    if (scrollable !== scrollbarVisible) {
        scrollbarVisible = scrollable;
        scrollbarEl.classList.toggle('hidden', !scrollable);
        if (!scrollable) {
            document.body.classList.remove('scrolling');
            clearTimeout(scrollbarEl._hideTimer);
        }
    }
}

function showScrollbarTemporarily() {
    if (!scrollbarVisible) return;
    document.body.classList.add('scrolling');
    clearTimeout(scrollbarEl._hideTimer);
    scrollbarEl._hideTimer = setTimeout(() => {
        document.body.classList.remove('scrolling');
    }, 1500);
}

export function doScroll(delta) {
    scroll(delta);
    updateScrollbar();
    showScrollbarTemporarily();
}

export function doScrollTo(offset) {
    scroll_to(offset);
    updateScrollbar();
    showScrollbarTemporarily();
}

export function doScrollBottom() {
    scroll_to_bottom();
    updateScrollbar();
}

scrollbarEl.addEventListener('wheel', (e) => {
    e.stopPropagation();
}, { passive: false });

scrollbarEl.addEventListener('mousedown', (e) => {
    e.preventDefault();
    const track = scrollbarEl.getBoundingClientRect();
    const max = scrollback_len();
    const frac = 1 - (e.clientY - track.top) / track.height;
    const offset = max > 0 ? Math.round(frac * max) : 0;
    doScrollTo(offset);
    const onMove = (ev) => {
        const f = 1 - (ev.clientY - track.top) / track.height;
        doScrollTo(max > 0 ? Math.round(f * max) : 0);
    };
    const onUp = () => {
        window.removeEventListener('mousemove', onMove);
        window.removeEventListener('mouseup', onUp);
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
});

// Whether there may be a selection to clear (clearing redraws).
let selected = false;
export function select(from, to) {
    set_selection(from.row, from.col, to.row, to.col);
    selected = true;
    render();
}
// Also before starting a new one: the same start cell would otherwise
// extend the old selection from the text first picked there.
export function dropSelection() {
    if (selected) clear_selection();
    selected = false;
}

/** Create the terminal on the canvas and fit it to the window. */
export function startTerminal() {
    // Cell dimensions are measured fresh on every visit. A cached value
    // keyed only on DPR can be stale (fonts load lazily, render settings
    // change) and a stale cell size puts both the grid layout and the
    // mouse cell mapping off on every future visit at the same DPR.

    const rParam = new URLSearchParams(location.search).get('r');
    set_renderer_mode(rParam === 'gl' ? 1 : rParam === '2d' ? 2 : 0);

    const config = withString('terminal-canvas', (ptr, len) => callStringExport(init, ptr, len, 0, 0));
    const rendererName = config ? JSON.parse(config).renderer : null;

    fit();
    updateScrollbar();
    showStatus('krust terminal' + (rendererName ? ' (' + (rendererName === 'gl' ? 'GL' : '2D') + ')' : ''));
}
