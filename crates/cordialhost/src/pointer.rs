//! Capturing the pointer for a hosted game through GDK's own `wl_pointer`.
//!
//! Hosted, the game's SDL window is a role-less `wl_subsurface` of a GTK
//! toplevel on GTK's connection, and SDL's relative mouse mode locks the
//! pointer through SDL's own `wl_pointer`. On GNOME (mutter) that lock and the
//! relative pointer made for it are acknowledged and then do nothing: the
//! desktop cursor stays free and no relative motion arrives, so a right-drag
//! camera stops turning and, once SDL's mode was toggled off and on again for a
//! warp, SDL's absolute motion stopped as well while buttons kept arriving.
//! Cordial's Android runtime hit the same thing and documents the cause in
//! `cordial-runtime/src/android/wayland.rs` (GPL-3.0-or-later, adapted here):
//! the object that owns the cursor over a GTK window is GDK's `wl_pointer`,
//! and a constraint made on any other pointer object can be granted while
//! leaving that cursor free. So this locks with GDK's pointer, binds
//! `zwp_relative_pointer_v1` for that same pointer, and hands the deltas to
//! the caller, which queues them into SDL as motion.
//!
//! One capture per process: GDK has one default seat and one pointer, and the
//! listeners keep their state in statics for that reason.
//!
//! The protocol tables are written out here, as `sdl3::wayland` and the
//! Android runtime do: libwayland-client exports only the core interfaces.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::dl::{self, Ptr};

fn trace_on() -> bool {
    crate::trace::on()
}

macro_rules! trace {
    ($($arg:tt)*) => {
        if trace_on() {
            eprintln!("rosemary: host: pointer: {}", format_args!($($arg)*));
        }
    };
}

// ----------------------------------------------------------- the decisions

/// Where a lock is, as far as this side knows. The request and the
/// compositor's answer are kept apart: there is no reply that means refused,
/// only `locked` never arriving, and a client that takes the request as the
/// fact feeds a camera motion that will never come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No lock object.
    Free,
    /// A lock object exists and the compositor has not said `locked`.
    Requested,
    /// The compositor said `locked`: relative motion is the camera's.
    Locked,
    /// The compositor said `unlocked` (focus loss and the like). The lock is
    /// persistent, so the object stays and may be reactivated; destroying it
    /// here would turn a pause into a permanent loss.
    Paused,
}

