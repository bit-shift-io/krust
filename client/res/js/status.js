// Messages to the user: the status toast, clipboard writes (which report
// through it) and errors on the console.

const status = document.getElementById('status');

let statusTimeout = null;
export function showStatus(message, stay = false) {
    status.textContent = message;
    status.style.display = 'block';
    status.style.opacity = '1';
    if (statusTimeout) clearTimeout(statusTimeout);
    if (stay) return;
    statusTimeout = setTimeout(() => {
        status.style.opacity = '0';
    }, 4000);
}

// Write text to the system clipboard and say what happened.
//
// `navigator.clipboard.writeText` returns a promise that REJECTS rather
// than throwing, so calling it bare inside a try/catch swallows the
// failure entirely: the "copied" toast fired, the clipboard still held
// whatever was there before, and the paste produced text from some
// other source. Every copy path routes through here so a rejection is
// reported instead of looked like a working copy.
//
// Rejections are the normal case in a real deployment and they are
// never the user's fault: the document must be focused for the
// clipboard to be writable, and krust is embedded in an iframe by the
// Grit UI, so a background tab or an unfocused iframe rejects every
// write. The reason is logged so it is diagnosable from the console.
export function copyToClipboard(text) {
    if (!text) return;
    // The Clipboard API is secure-context only, so reaching krust over
    // plain http on a LAN IP leaves `navigator.clipboard` undefined.
    // Without this guard every write throws a TypeError that the old
    // bare try/catch swallowed.
    if (!navigator.clipboard || !navigator.clipboard.writeText) {
        showStatus('copy unavailable - open krust over https or localhost');
        return;
    }
    navigator.clipboard.writeText(text).then(
        () => showStatus('copied ' + text.length + ' chars'),
        (err) => {
            console.warn('krust: clipboard write rejected', err);
            showStatus('copy failed: ' + ((err && err.name) || 'not permitted') +
                ' - click the page first, then Ctrl+C');
        }
    );
}

// A swallowed wasm exception inside a render call used to leave the
// framebuffer presenting its last good frame while the grid moved on,
// with nothing on the console. Log any such failure to console.
export function reportRenderError(e) {
    const msg = e && e.message ? e.message : String(e);
    // Skip extension-related errors
    if (typeof msg === 'string' && (msg.includes('dispatchEvent') || msg.includes('moz-extension') || msg.includes('chrome-extension'))) {
        return;
    }
    console.error('krust render error', msg);
}
window.addEventListener('error', (e) => {
    const msg = e && e.message ? e.message : String(e);
    // Ignore cross-origin errors from extensions
    if (e && (e.filename && (e.filename.startsWith('moz-extension://') || e.filename.startsWith('chrome-extension://')))) {
        return;
    }
    reportRenderError(msg);
});
window.addEventListener('unhandledrejection', (e) => {
    const reason = e && e.reason ? e.reason : '';
    const msg = 'unhandled rejection: ' + String(reason);
    if (typeof reason === 'object' && reason && reason.stack && reason.stack.includes('extension://')) return;
    if (String(reason).includes('extension://') || String(reason).includes('moz-extension')) return;
    reportRenderError(msg);
});
