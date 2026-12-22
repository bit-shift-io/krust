// Canvas 2D drawing of a frame.

use crate::cursor::strip_rect;
use crate::ffi::{self, JsHandle};
use crate::frame::{decorations, Frame};
use crate::graphics::graphic_cell_rects;
use crate::measure::{css_color, Layout, FONT_STACKS};

fn fill(ctx: JsHandle, rgb: u32, (x, y, w, h): (f64, f64, f64, f64)) {
    ffi::ctx_set_fill_style(ctx, &css_color(rgb));
    ffi::ctx_fill_rect(ctx, x, y, w, h);
}

/// Paint the frame onto a canvas of `size` device pixels.
pub(crate) fn paint(
    ctx: JsHandle,
    frame: &Frame,
    layout: &Layout,
    size: (u32, u32),
    default_fg: u32,
    default_bg: u32,
) {
    let dpr = layout.dpr;
    let (cw, ch) = layout.css_cell();
    let (ox, oy) = layout.css_origin();
    ffi::ctx_set_transform(ctx, dpr, 0.0, 0.0, dpr, 0.0, 0.0);
    let (w, h) = (f64::from(size.0) / dpr, f64::from(size.1) / dpr);
    fill(ctx, default_bg, (0.0, 0.0, w, h));
    ffi::ctx_set_text_baseline(ctx, "middle");
    let mut font = None;

    for (r, row) in frame.rows.iter().enumerate() {
        let y = oy + r as f64 * ch;
        let cell_box =
            |col: u16, cols: u16| (ox + f64::from(col) * cw, y, f64::from(cols) * cw, ch);

        // Backgrounds first, so a glyph is never cut by its neighbour's.
        for (col, style) in row.styles(default_fg, default_bg) {
            if style.bg != default_bg {
                fill(ctx, style.bg, cell_box(col, style.cols));
            }
        }
        for (col, style) in row.styles(default_fg, default_bg) {
            let rect = cell_box(col, style.cols);
            let (x, y, w, h) = rect;
            if let Some(c) = style.text.chars().next() {
                if let Some(rects) = graphic_cell_rects(c, x, y, w, h, 1.0) {
                    ffi::ctx_set_fill_style(ctx, &css_color(style.fg));
                    for (x, y, w, h, alpha) in rects.iter().copied() {
                        ffi::ctx_set_global_alpha(ctx, alpha);
                        ffi::ctx_fill_rect(ctx, x, y, w, h);
                    }
                    ffi::ctx_set_global_alpha(ctx, 1.0);
                } else {
                    if font != Some(style.font) {
                        font = Some(style.font);
                        ffi::ctx_set_font(ctx, FONT_STACKS[usize::from(style.font)]);
                    }
                    ffi::ctx_set_fill_style(ctx, &css_color(style.fg));
                    ffi::ctx_fill_text(ctx, style.text, x, y + h * 0.5);
                }
            }
            for line in decorations(&style, rect, 1.0) {
                fill(ctx, style.fg, line);
            }
            if let Some(strip) = style
                .cursor_strip
                .and_then(|shape| strip_rect(shape, x, y, w, h))
            {
                fill(ctx, style.fg, strip);
            }
        }
    }
}