/// The capture's state, apart from any Wayland object, so the rules can be
/// tested.
#[derive(Debug)]
pub struct Machine {
    phase: Phase,
    requested_at: Option<Instant>,
    refusal_reported: bool,
    /// Deltas not yet handed on.
    pending: (f32, f32),
    /// Relative events this second: used, and dropped for arriving unlocked.
    used: u32,
    ignored: u32,
    window_start: Option<Instant>,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

/// How long a request may go unanswered before it is reported as refused.
const REFUSAL_AFTER: Duration = Duration::from_secs(1);

impl Machine {
    pub const fn new() -> Self {
        Self {
            phase: Phase::Free,
            requested_at: None,
            refusal_reported: false,
            pending: (0.0, 0.0),
            used: 0,
            ignored: 0,
            window_start: None,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// A lock was asked for. True when a lock object is to be made; a second
    /// request while one exists makes nothing.
    pub fn request(&mut self, now: Instant) -> bool {
        if self.phase != Phase::Free {
            return false;
        }
        self.phase = Phase::Requested;
        self.requested_at = Some(now);
        self.pending = (0.0, 0.0);
        true
    }

    /// The compositor's `locked`. Arriving at a lock is not a movement: what
    /// was pending belonged to the free cursor.
    pub fn locked(&mut self) {
        if self.phase == Phase::Free {
            return;
        }
        self.phase = Phase::Locked;
        self.requested_at = None;
        self.pending = (0.0, 0.0);
    }

    /// The compositor's `unlocked`.
    pub fn unlocked(&mut self) {
        if self.phase == Phase::Locked {
            self.phase = Phase::Paused;
        }
        self.pending = (0.0, 0.0);
    }

    /// The lock is being destroyed. True when there was one to destroy.
    pub fn release(&mut self) -> bool {
        let had = self.phase != Phase::Free;
        self.phase = Phase::Free;
        self.requested_at = None;
        self.pending = (0.0, 0.0);
        had
    }

    /// One `relative_motion`. Relative motion arrives whenever the seat's
    /// pointer has focus, lock or no lock; only a confirmed lock makes it the
    /// camera's; otherwise the absolute motion SDL reports already carries it.
    pub fn motion(&mut self, dx: f32, dy: f32) {
        if self.phase == Phase::Locked {
            self.pending.0 += dx;
            self.pending.1 += dy;
            self.used += 1;
        } else {
            self.ignored += 1;
        }
    }

    /// What has accumulated since the last call, or `None` for no movement.
    pub fn take(&mut self) -> Option<(f32, f32)> {
        let taken = std::mem::take(&mut self.pending);
        (taken != (0.0, 0.0)).then_some(taken)
    }

    /// Whether a request has gone unanswered long enough to call it refused,
    /// said once per process.
    pub fn refused(&mut self, now: Instant) -> bool {
        let late = self.phase == Phase::Requested
            && self
                .requested_at
                .is_some_and(|at| now.duration_since(at) > REFUSAL_AFTER);
        if late && !self.refusal_reported {
            self.refusal_reported = true;
            return true;
        }
        false
    }

    /// Once a second, the counts for the second just ended, if any arrived.
    pub fn rate(&mut self, now: Instant) -> Option<(u32, u32)> {
        let start = *self.window_start.get_or_insert(now);
        if now.duration_since(start) < Duration::from_secs(1) {
            return None;
        }
        self.window_start = Some(now);
        let counts = (
            std::mem::take(&mut self.used),
            std::mem::take(&mut self.ignored),
        );
        (counts != (0, 0)).then_some(counts)
    }
}

static MACHINE: Mutex<Machine> = Mutex::new(Machine::new());

fn machine<T>(f: impl FnOnce(&mut Machine) -> T) -> T {
    f(&mut MACHINE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Whether to lock the GTK toplevel rather than the game's subsurface.
///
/// As Cordial's Android runtime decides it (`constrain_toplevel`): a lock
/// becomes active only on the surface that has pointer focus, which over the
/// canvas is the subsurface, so on mutter a lock on the toplevel is granted
/// and never activates. KWin is the exception (it activates a subsurface lock
/// and still lets the cursor leave, KDE bug 463088), and Hyprland never
/// answers `locked` for a subsurface. `ROSEMARY_POINTER_LOCK_SURFACE` (or
/// Cordial's `CORDIAL_POINTER_LOCK_SURFACE`) = `toplevel` | `canvas` overrules
/// the guess.
pub fn lock_on_toplevel() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let chosen = var("ROSEMARY_POINTER_LOCK_SURFACE");
        let chosen = match chosen.is_empty() {
            true => var("CORDIAL_POINTER_LOCK_SURFACE"),
            false => chosen,
        };
        let mut desktop = var("XDG_CURRENT_DESKTOP");
        // sway does not set it. Started from a console, its socket is the only sign.
        if desktop.is_empty() && std::env::var_os("SWAYSOCK").is_some() {
            desktop = "sway".into();
        }
        choose_toplevel(
            &chosen,
            &desktop,
            &var("XDG_SESSION_DESKTOP"),
            std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some(),
        )
    })
}

/// Whether the host surface's input region covers the canvas: a dialog is up,
/// or the lock is constrained on the toplevel and must activate there.
pub fn claims_whole_window(dialog_up: bool) -> bool {
    cordial_window_policy::claims_whole_window(dialog_up, lock_on_toplevel(), false)
}

pub fn choose_toplevel(chosen: &str, desktop: &str, session: &str, hyprland: bool) -> bool {
    // sway activates a constraint only on the surface with keyboard focus
    // (`handle_pointer_constraint`), which is GTK's toplevel and never the
    // game's subsurface: a canvas lock there is never answered (Cordial #413).
    let sway = |names: &str| names.split(':').any(|n| n.eq_ignore_ascii_case("sway"));
    cordial_window_policy::lock_on_toplevel(chosen, desktop, session, hyprland)
        || (chosen != "canvas" && (sway(desktop) || sway(session)))
}

/// Whether a locked camera gets the compositor's accelerated deltas. As
/// Cordial's: accelerated unless `ROSEMARY_POINTER_ACCEL` (or
/// `CORDIAL_POINTER_ACCEL`) is `unlocked`, which picks the raw pair.
fn accelerated() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = |name: &str| std::env::var(name).as_deref() == Ok("unlocked");
        !(raw("ROSEMARY_POINTER_ACCEL") || raw("CORDIAL_POINTER_ACCEL"))
    })
}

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
static UNTYPED: Types<6> = Types([std::ptr::null(); 6]);

