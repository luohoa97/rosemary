//! The host window: an `AdwWindow` holding an `AdwToolbarView`, a header bar
//! and a drawing area standing in for the game.
//!
//! Adapted from Cordial's own host window (`cordial-shell/src/host_window.rs`,
//! GPL-3.0-or-later, same author), reduced to what hosting a Rosemary window
//! needs: no text overlay, no web view, no fullscreen handler. Fullscreen is
//! the compositor's to give the toplevel, and nothing yet reveals the header
//! bar again afterwards.
//!
//! GTK objects are not thread safe: build and use this on the thread that
//! initialised GTK, which is the one SDL's video runs on.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::dl::Ptr;
use crate::gtk::{self, Api, GrapheneRect};
use crate::title::{APP_ID, TitleBar, window_title};

/// How tall the header bar is before GTK has laid it out, so the first
/// window has the content size that was asked for rather than that minus a
/// titlebar. The real height is read from the layout once there is one.
const HEADER_HEIGHT_HINT: c_int = 47;

/// The most main-context iterations one [`HostWindow::pump`] runs. GTK's
/// frame clock can keep the context permanently ready while an animation
/// runs, and the caller is the game's event pump, which must return.
const PUMP_ITERATIONS: u32 = 32;

/// The header bar at its smallest, applied to the window's own class.
const COMPACT_SHEET: &std::ffi::CStr = c".cordial-engine-host headerbar { min-height: 30px; \
     padding: 0 6px; } .cordial-engine-host headerbar windowcontrols button { \
     min-width: 24px; min-height: 24px; padding: 0; margin: 2px 1px 2px 2px; }";

/// The class the compact sheet selects on.
const HOST_CLASS: &std::ffi::CStr = c"cordial-engine-host";

/// The user pressed the window's close button. A static because GTK's
/// callback carries no data of ours; there is one host window per process.
static CLOSE_REQUESTED: AtomicBool = AtomicBool::new(false);

/// A rectangle in the window's surface coordinates, whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub struct HostWindow {
    api: &'static Api,
    window: Ptr,
    toolbar: Ptr,
    canvas: Ptr,
    title_bar: TitleBar,
}

