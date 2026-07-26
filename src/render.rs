//! Overlay rendering with tiny-skia: a bright selection over a dimmed frozen
//! frame, hairline border with corner brackets, and a rounded `W × H` chip.
//!
//! Frames are composited *incrementally*. Repainting a 4K overlay from scratch
//! on every pointer motion costs more than a frame's worth of budget, so the
//! renderer splits the work in two:
//!
//! - [`Renderer::ink_rects`] reports every pixel the chrome (border, brackets,
//!   chips, crosshair, window outlines) is going to touch.
//! - [`Renderer::paint`] restores the frozen backdrop across the rects it is
//!   handed, then draws the chrome on top — unclipped.
//!
//! Drawing unclipped is only sound because the caller passes a `repair` list
//! that covers *this* frame's ink, the *previous* frame's ink, and wherever the
//! bright/dim split moved. Every chrome pixel therefore lands on freshly
//! restored backdrop and never double-blends over its own leftovers.

use crate::selection::Rect as SelRect;
use crate::theme::Theme;
use crate::windows::WinRegion;
use fontdue::Font;
use tiny_skia::{
    Color, FillRule, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

const FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/TTF/Rubik%5Bwght%5D.ttf",
    "/usr/share/fonts/TTF/Rubik-Regular.ttf",
    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/dejavu/DejaVuSans.ttf",
];

const LABEL_PX: f32 = 14.0;
const WIN_LABEL_PX: f32 = 13.0;

/// Hairline selection border, thickened at the corners into brackets.
const BORDER_W: f32 = 1.0;
const BORDER_ALPHA: f32 = 0.85;
const BRACKET_W: f32 = 3.0;
const BRACKET_LEN: f32 = 18.0;

const CHIP_PAD_X: f32 = 9.0;
const CHIP_PAD_Y: f32 = 5.0;
const CHIP_RADIUS: f32 = 7.0;
/// Gap between the selection edge and its chip.
const CHIP_GAP: f32 = 10.0;

const CROSSHAIR_ALPHA: f32 = 0.18;

/// Half-thickness of the repair band around a stroked outline, wide enough to
/// cover the stroke plus its antialiased fringe.
const SEL_INK: f32 = 4.0;
const WIN_INK: f32 = 3.0;

/// An integer pixel rectangle, used for repair/damage bookkeeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    /// Smallest integer rect fully containing the given float rect.
    fn from_f32(x: f32, y: f32, w: f32, h: f32) -> Self {
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let x1 = (x + w).ceil() as i32;
        let y1 = (y + h).ceil() as i32;
        Self { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    pub fn area(self) -> i64 {
        self.w as i64 * self.h as i64
    }

    pub fn intersect(self, o: Self) -> Option<Self> {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = (self.x + self.w).min(o.x + o.w);
        let b = (self.y + self.h).min(o.y + o.h);
        (r > x && b > y).then_some(Self { x, y, w: r - x, h: b - y })
    }

    pub fn clip(self, w: i32, h: i32) -> Option<Self> {
        self.intersect(Self::new(0, 0, w, h))
    }

    /// `self` minus `other`, as up to four disjoint rects.
    pub fn subtract(self, other: Self, out: &mut Vec<Self>) {
        let Some(i) = self.intersect(other) else {
            out.push(self);
            return;
        };
        if i.y > self.y {
            out.push(Self::new(self.x, self.y, self.w, i.y - self.y));
        }
        let (ibot, sbot) = (i.y + i.h, self.y + self.h);
        if ibot < sbot {
            out.push(Self::new(self.x, ibot, self.w, sbot - ibot));
        }
        if i.x > self.x {
            out.push(Self::new(self.x, i.y, i.x - self.x, i.h));
        }
        let (iright, sright) = (i.x + i.w, self.x + self.w);
        if iright < sright {
            out.push(Self::new(iright, i.y, sright - iright, i.h));
        }
    }
}

/// Everything the renderer needs to know about one frame.
pub struct Scene<'a> {
    pub region: SelRect,
    pub active: bool,
    pub crosshair: Option<(f32, f32)>,
    pub windows: &'a [WinRegion],
    pub targeted: Option<usize>,
}