static POINTER_CONSTRAINTS_INTERFACE: Interface = Interface {
    name: c"zwp_pointer_constraints_v1".as_ptr(),
    version: 1,
    method_count: 3,
    methods: (&raw const POINTER_CONSTRAINTS_REQUESTS).cast(),
    event_count: 0,
    events: std::ptr::null(),
};
static POINTER_CONSTRAINTS_REQUESTS: [Message; 3] = [
    Message {
        name: c"destroy".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
    Message {
        name: c"lock_pointer".as_ptr(),
        signature: c"noo?ou".as_ptr(),
        types: (&raw const LOCK_POINTER_TYPES).cast(),
    },
    Message {
        name: c"confine_pointer".as_ptr(),
        signature: c"noo?ou".as_ptr(),
        types: (&raw const UNTYPED).cast(),
    },
];
static LOCK_POINTER_TYPES: Types<5> = Types([
    &raw const LOCKED_POINTER_INTERFACE,
    std::ptr::null(),
    std::ptr::null(),
    std::ptr::null(),
    std::ptr::null(),
]);

static LOCKED_POINTER_INTERFACE: Interface = Interface {
    name: c"zwp_locked_pointer_v1".as_ptr(),
    version: 1,
    method_count: 3,
    methods: (&raw const LOCKED_POINTER_REQUESTS).cast(),
    event_count: 2,
    events: (&raw const LOCKED_POINTER_EVENTS).cast(),
};
static LOCKED_POINTER_REQUESTS: [Message; 3] = [
    Message {
        name: c"destroy".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
    Message {
        name: c"set_cursor_position_hint".as_ptr(),
        signature: c"ff".as_ptr(),
        types: (&raw const UNTYPED).cast(),
    },
    Message {
        name: c"set_region".as_ptr(),
        signature: c"?o".as_ptr(),
        types: (&raw const UNTYPED).cast(),
    },
];
static LOCKED_POINTER_EVENTS: [Message; 2] = [
    Message {
        name: c"locked".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
    Message {
        name: c"unlocked".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
];

static RELATIVE_POINTER_MANAGER_INTERFACE: Interface = Interface {
    name: c"zwp_relative_pointer_manager_v1".as_ptr(),
    version: 1,
    method_count: 2,
    methods: (&raw const RELATIVE_POINTER_MANAGER_REQUESTS).cast(),
    event_count: 0,
    events: std::ptr::null(),
};
static RELATIVE_POINTER_MANAGER_REQUESTS: [Message; 2] = [
    Message {
        name: c"destroy".as_ptr(),
        signature: c"".as_ptr(),
        types: NO_TYPES,
    },
    Message {
        name: c"get_relative_pointer".as_ptr(),
        signature: c"no".as_ptr(),
        types: (&raw const GET_RELATIVE_POINTER_TYPES).cast(),
    },
];
static GET_RELATIVE_POINTER_TYPES: Types<2> =
    Types([&raw const RELATIVE_POINTER_INTERFACE, std::ptr::null()]);

static RELATIVE_POINTER_INTERFACE: Interface = Interface {
    name: c"zwp_relative_pointer_v1".as_ptr(),
    version: 1,
    method_count: 1,
    methods: (&raw const RELATIVE_POINTER_REQUESTS).cast(),
    event_count: 1,
    events: (&raw const RELATIVE_POINTER_EVENTS).cast(),
};
static RELATIVE_POINTER_REQUESTS: [Message; 1] = [Message {
    name: c"destroy".as_ptr(),
    signature: c"".as_ptr(),
    types: NO_TYPES,
}];
static RELATIVE_POINTER_EVENTS: [Message; 1] = [Message {
    name: c"relative_motion".as_ptr(),
    signature: c"uuffff".as_ptr(),
    types: (&raw const UNTYPED).cast(),
}];

const WL_DISPLAY_GET_REGISTRY: u32 = 1;
const WL_REGISTRY_BIND: u32 = 0;
const WL_SURFACE_COMMIT: u32 = 6;
const WL_MARSHAL_FLAG_DESTROY: u32 = 1;
const LOCK_POINTER: u32 = 1;
/// `persistent`: a `oneshot` lock is destroyed by the compositor the first
/// time it deactivates, which is every alt-tab. The way out is this side
/// destroying the object, not the compositor happening to.
const LIFETIME_PERSISTENT: u32 = 2;
const LOCKED_POINTER_DESTROY: u32 = 0;
/// `destroy` on the constraints manager, the relative-pointer manager and the
/// relative pointer alike.
const DESTROY: u32 = 0;
const LOCKED_POINTER_SET_CURSOR_POSITION_HINT: u32 = 1;
const GET_RELATIVE_POINTER: u32 = 1;

type Marshal = unsafe extern "C" fn(Ptr, u32, *const c_void, u32, u32, ...) -> Ptr;

#[allow(non_snake_case)]
struct Client {
    wl_proxy_marshal_flags: Marshal,
    wl_proxy_add_listener: unsafe extern "C" fn(Ptr, *const c_void, Ptr) -> c_int,
    wl_proxy_get_version: unsafe extern "C" fn(Ptr) -> u32,
    wl_proxy_create_wrapper: unsafe extern "C" fn(Ptr) -> Ptr,
    wl_proxy_wrapper_destroy: unsafe extern "C" fn(Ptr),
    wl_proxy_set_queue: unsafe extern "C" fn(Ptr, Ptr),
    wl_proxy_destroy: unsafe extern "C" fn(Ptr),
    wl_display_create_queue: unsafe extern "C" fn(Ptr) -> Ptr,
    wl_display_roundtrip_queue: unsafe extern "C" fn(Ptr, Ptr) -> c_int,
    wl_display_flush: unsafe extern "C" fn(Ptr) -> c_int,
    wl_event_queue_destroy: unsafe extern "C" fn(Ptr),
    wl_registry_interface: Ptr,
    gdk_display_get_default: unsafe extern "C" fn() -> Ptr,
    gdk_display_get_default_seat: unsafe extern "C" fn(Ptr) -> Ptr,
    gdk_seat_get_pointer: unsafe extern "C" fn(Ptr) -> Ptr,
    gdk_wayland_device_get_wl_pointer: unsafe extern "C" fn(Ptr) -> Ptr,
    g_signal_connect_data: unsafe extern "C" fn(Ptr, *const c_char, Ptr, Ptr, Ptr, c_int) -> u64,
}

// SAFETY: function pointers and the address of libwayland's static.
unsafe impl Send for Client {}
unsafe impl Sync for Client {}

fn client() -> Result<&'static Client, &'static str> {
    static CLIENT: std::sync::OnceLock<Result<Client, &'static str>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let wayland = dl::open(&[c"libwayland-client.so.0"])
                .ok_or("libwayland-client.so.0 is not installed")?;
            let gtk = dl::open(&[c"libgtk-4.so.1"]).ok_or("libgtk-4.so.1 is not installed")?;
            macro_rules! function {
                ($handle:expr, $name:ident) => {
                    // SAFETY: the prototype the library's header declares.
                    unsafe { dl::entry($handle, cstr(concat!(stringify!($name), "\0"))) }
                        .ok_or(concat!(stringify!($name), " is missing"))?
                };
            }
            Ok(Client {
                wl_proxy_marshal_flags: function!(wayland, wl_proxy_marshal_flags),
                wl_proxy_add_listener: function!(wayland, wl_proxy_add_listener),
                wl_proxy_get_version: function!(wayland, wl_proxy_get_version),
                wl_proxy_create_wrapper: function!(wayland, wl_proxy_create_wrapper),
                wl_proxy_wrapper_destroy: function!(wayland, wl_proxy_wrapper_destroy),
                wl_proxy_set_queue: function!(wayland, wl_proxy_set_queue),
                wl_proxy_destroy: function!(wayland, wl_proxy_destroy),
                wl_display_create_queue: function!(wayland, wl_display_create_queue),
                wl_display_roundtrip_queue: function!(wayland, wl_display_roundtrip_queue),
                wl_display_flush: function!(wayland, wl_display_flush),
                wl_event_queue_destroy: function!(wayland, wl_event_queue_destroy),
                wl_registry_interface: dl::data(wayland, c"wl_registry_interface")
                    .ok_or("wl_registry_interface is missing")?,
                gdk_display_get_default: function!(gtk, gdk_display_get_default),
                gdk_display_get_default_seat: function!(gtk, gdk_display_get_default_seat),
                gdk_seat_get_pointer: function!(gtk, gdk_seat_get_pointer),
                gdk_wayland_device_get_wl_pointer: function!(
                    gtk,
                    gdk_wayland_device_get_wl_pointer
                ),
                g_signal_connect_data: function!(gtk, g_signal_connect_data),
            })
        })
        .as_ref()
        .map_err(|why| *why)
}

fn cstr(name: &'static str) -> &'static CStr {
    CStr::from_bytes_with_nul(name.as_bytes()).expect("a NUL-terminated name")
}

#[repr(C)]
struct RegistryListener {
    global: unsafe extern "C" fn(Ptr, Ptr, u32, *const c_char, u32),
    global_remove: unsafe extern "C" fn(Ptr, Ptr, u32),
}

#[derive(Default)]
struct Globals {
    constraints: Option<u32>,
    relative: Option<u32>,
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
    if interface == c"zwp_pointer_constraints_v1" {
        globals.constraints = Some(name);
    } else if interface == c"zwp_relative_pointer_manager_v1" {
        globals.relative = Some(name);
    }
}

unsafe extern "C" fn global_remove(_data: Ptr, _registry: Ptr, _name: u32) {}

static REGISTRY_LISTENER: RegistryListener = RegistryListener {
    global,
    global_remove,
};

#[repr(C)]
struct LockedListener {
    locked: unsafe extern "C" fn(Ptr, Ptr),
    unlocked: unsafe extern "C" fn(Ptr, Ptr),
}

unsafe extern "C" fn on_locked(_data: Ptr, _lock: Ptr) {
    machine(Machine::locked);
    trace!("compositor sent locked");
}

unsafe extern "C" fn on_unlocked(_data: Ptr, _lock: Ptr) {
    machine(Machine::unlocked);
    trace!("compositor sent unlocked (persistent lock kept; it may come back)");
}

static LOCKED_LISTENER: LockedListener = LockedListener {
    locked: on_locked,
    unlocked: on_unlocked,
};

#[repr(C)]
struct RelativeListener {
    relative_motion: unsafe extern "C" fn(Ptr, Ptr, u32, u32, i32, i32, i32, i32),
}

unsafe extern "C" fn on_relative_motion(
    _data: Ptr,
    _relative: Ptr,
    _utime_hi: u32,
    _utime_lo: u32,
    dx: i32,
    dy: i32,
    dx_unaccel: i32,
    dy_unaccel: i32,
) {
    let (dx, dy) = match accelerated() {
        true => (dx, dy),
        false => (dx_unaccel, dy_unaccel),
    };
    machine(|m| m.motion(from_fixed(dx), from_fixed(dy)));
}

static RELATIVE_LISTENER: RelativeListener = RelativeListener {
    relative_motion: on_relative_motion,
};

fn from_fixed(v: i32) -> f32 {
    v as f32 / 256.0
}

fn to_fixed(v: f32) -> i32 {
    (v * 256.0).round() as i32
}

/// GDK's default seat and the `wl_pointer` it has now, either null.
///
/// # Safety
///
/// On GTK's thread.
unsafe fn gdk_pointer(client: &Client) -> (Ptr, Ptr) {
    // SAFETY: GDK's entry points on GTK's thread; null-checked.
    unsafe {
        let gdk = (client.gdk_display_get_default)();
        let seat = match gdk.is_null() {
            true => std::ptr::null_mut(),
            false => (client.gdk_display_get_default_seat)(gdk),
        };
        (seat, seat_pointer(client, seat))
    }
}

/// The `wl_pointer` GDK has for `seat` now, or null.
///
/// # Safety
///
/// On GTK's thread, with `seat` null or live.
unsafe fn seat_pointer(client: &Client, seat: Ptr) -> Ptr {
    if seat.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's contract; null-checked.
    unsafe {
        let device = (client.gdk_seat_get_pointer)(seat);
        match device.is_null() {
            true => device,
            false => (client.gdk_wayland_device_get_wl_pointer)(device),
        }
    }
}

/// Whether GDK has let go of the pointer the capture was made for. A flag set
/// as it happens, because looking later is not enough: the replacement can be
/// allocated where the old one was and compare equal to it.
static POINTER_GONE: AtomicBool = AtomicBool::new(false);

/// `GdkSeat::device-removed`, which GDK emits for a seat's pointer straight
/// after releasing its `wl_pointer`. It comes for keyboards and touchscreens
/// too, and those leave the pointer where it was. The seat is asked, not the
/// device: GDK has taken the device's seat away by now, and looking a pointer
/// up through it is a null dereference inside GTK.
unsafe extern "C" fn on_device_removed(seat: Ptr, _device: Ptr, _data: Ptr) {
    // SAFETY: the live seat the signal is emitted on, on GTK's thread.
    if let Ok(client) = client()
        && unsafe { seat_pointer(client, seat) }.is_null()
    {
        POINTER_GONE.store(true, Ordering::Relaxed);
        trace!("GDK released its wl_pointer: the seat has no mouse");
    }
}

/// GDK's pointer, the constraints manager and a relative pointer for it.
///
/// Good for as long as GDK keeps that pointer. It releases it when the seat
/// loses its last mouse and makes another when one returns, so a holder asks
/// [`PointerCapture::is_stale`] and replaces a stale one.
pub struct PointerCapture {
    client: &'static Client,
    display: Ptr,
    constraints: Ptr,
    /// GDK's, borrowed: not to be used, nor passed in a request, once stale.
    pointer: Ptr,
    relative: Ptr,
    /// The live lock and the surface it is on, or null.
    lock: Ptr,
    surface: Ptr,
}

// SAFETY: raw proxies, used from the one thread that owns the connection.
unsafe impl Send for PointerCapture {}

impl PointerCapture {
    /// Bind what a capture needs on `display`, which must be GDK's.
    ///
    /// # Safety
    ///
    /// `display` must be GDK's live `wl_display`, and this called on GTK's
    /// thread.
    pub unsafe fn new(display: Ptr) -> Result<Self, String> {
        let client = client()?;
        // SAFETY: GTK's thread, by the caller's contract.
        let (seat, pointer) = unsafe { gdk_pointer(client) };
        if pointer.is_null() {
            return Err("GDK exposes no wl_pointer for its default seat".into());
        }
        // The seat outlives its pointers, so one connection serves them all.
        static WATCHED: AtomicBool = AtomicBool::new(false);
        if !WATCHED.swap(true, Ordering::Relaxed) {
            // SAFETY: the live seat, and a handler of the signal's prototype.
            unsafe {
                (client.g_signal_connect_data)(
                    seat,
                    c"device-removed".as_ptr(),
                    on_device_removed as *const c_void as Ptr,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                )
            };
        }
        POINTER_GONE.store(false, Ordering::Relaxed);
        // SAFETY: a private queue for the registry walk, as `Subsurface::new`
        // does, so GDK's handlers are not run from here.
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
                (&raw const REGISTRY_LISTENER).cast(),
                (&raw mut globals).cast(),
            );
            let rounded = (client.wl_display_roundtrip_queue)(display, queue);
            let bind = |name: u32, interface: &'static Interface| {
                let proxy = (client.wl_proxy_marshal_flags)(
                    registry,
                    WL_REGISTRY_BIND,
                    (interface as *const Interface).cast(),
                    1,
                    0,
                    name,
                    interface.name,
                    1u32,
                    std::ptr::null_mut::<c_void>(),
                );
                if !proxy.is_null() {
                    // The default queue, which GDK and SDL dispatch.
                    (client.wl_proxy_set_queue)(proxy, std::ptr::null_mut());
                }
                proxy
            };
            let bound = match (rounded, globals.constraints, globals.relative) {
                (-1, _, _) => Err("the compositor connection failed".to_string()),
                (_, Some(c), Some(r)) => Ok((
                    bind(c, &POINTER_CONSTRAINTS_INTERFACE),
                    bind(r, &RELATIVE_POINTER_MANAGER_INTERFACE),
                )),
                _ => Err("the compositor has no zwp_pointer_constraints_v1 and \
                     zwp_relative_pointer_manager_v1 pair"
                    .to_string()),
            };
            (client.wl_proxy_destroy)(registry);
            (client.wl_event_queue_destroy)(queue);
            let (constraints, manager) = bound?;
            if constraints.is_null() || manager.is_null() {
                return Err("binding the pointer protocols failed".into());
            }
            // Kept as long as the capture: it is per pointer, not per lock,
            // and reports nothing the machine does not gate.
            let relative = (client.wl_proxy_marshal_flags)(
                manager,
                GET_RELATIVE_POINTER,
                (&raw const RELATIVE_POINTER_INTERFACE).cast(),
                1,
                0,
                std::ptr::null_mut::<c_void>(),
                pointer,
            );
            destroy(client, manager);
            if relative.is_null() {
                destroy(client, constraints);
                return Err("zwp_relative_pointer_manager_v1.get_relative_pointer failed".into());
            }
            (client.wl_proxy_add_listener)(
                relative,
                (&raw const RELATIVE_LISTENER).cast(),
                std::ptr::null_mut(),
            );
            (client.wl_display_flush)(display);
            trace!(
                "capture ready: GDK wl_pointer {pointer:p}, relative pointer {relative:p}, \
                 lock on {}, {} deltas",
                if lock_on_toplevel() {
                    "toplevel"
                } else {
                    "canvas"
                },
                if accelerated() {
                    "accelerated"
                } else {
                    "unaccelerated"
                }
            );
            Ok(Self {
                client,
                display,
                constraints,
                pointer,
                relative,
                lock: std::ptr::null_mut(),
                surface: std::ptr::null_mut(),
            })
        }
    }

    /// Whether GDK no longer has the pointer this was made for. Nothing more
    /// can be locked with it: drop it and make another.
    pub fn is_stale(&self) -> bool {
        // SAFETY: GTK's thread, as `new` requires of the capture's owner. The
        // comparison is for a seat replaced whole, which says nothing on the
        // old one.
        POINTER_GONE.load(Ordering::Relaxed)
            || unsafe { gdk_pointer(self.client) }.1 != self.pointer
    }

    /// Lock GDK's pointer on `surface`, a live `wl_surface` on this
    /// connection. Nothing when a lock is already held, or when the pointer
    /// has gone: naming it in a request would end the connection.
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    pub fn lock(&mut self, surface: Ptr, why: &str) {
        if self.is_stale() {
            trace!("lock requested ({why}): GDK's pointer has gone");
            return;
        }
        if !machine(|m| m.request(Instant::now())) {
            trace!(
                "lock requested ({why}): already held, phase {:?}",
                machine(|m| m.phase())
            );
            return;
        }
        // SAFETY: live proxies; the arguments are `lock_pointer`'s "noo?ou",
        // a null region meaning the whole surface.
        let lock = unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.constraints,
                LOCK_POINTER,
                (&raw const LOCKED_POINTER_INTERFACE).cast(),
                1,
                0,
                std::ptr::null_mut::<c_void>(),
                surface,
                self.pointer,
                std::ptr::null_mut::<c_void>(),
                LIFETIME_PERSISTENT,
            )
        };
        if lock.is_null() {
            machine(Machine::release);
            trace!("lock requested ({why}): lock_pointer failed");
            return;
        }
        // SAFETY: the proxy just made, and one slot per declared event.
        unsafe {
            (self.client.wl_proxy_add_listener)(
                lock,
                (&raw const LOCKED_LISTENER).cast(),
                std::ptr::null_mut(),
            );
            (self.client.wl_display_flush)(self.display);
        }
        self.lock = lock;
        self.surface = surface;
        trace!("lock requested ({why}) on wl_surface {surface:p}");
    }

    /// Destroy the lock, putting the cursor at `hint` (surface-local to the
    /// locked surface) so it reappears where the game's cursor is. The hint
    /// is double-buffered state applied by the surface's commit, and only
    /// while the lock exists, so it is sent and committed before the destroy;
    /// the second commit is the one KWin applies the unlock with.
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    pub fn unlock(&mut self, hint: Option<(f32, f32)>, why: &str) {
        let had = machine(Machine::release);
        if self.lock.is_null() {
            if had {
                trace!("unlock ({why}): no lock object");
            }
            return;
        }
        // SAFETY: the live lock and the live surface it is on.
        unsafe {
            if let Some((x, y)) = hint {
                (self.client.wl_proxy_marshal_flags)(
                    self.lock,
                    LOCKED_POINTER_SET_CURSOR_POSITION_HINT,
                    std::ptr::null(),
                    1,
                    0,
                    to_fixed(x),
                    to_fixed(y),
                );
                self.commit_surface();
            }
            (self.client.wl_proxy_marshal_flags)(
                self.lock,
                LOCKED_POINTER_DESTROY,
                std::ptr::null(),
                1,
                WL_MARSHAL_FLAG_DESTROY,
            );
            self.commit_surface();
            (self.client.wl_display_flush)(self.display);
        }
        trace!(
            "unlock ({why}): lock destroyed on wl_surface {:p}, cursor hinted to {hint:?}",
            self.surface
        );
        self.lock = std::ptr::null_mut();
        self.surface = std::ptr::null_mut();
    }

    /// Move a locked cursor to `at` (surface-local to the locked surface). The
    /// protocol moves a cursor only as a lock goes, so this lets the lock go
    /// with the point as its hint and takes another in the same batch.
    ///
    /// The caller holds `sdl3::compositor::guard()`.
    pub fn place(&mut self, at: (f32, f32), why: &str) {
        let surface = self.surface;
        if self.lock.is_null() || self.is_stale() {
            return;
        }
        self.unlock(Some(at), why);
        self.lock(surface, why);
        if self.held() {
            // KWin takes the new lock with the surface's next commit. Left to
            // GTK's next frame, a moving hand carries the cursor off first.
            // SAFETY: the surface the old lock was on, live as `unlock` needed.
            unsafe {
                self.commit_surface();
                (self.client.wl_display_flush)(self.display);
            }
        }
    }

    /// Destroy the lock of a surface that is already gone, as with its window:
    /// nothing is committed to it, and there is nowhere to hint the cursor.
    pub fn abandon(&mut self, why: &str) {
        machine(Machine::release);
        if self.lock.is_null() {
            return;
        }
        // SAFETY: the live lock proxy; its surface is not touched.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.lock,
                LOCKED_POINTER_DESTROY,
                std::ptr::null(),
                1,
                WL_MARSHAL_FLAG_DESTROY,
            );
            (self.client.wl_display_flush)(self.display);
        }
        trace!("unlock ({why}): lock destroyed with its surface gone");
        self.lock = std::ptr::null_mut();
        self.surface = std::ptr::null_mut();
    }

    /// The surface the lock is on, or null.
    pub fn locked_surface(&self) -> Ptr {
        self.surface
    }

    /// # Safety
    ///
    /// `self.surface` must be live.
    unsafe fn commit_surface(&self) {
        // SAFETY: the caller's contract; `commit` takes no arguments.
        unsafe {
            (self.client.wl_proxy_marshal_flags)(
                self.surface,
                WL_SURFACE_COMMIT,
                std::ptr::null(),
                (self.client.wl_proxy_get_version)(self.surface),
                0,
            );
        }
    }

    /// Whether a lock object exists.
    pub fn held(&self) -> bool {
        !self.lock.is_null()
    }
}

