//! `ROSEMARY_HOST=cordial-adw`: show the program's windows inside Cordial's
//! libadwaita windows instead of in toplevels of their own.
//!
//! One process, one Wayland connection: GTK opens it, SDL is handed the same
//! one, and the program's SDL surface is made a `wl_subsurface` of a GTK
//! toplevel and kept over its canvas. The titlebar and menus are GTK's, so
//! appkit draws none (`appkit::decor::embed`).
//!
//! Every titled window the program makes gets a host window of its own, as a
//! Mac program expects its windows to be separate ones. The first is made
//! before the program has one, because GTK has to be first on the display, and
//! carries the game's title; the others take their titles from the program. A
//! window the runtime remakes (a guest asking for OpenGL) is a new SDL window
//! for the same `NSWindow`, and takes the old one's place in its host window.
//! Closing the game's host window, or Ctrl+Q, ends the program from the host:
//! it is told it is terminating and is not asked, because asking is what
//! brings up Roblox's leave-confirmation popup (`cordialhost::quit`;
//! `ROSEMARY_HOST_QUIT=guest` asks it, as before). Closing another host window
//! asks its program window to close and nothing else; the process ends when
//! the last host window is closed. Dialogs, panels and
//! popups are ordinary SDL windows. See `cordialhost::Registry` for the rules.
//!
//! Full screen is the host window's: the program asking for it, or the
//! compositor or the user, goes through GTK, and the program is told as SDL
//! would tell it (`sdl3::video::set_hosted_fullscreen`).
//!
//! Web views are the exception: GTK is on this window's display from here on,
//! so the web view engine cannot open a private one, and shows each view as an
//! `AdwDialog` over the game's host window instead. See `webkit::host`.
//!
//! This is the only place that knows both sides, which is why it is here and
//! neither `appkit` nor `cordialhost` calls the other.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::sync::Mutex;
use std::thread::ThreadId;

use appkit::embed::CommandChord;
use cordialhost::{
    Close, HostId, HostWindow, Input, Layout, QuitMode, Rect, Regions, Registry, Sizing, Slot,
    Subsurface, layout, regions_due, window_title,
};

/// What selects this host. The one accepted value names Cordial's.
pub const ENV: &str = "ROSEMARY_HOST";

/// How big the game's canvas starts. The program's own first window size is
/// not known when the window has to exist, which is before video starts. The
/// windows after it are made at the size the program asks for.
const CANVAS_SIZE: (i32, i32) = (1280, 720);

struct Child {
    sdl: sdl3::Window,
    subsurface: Subsurface,
    /// A window-coloured surface under the game's, so the strip a resize
    /// drag leaves uncovered is not the desktop. `None` where the compositor
    /// lacks the protocols for it.
    backing: Option<cordialhost::Backing>,
    /// Where the SDL window was last put and how big it was last told to be,
    /// `None` until it has been: the canvas, and the overscan above it.
    placed: Option<Rect>,
    /// How far up behind the header bar the window was last put, in logical
    /// pixels; see `cordialhost::layout`.
    overscan: i32,
    /// Whether that overscan is behind the header bar, and so needs the window
    /// below the host's surface. Not the same as a nonzero overscan: full
    /// screen puts it above the output instead, with the window kept above.
    behind_header: bool,
    /// Whether SDL has taken the size.
    sizing: Sizing,
    /// What the opaque and input regions were last made for.
    regions: Option<Regions>,
    /// Whether the window has been told it has the keyboard. A window made
    /// by a remake starts without, and is told on the next turn.
    focused: bool,
    /// The `wl_surface` SDL had for the window when it was attached, as an
    /// address, or 0. SDL can give a window another surface (hide and show,
    /// a fullscreen change); the subsurface is on the old one until it is
    /// attached again.
    surface: usize,
    /// `ROSEMARY_HOLD_GEOMETRY`: when a move was first held back, and when the
    /// engine's buffer first had the size asked for.
    held_since: Option<std::time::Instant>,
    settled_since: Option<std::time::Instant>,
}

/// `ROSEMARY_HOLD_GEOMETRY=0` turns off: a change of overscan, which moves
/// the game's surface, waits until the engine has drawn at the new size for `HOLD_SETTLE`, or
/// `HOLD_LIMIT` passes, so the engine's first frames after a layout change
/// (drawn for the old one) are shown where they were drawn for.
#[static_init::dynamic]
static HOLD_GEOMETRY: bool =
    std::env::var("ROSEMARY_HOLD_GEOMETRY").as_deref() != Ok("0");
const HOLD_SETTLE: std::time::Duration = std::time::Duration::from_millis(150);
const HOLD_LIMIT: std::time::Duration = std::time::Duration::from_millis(300);

/// What a held move leaves the window painted as. The old place's need is kept,
/// but a move that is entering the overscan has just made the window
/// see-through as its prerequisite (`layout_for`), and clearing that here made
/// the next turn set it again: a loop of about 5 Hz that never reached the move.
fn hold_see_through(old_behind_header: bool, entering: bool) -> bool {
    old_behind_header || entering
}

#[cfg(test)]
mod hold_tests {
    use super::hold_see_through;

    #[test]
    fn hold_keeps_the_see_through_an_entering_move_needs() {
        assert!(hold_see_through(false, true));
    }

    #[test]
    fn hold_keeps_the_old_places_see_through_when_leaving() {
        assert!(hold_see_through(true, false));
        assert!(!hold_see_through(false, false));
    }
}

/// A host window and what is in it. The child is dropped before the window,
/// which its surface is a child of.
struct Host {
    child: Option<Child>,
    window: HostWindow,
}

