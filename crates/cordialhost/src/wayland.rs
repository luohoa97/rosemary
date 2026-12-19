//! A `wl_subsurface` of the host window's surface, made over libwayland-client
//! without linking it.
//!
//! The connection is GDK's, and SDL has been handed the same one
//! (`sdl3::video::set_external_wayland_display`), because a subsurface names
//! both surfaces and they must be on one connection. Requests are marshalled
//! the way the generated header's inline wrappers do it.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

use crate::dl::{self, Ptr};

const WL_DISPLAY_GET_REGISTRY: u32 = 1;
const WL_REGISTRY_BIND: u32 = 0;
const WL_SUBCOMPOSITOR_GET_SUBSURFACE: u32 = 1;
const WL_COMPOSITOR_CREATE_REGION: u32 = 1;
const WL_REGION_DESTROY: u32 = 0;
const WL_REGION_ADD: u32 = 1;
const WL_SURFACE_SET_INPUT_REGION: u32 = 5;
const WL_SURFACE_COMMIT: u32 = 6;
const WL_SUBSURFACE_DESTROY: u32 = 0;
const WL_SUBSURFACE_SET_POSITION: u32 = 1;
const WL_SUBSURFACE_PLACE_ABOVE: u32 = 2;
const WL_SUBSURFACE_PLACE_BELOW: u32 = 3;
const WL_SUBSURFACE_SET_DESYNC: u32 = 5;
const WL_MARSHAL_FLAG_DESTROY: u32 = 1;
const SUBCOMPOSITOR_VERSION: u32 = 1;
/// `create_region` is in version 1.
const COMPOSITOR_VERSION: u32 = 1;

type Marshal = unsafe extern "C" fn(Ptr, u32, *const c_void, u32, u32, ...) -> Ptr;

#[allow(non_snake_case)]
pub(crate) struct Client {
    pub(crate) wl_proxy_marshal_flags: Marshal,
    pub(crate) wl_proxy_add_listener: unsafe extern "C" fn(Ptr, *const c_void, Ptr) -> c_int,
    pub(crate) wl_proxy_get_version: unsafe extern "C" fn(Ptr) -> u32,
    pub(crate) wl_proxy_create_wrapper: unsafe extern "C" fn(Ptr) -> Ptr,
    pub(crate) wl_proxy_wrapper_destroy: unsafe extern "C" fn(Ptr),
    pub(crate) wl_proxy_set_queue: unsafe extern "C" fn(Ptr, Ptr),
    pub(crate) wl_proxy_destroy: unsafe extern "C" fn(Ptr),
    pub(crate) wl_display_create_queue: unsafe extern "C" fn(Ptr) -> Ptr,
    pub(crate) wl_display_roundtrip_queue: unsafe extern "C" fn(Ptr, Ptr) -> c_int,
    pub(crate) wl_display_flush: unsafe extern "C" fn(Ptr) -> c_int,
    pub(crate) wl_event_queue_destroy: unsafe extern "C" fn(Ptr),
    pub(crate) wl_registry_interface: Ptr,
    pub(crate) wl_subcompositor_interface: Ptr,
    pub(crate) wl_subsurface_interface: Ptr,
    pub(crate) wl_compositor_interface: Ptr,
    pub(crate) wl_region_interface: Ptr,
    pub(crate) wl_surface_interface: Ptr,
    pub(crate) wl_buffer_interface: Ptr,
}

// SAFETY: function pointers and the addresses of libwayland's own statics.
unsafe impl Send for Client {}
unsafe impl Sync for Client {}

