// The terminal page: start the terminal, connect it, listen for input.

import { startTerminal, fit, updateScrollbar } from './screen.js';
import { connect, sendResize } from './connection.js';
import './menu.js';
import './keyboard.js';
import './pointer.js';

startTerminal();

const refit = () => { fit(); sendResize(); updateScrollbar(); };
window.addEventListener('resize', refit);
// Moving to another monitor changes the pixel ratio without a resize.
function watchPixelRatio() {
    matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`)
        .addEventListener('change', () => { refit(); watchPixelRatio(); }, { once: true });
}
watchPixelRatio();

connect();
