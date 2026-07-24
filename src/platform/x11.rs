//! X11 backend, on pure-Rust `x11rb` (no libX11/libxcb, so the static musl
//! build keeps working).
//!
//! Differences from the Wayland backend, all of them simplifications:
//!
//! - X11 has a single root window spanning every monitor, so this reports one
//!   [`Output`] covering the whole screen. A selection may therefore cross
//!   monitor boundaries here, which the Wayland side deliberately cannot do.
//! - The overlay is a single override-redirect window, which window managers
//!   leave alone entirely — no layer-shell equivalent needed.
//! - Input exclusivity is a plain `GrabKeyboard`/`GrabPointer` pair.
//! - There is no per-surface frame callback; MIT-SHM completion events play
//!   that role, telling us when the server has finished reading a buffer.

use std::ffi::c_void;

use tiny_skia::Pixmap;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, ConnectionExt as _, CreateWindowAux, EventMask, Gcontext, GrabMode, ImageFormat,
    KeyButMask, MapState, Window, WindowClass,
};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;

use super::{Backend, Button, Event, Key, Output, Present};
use crate::render::IRect;
use crate::windows::WinRegion;

/// Once a buffer's repair backlog grows past this many rects, redrawing the
/// whole surface is cheaper than tracking the pieces.
const REPAIR_LIMIT: usize = 64;

/// `XC_crosshair` in the standard `cursor` font.
const XC_CROSSHAIR: u16 = 34;

// Keysyms we care about. Taken from `keysymdef.h` rather than pulled in via a
// binding crate, since this is the entire set the selector acts on.
const XK_ESCAPE: u32 = 0xff1b;
const XK_RETURN: u32 = 0xff0d;
const XK_KP_ENTER: u32 = 0xff8d;
const XK_TAB: u32 = 0xff09;
const XK_ISO_LEFT_TAB: u32 = 0xfe20;
const XK_LEFT: u32 = 0xff51;
const XK_UP: u32 = 0xff52;
const XK_RIGHT: u32 = 0xff53;
const XK_DOWN: u32 = 0xff54;

/// A System V shared memory segment attached by both us and the X server.
///
/// Two of these alternate, exactly like the Wayland backend's `BufSlot`:
/// `in_flight` marks a buffer the server has been told to read but has not yet
/// acknowledged with a completion event, and `pending` is the damage backlog
/// this buffer still owes.
struct ShmBuf {
    seg: shm::Seg,
    ptr: *mut u8,
    len: usize,
    size: (u16, u16),
    pending: Vec<IRect>,
    in_flight: bool,
}

impl ShmBuf {
    fn new(conn: &RustConnection, w: u16, h: u16) -> Result<Self, String> {
        let len = w as usize * h as usize * 4;
        // SAFETY: a fresh private segment; the pointer is only used through
        // `as_mut_slice` below, bounded by the same `len` we allocated.
        let (shmid, ptr) = unsafe {
            let id = libc::shmget(libc::IPC_PRIVATE, len, libc::IPC_CREAT | 0o600);
            if id < 0 {
                return Err("shmget failed".into());
            }
            let p = libc::shmat(id, std::ptr::null(), 0);
            if p == usize::MAX as *mut c_void {
                libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut());
                return Err("shmat failed".into());
            }
            (id, p as *mut u8)
        };

        let seg = conn.generate_id().map_err(|e| format!("shm id: {e}"))?;
        // `check()` forces the round trip, so the server has attached before we
        // mark the segment for deletion below.
        conn.shm_attach(seg, shmid as u32, false)
            .map_err(|e| format!("shm attach: {e}"))?
            .check()
            .map_err(|e| format!("shm attach: {e}"))?;

