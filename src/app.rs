//! The selector itself: per-output selection state, window targeting,
//! incremental-repaint bookkeeping, and the crop/copy/save that ends a session.
//!
//! Deliberately free of any display-server types — it consumes normalised
//! [`Event`]s and talks back through [`Backend`], so the same state machine
//! drives every platform.

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use tiny_skia::{Pixmap, PixmapPaint, Transform};

use crate::config::{self, Config};
use crate::platform::{Backend, Button, Event, Key, Output, Present};
use crate::render::{IRect, Renderer, Scene};
use crate::selection::Selection;
use crate::theme::Theme;
use crate::windows::{self, WinRegion};

/// Per-output view state, parallel to [`Backend::outputs`].
struct View {
    log_w: u32,
    log_h: u32,
    selection: Selection,
    // Window targeting.
    window_regions: Vec<WinRegion>,
    targeted: Option<usize>,
    /// Keyboard window picker (Tab) is active: draw outlines without a hover.
    window_pick: bool,
    pointer_in: bool,
    // Cached backdrops at logical size.
    display: Option<Pixmap>,
    dim: Option<Pixmap>,
    /// Persistent composite of the last presented frame.
    scratch: Option<Pixmap>,
    // Incremental repaint: what the last frame inked, and where its bright/dim
    // split fell, so this frame only repairs the difference.
    prev_ink: Vec<IRect>,
    prev_bright: Option<IRect>,
    needs_full: bool,
    dirty: bool,
    configured: bool,
}

impl View {
    fn new() -> Self {
        Self {
            log_w: 0,
            log_h: 0,
            selection: Selection::new(0.0, 0.0),
            window_regions: Vec::new(),
            targeted: None,
            window_pick: false,
            pointer_in: false,
            display: None,
            dim: None,
            scratch: None,
            prev_ink: Vec::new(),
            prev_bright: None,
            needs_full: true,
            dirty: false,
            configured: false,
        }
    }
}

pub struct App {
    renderer: Renderer,
    theme: Theme,
    config: Config,
    views: Vec<View>,
    active: Option<usize>,
    /// Raw keycodes currently held down. Quitting is deferred until this is
    /// empty so key-release events don't leak to the window that regains focus
    /// (which, with the kitty keyboard protocol, would insert `\e[..u` junk).
    held_keys: HashSet<u32>,
    pending_exit: bool,
    /// A selection was committed. Cropping needs the frozen capture, which
    /// lives on the backend, so the run loop calls [`App::take_shot`] rather
    /// than doing it inline from an event.
    pub finish: bool,
    pub exit: bool,
}

impl App {
    pub fn new(outputs: usize) -> Self {
        Self {
            renderer: Renderer::new(),
            theme: Theme::load(),
            config: Config::load(),
            views: (0..outputs).map(|_| View::new()).collect(),
            active: None,
            held_keys: HashSet::new(),
            pending_exit: false,
            finish: false,
            exit: false,
        }
    }

    /// Attach best-effort window geometry for click-to-grab targeting.
    pub fn set_window_regions(&mut self, output: usize, regions: Vec<WinRegion>) {
        if let Some(v) = self.views.get_mut(output) {
            v.window_regions = regions;
        }
    }

    // --- Event handling ---------------------------------------------------

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Closed => self.exit = true,

            Event::Configured { output, w, h } => {
                let v = &mut self.views[output];
                if (v.log_w, v.log_h) != (w, h) {
                    // Everything sized to the old surface is stale.
                    v.display = None;
                    v.dim = None;
                    v.scratch = None;
                    v.selection = Selection::new(w as f32, h as f32);
                    v.prev_ink.clear();
                    v.prev_bright = None;
                    v.needs_full = true;
                }
                v.log_w = w;
                v.log_h = h;
                v.configured = true;
                v.dirty = true;
            }

            Event::Focus { output } => self.active = Some(output),

            Event::Unfocus { output } => {
                // Clear held arrows so motion doesn't stick if focus leaves
                // mid-press.
                let v = &mut self.views[output];
                v.selection.clear_held();
                v.window_pick = false;
                v.dirty = true;
            }

            Event::FrameReady { output } => {
                let v = &mut self.views[output];
                if v.selection.tick() || v.selection.held.any_arrow() {
                    v.dirty = true;
                }
            }