pub(crate) fn client() -> Result<&'static Client, &'static str> {
    static CLIENT: OnceLock<Result<Client, &'static str>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let handle = dl::open(&[c"libwayland-client.so.0"])
                .ok_or("libwayland-client.so.0 is not installed")?;
            macro_rules! function {
                ($name:ident) => {
                    // SAFETY: the prototype wayland-client.h declares for it.
                    unsafe { dl::entry(handle, cstr(concat!(stringify!($name), "\0"))) }.ok_or(
                        concat!(stringify!($name), " is missing from libwayland-client"),
                    )?
                };
            }
            macro_rules! symbol {
                ($name:ident) => {
                    dl::data(handle, cstr(concat!(stringify!($name), "\0"))).ok_or(concat!(
                        stringify!($name),
                        " is missing from libwayland-client"
                    ))?
                };
            }
            Ok(Client {
                wl_proxy_marshal_flags: function!(wl_proxy_marshal_flags),
                wl_proxy_add_listener: function!(wl_proxy_add_listener),
                wl_proxy_get_version: function!(wl_proxy_get_version),
                wl_proxy_create_wrapper: function!(wl_proxy_create_wrapper),
                wl_proxy_wrapper_destroy: function!(wl_proxy_wrapper_destroy),
                wl_proxy_set_queue: function!(wl_proxy_set_queue),
                wl_proxy_destroy: function!(wl_proxy_destroy),
                wl_display_create_queue: function!(wl_display_create_queue),
                wl_display_roundtrip_queue: function!(wl_display_roundtrip_queue),
                wl_display_flush: function!(wl_display_flush),
                wl_event_queue_destroy: function!(wl_event_queue_destroy),
                wl_registry_interface: symbol!(wl_registry_interface),
                wl_subcompositor_interface: symbol!(wl_subcompositor_interface),
                wl_subsurface_interface: symbol!(wl_subsurface_interface),
                wl_compositor_interface: symbol!(wl_compositor_interface),
                wl_region_interface: symbol!(wl_region_interface),
                wl_surface_interface: symbol!(wl_surface_interface),
                wl_buffer_interface: symbol!(wl_buffer_interface),
            })
        })
        .as_ref()
        .map_err(|why| *why)
}

