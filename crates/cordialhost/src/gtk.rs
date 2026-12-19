//! The GTK 4, GDK, GLib and libadwaita entry points the host window calls.
//!
//! The same idiom as `webkit`'s `gtk.rs`: one `api!` list names each function
//! with its C prototype and `resolve` looks every one up by its own name, so a
//! missing symbol is reported by name rather than as a crash at its first call.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

use crate::dl::{self, Ptr};

/// `graphene_rect_t`: origin then size, in single precision.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GrapheneRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// `cairo_rectangle_int_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CairoRectInt {
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
}

/// `G_CONNECT_DEFAULT`.
pub const CONNECT_DEFAULT: c_int = 0;
/// `GTK_STYLE_PROVIDER_PRIORITY_APPLICATION`.
pub const STYLE_PROVIDER_PRIORITY_APPLICATION: u32 = 600;

macro_rules! api {
    ($( $name:ident: fn($($arg:ty),* $(,)?) $(-> $ret:ty)?; )*) => {
        #[allow(non_snake_case)]
        pub struct Api {
            $( pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?, )*
        }

        fn resolve(gtk: Ptr, adwaita: Ptr) -> Result<Api, String> {
            Ok(Api {
                // SAFETY: each field's type is the prototype its library
                // declares for the symbol of the same name. Looked up in
                // libadwaita's handle, which reaches GTK's, GDK's and GLib's
                // through its dependencies.
                $( $name: unsafe {
                    dl::entry(adwaita, concat_cstr(stringify!($name)).as_c_str())
                        .or_else(|| dl::entry(gtk, concat_cstr(stringify!($name)).as_c_str()))
                }.ok_or_else(|| format!("{} is missing from GTK 4 or libadwaita", stringify!($name)))?, )*
            })
        }
    };
}

fn concat_cstr(name: &str) -> std::ffi::CString {
    std::ffi::CString::new(name).expect("a symbol name has no NUL")
}

api! {
    g_main_context_iteration: fn(Ptr, c_int) -> c_int;
    g_set_prgname: fn(*const c_char);
    g_signal_connect_data: fn(Ptr, *const c_char, Ptr, Ptr, Ptr, c_int) -> u64;

    gtk_disable_setlocale: fn();
    gtk_init_check: fn() -> c_int;
    gdk_set_allowed_backends: fn(*const c_char);
    gdk_display_get_default: fn() -> Ptr;
    gdk_display_get_monitors: fn(Ptr) -> Ptr;
    gdk_monitor_get_geometry: fn(Ptr, *mut CairoRectInt);
    g_list_model_get_n_items: fn(Ptr) -> u32;
    g_list_model_get_item: fn(Ptr, u32) -> Ptr;
    gdk_surface_get_display: fn(Ptr) -> Ptr;
    gdk_wayland_display_get_wl_display: fn(Ptr) -> Ptr;
    gdk_wayland_surface_get_wl_surface: fn(Ptr) -> Ptr;

    g_free: fn(Ptr);
    g_idle_add: fn(Ptr, Ptr) -> u32;
    g_object_ref: fn(Ptr) -> Ptr;
    g_object_unref: fn(Ptr);
    gtk_event_controller_key_new: fn() -> Ptr;
    gtk_event_controller_set_propagation_phase: fn(Ptr, c_int);
    gtk_event_controller_get_current_event: fn(Ptr) -> Ptr;
    gtk_widget_add_controller: fn(Ptr, Ptr);
    gtk_im_multicontext_new: fn() -> Ptr;
    gtk_im_context_set_client_widget: fn(Ptr, Ptr);
    gtk_im_context_focus_in: fn(Ptr);
    gtk_im_context_focus_out: fn(Ptr);
    gtk_im_context_filter_keypress: fn(Ptr, Ptr) -> c_int;
    gtk_im_context_get_preedit_string: fn(Ptr, *mut *mut c_char, Ptr, *mut c_int);
    gtk_window_is_active: fn(Ptr) -> c_int;
    gtk_window_get_focus: fn(Ptr) -> Ptr;
    gtk_window_set_title: fn(Ptr, *const c_char);
    gtk_window_set_default_size: fn(Ptr, c_int, c_int);
    gtk_window_present: fn(Ptr);
    gtk_window_destroy: fn(Ptr);
    gtk_window_fullscreen: fn(Ptr);
    gtk_window_unfullscreen: fn(Ptr);
    gtk_window_is_fullscreen: fn(Ptr) -> c_int;
    gtk_widget_add_css_class: fn(Ptr, *const c_char);
    gtk_widget_remove_css_class: fn(Ptr, *const c_char);
    gtk_widget_set_hexpand: fn(Ptr, c_int);
    gtk_widget_set_vexpand: fn(Ptr, c_int);
    gtk_widget_queue_draw: fn(Ptr);
    gtk_widget_compute_bounds: fn(Ptr, Ptr, *mut GrapheneRect) -> c_int;
    gtk_widget_get_width: fn(Ptr) -> c_int;
    gtk_widget_get_style_context: fn(Ptr) -> Ptr;
    gtk_style_context_lookup_color: fn(Ptr, *const c_char, *mut GdkRgba) -> c_int;
    gtk_widget_set_size_request: fn(Ptr, c_int, c_int);
    gtk_widget_set_can_target: fn(Ptr, c_int);
    gtk_widget_set_visible: fn(Ptr, c_int);
    gtk_box_new: fn(c_int, c_int) -> Ptr;
    adw_toolbar_view_add_bottom_bar: fn(Ptr, Ptr);
    gtk_widget_get_height: fn(Ptr) -> c_int;
    gdk_surface_get_width: fn(Ptr) -> c_int;
    gdk_surface_get_height: fn(Ptr) -> c_int;
    gdk_surface_get_frame_clock: fn(Ptr) -> Ptr;
    gdk_frame_clock_get_frame_counter: fn(Ptr) -> i64;
    gdk_surface_set_input_region: fn(Ptr, Ptr);
    gdk_surface_set_opaque_region: fn(Ptr, Ptr);
    cairo_region_create: fn() -> Ptr;
    cairo_region_destroy: fn(Ptr);
    cairo_region_union_rectangle: fn(Ptr, *const CairoRectInt) -> c_int;
    cairo_region_subtract_rectangle: fn(Ptr, *const CairoRectInt) -> c_int;
    gtk_native_get_surface: fn(Ptr) -> Ptr;
    gdk_toplevel_get_state: fn(Ptr) -> c_int;
    gtk_native_get_surface_transform: fn(Ptr, *mut f64, *mut f64);
    gtk_drawing_area_new: fn() -> Ptr;
    gtk_css_provider_new: fn() -> Ptr;
    gtk_css_provider_load_from_string: fn(Ptr, *const c_char);
    gtk_style_context_add_provider_for_display: fn(Ptr, Ptr, u32);

    adw_init: fn();
    adw_window_new: fn() -> Ptr;
    adw_window_set_content: fn(Ptr, Ptr);
    adw_toolbar_view_new: fn() -> Ptr;
    adw_toolbar_view_add_top_bar: fn(Ptr, Ptr);
    adw_toolbar_view_set_content: fn(Ptr, Ptr);
    adw_toolbar_view_set_reveal_top_bars: fn(Ptr, c_int);
    adw_header_bar_new: fn() -> Ptr;
}

