// WebGL2 renderer: instanced quads over an RGBA glyph atlas.
//
// Three passes, each from its own instance buffer:
//   background  flat quads (mode 0)
//   text        glyph quads blended over their background, plus flat geometry
//               for box-drawing and block characters (mode 1)
//   decoration  underline, strike-through and cursor strips, on top (mode 0)

use std::collections::HashMap;

use crate::cursor::strip_rect;
use crate::ffi::{self, JsHandle};
use crate::frame::{decorations, Frame, Row};
use crate::graphics::graphic_cell_rects;
use crate::measure::Layout;
#[cfg(target_arch = "wasm32")]
use crate::measure::{FONT_FAMILIES, FONT_SIZE_CSS};

// --- WebGL2 constants (the "krust" JS runtime mirrors the browser values) ---
const VERTEX_SHADER_KIND: u32 = 0x8B31;
const FRAGMENT_SHADER_KIND: u32 = 0x8B30;
const COMPILE_STATUS: u32 = 0x8B81;
const LINK_STATUS: u32 = 0x8B82;
const ARRAY_BUFFER: u32 = 0x8892;
const STATIC_DRAW: u32 = 0x88E4;
const DYNAMIC_DRAW: u32 = 0x88E8;
const FLOAT: u32 = 0x1406;
const TEXTURE0: u32 = 0x84C0;
const TEXTURE_2D: u32 = 0x0DE1;
const TEXTURE_MIN_FILTER: u32 = 0x2801;
const TEXTURE_MAG_FILTER: u32 = 0x2800;
const TEXTURE_WRAP_S: u32 = 0x2802;
const TEXTURE_WRAP_T: u32 = 0x2803;
const NEAREST: i32 = 0x2600;
const CLAMP_TO_EDGE: i32 = 0x812F;
const RGBA: u32 = 0x1908;
const UNSIGNED_BYTE: u32 = 0x1401;
const COLOR_BUFFER_BIT: u32 = 0x4000;
const TRIANGLE_STRIP: u32 = 0x0005;

/// Transparent texels around each atlas slot.
const PADDING: u32 = 2;
/// Narrow slots per atlas row.
const COLS: u32 = 64;
/// Atlas rows of on-demand narrow glyphs.
const NARROW_ROWS: u32 = 16;
/// Atlas rows of on-demand wide glyphs, each holding `COLS / 2`.
const WIDE_ROWS: u32 = 32;
/// Times a blank static bake is repeated before the atlas is used anyway.
const BAKE_TRIES: u32 = 3;

/// Codepoints baked into the atlas up front, in regular style.
const STATIC_RANGES: &[(u32, u32)] = &[
    (0x0020, 95),  // ASCII
    (0x00A0, 96),  // Latin-1 Supplement
    (0x2000, 112), // General Punctuation
    (0x20A0, 48),  // Currency
    (0x2190, 112), // Arrows
    (0x2200, 256), // Math operators
    (0x2580, 128), // Block parts and geometric shapes
    (0x2600, 256), // Miscellaneous symbols
    (0x2700, 192), // Dingbats
    (BRAILLE, 256),
];
const BRAILLE: u32 = 0x2800;

fn static_total() -> u32 {
    STATIC_RANGES.iter().map(|r| r.1).sum()
}

/// The static slot of `text` in style `font`, if it has one. Wide characters
/// never do. Braille is synthesized, so every style shares it.
fn static_slot(text: &str, font: u8, wide: bool) -> Option<u32> {
    let mut chars = text.chars();
    let (c, None) = (chars.next()?, chars.next()) else {
        return None;
    };
    let cp = u32::from(c);
    if wide || (font != 0 && !(BRAILLE..BRAILLE + 256).contains(&cp)) {
        return None;
    }
    let mut base = 0;
    for &(start, len) in STATIC_RANGES {
        if cp >= start && cp < start + len {
            return Some(base + cp - start);
        }
        base += len;
    }
    None
}

/// Least-recently-used slots for glyphs baked on demand, keyed by cell text
/// and font style. A slot used in the current frame is never taken.
struct SlotPool {
    slots: Vec<Option<(String, u8)>>,
    stamps: Vec<u64>,
    /// Whether the slot holds a colour glyph (emoji).
    color: Vec<bool>,
    index: HashMap<String, [Option<u32>; 4]>,
}

impl SlotPool {
    fn new(capacity: u32) -> Self {
        let n = capacity as usize;
        Self {
            slots: vec![None; n],
            stamps: vec![0; n],
            color: vec![false; n],
            index: HashMap::new(),
        }
    }

    fn get(&self, text: &str, font: u8) -> Option<u32> {
        self.index.get(text)?[usize::from(font & 3)]
    }

    fn touch(&mut self, slot: u32, frame: u64) {
        self.stamps[slot as usize] = frame;
    }

    /// The slot for `text`, and whether it still has to be baked. `None` when
    /// every slot is in use this frame.
    fn reserve(&mut self, text: &str, font: u8, frame: u64) -> Option<(u32, bool)> {
        if let Some(slot) = self.get(text, font) {
            self.touch(slot, frame);
            return Some((slot, false));
        }
        let slot = match self.slots.iter().position(Option::is_none) {
            Some(free) => free,
            None => {
                let oldest = (0..self.slots.len()).min_by_key(|&i| self.stamps[i])?;
                if self.stamps[oldest] >= frame {
                    return None;
                }
                self.release(oldest as u32);
                oldest
            }
        };
        self.slots[slot] = Some((text.to_string(), font & 3));
        self.stamps[slot] = frame;
        self.color[slot] = false;
        self.index.entry(text.to_string()).or_default()[usize::from(font & 3)] = Some(slot as u32);
        Some((slot as u32, true))
    }