thread_local! {
    /// GTK is not thread safe, and everything here runs on the video thread.
    /// Held across calls into GTK and SDL, so a pump reached from inside one
    /// finds it taken and does nothing.
    static HOSTS: RefCell<Vec<(HostId, Host)>> = const { RefCell::new(Vec::new()) };
    /// Which host window holds which window. Borrowed for a lookup and never
    /// across a call out, so that it can always be asked.
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::new());
    /// A web view dialog is up, so the canvas is below the window it is
    /// presented in. Kept apart from `HOSTS` so that it can be set while that
    /// is borrowed.
    static DIALOG_UP: Cell<bool> = const { Cell::new(false) };
    /// The connection the first host window opened, kept apart from `HOSTS`
    /// for the same reason: `open_host` can be asked while that is borrowed,
    /// and must still answer with this and never make a second window.
    static DISPLAY: Cell<*mut c_void> = const { Cell::new(std::ptr::null_mut()) };
}

/// The widget of the window dialogs go over and the thread it belongs to, for
/// the web view engine, which asks from wherever the guest makes its first web
/// view. Moves to another window when the game's is destroyed.
struct Hosted {
    widget: usize,
    thread: ThreadId,
}

static HOSTED: Mutex<Option<Hosted>> = Mutex::new(None);

/// `ROSEMARY_TRACE_HOST`: say every host window made, which program window it
/// took, and whether it was reused, created or taken over in a remake. A second
/// or inner window in a report is then named by the line that made it, instead
/// of being guessed at.
///
/// The same switch as `sdl3::trace_host`, so the control surface's `trace`
/// verb turns this on with the rest.
fn trace_on() -> bool {
    sdl3::trace_host()
}

macro_rules! trace {
    ($($arg:tt)*) => {
        if trace_on() {
            eprintln!("rosemary: host: {}", format_args!($($arg)*));
        }
    };
}

pub fn configure() {
    match std::env::var(ENV).as_deref() {
        Err(_) | Ok("") => {}
        Ok("cordial-adw") => enable(),
        Ok(other) => eprintln!("rosemary: host: {ENV}={other} is not recognised; ignored"),
    }
}

/// Whether `program` is a helper app nested inside another app bundle, as
/// `RobloxPlayer.app/Contents/MacOS/RobloxMenuBar.app/...` is. Such a helper
/// inherits `ROSEMARY_HOST` from the player that started it, and its own
/// titled window then got a host window of its own: the blank second Cordial
/// window beside the game. Only the program the user launched is hosted.
pub(crate) fn is_nested_app(program: &str) -> bool {
    program.matches(".app/").count() >= 2
}

fn enable() {
    if let Some(program) = std::env::args().skip_while(|arg| arg != "run").nth(1) {
        if is_nested_app(&program) {
            trace!("not hosting helper app {program}");
            return;
        }
    }
    if std::env::var_os(sdl3::desktop::ENV).is_some() {
        eprintln!(
            "rosemary: host: {ENV} has no effect on the virtual desktop ({}); ignored",
            sdl3::desktop::ENV
        );
        return;
    }
    HOSTING.store(true, std::sync::atomic::Ordering::Relaxed);
    appkit::decor::embed();
    keep_mangohud_below_header();
    sdl3::video::set_external_wayland_display(open_host);
    appkit::embed::install(appkit::embed::Embedder {
        adopt,
        replace,
        hosts,
        retitle,
        fullscreen,
        command_key,
    });
    appkit::event::add_pump_hook(pump);
    appkit::event::add_modal_presentation_hook(follow_canvas);
    crate::host_pointer::install();
    webkit::host::install(webkit::host::Host {
        parent: web_view_parent,
        dialogs_open,
    });
}

/// The game's surface reaches up behind the header bar (`layout_for`), so a
/// Vulkan overlay drawn at the swapchain's top-left corner has its first rows
/// under the header and is cut off there. MangoHud takes its position from the
/// swapchain and cannot know about the host's chrome, so it is told to start
/// that many pixels down. Left alone when `offset_y` is already set, so a
/// config of the user's own wins, and when the overscan is off, since then the
/// swapchain starts at the header's lower edge. The value is the theme's
/// titlebar height, which is what the guest's hidden row measures (see
/// `appkit::decor::overscan_for`); it is read before the Vulkan instance
/// exists, which is when the layer reads `MANGOHUD_CONFIG`.
fn keep_mangohud_below_header() {
    if std::env::var_os("MANGOHUD").is_none() || !overscan_enabled() {
        return;
    }
    let config = std::env::var("MANGOHUD_CONFIG").unwrap_or_default();
    let offset = appkit::decor::hosted_overscan_height().round() as i32;
    let Some(joined) = mangohud_config_below(&config, offset) else {
        return;
    };
    trace!("mangohud: MANGOHUD_CONFIG={joined}");
    // SAFETY: `enable` runs from the start of `main`, before the engine's
    // threads exist, like the other environment writes made there.
    unsafe { std::env::set_var("MANGOHUD_CONFIG", joined) };
}

/// `config` with `offset_y=offset` added, or `None` when it already has one.
fn mangohud_config_below(config: &str, offset: i32) -> Option<String> {
    if config
        .split([',', ':'])
        .any(|option| option.trim_start().starts_with("offset_y"))
    {
        return None;
    }
    Some(match config.is_empty() {
        true => format!("offset_y={offset}"),
        false => format!("{config},offset_y={offset}"),
    })
}

#[cfg(test)]
mod mangohud_tests {
    use super::mangohud_config_below;

    #[test]
    fn adds_the_offset_to_an_existing_config() {
        assert_eq!(
            mangohud_config_below("fps,cpu_stats", 30).as_deref(),
            Some("fps,cpu_stats,offset_y=30")
        );
    }

    #[test]
    fn adds_the_offset_to_an_empty_config() {
        assert_eq!(
            mangohud_config_below("", 30).as_deref(),
            Some("offset_y=30")
        );
    }

    #[test]
    fn leaves_a_config_that_sets_its_own_offset() {
        assert_eq!(mangohud_config_below("fps,offset_y=5", 30), None);
    }
}

/// Whether this process hosts its windows, for the control surface.
static HOSTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn hosting() -> bool {
    HOSTING.load(std::sync::atomic::Ordering::Relaxed)
}

