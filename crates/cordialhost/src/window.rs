//! The host window: an `AdwWindow` holding an `AdwToolbarView`, a header bar
//! and a drawing area standing in for the game.
//!
//! Adapted from Cordial's own host window (`cordial-shell/src/host_window.rs`,
//! GPL-3.0-or-later, same author), reduced to what hosting a Rosemary window
//! needs: no text overlay and no web view. There can be several: the program
//! may make more than one titled window, and each gets its own, so GTK is
//! brought up by the first and the rest share it.
//!
//! GTK objects are not thread safe: build and use this on the thread that
//! initialised GTK, which is the one SDL's video runs on.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::dl::Ptr;
use crate::geometry::{self, Rect};
use crate::gtk::{self, Api, CairoRectInt, GrapheneRect};
use crate::keys::{self, Input};
use crate::title::{APP_ID, TitleBar, window_title};

/// How tall the header bar is before GTK has laid it out, so the first
/// window has the content size that was asked for rather than that minus a
/// titlebar. The real height is read from the layout once there is one.
const HEADER_HEIGHT_HINT: c_int = 47;

/// The most main-context iterations one [`HostWindow::pump`] runs. GTK's
/// frame clock can keep the context permanently ready while an animation
/// runs, and the caller is the game's event pump, which must return.
/// `ROSEMARY_TRACE_HOST`, the same variable the program's host module reads:
/// whether every stage of a key's way through the host is said. A key that
/// types nothing has half a dozen places to die, none of which reports.
fn trace_on() -> bool {
    crate::trace::on()
}

macro_rules! trace {
    ($($arg:tt)*) => {
        if trace_on() {
            eprintln!("rosemary: host: gtk: {}", format_args!($($arg)*));
        }
    };
}

const PUMP_ITERATIONS: u32 = 32;

/// Applied to the window's own class, whatever the title bar choice: a
/// transparent canvas, so a lowered game surface is not hidden behind the
/// theme's fill, and the one-pixel visibility anchor in black, which reads as
/// the screen's edge where the window background would read as a white line.
///
/// The see-through class is for a game surface below the window that reaches
/// up behind the header bar (`geometry::layout`): the window and the toolbar
/// view paint nothing, so the game shows through the canvas, and the header
/// bar, which inside a toolbar view is drawn with no background of its own and
/// shows the window's, is given the window's colour back so that it stays
/// opaque over the row it hides. `@window_bg_color` and not `var()`, which a
/// GTK before 4.16 drops as a parse error, leaving the header bar clear.
/// While the surface reaches up behind the header bar it is stacked under the
/// window and a rounded top corner shows it through as a black nub, which a
/// subsurface cannot be clipped to avoid: the top corners are square then and
/// the bottom ones stay rounded.
const BASE_SHEET: &str = ".cordial-engine-host drawingarea { background-color: transparent; } \
     .cordial-engine-host .cordial-visibility-anchor { background-color: #000000; \
     min-height: 1px; } \
     window.cordial-engine-host.cordial-see-through, \
     .cordial-engine-host.cordial-see-through toolbarview { background-color: transparent; } \
     .cordial-engine-host.cordial-see-through headerbar { background-color: @window_bg_color; } \
     window.cordial-engine-host.cordial-square-top.csd, \
     window.cordial-engine-host.cordial-square-top.csd > *, \
     .cordial-engine-host.cordial-square-top headerbar { border-top-left-radius: 0; \
     border-top-right-radius: 0; }";

/// The class [`HostWindow::set_square_top`] puts on the window.
const SQUARE_TOP_CLASS: &std::ffi::CStr = c"cordial-square-top";

/// The class [`HostWindow::set_see_through`] puts on the window.
const SEE_THROUGH_CLASS: &std::ffi::CStr = c"cordial-see-through";

/// The header bar at its smallest, added to the base sheet for the compact
/// title bar.
const COMPACT_SHEET: &str = " .cordial-engine-host headerbar { min-height: 30px; \
     padding: 0 6px; } .cordial-engine-host headerbar windowcontrols button { \
     min-width: 24px; min-height: 24px; padding: 0; margin: 2px 1px 2px 2px; }";

/// The class the compact sheet selects on.
const HOST_CLASS: &std::ffi::CStr = c"cordial-engine-host";

/// The windows whose close button was pressed. A static because GTK's callback
/// carries no data of ours; the callback is handed the window instead, which
/// is what names the one that was pressed.
static CLOSE_REQUESTS: CloseRequests = CloseRequests::new();

/// Ctrl+Q was pressed at a host window since the last
/// [`HostWindow::take_quit_request`]. Process-wide: it quits the program,
/// whichever window it was typed at.
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// F11 was pressed at a host window; see [`HostWindow::take_fullscreen_toggle`].
static FULLSCREEN_TOGGLE: AtomicBool = AtomicBool::new(false);

/// Close requests by window, so that one window's is not taken for another's.
struct CloseRequests(Mutex<Vec<usize>>);

