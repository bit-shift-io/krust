// The terminal on its canvas: the pure [`Core`] plus the surface it is drawn
// on, either WebGL2 (primary) or Canvas 2D.

use std::cell::RefCell;

use crate::canvas;
use crate::color::{default_bg, default_fg, palette_version};
use crate::core::{Core, DEFAULT_COLS, DEFAULT_ROWS};
use crate::ffi::{self, JsHandle};
use crate::frame::Frame;
use crate::measure::{measure_cell_dimensions_scratch, Layout};
use crate::renderer::WebGL2Renderer;

/// Renderer selection override, set from JS before `init()` via
/// `set_renderer_mode`. 0 = auto (WebGL2 first, Canvas 2D fallback),
/// 1 = force WebGL2 (error if unavailable), 2 = force Canvas 2D.
pub static RENDERER_MODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

enum Surface {
    Gl(Box<WebGL2Renderer>),
    Canvas(JsHandle),
}

/// What a draw depends on besides the cells.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    layout: Layout,
    size: (u32, u32),
    palette: u64,
}

pub(crate) struct TerminalState {
    pub(crate) core: Core,
    pub(crate) layout: Layout,
    surface: Surface,
    canvas: JsHandle,
    canvas_id: String,
    /// Cell size in CSS pixels as the font measured, before snapping.
    measured: (f64, f64),
    /// The GL context was lost, so the renderer's objects are gone.
    gl_stale: bool,
    /// What the canvas holds, so that only changes are drawn.
    shown: Option<(Look, Frame)>,
}

impl TerminalState {
    pub(crate) fn new(canvas_id: &str, cached: Option<(f64, f64)>) -> Result<Self, String> {
        let win = ffi::window();
        let doc = if win != 0 {
            ffi::window_document(win)
        } else {
            0
        };
        let canvas = if doc != 0 {
            ffi::document_get_element_by_id(doc, canvas_id)
        } else {
            0
        };
        if canvas == 0 {
            return Err(format!("canvas '#{canvas_id}' not found"));
        }

        // Measured on a scratch canvas: asking the real one for a 2D context
        // would rule out WebGL2.
        let measured = cached
            .filter(|(w, h)| *w > 0.0 && *h > 0.0)
            .or_else(measure_cell_dimensions_scratch)
            .unwrap_or((14.0, 20.0));
        let dpr = ffi::window_dpr(win);
        let css = (
            ffi::element_offset_width(canvas),
            ffi::element_offset_height(canvas),
        );
        let layout = if css.0 > 0.0 && css.1 > 0.0 {
            Layout::fit(
                measured,
                dpr,
                (css.0 * dpr).round() as i64,
                (css.1 * dpr).round() as i64,
            )
        } else {
            let mut layout = Layout::fit(measured, dpr, 0, 0);
            (layout.rows, layout.cols) = (DEFAULT_ROWS, DEFAULT_COLS);
            layout
        };

        // `?r=gl`/`?r=2d` (via set_renderer_mode) force one renderer.
        let mode = RENDERER_MODE.load(std::sync::atomic::Ordering::Relaxed);
        let mut surface = None;
        if mode != 2 {
            match WebGL2Renderer::new(canvas_id, &layout) {
                Ok(w) => surface = Some(Surface::Gl(Box::new(w))),
                Err(e) if mode == 1 => return Err(format!("r=gl: WebGL2 unavailable: {e}")),
                Err(e) => ffi::console_log(&format!(
                    "KRUST: WebGL2 unavailable, falling back to Canvas 2D: {e}"
                )),
            }
        }
        let surface = match surface {
            Some(surface) => surface,
            None => {
                let ctx = ffi::canvas_get_2d(canvas);
                if ctx == 0 {
                    return Err("no rendering context available".to_string());
                }
                Surface::Canvas(ctx)
            }
        };

        Ok(Self {
            core: Core::new(layout.rows, layout.cols),
            layout,
            surface,
            canvas,
            canvas_id: canvas_id.to_string(),
            measured,
            gl_stale: false,
            shown: None,
        })
    }