/// What the development control surface reports of the game's host window.
pub(crate) struct Facts {
    /// The game's SDL window, by address, or 0 while it has none.
    pub sdl: usize,
    pub overscan: i32,
    pub header: bool,
    pub fullscreen: bool,
    pub active: bool,
    pub canvas: Option<Rect>,
    pub hosts: usize,
}

/// The game's host window as it stands, for `devctl`. On the video thread;
/// `None` when not hosting, or when the hosts are borrowed further up.
pub(crate) fn facts() -> Option<Facts> {
    if !hosting() {
        return None;
    }
    let preferred = REGISTRY.with(|registry| registry.borrow().preferred());
    with_hosts(|hosts| {
        let host = hosts
            .iter()
            .find(|(id, _)| Some(*id) == preferred)
            .map(|(_, host)| host)?;
        let child = host.child.as_ref();
        Some(Facts {
            sdl: child.map_or(0, |child| child.sdl as usize),
            overscan: child.map_or(0, |child| child.overscan),
            header: host.window.header_revealed(),
            fullscreen: host.window.is_fullscreen(),
            active: host.window.is_active(),
            canvas: host.window.canvas_rect(),
            hosts: hosts.len(),
        })
    })
    .flatten()
}

/// Full screen for the game's host window, as its own button would, or the
/// other way from now. The program hears of it when GTK says so, as it does
/// of any other change. The answer is what was asked for.
pub(crate) fn set_game_fullscreen(on: Option<bool>) -> Result<bool, String> {
    let preferred = REGISTRY.with(|registry| registry.borrow().preferred());
    with_hosts(|hosts| {
        let host = hosts
            .iter()
            .find(|(id, _)| Some(*id) == preferred)
            .map(|(_, host)| host)
            .ok_or("there is no host window")?;
        let on = on.unwrap_or(!host.window.is_fullscreen());
        host.window.set_fullscreen(on);
        Ok(on)
    })
    .unwrap_or(Err("the host windows are in use; try again".into()))
}

/// End the program from the host, as Ctrl+Q does. Outside every borrow.
pub(crate) fn quit_from_control() -> ! {
    quit("devctl quit")
}

fn web_view_parent() -> webkit::host::Parent {
    use webkit::host::Parent;
    match HOSTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        None => Parent::None,
        Some(hosted) if hosted.thread == std::thread::current().id() => {
            Parent::Window(hosted.widget as *mut c_void)
        }
        Some(_) => Parent::OtherThread,
    }
}

/// Point dialogs at the window the registry prefers.
fn publish_parent(hosts: &[(HostId, Host)]) {
    let preferred = REGISTRY.with(|registry| registry.borrow().preferred());
    let widget = hosts
        .iter()
        .find(|(id, _)| Some(*id) == preferred)
        .map(|(_, host)| host.window.widget() as usize);
    *HOSTED.lock().unwrap_or_else(|e| e.into_inner()) = widget.map(|widget| Hosted {
        widget,
        thread: std::thread::current().id(),
    });
}

/// A web view dialog is drawn into its window's own surface, which the
/// program's canvas is a subsurface above: lower the canvases while one is up.
fn dialogs_open(open: bool) {
    trace!("dialogs_open({open}): was {}", DIALOG_UP.get());
    DIALOG_UP.set(open);
    // Applied now if the hosts are free, and by the next pump if not.
    HOSTS.with(|hosts| {
        if let Ok(mut hosts) = hosts.try_borrow_mut() {
            hosts.iter_mut().for_each(|(_, host)| {
                if stack(host) {
                    commit_parent(host);
                }
            });
        }
    });
}

/// Commit the host's surface now, so that pending subsurface state latches
/// whether or not GTK has anything to repaint. See `Subsurface::commit_parent`.
fn commit_parent(host: &Host) {
    let (Some(child), Some(parent)) = (host.child.as_ref(), host.window.wl_surface()) else {
        return;
    };
    let _commits = sdl3::compositor::guard();
    // SAFETY: the host window's own surface, which the child is a subsurface of.
    unsafe { child.subsurface.commit_parent(parent) };
}

/// Put the canvas above the window, or below it for a dialog or while it
/// reaches up behind the header bar. Not for a full-screen overscan, which is
/// above the output: below the window there, the opaque window would cover
/// the game. True when that was a change.
fn stack(host: &mut Host) -> bool {
    let (Some(child), Some(parent)) = (host.child.as_mut(), host.window.wl_surface()) else {
        return false;
    };
    let below = DIALOG_UP.get() || child.behind_header;
    let _commits = sdl3::compositor::guard();
    // SAFETY: the host window's own surface, which the child was made a
    // subsurface of and which outlives it.
    let changed = unsafe { child.subsurface.place(parent, !below) };
    if changed {
        if let Some(backing) = child.backing.as_ref() {
            // SAFETY: the game's own surface, which the backing was made below.
            unsafe { backing.restack(child.surface as *mut std::ffi::c_void) };
        }
        trace!(
            "stack: canvas {} the host window (dialog_up={} overscan={})",
            if below { "below" } else { "above" },
            DIALOG_UP.get(),
            child.overscan
        );
        host.window.queue_commit();
    }
    changed
}

/// Open the first host window and give SDL its connection. Runs inside the
/// first start of video, which is the latest GTK can be first on its display.
///
/// Asked every time video starts, and video can start more than once: a dialog
/// the program shows before it has a window brings it up and takes it down
/// again. A host window made each time left a second, empty one beside the
/// game's, so a connection already open is answered with and nothing is made.
fn open_host() -> *mut c_void {
    let known = DISPLAY.get();
    if !known.is_null() {
        trace!("open_host: answered with the existing connection {known:p}");
        return known;
    }
    // Asked from inside a call that holds the hosts, with no host window yet:
    // making one now could not be recorded, and an unrecorded one is the
    // second window. Decline, so SDL is asked again at its next video start.
    if HOSTS.with(|hosts| hosts.try_borrow_mut().is_err()) {
        eprintln!("rosemary: host: asked for a host window while the hosts were in use; deferred");
        return std::ptr::null_mut();
    }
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
    let id = REGISTRY.with(|registry| registry.borrow_mut().add_host(true));
    trace!(
        "host window created: {id:?} \"{}\" wl_surface {:?} (the game's, waiting)",
        window_title(),
        window.wl_surface()
    );
    let kept = with_hosts(|hosts| {
        hosts.push((
            id,
            Host {
                child: None,
                window,
            },
        ));
        publish_parent(hosts);
    });
    if kept.is_none() {
        // Borrowed during the window's own GTK iterations: the window is
        // dropped here rather than left unrecorded.
        REGISTRY.with(|registry| registry.borrow_mut().remove(id));
        eprintln!("rosemary: host: the hosts were taken while the window was made; dropped");
        return std::ptr::null_mut();
    }
    DISPLAY.set(display);
    display
}