            Event::PointerEnter { output, x, y } => {
                self.active = Some(output);
                let v = &mut self.views[output];
                v.pointer_in = true;
                v.selection.set_mouse(x, y);
                v.dirty = true;
            }

            Event::PointerLeave { output } => {
                let v = &mut self.views[output];
                v.pointer_in = false;
                v.dirty = true;
            }

            Event::PointerMotion { output, x, y } => {
                let v = &mut self.views[output];
                if v.selection.active {
                    v.selection.drag_to(x, y);
                    v.targeted = None;
                } else {
                    v.selection.set_mouse(x, y);
                    v.targeted = windows::target_at(&v.window_regions, x, y);
                }
                v.dirty = true;
            }

            Event::Button { output, button, pressed, x, y } => {
                self.active = Some(output);
                match (button, pressed) {
                    (Button::Right, true) => self.cancel(),
                    (Button::Left, true) => {
                        let v = &mut self.views[output];
                        v.selection.press(x, y);
                        v.dirty = true;
                    }
                    (Button::Left, false) => self.release_left(output),
                    _ => {}
                }
            }

            Event::Modifiers { shift, ctrl, alt } => {
                for v in &mut self.views {
                    v.selection.held.resize = shift;
                    v.selection.held.fine = ctrl;
                    v.selection.held.fast = alt;
                }
            }