/// `name`, which must end in a NUL, as the `CStr` `dlsym` wants.
pub(crate) fn cstr(name: &'static str) -> &'static CStr {
    CStr::from_bytes_with_nul(name.as_bytes()).expect("a NUL-terminated name")
}

#[repr(C)]
struct RegistryListener {
    global: unsafe extern "C" fn(Ptr, Ptr, u32, *const c_char, u32),
    global_remove: unsafe extern "C" fn(Ptr, Ptr, u32),
}

#[derive(Default)]
struct Globals {
    subcompositor: Option<(u32, u32)>,
    compositor: Option<(u32, u32)>,
}

unsafe extern "C" fn global(
    data: Ptr,
    _registry: Ptr,
    name: u32,
    interface: *const c_char,
    version: u32,
) {
    // SAFETY: `data` is the `Globals` `Subsurface::new` lent for the
    // roundtrip, and `interface` a NUL-terminated name libwayland owns.
    let (globals, interface) = unsafe { (&mut *(data as *mut Globals), CStr::from_ptr(interface)) };
    if interface == c"wl_subcompositor" {
        globals.subcompositor = Some((name, version));
    } else if interface == c"wl_compositor" {
        globals.compositor = Some((name, version));
    }
}

unsafe extern "C" fn global_remove(_data: Ptr, _registry: Ptr, _name: u32) {}

static LISTENER: RegistryListener = RegistryListener {
    global,
    global_remove,
};

/// A child surface placed in its parent's coordinates.
pub struct Subsurface {
    client: &'static Client,
    display: Ptr,
    subcompositor: Ptr,
    /// GDK has its own; this one makes the regions
    /// [`Self::set_parent_input_region`] sends, or is null when the bind
    /// failed and only GDK's region is sent.
    compositor: Ptr,
    subsurface: Ptr,
    position: (i32, i32),
    /// Whether it is above its parent, which is where a subsurface starts.
    above: bool,
}

// SAFETY: raw proxies, used from the one thread that owns the connection.
unsafe impl Send for Subsurface {}

impl Subsurface {
    /// Make `child` a subsurface of `parent`, both `wl_surface`s on `display`.
    ///
    /// Desynchronised, so the child's buffers show as SDL commits them and not
    /// when GTK next commits the parent. Its position is still double-buffered
    /// against the parent's commit: see [`Self::set_position`].
    ///
    /// `at` is where the child goes at once, and it is sent here, followed by a
    /// commit of the child and of `parent`. A subsurface that is made and left
    /// at its default position sits at (0, 0) of the parent, over the header
    /// bar, until something happens to commit the parent: GTK commits only
    /// when it has damage, so a window that is not repainting can show it
    /// there for ever. Adapted from Cordial's `host_window.rs`
    /// (GPL-3.0-or-later).
    ///
    /// # Safety
    ///
    /// All three must be live and on one connection, `child` must have no
    /// other role, and none may be destroyed before this is dropped.
    pub unsafe fn new(
        display: Ptr,
        parent: Ptr,
        child: Ptr,
        at: (i32, i32),
    ) -> Result<Self, String> {
        let client = client()?;
        // SAFETY: the caller's contract, and libwayland's documented use of a
        // private queue: the registry's events are dispatched here and not on
        // GDK's, whose handlers are not for this call to run.
        unsafe {
            let queue = (client.wl_display_create_queue)(display);
            let wrapper = (client.wl_proxy_create_wrapper)(display);
            if queue.is_null() || wrapper.is_null() {
                return Err("libwayland could not make an event queue".into());
            }
            (client.wl_proxy_set_queue)(wrapper, queue);
            let registry = (client.wl_proxy_marshal_flags)(
                wrapper,
                WL_DISPLAY_GET_REGISTRY,
                client.wl_registry_interface,
                (client.wl_proxy_get_version)(wrapper),
                0,
                std::ptr::null_mut::<c_void>(),
            );
            (client.wl_proxy_wrapper_destroy)(wrapper);
            let mut globals = Globals::default();
            (client.wl_proxy_add_listener)(
                registry,
                (&raw const LISTENER).cast(),
                (&raw mut globals).cast(),
            );
            let rounded = (client.wl_display_roundtrip_queue)(display, queue);
            let bound = match (rounded, globals.subcompositor) {
                (-1, _) => Err("the compositor connection failed".to_string()),
                (_, None) => Err("the compositor has no wl_subcompositor".to_string()),
                (_, Some((name, advertised))) => {
                    let version = advertised.min(SUBCOMPOSITOR_VERSION);
                    let subcompositor = (client.wl_proxy_marshal_flags)(
                        registry,
                        WL_REGISTRY_BIND,
                        client.wl_subcompositor_interface,
                        version,
                        0,
                        name,
                        *(client.wl_subcompositor_interface as *const *const c_char),
                        version,
                        std::ptr::null_mut::<c_void>(),
                    );
                    // Back on the default queue, so nothing it makes later
                    // is waiting on one that is about to be destroyed.
                    (client.wl_proxy_set_queue)(subcompositor, std::ptr::null_mut());
                    Ok(subcompositor)
                }
            };
            let compositor = match globals.compositor {
                Some((name, advertised)) if rounded != -1 => {
                    let version = advertised.min(COMPOSITOR_VERSION);
                    let compositor = (client.wl_proxy_marshal_flags)(
                        registry,
                        WL_REGISTRY_BIND,
                        client.wl_compositor_interface,
                        version,
                        0,
                        name,
                        *(client.wl_compositor_interface as *const *const c_char),
                        version,
                        std::ptr::null_mut::<c_void>(),
                    );
                    if !compositor.is_null() {
                        (client.wl_proxy_set_queue)(compositor, std::ptr::null_mut());
                    }
                    compositor
                }
                _ => std::ptr::null_mut(),
            };
            (client.wl_proxy_destroy)(registry);
            (client.wl_event_queue_destroy)(queue);
            if bound.is_err() && !compositor.is_null() {
                (client.wl_proxy_destroy)(compositor);
            }
            let subcompositor = bound?;
            if subcompositor.is_null() {
                return Err("wl_registry.bind of wl_subcompositor failed".into());
            }
            let subsurface = (client.wl_proxy_marshal_flags)(
                subcompositor,
                WL_SUBCOMPOSITOR_GET_SUBSURFACE,
                client.wl_subsurface_interface,
                (client.wl_proxy_get_version)(subcompositor),
                0,
                std::ptr::null_mut::<c_void>(),
                child,
                parent,
            );
            if subsurface.is_null() {
                return Err("wl_subcompositor.get_subsurface failed".into());
            }
            (client.wl_proxy_marshal_flags)(
                subsurface,
                WL_SUBSURFACE_SET_DESYNC,
                std::ptr::null(),
                (client.wl_proxy_get_version)(subsurface),
                0,
            );
            (client.wl_proxy_marshal_flags)(
                subsurface,
                WL_SUBSURFACE_SET_POSITION,
                std::ptr::null(),
                (client.wl_proxy_get_version)(subsurface),
                0,
                at.0 as c_int,
                at.1 as c_int,
            );
            // The child's own commit, so it exists as a subsurface with state,
            // and the parent's, which is what latches the position.
            (client.wl_proxy_marshal_flags)(
                child,
                WL_SURFACE_COMMIT,
                std::ptr::null(),
                (client.wl_proxy_get_version)(child),
                0,
            );
            (client.wl_proxy_marshal_flags)(
                parent,
                WL_SURFACE_COMMIT,
                std::ptr::null(),
                (client.wl_proxy_get_version)(parent),
                0,
            );
            (client.wl_display_flush)(display);
            Ok(Self {
                client,
                display,
                subcompositor,
                compositor,
                subsurface,
                position: at,
                above: true,
            })
        }
    }

    /// Where the child's top-left is, in the parent's surface coordinates.
    ///
    /// NOTE: `wl_subsurface.set_position` is applied with the parent's next
    /// commit, whether or not the subsurface is synchronised. GTK has already
    /// committed the layout change that moves the canvas by the time this
    /// learns of it, so the caller asks for another commit when this reports
    /// a change; without that a static window shows the child at its old
    /// place indefinitely. A resize drag still shows the child a frame or two
    /// behind its parent. Closing that wants the position and the child's matching
    /// buffer to land in one parent commit (`wp_fifo`, or a synchronised
    /// subsurface for the resize frame only); not attempted here.
    ///
    /// True when that was a change, which only takes effect once the parent
    /// commits: see [`HostWindow::queue_commit`](crate::HostWindow::queue_commit).
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    pub fn set_position(&mut self, x: i32, y: i32) -> bool {
        if self.position == (x, y) {
            return false;
        }
        self.position = (x, y);
        // SAFETY: a live subsurface; two `int` arguments, as the protocol
        // declares them.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.subsurface,
                WL_SUBSURFACE_SET_POSITION,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(self.subsurface),
                0,
                x as c_int,
                y as c_int,
            );
            (self.client.wl_display_flush)(self.display);
        }
        true
    }
}