impl CloseRequests {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn request(&self, key: usize) {
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !pending.contains(&key) {
            pending.push(key);
        }
    }

    /// Whether `key` asked since the last call.
    fn take(&self, key: usize) -> bool {
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let before = pending.len();
        pending.retain(|pending| *pending != key);
        pending.len() != before
    }
}

/// Whether the compact sheet is on the display yet. It is a property of the
/// display and not of a window, and a second copy would stack.
static SHEET_ADDED: AtomicBool = AtomicBool::new(false);

pub struct HostWindow {
    api: &'static Api,
    window: Ptr,
    toolbar: Ptr,
    canvas: Ptr,
    /// The strip at the foot that stands in for the header bar's visibility.
    anchor: Ptr,
    title_bar: TitleBar,
    /// What the window was last seen to be, for [`Self::take_fullscreen_change`].
    fullscreen: Cell<bool>,
    /// Whether the window is see-through, as last set.
    see_through: Cell<bool>,
    square_top: Cell<bool>,
    /// What GTK's callbacks fill and [`Self::take_input`] empties. Boxed so
    /// that GTK's callbacks have an address that does not move with `Self`.
    keyboard: *mut Keyboard,
}

/// The keyboard of one host window: the input method and what it and the
/// key controller have heard.
///
/// A compositor sends `wl_keyboard.enter` to the toplevel and never to its
/// subsurface, so SDL's keyboard on the game's window gets nothing, and the
/// host forwards what GTK hears instead. Adapted from Cordial's
/// `x11_editor.rs` key controller (GPL-3.0-or-later, same author), with the
/// input method added: Cordial's own text goes through GTK's text widgets.
struct Keyboard {
    api: &'static Api,
    context: Ptr,
    heard: RefCell<Vec<Input>>,
    /// Set while a key is being offered to the input method: what it commits
    /// then belongs after that key, not before it.
    committed: RefCell<Option<Vec<String>>>,
    /// Hardware keycodes held with the keyval each came with, which is how a
    /// repeat is told from a press and what a release on focus loss needs.
    held: RefCell<Vec<(u32, u32)>>,
    active: Cell<bool>,
    /// How often GTK's callbacks ran, for the trace's one-line summary: a
    /// stage that never fires is told apart from one that fires and loses.
    key_events: Cell<u64>,
    commits: Cell<u64>,
    preedits: Cell<u64>,
    /// The hardware keycode of a host quit chord that was kept from the game,
    /// so that its release is kept from it too.
    swallowed: Cell<Option<u32>>,
}

/// What GTK's keyboard callbacks have done so far, for a trace.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyStats {
    /// `key-pressed` and `key-released` emissions, held or not.
    pub key_events: u64,
    pub commits: u64,
    pub preedits: u64,
    /// Whether the window has a focus widget, which GTK delivers keys to.
    pub has_focus_widget: bool,
}

/// GTK's process-wide setup, once: the first window does it and the rest share
/// the result. GTK warns when these run after `gtk_init`, and the program name
/// and backend are read once whatever is asked later.
fn init_gtk(api: &'static Api) -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| {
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
        Ok(())
    })
    .clone()
}

impl HostWindow {
    /// Bring GTK up on the Wayland display and present the window, with a
    /// canvas of `width` by `height` once the header bar is allowed for, titled
    /// as the launcher says ([`window_title`]).
    ///
    /// Must be the first GTK use in the process: it forces the Wayland
    /// backend and a program name, both of which GTK reads once. The web view
    /// engine initialises GTK itself later, on a private display; see the
    /// notes in `rosemary`'s `host_embed` for what that needs.
    pub fn new(width: i32, height: i32) -> Result<Self, String> {
        Self::with_title(width, height, &window_title())
    }