            Event::Key { key, raw, pressed } => {
                if pressed {
                    self.held_keys.insert(raw);
                    if !self.pending_exit {
                        self.press(key);
                    }
                } else {
                    self.held_keys.remove(&raw);
                    if self.pending_exit {
                        // Quit only once every physically-held key is up.
                        if self.held_keys.is_empty() {
                            self.exit = true;
                        }
                    } else {
                        self.release(key);
                    }
                }
            }
        }
    }

    fn press(&mut self, key: Key) {
        match key {
            Key::Escape => self.cancel(),
            Key::Enter => self.confirm_pending(),
            Key::Tab => self.cycle_window(true),
            Key::BackTab => self.cycle_window(false),
            arrow => {
                let Some(i) = self.active else { return };
                let v = &mut self.views[i];
                match arrow {
                    Key::Left => v.selection.held.left = true,
                    Key::Right => v.selection.held.right = true,
                    Key::Up => v.selection.held.up = true,
                    Key::Down => v.selection.held.down = true,
                    _ => return,
                }
                // Arrows leave the Tab window picker and resume box editing.
                v.window_pick = false;
                v.targeted = None;
                // Spawn the centered box on the first arrow so a tap works too;
                // holding then nudges it via the animation tick.
                v.selection.ensure_box();
                v.dirty = true;
            }
        }
    }

    fn release(&mut self, key: Key) {
        let Some(i) = self.active else { return };
        let held = &mut self.views[i].selection.held;
        match key {
            Key::Left => held.left = false,
            Key::Right => held.right = false,
            Key::Up => held.up = false,
            Key::Down => held.down = false,
            _ => return,
        }
        self.views[i].dirty = true;
    }

    /// Left button up: a dragged rectangle confirms, a click with no drag on a
    /// hovered window grabs that window.
    fn release_left(&mut self, output: usize) {
        if self.views[output].selection.has_area() {
            self.confirm_pending();
            return;
        }
        let rect = self.views[output]
            .targeted
            .and_then(|t| self.views[output].window_regions.get(t))
            .map(|w| (w.x, w.y, w.w, w.h));
        if let Some((x, y, w, h)) = rect {
            self.views[output].selection.set_rect(x, y, w, h);
            self.confirm_pending();
        }
    }

    /// Tab / Shift+Tab: keyboard window picker. Highlights the next (or
    /// previous) targetable window on the focused output; Enter then grabs it.
    fn cycle_window(&mut self, forward: bool) {
        let Some(i) = self.active else { return };
        let v = &mut self.views[i];
        let n = v.window_regions.len();
        if n == 0 {
            return;
        }
        v.window_pick = true;
        v.selection.active = false; // reveal the window outlines
        // Cancel any in-flight arrow motion so the hidden box doesn't drift.
        // Modifier tiers stay put: Shift/Ctrl/Alt may still be physically held.
        v.selection.held.clear_arrows();
        v.targeted = Some(match v.targeted {
            None => {
                if forward {
                    0
                } else {
                    n - 1
                }
            }
            Some(cur) => {
                if forward {
                    (cur + 1) % n
                } else {
                    (cur + n - 1) % n
                }
            }
        });
        v.dirty = true;
    }

    /// Commit the keyboard window picker's highlight, then ask to finish.
    fn confirm_pending(&mut self) {
        if self.pending_exit {
            return;
        }
        let Some(i) = self.active else {
            self.request_exit();
            return;
        };
        if self.views[i].window_pick {
            let rect = self.views[i]
                .targeted
                .and_then(|t| self.views[i].window_regions.get(t))
                .map(|w| (w.x, w.y, w.w, w.h));
            if let Some((x, y, w, h)) = rect {
                self.views[i].selection.set_rect(x, y, w, h);
            }
        }
        self.finish = true;
    }

    fn cancel(&mut self) {
        self.request_exit();
    }

    /// Request exit once every held key is released, so release events don't
    /// leak to the window that regains keyboard focus.
    fn request_exit(&mut self) {
        self.pending_exit = true;
        if self.held_keys.is_empty() {
            self.exit = true;
        }
    }

    // --- Drawing ----------------------------------------------------------

    pub fn draw_dirty<B: Backend + ?Sized>(&mut self, backend: &mut B) {
        for i in 0..self.views.len() {
            if self.views[i].configured && self.views[i].dirty {
                self.draw(i, backend);
            }
        }
    }

    /// Build the logical-size backdrops once the overlay's size is known.
    fn ensure_scaled(&mut self, i: usize, output: &Output) {
        let overlay = self.theme.overlay;
        let v = &mut self.views[i];
        if v.display.is_some() {
            return;
        }
        let Some(bright) = output.bright.as_ref() else { return };
        let (lw, lh) = (v.log_w, v.log_h);
        if lw == 0 || lh == 0 {
            return;
        }
        let display = if bright.width() == lw && bright.height() == lh {
            bright.clone()
        } else {
            let mut d = Pixmap::new(lw, lh).unwrap();
            let sx = lw as f32 / bright.width() as f32;
            let sy = lh as f32 / bright.height() as f32;
            let paint = PixmapPaint {
                quality: tiny_skia::FilterQuality::Bilinear,
                ..Default::default()
            };
            d.draw_pixmap(0, 0, bright.as_ref(), &paint, Transform::from_scale(sx, sy), None);
            d
        };
        v.dim = Some(Renderer::make_dim(&display, overlay));
        v.display = Some(display);
        v.scratch = Some(Pixmap::new(lw, lh).unwrap());
    }

    fn draw<B: Backend + ?Sized>(&mut self, i: usize, backend: &mut B) {
        self.ensure_scaled(i, &backend.outputs()[i]);
        let (lw, lh) = (self.views[i].log_w, self.views[i].log_h);
        if lw == 0 || lh == 0 {
            return;
        }
        let full = IRect::new(0, 0, lw as i32, lh as i32);
        let animating = self.views[i].selection.held.any_arrow();

        // Composite into the persistent scratch pixmap, touching only what
        // moved since the last frame: this frame's chrome, the last frame's
        // chrome, and wherever the bright/dim split shifted.
        let mut repair = Vec::new();
        {
            let Self { views, renderer, theme, .. } = self;
            let View {
                display,
                dim,
                scratch,
                window_regions,
                selection,
                pointer_in,
                window_pick,
                targeted,
                prev_ink,
                prev_bright,
                needs_full,
                ..
            } = &mut views[i];
            let (Some(display), Some(dim), Some(scratch)) =
                (display.as_ref(), dim.as_ref(), scratch.as_mut())
            else {
                return;
            };

            let show_windows = (*pointer_in || *window_pick) && !selection.active;
            let scene = Scene {
                region: selection.region(),
                active: selection.active,
                crosshair: (*pointer_in && !selection.active)
                    .then_some((selection.mouse_x, selection.mouse_y)),
                windows: if show_windows { &*window_regions } else { &[] },
                targeted: *targeted,
            };
            let bright = scene.bright_region(lw as i32, lh as i32);

            let mut ink = Vec::new();
            renderer.ink_rects(&scene, lw as i32, lh as i32, &mut ink);
            if *needs_full {
                repair.push(full);
            } else {
                repair.extend_from_slice(&ink);
                repair.extend_from_slice(prev_ink);
                sym_diff(*prev_bright, bright, &mut repair);
            }
            renderer.paint(scratch, display, dim, &scene, theme, &repair);

            *prev_ink = ink;
            *prev_bright = bright;
            *needs_full = false;
        }

        let scratch = self.views[i].scratch.as_ref().unwrap();
        match backend.present(i, scratch, &repair) {
            Ok(Present::Done) => {
                self.views[i].dirty = false;
                if animating {
                    backend.request_frame(i);
                }
            }
            // Stay dirty and retry when the backend says it can take a frame.
            Ok(Present::Deferred) => {}
            Err(e) => {
                eprintln!("wtfsnip: present: {e}");
                self.exit = true;
            }
        }
    }

    // --- Finishing --------------------------------------------------------

    /// Crop the active selection out of the frozen frame and copy it as PNG.
    pub fn take_shot<B: Backend + ?Sized>(&mut self, backend: &B) {
        self.finish = false;
        let Some(i) = self.active else {
            self.request_exit();
            return;
        };
        let v = &self.views[i];
        let region = v.selection.region();
        let output = &backend.outputs()[i];
        let (Some(bright), true) =
            (output.bright.as_ref(), v.selection.active && v.selection.has_area())
        else {
            self.request_exit();
            return;
        };

        let (sx, sy) = output.scale();
        let px = (region.x * sx).round().max(0.0) as u32;
        let py = (region.y * sy).round().max(0.0) as u32;
        let pw = ((region.w * sx).round() as u32).min(bright.width().saturating_sub(px));
        let ph = ((region.h * sy).round() as u32).min(bright.height().saturating_sub(py));
        if pw == 0 || ph == 0 {
            self.exit = true;
            return;
        }

        let mut crop = Pixmap::new(pw, ph).unwrap();
        crop.draw_pixmap(
            0,
            0,
            bright.as_ref(),
            &PixmapPaint::default(),
            Transform::from_translate(-(px as f32), -(py as f32)),
            None,
        );

        match crop.encode_png() {
            Ok(png) => {
                copy_png(&png);
                if self.config.save {
                    save_png(&self.config.save_dir, &png);
                }
            }
            Err(e) => eprintln!("wtfsnip: encode: {e}"),
        }
        self.request_exit();
    }
}

