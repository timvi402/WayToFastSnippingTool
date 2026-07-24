//! Wayland backend: wlr-screencopy to freeze each output, wlr-layer-shell for
//! the overlays, and wl_shm buffers for presentation.
//!
//! The backend is split into [`WaylandBackend`] (owns the event queue) and
//! [`State`] (owns everything SCTK dispatches into). Keeping them as separate
//! fields is what lets `poll` call `self.queue.blocking_dispatch(&mut
//! self.state)` — two disjoint borrows — instead of fighting a self-reference.

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT, BTN_RIGHT},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
};
use tiny_skia::Pixmap;
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::{Backend, Button, Event, Key, Output, Present};
use crate::render::IRect;
use crate::windows::{self, WinRegion};

/// Once a buffer's repair backlog grows past this many rects, redrawing the
/// whole surface is cheaper than tracking the pieces.
const REPAIR_LIMIT: usize = 64;

/// One of the two shm buffers an overlay alternates between.
///
/// While the compositor holds a buffer we draw into the other one, so each
/// buffer accumulates the damage of every frame it sat out; `pending` is that
/// backlog, replayed the next time the buffer comes free.
struct BufSlot {
    buffer: Buffer,
    size: (u32, u32),
    pending: Vec<IRect>,
}

/// Per-output Wayland state, parallel to `State::outputs`.
struct Monitor {
    output: wl_output::WlOutput,
    // Capture, in physical pixels.
    capture_buffer: Option<Buffer>,
    phys_w: u32,
    phys_h: u32,
    stride: u32,
    y_invert: bool,
    copied: bool,
    // Overlay.
    layer: Option<LayerSurface>,
    configured: bool,
    bufs: [Option<BufSlot>; 2],
}

impl Monitor {
    fn new(output: wl_output::WlOutput) -> Self {
        Self {
            output,
            capture_buffer: None,
            phys_w: 0,
            phys_h: 0,
            stride: 0,
            y_invert: false,
            copied: false,
            layer: None,
            configured: false,
            bufs: [None, None],
        }
    }
}

pub struct State {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    compositor: CompositorState,
    layer_shell: LayerShell,
    screencopy: ZwlrScreencopyManagerV1,
    capture_pool: SlotPool,
    render_pool: SlotPool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    monitors: Vec<Monitor>,
    outputs: Vec<Output>,
    events: Vec<Event>,
}

impl State {
    fn index_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.monitors
            .iter()
            .position(|m| m.layer.as_ref().is_some_and(|l| l.wl_surface() == surface))
    }

    /// Convert a finished capture into the frozen pixmap the app crops from.
    fn build_bright(&mut self, i: usize) {
        let Self { monitors, outputs, capture_pool, .. } = self;
        let m = &mut monitors[i];
        let Some(buffer) = m.capture_buffer.as_ref() else { return };
        let Some(canvas) = buffer.canvas(capture_pool) else { return };
        let (w, h, stride) = (m.phys_w, m.phys_h, m.stride);
        let mut pix = Pixmap::new(w, h).unwrap();
        let dst = pix.data_mut();
        for y in 0..h as usize {
            let src_y = if m.y_invert { h as usize - 1 - y } else { y };
            let row = &canvas[src_y * stride as usize..src_y * stride as usize + w as usize * 4];
            let out = &mut dst[y * w as usize * 4..(y + 1) * w as usize * 4];
            for (o, s) in out.chunks_exact_mut(4).zip(row.chunks_exact(4)) {
                o[0] = s[2]; // R <- B
                o[1] = s[1]; // G
                o[2] = s[0]; // B <- R
                o[3] = 0xff; // opaque
            }
        }
        outputs[i].bright = Some(pix);
        m.capture_buffer = None; // free the capture slot
    }

    /// Raise the overlay for any output whose frozen frame has landed, so a
    /// slow output never holds up the rest.
    fn create_ready_layers(&mut self, qh: &QueueHandle<Self>) {
        for i in 0..self.monitors.len() {
            if self.outputs[i].bright.is_none() || self.monitors[i].layer.is_some() {
                continue;
            }
            let output = self.monitors[i].output.clone();
            let surface = self.compositor.create_surface(qh);
            let layer = self.layer_shell.create_layer_surface(
                qh,
                surface,
                Layer::Overlay,
                Some("wtfsnip"),
                Some(&output),
            );
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_exclusive_zone(-1);
            // Exclusive: a modal screenshot selector should take keys
            // immediately (Esc / arrows / Enter) without needing a click first.
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            layer.set_size(0, 0);
            layer.commit();
            self.monitors[i].layer = Some(layer);
        }
    }
}