/// Run `f` on the hosts, or `None` when they are in use further up the stack.
fn with_hosts<R>(f: impl FnOnce(&mut Vec<(HostId, Host)>) -> R) -> Option<R> {
    HOSTS.with(|hosts| hosts.try_borrow_mut().ok().map(|mut hosts| f(&mut hosts)))
}

fn host_mut(hosts: &mut [(HostId, Host)], id: HostId) -> Option<&mut Host> {
    hosts
        .iter_mut()
        .find(|(host, _)| *host == id)
        .map(|(_, host)| host)
}

/// Take a window the program has made, into a host window of its own or the
/// waiting one.
fn adopt(sdl: sdl3::Window, title: &CStr, size: (i32, i32)) -> bool {
    let title = title.to_string_lossy();
    with_hosts(|hosts| {
        let slot = REGISTRY.with(|registry| registry.borrow().plan_adopt());
        trace!(
            "adopt {sdl:p} \"{title}\" {}x{}: {}",
            size.0,
            size.1,
            match slot {
                Slot::Reuse(id) => format!("reuse waiting host {id:?}"),
                Slot::Take(id, old) => format!("take over host {id:?} from {:#x}", old),
                Slot::Create => "create a new host window".to_string(),
            }
        );
        let (id, created) = match slot {
            Slot::Reuse(id) => (id, false),
            // The game's window was made again before the old one went. Same
            // host, new subsurface: `attach` below drops the old child, which
            // destroys its subsurface before the program destroys the surface.
            Slot::Take(id, old) => {
                trace!("destroy/recreate: {old:#x} -> {sdl:p}, kept in host {id:?}");
                (id, false)
            }
            Slot::Create => {
                // The size the program asked for, which is all of it known.
                let window = match HostWindow::with_title(size.0.max(1), size.1.max(1), &title) {
                    Ok(window) => window,
                    Err(why) => {
                        eprintln!("rosemary: host: no window for \"{title}\" ({why})");
                        return false;
                    }
                };
                let id = REGISTRY.with(|registry| registry.borrow_mut().add_host(false));
                trace!(
                    "host window created: {id:?} \"{title}\" wl_surface {:?}",
                    window.wl_surface()
                );
                hosts.push((
                    id,
                    Host {
                        child: None,
                        window,
                    },
                ));
                (id, true)
            }
        };
        let Some(host) = host_mut(hosts, id) else {
            return false;
        };
        let attached = attach(host, sdl);
        if attached {
            REGISTRY.with(|registry| registry.borrow_mut().bind(id, sdl as usize));
            // A waiting window that is not the game's has the title of the
            // window it held before.
            let follows = REGISTRY.with(|registry| registry.borrow().follows_program_title(id));
            if follows && !created {
                host.window.set_title(&title);
            }
        } else if created {
            REGISTRY.with(|registry| registry.borrow_mut().remove(id));
            hosts.retain(|(host, _)| *host != id);
        }
        publish_parent(hosts);
        attached
    })
    .unwrap_or(false)
}

/// `new` takes `old`'s place in its host window, which does not close.
fn replace(old: sdl3::Window, new: sdl3::Window) -> bool {
    trace!("remake: {old:p} -> {new:p}");
    let Some(id) = REGISTRY.with(|registry| registry.borrow().host_of(old as usize)) else {
        return false;
    };
    with_hosts(|hosts| {
        let Some(host) = host_mut(hosts, id) else {
            return false;
        };
        // Dropping the old child destroys its subsurface, before the caller
        // destroys the surface it was made from.
        if !attach(host, new) {
            return false;
        }
        REGISTRY.with(|registry| registry.borrow_mut().replace(old as usize, new as usize));
        true
    })
    .unwrap_or(false)
}

fn hosts(window: sdl3::Window) -> bool {
    REGISTRY.with(|registry| registry.borrow().host_of(window as usize).is_some())
}

/// The program titled a window. The game's keeps the launcher's title: the
/// program's is its name, and the window says which build it is.
fn retitle(window: sdl3::Window, title: &str) {
    let Some(id) = REGISTRY.with(|registry| registry.borrow().host_of(window as usize)) else {
        return;
    };
    if !REGISTRY.with(|registry| registry.borrow().follows_program_title(id)) {
        return;
    }
    with_hosts(|hosts| {
        if let Some(host) = host_mut(hosts, id) {
            host.window.set_title(title);
        }
    });
}

/// The program asked for full screen. The window is it when GTK says so, which
/// the pump hears, and the program is told then.
fn fullscreen(window: sdl3::Window, on: bool) -> Option<bool> {
    let id = REGISTRY.with(|registry| registry.borrow().host_of(window as usize))?;
    Some(
        with_hosts(|hosts| match host_mut(hosts, id) {
            Some(host) => {
                host.window.set_fullscreen(on);
                true
            }
            None => false,
        })
        .unwrap_or(false),
    )
}

