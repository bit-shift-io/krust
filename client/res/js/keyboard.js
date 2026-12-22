// Keys, composed text and paste.

import {
    callBytesExport, callStringExport, withString, key_to_bytes, selected_text,
} from './wasm.js';
import { copyToClipboard } from './status.js';
import { canvas, gridCols, gridRows, select, dropSelection } from './screen.js';
import { sendInput, sendPaste } from './connection.js';
import { menuOpen } from './menu.js';

const isMac = navigator.platform.toUpperCase().indexOf('MAC') >= 0;

window.addEventListener('keydown', (e) => {
    // Composing (IME, dead keys, mobile keyboards): the text arrives
    // through the textarea.
    if (e.isComposing || e.keyCode === 229 || e.key === 'Dead') return;
    // AltGr reports Ctrl+Alt on Windows; the character it typed is all
    // that matters.
    const altGraph = e.getModifierState('AltGraph');
    const ctrl = e.ctrlKey && !altGraph;
    const alt = e.altKey && !altGraph;
    const command = isMac ? e.metaKey : ctrl;
    const letter = e.key.toLowerCase();

    // Paste is left to the browser: its `paste` event needs no
    // clipboard permission and works over plain http.
    if ((letter === 'v' && (ctrl || e.metaKey)) || (e.key === 'Insert' && e.shiftKey)) return;

    if (command && letter === 'c' && !alt) {
        const text = callStringExport(selected_text);
        // With Shift it is always ours, or Firefox opens its inspector.
        if (text || e.shiftKey) {
            e.preventDefault();
            copyToClipboard(text);
            return;
        }
    }

    if (command && e.shiftKey && letter === 'a') {
        e.preventDefault();
        dropSelection();
        select({ row: 0, col: 0 }, { row: gridRows - 1, col: gridCols - 1 });
        return;
    }

    if (isMac && e.metaKey && e.key === 'Enter' && !e.shiftKey && !alt) {
        e.preventDefault();
        sendInput('\x1b[13;5u');
        return;
    }

    // Empty for the keys the browser keeps.
    const bytes = withString(e.key, (ptr, len) =>
        callBytesExport(key_to_bytes, ptr, len, ctrl, alt, e.shiftKey, e.metaKey));
    if (bytes.length > 0) {
        e.preventDefault();
        sendInput(bytes);
    }
});

// Keys are handled above. What the browser composes (IME, dead keys,
// mobile keyboards) lands in the textarea instead.
const keyboard = document.getElementById('keyboard');
const focusKeyboard = () => keyboard.focus({ preventScroll: true });
function sendTyped() {
    const text = keyboard.value;
    keyboard.value = '';
    // Typing while the session menu is open is not for the shell.
    if (!menuOpen()) sendInput(text.replace(/\n/g, '\r'));
}
keyboard.addEventListener('input', (e) => { if (!e.isComposing) sendTyped(); });
keyboard.addEventListener('compositionend', sendTyped);
keyboard.addEventListener('beforeinput', (e) => {
    // Mobile keyboards report these as edits, not keys.
    const bytes = { deleteContentBackward: '\x7f', insertLineBreak: '\r' }[e.inputType];
    if (!bytes || e.isComposing) return;
    e.preventDefault();
    sendInput(bytes);
});
// A click moves focus to the page; take it back. This is also the tap
// that opens a mobile keyboard.
window.addEventListener('mouseup', (e) => { if (e.target === canvas) focusKeyboard(); });
window.addEventListener('focus', focusKeyboard);
// Not inside another page, which decides for itself what has focus.
if (window.parent === window) focusKeyboard();

window.addEventListener('paste', (e) => {
    const text = e.clipboardData ? e.clipboardData.getData('text') : '';
    e.preventDefault();
    sendPaste(text);
});