/// Where the bright/dim split moved between two frames, as disjoint rects.
fn sym_diff(prev: Option<IRect>, cur: Option<IRect>, out: &mut Vec<IRect>) {
    match (prev, cur) {
        (Some(a), Some(b)) => {
            a.subtract(b, out);
            b.subtract(a, out);
        }
        (Some(r), None) | (None, Some(r)) => out.push(r),
        (None, None) => {}
    }
}

/// Copy the PNG to the clipboard via whichever helper is installed. Ordered so
/// the native tool for each session wins, with the other as a fallback:
/// `wl-copy` (Wayland), then `xclip` and `xsel` (X11).
///
/// The argv is the command plus the flags that make it read `image/png` from
/// stdin and daemonise (so we don't block holding the selection).
fn copy_png(png: &[u8]) {
    const HELPERS: &[&[&str]] = &[
        &["wl-copy", "--type", "image/png"],
        &["xclip", "-selection", "clipboard", "-t", "image/png"],
        &["xsel", "--clipboard", "--input"],
    ];
    for argv in HELPERS {
        let mut cmd = Command::new(argv[0]);
        cmd.args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match cmd.spawn() {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(png);
                }
                // The helper daemonises once stdin closes; don't block on it.
                return;
            }
            // Not installed — try the next one.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("wtfsnip: {}: {e}", argv[0]);
                return;
            }
        }
    }
    eprintln!("wtfsnip: no clipboard helper found (install wl-clipboard, xclip or xsel)");
}