pub struct WaylandBackend {
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    state: State,
}

impl WaylandBackend {
    /// Connect, enumerate outputs and get a capture request in flight for each
    /// one. Returns as soon as the requests are on the wire; captures complete
    /// and overlays appear during [`Backend::poll`].
    pub fn new() -> Result<Self, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("connect: {e}"))?;
        let (globals, mut queue) =
            registry_queue_init(&conn).map_err(|e| format!("registry: {e}"))?;
        let qh = queue.handle();

        let compositor = CompositorState::bind(&globals, &qh)
            .map_err(|_| "wl_compositor missing".to_string())?;
        let layer_shell =
            LayerShell::bind(&globals, &qh).map_err(|_| "wlr-layer-shell missing".to_string())?;
        let shm = Shm::bind(&globals, &qh).map_err(|_| "wl_shm missing".to_string())?;
        let screencopy: ZwlrScreencopyManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "wlr-screencopy missing".to_string())?;

        let capture_pool = SlotPool::new(1920 * 1080 * 4, &shm).map_err(|e| format!("pool: {e}"))?;
        let render_pool = SlotPool::new(1920 * 1080 * 4, &shm).map_err(|e| format!("pool: {e}"))?;

        let mut state = State {
            registry_state: RegistryState::new(&globals),
            seat_state: SeatState::new(&globals, &qh),
            output_state: OutputState::new(&globals, &qh),
            shm,
            compositor,
            layer_shell,
            screencopy,
            capture_pool,
            render_pool,
            keyboard: None,
            pointer: None,
            monitors: Vec::new(),
            outputs: Vec::new(),
            events: Vec::new(),
        };

        // Enumerate outputs.
        queue.roundtrip(&mut state).map_err(|e| format!("roundtrip: {e}"))?;

        let outputs: Vec<wl_output::WlOutput> = state.output_state.outputs().collect();
        if outputs.is_empty() {
            return Err("no outputs".into());
        }
        for output in outputs {
            let idx = state.monitors.len();
            let name = state
                .output_state
                .info(&output)
                .and_then(|i| i.name)
                .unwrap_or_default();
            state.screencopy.capture_output(0, &output, &qh, idx);
            state.monitors.push(Monitor::new(output));
            state.outputs.push(Output { name, bright: None, logical: (0, 0) });
        }
        // Get the capture requests onto the wire before the caller does
        // anything else (it has hyprctl to run).
        conn.flush().map_err(|e| format!("flush: {e}"))?;

        Ok(Self { queue, qh, state })
    }
}

impl Backend for WaylandBackend {
    fn outputs(&self) -> &[Output] {
        &self.state.outputs
    }

    fn poll(&mut self, events: &mut Vec<Event>) -> Result<(), String> {
        // Disjoint field borrows: the queue dispatches into the state.
        self.queue
            .blocking_dispatch(&mut self.state)
            .map_err(|e| format!("dispatch: {e}"))?;
        self.state.create_ready_layers(&self.qh);
        events.append(&mut self.state.events);
        Ok(())
    }

