//! A window of the embedding process to show web views over.
//!
//! By default every web view is a window on a private Wayland compositor and
//! its pixels are composited into the AppKit view (`engine.rs`). A process
//! that already owns a GTK 4 window on the user's display, as `rosemary`'s
//! `host_embed` does for `ROSEMARY_HOST=cordial-adw`, can install a [`Host`]
//! instead: each web view is then an `AdwDialog` presented over that window
//! (`dialog.rs`), or a modal window transient for it where libadwaita is
//! older than 1.5, on the host's own display, and nothing is composited.
//!
//! This is a hook and not a dependency in the same way as
//! `appkit::embed::install`: this crate does not know who the host is, and the
//! host does not link this crate. Cordial-specific in use; the hook itself has
//! nothing of Cordial in it.

use std::ffi::c_void;
use std::sync::OnceLock;

/// What the host can offer a web view that is about to need a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parent {
    /// The host made no window, so GTK is not initialised and nothing is on
    /// the host's display: web views take the private compositor.
    None,
    /// There is a host window, and this is not the thread GTK runs on. Web
    /// views cannot be made here, and the private compositor cannot be used
    /// either: GTK has the host's display already.
    OtherThread,
    /// The host's `GtkWidget`, which dialogs are presented over.
    Window(*mut c_void),
}

pub struct Host {
    /// The window to present over, asked at the engine's start and at each
    /// presentation. Called on the thread GTK runs on.
    pub parent: fn() -> Parent,
    /// A dialog went up (`true`: the first of them) or the last one came down
    /// (`false`). A host whose window carries another surface over its own,
    /// as a game's subsurface is, lowers it for as long as one is up: a
    /// dialog is drawn into its parent's surface, and a child surface is
    /// above its parent by default.
    pub dialogs_open: fn(open: bool),
}

static HOST: OnceLock<Host> = OnceLock::new();

/// Show web views over `host`'s window. Once; later calls are ignored. Must be
/// called before the first web view is made, which is when the choice is
/// taken.
pub fn install(host: Host) {
    let _ = HOST.set(host);
}

pub(crate) fn get() -> Option<&'static Host> {
    HOST.get()
}