/// Make the program's role-less window a subsurface of the host's, and the
/// host's child. Whatever it held before is let go.
fn attach(host: &mut Host, sdl: sdl3::Window) -> bool {
    let Some((display, child)) = sdl3::video::wayland_surface(sdl) else {
        eprintln!("rosemary: host: SDL gave the window no Wayland surface");
        return false;
    };
    let (Some(host_display), Some(parent)) = (host.window.wl_display(), host.window.wl_surface())
    else {
        return false;
    };
    if display != host_display {
        eprintln!("rosemary: host: SDL is not on the host window's Wayland connection");
        return false;
    }
    // Where the canvas is now, so the child never sits at (0, 0) over the
    // header bar while it waits for the first `place`.
    let at = host
        .window
        .canvas_rect()
        .map_or((0, 0), |rect| (rect.x, rect.y));
    let _commits = sdl3::compositor::guard();
    // SAFETY: three live objects on one connection; the child has no role,
    // as it was made for this, and the host window outlives it.
    let subsurface = match unsafe { Subsurface::new(display, parent, child, at) } {
        Ok(subsurface) => subsurface,
        Err(why) => {
            eprintln!("rosemary: host: no subsurface ({why})");
            return false;
        }
    };
    trace!(
        "attach: sdl {sdl:p} wl_surface {child:p} -> host wl_surface {parent:p}; \
         dropping the old child {:?}",
        host.child.as_ref().map(|old| old.sdl)
    );
    // SAFETY: the same three live surfaces; the backing is dropped with the
    // child, before any of them.
    let backing = host.window.window_background().and_then(|colour| {
        let at = host.window.canvas_rect()?;
        match unsafe { cordialhost::Backing::new(display, parent, child, at, colour) } {
            Ok(backing) => Some(backing),
            Err(why) => {
                eprintln!("rosemary: host: no backing under the game ({why})");
                None
            }
        }
    });
    host.child = Some(Child {
        sdl,
        subsurface,
        backing,
        placed: None,
        held_since: None,
        settled_since: None,
        overscan: 0,
        behind_header: false,
        sizing: Sizing::default(),
        regions: None,
        focused: false,
        surface: child as usize,
    });
    // A window made while the host is full screen is full screen.
    if host.window.is_fullscreen() {
        sdl3::video::set_hosted_fullscreen(sdl, true);
    }
    // A new subsurface starts above its parent, whatever a dialog or an
    // overscan says it should be.
    let placed = place(host);
    let stacked = stack(host);
    if placed || stacked {
        commit_parent(host);
    }
    true
}

/// Attach the game's window again when SDL has given it another `wl_surface`.
///
/// The subsurface is made on the surface the window had when it was attached.
/// SDL destroys and makes the surface of a window it hides and shows or
/// takes in or out of full screen, and a subsurface on the dead one shows
/// nothing and receives no pointer focus: the window still draws to SDL and
/// takes the keys the host forwards, and the mouse goes dead. INFERRED as the
/// cause of mouse input dying after a teleport, which is unmeasured; the
/// trace says whether the surface ever changes. True when it was attached
/// again, which the caller then commits.
fn follow_surface(host: &mut Host) -> bool {
    let Some(child) = host.child.as_mut() else {
        return false;
    };
    let now = sdl3::video::wayland_surface(child.sdl).map_or(0, |(_, surface)| surface as usize);
    if now == child.surface {
        return false;
    }
    trace!(
        "surface changed: sdl {:p} window_id={} wl_surface {:#x} -> {now:#x}",
        child.sdl,
        sdl3::video::window_id(child.sdl),
        child.surface
    );
    if now == 0 {
        // Nothing to attach until SDL makes one; noticed again then.
        child.surface = 0;
        return false;
    }
    child.surface = now;
    let sdl = child.sdl;
    attach(host, sdl)
}

/// `ROSEMARY_HOST_OVERSCAN=0`: never reach up behind the header bar, and show
/// the guest's own titlebar row in the canvas as before.
fn overscan_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("ROSEMARY_HOST_OVERSCAN").as_deref() != Ok("0"))
}

/// Where the window goes this turn over `canvas`, see-through included.
///
/// The guest asks for an overscan by being full-size-content with a
/// transparent titlebar (`appkit::decor::hosted_overscan`). Going below the
/// host's surface needs the window to be painted see-through first, or the
/// canvas shows the theme's background for the frames between the two; so
/// the window is made see-through on one turn and the overscan applied on
/// the next. INFERRED: GTK has painted by then, as its frame clock runs in
/// the pump in between. Going back is at once: the game above the window
/// covers whatever the window paints.
fn layout_for(host: &Host, child: &Child, canvas: Rect) -> Layout {
    let requested = match overscan_enabled() {
        true => appkit::decor::hosted_overscan(child.sdl as usize).round() as i32,
        false => 0,
    };
    let revealed = host.window.header_revealed();
    let fullscreen = host.window.is_fullscreen();
    let wanted = layout(canvas, requested, revealed, fullscreen, DIALOG_UP.get());
    let held = wanted.see_through && host.window.set_see_through(true);
    let chosen = match held {
        true => layout(canvas, 0, revealed, fullscreen, DIALOG_UP.get()),
        false => wanted,
    };
    // A held turn must not clear the class it just set, or the next turn finds
    // it off, sets it again and holds again for ever, so the overscan is never
    // applied.
    if !chosen.see_through && !held {
        host.window.set_see_through(false);
    }
    host.window.set_square_top(chosen.square_top);
    if chosen.overscan != child.overscan || held {
        trace!(
            "overscan: {} -> {} (guest asks {requested}, header revealed={revealed}, \
             fullscreen={fullscreen}, dialog_up={}, enabled={}){}; surface {:?} \
             canvas {canvas:?}",
            child.overscan,
            chosen.overscan,
            DIALOG_UP.get(),
            overscan_enabled(),
            if held {
                ", held a turn for the see-through repaint"
            } else {
                ""
            },
            chosen.surface
        );
    }
    chosen
}