    /// Short name of the active renderer: `"gl"` or `"2d"`.
    pub(crate) fn renderer_name(&self) -> &'static str {
        match self.surface {
            Surface::Gl(_) => "gl",
            Surface::Canvas(_) => "2d",
        }
    }

    pub(crate) fn canvas_id(&self) -> &str {
        &self.canvas_id
    }

    /// Draw what changed in the current view since the last draw.
    pub(crate) fn render(&mut self) -> Result<(), String> {
        if let Surface::Gl(w) = &self.surface {
            if w.is_lost() {
                self.gl_stale = true;
                return Ok(());
            }
            if self.gl_stale {
                self.rebuild_webgl()?;
            }
        }
        let frame = Frame::capture(&self.core);
        let (fg, bg) = (default_fg(), default_bg());
        let size = (
            ffi::canvas_width(self.canvas),
            ffi::canvas_height(self.canvas),
        );
        let look = Look {
            layout: self.layout,
            size,
            palette: palette_version(),
        };
        let shown = self.shown.take().filter(|s| s.0 == look).map(|s| s.1);
        let complete = match &mut self.surface {
            _ if shown.as_ref() == Some(&frame) => true,
            Surface::Gl(w) => w.draw(&frame, &self.layout, size, fg, bg),
            Surface::Canvas(ctx) => {
                canvas::paint(*ctx, &frame, shown.as_ref(), &self.layout, size, fg, bg);
                true
            }
        };
        self.shown = complete.then_some((look, frame));
        Ok(())
    }

    /// Forget what the canvas holds, so the next draw is a full one.
    pub(crate) fn invalidate(&mut self) {
        self.shown = None;
    }

    /// Fit the grid to a `width` x `height` CSS pixel canvas at the current
    /// device pixel ratio. The caller renders.
    pub(crate) fn resize(&mut self, width: i32, height: i32) {
        let dpr = ffi::window_dpr(ffi::window());
        // Round, don't truncate: the buffer and the fit have to agree to the
        // pixel or the grid's margins end up lopsided.
        let w = (f64::from(width) * dpr).round();
        let h = (f64::from(height) * dpr).round();
        // Setting the size clears the canvas, even to what it already is.
        if (
            ffi::canvas_width(self.canvas),
            ffi::canvas_height(self.canvas),
        ) != (w as u32, h as u32)
        {
            ffi::canvas_set_width(self.canvas, w as u32);
            ffi::canvas_set_height(self.canvas, h as u32);
            self.invalidate();
        }
        self.layout = Layout::fit(self.measured, dpr, w as i64, h as i64);
        self.core.resize(self.layout.rows, self.layout.cols);
        if let Surface::Gl(gl) = &mut self.surface {
            if let Err(e) = gl.set_layout(&self.layout) {
                ffi::console_log(&format!("KRUST: glyph atlas rebuild failed: {e}"));
            }
        }
    }

    pub(crate) fn webgl_is_lost(&self) -> bool {
        matches!(&self.surface, Surface::Gl(w) if w.is_lost())
    }

    /// Replace the WebGL2 renderer, freeing the old one's objects. Needed
    /// after the browser restores a lost context.
    pub(crate) fn rebuild_webgl(&mut self) -> Result<(), String> {
        let Surface::Gl(old) = &mut self.surface else {
            return Ok(());
        };
        if old.is_lost() {
            self.gl_stale = true;
            return Err("context still lost".to_string());
        }
        let fresh = WebGL2Renderer::new(&self.canvas_id, &self.layout)?;
        std::mem::replace(old, Box::new(fresh)).destroy();
        self.gl_stale = false;
        self.invalidate();
        Ok(())
    }
}

thread_local! {
    /// Global terminal state, initialized once by `init`.
    pub(crate) static TERM_STATE: RefCell<Option<TerminalState>> =
        const { RefCell::new(None) };
}