    fn release(&mut self, slot: u32) {
        let Some((text, font)) = self.slots[slot as usize].take() else {
            return;
        };
        if let Some(styles) = self.index.get_mut(&text) {
            styles[usize::from(font)] = None;
            if styles.iter().all(Option::is_none) {
                self.index.remove(&text);
            }
        }
    }
}

/// A dynamic glyph waiting to be rasterized.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
struct Pending {
    wide: bool,
    slot: u32,
    text: String,
    font: u8,
}

/// Where a glyph sits in the atlas.
struct Glyph {
    uv: [f32; 4],
    color: bool,
}

struct GlyphAtlas {
    texture: JsHandle,
    width: u32,
    height: u32,
    glyph_w: u32,
    glyph_h: u32,
    /// The pixel ratio the glyphs were drawn at, which sets their font size.
    dpr: f64,
    static_color: Vec<bool>,
    narrow: SlotPool,
    wide: SlotPool,
    pending: Vec<Pending>,
    frame: u64,
}

impl GlyphAtlas {
    /// The atlas layout for a cell of `glyph_w` x `glyph_h` device pixels,
    /// with no texture behind it yet.
    fn blank(glyph_w: u32, glyph_h: u32) -> Self {
        let static_rows = static_total().div_ceil(COLS);
        Self {
            texture: 0,
            width: COLS * (glyph_w + PADDING),
            height: (static_rows + NARROW_ROWS + WIDE_ROWS) * (glyph_h + PADDING),
            glyph_w,
            glyph_h,
            dpr: 0.0,
            static_color: vec![false; static_total() as usize],
            narrow: SlotPool::new(NARROW_ROWS * COLS),
            wide: SlotPool::new(WIDE_ROWS * COLS / 2),
            pending: Vec::new(),
            frame: 0,
        }
    }

    fn new(gl: JsHandle, glyph_w: u32, glyph_h: u32, dpr: f64) -> Result<Self, String> {
        let mut atlas = Self::blank(glyph_w, glyph_h);
        atlas.dpr = dpr;
        let mut data = Vec::new();
        // The browser's text engine has come back blank right after a tab or
        // frame was shown again, and the atlas is kept until the cell size
        // changes, so a bad bake would stay on screen: check it and go again.
        for attempt in 1..=BAKE_TRIES {
            data = vec![0u8; (atlas.width * atlas.height * 4) as usize];
            atlas.bake_static(&mut data, dpr);
            if atlas.probes_are_lit(&data) {
                break;
            }
            ffi::console_log(&format!(
                "KRUST: atlas bake blank (attempt {attempt} of {BAKE_TRIES})"
            ));
        }
        // The last padding texel is an opaque sample for flat fills.
        let len = data.len();
        data[len - 4..].fill(255);

        let texture = ffi::gl_create_texture(gl);
        if texture == 0 {
            return Err("create_texture".to_string());
        }
        ffi::gl_bind_texture(gl, TEXTURE_2D, texture);
        ffi::gl_tex_parameteri(gl, TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST);
        ffi::gl_tex_parameteri(gl, TEXTURE_2D, TEXTURE_MAG_FILTER, NEAREST);
        ffi::gl_tex_parameteri(gl, TEXTURE_2D, TEXTURE_WRAP_S, CLAMP_TO_EDGE);
        ffi::gl_tex_parameteri(gl, TEXTURE_2D, TEXTURE_WRAP_T, CLAMP_TO_EDGE);
        ffi::gl_tex_image_2d(
            gl,
            TEXTURE_2D,
            0,
            RGBA as i32,
            atlas.width as i32,
            atlas.height as i32,
            0,
            RGBA,
            UNSIGNED_BYTE,
            &data,
        );
        atlas.texture = texture;
        Ok(atlas)
    }