/// Keep the window over the canvas.
///
/// The position is the canvas's in the host's surface coordinates, shadow
/// and all, and is worked out afresh each turn. It also changes with the
/// window not resizing at all: a window going from tiled to floating gains a
/// shadow, which moves the surface's origin and so the canvas inside it. The
/// request only takes effect when the host's surface next commits, and GTK
/// committed the new layout before this heard of it, so a change commits it
/// here: asking GTK to repaint is not the same as GTK committing.
///
/// With an overscan the window is that much taller than the canvas and that
/// much higher, behind the header bar (`cordialhost::layout`); the size, the
/// position and the stacking `stack` derives from it all change in one turn and
/// one parent commit. The pointer needs nothing: the subsurface's own
/// coordinates already count the hidden row, as the guest's do.
///
/// The first placement always sends the position, whatever the bookkeeping
/// says: a position that was set and never committed does not display, and a
/// canvas that happens to start where the subsurface already believes it is
/// would otherwise never be sent at all (Cordial's `EVER_PLACED`). True when
/// the host's surface needs a commit.
fn place(host: &mut Host) -> bool {
    let Some(child) = host.child.as_ref() else {
        // Nothing below the window to show through it any more.
        host.window.set_see_through(false);
        host.window.set_square_top(false);
        return false;
    };
    let Some(canvas) = host.window.canvas_rect() else {
        return false;
    };
    let chosen = layout_for(host, child, canvas);
    let Some(child) = host.child.as_mut() else {
        return false;
    };
    let rect = chosen.surface;
    let first = child.placed.is_none();
    let mut change = rect.change_from(child.placed);
    let mut hold = false;
    if *HOLD_GEOMETRY && change.moved && !first && chosen.overscan != child.overscan {
        let now = std::time::Instant::now();
        let held = *child.held_since.get_or_insert(now);
        let engine = sdl3::video::window_size_in_pixels(child.sdl);
        if engine == Some((rect.width, rect.height)) {
            child.settled_since.get_or_insert(now);
        } else {
            child.settled_since = None;
        }
        hold = now.duration_since(held) < HOLD_LIMIT
            && child
                .settled_since
                .is_none_or(|since| now.duration_since(since) < HOLD_SETTLE);
        if hold {
            trace!("place: holding move to {},{} (engine {engine:?})", rect.x, rect.y);
            change.moved = false;
            // The window keeps painting for the old place too: a surface
            // still below it needs it see-through, and corners it showed
            // through are still square.
            host.window.set_see_through(hold_see_through(child.behind_header, chosen.see_through));
            host.window.set_square_top(
                child.behind_header
                    && child
                        .placed
                        .is_some_and(|old| old.y < cordialhost::WINDOW_CORNER_RADIUS),
            );
        }
    }
    if !hold {
        child.held_since = None;
        child.settled_since = None;
    }
    let _commits = sdl3::compositor::guard();
    let mut commit = false;
    if change.moved || first {
        trace!("place: position {},{} (first={first})", rect.x, rect.y);
        child.subsurface.set_position(rect.x, rect.y);
        host.window.queue_commit();
        commit = true;
    }
    if let (Some(backing), Some(colour)) = (child.backing.as_mut(), host.window.window_background())
        && backing.update(canvas, colour)
    {
        host.window.queue_commit();
        commit = true;
    }
    // A held move keeps the stacking that went with the old place too: a
    // surface still up behind the header bar must stay below it, or the game
    // is drawn over the header for the frames of the hold.
    if !hold {
        child.placed = Some(rect);
        child.overscan = chosen.overscan;
        child.behind_header = chosen.see_through;
    }
    // The regions follow the canvas and whether a dialog is up, which does
    // not move the canvas, and are written again behind GTK while the canvas
    // is below the window (`cordialhost::regions_due`). The input region goes
    // on the wire as well as to GDK, and is committed with the stacking
    // `stack` sets this same turn. The canvas and not the taller surface: the
    // hidden row is behind the header bar, whose input is the host's.
    // A toplevel pointer lock (KWin, Hyprland) activates only inside the
    // surface's input region, so it keeps the canvas in it as Cordial's
    // Android window does; the game's subsurface still takes its own clicks.
    let claims = cordialhost::pointer::claims_whole_window(DIALOG_UP.get());
    let regions = Regions {
        canvas,
        dialog_up: claims,
        below: DIALOG_UP.get() || child.behind_header,
        frame: host.window.frame_counter(),
        sizes: host.window.region_sizes(),
    };
    if regions_due(child.regions, regions) {
        let what = |r: Regions| (r.canvas, r.dialog_up, r.below);
        if child.regions.map(what) != Some(what(regions)) {
            trace!(
                "regions refresh: canvas {canvas:?} dialog_up={} below={} (was {:?})",
                regions.dialog_up, regions.below, child.regions
            );
        }
        child.regions = Some(regions);
        let rects = host.window.refresh_regions(canvas, regions.dialog_up);
        if let (Some(rects), Some(parent)) = (rects, host.window.wl_surface()) {
            // SAFETY: the host window's own surface, which the child is a
            // subsurface of.
            unsafe { child.subsurface.set_parent_input_region(parent, &rects) };
        }
        commit = true;
    }
    // Not only on a change: SDL is asked again until it reports the size.
    let size = (rect.width, rect.height);
    if child
        .sizing
        .wants_request(size, sdl3::video::window_size(child.sdl))
    {
        sdl3::video::set_window_size(child.sdl, size.0, size.1);
    }
    // What a resize drag shows as a stale edge: the engine's buffer, as SDL
    // last reported it, against the canvas this turn asked for.
    if trace_on()
        && let Some(engine) = sdl3::video::window_size_in_pixels(child.sdl)
        && engine != size
    {
        trace!(
            "lag: canvas {}x{} engine buffer {}x{}",
            size.0, size.1, engine.0, engine.1
        );
    }
    commit
}

use cordialhost::{THROTTLED_PRESENT_INTERVAL_MS, Throttle};

/// The slowdown policy itself is Cordial's, shared with its Android runtime.
const BACKGROUND_PRESENT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(THROTTLED_PRESENT_INTERVAL_MS);

