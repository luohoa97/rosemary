//! A development control surface: a Unix socket that drives the game's input
//! through appkit's own event delivery and photographs what it presented, so an
//! agent can test a hosted Rosemary game without a person at the keyboard.
//!
//! Cordial's Android runtime has had one since 2026-08-21 (its ADR-019), and
//! this speaks the same wire and puts its socket where Cordial's MCP already
//! looks; see `cordialhost::devctl` for the wire, the socket's place and the
//! arithmetic, which is all tested there. Before it, every check of a hosted
//! game ended with somebody being asked to look at the window and say what it
//! showed, and a camera drag that dies after a teleport could only be
//! reproduced by a hand on the mouse.
//!
//! **Input goes to appkit, never to the compositor.** `ydotool`, the
//! RemoteDesktop portal and every other compositor-level injector land on
//! whatever has focus, which is the developer's own session. It is handed to
//! `appkit::event::deliver` through `appkit::script::drive`, the path scripted
//! input takes, which also makes the pointer the program reads back the one it
//! was sent. Pushing into SDL's queue was tried first and a click did nothing:
//! SDL's pointer state never sees a pushed event. A drag while the host holds
//! the pointer capture aims its deltas at the captured window's frozen point,
//! as the host's own relative motion does, so the camera path is exercised.
//!
//! **Everything that touches SDL or GTK runs on the video thread**, from the
//! program's event pump (`appkit::event::add_pump_hook`): the socket's thread
//! only queues, and waits for an answer where there is one to give. A drag's
//! steps are queued with the times they are due, so the game sees them a
//! frame apart rather than all in one turn. A pump that stops leaves those
//! answers unsent, and the reply says so: that is itself the reading of a
//! wedged main thread.
//!
//! Off unless asked for (`cordialhost::devctl::ENABLE_ENV`), and never in a
//! helper app the player starts, which inherits the variable.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use cordialhost::devctl::{self, Command, Facts};

/// How long a reply that needs the video thread waits for it.
const PUMP_WAIT: Duration = Duration::from_secs(3);
/// How long a screenshot waits for a present.
const SHOT_WAIT: Duration = Duration::from_secs(5);
/// Between a drag's press and its first motion: the game asks for relative
/// mode on the press, and the host asks the compositor for the lock on the
/// next turn, so motion sent at once would miss the capture it is testing.
const DRAG_SETTLE: Duration = Duration::from_millis(150);
/// Between the increments of a touchpad scroll.
const SCROLL_INTERVAL: Duration = Duration::from_millis(16);

/// One thing for the video thread to do.
enum Op {
    /// The pointer to a point in screenshot pixels.
    Move {
        x: f32,
        y: f32,
    },
    Button {
        x: f32,
        y: f32,
        button: u8,
        down: bool,
        clicks: u8,
    },
    /// One step of a drag, through the capture when there is one.
    Step {
        x: f32,
        y: f32,
        stats: Arc<DragStats>,
    },
    DragEnd {
        stats: Arc<DragStats>,
        reply: mpsc::Sender<String>,
    },
    Wheel {
        dx: f32,
        dy: f32,
    },
    Key {
        evdev: u32,
        down: bool,
        modifiers: u16,
    },
    /// Press and release, with the text the key types between them.
    Tap {
        evdev: u32,
        modifiers: u16,
    },
    /// One character, as the key that types it and the text it commits.
    Char(char),
    Query(Query, mpsc::Sender<String>),
}

enum Query {
    Window,
    Windows,
    Textbox,
    Pointer,
    Focus(bool),
    Fullscreen(Option<bool>),
    Quit,
}

#[derive(Default)]
struct DragStats {
    captured: AtomicU32,
    absolute: AtomicU32,
}

/// The queue, in the order things were asked for, each with when it is due.
static QUEUE: Mutex<VecDeque<(Instant, Op)>> = Mutex::new(VecDeque::new());
static ACCEPTED: AtomicU64 = AtomicU64::new(0);
/// The SDL window id input is pinned to, or 0 for the game's.
static TARGET: AtomicU32 = AtomicU32::new(0);

/// What the video thread last saw, for `info` and for the screenshot's window.
#[derive(Default, Clone)]
struct Snapshot {
    at: Option<Instant>,
    window: usize,
    window_id: Option<u32>,
    size: Option<(i32, i32)>,
    pixels: Option<(i32, i32)>,
    fullscreen: Option<bool>,
    overscan: Option<i32>,
    header: Option<bool>,
    active: Option<bool>,
    windows: usize,
}

