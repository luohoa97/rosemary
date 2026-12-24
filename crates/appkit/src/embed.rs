//! A host that takes every titled window, for a process whose own toolkit
//! window carries the program's window.
//!
//! A window is made with a Wayland surface that has no role, and the host
//! decides what it becomes: Cordial's makes it a subsurface of a libadwaita
//! window of its own. Pairs with [`crate::decor::embed`], which leaves the
//! chrome to the host.
//!
//! Every titled window is the host's, not only the first, and a window that is
//! remade stays where it was: SDL cannot change a window's graphics API in
//! place, and a guest asking for OpenGL gets a new SDL window for the same
//! `NSWindow`. Made as an ordinary toplevel, the new one would be a second
//! window with a titlebar of its own beside the host's, and the old one's
//! subsurface would go with it. So the host is told which window replaces
//! which. Panels, utility windows, popups and the windows that are not
//! toplevels at all are ordinary SDL windows.

use std::ffi::CStr;
use std::sync::OnceLock;

use crate::window::style;

pub struct Embedder {
    /// Take the window just made, which is titled `title` and was asked for at
    /// `size`. False leaves it to be destroyed and an ordinary window made in
    /// its place. Called on the video thread.
    pub adopt: fn(window: sdl3::Window, title: &CStr, size: (i32, i32)) -> bool,
    /// `new` takes `old`'s place, which is about to be destroyed. False leaves
    /// `new` to be destroyed and an ordinary window made. Only asked of a
    /// window for which `hosts` said yes.
    pub replace: fn(old: sdl3::Window, new: sdl3::Window) -> bool,
    /// Whether the host holds this window.
    pub hosts: fn(window: sdl3::Window) -> bool,
    /// The program titled a window the host holds.
    pub retitle: fn(window: sdl3::Window, title: &str),
    /// Make a window the host holds full screen, or take it back. `None` when
    /// it does not hold it. `Some(false)` is a request it could not make.
    pub fullscreen: fn(window: sdl3::Window, on: bool) -> Option<bool>,
    /// The guest was about to be sent Cmd+Q or Cmd+W at `window`, pressed or
    /// (`down` false) let go. True when the host takes it, and the key is not
    /// delivered: asked through the
    /// program, a quit or close brings up the program's own confirmation
    /// (Roblox's leave popup), where the host wants the quit to be its own.
    pub command_key: fn(window: sdl3::Window, chord: CommandChord, down: bool) -> bool,
}

/// A Command chord that quits or closes, as the guest would read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandChord {
    /// Cmd+Q, the application menu's Quit.
    Quit,
    /// Cmd+W, the window's Close.
    Close,
}

static EMBEDDER: OnceLock<Embedder> = OnceLock::new();

/// Hand every titled window to `embedder`. Once; later calls are ignored.
pub fn install(embedder: Embedder) {
    let _ = EMBEDDER.set(embedder);
}

/// Where a window comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// An `NSWindow` that was just made.
    New,
    /// An `NSWindow` whose SDL window `old` is being replaced.
    Remake { old: sdl3::Window },
}

/// What a window is made as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// An ordinary SDL window.
    Ordinary,
    /// A new window for the host to take.
    Adopt,
    /// A window for the host to give the old one's place.
    Replace,
}

/// Whether the host may have a window of this style: a titled one that is
/// neither a utility window nor a panel, which is a tool palette or an HUD and
/// is not what a user closes the program by.
fn eligible(style_mask: usize, panel: bool) -> bool {
    style_mask & style::TITLED != 0 && style_mask & style::UTILITY_WINDOW == 0 && !panel
}

/// `hosted` is whether the host holds the window being replaced, if any.
fn plan(style_mask: usize, panel: bool, hosted: bool) -> Plan {
    match (eligible(style_mask, panel), hosted) {
        (false, _) => Plan::Ordinary,
        (true, true) => Plan::Replace,
        (true, false) => Plan::Adopt,
    }
}

/// The window for a toplevel the host takes, or `None` when this one is for
/// SDL: nothing installed, not a window for the host, or the host refused.
pub(crate) fn make_toplevel(
    origin: Origin,
    style_mask: usize,
    panel: bool,
    title: &CStr,
    width: i32,
    height: i32,
    flags: u64,
) -> Option<sdl3::Window> {
    let embedder = EMBEDDER.get()?;
    let old = match origin {
        Origin::New => None,
        Origin::Remake { old } => Some(old),
    };
    let hosted = old.is_some_and(|old| (embedder.hosts)(old));
    let plan = plan(style_mask, panel, hosted);
    if plan == Plan::Ordinary {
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
    let taken = match (plan, old) {
        (Plan::Replace, Some(old)) => (embedder.replace)(old, window),
        _ => (embedder.adopt)(window, title, (width, height)),
    };
    if taken {
        return Some(window);
    }
    sdl3::video::destroy_window(window);
    None
}

/// Whether the host holds `window`, and so decides its size.
pub(crate) fn hosts(window: sdl3::Window) -> bool {
    EMBEDDER
        .get()
        .is_some_and(|embedder| (embedder.hosts)(window))
}

/// The program titled `window`. The host decides whether that is its title.
pub(crate) fn retitle(window: sdl3::Window, title: &str) {
    if let Some(embedder) = EMBEDDER.get()
        && (embedder.hosts)(window)
    {
        (embedder.retitle)(window, title);
    }
}

/// Offer a Command chord to the host before the guest sees it: true when the
/// host took it and the key is to be withheld.
pub(crate) fn command_key(window: sdl3::Window, chord: CommandChord, down: bool) -> bool {
    match EMBEDDER.get() {
        Some(embedder) if (embedder.hosts)(window) => (embedder.command_key)(window, chord, down),
        _ => false,
    }
}

/// Ask the host to make `window` full screen, or take it back: `None` when
/// the host does not hold it and SDL is to be asked instead.
pub(crate) fn set_fullscreen(window: sdl3::Window, on: bool) -> Option<bool> {
    (EMBEDDER.get()?.fullscreen)(window, on)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLED: usize = style::TITLED;

    #[test]
    fn a_titled_window_is_the_hosts_and_the_other_kinds_are_not() {
        assert!(eligible(TITLED, false));
        assert!(!eligible(0, false), "borderless");
        assert!(!eligible(TITLED, true), "a panel");
        assert!(!eligible(TITLED | style::UTILITY_WINDOW, false));
    }

    #[test]
    fn a_remade_window_keeps_its_host_and_a_new_one_gets_one() {
        assert_eq!(plan(TITLED, false, false), Plan::Adopt);
        assert_eq!(plan(TITLED, false, true), Plan::Replace);
    }

    #[test]
    fn a_window_that_stopped_being_titled_is_left_to_sdl_even_when_it_was_hosted() {
        assert_eq!(plan(0, false, true), Plan::Ordinary);
        assert_eq!(plan(TITLED, true, true), Plan::Ordinary);
    }

    #[test]
    fn nothing_is_asked_of_a_host_that_is_not_installed() {
        // No embedder in a test run, as in a run with ROSEMARY_HOST unset.
        assert_eq!(set_fullscreen(std::ptr::null_mut(), true), None);
        retitle(std::ptr::null_mut(), "x");
    }
}