    /// Whether some ink landed in the slots of a few plain glyphs. Host builds
    /// have no text engine to blame, so they always pass.
    fn probes_are_lit(&self, data: &[u8]) -> bool {
        if cfg!(not(target_arch = "wasm32")) {
            return true;
        }
        "Me0#".chars().all(|c| {
            let Some(slot) = static_slot(&c.to_string(), 0, false) else {
                return true;
            };
            let (x, y) = self.static_origin(slot);
            (0..self.glyph_h).any(|row| {
                let from = (((y + row) * self.width + x) * 4) as usize;
                data[from..from + (self.glyph_w * 4) as usize]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[3] != 0)
            })
        })
    }

    /// Pixel origin of a slot.
    fn static_origin(&self, slot: u32) -> (u32, u32) {
        (
            (slot % COLS) * (self.glyph_w + PADDING),
            (slot / COLS) * (self.glyph_h + PADDING),
        )
    }

    fn dynamic_origin(&self, wide: bool, slot: u32) -> (u32, u32) {
        let top = static_total().div_ceil(COLS) + if wide { NARROW_ROWS } else { 0 };
        let per_row = if wide { COLS / 2 } else { COLS };
        let pitch = (self.glyph_w + PADDING) * if wide { 2 } else { 1 };
        (
            (slot % per_row) * pitch,
            (top + slot / per_row) * (self.glyph_h + PADDING),
        )
    }

    fn uv(&self, (x, y): (u32, u32), w: u32) -> [f32; 4] {
        let (aw, ah) = (self.width as f32, self.height as f32);
        [
            x as f32 / aw,
            (y + self.glyph_h) as f32 / ah,
            (x + w) as f32 / aw,
            y as f32 / ah,
        ]
    }

    fn solid_uv(&self) -> [f32; 4] {
        let u = (self.width as f32 - 0.5) / self.width as f32;
        let v = (self.height as f32 - 0.5) / self.height as f32;
        [u, v, u, v]
    }

    fn lookup(&self, text: &str, font: u8, wide: bool) -> Option<Glyph> {
        if let Some(slot) = static_slot(text, font, wide) {
            return Some(Glyph {
                uv: self.uv(self.static_origin(slot), self.glyph_w),
                color: self.static_color[slot as usize],
            });
        }
        let pool = if wide { &self.wide } else { &self.narrow };
        let slot = pool.get(text, font)?;
        let w = if wide { 2 * self.glyph_w } else { self.glyph_w };
        Some(Glyph {
            uv: self.uv(self.dynamic_origin(wide, slot), w),
            color: pool.color[slot as usize],
        })
    }

    /// Reserve a slot for a glyph that is about to be drawn.
    fn need(&mut self, text: &str, font: u8, wide: bool) {
        if static_slot(text, font, wide).is_some() {
            return;
        }
        let frame = self.frame;
        let pool = if wide {
            &mut self.wide
        } else {
            &mut self.narrow
        };
        if let Some((slot, true)) = pool.reserve(text, font, frame) {
            self.pending.push(Pending {
                wide,
                slot,
                text: text.to_string(),
                font,
            });
        }
    }

    fn need_row(&mut self, row: &Row) {
        for (_, style) in row.styles(0, 0) {
            let graphic = style
                .text
                .chars()
                .next()
                .is_some_and(|c| graphic_cell_rects(c, 0.0, 0.0, 1.0, 1.0, 1.0).is_some());
            if !style.text.is_empty() && !graphic {
                self.need(style.text, style.font, style.cols == 2);
            }
        }
    }

    /// Give up the reservations of glyphs that could not be baked, so they are
    /// not drawn from a slot still holding another glyph.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn release(&mut self, failed: &[&Pending]) {
        for p in failed {
            let pool = if p.wide {
                &mut self.wide
            } else {
                &mut self.narrow
            };
            pool.release(p.slot);
        }
    }

    /// Rasterize the reserved glyphs and upload them. False when some could
    /// not be are dropped, and tried again on the next draw.
    #[cfg(target_arch = "wasm32")]
    fn flush(&mut self, gl: JsHandle, dpr: f64) -> bool {
        let pending = std::mem::take(&mut self.pending);
        let mut complete = true;
        if pending.is_empty() {
            return complete;
        }
        ffi::gl_bind_texture(gl, TEXTURE_2D, self.texture);
        for wide in [false, true] {
            let group: Vec<&Pending> = pending.iter().filter(|p| p.wide == wide).collect();
            let w = if wide { 2 * self.glyph_w } else { self.glyph_w };
            for chunk in group.chunks(64) {
                let glyphs: Vec<(&str, u8)> =
                    chunk.iter().map(|p| (p.text.as_str(), p.font)).collect();
                let Some(bitmaps) = rasterize(&glyphs, w, self.glyph_h, dpr) else {
                    self.release(chunk);
                    complete = false;
                    continue;
                };
                // A letter or digit with no ink is the text engine failing,
                // not a glyph: leave the slots unbaked and try again.
                let blank = chunk.iter().zip(&bitmaps).any(|(p, bitmap)| {
                    p.text.chars().next().is_some_and(char::is_alphanumeric)
                        && bitmap.as_chunks::<4>().0.iter().all(|px| px[3] == 0)
                });
                if blank {
                    ffi::console_log("KRUST: glyph bake blank, trying again");
                    self.release(chunk);
                    complete = false;
                    continue;
                }
                for (p, bitmap) in chunk.iter().zip(bitmaps) {
                    let (x, y) = self.dynamic_origin(wide, p.slot);
                    let pool = if wide {
                        &mut self.wide
                    } else {
                        &mut self.narrow
                    };
                    pool.color[p.slot as usize] = is_color(&bitmap);
                    ffi::gl_tex_sub_image_2d(
                        gl,
                        TEXTURE_2D,
                        0,
                        x as i32,
                        y as i32,
                        w as i32,
                        self.glyph_h as i32,
                        RGBA,
                        UNSIGNED_BYTE,
                        &bitmap,
                    );
                }
            }
        }
        complete
    }

    /// Host builds have no DOM to rasterize with.
    #[cfg(not(target_arch = "wasm32"))]
    fn flush(&mut self, _gl: JsHandle, _dpr: f64) -> bool {
        self.pending.clear();
        true
    }

    /// Fill `data` with the static glyphs.
    fn bake_static(&mut self, data: &mut [u8], dpr: f64) {
        let chars: Vec<String> = STATIC_RANGES
            .iter()
            .flat_map(|&(start, len)| start..start + len)
            .map(|cp| char::from_u32(cp).map_or_else(String::new, String::from))
            .collect();
        let (w, h) = (self.glyph_w, self.glyph_h);
        for (n, chunk) in chars.chunks(256).enumerate() {
            let glyphs: Vec<(&str, u8)> = chunk.iter().map(|s| (s.as_str(), 0)).collect();
            let bitmaps = rasterize(&glyphs, w, h, dpr);
            for (i, text) in chunk.iter().enumerate() {
                let slot = n as u32 * 256 + i as u32;
                let cp = text.chars().next().map_or(0, u32::from);
                // Fonts can render the spinner frames ⠋/⠙ alike at terminal
                // sizes, so braille is drawn as a 2x4 dot grid instead.
                let bitmap = if (BRAILLE..BRAILLE + 256).contains(&cp) {
                    braille(cp, w, h)
                } else if let Some(bitmaps) = &bitmaps {
                    bitmaps[i].clone()
                } else {
                    continue;
                };
                self.static_color[slot as usize] = is_color(&bitmap);
                let (x, y) = self.static_origin(slot);
                for row in 0..h {
                    let from = (row * w * 4) as usize;
                    let to = (((y + row) * self.width + x) * 4) as usize;
                    data[to..to + (w * 4) as usize]
                        .copy_from_slice(&bitmap[from..from + (w * 4) as usize]);
                }
            }
        }
    }
}

