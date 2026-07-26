//! Display-server backends.
//!
//! Everything outside this module — the renderer, the selection model, theming,
//! config — is display-server agnostic. Only the code in here knows how pixels
//! reach the screen and how input arrives. A backend is responsible for:
//!
//! - freezing every output up front and handing over the captures,
//! - putting a fullscreen, input-grabbing overlay on each one,
//! - presenting frames given damage rectangles,
//! - and normalising native input into [`Event`].
//!
//! The interface is **pull-based**: a backend buffers its native events and
//! drains them into a caller-owned `Vec` on [`Backend::poll`]. That keeps
//! callback-driven toolkits (SCTK dispatches into handler traits, which need
//! `&mut Self`) entirely on their own side of the boundary, rather than forcing
//! the shared app state to implement protocol-specific traits.

use crate::render::IRect;
use crate::windows::WinRegion;
use tiny_skia::Pixmap;

pub mod wayland;
pub mod x11;

/// One frozen screen and the overlay covering it.
pub struct Output {
    pub name: String,
    /// The frozen capture, at physical resolution. Crops are taken from this,
    /// so it keeps full detail regardless of the overlay's logical size.
    ///
    /// `None` until the capture completes; guaranteed `Some` from this output's
    /// first [`Event::Configured`] onward, since a backend only raises an
    /// overlay once it has something frozen to put under it.
    pub bright: Option<Pixmap>,
    /// Overlay size in logical pixels. `(0, 0)` until the backend has reported
    /// an [`Event::Configured`] for this output.
    pub logical: (u32, u32),
}

impl Output {
    /// Physical-per-logical pixel ratio, used to map a logical selection onto
    /// the full-resolution capture.
    pub fn scale(&self) -> (f32, f32) {
        let Some(bright) = self.bright.as_ref() else { return (1.0, 1.0) };
        (
            bright.width() as f32 / self.logical.0.max(1) as f32,
            bright.height() as f32 / self.logical.1.max(1) as f32,
        )
    }
}

/// Which pointer button an event refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Other,
}

/// Keys the selector actually acts on, normalised away from any keysym table.
///
/// `Other` still carries a press/release so held-key bookkeeping stays exact —
/// the app defers exiting until every physically-held key is up, so that key
/// releases don't leak to whatever regains focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Enter,
    Tab,
    /// Shift+Tab (X11 `ISO_Left_Tab`), which cycles the window picker backwards.
    BackTab,
    Left,
    Right,
    Up,
    Down,
    Other,
}

/// A normalised input or lifecycle event.
///
/// `output` is an index into [`Backend::outputs`].
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// The overlay for this output is mapped and drawable at this logical size.
    /// Sent again if it is ever resized.
    Configured { output: usize, w: u32, h: u32 },
    /// Keyboard focus arrived on / left this output's overlay.
    Focus { output: usize },
    Unfocus { output: usize },
    PointerEnter { output: usize, x: f32, y: f32 },
    PointerLeave { output: usize },
    PointerMotion { output: usize, x: f32, y: f32 },
    Button {
        output: usize,
        button: Button,
        pressed: bool,
        x: f32,
        y: f32,
    },
    /// Carries no output: keys go to whichever overlay currently has focus,
    /// which the caller tracks from [`Event::Focus`].
    Key {
        key: Key,
        /// Platform keycode, used only to pair presses with releases.
        raw: u32,
        pressed: bool,
    },
    Modifiers { shift: bool, ctrl: bool, alt: bool },
    /// The backend is ready to accept another frame for this output, after an
    /// earlier [`Present::Deferred`] or a requested animation tick.
    FrameReady { output: usize },
    /// The session ended (overlay closed, or a fatal protocol error).
    Closed,
}

/// Outcome of a [`Backend::present`] attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Present {
    /// The frame was committed.
    Done,
    /// Nothing was free to draw into. The backend has folded the damage into
    /// its own backlog and will emit [`Event::FrameReady`] when it can accept
    /// the frame; the caller should keep the output marked dirty and retry.
    Deferred,
}

pub trait Backend {
    /// The frozen outputs, indexed exactly as [`Event`] refers to them.
    fn outputs(&self) -> &[Output];

    /// Block until at least one event is available, then drain everything
    /// pending into `events`.
    fn poll(&mut self, events: &mut Vec<Event>) -> Result<(), String>;

    /// Push the damaged parts of `frame` to an output's overlay.
    ///
    /// `frame` is a full-size logical-resolution composite; `damage` lists the
    /// rects that changed since the last presented frame. A backend may need to
    /// repaint more than `damage` (its buffer could be several frames stale),
    /// which is its own business to track.
    fn present(
        &mut self,
        output: usize,
        frame: &Pixmap,
        damage: &[IRect],
    ) -> Result<Present, String>;

    /// Ask for an [`Event::FrameReady`] on the next display refresh, to drive
    /// held-key motion without spinning.
    fn request_frame(&mut self, output: usize);

    /// Best-effort geometry of targetable windows, one list per output, in that
    /// output's logical coordinates.
    ///
    /// There is no portable way to ask for this, so each backend uses whatever
    /// its environment offers (a compositor's IPC, EWMH properties, …) and
    /// returns empty lists when nothing is available — window targeting simply
    /// switches off and the rest of the selector still works.
    fn window_regions(&mut self) -> Vec<Vec<WinRegion>> {
        vec![Vec::new(); self.outputs().len()]
    }
}
