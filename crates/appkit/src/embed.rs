//! A host that takes the first titled window, for a process whose own
//! toolkit window carries the program's window.
//!
//! The first window is made with a Wayland surface that has no role, and the
//! host decides what it becomes: Cordial's makes it a subsurface of a libadwaita
//! window. Pairs with [`crate::decor::embed`], which leaves the chrome to the
//! host.
//!
//! Only the first titled window, once. Panels, popups and the windows made
//! after it are ordinary SDL windows, and so is a window that is remade
//! (SDL cannot change a window's graphics API in place, and a guest asking
//! for OpenGL gets a new one).

use std::ffi::CStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::window::style;

pub struct Embedder {
    /// Take the window just made. False leaves it to be destroyed and an
    /// ordinary window made in its place. Called on the video thread.
    pub adopt: fn(window: sdl3::Window) -> bool,
}

static EMBEDDER: OnceLock<Embedder> = OnceLock::new();
static CLAIMED: AtomicBool = AtomicBool::new(false);

/// Hand the first titled window to `embedder`. Once; later calls are
/// ignored.
pub fn install(embedder: Embedder) {
    let _ = EMBEDDER.set(embedder);
}

/// The window for a toplevel the host takes, or `None` when this one is for
/// SDL: nothing installed, not the first titled window, or the host refused.
pub(crate) fn make_toplevel(
    style_mask: usize,
    panel: bool,
    title: &CStr,
    width: i32,
    height: i32,
    flags: u64,
) -> Option<sdl3::Window> {
    let embedder = EMBEDDER.get()?;
    if style_mask & style::TITLED == 0 || style_mask & style::UTILITY_WINDOW != 0 || panel {
        return None;
    }
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return None;
    }
    // Shown, unlike an ordinary window made hidden: a surface with no role
    // maps when the host gives it one and a buffer, and SDL has no shell
    // surface to show or hide.
    let window = sdl3::video::create_window_with_options(&sdl3::video::WindowOptions {
        title,
        width,
        height,
        flags: flags & !sdl3::video::flags::HIDDEN,
        wayland_surface_role_custom: true,
    })?;
    if (embedder.adopt)(window) {
        return Some(window);
    }
    sdl3::video::destroy_window(window);
    None
}