static SNAPSHOT: Mutex<Option<Snapshot>> = Mutex::new(None);
static LAST_PUMP: Mutex<Option<Instant>> = Mutex::new(None);

/// Where the pointer was last put, in window coordinates, and which buttons
/// are held, as SDL's mask: motion carries both.
static POINTER: Mutex<((f32, f32), u32)> = Mutex::new(((0.0, 0.0), 0));

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn queue(at: Instant, op: Op) {
    lock(&QUEUE).push_back((at, op));
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Whether this process is a helper inside the player's bundle, by the same
/// reading `host_embed` makes of the command line.
fn nested() -> bool {
    std::env::args()
        .skip_while(|arg| arg != "run")
        .nth(1)
        .is_some_and(|program| crate::host_embed::is_nested_app(&program))
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 sends nothing; it asks whether the process exists.
    let sent = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    sent || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Start the listener, if it was asked for. A failure is said and then
/// ignored: a development aid that stops the game starting is worse than none.
pub fn start() {
    if !devctl::enabled(env) || nested() {
        return;
    }
    let Some(path) = devctl::socket_path(env, std::process::id()) else {
        eprintln!("rosemary: devctl: no HOME or XDG_DATA_HOME to put the socket under");
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        devctl::sweep_stale(dir, alive);
    }
    // A socket left by a process with this pid that was killed.
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!(
                "rosemary: devctl: could not bind {} ({e}); continuing without it",
                path.display()
            );
            return;
        }
    };
    metal::screenshot::enable();
    appkit::event::add_pump_hook(pump);
    eprintln!("rosemary: devctl: listening on {}", path.display());
    let _ = std::thread::Builder::new()
        .name("rosemary-devctl".into())
        .spawn(move || {
            // One connection at a time, as Cordial's: a harness issues a command
            // and reads one reply, and two at once would make the order of the
            // queued input ambiguous, which is the one thing a harness needs.
            for stream in listener.incoming().flatten() {
                serve(stream);
            }
        });
}

fn serve(stream: UnixStream) {
    let Ok(read) = stream.try_clone() else { return };
    let mut out = stream;
    for line in BufReader::new(read).lines().map_while(Result::ok) {
        let reply = handle(&line);
        if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
            return;
        }
    }
}

/// Ask the video thread and wait for its answer.
fn ask(query: Query) -> String {
    let (reply, answer) = mpsc::channel();
    queue(Instant::now(), Op::Query(query, reply));
    answer
        .recv_timeout(PUMP_WAIT)
        .unwrap_or_else(|_| no_pump(PUMP_WAIT))
}

fn no_pump(waited: Duration) -> String {
    let age = lock(&LAST_PUMP).map(|at| at.elapsed().as_millis());
    format!(
        "err the program's event pump did not take this in {} ms (last ran {} ms ago); \
         its main thread may be wedged",
        waited.as_millis(),
        age.map_or_else(|| "never".into(), |ms| ms.to_string()),
    )
}