fn apply_background_throttle(host: &Host, active: bool) {
    static POLICY: std::sync::OnceLock<Throttle> = std::sync::OnceLock::new();
    let policy = *POLICY.get_or_init(|| Throttle::parse(std::env::var("CORDIAL_THROTTLE").ok().as_deref()));
    let slow = policy.applies(active, host.window.is_hidden());
    metal::background::set_background_interval(slow.then_some(BACKGROUND_PRESENT_INTERVAL));
}

/// Give the game's window the keyboard the host has, and what is typed at it.
///
/// The compositor sends the keyboard to the host's toplevel, never to the
/// game's subsurface, so SDL's own keyboard hears nothing; the events are
/// queued into SDL as its keyboard would have, and appkit reads them from
/// there like any other. Not when SDL does hold the keyboard on the window
/// (a compositor that focuses subsurfaces), which would type everything twice.
fn forward_keyboard(host: &mut Host) {
    let active = host.window.is_active();
    apply_background_throttle(host, active);
    let input = host.window.take_input();
    if trace_on() {
        summarise(host, active, input.len());
    }
    let Some(child) = host.child.as_mut() else {
        if !input.is_empty() {
            trace!(
                "keyboard: {} item(s) dropped: the host window has no game window",
                input.len()
            );
        }
        return;
    };
    let sdl = child.sdl;
    if child.focused != active {
        child.focused = active;
        trace!(
            "keyboard: tell window id {} focus gained={active}",
            sdl3::video::window_id(sdl)
        );
        sdl3::video::push_focus(sdl, active);
    }
    if sdl3::video::has_real_keyboard_focus(sdl) {
        if !input.is_empty() {
            trace!(
                "keyboard: {} item(s) dropped: SDL holds the keyboard on the window itself",
                input.len()
            );
        }
        return;
    }
    for input in input {
        let queued = match &input {
            Input::Key {
                scancode,
                key,
                modifiers,
                down,
                repeat,
            } => sdl3::video::push_key(sdl, *scancode, *key, *modifiers, *down, *repeat),
            Input::Text(text) => sdl3::video::push_text(sdl, text),
            Input::Preedit { text, cursor } => sdl3::video::push_text_editing(sdl, text, *cursor),
        };
        trace!("keyboard: forwarded {input:?} -> queued={queued}");
    }
}