impl Scene<'_> {
    /// The undimmed area, i.e. where the backdrop is the bright frozen frame
    /// rather than its darkened copy. `None` means the whole surface is dim.
    pub fn bright_region(&self, w: i32, h: i32) -> Option<IRect> {
        if !self.active || self.region.w < 1.0 || self.region.h < 1.0 {
            return None;
        }
        let r = self.region;
        let x0 = r.x.round() as i32;
        let y0 = r.y.round() as i32;
        let x1 = (r.x + r.w).round() as i32;
        let y1 = (r.y + r.h).round() as i32;
        IRect::new(x0, y0, x1 - x0, y1 - y0).clip(w, h)
    }
}

/// Position and size of a rounded label chip.
#[derive(Clone, Copy)]
struct Chip {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Chip {
    fn ink(self) -> IRect {
        IRect::from_f32(self.x - 1.0, self.y - 1.0, self.w + 2.0, self.h + 2.0)
    }
}

pub struct Renderer {
    font: Option<Font>,
}

impl Renderer {
    pub fn new() -> Self {
        let font = FONT_CANDIDATES.iter().find_map(|p| {
            let bytes = std::fs::read(p).ok()?;
            Font::from_bytes(bytes, fontdue::FontSettings::default()).ok()
        });
        Self { font }
    }

    /// Produce a darkened copy of `bright` (the dim backdrop).
    pub fn make_dim(bright: &Pixmap, overlay: Color) -> Pixmap {
        let mut dim = bright.clone();
        let mut paint = Paint::default();
        paint.set_color(overlay);
        paint.anti_alias = false;
        if let Some(rect) = Rect::from_xywh(0.0, 0.0, dim.width() as f32, dim.height() as f32) {
            dim.fill_rect(rect, &paint, Transform::identity(), None);
        }
        dim
    }

    // --- Damage accounting ------------------------------------------------

    /// Every pixel [`Renderer::paint`] will draw chrome onto for this scene.
    pub fn ink_rects(&self, scene: &Scene, w: i32, h: i32, out: &mut Vec<IRect>) {
        let (fw, fh) = (w as f32, h as f32);

        if let Some((mx, my)) = scene.crosshair {
            push(out, IRect::from_f32(mx - 1.5, 0.0, 3.0, fh), w, h);
            push(out, IRect::from_f32(0.0, my - 1.5, fw, 3.0), w, h);
        }

        let Some(bright) = scene.bright_region(w, h) else {
            // No selection yet: the window outlines are the only other chrome.
            for (i, win) in scene.windows.iter().enumerate() {
                if scene.targeted == Some(i) {
                    // Filled, so the whole window rect is ink.
                    push(out, IRect::from_f32(win.x - WIN_INK, win.y - WIN_INK,
                        win.w + 2.0 * WIN_INK, win.h + 2.0 * WIN_INK), w, h);
                    if !win.label.is_empty() {
                        push(out, self.window_chip(&win.label, win, fw, fh).ink(), w, h);
                    }
                } else {
                    let r = SelRect { x: win.x, y: win.y, w: win.w, h: win.h };
                    outline_ink(out, r, WIN_INK, w, h);
                }
            }
            return;
        };

        let b = SelRect {
            x: bright.x as f32,
            y: bright.y as f32,
            w: bright.w as f32,
            h: bright.h as f32,
        };
        outline_ink(out, b, SEL_INK, w, h);
        push(out, self.selection_chip(&size_label(scene.region), scene.region, fw, fh).ink(), w, h);
    }

    // --- Painting ---------------------------------------------------------

    /// Restore the backdrop across `repair`, then redraw all chrome on top.
    pub fn paint(
        &self,
        target: &mut Pixmap,
        display: &Pixmap,
        dim: &Pixmap,
        scene: &Scene,
        theme: &Theme,
        repair: &[IRect],
    ) {
        let (w, h) = (target.width() as i32, target.height() as i32);
        let bright = scene.bright_region(w, h);

        // Backdrop: dim everywhere, bright inside the selection. Both sources
        // share the target's geometry, so this is a straight row copy — far
        // cheaper than blending full-surface pixmaps through tiny-skia.
        for &r in repair {
            let Some(r) = r.clip(w, h) else { continue };
            blit(target, dim, r);
            if let Some(inner) = bright.and_then(|b| r.intersect(b)) {
                blit(target, display, inner);
            }
        }

        self.draw_crosshair(target, scene, theme);

        match bright {
            None => self.draw_windows(target, scene, theme),
            Some(b) => self.draw_selection(target, b, scene.region, theme),
        }
    }