        // Mark for destruction now: the segment stays alive while it is
        // attached, but the kernel reclaims it even if we crash.
        // SAFETY: `shmid` is ours and still attached.
        unsafe { libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut()) };

        Ok(Self {
            seg,
            ptr,
            len,
            size: (w, h),
            pending: vec![IRect::new(0, 0, w as i32, h as i32)],
            in_flight: false,
        })
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` came from shmat with exactly `len` bytes and stays
        // mapped for this struct's lifetime. The X server only reads from it,
        // and only while `in_flight` is set, which gates every write here.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for ShmBuf {
    fn drop(&mut self) {
        // SAFETY: detaching a pointer we attached and never freed.
        unsafe { libc::shmdt(self.ptr as *const c_void) };
    }
}

pub struct X11Backend {
    conn: RustConnection,
    root: Window,
    window: Window,
    gc: Gcontext,
    depth: u8,
    outputs: Vec<Output>,
    bufs: [Option<ShmBuf>; 2],
    events: Vec<Event>,
    /// Base keycode and the flattened keysym table from `GetKeyboardMapping`.
    min_keycode: u8,
    syms_per_code: u8,
    keysyms: Vec<u32>,
    last_mods: (bool, bool, bool),
    size: (u16, u16),
}

impl X11Backend {
    pub fn new() -> Result<Self, String> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|e| format!("connect: {e}"))?;

        // MIT-SHM carries every frame; without it presentation would push the
        // pixels through the socket instead.
        conn.extension_information(shm::X11_EXTENSION_NAME)
            .map_err(|e| format!("shm query: {e}"))?
            .ok_or("MIT-SHM extension missing")?;

        let screen = &conn.setup().roots[screen_num];
        let (root, depth, visual) = (screen.root, screen.root_depth, screen.root_visual);
        let geom = conn
            .get_geometry(root)
            .map_err(|e| format!("geometry: {e}"))?
            .reply()
            .map_err(|e| format!("geometry: {e}"))?;
        let (w, h) = (geom.width, geom.height);

        // Freeze the screen before anything of ours is on it.
        let bright = capture_root(&conn, root, w, h)?;

        let window = conn.generate_id().map_err(|e| format!("window id: {e}"))?;
        conn.create_window(
            depth,
            window,
            root,
            0,
            0,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new()
                // Override-redirect keeps every window manager out of the way,
                // which is what makes this a modal overlay.
                .override_redirect(1)
                .background_pixel(screen.black_pixel)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::KEY_PRESS
                        | EventMask::KEY_RELEASE
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::STRUCTURE_NOTIFY,
                ),
        )
        .map_err(|e| format!("create window: {e}"))?;

        let gc = conn.generate_id().map_err(|e| format!("gc id: {e}"))?;
        conn.create_gc(gc, window, &xproto::CreateGCAux::new())
            .map_err(|e| format!("create gc: {e}"))?;

        conn.map_window(window).map_err(|e| format!("map: {e}"))?;
        conn.flush().map_err(|e| format!("flush: {e}"))?;

        grab_input(&conn, window)?;

        let setup = conn.setup();
        let (min_keycode, max_keycode) = (setup.min_keycode, setup.max_keycode);
        let mapping = conn
            .get_keyboard_mapping(min_keycode, max_keycode - min_keycode + 1)
            .map_err(|e| format!("keymap: {e}"))?
            .reply()
            .map_err(|e| format!("keymap: {e}"))?;

        let mut backend = Self {
            conn,
            root,
            window,
            gc,
            depth,
            outputs: vec![Output {
                name: "X11".into(),
                bright: Some(bright),
                logical: (w as u32, h as u32),
            }],
            bufs: [None, None],
            events: Vec::new(),
            min_keycode,
            syms_per_code: mapping.keysyms_per_keycode,
            keysyms: mapping.keysyms,
            last_mods: (false, false, false),
            size: (w, h),
        };

        // The overlay is up and owns input; tell the app so it can draw.
        backend.events.push(Event::Configured { output: 0, w: w as u32, h: h as u32 });
        backend.events.push(Event::Focus { output: 0 });
        if let Ok(Ok(p)) = backend.conn.query_pointer(root).map(|c| c.reply()) {
            backend.events.push(Event::PointerEnter {
                output: 0,
                x: p.root_x as f32,
                y: p.root_y as f32,
            });
        }
        Ok(backend)
    }

    fn keysym(&self, keycode: u8) -> u32 {
        let idx = (keycode.saturating_sub(self.min_keycode)) as usize * self.syms_per_code as usize;
        self.keysyms.get(idx).copied().unwrap_or(0)
    }

    /// X11 has no standalone modifier event; state rides along with each key
    /// and button event, so synthesise one whenever it changes.
    fn push_mods(&mut self, m: KeyButMask) {
        let now = (
            m.contains(KeyButMask::SHIFT),
            m.contains(KeyButMask::CONTROL),
            m.contains(KeyButMask::MOD1),
        );
        if now != self.last_mods {
            self.last_mods = now;
            self.events.push(Event::Modifiers { shift: now.0, ctrl: now.1, alt: now.2 });
        }
    }

    fn translate(&mut self, event: XEvent) {
        match event {
            XEvent::Expose(_) => {
                // Whatever we had is gone; ask for a full repaint.
                for buf in self.bufs.iter_mut().flatten() {
                    buf.pending.clear();
                    buf.pending.push(IRect::new(0, 0, self.size.0 as i32, self.size.1 as i32));
                }
                self.events.push(Event::FrameReady { output: 0 });
            }
            XEvent::MotionNotify(e) => {
                self.push_mods(e.state);
                self.events.push(Event::PointerMotion {
                    output: 0,
                    x: e.root_x as f32,
                    y: e.root_y as f32,
                });
            }
            XEvent::ButtonPress(e) | XEvent::ButtonRelease(e) => {
                self.push_mods(e.state);
                let pressed = matches!(event, XEvent::ButtonPress(_));
                let button = match e.detail {
                    1 => Button::Left,
                    3 => Button::Right,
                    _ => Button::Other,
                };
                self.events.push(Event::Button {
                    output: 0,
                    button,
                    pressed,
                    x: e.root_x as f32,
                    y: e.root_y as f32,
                });
            }
            XEvent::KeyPress(e) | XEvent::KeyRelease(e) => {
                self.push_mods(e.state);
                let pressed = matches!(event, XEvent::KeyPress(_));
                let shift = e.state.contains(KeyButMask::SHIFT);
                let mut key = map_keysym(self.keysym(e.detail));
                // Servers that don't emit ISO_Left_Tab still mean "backwards".
                if key == Key::Tab && shift {
                    key = Key::BackTab;
                }
                self.events.push(Event::Key { key, raw: e.detail as u32, pressed });
            }
            XEvent::ShmCompletion(e) => {
                for buf in self.bufs.iter_mut().flatten() {
                    if buf.seg == e.shmseg {
                        buf.in_flight = false;
                    }
                }
                self.events.push(Event::FrameReady { output: 0 });
            }
            XEvent::ConfigureNotify(e) => {
                if e.window == self.window && (e.width, e.height) != self.size {
                    self.size = (e.width, e.height);
                    self.outputs[0].logical = (e.width as u32, e.height as u32);
                    self.bufs = [None, None];
                    self.events.push(Event::Configured {
                        output: 0,
                        w: e.width as u32,
                        h: e.height as u32,
                    });
                }
            }
            XEvent::DestroyNotify(_) | XEvent::UnmapNotify(_) => {
                self.events.push(Event::Closed);
            }
            XEvent::Error(e) => {
                eprintln!("wtfsnip: x11 error: {e:?}");
            }
            _ => {}
        }
    }
}

impl Drop for X11Backend {
    fn drop(&mut self) {
        // Release the grabs before the window goes, so input returns to the
        // desktop even if we are unwinding from an error.
        let _ = self.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        // Detach segments before the connection closes.
        for buf in self.bufs.iter().flatten() {
            let _ = self.conn.shm_detach(buf.seg);
        }
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}

impl Backend for X11Backend {
    fn outputs(&self) -> &[Output] {
        &self.outputs
    }

    fn poll(&mut self, events: &mut Vec<Event>) -> Result<(), String> {
        // Startup and deferred events are already queued; don't block on the
        // socket when there is something to hand back.
        if self.events.is_empty() {
            let event = self
                .conn
                .wait_for_event()
                .map_err(|e| format!("wait_for_event: {e}"))?;
            self.translate(event);
        }
        while let Some(event) = self
            .conn
            .poll_for_event()
            .map_err(|e| format!("poll_for_event: {e}"))?
        {
            self.translate(event);
        }
        events.append(&mut self.events);
        Ok(())
    }

    fn present(
        &mut self,
        _output: usize,
        frame: &Pixmap,
        damage: &[IRect],
    ) -> Result<Present, String> {
        let (w, h) = self.size;
        let full = IRect::new(0, 0, w as i32, h as i32);

        for k in 0..2 {
            if self.bufs[k].as_ref().map(|b| b.size) != Some((w, h)) {
                self.bufs[k] = Some(ShmBuf::new(&self.conn, w, h)?);
            }
        }
        for buf in self.bufs.iter_mut().flatten() {
            push_repair(&mut buf.pending, damage, full);
        }

        // A buffer the server is still reading must not be touched.
        let Some(k) = self.bufs.iter().position(|b| b.as_ref().is_some_and(|b| !b.in_flight))
        else {
            return Ok(Present::Deferred);
        };

        let buf = self.bufs[k].as_mut().unwrap();
        let row = w as usize * 4;
        let rects = std::mem::take(&mut buf.pending);
        {
            let src = frame.data();
            let dst = buf.as_mut_slice();
            for r in &rects {
                let span = r.w as usize * 4;
                for y in r.y..r.y + r.h {
                    let off = y as usize * row + r.x as usize * 4;
                    for (d, s) in dst[off..off + span]
                        .chunks_exact_mut(4)
                        .zip(src[off..off + span].chunks_exact(4))
                    {
                        d[0] = s[2]; // B
                        d[1] = s[1]; // G
                        d[2] = s[0]; // R
                        d[3] = 0xff; // X
                    }
                }
            }
        }

        // One request per damaged rect, reading straight out of the segment.
        // `send_event = true` asks for the completion that clears `in_flight`.
        let seg = buf.seg;
        for r in &rects {
            self.conn
                .shm_put_image(
                    self.window,
                    self.gc,
                    w,
                    h,
                    r.x as u16,
                    r.y as u16,
                    r.w as u16,
                    r.h as u16,
                    r.x as i16,
                    r.y as i16,
                    self.depth,
                    ImageFormat::Z_PIXMAP.into(),
                    true,
                    seg,
                    0,
                )
                .map_err(|e| format!("shm_put_image: {e}"))?;
        }
        if !rects.is_empty() {
            self.bufs[k].as_mut().unwrap().in_flight = true;
        }
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(Present::Done)
    }

    fn request_frame(&mut self, _output: usize) {
        // Completion events already arrive after every present, so held-key
        // animation is driven without asking for anything extra.
    }

    /// EWMH `_NET_CLIENT_LIST_STACKING`, which every reasonably modern window
    /// manager maintains — a broader reach than the Wayland side's hyprctl.
    fn window_regions(&mut self) -> Vec<Vec<WinRegion>> {
        vec![ewmh_regions(&self.conn, self.root).unwrap_or_default()]
    }
}

/// Grab keyboard and pointer so the overlay is modal. Another client may hold a
/// grab for a moment (a just-released key binding, say), so retry briefly.
fn grab_input(conn: &RustConnection, window: Window) -> Result<(), String> {
    let cursor = crosshair_cursor(conn).unwrap_or(x11rb::NONE);
    for attempt in 0..20 {
        let kb = conn
            .grab_keyboard(true, window, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)
            .map_err(|e| format!("grab_keyboard: {e}"))?
            .reply()
            .map_err(|e| format!("grab_keyboard: {e}"))?;
        let ptr = conn
            .grab_pointer(
                true,
                window,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                cursor,
                x11rb::CURRENT_TIME,
            )
            .map_err(|e| format!("grab_pointer: {e}"))?
            .reply()
            .map_err(|e| format!("grab_pointer: {e}"))?;

        if kb.status == xproto::GrabStatus::SUCCESS && ptr.status == xproto::GrabStatus::SUCCESS {
            return Ok(());
        }
        let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
        let _ = conn.flush();
        if attempt < 19 {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    Err("could not grab keyboard/pointer (another client holds a grab)".into())
}

fn crosshair_cursor(conn: &RustConnection) -> Option<xproto::Cursor> {
    let font = conn.generate_id().ok()?;
    conn.open_font(font, b"cursor").ok()?;
    let cursor = conn.generate_id().ok()?;
    conn.create_glyph_cursor(
        cursor,
        font,
        font,
        XC_CROSSHAIR,
        XC_CROSSHAIR + 1,
        0,
        0,
        0,
        u16::MAX,
        u16::MAX,
        u16::MAX,
    )
    .ok()?;
    let _ = conn.close_font(font);
    Some(cursor)
}

/// Grab the whole root as the frozen backdrop.
fn capture_root(conn: &RustConnection, root: Window, w: u16, h: u16) -> Result<Pixmap, String> {
    let img = conn
        .get_image(ImageFormat::Z_PIXMAP, root, 0, 0, w, h, !0)
        .map_err(|e| format!("get_image: {e}"))?
        .reply()
        .map_err(|e| format!("get_image: {e}"))?;

    let mut pix = Pixmap::new(w as u32, h as u32).ok_or("capture: bad size")?;
    let dst = pix.data_mut();
    // TrueColor visuals on little-endian hosts lay Z_PIXMAP out as BGRX, the
    // same order wl_shm hands us.
    for (o, s) in dst.chunks_exact_mut(4).zip(img.data.chunks_exact(4)) {
        o[0] = s[2]; // R <- B
        o[1] = s[1]; // G
        o[2] = s[0]; // B <- R
        o[3] = 0xff; // opaque
    }
    Ok(pix)
}

fn ewmh_regions(conn: &RustConnection, root: Window) -> Option<Vec<WinRegion>> {
    let atom = |name: &str| -> Option<xproto::Atom> {
        Some(conn.intern_atom(true, name.as_bytes()).ok()?.reply().ok()?.atom)
    };
    let list_atom = atom("_NET_CLIENT_LIST_STACKING").or_else(|| atom("_NET_CLIENT_LIST"))?;

    let reply = conn
        .get_property(false, root, list_atom, xproto::AtomEnum::WINDOW, 0, u32::MAX)
        .ok()?
        .reply()
        .ok()?;
    let windows: Vec<Window> = reply.value32()?.collect();

    let mut regions = Vec::new();
    // Stacking order runs bottom to top; topmost first suits targeting better.
    for win in windows.into_iter().rev() {
        let Ok(attrs) = conn.get_window_attributes(win).map(|c| c.reply()) else {
            continue;
        };
        match attrs {
            Ok(a) if a.map_state == MapState::VIEWABLE => {}
            _ => continue,
        }
        let Ok(Ok(geom)) = conn.get_geometry(win).map(|c| c.reply()) else { continue };
        // Geometry is parent-relative; translating through the root gives the
        // absolute position regardless of reparenting decorations.
        let Ok(Ok(pos)) = conn.translate_coordinates(win, root, 0, 0).map(|c| c.reply()) else {
            continue;
        };
        if geom.width == 0 || geom.height == 0 {
            continue;
        }
        regions.push(WinRegion {
            x: pos.dst_x as f32,
            y: pos.dst_y as f32,
            w: geom.width as f32,
            h: geom.height as f32,
            floating: false,
            label: wm_class(conn, win).unwrap_or_default(),
        });
    }
    Some(regions)
}

/// The instance half of `WM_CLASS`, matching what the Hyprland path labels
/// windows with.
fn wm_class(conn: &RustConnection, win: Window) -> Option<String> {
    let reply = conn
        .get_property(false, win, xproto::AtomEnum::WM_CLASS, xproto::AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    let raw = reply.value;
    // Two NUL-terminated strings: instance then class.
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    Some(String::from_utf8_lossy(&raw[..end]).into_owned())
}

fn map_keysym(sym: u32) -> Key {
    match sym {
        XK_ESCAPE => Key::Escape,
        XK_RETURN | XK_KP_ENTER => Key::Enter,
        XK_TAB => Key::Tab,
        XK_ISO_LEFT_TAB => Key::BackTab,
        XK_LEFT => Key::Left,
        XK_RIGHT => Key::Right,
        XK_UP => Key::Up,
        XK_DOWN => Key::Down,
        _ => Key::Other,
    }
}

/// Fold a frame's damage into a buffer's backlog, collapsing to a full-surface
/// repair once the piecewise list stops being the cheaper option.
fn push_repair(pending: &mut Vec<IRect>, rects: &[IRect], full: IRect) {
    if pending.first() == Some(&full) {
        return;
    }
    pending.extend_from_slice(rects);
    let area: i64 = pending.iter().map(|r| r.area()).sum();
    if pending.len() > REPAIR_LIMIT || area * 2 >= full.area() {
        pending.clear();
        pending.push(full);
    }
}