impl HostWindow {
    /// Bring GTK up on the Wayland display and present the window, with a
    /// canvas of `width` by `height` once the header bar is allowed for.
    ///
    /// Must be the first GTK use in the process: it forces the Wayland
    /// backend and a program name, both of which GTK reads once. The web view
    /// engine initialises GTK itself later, on a private display; see the
    /// notes in `rosemary`'s `host_embed` for what that needs.
    pub fn new(width: i32, height: i32) -> Result<Self, String> {
        let api = gtk::api()?;
        // GTK would otherwise call `setlocale(LC_ALL, "")`, which changes how
        // the host's C library formats numbers under the guest's feet.
        // SAFETY: safe to call before anything else in GTK.
        unsafe { (api.gtk_disable_setlocale)() };
        // A session that exports `GDK_BACKEND=x11` leaves GTK with no display
        // at all once the allowed backends are narrowed to Wayland: two
        // filters with an empty intersection, and no message.
        if std::env::var("GDK_BACKEND").is_ok_and(|backend| backend != "wayland") {
            // SAFETY: before GTK, on the thread about to initialise it. Other
            // threads could be reading the environment, which is the risk
            // the standard library marks `set_var` unsafe for.
            unsafe { std::env::set_var("GDK_BACKEND", "wayland") };
        }
        // A window with no `GApplication` takes its `xdg_toplevel` app id
        // from the program name, which would otherwise be `rosemary`.
        let app_id = gtk::c_string(APP_ID);
        // SAFETY: a NUL-terminated name, which GLib copies; the allowed
        // backends are read by `gtk_init_check`, which follows.
        let opened = unsafe {
            (api.g_set_prgname)(app_id.as_ptr());
            (api.gdk_set_allowed_backends)(c"wayland".as_ptr());
            (api.gtk_init_check)() != 0
        };
        if !opened {
            return Err("GTK could not open the Wayland display".into());
        }
        // SAFETY: GTK is initialised; libadwaita's own init is idempotent
        // over it and loads its stylesheets.
        unsafe { (api.adw_init)() };

        let title_bar = TitleBar::from_env();
        let title = gtk::c_string(&window_title());
        // SAFETY: GTK is initialised, every call below is on its main thread,
        // and each object is owned by the one that holds it (the window owns
        // the toolbar view, which owns the header bar and the canvas).
        let (window, toolbar, canvas) = unsafe {
            let window = (api.adw_window_new)();
            (api.gtk_window_set_title)(window, title.as_ptr());
            (api.gtk_widget_add_css_class)(window, HOST_CLASS.as_ptr());
            let chrome = if title_bar.revealed(false) {
                HEADER_HEIGHT_HINT
            } else {
                0
            };
            (api.gtk_window_set_default_size)(window, width, height + chrome);

            let toolbar = (api.adw_toolbar_view_new)();
            (api.adw_toolbar_view_add_top_bar)(toolbar, (api.adw_header_bar_new)());
            (api.adw_toolbar_view_set_reveal_top_bars)(toolbar, title_bar.revealed(false) as c_int);
            // A drawing area with no draw function paints nothing, so the
            // themed window background shows until the game's surface is
            // placed over it.
            let canvas = (api.gtk_drawing_area_new)();
            (api.gtk_widget_set_hexpand)(canvas, 1);
            (api.gtk_widget_set_vexpand)(canvas, 1);
            (api.adw_toolbar_view_set_content)(toolbar, canvas);
            (api.adw_window_set_content)(window, toolbar);

            let sheet = (api.gtk_css_provider_new)();
            let display = (api.gdk_display_get_default)();
            if title_bar == TitleBar::Compact {
                (api.gtk_css_provider_load_from_string)(sheet, COMPACT_SHEET.as_ptr());
            }
            (api.gtk_style_context_add_provider_for_display)(
                display,
                sheet,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            gtk::connect(api, window, c"close-request", close_request);
            (api.gtk_window_present)(window);
            (window, toolbar, canvas)
        };
        let host = Self {
            api,
            window,
            toolbar,
            canvas,
            title_bar,
        };
        host.wait_until_mapped(Duration::from_secs(5))?;
        Ok(host)
    }

    /// Run what GTK has queued, without blocking, a bounded number of times.
    pub fn pump(&self) {
        for _ in 0..PUMP_ITERATIONS {
            // SAFETY: the default main context, which is GTK's.
            if unsafe { (self.api.g_main_context_iteration)(std::ptr::null_mut(), 0) } == 0 {
                break;
            }
        }
    }

    /// Iterate until the compositor has the window and GTK has laid it out.
    ///
    /// A subsurface needs both: the `wl_surface` does not exist until GTK
    /// realises the window, and the canvas allocation is zero until the first
    /// layout says how big the game's surface should be.
    fn wait_until_mapped(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump();
            if self.wl_surface().is_some() && self.canvas_rect().is_some() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("GTK never mapped the window".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn surface(&self) -> Option<Ptr> {
        // SAFETY: a live toplevel; null until it is realised.
        let surface = unsafe { (self.api.gtk_native_get_surface)(self.window) };
        (!surface.is_null()).then_some(surface)
    }

    /// The compositor connection GDK opened, which SDL must share.
    pub fn wl_display(&self) -> Option<*mut c_void> {
        let surface = self.surface()?;
        // SAFETY: a live surface; the display it belongs to is GDK's.
        let display = unsafe {
            let display = (self.api.gdk_surface_get_display)(surface);
            (self.api.gdk_wayland_display_get_wl_display)(display)
        };
        (!display.is_null()).then_some(display)
    }

    /// The toplevel's `wl_surface`, which the game's surface is a child of.
    pub fn wl_surface(&self) -> Option<*mut c_void> {
        let surface = self.surface()?;
        // SAFETY: a live Wayland surface.
        let surface = unsafe { (self.api.gdk_wayland_surface_get_wl_surface)(surface) };
        (!surface.is_null()).then_some(surface)
    }

    /// Where the canvas is in the toplevel's surface coordinates: what the
    /// game's surface is placed and sized to. Its own allocation rather than
    /// the window's, so the header bar's height is never assumed.
    pub fn canvas_rect(&self) -> Option<Rect> {
        let mut bounds = GrapheneRect::default();
        // SAFETY: two live widgets, and a rectangle of GTK's layout.
        let known =
            unsafe { (self.api.gtk_widget_compute_bounds)(self.canvas, self.window, &mut bounds) };
        if known == 0 {
            return None;
        }
        // The surface origin is not always the window's: client-side shadows
        // put it elsewhere.
        let (mut dx, mut dy) = (0.0_f64, 0.0_f64);
        // SAFETY: a live toplevel and two doubles.
        unsafe { (self.api.gtk_native_get_surface_transform)(self.window, &mut dx, &mut dy) };
        let (width, height) = (bounds.width.round() as i32, bounds.height.round() as i32);
        (width > 0 && height > 0).then(|| Rect {
            x: (f64::from(bounds.x) + dx).round() as i32,
            y: (f64::from(bounds.y) + dy).round() as i32,
            width,
            height,
        })
    }

    /// Whether the close button was pressed since the last call. The window
    /// stays open: whether the game closes is the game's to say.
    pub fn take_close_request(&self) -> bool {
        CLOSE_REQUESTED.swap(false, Ordering::AcqRel)
    }

    /// The window's `GtkWidget`, which a dialog is presented over. Valid for as
    /// long as this window is, and for GTK's thread only.
    pub fn widget(&self) -> *mut c_void {
        self.window
    }

    pub fn set_title(&self, title: &str) {
        let title = gtk::c_string(title);
        // SAFETY: a live window and a NUL-terminated title, which GTK copies.
        unsafe { (self.api.gtk_window_set_title)(self.window, title.as_ptr()) };
    }

    pub fn title_bar(&self) -> TitleBar {
        self.title_bar
    }

    /// Show or hide the header bar as the title bar choice allows.
    pub fn set_fullscreen_chrome(&self, fullscreen: bool) {
        // SAFETY: a live toolbar view.
        unsafe {
            (self.api.adw_toolbar_view_set_reveal_top_bars)(
                self.toolbar,
                self.title_bar.revealed(fullscreen) as c_int,
            )
        };
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        // SAFETY: the window this made; destroying it frees its children.
        unsafe { (self.api.gtk_window_destroy)(self.window) };
    }
}

/// `GtkWindow::close-request`. TRUE stops the default handler, which would
/// destroy the window under a game that has not agreed to close.
unsafe extern "C" fn close_request(_window: Ptr, _data: Ptr) -> c_int {
    CLOSE_REQUESTED.store(true, Ordering::Release);
    1
}