impl Drop for PointerCapture {
    fn drop(&mut self) {
        self.abandon("capture dropped");
        // SAFETY: this capture's own proxies, live until here. Neither
        // request names the pointer, which may be gone.
        unsafe {
            destroy(self.client, self.relative);
            destroy(self.client, self.constraints);
            (self.client.wl_display_flush)(self.display);
        }
    }
}

/// # Safety
///
/// `proxy` must be a live version 1 object whose request 0 is `destroy`, and
/// is not to be used again.
unsafe fn destroy(client: &Client, proxy: Ptr) {
    // SAFETY: the caller's contract; `destroy` takes no arguments.
    unsafe {
        (client.wl_proxy_marshal_flags)(
            proxy,
            DESTROY,
            std::ptr::null(),
            1,
            WL_MARSHAL_FLAG_DESTROY,
        );
    }
}

/// Whether the compositor has confirmed the lock and not taken it away.
pub fn confirmed() -> bool {
    machine(|m| m.phase()) == Phase::Locked
}

/// Where the lock is, for the development control surface's `info`: a drag
/// that leaves the camera still reads differently at `Requested` (the
/// compositor never answered) than at `Locked`.
pub fn phase() -> Phase {
    machine(|m| m.phase())
}

/// The relative motion a confirmed lock gathered since the last call.
pub fn take_motion() -> Option<(f32, f32)> {
    machine(Machine::take)
}