impl Subsurface {
    /// Commit `parent` now, with nothing attached.
    ///
    /// `gtk_widget_queue_draw` asks GTK to repaint; it does not make it. GSK
    /// renders an unchanged node tree as no damage and so no
    /// `wl_surface.commit`, and a position, a stacking change or a region sent
    /// while the window's own content is unchanged then stays pending until
    /// something else repaints it (Cordial issue #7: alt-tab "fixed" it,
    /// because focus restyles the header bar). A commit with nothing attached
    /// applies pending subsurface state and changes nothing else. Run it on
    /// GTK's thread between frames, as the pump does. Adapted from Cordial's
    /// `android/wayland.rs` (GPL-3.0-or-later).
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    ///
    /// # Safety
    ///
    /// `parent` must be the live `wl_surface` this is a subsurface of.
    pub unsafe fn commit_parent(&self, parent: Ptr) {
        // SAFETY: a live `wl_surface`; `commit` takes no arguments.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                parent,
                WL_SURFACE_COMMIT,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(parent),
                0,
            );
            (self.client.wl_display_flush)(self.display);
        }
    }

    /// Give `parent` the input region `rects`, on the wire and at once, for
    /// its next commit (the caller's `commit_parent`). False when there is no
    /// compositor to make the region with.
    ///
    /// GDK's own `gdk_surface_set_input_region` is not enough on its own. It
    /// sends nothing until GDK next commits the surface, which is only when
    /// GTK renders with damage; and GTK sets a region of its own, the whole
    /// window less its shadow, whenever it lays the toplevel out again, in a
    /// frame that commits it (Cordial measured the second on a resize).
    /// INFERRED from the code and the trace, not observed on the wire: leaving
    /// full screen on 0.5.21 did both. The header bar's reveal animation laid
    /// the window out frame after frame, the hole over the canvas set after
    /// the last of them was never sent, and GTK's region, which covers the
    /// canvas, stayed. With the game's
    /// surface below the window for the overscan, the pointer then went to
    /// the window and never to the game (`WINDOW_MOUSE_LEAVE`, and no motion
    /// or click reached SDL again, in or out of the window), while the keys,
    /// which the host forwards, and devctl's clicks, which skip the
    /// compositor, still worked. Cordial's Android host sends its opaque
    /// region over the raw wire for the same reason.
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    ///
    /// # Safety
    ///
    /// `parent` must be the live `wl_surface` this is a subsurface of.
    pub unsafe fn set_parent_input_region(&self, parent: Ptr, rects: &[crate::Rect]) -> bool {
        if self.compositor.is_null() {
            return false;
        }
        // SAFETY: a live compositor and surface on this connection; the region
        // is made, used and destroyed here, and the surface keeps a copy.
        unsafe {
            let region = (self.client.wl_proxy_marshal_flags)(
                self.compositor,
                WL_COMPOSITOR_CREATE_REGION,
                self.client.wl_region_interface,
                (self.client.wl_proxy_get_version)(self.compositor),
                0,
                std::ptr::null_mut::<c_void>(),
            );
            if region.is_null() {
                return false;
            }
            for rect in rects {
                (self.client.wl_proxy_marshal_flags)(
                    region,
                    WL_REGION_ADD,
                    std::ptr::null(),
                    (self.client.wl_proxy_get_version)(region),
                    0,
                    rect.x as c_int,
                    rect.y as c_int,
                    rect.width as c_int,
                    rect.height as c_int,
                );
            }
            (self.client.wl_proxy_marshal_flags)(
                parent,
                WL_SURFACE_SET_INPUT_REGION,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(parent),
                0,
                region,
            );
            (self.client.wl_proxy_marshal_flags)(
                region,
                WL_REGION_DESTROY,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(region),
                WL_MARSHAL_FLAG_DESTROY,
            );
            (self.client.wl_display_flush)(self.display);
        }
        true
    }

    /// Put the child above `parent`, as it starts, or below it.
    ///
    /// A GTK dialog is drawn into its parent's own surface, and a child
    /// surface is above its parent by default, so a dialog presented over a
    /// window whose canvas is a subsurface is painted and never seen. Below the
    /// parent, the canvas is out of the way of anything the parent draws. Takes
    /// effect with the parent's next commit.
    ///
    /// True when that was a change.
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    ///
    /// # Safety
    ///
    /// `parent` must be the live `wl_surface` this is a subsurface of.
    pub unsafe fn place(&mut self, parent: Ptr, above: bool) -> bool {
        if self.above == above {
            return false;
        }
        self.above = above;
        let request = match above {
            true => WL_SUBSURFACE_PLACE_ABOVE,
            false => WL_SUBSURFACE_PLACE_BELOW,
        };
        // SAFETY: a live subsurface and, by the caller's contract, its parent's
        // `wl_surface`, which the protocol names as a valid sibling.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.subsurface,
                request,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(self.subsurface),
                0,
                parent,
            );
            (self.client.wl_display_flush)(self.display);
        }
        true
    }
}

impl Drop for Subsurface {
    fn drop(&mut self) {
        // SAFETY: the proxies this made; the destructor request frees each.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.subsurface,
                WL_SUBSURFACE_DESTROY,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(self.subsurface),
                WL_MARSHAL_FLAG_DESTROY,
            );
            (self.client.wl_proxy_destroy)(self.subcompositor);
            if !self.compositor.is_null() {
                (self.client.wl_proxy_destroy)(self.compositor);
            }
            (self.client.wl_display_flush)(self.display);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_symbol_resolves_where_libwayland_is_installed() {
        match super::client() {
            Ok(_) => {}
            Err(why) if why.ends_with("is not installed") => eprintln!("skipped: {why}"),
            Err(why) => panic!("{why}"),
        }
    }
}
