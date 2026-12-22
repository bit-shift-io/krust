// The browser side of krust: a VT100 terminal compiled to raw WebAssembly.
//
// `core` holds everything that runs without a DOM (parser, selection,
// scrollback), `frame` tracks what changed on screen, `renderer` and `canvas`
// draw it with WebGL2 or Canvas 2D, and `exports` is the API the page calls.

#![allow(missing_docs)]

mod callbacks;
mod canvas;
mod color;
mod core;
mod cursor;
mod exports;
mod ffi;
mod frame;
mod graphics;
mod input;
mod links;
mod measure;
mod mouse;
mod query;
mod renderer;
mod selection;
mod state;
