//! The hosted game's pointer capture: `sdl3::hosted_pointer`'s requests,
//! carried out with `cordialhost::PointerCapture` on GDK's pointer.
//!
//! Hosted on mutter, SDL's relative mode locked SDL's own `wl_pointer`, which
//! mutter acknowledges while leaving GTK's cursor free and sending no relative
//! motion; after the warp dance around it SDL's absolute motion stopped too,
//! so a right-drag camera died and UI clicks after it missed. See
//! `cordialhost::pointer` for the cause and the Android runtime it is taken
//! from.
//!
//! What a hook needs of a host window is published here each pump, so a hook
//! called from the guest's own `CGAssociateMouseAndMouseCursorPosition` never
//! has to borrow `host_embed`'s window list. If GDK has no pointer or the
//! compositor lacks the protocols, that is said once and no window is
//! claimed, which leaves SDL's own behaviour in place.

use std::ffi::c_void;
use std::sync::Mutex;

use cordialhost::PointerCapture;

/// A hosted game window and the surfaces a lock on it may use.
#[derive(Clone, Copy)]
pub struct Target {
    window: usize,
    /// SDL's `wl_surface` for the window: the subsurface.
    canvas: usize,
    /// The GTK toplevel's.
    toplevel: usize,
    /// The subsurface's position in the toplevel, for a hint on the toplevel.
    offset: (i32, i32),
}

impl Target {
    pub fn new(
        window: sdl3::Window,
        toplevel: *mut c_void,
        canvas: usize,
        offset: (i32, i32),
    ) -> Self {
        Self {
            window: window as usize,
            canvas,
            toplevel: toplevel as usize,
            offset,
        }
    }

    fn surface(&self) -> usize {
        match cordialhost::pointer::lock_on_toplevel() {
            true => self.toplevel,
            false => self.canvas,
        }
    }

    /// `at`, in the window's coordinates, in the locked surface's.
    fn hint(&self, at: (f32, f32)) -> (f32, f32) {
        match cordialhost::pointer::lock_on_toplevel() {
            true => (at.0 + self.offset.0 as f32, at.1 + self.offset.1 as f32),
            false => at,
        }
    }
}

enum State {
    /// Not tried: no host window has been published.
    Untried,
    Ready(PointerCapture),
    /// A retry is due; the flag is whether the failure was already said.
    Retry(bool),
    /// SDL keeps the pointer for now. GDK has no wl_pointer until the seat
    /// reports a pointer, which on a headless or hot-plugged setup is after
    /// the first window, so the capture is tried again every so many pumps.
    /// The count is pumps since the last try, and the second field is
    /// whether the reason was already said.
    Unavailable(u32, bool),
}

struct Bridge {
    state: State,
    targets: Vec<Target>,
    /// The window a lock was taken for, so it can be found again when the
    /// window goes.
    locked_for: Option<usize>,
}

static BRIDGE: Mutex<Bridge> = Mutex::new(Bridge {
    state: State::Untried,
    targets: Vec::new(),
    locked_for: None,
});

fn bridge<T>(f: impl FnOnce(&mut Bridge) -> T) -> T {
    f(&mut BRIDGE.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn install() {
    sdl3::hosted_pointer::install(sdl3::hosted_pointer::Capture {
        hosts,
        lock,
        unlock,
        place,
        confirmed: cordialhost::pointer::confirmed,
    });
}

fn hosts(window: sdl3::Window) -> bool {
    bridge(|b| {
        matches!(b.state, State::Ready(_)) && b.targets.iter().any(|t| t.window == window as usize)
    })
}

fn lock(window: sdl3::Window, _at: (f32, f32)) {
    let _commits = sdl3::compositor::guard();
    bridge(|b| {
        let Some(target) = b
            .targets
            .iter()
            .find(|t| t.window == window as usize)
            .copied()
        else {
            return;
        };
        if let State::Ready(capture) = &mut b.state {
            capture.lock(target.surface() as *mut c_void, "relative mode asked");
            b.locked_for = capture.held().then_some(target.window);
        }
    });
}

fn unlock(window: sdl3::Window, at: (f32, f32), reason: &'static str) {
    let _commits = sdl3::compositor::guard();
    bridge(|b| {
        let target = b
            .targets
            .iter()
            .find(|t| t.window == window as usize)
            .copied();
        if let State::Ready(capture) = &mut b.state {
            match target {
                Some(target) => capture.unlock(Some(target.hint(at)), reason),
                None => capture.abandon(reason),
            }
        }
        b.locked_for = None;
    });
}

fn place(window: sdl3::Window, at: (f32, f32)) {
    let _commits = sdl3::compositor::guard();
    bridge(|b| {
        let target = b
            .targets
            .iter()
            .find(|t| t.window == window as usize)
            .copied();
        if let (State::Ready(capture), Some(target)) = (&mut b.state, target) {
            capture.place(target.hint(at), "the game moved its cursor");
        }
    });
}

/// One turn: take this pump's host windows, make the capture the first time,
/// let a lock go with a window that went, and hand the deltas to SDL.
pub fn pump(display: Option<*mut c_void>, targets: Vec<Target>) {
    let _commits = sdl3::compositor::guard();
    let stale = bridge(|b| {
        let stale = matches!(&b.state, State::Ready(capture) if capture.is_stale());
        if stale {
            // Tried again at once below: a mouse that was back before this
            // pump has a new pointer already.
            b.state = State::Retry(false);
            b.locked_for = None;
        }
        stale
    });
    if stale {
        // Nothing is locked any more. Left believing it is, a window's next
        // request would be taken as already met.
        sdl3::hosted_pointer::release_all("mouse disconnected");
    }
    let gone = bridge(|b| {
        if let State::Unavailable(since, said) = &mut b.state {
            *since += 1;
            if *since >= 60 {
                b.state = State::Retry(*said);
            }
        }
        if matches!(b.state, State::Untried | State::Retry(_))
            && !targets.is_empty()
            && let Some(display) = display
        {
            // SAFETY: GDK's display, on GTK's thread, which is this one.
            let said = matches!(b.state, State::Retry(true));
            b.state = match unsafe { PointerCapture::new(display) } {
                Ok(capture) => {
                    if said {
                        eprintln!("rosemary: host: pointer: capture through GDK's pointer ready");
                    }
                    State::Ready(capture)
                }
                Err(why) => {
                    if !said {
                        eprintln!(
                            "rosemary: host: pointer: no capture through GDK's pointer \
                             ({why}); SDL's own relative mode is used until GDK has one"
                        );
                    }
                    State::Unavailable(0, true)
                }
            };
        }
        b.targets = targets;
        let gone = b
            .locked_for
            .filter(|window| !b.targets.iter().any(|t| t.window == *window));
        if gone.is_some() {
            if let State::Ready(capture) = &mut b.state {
                capture.abandon("window destroyed");
            }
            b.locked_for = None;
        }
        gone
    });
    if let Some(window) = gone {
        sdl3::hosted_pointer::forget(window as sdl3::Window);
    }
    cordialhost::pointer::tick();
    sdl3::hosted_pointer::place();
    if let Some((dx, dy)) = cordialhost::pointer::take_motion() {
        sdl3::hosted_pointer::deliver(dx, dy);
    }
}

/// The process is ending: give the cursor back where the game had it.
pub fn exit() {
    sdl3::hosted_pointer::release_all("app exit");
}