/// `GdkRGBA`.
#[repr(C)]
pub struct GdkRgba {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
}

/// The libraries' entry points, or why there are none.
pub fn api() -> Result<&'static Api, &'static str> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let gtk = dl::open(&[c"libgtk-4.so.1"]).ok_or("libgtk-4.so.1 is not installed")?;
        let adwaita =
            dl::open(&[c"libadwaita-1.so.0"]).ok_or("libadwaita-1.so.0 is not installed")?;
        resolve(gtk, adwaita)
    })
    .as_ref()
    .map_err(String::as_str)
}

/// A C string for passing in, with interior NULs dropped rather than
/// truncating the text at the first one.
pub fn c_string(text: &str) -> std::ffi::CString {
    std::ffi::CString::new(text.replace('\0', "")).expect("NULs were removed")
}

/// What a signal handler for `close-request` looks like.
pub type CloseRequest = unsafe extern "C" fn(window: Ptr, data: Ptr) -> c_int;

/// Connect a handler that takes no data of its own.
///
/// # Safety
///
/// `instance` must be a live `GObject` with a signal of that name, whose
/// handler has the prototype of `handler`.
pub unsafe fn connect(api: &Api, instance: Ptr, signal: &CStr, handler: CloseRequest) {
    // SAFETY: the caller's contract; GLib casts the handler back to the
    // prototype the signal declares.
    unsafe {
        (api.g_signal_connect_data)(
            instance,
            signal.as_ptr(),
            handler as *const c_void as Ptr,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CONNECT_DEFAULT,
        )
    };
}

/// Connect a handler that is given `data`, which it must know the type of.
///
/// # Safety
///
/// As [`connect`], and `data` must outlive the connection.
pub unsafe fn connect_with(api: &Api, instance: Ptr, signal: &CStr, handler: Ptr, data: Ptr) {
    // SAFETY: the caller's contract.
    unsafe {
        (api.g_signal_connect_data)(
            instance,
            signal.as_ptr(),
            handler,
            data,
            std::ptr::null_mut(),
            CONNECT_DEFAULT,
        )
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_symbol_resolves_where_gtk_and_libadwaita_are_installed() {
        match super::api() {
            Ok(_) => {}
            Err(why) if why.ends_with("is not installed") => eprintln!("skipped: {why}"),
            Err(why) => panic!("{why}"),
        }
    }
}