fn handle(line: &str) -> String {
    let command = match devctl::parse(line) {
        Ok(command) => command,
        Err(why) => return format!("err {why}"),
    };
    ACCEPTED.fetch_add(1, Ordering::Relaxed);
    let now = Instant::now();
    match command {
        Command::Ping => "ok".into(),
        Command::Info => info(),
        Command::Textbox => ask(Query::Textbox),
        Command::Pointer => ask(Query::Pointer),
        Command::Window => ask(Query::Window),
        Command::Windows => ask(Query::Windows),
        Command::Focus(on) => ask(Query::Focus(on)),
        Command::Fullscreen(on) => ask(Query::Fullscreen(on)),
        Command::Quit => ask(Query::Quit),
        Command::Target(id) => {
            TARGET.store(id.unwrap_or(0), Ordering::Relaxed);
            match id {
                Some(id) => format!("ok target window_id={id}"),
                None => "ok target auto".into(),
            }
        }
        Command::Trace(on) => {
            if let Some(on) = on {
                sdl3::set_trace_host(on);
                cordialhost::trace::set(on);
            }
            format!("ok trace={}", if sdl3::trace_host() { "on" } else { "off" })
        }
        Command::Screenshot(path) => screenshot(&path),
        Command::Move { x, y } => {
            queue(now, Op::Move { x, y });
            "ok".into()
        }
        Command::Button { x, y, button, down } => {
            queue(now, Op::Move { x, y });
            queue(
                now,
                Op::Button {
                    x,
                    y,
                    button,
                    down,
                    clicks: 1,
                },
            );
            "ok".into()
        }
        // A move first: appkit tracks where the pointer is apart from the
        // buttons, and a press at a stale position lands somewhere else.
        Command::Click {
            x,
            y,
            button,
            clicks,
        } => {
            queue(now, Op::Move { x, y });
            for click in 1..=clicks {
                queue(
                    now,
                    Op::Button {
                        x,
                        y,
                        button,
                        down: true,
                        clicks: click,
                    },
                );
                queue(
                    now,
                    Op::Button {
                        x,
                        y,
                        button,
                        down: false,
                        clicks: click,
                    },
                );
            }
            "ok".into()
        }
        Command::Drag {
            from,
            to,
            button,
            steps,
            interval_ms,
        } => drag(from, to, button, steps, interval_ms),
        Command::Key {
            evdev,
            down,
            modifiers,
        } => {
            match down {
                Some(down) => queue(
                    now,
                    Op::Key {
                        evdev,
                        down,
                        modifiers,
                    },
                ),
                None => queue(now, Op::Tap { evdev, modifiers }),
            }
            "ok".into()
        }
        Command::Text(text) => {
            text.chars().for_each(|c| queue(now, Op::Char(c)));
            format!("ok queued chars={}", text.chars().count())
        }
        // A wheel event carries no position for appkit, which scrolls the view
        // the pointer was last over; so the pointer goes there first.
        Command::Scroll { x, y, dx, dy } => {
            queue(now, Op::Move { x, y });
            queue(now, Op::Wheel { dx, dy });
            "ok".into()
        }
        Command::PreciseScroll {
            x,
            y,
            dx,
            dy,
            steps,
        } => {
            queue(now, Op::Move { x, y });
            for (i, (dx, dy)) in devctl::precise_steps(dx, dy, steps).into_iter().enumerate() {
                queue(now + SCROLL_INTERVAL * i as u32, Op::Wheel { dx, dy });
            }
            "ok".into()
        }
    }
}

/// Press, move in steps a frame apart, release, and say which door the
/// motion went through: the host's capture or plain absolute motion. A drag
/// whose motion all went `absolute` while the game wanted the camera is the
/// reading that the capture never engaged.
fn drag(from: (f32, f32), to: (f32, f32), button: u8, steps: u32, interval_ms: u32) -> String {
    let stats = Arc::new(DragStats::default());
    let (reply, answer) = mpsc::channel();
    let start = Instant::now();
    let interval = Duration::from_millis(u64::from(interval_ms));
    queue(
        start,
        Op::Move {
            x: from.0,
            y: from.1,
        },
    );
    queue(
        start,
        Op::Button {
            x: from.0,
            y: from.1,
            button,
            down: true,
            clicks: 1,
        },
    );
    let mut due = start + DRAG_SETTLE;
    for (x, y) in devctl::drag_points(from, to, steps) {
        queue(
            due,
            Op::Step {
                x,
                y,
                stats: stats.clone(),
            },
        );
        due += interval;
    }
    queue(
        due,
        Op::Button {
            x: to.0,
            y: to.1,
            button,
            down: false,
            clicks: 1,
        },
    );
    queue(due, Op::DragEnd { stats, reply });
    let wait = due.saturating_duration_since(Instant::now()) + PUMP_WAIT;
    answer.recv_timeout(wait).unwrap_or_else(|_| no_pump(wait))
}

fn info() -> String {
    let snap = lock(&SNAPSHOT).clone().unwrap_or_default();
    let phase = cordialhost::pointer::phase();
    let facts = Facts {
        presents: metal::screenshot::presents(),
        readback_presents: metal::screenshot::readback_presents(),
        extent: metal::screenshot::last_extent(),
        accepted: ACCEPTED.load(Ordering::Relaxed),
        pid: std::process::id(),
        pump_age_ms: lock(&LAST_PUMP).map(|at| at.elapsed().as_millis() as u64),
        hosted: crate::host_embed::hosting(),
        window_id: snap.window_id,
        size: snap.size,
        pixels: snap.pixels,
        fullscreen: snap.fullscreen,
        capture: crate::host_embed::hosting().then(|| format!("{phase:?}")),
        captured: sdl3::hosted_pointer::captured().map(|(id, _)| id),
        overscan: snap.overscan,
        header: snap.header,
        active: snap.active,
        windows: snap.windows,
        trace: sdl3::trace_host(),
    };
    devctl::info_line(&facts)
}

