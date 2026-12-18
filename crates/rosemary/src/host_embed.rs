//! `ROSEMARY_HOST=cordial-adw`: show the program's first window inside
//! Cordial's libadwaita window instead of in a toplevel of its own.
//!
//! One process, one Wayland connection: GTK opens it, SDL is handed the same
//! one, and the program's SDL surface is made a `wl_subsurface` of the GTK
//! toplevel and kept over its canvas. The titlebar and menus are GTK's, so
//! appkit draws none (`appkit::decor::embed`).
//!
//! The first titled window only. Later windows, dialogs and popups are
//! ordinary SDL windows, as is a window the runtime has to remake (a guest
//! asking for OpenGL).
//!
//! Web views are the exception: GTK is on this window's display from here on,
//! so the web view engine cannot open a private one, and shows each view as an
//! `AdwDialog` over this window instead. See `webkit::host`.
//!
//! This is the only place that knows both sides, which is why it is here and
//! neither `appkit` nor `cordialhost` calls the other.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::thread::ThreadId;

use cordialhost::{HostWindow, Subsurface};

/// What selects this host. The one accepted value names Cordial's.
pub const ENV: &str = "ROSEMARY_HOST";

/// How big the canvas starts. The program's own first window size is not
/// known when the window has to exist, which is before video starts.
const CANVAS_SIZE: (i32, i32) = (1280, 720);

struct Child {
    sdl: sdl3::Window,
    subsurface: Subsurface,
    /// The size the SDL window was last told to be.
    size: (i32, i32),
}

struct Host {
    window: HostWindow,
    child: Option<Child>,
}

thread_local! {
    /// GTK is not thread safe, and everything here runs on the video thread.
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    /// A web view dialog is up, so the canvas is below the window it is
    /// presented in. Kept apart from `HOST` so that it can be set while that
    /// is borrowed.
    static DIALOG_UP: Cell<bool> = const { Cell::new(false) };
}

/// The host window's widget and the thread it belongs to, for the web view
/// engine, which asks from wherever the guest makes its first web view.
struct Hosted {
    widget: usize,
    thread: ThreadId,
}

static HOSTED: OnceLock<Hosted> = OnceLock::new();

pub fn configure() {
    match std::env::var(ENV).as_deref() {
        Err(_) | Ok("") => {}
        Ok("cordial-adw") => enable(),
        Ok(other) => eprintln!("rosemary: host: {ENV}={other} is not recognised; ignored"),
    }
}

fn enable() {
    if std::env::var_os(sdl3::desktop::ENV).is_some() {
        eprintln!(
            "rosemary: host: {ENV} has no effect on the virtual desktop ({}); ignored",
            sdl3::desktop::ENV
        );
        return;
    }
    appkit::decor::embed();
    sdl3::video::set_external_wayland_display(open_host);
    appkit::embed::install(appkit::embed::Embedder { adopt });
    appkit::event::add_pump_hook(pump);
    webkit::host::install(webkit::host::Host {
        parent: web_view_parent,
        dialogs_open,
    });
}

fn web_view_parent() -> webkit::host::Parent {
    use webkit::host::Parent;
    match HOSTED.get() {
        None => Parent::None,
        Some(hosted) if hosted.thread == std::thread::current().id() => {
            Parent::Window(hosted.widget as *mut c_void)
        }
        Some(_) => Parent::OtherThread,
    }
}

/// A web view dialog is drawn into the window's own surface, which the
/// program's canvas is a subsurface above: lower the canvas while one is up.
fn dialogs_open(open: bool) {
    DIALOG_UP.set(open);
    // Applied now if the host is free, and by the next pump if not.
    HOST.with(|host| {
        if let Ok(mut host) = host.try_borrow_mut()
            && let Some(host) = host.as_mut()
        {
            stack(host);
        }
    });
}

/// Put the canvas above the window, or below it for a dialog.
fn stack(host: &mut Host) {
    let (Some(child), Some(parent)) = (host.child.as_mut(), host.window.wl_surface()) else {
        return;
    };
    let _commits = sdl3::compositor::guard();
    // SAFETY: the host window's own surface, which the child was made a
    // subsurface of and which outlives it.
    unsafe { child.subsurface.place(parent, !DIALOG_UP.get()) };
}

/// Open the host window and give SDL its connection. Runs inside the first
/// start of video, which is the latest GTK can be first on its display.
fn open_host() -> *mut c_void {
    let window = match HostWindow::new(CANVAS_SIZE.0, CANVAS_SIZE.1) {
        Ok(window) => window,
        Err(why) => {
            // The chrome is already off, so what follows is a window with no
            // titlebar. Said once, here, where the cause is.
            eprintln!(
                "rosemary: host: no host window ({why}); the program's window will have no titlebar"
            );
            return std::ptr::null_mut();
        }
    };
    let display = window.wl_display().unwrap_or(std::ptr::null_mut());
    let _ = HOSTED.set(Hosted {
        widget: window.widget() as usize,
        thread: std::thread::current().id(),
    });
    HOST.with(|host| {
        *host.borrow_mut() = Some(Host {
            window,
            child: None,
        })
    });
    display
}

/// Make the program's role-less window a subsurface of the host's.
fn adopt(sdl: sdl3::Window) -> bool {
    HOST.with(|host| {
        let mut host = host.borrow_mut();
        let Some(host) = host.as_mut() else {
            return false;
        };
        let Some((display, child)) = sdl3::video::wayland_surface(sdl) else {
            eprintln!("rosemary: host: SDL gave the window no Wayland surface");
            return false;
        };
        let (Some(host_display), Some(parent)) =
            (host.window.wl_display(), host.window.wl_surface())
        else {
            return false;
        };
        if display != host_display {
            eprintln!("rosemary: host: SDL is not on the host window's Wayland connection");
            return false;
        }
        let _commits = sdl3::compositor::guard();
        // SAFETY: three live objects on one connection; the child has no role,
        // as it was made for this, and the host window outlives it.
        let subsurface = match unsafe { Subsurface::new(display, parent, child) } {
            Ok(subsurface) => subsurface,
            Err(why) => {
                eprintln!("rosemary: host: no subsurface ({why})");
                return false;
            }
        };
        host.child = Some(Child {
            sdl,
            subsurface,
            size: (0, 0),
        });
        place(host);
        true
    })
}

/// Keep the window over the canvas.
fn place(host: &mut Host) {
    let (Some(child), Some(rect)) = (host.child.as_mut(), host.window.canvas_rect()) else {
        return;
    };
    let _commits = sdl3::compositor::guard();
    child.subsurface.set_position(rect.x, rect.y);
    let size = (rect.width, rect.height);
    if child.size != size {
        child.size = size;
        sdl3::video::set_window_size(child.sdl, size.0, size.1);
    }
}

/// One turn of the host's own event loop, with the program's pump.
fn pump() {
    HOST.with(|host| {
        // Held already when the pump is reached from inside `adopt`.
        let Ok(mut host) = host.try_borrow_mut() else {
            return;
        };
        let Some(host) = host.as_mut() else {
            return;
        };
        host.window.pump();
        // SDL destroyed it, as a window being remade is: the subsurface
        // would be on a surface that no longer exists.
        if host
            .child
            .as_ref()
            .is_some_and(|child| !appkit::window::sdl_windows().contains(&child.sdl))
        {
            host.child = None;
        }
        if host.window.take_close_request() {
            match &host.child {
                Some(child) => {
                    sdl3::video::request_window_close(child.sdl);
                }
                // Nothing of the program's is in it to be asked.
                None => std::process::exit(0),
            }
        }
        place(host);
        stack(host);
    });
}