    fn draw_crosshair(&self, target: &mut Pixmap, scene: &Scene, theme: &Theme) {
        let Some((mx, my)) = scene.crosshair else { return };
        let (w, h) = (target.width() as f32, target.height() as f32);
        let mut paint = Paint::default();
        let mut c = theme.border;
        c.set_alpha(CROSSHAIR_ALPHA);
        paint.set_color(c);
        paint.anti_alias = false;
        if let Some(r) = Rect::from_xywh(mx.round(), 0.0, 1.0, h) {
            target.fill_rect(r, &paint, Transform::identity(), None);
        }
        if let Some(r) = Rect::from_xywh(0.0, my.round(), w, 1.0) {
            target.fill_rect(r, &paint, Transform::identity(), None);
        }
    }

    /// Hairline border, corner brackets, and the size chip.
    fn draw_selection(&self, target: &mut Pixmap, b: IRect, region: SelRect, theme: &Theme) {
        // Sit the stroke on pixel centres so a 1px line stays crisp; the 3px
        // brackets share those centres and straddle it symmetrically.
        let x0 = b.x as f32 + 0.5;
        let y0 = b.y as f32 + 0.5;
        let x1 = (b.x + b.w) as f32 - 0.5;
        let y1 = (b.y + b.h) as f32 - 0.5;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let mut paint = Paint::default();
        let mut c = theme.border;
        c.set_alpha(BORDER_ALPHA);
        paint.set_color(c);
        paint.anti_alias = true;

        if let Some(rect) = Rect::from_ltrb(x0, y0, x1, y1) {
            let mut pb = PathBuilder::new();
            pb.push_rect(rect);
            if let Some(path) = pb.finish() {
                let stroke = Stroke { width: BORDER_W, ..Default::default() };
                target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }

        // Corner brackets: two arms per corner, never longer than a third of
        // the shorter side so they stay brackets on a small selection. The
        // corners sit on .5 pixel centres, so a half-integer arm length lands
        // the butt caps on whole pixels instead of leaving a half-lit notch.
        let arm = BRACKET_LEN.min((x1 - x0) / 3.0).min((y1 - y0) / 3.0).floor() + 0.5;
        if arm >= 3.0 {
            let mut pb = PathBuilder::new();
            for (cx, cy, sx, sy) in
                [(x0, y0, 1.0, 1.0), (x1, y0, -1.0, 1.0), (x1, y1, -1.0, -1.0), (x0, y1, 1.0, -1.0)]
            {
                pb.move_to(cx, cy + arm * sy);
                pb.line_to(cx, cy);
                pb.line_to(cx + arm * sx, cy);
            }
            if let Some(path) = pb.finish() {
                let mut bright_c = theme.border;
                bright_c.set_alpha(1.0);
                paint.set_color(bright_c);
                let stroke = Stroke { width: BRACKET_W, ..Default::default() };
                target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }

        let label = size_label(region);
        let chip = self.selection_chip(&label, region, target.width() as f32, target.height() as f32);
        self.draw_chip(target, chip, &label, LABEL_PX, theme);
    }

    /// Faint outlines for every targetable window, with the hovered one filled
    /// and labelled.
    fn draw_windows(&self, target: &mut Pixmap, scene: &Scene, theme: &Theme) {
        let (w, h) = (target.width() as f32, target.height() as f32);
        for (i, win) in scene.windows.iter().enumerate() {
            let is_target = scene.targeted == Some(i);
            let Some(path) = rounded_rect(
                win.x + 0.5,
                win.y + 0.5,
                (win.w - 1.0).max(0.0),
                (win.h - 1.0).max(0.0),
                if is_target { 8.0 } else { 6.0 },
            ) else {
                continue;
            };

            let mut paint = Paint { anti_alias: true, ..Default::default() };

            if is_target {
                let mut fill = theme.window;
                fill.set_alpha(0.12);
                paint.set_color(fill);
                target.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }

            let mut c = theme.window;
            c.set_alpha(if is_target { 0.9 } else { 0.25 });
            paint.set_color(c);
            let stroke = Stroke {
                width: if is_target { 1.5 } else { 1.0 },
                ..Default::default()
            };
            target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }

        // Label last, so it sits above every fill.
        if let Some(win) = scene.targeted.and_then(|i| scene.windows.get(i)) {
            if !win.label.is_empty() {
                let chip = self.window_chip(&win.label, win, w, h);
                self.draw_chip(target, chip, &win.label, WIN_LABEL_PX, theme);
            }
        }
    }

    fn draw_chip(&self, target: &mut Pixmap, chip: Chip, text: &str, px: f32, theme: &Theme) {
        let mut paint = Paint::default();
        paint.set_color(theme.chip);
        paint.anti_alias = true;
        if let Some(path) = rounded_rect(chip.x, chip.y, chip.w, chip.h, CHIP_RADIUS) {
            target.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        self.draw_text(target, text, px, chip.x + CHIP_PAD_X, chip.y + CHIP_PAD_Y, theme.chip_text);
    }

    // --- Chip geometry ----------------------------------------------------

    fn chip_size(&self, text: &str, px: f32) -> (f32, f32) {
        (
            self.text_width(text, px) + CHIP_PAD_X * 2.0,
            self.line_height(px) + CHIP_PAD_Y * 2.0,
        )
    }

    /// Chip for the `W × H` readout: below the bottom-right corner, flipped
    /// above (then tucked inside) when there is no room.
    fn selection_chip(&self, text: &str, r: SelRect, w: f32, h: f32) -> Chip {
        let (cw, ch) = self.chip_size(text, LABEL_PX);
        let mut y = r.y + r.h + CHIP_GAP;
        if y + ch > h {
            y = r.y - ch - CHIP_GAP;
        }
        if y < 0.0 {
            y = (r.y + r.h - ch - CHIP_GAP).max(CHIP_GAP);
        }
        let x = (r.x + r.w - cw).clamp(CHIP_GAP, (w - cw - CHIP_GAP).max(CHIP_GAP));
        Chip { x: x.round(), y: y.round().min(h - ch).max(0.0), w: cw.round(), h: ch.round() }
    }

    /// Chip for a window's class name, inset from its top-left corner.
    fn window_chip(&self, text: &str, win: &WinRegion, w: f32, h: f32) -> Chip {
        let (cw, ch) = self.chip_size(text, WIN_LABEL_PX);
        let x = (win.x + 10.0).clamp(0.0, (w - cw).max(0.0));
        let y = (win.y + 10.0).clamp(0.0, (h - ch).max(0.0));
        Chip { x: x.round(), y: y.round(), w: cw.round(), h: ch.round() }
    }

    // --- Text -------------------------------------------------------------

    fn line_height(&self, px: f32) -> f32 {
        self.font
            .as_ref()
            .and_then(|f| f.horizontal_line_metrics(px))
            .map(|m| m.ascent - m.descent)
            .unwrap_or(px * 1.2)
    }

    fn text_width(&self, text: &str, px: f32) -> f32 {
        let Some(font) = &self.font else {
            return text.chars().count() as f32 * px * 0.5;
        };
        text.chars().map(|c| font.metrics(c, px).advance_width).sum()
    }

    /// Rasterize `text` and alpha-blend it into `target`, with `y` the top of
    /// the ascent box.
    fn draw_text(&self, target: &mut Pixmap, text: &str, px: f32, x: f32, y: f32, color: Color) {
        let Some(font) = &self.font else {
            return;
        };
        let tw = target.width() as i32;
        let th = target.height() as i32;
        let ascent = font.horizontal_line_metrics(px).map(|m| m.ascent).unwrap_or(px);
        let cr = (color.red() * 255.0) as u16;
        let cg = (color.green() * 255.0) as u16;
        let cb = (color.blue() * 255.0) as u16;
        let ca = color.alpha();

        let mut pen_x = x;
        let data = target.data_mut();
        for ch in text.chars() {
            let (metrics, bitmap) = font.rasterize(ch, px);
            let gx0 = (pen_x + metrics.xmin as f32).round() as i32;
            let gy0 = (y + ascent - metrics.height as f32 - metrics.ymin as f32).round() as i32;
            for gy in 0..metrics.height as i32 {
                let py = gy0 + gy;
                if py < 0 || py >= th {
                    continue;
                }
                for gx in 0..metrics.width as i32 {
                    let px_ = gx0 + gx;
                    if px_ < 0 || px_ >= tw {
                        continue;
                    }
                    let cov = bitmap[(gy * metrics.width as i32 + gx) as usize] as f32 / 255.0;
                    let a = cov * ca;
                    if a <= 0.0 {
                        continue;
                    }
                    let idx = ((py * tw + px_) * 4) as usize;
                    // Source-over, premultiplied (glyph color is opaque-ish).
                    let inv = 1.0 - a;
                    data[idx] = (cr as f32 * a + data[idx] as f32 * inv) as u8;
                    data[idx + 1] = (cg as f32 * a + data[idx + 1] as f32 * inv) as u8;
                    data[idx + 2] = (cb as f32 * a + data[idx + 2] as f32 * inv) as u8;
                    data[idx + 3] = (255.0 * a + data[idx + 3] as f32 * inv) as u8;
                }
            }
            pen_x += metrics.advance_width;
        }
    }
}

// --- Helpers ---------------------------------------------------------------

fn size_label(r: SelRect) -> String {
    format!("{} × {}", r.w.round() as i32, r.h.round() as i32)
}

fn push(out: &mut Vec<IRect>, r: IRect, w: i32, h: i32) {
    if let Some(r) = r.clip(w, h) {
        out.push(r);
    }
}

/// The four bands covering a stroked rectangle's outline, `t` px to each side.
///
/// Rounded outlines stay inside these bands as long as the corner radius obeys
/// `radius * (1 - 1/√2) <= t`, since that is how far a corner arc bows away
/// from the edges it joins.
fn outline_ink(out: &mut Vec<IRect>, r: SelRect, t: f32, w: i32, h: i32) {
    let (ow, oh) = (r.w + 2.0 * t, r.h + 2.0 * t);
    for (bx, by, bw, bh) in [
        (r.x - t, r.y - t, ow, 2.0 * t),
        (r.x - t, r.y + r.h - t, ow, 2.0 * t),
        (r.x - t, r.y - t, 2.0 * t, oh),
        (r.x + r.w - t, r.y - t, 2.0 * t, oh),
    ] {
        push(out, IRect::from_f32(bx, by, bw, bh), w, h);
    }
}

/// Copy `r` from `src` into `dst`. Both must share the target's dimensions.
fn blit(dst: &mut Pixmap, src: &Pixmap, r: IRect) {
    debug_assert_eq!((dst.width(), dst.height()), (src.width(), src.height()));
    let stride = dst.width() as usize * 4;
    let x0 = r.x as usize * 4;
    let len = r.w as usize * 4;
    let sdata = src.data();
    let ddata = dst.data_mut();
    for y in r.y..r.y + r.h {
        let off = y as usize * stride + x0;
        ddata[off..off + len].copy_from_slice(&sdata[off..off + len]);
    }
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.min(w / 2.0).min(h / 2.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene_rects(scene: &Scene, w: i32, h: i32) -> Vec<IRect> {
        let mut out = Vec::new();
        Renderer::new().ink_rects(scene, w, h, &mut out);
        out
    }

    #[test]
    fn subtract_splits_into_disjoint_rects() {
        let a = IRect::new(0, 0, 100, 100);
        let b = IRect::new(25, 25, 50, 50);
        let mut out = Vec::new();
        a.subtract(b, &mut out);
        // The four bands around the hole, and nothing overlapping it.
        assert_eq!(out.iter().map(|r| r.area()).sum::<i64>(), a.area() - b.area());
        assert!(out.iter().all(|r| r.intersect(b).is_none()));
    }

    #[test]
    fn subtract_disjoint_keeps_whole() {
        let a = IRect::new(0, 0, 10, 10);
        let mut out = Vec::new();
        a.subtract(IRect::new(50, 50, 10, 10), &mut out);
        assert_eq!(out, vec![a]);
    }

    /// The repair contract: ink must stay well inside the surface and must not
    /// cover it wholesale, or incremental painting buys nothing.
    #[test]
    fn selection_ink_is_a_thin_frame() {
        let (w, h) = (3840, 2160);
        let scene = Scene {
            region: SelRect { x: 600.0, y: 400.0, w: 1200.0, h: 800.0 },
            active: true,
            crosshair: None,
            windows: &[],
            targeted: None,
        };
        let rects = scene_rects(&scene, w, h);
        let total: i64 = rects.iter().map(|r| r.area()).sum();
        let full = w as i64 * h as i64;
        assert!(total * 20 < full, "ink {total} should be a small slice of {full}");
        assert!(rects.iter().all(|r| r.clip(w, h) == Some(*r)));
    }

    /// Every pixel the chrome touches has to be inside the reported ink, or
    /// unclipped drawing would smear over stale content.
    fn assert_ink_covers_chrome(scene: &Scene, w: u32, h: u32, what: &str) {
        let theme = Theme::default();
        let renderer = Renderer::new();

        let mut display = Pixmap::new(w, h).unwrap();
        display.fill(Color::from_rgba8(40, 44, 60, 255));
        let dim = Renderer::make_dim(&display, theme.overlay);

        // Paint a full frame, then a backdrop-only frame, and compare: any
        // pixel that differs is chrome and must fall inside `ink_rects`.
        let full = [IRect::new(0, 0, w as i32, h as i32)];
        let mut painted = Pixmap::new(w, h).unwrap();
        renderer.paint(&mut painted, &display, &dim, scene, &theme, &full);

        let bare = Scene {
            region: scene.region,
            active: false,
            crosshair: None,
            windows: &[],
            targeted: None,
        };
        let mut base = Pixmap::new(w, h).unwrap();
        renderer.paint(&mut base, &display, &dim, &bare, &theme, &full);
        // Restore the bright area the bare scene skipped, so only chrome differs.
        if let Some(b) = scene.bright_region(w as i32, h as i32) {
            blit(&mut base, &display, b);
        }

        let ink = scene_rects(scene, w as i32, h as i32);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let i = ((y * w as i32 + x) * 4) as usize;
                if painted.data()[i..i + 4] == base.data()[i..i + 4] {
                    continue;
                }
                let px = IRect::new(x, y, 1, 1);
                assert!(
                    ink.iter().any(|r| r.intersect(px).is_some()),
                    "{what}: chrome at ({x},{y}) is outside the reported ink rects",
                );
            }
        }
    }

    #[test]
    fn ink_covers_selection_chrome() {
        assert_ink_covers_chrome(
            &Scene {
                region: SelRect { x: 80.0, y: 60.0, w: 200.0, h: 150.0 },
                active: true,
                crosshair: Some((120.0, 90.0)),
                windows: &[],
                targeted: None,
            },
            400,
            300,
            "selection",
        );
    }

    /// The window outlines are rounded, so their corner arcs have to stay
    /// inside the straight bands `outline_ink` reports.
    #[test]
    fn ink_covers_window_chrome() {
        let wins = [
            WinRegion { x: 20.0, y: 30.0, w: 150.0, h: 200.0, floating: false, label: "kitty".into() },
            WinRegion { x: 200.0, y: 40.0, w: 170.0, h: 180.0, floating: true, label: "nautilus".into() },
        ];
        for targeted in [None, Some(0), Some(1)] {
            assert_ink_covers_chrome(
                &Scene {
                    region: SelRect::default(),
                    active: false,
                    crosshair: Some((260.0, 150.0)),
                    windows: &wins,
                    targeted,
                },
                400,
                300,
                &format!("windows targeted={targeted:?}"),
            );
        }
    }

    /// A selection small enough that the brackets have to shrink or vanish
    /// still has to keep its chrome inside the reported ink.
    #[test]
    fn ink_covers_tiny_selection() {
        for (sw, sh) in [(1.0, 1.0), (4.0, 3.0), (12.0, 40.0)] {
            assert_ink_covers_chrome(
                &Scene {
                    region: SelRect { x: 30.0, y: 20.0, w: sw, h: sh },
                    active: true,
                    crosshair: None,
                    windows: &[],
                    targeted: None,
                },
                200,
                150,
                &format!("tiny {sw}x{sh}"),
            );
        }
    }

    /// A selection pinned to the surface edges must not report ink outside it.
    #[test]
    fn ink_stays_inside_surface_at_edges() {
        let (w, h) = (300, 200);
        for region in [
            SelRect { x: 0.0, y: 0.0, w: 300.0, h: 200.0 },
            SelRect { x: 0.0, y: 0.0, w: 40.0, h: 30.0 },
            SelRect { x: 260.0, y: 170.0, w: 40.0, h: 30.0 },
        ] {
            let scene = Scene {
                region,
                active: true,
                crosshair: Some((0.0, 199.0)),
                windows: &[],
                targeted: None,
            };
            for r in scene_rects(&scene, w, h) {
                assert_eq!(r.clip(w, h), Some(r), "{region:?} reported out-of-bounds ink {r:?}");
            }
            assert_ink_covers_chrome(&scene, w as u32, h as u32, "edge selection");
        }
    }

    /// Per-frame cost of a drag at 4K, incremental vs. full repaint. Run with
    /// `WTFSNIP_BENCH=1 cargo test --release render::tests::bench -- --nocapture`
    #[test]
    fn bench() {
        if std::env::var("WTFSNIP_BENCH").is_err() {
            return;
        }
        let (w, h) = (3840u32, 2160u32);
        let theme = Theme::default();
        let renderer = Renderer::new();
        let mut display = Pixmap::new(w, h).unwrap();
        display.fill(Color::from_rgba8(40, 44, 60, 255));
        let dim = Renderer::make_dim(&display, theme.overlay);
        let full = IRect::new(0, 0, w as i32, h as i32);

        // A drag sweeping the free corner outwards, a few px per frame.
        let frames: Vec<Scene> = (0..240)
            .map(|i| Scene {
                region: SelRect { x: 300.0, y: 200.0, w: 400.0 + i as f32 * 6.0, h: 300.0 + i as f32 * 4.0 },
                active: true,
                crosshair: None,
                windows: &[],
                targeted: None,
            })
            .collect();

        // "legacy" reproduces the original composite: blit the bright frame
        // over the whole surface, then blend the four dim bands back on.
        for (label, incremental) in [("legacy", false), ("full repaint", false), ("incremental", true)] {
            let legacy = label == "legacy";
            let mut target = Pixmap::new(w, h).unwrap();
            let mut shm = vec![0u8; (w * h * 4) as usize];
            let mut prev_ink: Vec<IRect> = Vec::new();
            let mut prev_bright: Option<IRect> = None;
            let mut painted: i64 = 0;

            let t0 = std::time::Instant::now();
            for scene in &frames {
                let mut ink = Vec::new();
                renderer.ink_rects(scene, w as i32, h as i32, &mut ink);
                let bright = scene.bright_region(w as i32, h as i32);

                let mut repair = Vec::new();
                if incremental {
                    repair.extend_from_slice(&ink);
                    repair.extend_from_slice(&prev_ink);
                    match (prev_bright, bright) {
                        (Some(a), Some(b)) => {
                            a.subtract(b, &mut repair);
                            b.subtract(a, &mut repair);
                        }
                        (Some(r), None) | (None, Some(r)) => repair.push(r),
                        (None, None) => {}
                    }
                } else {
                    repair.push(full);
                }

                if legacy {
                    let r = scene.region;
                    target.draw_pixmap(0, 0, display.as_ref(), &tiny_skia::PixmapPaint::default(),
                        Transform::identity(), None);
                    let mut dp = Paint::default();
                    dp.set_color(theme.overlay);
                    dp.anti_alias = false;
                    let (fw, fh) = (w as f32, h as f32);
                    for (bx, by, bw, bh) in [
                        (0.0, 0.0, fw, r.y),
                        (0.0, r.y + r.h, fw, fh - (r.y + r.h)),
                        (0.0, r.y, r.x, r.h),
                        (r.x + r.w, r.y, fw - (r.x + r.w), r.h),
                    ] {
                        if bw > 0.0 && bh > 0.0 {
                            if let Some(rect) = Rect::from_xywh(bx, by, bw, bh) {
                                target.fill_rect(rect, &dp, Transform::identity(), None);
                            }
                        }
                    }
                    renderer.draw_selection(
                        &mut target,
                        bright.unwrap(),
                        r,
                        &theme,
                    );
                } else {
                    renderer.paint(&mut target, &display, &dim, scene, &theme, &repair);
                }

                // Same swizzle the compositor path does, over the same rects.
                let row = w as usize * 4;
                let src = target.data();
                for r in &repair {
                    painted += r.area();
                    let span = r.w as usize * 4;
                    for y in r.y..r.y + r.h {
                        let off = y as usize * row + r.x as usize * 4;
                        for (d, s) in shm[off..off + span]
                            .chunks_exact_mut(4)
                            .zip(src[off..off + span].chunks_exact(4))
                        {
                            d[0] = s[2];
                            d[1] = s[1];
                            d[2] = s[0];
                            d[3] = 0xff;
                        }
                    }
                }
                prev_ink = ink;
                prev_bright = bright;
            }
            let per_frame = t0.elapsed().as_secs_f64() * 1000.0 / frames.len() as f64;
            println!(
                "{label:>13}: {per_frame:6.2} ms/frame, {:.2} Mpx touched/frame",
                painted as f64 / frames.len() as f64 / 1.0e6,
            );
        }
    }

    /// Headless render preview. Run with an output prefix to eyeball the look:
    /// `WTFSNIP_PREVIEW=/tmp/p cargo test render::tests::preview`
    #[test]
    fn preview() {
        let Ok(prefix) = std::env::var("WTFSNIP_PREVIEW") else {
            return;
        };
        let (w, h) = (900u32, 560u32);

        // A backdrop with some structure, so the dim and the chips can be
        // judged against something other than flat colour.
        let mut display = Pixmap::new(w, h).unwrap();
        display.fill(Color::from_rgba8(28, 30, 44, 255));
        for (bx, by, bw, bh, c) in [
            (0.0, 0.0, 900.0, 90.0, Color::from_rgba8(52, 58, 84, 255)),
            (60.0, 150.0, 340.0, 340.0, Color::from_rgba8(96, 120, 170, 255)),
            (460.0, 200.0, 380.0, 300.0, Color::from_rgba8(180, 150, 120, 255)),
        ] {
            let mut p = Paint::default();
            p.set_color(c);
            display.fill_rect(
                Rect::from_xywh(bx, by, bw, bh).unwrap(),
                &p,
                Transform::identity(),
                None,
            );
        }

        let theme = Theme::default();
        let dim = Renderer::make_dim(&display, theme.overlay);
        let r = Renderer::new();
        let full = [IRect::new(0, 0, w as i32, h as i32)];
        let wins = [
            WinRegion { x: 60.0, y: 150.0, w: 340.0, h: 340.0, floating: false, label: "kitty".into() },
            WinRegion { x: 460.0, y: 200.0, w: 380.0, h: 300.0, floating: true, label: "org.gnome.Nautilus".into() },
        ];

        for (name, scene) in [
            ("selection", Scene {
                region: SelRect { x: 140.0, y: 110.0, w: 520.0, h: 330.0 },
                active: true,
                crosshair: None,
                windows: &[],
                targeted: None,
            }),
            ("hover", Scene {
                region: SelRect::default(),
                active: false,
                crosshair: Some((640.0, 330.0)),
                windows: &wins,
                targeted: Some(1),
            }),
        ] {
            let mut target = Pixmap::new(w, h).unwrap();
            r.paint(&mut target, &display, &dim, &scene, &theme, &full);
            std::fs::write(format!("{prefix}_{name}.png"), target.encode_png().unwrap()).unwrap();
        }
    }
}