/// Write the PNG into the configured directory as `wtfsnip_<timestamp>.png`,
/// creating the directory if needed.
fn save_png(dir: &Path, png: &[u8]) {
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("wtfsnip: create {}: {e}", dir.display());
        return;
    }
    let path = config::shot_path(dir);
    match std::fs::write(&path, png) {
        Ok(()) => eprintln!("wtfsnip: saved {}", path.display()),
        Err(e) => eprintln!("wtfsnip: save {}: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Present;
    use tiny_skia::Color;

    /// Does the same per-pixel work the Wayland backend does — swizzle the
    /// damaged rects into an shm-shaped buffer — but into a plain `Vec`, so the
    /// whole frame path can be timed headlessly.
    struct MockBackend {
        outputs: Vec<Output>,
        shm: Vec<u8>,
        painted: i64,
    }

    impl MockBackend {
        fn new(w: u32, h: u32) -> Self {
            let mut bright = Pixmap::new(w, h).unwrap();
            bright.fill(Color::from_rgba8(40, 44, 60, 255));
            Self {
                outputs: vec![Output {
                    name: "MOCK".into(),
                    bright: Some(bright),
                    logical: (w, h),
                }],
                shm: vec![0; (w * h * 4) as usize],
                painted: 0,
            }
        }
    }

    impl Backend for MockBackend {
        fn outputs(&self) -> &[Output] {
            &self.outputs
        }
        fn poll(&mut self, _: &mut Vec<Event>) -> Result<(), String> {
            Ok(())
        }
        fn request_frame(&mut self, _: usize) {}
        fn present(
            &mut self,
            output: usize,
            frame: &Pixmap,
            damage: &[IRect],
        ) -> Result<Present, String> {
            let row = self.outputs[output].logical.0 as usize * 4;
            let src = frame.data();
            for r in damage {
                self.painted += r.area();
                let span = r.w as usize * 4;
                for y in r.y..r.y + r.h {
                    let off = y as usize * row + r.x as usize * 4;
                    let dst = &mut self.shm[off..off + span];
                    for (d, s) in dst.chunks_exact_mut(4).zip(src[off..off + span].chunks_exact(4))
                    {
                        d[0] = s[2];
                        d[1] = s[1];
                        d[2] = s[0];
                        d[3] = 0xff;
                    }
                }
            }
            Ok(Present::Done)
        }
    }

    /// Generic over `?Sized` so the identical loop can be monomorphised for a
    /// concrete backend or driven through a `dyn Backend` vtable.
    fn drive<B: Backend + ?Sized>(app: &mut App, backend: &mut B, frames: usize) {
        for i in 0..frames {
            app.handle(Event::PointerMotion {
                output: 0,
                x: 700.0 + i as f32 * 6.0,
                y: 500.0 + i as f32 * 4.0,
            });
            app.draw_dirty(backend);
        }
    }

    fn primed(w: u32, h: u32) -> (App, MockBackend) {
        let mut mock = MockBackend::new(w, h);
        let mut app = App::new(1);
        for ev in [
            Event::Configured { output: 0, w, h },
            Event::Focus { output: 0 },
            Event::PointerEnter { output: 0, x: 300.0, y: 200.0 },
            Event::Button {
                output: 0,
                button: Button::Left,
                pressed: true,
                x: 300.0,
                y: 200.0,
            },
        ] {
            app.handle(ev);
        }
        app.draw_dirty(&mut mock); // absorb the initial full repaint
        mock.painted = 0;
        (app, mock)
    }

    /// Whole-frame cost of a drag, event handling included, with and without
    /// the trait-object vtable. Run with:
    /// `WTFSNIP_BENCH=1 cargo test --release app::tests::bench_frame_path -- --nocapture`
    #[test]
    fn bench_frame_path() {
        if std::env::var("WTFSNIP_BENCH").is_err() {
            return;
        }
        let (w, h) = (3840u32, 2160u32);
        let frames = 240;

        for label in ["static dispatch", "dyn Backend"] {
            let (mut app, mut mock) = primed(w, h);
            let t0 = std::time::Instant::now();
            if label == "dyn Backend" {
                let b: &mut dyn Backend = &mut mock;
                drive(&mut app, b, frames);
            } else {
                drive(&mut app, &mut mock, frames);
            }
            let per = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
            println!(
                "{label:>16}: {per:6.3} ms/frame, {:.3} Mpx/frame",
                mock.painted as f64 / frames as f64 / 1.0e6
            );
        }
    }

    /// The state machine must drive a drag identically no matter how the
    /// backend is dispatched.
    #[test]
    fn dispatch_does_not_change_output() {
        let (w, h) = (400u32, 300u32);
        let (mut a1, mut m1) = primed(w, h);
        drive(&mut a1, &mut m1, 12);

        let (mut a2, mut m2) = primed(w, h);
        {
            let b: &mut dyn Backend = &mut m2;
            drive(&mut a2, b, 12);
        }
        assert_eq!(m1.painted, m2.painted);
        assert!(m1.shm == m2.shm, "presented pixels differ between dispatch modes");
    }
}