    fn present(
        &mut self,
        output: usize,
        frame: &Pixmap,
        damage: &[IRect],
    ) -> Result<Present, String> {
        let (lw, lh) = self.state.outputs[output].logical;
        if lw == 0 || lh == 0 || self.state.monitors[output].layer.is_none() {
            return Ok(Present::Done);
        }
        let full = IRect::new(0, 0, lw as i32, lh as i32);
        let stride = lw as i32 * 4;

        // Keep two correctly-sized buffers so a frame never waits on the one
        // the compositor is currently scanning out.
        for k in 0..2 {
            if self.state.monitors[output].bufs[k].as_ref().map(|s| s.size) == Some((lw, lh)) {
                continue;
            }
            let (buffer, _) = self
                .state
                .render_pool
                .create_buffer(lw as i32, lh as i32, stride, wl_shm::Format::Xrgb8888)
                .map_err(|e| format!("render buffer: {e}"))?;
            self.state.monitors[output].bufs[k] =
                Some(BufSlot { buffer, size: (lw, lh), pending: vec![full] });
        }

        let State { monitors, render_pool, .. } = &mut self.state;
        let m = &mut monitors[output];
        for slot in m.bufs.iter_mut().flatten() {
            push_repair(&mut slot.pending, damage, full);
        }

        let Monitor { bufs, layer, .. } = m;
        let surface = layer.as_ref().unwrap().wl_surface().clone();

        // Present through whichever buffer the compositor has released.
        let free = bufs
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|s| s.buffer.canvas(render_pool).is_some()));
        let Some(k) = free else {
            surface.frame(&self.qh, surface.clone());
            surface.commit();
            return Ok(Present::Deferred);
        };

        let slot = bufs[k].as_mut().unwrap();
        let Some(canvas) = slot.buffer.canvas(render_pool) else {
            return Ok(Present::Deferred);
        };
        let src = frame.data();
        let row = lw as usize * 4;
        for r in &slot.pending {
            let span = r.w as usize * 4;
            for y in r.y..r.y + r.h {
                let off = y as usize * row + r.x as usize * 4;
                let dst = &mut canvas[off..off + span];
                for (d, s) in dst.chunks_exact_mut(4).zip(src[off..off + span].chunks_exact(4)) {
                    d[0] = s[2]; // B
                    d[1] = s[1]; // G
                    d[2] = s[0]; // R
                    d[3] = 0xff; // X
                }
            }
            surface.damage_buffer(r.x, r.y, r.w, r.h);
        }
        slot.pending.clear();

        slot.buffer.attach_to(&surface).map_err(|e| format!("attach: {e}"))?;
        layer.as_ref().unwrap().commit();
        Ok(Present::Done)
    }

    fn request_frame(&mut self, output: usize) {
        if let Some(layer) = self.state.monitors[output].layer.as_ref() {
            let surface = layer.wl_surface();
            surface.frame(&self.qh, surface.clone());
            surface.commit();
        }
    }

    /// Hyprland's `hyprctl -j`, keyed by output name. Other compositors expose
    /// no equivalent, so targeting is simply absent there.
    fn window_regions(&mut self) -> Vec<Vec<WinRegion>> {
        let mut by_name = windows::regions_by_output();
        self.state
            .outputs
            .iter()
            .map(|o| by_name.remove(&o.name).unwrap_or_default())
            .collect()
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

fn map_key(sym: Keysym) -> Key {
    match sym {
        Keysym::Escape => Key::Escape,
        Keysym::Return | Keysym::KP_Enter => Key::Enter,
        Keysym::Tab => Key::Tab,
        Keysym::ISO_Left_Tab => Key::BackTab,
        Keysym::Left => Key::Left,
        Keysym::Right => Key::Right,
        Keysym::Up => Key::Up,
        Keysym::Down => Key::Down,
        _ => Key::Other,
    }
}

// --- Screencopy dispatch ---------------------------------------------------

impl Dispatch<ZwlrScreencopyManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwlrScreencopyManagerV1,
        _: <ZwlrScreencopyManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, usize> for State {
    fn event(
        state: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: <ZwlrScreencopyFrameV1 as Proxy>::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_screencopy_frame_v1::Event as Ev;
        match event {
            Ev::Buffer { format, width, height, stride } => {
                if state.monitors[idx].copied {
                    return;
                }
                let fmt = format.into_result().unwrap_or(wl_shm::Format::Argb8888);
                {
                    let m = &mut state.monitors[idx];
                    m.phys_w = width;
                    m.phys_h = height;
                    m.stride = stride;
                }
                match state
                    .capture_pool
                    .create_buffer(width as i32, height as i32, stride as i32, fmt)
                {
                    Ok((buffer, _)) => {
                        frame.copy(buffer.wl_buffer());
                        let m = &mut state.monitors[idx];
                        m.capture_buffer = Some(buffer);
                        m.copied = true;
                    }
                    Err(e) => {
                        eprintln!("wtfsnip: capture buffer: {e}");
                        state.events.push(Event::Closed);
                    }
                }
            }
            Ev::Flags { flags } => {
                if let Ok(f) = flags.into_result() {
                    state.monitors[idx].y_invert =
                        f.contains(zwlr_screencopy_frame_v1::Flags::YInvert);
                }
            }
            Ev::Ready { .. } => state.build_bright(idx),
            Ev::Failed => {
                eprintln!("wtfsnip: screencopy failed on output {idx}");
                state.events.push(Event::Closed);
            }
            _ => {}
        }
    }
}

// --- SCTK handlers ---------------------------------------------------------

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if let Some(output) = self.index_of(surface) {
            self.events.push(Event::FrameReady { output });
        }
    }
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.events.push(Event::Closed);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let Some(i) = self.monitors.iter().position(|m| m.layer.as_ref() == Some(layer)) else {
            return;
        };
        let (mut w, mut h) = configure.new_size;
        if w == 0 || h == 0 {
            // Fall back to the capture size if the compositor left it to us.
            w = self.monitors[i].phys_w;
            h = self.monitors[i].phys_h;
        }
        self.monitors[i].configured = true;
        self.outputs[i].logical = (w, h);
        self.events.push(Event::Configured { output: i, w, h });
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kb);
            }
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(ptr);
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        _: Capability,
    ) {
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for State {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        if let Some(output) = self.index_of(surface) {
            self.events.push(Event::Focus { output });
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if let Some(output) = self.index_of(surface) {
            self.events.push(Event::Unfocus { output });
        }
    }

    // Held-key state is tracked via press/release, so synthetic repeats are
    // deliberately ignored.
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.events.push(Event::Key {
            key: map_key(event.keysym),
            raw: event.raw_code,
            pressed: true,
        });
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.events.push(Event::Key {
            key: map_key(event.keysym),
            raw: event.raw_code,
            pressed: false,
        });
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        m: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.events.push(Event::Modifiers { shift: m.shift, ctrl: m.ctrl, alt: m.alt });
    }
}

impl PointerHandler for State {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let Some(output) = self.index_of(&event.surface) else { continue };
            let (x, y) = (event.position.0 as f32, event.position.1 as f32);
            let ev = match event.kind {
                PointerEventKind::Enter { .. } => Event::PointerEnter { output, x, y },
                PointerEventKind::Leave { .. } => Event::PointerLeave { output },
                PointerEventKind::Motion { .. } => Event::PointerMotion { output, x, y },
                PointerEventKind::Press { button, .. } => Event::Button {
                    output,
                    button: map_button(button),
                    pressed: true,
                    x,
                    y,
                },
                PointerEventKind::Release { button, .. } => Event::Button {
                    output,
                    button: map_button(button),
                    pressed: false,
                    x,
                    y,
                },
                PointerEventKind::Axis { .. } => continue,
            };
            self.events.push(ev);
        }
    }
}

fn map_button(button: u32) -> Button {
    match button {
        BTN_LEFT => Button::Left,
        BTN_RIGHT => Button::Right,
        _ => Button::Other,
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(State);
delegate_output!(State);
delegate_shm!(State);
delegate_seat!(State);
delegate_keyboard!(State);
delegate_pointer!(State);
delegate_layer!(State);
delegate_registry!(State);