/// `ROSEMARY_TRACE_HOST`: once a second, the state every decision on a key's
/// way into the game turns on, whether or not anything was typed. A key that
/// types nothing is one of: GTK never heard it (not active, no callback), the
/// host dropped it (no game window, SDL's own keyboard), SDL refused it, or
/// the program ignored it; the line says which half it died in.
fn summarise(host: &Host, active: bool, taken: usize) {
    use std::cell::Cell;
    use std::time::{Duration, Instant};
    thread_local! {
        static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let due = LAST.with(|last| {
        let due = last
            .get()
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
        if due {
            last.set(Some(Instant::now()));
        }
        due
    });
    if !due && taken == 0 {
        return;
    }
    let stats = host.window.key_stats();
    match host.child.as_ref() {
        Some(child) => {
            let real = sdl3::video::keyboard_focus();
            trace!(
                "keyboard state: gtk_active={active} told_sdl_focused={} sdl_window_id={} \
                 text_input_active={} has_real_keyboard_focus={} sdl_keyboard_focus_id={} \
                 input_focus_flag={} gtk_focus_widget={} gtk_key_callbacks={} commits={} \
                 preedits={} taken_this_turn={taken}",
                child.focused,
                sdl3::video::window_id(child.sdl),
                sdl3::video::text_input_active(child.sdl),
                sdl3::video::has_real_keyboard_focus(child.sdl),
                match real.is_null() {
                    true => 0,
                    false => sdl3::video::window_id(real),
                },
                sdl3::video::window_flags(child.sdl) & sdl3::video::flags::INPUT_FOCUS != 0,
                stats.has_focus_widget,
                stats.key_events,
                stats.commits,
                stats.preedits,
            );
        }
        None => trace!(
            "keyboard state: gtk_active={active} no game window; gtk_key_callbacks={} taken_this_turn={taken}",
            stats.key_events
        ),
    }
}

/// Command chords the program's side kept from it, for the next pump: which
/// window they were typed at, by address, and which chord. A lock rather than
/// a thread-local because appkit offers them from its event dispatch, which is
/// not promised to be on the thread that pumps.
static COMMAND_CHORDS: Mutex<Vec<(usize, CommandChord)>> = Mutex::new(Vec::new());

/// `Embedder::command_key`: under `QuitMode::Host`, Cmd+Q and Cmd+W at a
/// hosted window are the host's, and are acted on at the next pump.
fn command_key(window: sdl3::Window, chord: CommandChord, down: bool) -> bool {
    if QuitMode::current() == QuitMode::Guest {
        return false;
    }
    if down {
        COMMAND_CHORDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((window as usize, chord));
    }
    true
}

/// How long the program has to finish terminating once the host has told it
/// to, before the process ends without it. Its `-applicationWillTerminate:`
/// is Roblox's code: a quit the user asked for must not wait on it for ever.
const QUIT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// End the program from the host. Outside every borrow of `HOSTS`, because the
/// program's own `-applicationWillTerminate:` may close windows and reach the
/// embedder's callbacks.
fn quit(source: &str) -> ! {
    trace!("quit: {source}");
    let _ = std::thread::Builder::new()
        .name("host-quit-grace".into())
        .spawn(|| {
            std::thread::sleep(QUIT_GRACE);
            eprintln!(
                "rosemary: host: quit: the program had not finished terminating after {}s; \
                 exiting without it",
                QUIT_GRACE.as_secs()
            );
            // SAFETY: ends the process; nothing after it runs.
            unsafe { libc::_exit(0) }
        });
    // Unmapped before the program's own shutdown, which can take a second.
    HOSTS.with(|hosts| {
        if let Ok(hosts) = hosts.try_borrow() {
            for (_, host) in hosts.iter() {
                host.window.hide();
            }
        }
    });
    trace!("quit: giving the pointer back");
    crate::host_pointer::exit();
    appkit::application::terminate_from_host()
}

/// What a close of host window `id`, from `source`, leaves the pump to do.
enum Closed {
    /// Carry on with the window.
    Keep,
    /// The window is gone; skip the rest of its turn.
    Gone,
    /// End the program, once out of the borrow.
    Quit(&'static str),
}

fn close_host(hosts: &mut Vec<(HostId, Host)>, id: HostId, source: &'static str) -> Closed {
    let close = REGISTRY.with(|registry| registry.borrow().close(id, QuitMode::current()));
    trace!("close of host window {id:?} from {source}: {close:?}");
    match close {
        Some(Close::Ask(sdl)) => {
            sdl3::video::request_window_close(sdl as sdl3::Window);
            Closed::Keep
        }
        // Nothing of the program's is in it to be asked.
        Some(Close::Destroy) => {
            REGISTRY.with(|registry| registry.borrow_mut().remove(id));
            hosts.retain(|(host, _)| *host != id);
            Closed::Gone
        }
        Some(Close::Quit) => Closed::Quit(source),
        Some(Close::Exit) | None => {
            crate::host_pointer::exit();
            std::process::exit(0)
        }
    }
}

/// One turn of the host's own event loop, with the program's pump.
fn pump() {
    if let Some(source) = pump_hosts() {
        quit(source);
    }
}

/// Keep the canvas over its window while the game waits inside a call and so
/// cannot reach `pump`: the wait for a drawable is where a game spends a frame
/// that the swapchain has to be rebuilt in, and a drag only moved the canvas
/// when the wait ended. Geometry only; input, closing and the pointer wait for
/// the turn proper.
fn follow_canvas() {
    HOSTS.with(|hosts| {
        let Ok(mut hosts) = hosts.try_borrow_mut() else {
            return;
        };
        let Some((_, first)) = hosts.first() else {
            return;
        };
        first.window.pump();
        for (_, host) in hosts.iter_mut() {
            let placed = place(host);
            let stacked = stack(host);
            if placed || stacked {
                commit_parent(host);
            }
        }
    });
}

/// The turn itself; what to quit for, if the user quit.
fn pump_hosts() -> Option<&'static str> {
    HOSTS.with(|hosts| {
        // Held already when the pump is reached from inside `adopt`.
        let Ok(mut hosts) = hosts.try_borrow_mut() else {
            return None;
        };
        // GTK's main context is the process's, whichever window the events
        // are for.
        let Some((_, first)) = hosts.first() else {
            return None;
        };
        first.window.pump();

        if HostWindow::take_quit_request() {
            return Some("ctrl+q");
        }
        if HostWindow::take_fullscreen_toggle() {
            first.window.set_fullscreen(!first.window.is_fullscreen());
        }
        let chords = std::mem::take(&mut *COMMAND_CHORDS.lock().unwrap_or_else(|e| e.into_inner()));
        for (window, chord) in chords {
            match chord {
                CommandChord::Quit => return Some("cmd+q key swallowed"),
                CommandChord::Close => {
                    let id = REGISTRY.with(|registry| registry.borrow().host_of(window));
                    if let Some(id) = id
                        && let Closed::Quit(source) =
                            close_host(&mut hosts, id, "cmd+w key swallowed")
                    {
                        return Some(source);
                    }
                }
            }
        }

        // SDL destroyed a window, as one being closed is: its subsurface would
        // be on a surface that no longer exists. A window that was remade was
        // given to the host first and is not one of these.
        let live: Vec<usize> = appkit::window::sdl_windows()
            .into_iter()
            .map(|window| window as usize)
            .collect();
        let reaped = REGISTRY.with(|registry| registry.borrow_mut().reap(&live));
        for id in &reaped.emptied {
            if let Some(host) = host_mut(&mut hosts, *id) {
                host.child = None;
            }
        }
        hosts.retain(|(id, _)| !reaped.destroy.contains(id));

        let ids: Vec<HostId> = hosts.iter().map(|(id, _)| *id).collect();
        for id in ids {
            let Some(host) = host_mut(&mut hosts, id) else {
                continue;
            };
            if let Some(on) = host.window.take_fullscreen_change()
                && let Some(child) = &host.child
            {
                sdl3::video::set_hosted_fullscreen(child.sdl, on);
            }
            let reattached = follow_surface(host);
            forward_keyboard(host);
            if reattached {
                commit_parent(host);
            }
            if host.window.take_close_request() {
                match close_host(&mut hosts, id, "header close") {
                    Closed::Keep => {}
                    Closed::Gone => continue,
                    Closed::Quit(source) => return Some(source),
                }
            }
            if let Some(host) = host_mut(&mut hosts, id) {
                let placed = place(host);
                let stacked = stack(host);
                if placed || stacked {
                    commit_parent(host);
                }
            }
        }
        publish_parent(&hosts);
        let targets = hosts
            .iter()
            .filter_map(|(_, host)| {
                let child = host.child.as_ref().filter(|child| child.surface != 0)?;
                Some(crate::host_pointer::Target::new(
                    child.sdl,
                    host.window.wl_surface()?,
                    child.surface,
                    child.placed.map_or((0, 0), |rect| (rect.x, rect.y)),
                ))
            })
            .collect();
        let display = hosts.first().and_then(|(_, host)| host.window.wl_display());
        crate::host_pointer::pump(display, targets);
        None
    })
}

#[cfg(test)]
mod helper_tests {
    use super::is_nested_app;

    #[test]
    fn a_helper_app_inside_the_player_is_not_hosted() {
        let player = "/Volumes/Host/x/RobloxPlayer.app";
        assert!(!is_nested_app(player));
        assert!(!is_nested_app(&format!(
            "{player}/Contents/MacOS/RobloxPlayer"
        )));
        assert!(is_nested_app(&format!(
            "{player}/Contents/MacOS/RobloxMenuBar.app/Contents/MacOS/RobloxMenuBar"
        )));
    }
}
