//! A plain-colour `wl_subsurface` kept under the game's, over the canvas.
//!
//! The canvas is a hole in the host window, and the game's surface shows
//! through it. A resize drag changes the hole before the game has drawn a
//! frame at the new size, and the strip the game does not cover shows the
//! desktop. A surface of the window's own background colour below the game
//! fills that strip. It is one pixel stretched by `wp_viewport`, so a resize
//! costs a request and no buffer. A compositor without both protocols gets no
//! backing, and the strip is as it was.
//!
//! The protocol tables are written out as `pointer.rs` does: libwayland-client
//! exports only the core interfaces.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::Rect;
use crate::dl::Ptr;
use crate::wayland::{Client, client};

const WL_DISPLAY_GET_REGISTRY: u32 = 1;
const WL_REGISTRY_BIND: u32 = 0;
const WL_COMPOSITOR_CREATE_SURFACE: u32 = 0;
const WL_SUBCOMPOSITOR_GET_SUBSURFACE: u32 = 1;
const WL_SURFACE_DESTROY: u32 = 0;
const WL_SURFACE_ATTACH: u32 = 1;
const WL_SURFACE_DAMAGE: u32 = 2;
const WL_SURFACE_COMMIT: u32 = 6;
const WL_BUFFER_DESTROY: u32 = 0;
const WL_SUBSURFACE_DESTROY: u32 = 0;
const WL_SUBSURFACE_SET_POSITION: u32 = 1;
const WL_SUBSURFACE_PLACE_BELOW: u32 = 3;
const WL_SUBSURFACE_SET_DESYNC: u32 = 5;
const WP_VIEWPORTER_GET_VIEWPORT: u32 = 1;
const WP_VIEWPORT_DESTROY: u32 = 0;
const WP_VIEWPORT_SET_DESTINATION: u32 = 2;
const SINGLE_PIXEL_CREATE_U32_RGBA_BUFFER: u32 = 1;
const WL_MARSHAL_FLAG_DESTROY: u32 = 1;
/// Every request used here is in version 1 of its interface.
const VERSION: u32 = 1;

// ------------------------------------------------------------- the protocol

#[repr(C)]
struct Message {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const Interface,
}

#[repr(C)]
struct Interface {
    name: *const c_char,
    version: c_int,
    method_count: c_int,
    methods: *const Message,
    event_count: c_int,
    events: *const Message,
}

#[repr(transparent)]
struct Types<const N: usize>([*const Interface; N]);

// SAFETY: immutable descriptions that point only at other statics.
unsafe impl Sync for Message {}
unsafe impl Sync for Interface {}
unsafe impl<const N: usize> Sync for Types<N> {}

const NO_TYPES: *const *const Interface = std::ptr::null();
static UNTYPED: Types<5> = Types([std::ptr::null(); 5]);