/// The next frame presented to the game's window, read out of its swapchain.
fn screenshot(path: &std::path::Path) -> String {
    let window = lock(&SNAPSHOT).as_ref().map_or(0, |snap| snap.window);
    let shot = metal::screenshot::request((window != 0).then_some(window));
    let shot = match shot.recv_timeout(SHOT_WAIT) {
        Ok(Ok(shot)) => shot,
        Ok(Err(why)) => return format!("err {why}"),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            return format!(
                "err no frame was presented to the game's window in {} s (presents={} \
                 readback_presents={}). A count that does not move is a wedged game; a window \
                 that presents by CPU readback is not captured",
                SHOT_WAIT.as_secs(),
                metal::screenshot::presents(),
                metal::screenshot::readback_presents(),
            );
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return "err the capture was dropped before the frame finished (superseded by another \
                    screenshot, or the present failed)"
                .into();
        }
    };
    let rgb = match devctl::rgb_from(shot.format, shot.width, shot.height, &shot.bytes) {
        Ok(rgb) => rgb,
        Err(why) => return format!("err {why}"),
    };
    let png = devctl::encode_png(shot.width, shot.height, &rgb);
    if let Err(e) = std::fs::write(path, &png) {
        return format!("err writing {}: {e}", path.display());
    }
    format!(
        "ok {}x{} {} window_id={} {} bytes -> {}",
        shot.width,
        shot.height,
        devctl::format_name(shot.format),
        sdl3::video::window_id(shot.window as sdl3::Window),
        png.len(),
        path.display()
    )
}

// ---- the video thread ---------------------------------------------------------

/// The window input goes to: a pinned one, the game's host window's, the one
/// with SDL's keyboard, or the first the program made.
fn target() -> Option<sdl3::Window> {
    let pinned = TARGET.load(Ordering::Relaxed);
    if pinned != 0 {
        let window = sdl3::video::window_from_id(pinned);
        if !window.is_null() {
            return Some(window);
        }
    }
    if let Some(facts) = crate::host_embed::facts()
        && facts.sdl != 0
    {
        return Some(facts.sdl as sdl3::Window);
    }
    let windows = appkit::window::sdl_windows();
    let focus = sdl3::video::keyboard_focus();
    if !focus.is_null() && windows.contains(&focus) {
        return Some(focus);
    }
    windows.first().copied()
}

/// Screenshot pixels as the window's coordinates.
fn point(window: sdl3::Window, at: (f32, f32)) -> (f32, f32) {
    let size = sdl3::video::window_size(window).unwrap_or((0, 0));
    let pixels = sdl3::video::window_size_in_pixels(window).unwrap_or((0, 0));
    devctl::to_window(at, size, pixels)
}

/// The surface's turn of the event pump.
fn pump() {
    let now = Instant::now();
    *lock(&LAST_PUMP) = Some(now);
    let stale = lock(&SNAPSHOT)
        .as_ref()
        .and_then(|snap| snap.at)
        .is_none_or(|at| now.duration_since(at) >= Duration::from_millis(100));
    if stale {
        let snap = snapshot(now);
        *lock(&SNAPSHOT) = Some(snap);
    }
    loop {
        let op = {
            let mut queue = lock(&QUEUE);
            match queue.front() {
                Some((due, _)) if *due <= now => queue.pop_front().map(|(_, op)| op),
                _ => None,
            }
        };
        let Some(op) = op else { break };
        run(op);
    }
}

fn snapshot(now: Instant) -> Snapshot {
    let host = crate::host_embed::facts();
    let window = target();
    let windows = appkit::window::sdl_windows().len();
    let Some(window) = window else {
        return Snapshot {
            at: Some(now),
            windows,
            ..Snapshot::default()
        };
    };
    Snapshot {
        at: Some(now),
        window: window as usize,
        window_id: Some(sdl3::video::window_id(window)),
        size: sdl3::video::window_size(window),
        pixels: sdl3::video::window_size_in_pixels(window),
        fullscreen: Some(match &host {
            Some(host) => host.fullscreen,
            None => sdl3::video::window_flags(window) & sdl3::video::flags::FULLSCREEN != 0,
        }),
        overscan: host.as_ref().map(|host| host.overscan),
        header: host.as_ref().map(|host| host.header),
        active: host.as_ref().map(|host| host.active),
        windows,
    }
}