/// Whether a glyph drawn in white came out with colours of its own.
fn is_color(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] >= 64 && p[0].min(p[1]).min(p[2]) < 200)
}

/// Draw each `(text, style)` in white with the browser's text engine, the one
/// the Canvas 2D path uses, and return a `w` x `h` RGBA bitmap for each.
#[cfg(target_arch = "wasm32")]
fn rasterize(glyphs: &[(&str, u8)], w: u32, h: u32, dpr: f64) -> Option<Vec<Vec<u8>>> {
    let win = ffi::window();
    if win == 0 {
        return None;
    }
    let canvas = ffi::document_create_canvas(ffi::window_document(win));
    if canvas == 0 {
        return None;
    }
    // Spaced apart so an overhanging glyph cannot reach its neighbour.
    let (pitch_x, pitch_y) = (w * 2, h * 2);
    let cols = 16u32.min(glyphs.len() as u32).max(1);
    let (cw, ch) = (
        cols * pitch_x,
        (glyphs.len() as u32).div_ceil(cols) * pitch_y,
    );
    ffi::canvas_set_width(canvas, cw);
    ffi::canvas_set_height(canvas, ch);
    let ctx = ffi::canvas_get_2d(canvas);
    if ctx == 0 {
        ffi::release(canvas);
        return None;
    }
    let at = |i: usize| ((i as u32 % cols) * pitch_x, (i as u32 / cols) * pitch_y);
    ffi::ctx_set_fill_style(ctx, "#ffffff");
    ffi::ctx_set_text_baseline(ctx, "middle");
    let mut set = None;
    for (i, &(text, font)) in glyphs.iter().enumerate() {
        if set != Some(font) {
            set = Some(font);
            let italic = if font & 2 != 0 { "italic " } else { "" };
            let bold = if font & 1 != 0 { "bold " } else { "" };
            let px = FONT_SIZE_CSS * dpr;
            ffi::ctx_set_font(ctx, &format!("{italic}{bold}{px}px {FONT_FAMILIES}"));
        }
        let (x, y) = at(i);
        ffi::ctx_fill_text(ctx, text, f64::from(x), f64::from(y) + f64::from(h) * 0.5);
    }
    let mut px = vec![0u8; (cw * ch * 4) as usize];
    let written = ffi::ctx_get_image_data(ctx, 0.0, 0.0, f64::from(cw), f64::from(ch), &mut px);
    ffi::release(ctx);
    ffi::release(canvas);
    if written < px.len() {
        return None;
    }
    let out = (0..glyphs.len())
        .map(|i| {
            let (x, y) = at(i);
            (y..y + h)
                .flat_map(|row| {
                    let from = ((row * cw + x) * 4) as usize;
                    px[from..from + (w * 4) as usize].iter().copied()
                })
                .collect()
        })
        .collect();
    Some(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn rasterize(_glyphs: &[(&str, u8)], _w: u32, _h: u32, _dpr: f64) -> Option<Vec<Vec<u8>>> {
    None
}

/// A braille pattern as a 2x4 grid of dots, in a `w` x `h` RGBA bitmap.
fn braille(cp: u32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let xs = [0.3125, 0.6875].map(|f: f32| (w as f32 * f).round() as u32);
    let ys = [0.17, 0.42, 0.67, 0.92].map(|f: f32| (h as f32 * f).round() as u32);
    let r = ((w as f32 * 0.19).floor() as u32).max(1);
    // (column, row) of dots 1 to 8.
    const DOTS: [(usize, usize); 8] = [
        (0, 0),
        (0, 1),
        (0, 2),
        (1, 0),
        (1, 1),
        (1, 2),
        (0, 3),
        (1, 3),
    ];
    for (dot, &(col, row)) in DOTS.iter().enumerate() {
        if cp & (1 << dot) == 0 {
            continue;
        }
        for y in ys[row].saturating_sub(r)..=(ys[row] + r).min(h - 1) {
            for x in xs[col].saturating_sub(r)..=(xs[col] + r).min(w - 1) {
                let at = ((y * w + x) * 4) as usize;
                out[at..at + 4].fill(255);
            }
        }
    }
    out
}

/// offset(2) size(2) uv(4) fg(3) bg(3) colour-glyph(1)
const INSTANCE_FLOATS: usize = 15;
const INSTANCE_STRIDE: i32 = (INSTANCE_FLOATS * 4) as i32;

fn rgb_to_floats(rgb: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| ((rgb >> shift) & 0xff) as f32 / 255.0)
}

fn push_quad(
    out: &mut Vec<f32>,
    (x, y, w, h): (f64, f64, f64, f64),
    uv: [f32; 4],
    fg: u32,
    bg: u32,
    color: bool,
) {
    out.extend_from_slice(&[x as f32, y as f32, w as f32, h as f32]);
    out.extend_from_slice(&uv);
    out.extend_from_slice(&rgb_to_floats(fg));
    out.extend_from_slice(&rgb_to_floats(bg));
    out.push(f32::from(u8::from(color)));
}

/// The instances of a frame, one buffer per pass.
type Passes = [Vec<f32>; 3];

const BG: usize = 0;
const TEXT: usize = 1;
const DECO: usize = 2;

fn build_row(
    out: &mut Passes,
    row: &Row,
    r: usize,
    layout: &Layout,
    atlas: &GlyphAtlas,
    default_fg: u32,
    default_bg: u32,
) {
    let (cw, ch) = (f64::from(layout.cell_w), f64::from(layout.cell_h));
    let y = f64::from(layout.origin_y) + r as f64 * ch;
    let dpr = layout.dpr;
    let none = [0.0; 4];
    for (col, style) in row.styles(default_fg, default_bg) {
        let x = f64::from(layout.origin_x) + f64::from(col) * cw;
        let rect = (x, y, f64::from(style.cols) * cw, ch);
        let (fg, bg) = (style.fg, style.bg);
        if bg != default_bg {
            push_quad(&mut out[BG], rect, none, fg, bg, false);
        }
        if let Some(c) = style.text.chars().next() {
            if let Some(rects) = graphic_cell_rects(c, x, y, rect.2, ch, dpr) {
                for (x, y, w, h, alpha) in rects.iter().copied() {
                    // Shades are blended over the background here.
                    let paint = blend(fg, bg, alpha);
                    push_quad(
                        &mut out[TEXT],
                        (x, y, w, h),
                        atlas.solid_uv(),
                        paint,
                        bg,
                        false,
                    );
                }
            } else if let Some(glyph) = atlas.lookup(style.text, style.font, style.cols == 2) {
                push_quad(&mut out[TEXT], rect, glyph.uv, fg, bg, glyph.color);
            }
        }
        for line in decorations(&style, rect, dpr) {
            push_quad(&mut out[DECO], line, none, fg, fg, false);
        }
        if let Some(strip) = style
            .cursor_strip
            .and_then(|shape| strip_rect(shape, rect.0, rect.1, rect.2, rect.3))
        {
            push_quad(&mut out[DECO], strip, none, fg, fg, false);
        }
    }
}

/// `alpha` parts `fg` over `bg`.
fn blend(fg: u32, bg: u32, alpha: f64) -> u32 {
    let mix = |shift: u32| {
        let (f, b) = ((fg >> shift) & 0xff, (bg >> shift) & 0xff);
        ((f64::from(f) * alpha + f64::from(b) * (1.0 - alpha)).round() as u32) << shift
    };
    mix(16) | mix(8) | mix(0)
}

/// Minimal contiguous span of `cur` that differs from `prev`, for a partial
/// `bufferSubData` upload. `None` when there is nothing to upload, and all of
/// `cur` when the lengths differ.
fn changed_instance_range(prev: &[f32], cur: &[f32]) -> Option<std::ops::Range<usize>> {
    if prev.len() != cur.len() {
        return (!cur.is_empty()).then_some(0..cur.len());
    }
    let differs = |(a, b): (&f32, &f32)| a.to_bits() != b.to_bits();
    let first = prev.iter().zip(cur).position(differs)?;
    let last = prev.iter().zip(cur).rposition(differs)?;
    Some(first..last + 1)
}

const VERTEX_SHADER: &str = r#"
attribute vec2 a_position;
attribute vec2 a_offset;
attribute vec2 a_size;
attribute vec4 a_uv;
attribute vec3 a_fg;
attribute vec3 a_bg;
attribute float a_color;
varying vec2 v_texcoord;
varying vec3 v_fg;
varying vec3 v_bg;
varying float v_color;
uniform vec2 u_resolution;
void main() {
    vec2 scaled = a_position * a_size + a_offset;
    // Pixel y=0 is the canvas top; NDC y is bottom-up.
    gl_Position = vec4(scaled.x / u_resolution.x * 2.0 - 1.0,
                       -(scaled.y / u_resolution.y * 2.0 - 1.0),
                       0.0, 1.0);
    // a_uv is (left, bottom, right, top).
    v_texcoord = mix(a_uv.xy, a_uv.zw, vec2(a_position.x, 1.0 - a_position.y));
    v_fg = a_fg;
    v_bg = a_bg;
    v_color = a_color;
}
"#;

const FRAGMENT_SHADER: &str = r#"
precision mediump float;
varying vec2 v_texcoord;
varying vec3 v_fg;
varying vec3 v_bg;
varying float v_color;
uniform sampler2D u_atlas;
uniform float u_mode;
void main() {
    if (u_mode < 0.5) {
        gl_FragColor = vec4(v_bg, 1.0);
    } else {
        vec4 texel = texture2D(u_atlas, v_texcoord);
        vec3 ink = v_color > 0.5 ? texel.rgb : v_fg;
        gl_FragColor = vec4(mix(v_bg, ink, texel.a), 1.0);
    }
}
"#;

/// Attribute name, float count and byte offset of each per-instance input.
const INSTANCE_ATTRS: [(&str, i32, i64); 6] = [
    ("a_offset", 2, 0),
    ("a_size", 2, 8),
    ("a_uv", 4, 16),
    ("a_fg", 3, 32),
    ("a_bg", 3, 44),
    ("a_color", 1, 56),
];

struct Brush {
    program: JsHandle,
    quad_buffer: JsHandle,
    instance_buffers: [JsHandle; 3],
    resolution_loc: JsHandle,
    atlas_loc: JsHandle,
    mode_loc: JsHandle,
    position_attr: u32,
    instance_attrs: [u32; 6],
}

impl Brush {
    fn new(gl: JsHandle) -> Result<Self, String> {
        let program = Self::compile_program(gl)?;
        let attr = |name: &str| ffi::gl_get_attrib_location(gl, program, name) as u32;
        let uniform = |name: &str| match ffi::gl_get_uniform_location(gl, program, name) {
            0 => Err(name.to_string()),
            loc => Ok(loc),
        };
        let buffer = || match ffi::gl_create_buffer(gl) {
            0 => Err("create_buffer".to_string()),
            buf => Ok(buf),
        };
        let quad_buffer = buffer()?;
        let corners: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
        ffi::gl_bind_buffer(gl, ARRAY_BUFFER, quad_buffer);
        ffi::gl_buffer_data_f32(gl, ARRAY_BUFFER, &corners, STATIC_DRAW);
        Ok(Self {
            program,
            quad_buffer,
            instance_buffers: [buffer()?, buffer()?, buffer()?],
            resolution_loc: uniform("u_resolution")?,
            atlas_loc: uniform("u_atlas")?,
            mode_loc: uniform("u_mode")?,
            position_attr: attr("a_position"),
            instance_attrs: INSTANCE_ATTRS.map(|a| attr(a.0)),
        })
    }

    fn compile_program(gl: JsHandle) -> Result<JsHandle, String> {
        let program = ffi::gl_create_program(gl);
        if program == 0 {
            return Err("create_program".to_string());
        }
        for (kind, source) in [
            (VERTEX_SHADER_KIND, VERTEX_SHADER),
            (FRAGMENT_SHADER_KIND, FRAGMENT_SHADER),
        ] {
            let shader = Self::compile_shader(gl, kind, source)?;
            ffi::gl_attach_shader(gl, program, shader);
            // The program keeps it alive until the program goes.
            ffi::gl_delete_shader(gl, shader);
            ffi::release(shader);
        }
        ffi::gl_link_program(gl, program);
        if ffi::gl_get_program_parameter(gl, program, LINK_STATUS) == 0 {
            let mut log = vec![0u8; 4096];
            let n = ffi::gl_get_program_info_log(gl, program, &mut log);
            return Err(format!(
                "link_program failed: {}",
                String::from_utf8_lossy(&log[..n])
            ));
        }
        Ok(program)
    }

    fn compile_shader(gl: JsHandle, kind: u32, source: &str) -> Result<JsHandle, String> {
        let shader = ffi::gl_create_shader(gl, kind);
        if shader == 0 {
            return Err("create_shader".to_string());
        }
        ffi::gl_shader_source(gl, shader, source);
        ffi::gl_compile_shader(gl, shader);
        if ffi::gl_get_shader_parameter(gl, shader, COMPILE_STATUS) == 0 {
            let mut log = vec![0u8; 4096];
            let n = ffi::gl_get_shader_info_log(gl, shader, &mut log);
            return Err(format!(
                "compile_shader failed: {}",
                String::from_utf8_lossy(&log[..n])
            ));
        }
        Ok(shader)
    }

    fn destroy(&self, gl: JsHandle) {
        for buffer in self.instance_buffers.into_iter().chain([self.quad_buffer]) {
            ffi::gl_delete_buffer(gl, buffer);
            ffi::release(buffer);
        }
        ffi::gl_delete_program(gl, self.program);
        for handle in [
            self.program,
            self.resolution_loc,
            self.atlas_loc,
            self.mode_loc,
        ] {
            ffi::release(handle);
        }
    }
}

pub(crate) struct WebGL2Renderer {
    canvas: JsHandle,
    gl: JsHandle,
    atlas: GlyphAtlas,
    brush: Brush,
    /// The last instances built, and what each buffer on the GPU holds.
    scratch: Passes,
    uploaded: Passes,
}

impl WebGL2Renderer {
    pub(crate) fn new(canvas_id: &str, layout: &Layout) -> Result<Self, String> {
        let win = ffi::window();
        if win == 0 {
            return Err("window unavailable".to_string());
        }
        let canvas = ffi::document_get_element_by_id(ffi::window_document(win), canvas_id);
        if canvas == 0 {
            return Err(format!("canvas '#{canvas_id}' not found"));
        }
        let gl = ffi::canvas_get_webgl2(canvas);
        if gl == 0 {
            ffi::release(canvas);
            return Err("webgl2 context unavailable".to_string());
        }
        let atlas = GlyphAtlas::new(gl, layout.cell_w, layout.cell_h, layout.dpr)?;
        let brush = Brush::new(gl)?;
        Ok(Self {
            canvas,
            gl,
            atlas,
            brush,
            scratch: Default::default(),
            uploaded: Default::default(),
        })
    }

    /// Delete the GL objects and drop the JS handles.
    pub(crate) fn destroy(self) {
        ffi::gl_delete_texture(self.gl, self.atlas.texture);
        ffi::release(self.atlas.texture);
        self.brush.destroy(self.gl);
        ffi::release(self.gl);
        ffi::release(self.canvas);
    }

    /// Bake a new atlas if the cell size or pixel ratio of `layout` differs.
    pub(crate) fn set_layout(&mut self, layout: &Layout) -> Result<(), String> {
        let a = &self.atlas;
        if (a.glyph_w, a.glyph_h, a.dpr) == (layout.cell_w, layout.cell_h, layout.dpr) {
            return Ok(());
        }
        let atlas = GlyphAtlas::new(self.gl, layout.cell_w, layout.cell_h, layout.dpr)?;
        ffi::gl_delete_texture(self.gl, self.atlas.texture);
        ffi::release(self.atlas.texture);
        self.atlas = atlas;
        Ok(())
    }

    pub(crate) fn is_lost(&self) -> bool {
        ffi::gl_is_context_lost(self.gl)
    }

    /// Draw the frame on a canvas of `size` device pixels. False when some
    /// glyph is missing and another draw should try again.
    pub(crate) fn draw(
        &mut self,
        frame: &Frame,
        layout: &Layout,
        size: (u32, u32),
        default_fg: u32,
        default_bg: u32,
    ) -> bool {
        self.atlas.frame += 1;
        for row in &frame.rows {
            self.atlas.need_row(row);
        }
        let complete = self.atlas.flush(self.gl, layout.dpr);
        self.scratch.iter_mut().for_each(Vec::clear);
        for (r, row) in frame.rows.iter().enumerate() {
            let out = &mut self.scratch;
            build_row(out, row, r, layout, &self.atlas, default_fg, default_bg);
        }

        let gl = self.gl;
        ffi::gl_viewport(gl, 0, 0, size.0 as i32, size.1 as i32);
        let [r, g, b] = rgb_to_floats(default_bg);
        ffi::gl_clear_color(gl, r, g, b, 1.0);
        ffi::gl_clear(gl, COLOR_BUFFER_BIT);

        let brush = &self.brush;
        ffi::gl_use_program(gl, brush.program);
        ffi::gl_uniform2f(gl, brush.resolution_loc, size.0 as f32, size.1 as f32);
        ffi::gl_active_texture(gl, TEXTURE0);
        ffi::gl_bind_texture(gl, TEXTURE_2D, self.atlas.texture);
        ffi::gl_uniform1i(gl, brush.atlas_loc, 0);

        ffi::gl_bind_buffer(gl, ARRAY_BUFFER, brush.quad_buffer);
        ffi::gl_enable_vertex_attrib_array(gl, brush.position_attr);
        ffi::gl_vertex_attrib_pointer(gl, brush.position_attr, 2, FLOAT, false, 0, 0);

        for pass in [BG, TEXT, DECO] {
            let data = &self.scratch[pass];
            let uploaded = &mut self.uploaded[pass];
            ffi::gl_bind_buffer(gl, ARRAY_BUFFER, brush.instance_buffers[pass]);
            if let Some(range) = changed_instance_range(uploaded, data) {
                if range == (0..data.len()) {
                    ffi::gl_buffer_data_f32(gl, ARRAY_BUFFER, data, DYNAMIC_DRAW);
                } else {
                    ffi::gl_buffer_sub_data_f32(gl, ARRAY_BUFFER, range.start, &data[range]);
                }
                uploaded.clone_from(data);
            }
            let count = data.len() / INSTANCE_FLOATS;
            if count == 0 {
                continue;
            }
            for (&loc, (_, floats, offset)) in brush.instance_attrs.iter().zip(INSTANCE_ATTRS) {
                ffi::gl_enable_vertex_attrib_array(gl, loc);
                ffi::gl_vertex_attrib_pointer(
                    gl,
                    loc,
                    floats,
                    FLOAT,
                    false,
                    INSTANCE_STRIDE,
                    offset,
                );
                ffi::gl_vertex_attrib_divisor(gl, loc, 1);
            }
            ffi::gl_uniform1f(gl, brush.mode_loc, f32::from(u8::from(pass == TEXT)));
            ffi::gl_draw_arrays_instanced(gl, TRIANGLE_STRIP, 0, 4, count as i32);
        }
        for &loc in &brush.instance_attrs {
            ffi::gl_disable_vertex_attrib_array(gl, loc);
        }
        complete
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Core;

    const FG: u32 = 0xFFFFFF;
    const BACK: u32 = 0x000000;

    fn layout() -> Layout {
        Layout::fit((8.0, 18.0), 1.0, 80, 36)
    }

    fn build(core: &Core, atlas: &mut GlyphAtlas) -> Passes {
        let frame = Frame::capture(core);
        atlas.frame += 1;
        atlas.need_row(&frame.rows[0]);
        let mut out = Passes::default();
        build_row(&mut out, &frame.rows[0], 0, &layout(), atlas, FG, BACK);
        out
    }

    /// The quads of the first row of a 2x10 terminal fed `output`, with the
    /// cursor moved off that row.
    fn row_quads(output: &str) -> (Passes, GlyphAtlas) {
        let mut core = Core::new(2, 10);
        core.process(output.as_bytes());
        core.process(b"\x1b[2;1H");
        let mut atlas = GlyphAtlas::blank(8, 18);
        (build(&core, &mut atlas), atlas)
    }

    fn quads(pass: &[f32]) -> Vec<&[f32]> {
        pass.chunks(INSTANCE_FLOATS).collect()
    }

    #[test]
    fn blank_default_cells_emit_nothing() {
        let (row, _) = row_quads("  ");
        assert!(row.iter().all(Vec::is_empty));
    }

    #[test]
    fn wide_characters_get_a_double_width_quad() {
        let (row, atlas) = row_quads("\x1b[41m中\x1b[0ma");
        assert_eq!(quads(&row[BG])[0][..4], [0.0, 0.0, 16.0, 18.0]);
        let text = quads(&row[TEXT]);
        assert_eq!(text.len(), 2);
        assert_eq!(text[0][..4], [0.0, 0.0, 16.0, 18.0]);
        assert_eq!(text[1][..4], [16.0, 0.0, 8.0, 18.0]);
        let uv_width = text[0][6] - text[0][4];
        assert!((uv_width - 16.0 / atlas.width as f32).abs() < 1e-6);
    }

    #[test]
    fn a_block_cursor_covers_a_wide_character_from_either_half() {
        let mut core = Core::new(2, 10);
        core.process("中\x1b[1;2H".as_bytes());
        let row = build(&core, &mut GlyphAtlas::blank(8, 18));
        assert_eq!(quads(&row[BG])[0][..4], [0.0, 0.0, 16.0, 18.0]);
    }

    #[test]
    fn decorations_and_strip_cursors_go_over_the_text() {
        let (row, _) = row_quads("\x1b[4;9mx\x1b[0m");
        assert_eq!(row[DECO].len() / INSTANCE_FLOATS, 2);
        let mut core = Core::new(2, 10);
        core.process(b"ab\x1b[1;1H\x1b[6 q");
        let row = build(&core, &mut GlyphAtlas::blank(8, 18));
        assert!(row[BG].is_empty());
        assert_eq!(quads(&row[DECO])[0][..4], [0.0, 0.0, 1.0, 18.0]);
    }

    #[test]
    fn styles_and_clusters_get_their_own_glyphs() {
        let (_, atlas) = row_quads("a\x1b[1ma\x1b[3ma\x1b[0me\u{301}👨\u{200d}👩");
        assert!(static_slot("a", 0, false).is_some());
        assert!(
            atlas.narrow.get("a", 0).is_none(),
            "regular ASCII is static"
        );
        assert!(atlas.narrow.get("a", 1).is_some());
        assert!(atlas.narrow.get("a", 3).is_some());
        assert!(atlas.narrow.get("e\u{301}", 0).is_some());
        assert!(atlas.wide.get("👨\u{200d}👩", 0).is_some());
    }

    #[test]
    fn wide_characters_are_never_static_and_braille_always_is() {
        assert_eq!(static_slot("⚡", 0, true), None);
        assert!(static_slot("⠋", 3, false).is_some());
        assert_eq!(static_slot("x", 1, false), None);
    }

    #[test]
    fn slots_are_distinct_and_inside_the_atlas() {
        let atlas = GlyphAtlas::blank(9, 19);
        let mut seen = std::collections::HashSet::new();
        for slot in 0..static_total() {
            assert!(seen.insert(atlas.static_origin(slot)));
        }
        for (wide, count, w) in [
            (false, NARROW_ROWS * COLS, 9),
            (true, WIDE_ROWS * COLS / 2, 18),
        ] {
            for slot in 0..count {
                let (x, y) = atlas.dynamic_origin(wide, slot);
                assert!(x + w <= atlas.width && y + 19 <= atlas.height);
                assert!(seen.insert((x, y)));
            }
        }
    }

    #[test]
    fn the_pool_evicts_the_oldest_slot_but_never_one_in_use() {
        let mut pool = SlotPool::new(2);
        assert_eq!(pool.reserve("a", 0, 1), Some((0, true)));
        assert_eq!(pool.reserve("b", 0, 1), Some((1, true)));
        assert_eq!(pool.reserve("c", 0, 1), None, "all used this frame");
        assert_eq!(pool.reserve("a", 0, 2), Some((0, false)));
        assert_eq!(pool.reserve("c", 0, 3), Some((1, true)));
        assert_eq!(pool.get("b", 0), None);
        pool.release(1);
        assert_eq!(pool.get("c", 0), None);
    }

    #[test]
    fn a_failed_bake_releases_the_reservation() {
        let mut atlas = GlyphAtlas::blank(8, 18);
        atlas.need("中", 0, true);
        let pending = std::mem::take(&mut atlas.pending);
        atlas.release(&pending.iter().collect::<Vec<_>>());
        assert!(atlas.lookup("中", 0, true).is_none());
    }

    #[test]
    fn colour_glyphs_are_told_from_white_ones() {
        assert!(!is_color(&[255, 255, 255, 128, 0, 0, 0, 0]));
        assert!(is_color(&[255, 200, 0, 255]));
    }

    #[test]
    fn braille_spinner_frames_are_distinct() {
        for (w, h) in [(8, 18), (16, 36)] {
            let frames: Vec<Vec<u8>> = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"
                .chars()
                .map(|c| braille(u32::from(c), w, h))
                .collect();
            for (i, a) in frames.iter().enumerate() {
                assert!(a.iter().any(|&v| v > 0));
                assert!(frames[i + 1..].iter().all(|b| a != b));
            }
        }
    }

    #[test]
    fn changed_instance_range_finds_minimal_span() {
        assert_eq!(changed_instance_range(&[], &[]), None);
        assert_eq!(changed_instance_range(&[], &[1.0, 2.0]), Some(0..2));
        assert_eq!(changed_instance_range(&[1.0, 2.0], &[]), None);
        assert_eq!(changed_instance_range(&[1.0, 2.0], &[1.0, 2.0]), None);
        assert_eq!(
            changed_instance_range(&[1.0, 2.0, 3.0], &[1.0, 9.0, 3.0]),
            Some(1..2)
        );
        assert_eq!(changed_instance_range(&[1.0], &[1.0, 2.0]), Some(0..2));
    }
}