static VIEWPORTER_INTERFACE: Interface = Interface {
    name: c"wp_viewporter".as_ptr(),
    version: 1,
    method_count: 2,
    methods: (&raw const VIEWPORTER_REQUESTS).cast(),
    event_count: 0,
    events: std::ptr::null(),
};
static VIEWPORTER_REQUESTS: [Message; 2] = [
    Message {
        name: c"destroy".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
    Message {
        name: c"get_viewport".as_ptr(),
        signature: c"no".as_ptr(),
        types: (&raw const GET_VIEWPORT_TYPES).cast(),
    },
];
static GET_VIEWPORT_TYPES: Types<2> = Types([&raw const VIEWPORT_INTERFACE, std::ptr::null()]);

static VIEWPORT_INTERFACE: Interface = Interface {
    name: c"wp_viewport".as_ptr(),
    version: 1,
    method_count: 3,
    methods: (&raw const VIEWPORT_REQUESTS).cast(),
    event_count: 0,
    events: std::ptr::null(),
};
static VIEWPORT_REQUESTS: [Message; 3] = [
    Message {
        name: c"destroy".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
    Message {
        name: c"set_source".as_ptr(),
        signature: c"ffff".as_ptr(),
        types: (&raw const UNTYPED).cast(),
    },
    Message {
        name: c"set_destination".as_ptr(),
        signature: c"ii".as_ptr(),
        types: (&raw const UNTYPED).cast(),
    },
];

static SINGLE_PIXEL_INTERFACE: Interface = Interface {
    name: c"wp_single_pixel_buffer_manager_v1".as_ptr(),
    version: 1,
    method_count: 2,
    methods: (&raw const SINGLE_PIXEL_REQUESTS).cast(),
    event_count: 0,
    events: std::ptr::null(),
};
static SINGLE_PIXEL_REQUESTS: [Message; 2] = [
    Message {
        name: c"destroy".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
    Message {
        name: c"create_u32_rgba_buffer".as_ptr(),
        signature: c"nuuuu".as_ptr(),
        types: (&raw const UNTYPED).cast(),
    },
];

// ------------------------------------------------------------- the registry

#[repr(C)]
struct RegistryListener {
    global: unsafe extern "C" fn(Ptr, Ptr, u32, *const c_char, u32),
    global_remove: unsafe extern "C" fn(Ptr, Ptr, u32),
}

#[derive(Default)]
struct Globals {
    compositor: Option<u32>,
    subcompositor: Option<u32>,
    viewporter: Option<u32>,
    single_pixel: Option<u32>,
}

unsafe extern "C" fn global(
    data: Ptr,
    _registry: Ptr,
    name: u32,
    interface: *const c_char,
    _version: u32,
) {
    // SAFETY: `data` is the `Globals` lent for the roundtrip, and `interface`
    // a NUL-terminated name libwayland owns.
    let (globals, interface) = unsafe { (&mut *(data as *mut Globals), CStr::from_ptr(interface)) };
    if interface == c"wl_compositor" {
        globals.compositor = Some(name);
    } else if interface == c"wl_subcompositor" {
        globals.subcompositor = Some(name);
    } else if interface == c"wp_viewporter" {
        globals.viewporter = Some(name);
    } else if interface == c"wp_single_pixel_buffer_manager_v1" {
        globals.single_pixel = Some(name);
    }
}

unsafe extern "C" fn global_remove(_data: Ptr, _registry: Ptr, _name: u32) {}

static LISTENER: RegistryListener = RegistryListener {
    global,
    global_remove,
};

// ------------------------------------------------------------- the backing

/// The window's background, as an opaque pixel.
pub type Colour = [u32; 3];

pub struct Backing {
    client: &'static Client,
    display: Ptr,
    compositor: Ptr,
    subcompositor: Ptr,
    viewporter: Ptr,
    single_pixel: Ptr,
    surface: Ptr,
    subsurface: Ptr,
    viewport: Ptr,
    buffer: Ptr,
    colour: Colour,
    rect: Rect,
}

// SAFETY: raw proxies, used from the one thread that owns the connection.
unsafe impl Send for Backing {}

impl Backing {
    /// A backing over `rect` below `sibling`, a subsurface of `parent`. Both
    /// `wl_surface`s are on `display`'s connection. An error says which of the
    /// four protocols the compositor lacks.
    ///
    /// The caller holds `sdl3::compositor::guard()`, and commits `parent` for
    /// the position and the stacking to take effect.
    ///
    /// # Safety
    ///
    /// `display`, `parent` and `sibling` must be live and on one connection,
    /// and outlive the result.
    pub unsafe fn new(
        display: Ptr,
        parent: Ptr,
        sibling: Ptr,
        rect: Rect,
        colour: Colour,
    ) -> Result<Self, String> {
        let client = client()?;
        // SAFETY: the caller's contract, and a private event queue for the
        // registry as `Subsurface::new` uses.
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
            let bind = |name: Option<u32>, interface: Ptr| -> Ptr {
                let Some(name) = name else {
                    return std::ptr::null_mut();
                };
                let bound = (client.wl_proxy_marshal_flags)(
                    registry,
                    WL_REGISTRY_BIND,
                    interface,
                    VERSION,
                    0,
                    name,
                    // A `wl_interface` starts with its name.
                    *(interface as *const *const c_char),
                    VERSION,
                    std::ptr::null_mut::<c_void>(),
                );
                if !bound.is_null() {
                    // Back on the default queue, which outlives the private one.
                    (client.wl_proxy_set_queue)(bound, std::ptr::null_mut());
                }
                bound
            };
            let none = std::ptr::null_mut::<c_void>();
            let (compositor, subcompositor, viewporter, single_pixel) = if rounded == -1 {
                (none, none, none, none)
            } else {
                (
                    bind(globals.compositor, client.wl_compositor_interface),
                    bind(globals.subcompositor, client.wl_subcompositor_interface),
                    bind(
                        globals.viewporter,
                        (&raw const VIEWPORTER_INTERFACE).cast_mut().cast(),
                    ),
                    bind(
                        globals.single_pixel,
                        (&raw const SINGLE_PIXEL_INTERFACE).cast_mut().cast(),
                    ),
                )
            };
            (client.wl_proxy_destroy)(registry);
            (client.wl_event_queue_destroy)(queue);
            let mut this = Self {
                client,
                display,
                compositor,
                subcompositor,
                viewporter,
                single_pixel,
                surface: std::ptr::null_mut(),
                subsurface: std::ptr::null_mut(),
                viewport: std::ptr::null_mut(),
                buffer: std::ptr::null_mut(),
                colour,
                rect,
            };
            let missing = [
                (compositor, "wl_compositor"),
                (subcompositor, "wl_subcompositor"),
                (viewporter, "wp_viewporter"),
                (single_pixel, "wp_single_pixel_buffer_manager_v1"),
            ]
            .iter()
            .find(|(proxy, _)| proxy.is_null())
            .map(|(_, name)| *name);
            if let Some(name) = missing {
                // Dropped with whatever was bound; `Drop` skips the null ones.
                return Err(format!("the compositor has no {name}"));
            }
            this.surface = (client.wl_proxy_marshal_flags)(
                compositor,
                WL_COMPOSITOR_CREATE_SURFACE,
                client.wl_surface_interface,
                (client.wl_proxy_get_version)(compositor),
                0,
                std::ptr::null_mut::<c_void>(),
            );
            if this.surface.is_null() {
                return Err("wl_compositor.create_surface failed".into());
            }
            this.subsurface = (client.wl_proxy_marshal_flags)(
                subcompositor,
                WL_SUBCOMPOSITOR_GET_SUBSURFACE,
                client.wl_subsurface_interface,
                (client.wl_proxy_get_version)(subcompositor),
                0,
                std::ptr::null_mut::<c_void>(),
                this.surface,
                parent,
            );
            if this.subsurface.is_null() {
                return Err("wl_subcompositor.get_subsurface failed".into());
            }
            let version = (client.wl_proxy_get_version)(this.subsurface);
            (client.wl_proxy_marshal_flags)(
                this.subsurface,
                WL_SUBSURFACE_SET_DESYNC,
                std::ptr::null(),
                version,
                0,
            );
            (client.wl_proxy_marshal_flags)(
                this.subsurface,
                WL_SUBSURFACE_PLACE_BELOW,
                std::ptr::null(),
                version,
                0,
                sibling,
            );
            this.viewport = (client.wl_proxy_marshal_flags)(
                viewporter,
                WP_VIEWPORTER_GET_VIEWPORT,
                (&raw const VIEWPORT_INTERFACE).cast_mut().cast(),
                VERSION,
                0,
                std::ptr::null_mut::<c_void>(),
                this.surface,
            );
            if this.viewport.is_null() {
                return Err("wp_viewporter.get_viewport failed".into());
            }
            this.attach(colour)?;
            this.resize(rect);
            this.commit();
            Ok(this)
        }
    }

    /// A one-pixel buffer of `colour` on the surface, replacing any before.
    ///
    /// # Safety
    ///
    /// Every proxy is live: this is called from `new` and `update` only.
    unsafe fn attach(&mut self, colour: Colour) -> Result<(), String> {
        let client = self.client;
        // SAFETY: the caller's contract; the request takes four `uint`s.
        let buffer = unsafe {
            (client.wl_proxy_marshal_flags)(
                self.single_pixel,
                SINGLE_PIXEL_CREATE_U32_RGBA_BUFFER,
                client.wl_buffer_interface,
                VERSION,
                0,
                std::ptr::null_mut::<c_void>(),
                colour[0],
                colour[1],
                colour[2],
                u32::MAX,
            )
        };
        if buffer.is_null() {
            return Err("wp_single_pixel_buffer_manager_v1.create_u32_rgba_buffer failed".into());
        }
        // SAFETY: a live surface, the buffer just made, and the old one, which
        // the compositor has copied what it needs of.
        unsafe {
            (client.wl_proxy_marshal_flags)(
                self.surface,
                WL_SURFACE_ATTACH,
                std::ptr::null(),
                (client.wl_proxy_get_version)(self.surface),
                0,
                buffer,
                0 as c_int,
                0 as c_int,
            );
            (client.wl_proxy_marshal_flags)(
                self.surface,
                WL_SURFACE_DAMAGE,
                std::ptr::null(),
                (client.wl_proxy_get_version)(self.surface),
                0,
                0 as c_int,
                0 as c_int,
                i32::MAX,
                i32::MAX,
            );
            if !self.buffer.is_null() {
                (client.wl_proxy_marshal_flags)(
                    self.buffer,
                    WL_BUFFER_DESTROY,
                    std::ptr::null(),
                    (client.wl_proxy_get_version)(self.buffer),
                    WL_MARSHAL_FLAG_DESTROY,
                );
            }
        }
        self.buffer = buffer;
        self.colour = colour;
        Ok(())
    }

    /// Stretch the one pixel over `rect`'s size and put it at its origin.
    fn resize(&mut self, rect: Rect) {
        let client = self.client;
        // SAFETY: a live viewport and subsurface; `ii` and two `int`s.
        unsafe {
            (client.wl_proxy_marshal_flags)(
                self.viewport,
                WP_VIEWPORT_SET_DESTINATION,
                std::ptr::null(),
                (client.wl_proxy_get_version)(self.viewport),
                0,
                rect.width.max(1) as c_int,
                rect.height.max(1) as c_int,
            );
            (client.wl_proxy_marshal_flags)(
                self.subsurface,
                WL_SUBSURFACE_SET_POSITION,
                std::ptr::null(),
                (client.wl_proxy_get_version)(self.subsurface),
                0,
                rect.x as c_int,
                rect.y as c_int,
            );
        }
        self.rect = rect;
    }

    fn commit(&self) {
        // SAFETY: a live surface; `commit` takes no arguments.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.surface,
                WL_SURFACE_COMMIT,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(self.surface),
                0,
            );
            (self.client.wl_display_flush)(self.display);
        }
    }

    /// Follow the canvas and the theme. True when the position changed, which
    /// takes effect with the parent's next commit like the game's own.
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    pub fn update(&mut self, rect: Rect, colour: Colour) -> bool {
        let moved = (rect.x, rect.y) != (self.rect.x, self.rect.y);
        let resized = (rect.width, rect.height) != (self.rect.width, self.rect.height);
        let recoloured = colour != self.colour;
        if !(moved || resized || recoloured) {
            return false;
        }
        if recoloured {
            // SAFETY: every proxy is live while the backing is.
            if let Err(why) = unsafe { self.attach(colour) } {
                eprintln!("rosemary: host: backing colour not changed ({why})");
            }
        }
        if moved || resized {
            self.resize(rect);
        }
        self.commit();
        moved
    }

    /// Below `sibling` again, after the game's surface was restacked. Takes
    /// effect with the parent's next commit.
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    ///
    /// # Safety
    ///
    /// `sibling` must be the live `wl_surface` this was made below.
    pub unsafe fn restack(&self, sibling: Ptr) {
        // SAFETY: a live subsurface and its sibling.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.subsurface,
                WL_SUBSURFACE_PLACE_BELOW,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(self.subsurface),
                0,
                sibling,
            );
            (self.client.wl_display_flush)(self.display);
        }
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        let client = self.client;
        let destroy = |proxy: Ptr, request: u32| {
            if !proxy.is_null() {
                // SAFETY: a proxy this made; the destructor request frees it.
                unsafe {
                    (client.wl_proxy_marshal_flags)(
                        proxy,
                        request,
                        std::ptr::null(),
                        (client.wl_proxy_get_version)(proxy),
                        WL_MARSHAL_FLAG_DESTROY,
                    );
                }
            }
        };
        destroy(self.viewport, WP_VIEWPORT_DESTROY);
        destroy(self.subsurface, WL_SUBSURFACE_DESTROY);
        destroy(self.surface, WL_SURFACE_DESTROY);
        destroy(self.buffer, WL_BUFFER_DESTROY);
        for proxy in [
            self.compositor,
            self.subcompositor,
            self.viewporter,
            self.single_pixel,
        ] {
            if !proxy.is_null() {
                // SAFETY: a global this bound; these have no destructor
                // request worth sending, so only the proxy is freed.
                unsafe { (client.wl_proxy_destroy)(proxy) };
            }
        }
        // SAFETY: a live display.
        unsafe { (client.wl_display_flush)(self.display) };
    }
}