fn run(op: Op) {
    if let Op::Query(query, reply) = op {
        let answer = answer(query, &reply);
        let _ = reply.send(answer);
        return;
    }
    let Some(window) = target() else {
        eprintln!("rosemary: devctl: the program has no window to send input to; dropped");
        return;
    };
    let id = sdl3::video::window_id(window);
    // Through appkit's scripted-input path rather than SDL's queue: SDL's own
    // pointer and button state never sees a pushed event, so the program read
    // the pointer back at 0,0 with nothing held and a pushed click did nothing.
    // See `appkit::script::drive`.
    use appkit::script::drive;
    match op {
        Op::Move { x, y } => {
            let at = point(window, (x, y));
            let mut pointer = lock(&POINTER);
            let delta = (at.0 - pointer.0.0, at.1 - pointer.0.1);
            pointer.0 = at;
            let buttons = pointer.1;
            drop(pointer);
            drive::motion(id, at.0, at.1, delta, buttons);
        }
        Op::Button {
            x,
            y,
            button,
            down,
            clicks,
        } => {
            let at = point(window, (x, y));
            let mut pointer = lock(&POINTER);
            match down {
                true => pointer.1 |= sdl3::mouse::mask(button),
                false => pointer.1 &= !sdl3::mouse::mask(button),
            }
            pointer.0 = at;
            drop(pointer);
            drive::button(id, button, down, clicks, at.0, at.1);
        }
        Op::Step { x, y, stats } => {
            let at = point(window, (x, y));
            let mut pointer = lock(&POINTER);
            let delta = (at.0 - pointer.0.0, at.1 - pointer.0.1);
            pointer.0 = at;
            let buttons = pointer.1;
            drop(pointer);
            // The host's capture, when it holds one: the deltas go in at the
            // game's frozen cursor point, where the host's own relative motion
            // goes (`sdl3::hosted_pointer::deliver`), with the buttons this
            // drag holds, which SDL's state does not know. Otherwise ordinary
            // motion, deltas and all.
            match sdl3::hosted_pointer::captured() {
                Some((captured, frozen)) => {
                    drive::motion(captured, frozen.0, frozen.1, delta, buttons);
                    stats.captured.fetch_add(1, Ordering::Relaxed);
                }
                None => {
                    drive::motion(id, at.0, at.1, delta, buttons);
                    stats.absolute.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Op::DragEnd { stats, reply } => {
            let _ = reply.send(format!(
                "ok drag captured={} absolute={} capture={:?} relative_mode={}",
                stats.captured.load(Ordering::Relaxed),
                stats.absolute.load(Ordering::Relaxed),
                cordialhost::pointer::phase(),
                sdl3::video::relative_mouse_mode(window),
            ));
        }
        // A fraction of a notch is what a touchpad sends, as SDL's own
        // translation decides.
        Op::Wheel { dx, dy } => {
            let precise = dx.fract() != 0.0 || dy.fract() != 0.0;
            drive::wheel(id, dx, dy, precise);
        }
        Op::Key {
            evdev,
            down,
            modifiers,
        } => {
            if let Some((scancode, keycode)) = key(evdev) {
                drive::key(id, scancode, keycode, modifiers, down);
            }
        }
        Op::Tap { evdev, modifiers } => {
            if let Some((scancode, keycode)) = key(evdev) {
                drive::tap(id, scancode, keycode, modifiers);
            }
        }
        Op::Char(c) => drive::character(id, c),
        Op::Query(..) => unreachable!("answered above"),
    }
}

/// A key by evdev code, as SDL's keyboard would report it: the scancode the
/// host's own key path gives it, and the keycode SDL's keymap has for that.
fn key(evdev: u32) -> Option<(u32, u32)> {
    let scancode = cordialhost::scancode_from_gdk(evdev + 8);
    if scancode == 0 {
        eprintln!("rosemary: devctl: evdev {evdev} has no SDL scancode here; dropped");
        return None;
    }
    Some((
        scancode,
        sdl3::video::key_from_scancode(scancode, 0).unwrap_or(0),
    ))
}

fn answer(query: Query, reply: &mpsc::Sender<String>) -> String {
    let window = target();
    match query {
        Query::Window => {
            let Some(window) = window else {
                return "err the program has no window".into();
            };
            let host = crate::host_embed::facts();
            let mut line = format!(
                "ok window_id={} size={} pixels={} density={} fullscreen={} relative_mode={} \
                 hosted={}",
                sdl3::video::window_id(window),
                dims(sdl3::video::window_size(window)),
                dims(sdl3::video::window_size_in_pixels(window)),
                sdl3::video::window_pixel_density(window),
                sdl3::video::window_flags(window) & sdl3::video::flags::FULLSCREEN != 0,
                sdl3::video::relative_mouse_mode(window),
                host.is_some(),
            );
            if let Some(host) = host {
                line.push_str(&format!(
                    " host_fullscreen={} overscan={} header={} active={} hosts={} canvas={}",
                    host.fullscreen,
                    host.overscan,
                    host.header,
                    host.active,
                    host.hosts,
                    host.canvas.map_or_else(
                        || "none".into(),
                        |c| format!("{}x{}+{}+{}", c.width, c.height, c.x, c.y)
                    ),
                ));
            }
            // Last, as the title may hold anything.
            line.push_str(&format!(
                " host_title={:?} title={:?}",
                cordialhost::window_title(),
                sdl3::video::window_title(window).to_string_lossy()
            ));
            line
        }
        Query::Windows => {
            let windows = appkit::window::sdl_windows();
            let mut line = format!("ok windows={}", windows.len());
            for w in windows {
                line.push_str(&format!(
                    " | window_id={} size={} target={} title={:?}",
                    sdl3::video::window_id(w),
                    dims(sdl3::video::window_size(w)),
                    Some(w) == window,
                    sdl3::video::window_title(w).to_string_lossy()
                ));
            }
            line
        }
        // The text itself is the program's and is not read: what is known
        // here is whether the window asked for text and where it put the
        // editor for the input method.
        Query::Textbox => {
            let active = window.is_some_and(sdl3::video::text_input_active);
            let area = sdl3::video::last_text_input_area().map_or_else(
                || " area=none".into(),
                |(id, r, cursor)| {
                    format!(
                        " area_window_id={id} x={} y={} w={} h={} cursor={cursor}",
                        r.x, r.y, r.w, r.h
                    )
                },
            );
            format!("ok text_input_active={active}{area}")
        }
        Query::Pointer => {
            let (x, y, buttons) = sdl3::video::mouse_state().unwrap_or((0.0, 0.0, 0));
            let pushed = *lock(&POINTER);
            format!(
                "ok capture={:?} captured={} relative_mode={} sdl_pointer={x},{y} sdl_buttons={buttons:#x} \
                 pushed_pointer={},{} pushed_buttons={:#x} program_pointer={} lock_on_toplevel={}",
                cordialhost::pointer::phase(),
                sdl3::hosted_pointer::captured().map_or_else(
                    || "none".into(),
                    |(id, at)| format!("{id}@{},{}", at.0, at.1)
                ),
                window.is_some_and(sdl3::video::relative_mouse_mode),
                pushed.0.0,
                pushed.0.1,
                pushed.1,
                // What `+[NSEvent mouseLocation]` answers the program, on the
                // desktop: SDL's state is not, once devctl has moved it.
                appkit::script::pointer().map_or_else(|| "sdl".into(), |(x, y)| format!("{x},{y}")),
                cordialhost::pointer::lock_on_toplevel(),
            )
        }
        Query::Focus(on) => match window {
            Some(window) => format!(
                "ok focus={on} queued={}",
                sdl3::video::push_focus(window, on)
            ),
            None => "err the program has no window".into(),
        },
        Query::Fullscreen(on) => match crate::host_embed::hosting() {
            true => match crate::host_embed::set_game_fullscreen(on) {
                Ok(on) => format!("ok fullscreen={on} via=host"),
                Err(why) => format!("err {why}"),
            },
            false => match window {
                Some(window) => {
                    let now =
                        sdl3::video::window_flags(window) & sdl3::video::flags::FULLSCREEN != 0;
                    let on = on.unwrap_or(!now);
                    format!(
                        "ok fullscreen={on} via=sdl done={}",
                        sdl3::video::set_window_fullscreen(window, on)
                    )
                }
                None => "err the program has no window".into(),
            },
        },
        Query::Quit => {
            // Answered before, as nothing runs after; the socket's thread has
            // a moment to write it while the program is told it terminates.
            let _ = reply.send("ok quitting".into());
            std::thread::sleep(Duration::from_millis(50));
            match crate::host_embed::hosting() {
                true => crate::host_embed::quit_from_control(),
                false => appkit::application::terminate_from_host(),
            }
        }
    }
}

fn dims(v: Option<(i32, i32)>) -> String {
    v.map_or_else(|| "none".into(), |(w, h)| format!("{w}x{h}"))
}
