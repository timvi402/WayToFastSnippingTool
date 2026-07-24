//! wtfsnip — a snappy Wayland region screenshot tool.
//!
//! Freezes each output, shows a fullscreen overlay styled after the
//! illogical-impulse region selector, lets you pick a rectangle with the mouse
//! or keyboard, then crops and copies it to the clipboard.
//!
//! The selector logic lives in [`app`] and the renderer in [`render`]; both are
//! display-server agnostic. Everything that talks a windowing protocol sits
//! behind [`platform::Backend`].

mod app;
mod config;
mod platform;
mod render;
mod selection;
mod theme;
mod windows;

use app::App;
use platform::{wayland::WaylandBackend, x11::X11Backend, Backend};

fn main() {
    if let Err(e) = run() {
        eprintln!("wtfsnip: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    // Prefer Wayland when a session is present, fall back to X11. Constructing
    // a backend also freezes every output and gets the overlay(s) started.
    let mut backend: Box<dyn Backend> = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Box::new(WaylandBackend::new()?)
    } else if std::env::var_os("DISPLAY").is_some() {
        Box::new(X11Backend::new()?)
    } else {
        return Err("no WAYLAND_DISPLAY or DISPLAY in the environment".into());
    };

    let mut app = App::new(backend.outputs().len());

    // Window geometry for click-to-grab targeting. Each backend sources this
    // however its environment allows (hyprctl, EWMH); it's best-effort and may
    // be empty, in which case targeting is simply off.
    for (idx, regions) in backend.window_regions().into_iter().enumerate() {
        app.set_window_regions(idx, regions);
    }

    let mut events = Vec::new();
    loop {
        backend.poll(&mut events)?;
        for event in events.drain(..) {
            app.handle(event);
        }
        if app.finish {
            app.take_shot(backend.as_ref());
        }
        if app.exit {
            return Ok(());
        }
        app.draw_dirty(backend.as_mut());
    }
}
