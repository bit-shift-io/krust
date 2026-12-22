// The wasm module and the plumbing for calling it. Shared by every other script.

// Load raw WASM module directly via WebAssembly JS API. The import
// object is provided by krust_runtime.js (the hand-written "krust"
// FFI module); no wasm-bindgen glue is involved.
const wasm = await WebAssembly.instantiateStreaming(
    fetch('/pkg/terminal_client_bg.wasm'),
    window.KRUST_RUNTIME.imports
);
window.KRUST_RUNTIME.install(wasm.instance.exports.memory);
export const { init, set_renderer_mode, rebuild_webgl, process_bytes, take_replies, take_title, handle_resize, render, repaint,
        blink_tick, sync_pending, flush_sync,
        webgl_context_lost, reset_terminal,
        key_to_bytes, set_selection, selected_text, clear_selection,
        cell_has_text,
        scroll, scroll_to, scroll_to_bottom,
        scroll_offset, scrollback_len, is_alt_screen, grid_metrics,
        mouse_event, mouse_tracking, application_cursor,
        paste_bytes, focus_reporting, take_bell, hyperlink_at, take_clipboard,
        pointer_shape,
        take_cwd, take_prompt_mark,
        free_memory, free_string, free_result, alloc, dealloc } = wasm.instance.exports;

// WASM memory. Views are constructed fresh from mem.buffer on every
// use because the buffer detaches when WASM memory grows.
export const mem = wasm.instance.exports.memory;

// Exports return a boxed [data_ptr, data_len] pair (0 for none). Copy the
// data out, then free both it and the pair.
function takeResult(box, freeData) {
    if (box === 0) return new Uint8Array(0);
    const [ptr, len] = new Uint32Array(mem.buffer, box, 2);
    const bytes = new Uint8Array(mem.buffer, ptr, len).slice();
    freeData(ptr, len);
    free_result(box);
    return bytes;
}
export const callBytesExport = (fn, ...args) => takeResult(fn(...args), free_memory);
export const callStringExport = (fn, ...args) =>
    new TextDecoder().decode(takeResult(fn(...args), free_string));

// Call `fn` with a string copied into wasm memory as (ptr, len).
export function withString(text, fn) {
    const data = new TextEncoder().encode(text);
    const ptr = alloc(data.length);
    new Uint8Array(mem.buffer, ptr, data.length).set(data);
    try {
        return fn(ptr, data.length);
    } finally {
        dealloc(ptr, data.length);
    }
}