/// Once per pump: the per-second count and a refused request, as trace.
pub fn tick() {
    let now = Instant::now();
    let (refused, rate, phase) = machine(|m| (m.refused(now), m.rate(now), m.phase()));
    if refused {
        // Said whether or not tracing: a dead camera is otherwise
        // indistinguishable from a bug in the input path.
        eprintln!(
            "rosemary: host: pointer: the compositor never answered the lock request with \
             `locked`; it may decline, and camera drags will then let the cursor leave"
        );
    }
    if let Some((used, ignored)) = rate {
        trace!("relative motion {used}/s delivered, {ignored}/s ignored (phase {phase:?})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deltas_count_only_once_the_compositor_confirms() {
        let t = Instant::now();
        let mut m = Machine::new();
        m.motion(5.0, 5.0);
        assert!(m.request(t));
        assert!(!m.request(t), "a second request makes no second lock");
        m.motion(1.0, 1.0);
        assert_eq!(m.take(), None, "requested is not locked");
        m.locked();
        m.motion(1.5, -2.0);
        m.motion(0.5, 1.0);
        assert_eq!(m.take(), Some((2.0, -1.0)));
        assert_eq!(m.take(), None);
    }

    #[test]
    fn a_compositor_unlock_pauses_and_a_relock_resumes() {
        let t = Instant::now();
        let mut m = Machine::new();
        m.request(t);
        m.locked();
        m.motion(3.0, 0.0);
        m.unlocked();
        assert_eq!(m.phase(), Phase::Paused);
        assert_eq!(m.take(), None, "pending motion is dropped with the lock");
        m.motion(1.0, 0.0);
        assert_eq!(m.take(), None);
        assert!(!m.request(t), "a paused persistent lock still exists");
        m.locked();
        m.motion(1.0, 0.0);
        assert_eq!(m.take(), Some((1.0, 0.0)));
    }

    #[test]
    fn release_frees_and_late_events_do_nothing() {
        let t = Instant::now();
        let mut m = Machine::new();
        assert!(!m.release());
        m.request(t);
        m.locked();
        assert!(m.release());
        m.locked();
        assert_eq!(
            m.phase(),
            Phase::Free,
            "a locked after the destroy is ignored"
        );
        m.motion(1.0, 1.0);
        assert_eq!(m.take(), None);
        assert!(m.request(t), "free again, so the next request makes a lock");
    }

    #[test]
    fn an_unanswered_request_is_reported_once() {
        let t = Instant::now();
        let mut m = Machine::new();
        m.request(t);
        assert!(!m.refused(t));
        assert!(m.refused(t + Duration::from_millis(1100)));
        assert!(!m.refused(t + Duration::from_secs(5)));
    }

    #[test]
    fn rate_reports_per_second() {
        let t = Instant::now();
        let mut m = Machine::new();
        assert_eq!(m.rate(t), None);
        m.request(t);
        m.locked();
        m.motion(1.0, 0.0);
        m.motion(1.0, 0.0);
        m.release();
        m.motion(1.0, 0.0);
        assert_eq!(m.rate(t + Duration::from_millis(500)), None);
        assert_eq!(m.rate(t + Duration::from_millis(1001)), Some((2, 1)));
        assert_eq!(m.rate(t + Duration::from_millis(2100)), None);
    }

    #[test]
    fn the_locked_surface_is_chosen_as_cordial_chooses_it() {
        assert!(!choose_toplevel("", "GNOME", "gnome", false));
        assert!(choose_toplevel("", "KDE", "", false));
        assert!(choose_toplevel("", "", "plasmawayland", false));
        assert!(choose_toplevel("", "", "", true));
        assert!(choose_toplevel("toplevel", "GNOME", "", false));
        assert!(!choose_toplevel("canvas", "KDE", "", false));
        assert!(choose_toplevel("", "sway:wlroots", "", false));
        assert!(choose_toplevel("", "", "sway", false));
        assert!(!choose_toplevel("", "labwc:wlroots", "", false));
        assert!(!choose_toplevel("canvas", "sway", "", false));
    }

    #[test]
    fn fixed_point_round_trips() {
        assert_eq!(from_fixed(to_fixed(12.5)), 12.5);
        assert_eq!(from_fixed(-256), -1.0);
    }

    #[test]
    fn every_symbol_resolves_where_the_libraries_are_installed() {
        match client() {
            Ok(_) => {}
            Err(why) if why.ends_with("is not installed") => eprintln!("skipped: {why}"),
            Err(why) => panic!("{why}"),
        }
    }
}
