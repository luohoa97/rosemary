//! The window Cordial's launcher hosts a Rosemary game window in.
//!
//! A libadwaita window owns the titlebar and the canvas area; the game's SDL
//! window is made a `wl_subsurface` of it, on the same Wayland connection, and
//! kept over the canvas. The window titlebar and menus are therefore GTK's,
//! and Rosemary draws none of its own (`appkit::decor::embed`).
//!
//! Everything is loaded at run time, as `sdl3` and `webkit` do: no GTK, GDK,
//! libadwaita or libwayland symbol is linked, so a host without them still
//! builds and runs, and finds out when it asks for this window.
//!
//! Cordial-specific: the application id, the title and the titlebar choice are
//! Cordial's, taken from the same variables its launcher sets for its own
//! window. Nothing here is meant for upstream.
//!
//! The title bar and window title logic is portable; the window itself is
//! Linux only.

pub mod devctl;
mod geometry;
mod keys;
pub mod quit;
mod registry;
mod title;
pub mod trace;

pub use geometry::{Change, Layout, Rect, Regions, Sizing, WINDOW_CORNER_RADIUS, layout, regions_due};
pub use keys::{Input, scancode_from_gdk};
pub use quit::QuitMode;
pub use registry::{Close, HostId, Key, Reaped, Registry, Slot};
pub use title::{APP_ID, TITLE_BAR_ENV, TITLE_ENV, TitleBar, window_title};

#[cfg(target_os = "linux")]
mod backing;
#[cfg(target_os = "linux")]
mod dl;
#[cfg(target_os = "linux")]
mod gtk;
#[cfg(target_os = "linux")]
pub mod pointer;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod window;

#[cfg(target_os = "linux")]
pub use backing::Backing;
#[cfg(target_os = "linux")]
pub use pointer::PointerCapture;
#[cfg(target_os = "linux")]
pub use wayland::Subsurface;
#[cfg(target_os = "linux")]
pub use window::{HostWindow, KeyStats};

/// Cordial's shared background-slowdown policy, re-exported for the runtime.
pub use cordial_window_policy::{THROTTLED_PRESENT_INTERVAL_MS, Throttle};