    /// As [`Self::new`], for a window after the first, which names itself:
    /// the program's other windows are not the game, and say what they are.
    /// GTK is already up by then.
    pub fn with_title(width: i32, height: i32, title: &str) -> Result<Self, String> {
        let api = gtk::api()?;
        init_gtk(api)?;
        let title_bar = TitleBar::from_env();
        let title = gtk::c_string(title);
        // SAFETY: GTK is initialised, every call below is on its main thread,
        // and each object is owned by the one that holds it (the window owns
        // the toolbar view, which owns the header bar and the canvas).
        let (window, toolbar, canvas, anchor) = unsafe {
            let window = (api.adw_window_new)();
            (api.gtk_window_set_title)(window, title.as_ptr());
            (api.gtk_widget_add_css_class)(window, HOST_CLASS.as_ptr());
            let chrome = if title_bar.revealed(false) {
                HEADER_HEIGHT_HINT
            } else {
                0
            };
            // Clamped to the smallest monitor, as Cordial's Android window is:
            // the compositor picks the output after the window exists.
            let (width, height) = match smallest_monitor(api) {
                Some(monitor) => {
                    cordial_window_policy::fit_within((width, height + chrome), monitor)
                }
                None => (width, height + chrome),
            };
            (api.gtk_window_set_default_size)(window, width, height);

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
            // With no header bar the game's surface is as large as the
            // window, the compositor sees the GTK surface as covered and sends
            // it no frame callbacks, and GTK's frame clock then waits for ever
            // (Cordial ADR-056). One uncovered pixel keeps it visible. Shown
            // exactly while the header bar is not: see `set_fullscreen_chrome`.
            let anchor = (api.gtk_box_new)(0, 0);
            (api.gtk_widget_add_css_class)(anchor, c"cordial-visibility-anchor".as_ptr());
            (api.gtk_widget_set_size_request)(
                anchor,
                -1,
                geometry::visibility_anchor_height(false),
            );
            (api.gtk_widget_set_can_target)(anchor, 0);
            (api.gtk_widget_set_visible)(
                anchor,
                (geometry::visibility_anchor_height(title_bar.revealed(false)) > 0) as c_int,
            );
            (api.adw_toolbar_view_add_bottom_bar)(toolbar, anchor);
            (api.adw_window_set_content)(window, toolbar);

            if !SHEET_ADDED.swap(true, Ordering::AcqRel) {
                let sheet = (api.gtk_css_provider_new)();
                let display = (api.gdk_display_get_default)();
                let mut css = BASE_SHEET.to_string();
                if title_bar == TitleBar::Compact {
                    css.push_str(COMPACT_SHEET);
                }
                (api.gtk_css_provider_load_from_string)(sheet, gtk::c_string(&css).as_ptr());
                (api.gtk_style_context_add_provider_for_display)(
                    display,
                    sheet,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
            gtk::connect(api, window, c"close-request", close_request);
            (api.gtk_window_present)(window);
            (window, toolbar, canvas, anchor)
        };
        let keyboard = Box::into_raw(Box::new(Keyboard {
            api,
            context: std::ptr::null_mut(),
            heard: RefCell::new(Vec::new()),
            committed: RefCell::new(None),
            held: RefCell::new(Vec::new()),
            active: Cell::new(false),
            key_events: Cell::new(0),
            commits: Cell::new(0),
            preedits: Cell::new(0),
            swallowed: Cell::new(None),
        }));
        // SAFETY: GTK is initialised and `keyboard` is leaked until `Drop`,
        // which destroys the window and the context, and so every connection
        // to it, before freeing it.
        unsafe { Keyboard::attach(keyboard, window) };
        let host = Self {
            api,
            window,
            toolbar,
            canvas,
            anchor,
            title_bar,
            fullscreen: Cell::new(false),
            see_through: Cell::new(false),
            square_top: Cell::new(false),
            keyboard,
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
        Rect::from_bounds((bounds.x, bounds.y, bounds.width, bounds.height), (dx, dy))
    }

    /// The stock window background, light or dark as the theme is, as 32-bit
    /// channels for a single-pixel buffer. `None` when the theme names none.
    pub fn window_background(&self) -> Option<[u32; 3]> {
        let mut colour = crate::gtk::GdkRgba {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.0,
        };
        // SAFETY: a live widget, a NUL-terminated name and a colour to fill.
        let found = unsafe {
            let context = (self.api.gtk_widget_get_style_context)(self.window);
            (self.api.gtk_style_context_lookup_color)(
                context,
                c"window_bg_color".as_ptr(),
                &mut colour,
            )
        };
        let channel = |v: f32| (v.clamp(0.0, 1.0) as f64 * u32::MAX as f64) as u32;
        (found != 0).then(|| {
            [
                channel(colour.red),
                channel(colour.green),
                channel(colour.blue),
            ]
        })
    }

    /// The sizes the regions are made from: the surface and the window widget.
    /// Either can change with the canvas unmoved (a drag below the widget's
    /// minimum width), which left the opaque region sized for a wider window
    /// and claimed the shadow beside it. Zero before the window is realised.
    pub fn region_sizes(&self) -> ((i32, i32), (i32, i32)) {
        let Some(surface) = self.surface() else {
            return ((0, 0), (0, 0));
        };
        // SAFETY: a live surface and toplevel.
        unsafe {
            (
                (
                    (self.api.gdk_surface_get_width)(surface),
                    (self.api.gdk_surface_get_height)(surface),
                ),
                (
                    (self.api.gtk_widget_get_width)(self.window),
                    (self.api.gtk_widget_get_height)(self.window),
                ),
            )
        }
    }

    /// Tell the compositor which parts of the surface take input as the host's
    /// and which it may treat as opaque. Called with every placement, since
    /// both follow the canvas, the window size and whether a dialog is up.
    ///
    /// The canvas is the game's: it is out of the input region so clicks reach
    /// the subsurface, and out of the opaque region so a canvas lowered under
    /// a dialog shows through. An opaque region that covered it let the
    /// compositor skip the subsurface and show the window as a flat colour.
    /// Takes effect with the next commit of the surface GDK makes, which may
    /// never come: the input rectangles are returned, for the caller to send
    /// on the wire as well (`Subsurface::set_parent_input_region`). `None`
    /// when the window has no surface.
    ///
    /// Adapted from Cordial's `host_window.rs` (GPL-3.0-or-later).
    pub fn refresh_regions(&self, canvas: Rect, dialog_up: bool) -> Option<Vec<Rect>> {
        let api = self.api;
        let surface = self.surface()?;
        // SAFETY: a live surface and regions made and destroyed here; GDK
        // copies what it is given.
        unsafe {
            let size = (
                (api.gdk_surface_get_width)(surface),
                (api.gdk_surface_get_height)(surface),
            );
            let rects = geometry::input_rects(size, canvas, dialog_up);
            trace!(
                "regions: surface {}x{} canvas {canvas:?} dialog_up={dialog_up} \
                 input rects {rects:?}",
                size.0, size.1
            );
            let input = self.region(&rects);
            (api.gdk_surface_set_input_region)(surface, input);
            (api.cairo_region_destroy)(input);
            let input = rects;

            let (mut dx, mut dy) = (0.0_f64, 0.0_f64);
            (api.gtk_native_get_surface_transform)(self.window, &mut dx, &mut dy);
            let window = (
                (api.gtk_widget_get_width)(self.window),
                (api.gtk_widget_get_height)(self.window),
            );
            // Nothing opaque is claimed for a window with no size yet, and a
            // null region says so. Nor while the window is see-through, as
            // GTK does not: GDK sends the last region again with each
            // configure, so on a shrinking drag the compositor was given one
            // sized for the previous, wider window, and its overhang over the
            // shadow showed as a black strip. Blending is all that is lost.
            let rects = if self.see_through.get() {
                Vec::new()
            } else {
                geometry::opaque_bounds(window, (dx, dy))
                    .map(|bounds| geometry::within_surface(bounds, size))
                    .map(|bounds| {
                        geometry::corner_safe_rects(bounds, geometry::WINDOW_CORNER_RADIUS)
                    })
                    .unwrap_or_default()
            };
            // GdkToplevelState: 0x2 maximized, 0x4 fullscreen, 0x10 focused,
            // 0x20 tiled (and its four edges); a tiled or maximized toplevel
            // loses its rounded corners.
            let state = (api.gdk_toplevel_get_state)(surface);
            trace!(
                "regions: opaque rects {rects:?} (canvas hole {canvas:?}) \
                 see_through={} toplevel_state={state:#x} window {window:?} surface {size:?}",
                self.see_through.get()
            );
            if rects.is_empty() {
                (api.gdk_surface_set_opaque_region)(surface, std::ptr::null_mut());
            } else {
                let opaque = self.region(&rects);
                let hole = cairo_rect(canvas);
                (api.cairo_region_subtract_rectangle)(opaque, &hole);
                (api.gdk_surface_set_opaque_region)(surface, opaque);
                (api.cairo_region_destroy)(opaque);
            }
            Some(input)
        }
    }

    /// How many frames GTK has drawn the window in, or 0 before it has a
    /// surface. A frame is where GTK lays the window out again and may set
    /// its own input region over the one [`Self::refresh_regions`] set, so a
    /// change in this is the cue to set it again.
    pub fn frame_counter(&self) -> i64 {
        let Some(surface) = self.surface() else {
            return 0;
        };
        // SAFETY: a live surface; its frame clock, when it has one, is GDK's
        // and lives as long as the surface.
        unsafe {
            let clock = (self.api.gdk_surface_get_frame_clock)(surface);
            match clock.is_null() {
                true => 0,
                false => (self.api.gdk_frame_clock_get_frame_counter)(clock),
            }
        }
    }

    /// A `cairo_region_t` of the union of `rects`, for the caller to destroy.
    ///
    /// # Safety
    ///
    /// GTK is initialised.
    unsafe fn region(&self, rects: &[Rect]) -> Ptr {
        // SAFETY: an empty region, which `union_rectangle` fills.
        let region = unsafe { (self.api.cairo_region_create)() };
        for rect in rects {
            let rect = cairo_rect(*rect);
            // SAFETY: a live region and a rectangle on the stack.
            unsafe { (self.api.cairo_region_union_rectangle)(region, &rect) };
        }
        region
    }

    /// Have GTK draw the window, and so commit its surface, on its next frame.
    ///
    /// `wl_subsurface.set_position` and `place_above`/`place_below` are
    /// double-buffered on the *parent*: they wait for the parent's next commit,
    /// and GTK commits only when it has drawn. The pump learns of a layout
    /// change after GTK has already committed it, so a window whose content
    /// is not animating gets no commit after the request, and the game's
    /// surface stays where it was until something else repaints the window.
    pub fn queue_commit(&self) {
        // SAFETY: a live window.
        unsafe { (self.api.gtk_widget_queue_draw)(self.window) };
    }

    /// Whether the close button was pressed since the last call. The window
    /// stays open: whether the game closes is the game's to say.
    pub fn take_close_request(&self) -> bool {
        CLOSE_REQUESTS.take(self.window as usize)
    }

    /// Ask for the window to be closed as its close button does, for a close
    /// chord the program's side kept from the program.
    pub fn request_close(&self) {
        CLOSE_REQUESTS.request(self.window as usize);
    }

    /// Whether Ctrl+Q was pressed at any host window since the last call.
    /// Only ever set under [`crate::QuitMode::Host`].
    pub fn take_quit_request() -> bool {
        QUIT_REQUESTED.swap(false, Ordering::AcqRel)
    }

    /// Whether F11 was pressed at any host window since the last call.
    pub fn take_fullscreen_toggle() -> bool {
        FULLSCREEN_TOGGLE.swap(false, Ordering::AcqRel)
    }

    /// What was typed at the window since the last call, in order.
    pub fn take_input(&self) -> Vec<Input> {
        // SAFETY: made in `with_title` and freed in `Drop`.
        let keyboard = unsafe { &*self.keyboard };
        let heard = std::mem::take(&mut *keyboard.heard.borrow_mut());
        if !heard.is_empty() {
            trace!("take_input: {} item(s): {heard:?}", heard.len());
        }
        heard
    }

    /// The callbacks' counts, and whether the window has a focus widget.
    pub fn key_stats(&self) -> KeyStats {
        // SAFETY: made in `with_title` and freed in `Drop`.
        let keyboard = unsafe { &*self.keyboard };
        // SAFETY: a live window; null when nothing in it has the focus.
        let focus = unsafe { (self.api.gtk_window_get_focus)(self.window) };
        KeyStats {
            key_events: keyboard.key_events.get(),
            commits: keyboard.commits.get(),
            preedits: keyboard.preedits.get(),
            has_focus_widget: !focus.is_null(),
        }
    }

    /// Whether the window has the keyboard. The input method is told as it
    /// changes, and keys held when it is lost are let go of.
    pub fn is_active(&self) -> bool {
        // SAFETY: a live window; and `keyboard` as in `take_input`.
        let (now, keyboard) = unsafe {
            (
                (self.api.gtk_window_is_active)(self.window) != 0,
                &*self.keyboard,
            )
        };
        if keyboard.active.replace(now) != now {
            trace!(
                "is_active -> {now} (input method focus {})",
                if now { "in" } else { "out" }
            );
            // SAFETY: a live context.
            unsafe {
                match now {
                    true => (self.api.gtk_im_context_focus_in)(keyboard.context),
                    false => (self.api.gtk_im_context_focus_out)(keyboard.context),
                }
            }
            if !now {
                // The game never hears the releases of keys held while the
                // window loses focus, so each is sent now, as Cordial's Android
                // window does. Otherwise the key stays down in the game.
                let held = std::mem::take(&mut *keyboard.held.borrow_mut());
                keyboard.heard.borrow_mut().extend(keys::release_all(&held));
            }
        }
        now
    }

    /// Ask the compositor to make the window full screen, or take it back.
    /// The window is full screen when [`Self::take_fullscreen_change`] says
    /// so, which is when the compositor has acted and not before.
    pub fn set_fullscreen(&self, on: bool) {
        // SAFETY: a live window.
        unsafe {
            match on {
                true => (self.api.gtk_window_fullscreen)(self.window),
                false => (self.api.gtk_window_unfullscreen)(self.window),
            }
        }
    }

    /// Whether the window is full screen now, if that is not what it was when
    /// last asked. The header bar follows it, so a window that leaves full
    /// screen gets its titlebar back. Full screen is also the compositor's to
    /// give or take, and this is how the host learns of one nobody here asked
    /// for.
    pub fn take_fullscreen_change(&self) -> Option<bool> {
        // SAFETY: a live window.
        let now = unsafe { (self.api.gtk_window_is_fullscreen)(self.window) } != 0;
        let change = fullscreen_change(self.fullscreen.replace(now), now);
        if let Some(on) = change {
            self.set_fullscreen_chrome(on);
        }
        change
    }

    /// Whether the window is full screen, as last seen by
    /// [`Self::take_fullscreen_change`].
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen.get()
    }

    /// Whether nobody can see the window: minimised, or `suspended`, which is
    /// what a compositor reports for one on another workspace or fully covered.
    pub fn is_hidden(&self) -> bool {
        /// `GDK_TOPLEVEL_STATE_MINIMIZED` and `GDK_TOPLEVEL_STATE_SUSPENDED`.
        const HIDDEN: c_int = 1 | (1 << 16);
        // SAFETY: a live window; its surface is a `GdkToplevel`, and null
        // before the window is mapped.
        unsafe {
            let surface = (self.api.gtk_native_get_surface)(self.window);
            !surface.is_null() && (self.api.gdk_toplevel_get_state)(surface) & HIDDEN != 0
        }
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

    /// Whether the header bar is showing, as the title bar choice and the
    /// full-screen state last seen say.
    pub fn header_revealed(&self) -> bool {
        self.title_bar.revealed(self.fullscreen.get())
    }

    /// Square the window's top corners, or round them again. Only for a
    /// surface that reaches into the corner zone: see `Layout::square_top`.
    pub fn set_square_top(&self, on: bool) {
        if self.square_top.replace(on) == on {
            return;
        }
        // SAFETY: a live window and a static class name, which GTK copies.
        unsafe {
            match on {
                true => (self.api.gtk_widget_add_css_class)(self.window, SQUARE_TOP_CLASS.as_ptr()),
                false => {
                    (self.api.gtk_widget_remove_css_class)(self.window, SQUARE_TOP_CLASS.as_ptr())
                }
            }
        }
    }

    /// Paint nothing over the canvas, for a game surface stacked below the
    /// window, or paint the theme's background again. The header bar stays
    /// opaque either way. True when that was a change, which shows with the
    /// window's next frame; the caller queues one.
    pub fn set_see_through(&self, on: bool) -> bool {
        if self.see_through.replace(on) == on {
            return false;
        }
        // SAFETY: a live window and a static class name, which GTK copies.
        unsafe {
            match on {
                true => {
                    (self.api.gtk_widget_add_css_class)(self.window, SEE_THROUGH_CLASS.as_ptr())
                }
                false => {
                    (self.api.gtk_widget_remove_css_class)(self.window, SEE_THROUGH_CLASS.as_ptr())
                }
            }
            (self.api.gtk_widget_queue_draw)(self.window);
        }
        trace!("see-through -> {on}");
        true
    }

    /// Take the window off the screen now, for a program that is about to
    /// end: its own shutdown can take a second, which the user otherwise
    /// watches as a window that ignored the close button.
    pub fn hide(&self) {
        // SAFETY: a live window.
        unsafe { (self.api.gtk_widget_set_visible)(self.window, 0) };
        self.pump();
    }

    /// Show or hide the header bar as the title bar choice allows.
    pub fn set_fullscreen_chrome(&self, fullscreen: bool) {
        let revealed = self.title_bar.revealed(fullscreen);
        // SAFETY: a live toolbar view and its anchor.
        unsafe {
            (self.api.adw_toolbar_view_set_reveal_top_bars)(self.toolbar, revealed as c_int);
            (self.api.gtk_widget_set_visible)(
                self.anchor,
                (geometry::visibility_anchor_height(revealed) > 0) as c_int,
            );
            // Cordial's Android host found leaving full screen left the bar
            // missing until the app menu was opened and closed: the reveal
            // alone need not reach the compositor, because GSK can judge a
            // full-screen transition frame undamaged and skip the commit. It
            // queues a redraw from idle, once the change has been handled;
            // so does this. The window is held until the idle runs, so a
            // window closed in between is not drawn after it is freed.
            (self.api.g_idle_add)(redraw_once as Ptr, (self.api.g_object_ref)(self.window));
        };
    }
}

/// A `GSourceFunc` for [`HostWindow::set_fullscreen_chrome`]: draw the window
/// it was given a reference to, let go of it, and run no more.
unsafe extern "C" fn redraw_once(window: Ptr) -> c_int {
    if let Ok(api) = gtk::api() {
        // SAFETY: the reference taken when this was queued, still held.
        unsafe {
            (api.gtk_widget_queue_draw)(window);
            (api.g_object_unref)(window);
        }
    }
    0
}

impl Keyboard {
    /// Put a key controller on `window` and an input method behind it.
    ///
    /// # Safety
    ///
    /// `this` is the leaked box, and GTK is initialised.
    unsafe fn attach(this: *mut Keyboard, window: Ptr) {
        // SAFETY: the caller's contract; nothing else holds `this` yet.
        let api = unsafe { (*this).api };
        // SAFETY: GTK objects made and connected here; the callbacks have the
        // prototypes their signals declare.
        unsafe {
            let context = (api.gtk_im_multicontext_new)();
            (*this).context = context;
            (api.gtk_im_context_set_client_widget)(context, window);
            gtk::connect_with(api, context, c"commit", commit as Ptr, this as Ptr);
            gtk::connect_with(
                api,
                context,
                c"preedit-changed",
                preedit_changed as Ptr,
                this as Ptr,
            );
            // Capture, so a key reaches the game before GTK's own shortcuts
            // and focus movement can take it.
            let keys = (api.gtk_event_controller_key_new)();
            (api.gtk_event_controller_set_propagation_phase)(keys, 1);
            gtk::connect_with(api, keys, c"key-pressed", key_pressed as Ptr, this as Ptr);
            gtk::connect_with(api, keys, c"key-released", key_released as Ptr, this as Ptr);
            (api.gtk_widget_add_controller)(window, keys);
            // Said the instant GTK learns of it, not when the pump next looks:
            // the poll cannot tell a window that was never active from one that
            // was active between two pumps.
            gtk::connect_with(
                api,
                window,
                c"notify::is-active",
                active_notified as Ptr,
                this as Ptr,
            );
            trace!("key controller attached to window {window:p}, input method {context:p}");
        }
    }

    /// One key, offered to the input method first. What it commits for the
    /// key goes after it, where SDL's own text events sit, because the
    /// consumer takes a key's text from the event queued behind it.
    ///
    /// A key the input method took without committing is composing, and is
    /// not delivered: a Backspace that edits the preedit must not also delete
    /// what is already typed.
    unsafe fn key(&self, controller: Ptr, keyval: u32, keycode: u32, state: u32, down: bool) {
        let api = self.api;
        *self.committed.borrow_mut() = Some(Vec::new());
        // SAFETY: the event GTK is delivering, or null.
        let taken = unsafe {
            let event = (api.gtk_event_controller_get_current_event)(controller);
            !event.is_null() && (api.gtk_im_context_filter_keypress)(self.context, event) != 0
        };
        let texts = self.committed.borrow_mut().take().unwrap_or_default();
        let scancode = keys::scancode_from_gdk(keycode);
        trace!(
            "key {} keyval={keyval:#x} keycode={keycode} state={state:#x} scancode={scancode} \
             event={} im_taken={taken} commits={texts:?}",
            if down { "down" } else { "up" },
            if unsafe { (api.gtk_event_controller_get_current_event)(controller) }.is_null() {
                "null"
            } else {
                "present"
            },
        );
        let repeat = {
            let mut held = self.held.borrow_mut();
            match down {
                true if held.iter().any(|(code, _)| *code == keycode) => true,
                true => {
                    held.push((keycode, keyval));
                    false
                }
                false => {
                    held.retain(|(code, _)| *code != keycode);
                    false
                }
            }
        };
        let mut heard = self.heard.borrow_mut();
        if taken && down && texts.is_empty() {
            trace!(
                "key keycode={keycode} swallowed: the input method took it and committed nothing"
            );
        }
        if !(taken && down && texts.is_empty()) {
            heard.push(Input::Key {
                scancode,
                key: keys::keycode_from_keyval(keyval, scancode),
                modifiers: keys::modifiers(state, scancode, down),
                down,
                repeat,
            });
        }
        heard.extend(texts.into_iter().map(Input::Text));
    }
}

/// `GtkEventControllerKey::key-pressed`. TRUE: the game has the key, and
/// GTK's shortcuts do not.
unsafe extern "C" fn key_pressed(
    controller: Ptr,
    keyval: u32,
    keycode: u32,
    state: u32,
    data: Ptr,
) -> c_int {
    // SAFETY: `data` is the window's `Keyboard`, which outlives the signal.
    unsafe {
        let keyboard = &*(data as *const Keyboard);
        keyboard.key_events.set(keyboard.key_events.get() + 1);
        // Ctrl+Q reached the game as a key, which the program can take for
        // Cmd+Q and answer with its own leave-confirmation popup instead of
        // quitting. F11 is Cordial's fullscreen toggle on every runtime. Both
        // are kept from the game, press and release, and the host acts.
        match cordial_window_policy::host_chord(keyval, state) {
            Some(cordial_window_policy::HostChord::Quit)
                if crate::QuitMode::current() == crate::QuitMode::Host =>
            {
                trace!("key keyval={keyval:#x} state={state:#x} kept from the game: ctrl+q quits");
                keyboard.swallowed.set(Some(keycode));
                QUIT_REQUESTED.store(true, Ordering::Release);
                return 1;
            }
            Some(cordial_window_policy::HostChord::ToggleFullscreen) => {
                trace!("key keyval={keyval:#x} kept from the game: f11 toggles full screen");
                keyboard.swallowed.set(Some(keycode));
                FULLSCREEN_TOGGLE.store(true, Ordering::Release);
                return 1;
            }
            _ => {}
        }
        keyboard.key(controller, keyval, keycode, state, true)
    };
    1
}

/// `GtkEventControllerKey::key-released`.
unsafe extern "C" fn key_released(
    controller: Ptr,
    keyval: u32,
    keycode: u32,
    state: u32,
    data: Ptr,
) {
    // SAFETY: as `key_pressed`.
    unsafe {
        let keyboard = &*(data as *const Keyboard);
        keyboard.key_events.set(keyboard.key_events.get() + 1);
        if keyboard.swallowed.get() == Some(keycode) {
            keyboard.swallowed.set(None);
            return;
        }
        keyboard.key(controller, keyval, keycode, state, false)
    };
}

/// `GtkIMContext::commit`: text, composed or typed.
unsafe extern "C" fn commit(_context: Ptr, text: *const c_char, data: Ptr) {
    if text.is_null() {
        return;
    }
    // SAFETY: `data` as above; GTK's string for the length of the call.
    let (keyboard, text) = unsafe {
        (
            &*(data as *const Keyboard),
            CStr::from_ptr(text).to_string_lossy().into_owned(),
        )
    };
    keyboard.commits.set(keyboard.commits.get() + 1);
    trace!(
        "commit {text:?} ({})",
        if keyboard.committed.borrow().is_some() {
            "for a key"
        } else {
            "unprompted"
        }
    );
    match keyboard.committed.borrow_mut().as_mut() {
        Some(texts) => texts.push(text),
        // Not for a key: an input method's own candidate window.
        None => keyboard.heard.borrow_mut().push(Input::Text(text)),
    }
}

/// `GtkIMContext::preedit-changed`.
unsafe extern "C" fn preedit_changed(context: Ptr, data: Ptr) {
    // SAFETY: `data` as above.
    let keyboard = unsafe { &*(data as *const Keyboard) };
    let api = keyboard.api;
    let mut text: *mut c_char = std::ptr::null_mut();
    let mut cursor: c_int = 0;
    // SAFETY: out parameters of the right types; the attributes are optional,
    // and the string is the caller's to free.
    let text = unsafe {
        (api.gtk_im_context_get_preedit_string)(
            context,
            &mut text,
            std::ptr::null_mut(),
            &mut cursor,
        );
        if text.is_null() {
            String::new()
        } else {
            let owned = CStr::from_ptr(text).to_string_lossy().into_owned();
            (api.g_free)(text as Ptr);
            owned
        }
    };
    keyboard.preedits.set(keyboard.preedits.get() + 1);
    trace!("preedit {text:?} cursor={cursor}");
    keyboard
        .heard
        .borrow_mut()
        .push(Input::Preedit { text, cursor });
}

/// `notify::is-active` on the toplevel.
unsafe extern "C" fn active_notified(window: Ptr, _pspec: Ptr, data: Ptr) {
    // SAFETY: `data` as above, and the window the signal is about.
    let keyboard = unsafe { &*(data as *const Keyboard) };
    // SAFETY: a live window.
    let now = unsafe { (keyboard.api.gtk_window_is_active)(window) } != 0;
    trace!("notify::is-active: gtk_window_is_active={now}");
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        // A close pressed in the same turn the window goes would otherwise
        // wait for an address a later window may be given.
        CLOSE_REQUESTS.take(self.window as usize);
        // SAFETY: the window this made; destroying it frees its children and
        // its key controller, and the context is let go of first, so nothing
        // calls back into the `Keyboard` that is freed after.
        unsafe {
            let context = (*self.keyboard).context;
            (self.api.gtk_im_context_set_client_widget)(context, std::ptr::null_mut());
            (self.api.g_object_unref)(context);
            (self.api.gtk_window_destroy)(self.window);
            drop(Box::from_raw(self.keyboard));
        }
    }
}

fn cairo_rect(rect: Rect) -> CairoRectInt {
    CairoRectInt {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

/// What a change of full-screen state is, given what was seen last: `None`
/// when there is none, so a poll every turn reports each change once.
fn fullscreen_change(before: bool, now: bool) -> Option<bool> {
    (before != now).then_some(now)
}

/// `GtkWindow::close-request`. TRUE stops the default handler, which would
/// destroy the window under a game that has not agreed to close.
unsafe extern "C" fn close_request(window: Ptr, _data: Ptr) -> c_int {
    CLOSE_REQUESTS.request(window as usize);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_close_request_is_taken_by_the_window_that_was_pressed() {
        let requests = CloseRequests::new();
        requests.request(1);
        requests.request(1);
        assert!(!requests.take(2));
        assert!(requests.take(1));
        assert!(!requests.take(1), "taken once, however often it was asked");
    }

    #[test]
    fn full_screen_is_reported_when_it_changes_and_not_while_it_holds() {
        assert_eq!(fullscreen_change(false, true), Some(true));
        assert_eq!(fullscreen_change(true, true), None);
        assert_eq!(fullscreen_change(true, false), Some(false));
        assert_eq!(fullscreen_change(false, false), None);
    }
}

/// The smallest attached monitor, in logical pixels, if GDK lists any.
fn smallest_monitor(api: &Api) -> Option<(i32, i32)> {
    // SAFETY: GTK is initialised and this runs on its main thread; each item
    // from the list model is owned by the caller and released here.
    unsafe {
        let display = (api.gdk_display_get_default)();
        if display.is_null() {
            return None;
        }
        let list = (api.gdk_display_get_monitors)(display);
        let mut sizes = Vec::new();
        for i in 0..(api.g_list_model_get_n_items)(list) {
            let monitor = (api.g_list_model_get_item)(list, i);
            if monitor.is_null() {
                continue;
            }
            let mut rect = gtk::CairoRectInt::default();
            (api.gdk_monitor_get_geometry)(monitor, &mut rect);
            (api.g_object_unref)(monitor);
            sizes.push((rect.width, rect.height));
        }
        cordial_window_policy::smallest_monitor(&sizes)
    }
}
