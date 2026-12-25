//! Relative mouse mode for a window a host captures the pointer for, in place
//! of SDL's own.
//!
//! Hosted under GTK (`ROSEMARY_HOST=cordial-adw`) on mutter, SDL's relative
//! mode locks the pointer through SDL's own `wl_pointer`, which is not the
//! object holding the cursor over GTK's window: the lock is acknowledged, the
//! cursor stays free and no relative motion comes. Worse, the warp that went
//! through a momentary lock turned the mode off and on around it, and after
//! that SDL delivered no absolute motion at all while buttons still arrived,
//! so a right-drag camera died and UI clicks after it landed nowhere. So for
//! such a window the mode is never SDL's: asking for it asks the host to lock
//! GDK's pointer (`cordialhost::pointer`), the host's deltas come back as
//! pushed motion events, and SDL keeps reporting absolute motion whenever the
//! lock is not held. A host that cannot capture installs nothing, or answers
//! that it hosts no window, and SDL's behaviour is unchanged.
//!
//! What callers see stays SDL's contract: `relative_mouse_mode` reads back what
//! was asked, and the mode drops by itself on focus loss and hiding, as SDL's
//! does. The lock is given up for those, for the right button coming up on a
//! drag that started the capture, for the cursor being associated again, and
//! deferred while the pointer is off the window.

use std::sync::{Mutex, OnceLock};

use crate::Window;

/// What a host provides. Each is called outside this module's own lock.
pub struct Capture {
    /// Whether the host captures `window`'s pointer.
    pub hosts: fn(Window) -> bool,
    /// Lock the pointer on `window`, which is at `at` in window coordinates.
    pub lock: fn(Window, (f32, f32)),
    /// Destroy the lock, putting the cursor at `at` in window coordinates.
    pub unlock: fn(Window, (f32, f32), &'static str),
    /// Move the locked cursor to `at` in window coordinates, still locked.
    pub place: fn(Window, (f32, f32)),
    /// Whether the compositor has confirmed the lock.
    pub confirmed: fn() -> bool,
}

static CAPTURE: OnceLock<Capture> = OnceLock::new();

/// Route relative mode for the windows `capture` hosts through it.
pub fn install(capture: Capture) {
    let _ = CAPTURE.set(capture);
}

fn trace(line: std::fmt::Arguments) {
    if crate::trace_host() {
        eprintln!("rosemary: host: pointer: {line}");
    }
}

/// `SDL_BUTTON_RIGHT`.
const BUTTON_RIGHT: u8 = 3;
/// `SDL_BUTTON_RMASK`.
const RIGHT_MASK: u32 = 1 << (BUTTON_RIGHT - 1);

/// What the host is to be asked to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Lock {
        window: usize,
        at: (f32, f32),
    },
    Unlock {
        window: usize,
        at: (f32, f32),
        reason: &'static str,
    },
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    window: usize,
    id: u32,
    /// Relative mode has been asked for and not dropped.
    wanted: bool,
    /// The host has been asked to lock and not yet to unlock.
    held: bool,
    /// Where the game's cursor is, in window coordinates: the lock's point,
    /// kept up by warps, and where the cursor is hinted on release.
    at: (f32, f32),
    /// Where the lock really holds the cursor, or `None` when it engaged
    /// wherever the pointer came back onto the window.
    placed: Option<(f32, f32)>,
    /// Where [`Machine::place`] just put the cursor. SDL may report that as
    /// motion, whose delta is the game's own warp and not the player's hand.
    echo: Option<(f32, f32)>,
    /// The capture began with the right button down: a camera drag, which
    /// ends with the button rather than with the cursor being associated.
    by_right_drag: bool,
    focused: bool,
    inside: bool,
    shown: bool,
    /// Released, and the next absolute motion is the real pointer again.
    resync: bool,
}

/// The per-window rules, apart from SDL and the host.
#[derive(Debug, Default)]
pub struct Machine {
    windows: Vec<Entry>,
}

impl Machine {
    pub const fn new() -> Self {
        Self {
            windows: Vec::new(),
        }
    }

    /// The entry for SDL window `id`, made on first sight. A window's focus,
    /// crossing and visibility are tracked from its first event whether or
    /// not it has asked for anything, since a caller reasserts relative mode
    /// every frame and must not be given a lock while unfocused.
    fn entry(&mut self, window: usize, id: u32) -> &mut Entry {
        let index = match self.windows.iter().position(|e| e.id == id) {
            Some(index) => index,
            None => {
                self.windows.push(Entry {
                    window,
                    id,
                    wanted: false,
                    held: false,
                    at: (0.0, 0.0),
                    placed: None,
                    echo: None,
                    by_right_drag: false,
                    // A hosted window's focus and enter events are the host's
                    // and may predate this entry: assume the good case until
                    // told otherwise, as SDL would have refused nothing.
                    focused: true,
                    inside: true,
                    shown: true,
                    resync: false,
                });
                self.windows.len() - 1
            }
        };
        let entry = &mut self.windows[index];
        if window != 0 {
            entry.window = window;
        }
        entry
    }

    fn by_id(&mut self, id: u32) -> &mut Entry {
        self.entry(0, id)
    }

    fn reconcile(entry: &mut Entry, reason: &'static str) -> Option<Action> {
        let lockable = entry.wanted && entry.focused && entry.inside && entry.shown;
        match (lockable, entry.held) {
            (true, false) => {
                entry.held = true;
                entry.resync = false;
                Some(Action::Lock {
                    window: entry.window,
                    at: entry.at,
                })
            }
            (false, true) => {
                entry.held = false;
                entry.placed = None;
                entry.echo = None;
                entry.resync = true;
                Some(Action::Unlock {
                    window: entry.window,
                    at: entry.at,
                    reason,
                })
            }
            _ => None,
        }
    }

    /// Relative mode asked for, with the cursor at `at` and `buttons` held.
    pub fn want(&mut self, window: usize, id: u32, at: (f32, f32), buttons: u32) -> Option<Action> {
        let entry = self.entry(window, id);
        if !entry.wanted {
            entry.wanted = true;
            entry.at = at;
            entry.placed = Some(at);
            entry.by_right_drag = buttons & RIGHT_MASK != 0;
        }
        Self::reconcile(entry, "")
    }

    /// Relative mode dropped by the caller.
    pub fn unwant(&mut self, window: usize, id: u32, reason: &'static str) -> Option<Action> {
        let entry = self.entry(window, id);
        entry.wanted = false;
        Self::reconcile(entry, reason)
    }

    pub fn wanted(&self, window: usize) -> bool {
        self.windows.iter().any(|e| e.window == window && e.wanted)
    }

    /// A warp to `at`. True when it is the host's to absorb: while captured
    /// the cursor is held by the lock, and [`Machine::place`] moves it there,
    /// and just after a release the hint already put it there.
    pub fn warp(&mut self, window: usize, at: (f32, f32)) -> bool {
        let Some(entry) = self.windows.iter_mut().find(|e| e.window == window) else {
            return false;
        };
        if entry.wanted {
            entry.at = at;
            return true;
        }
        entry.resync
    }

    /// The window whose locked cursor is not where the game warped it, and
    /// that point: Roblox disassociates the cursor and then warps it to the
    /// middle for first person and shift lock, and leaves it on screen there
    /// (Cordial #413). Only for a lock the compositor has `confirmed`, since
    /// a lock that is not active moves no cursor, and once for each point.
    pub fn place(&mut self, confirmed: bool) -> Option<(usize, (f32, f32))> {
        let entry = self.windows.iter_mut().find(|e| confirmed && e.held)?;
        if entry
            .placed
            .is_some_and(|placed| same_point(placed, entry.at))
        {
            return None;
        }
        entry.placed = Some(entry.at);
        entry.echo = Some(entry.at);
        Some((entry.window, entry.at))
    }

    /// Whether SDL's motion to `(x, y)` is only the report of a
    /// [`Machine::place`], once for each.
    pub fn take_echo(&mut self, id: u32, x: f32, y: f32) -> bool {
        self.by_id(id)
            .echo
            .take_if(|echo| same_point(*echo, (x, y)))
            .is_some()
    }

    pub fn focus(&mut self, id: u32, gained: bool) -> Option<Action> {
        let entry = self.by_id(id);
        entry.focused = gained;
        if !gained {
            // SDL drops relative mode when focus goes; the caller asks again
            // when it comes back.
            entry.wanted = false;
        }
        Self::reconcile(entry, "focus lost")
    }

    pub fn shown(&mut self, id: u32, shown: bool) -> Option<Action> {
        let entry = self.by_id(id);
        entry.shown = shown;
        if !shown {
            entry.wanted = false;
        }
        Self::reconcile(entry, "window hidden")
    }

    /// The pointer came onto the window or left it. A leave while the
    /// compositor holds a confirmed lock is not believed: a locked pointer
    /// cannot leave, and giving the lock up for it would kill the camera on a
    /// compositor that reports SDL's own pointer leaving as the lock engages.
    pub fn crossing(&mut self, id: u32, entered: bool, confirmed: bool) -> Option<Action> {
        let entry = self.by_id(id);
        if !entered && entry.held && confirmed {
            return None;
        }
        entry.inside = entered;
        Self::reconcile(entry, "mouse left")
    }

    /// A button came up, `buttons` being those still held.
    pub fn button_up(&mut self, id: u32, button: u8) -> Option<Action> {
        let entry = self.by_id(id);
        if button != BUTTON_RIGHT || !entry.wanted || !entry.by_right_drag {
            return None;
        }
        entry.wanted = false;
        Self::reconcile(entry, "right button up")
    }

    /// Absolute motion at `(x, y)`. `Some` with it when it is the first since a
    /// release: the game's cursor resyncs to the real pointer from here.
    pub fn motion(&mut self, id: u32, x: f32, y: f32) -> Option<(f32, f32)> {
        let entry = self.by_id(id);
        if !entry.resync {
            return None;
        }
        entry.resync = false;
        Some((x, y))
    }

    /// The window the host is capturing for, and its cursor point.
    pub fn captured(&self) -> Option<(usize, u32, (f32, f32))> {
        self.windows
            .iter()
            .find(|e| e.held)
            .map(|e| (e.window, e.id, e.at))
    }

    /// Give up every lock, as the process ends.
    pub fn release_all(&mut self, reason: &'static str) -> Vec<Action> {
        self.windows
            .iter_mut()
            .filter_map(|entry| {
                entry.wanted = false;
                Self::reconcile(entry, reason)
            })
            .collect()
    }

    pub fn forget(&mut self, window: usize) {
        self.windows.retain(|e| e.window != window);
    }
}

/// Within half a pixel: the compositor's points are fixed-point.
fn same_point(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5
}

static MACHINE: Mutex<Machine> = Mutex::new(Machine::new());

fn machine<T>(f: impl FnOnce(&mut Machine) -> T) -> T {
    f(&mut MACHINE.lock().unwrap_or_else(|e| e.into_inner()))
}

fn capture_for(window: Window) -> Option<&'static Capture> {
    let capture = CAPTURE.get()?;
    (capture.hosts)(window).then_some(capture)
}

fn run(capture: &Capture, action: Option<Action>) {
    match action {
        Some(Action::Lock { window, at }) => {
            trace(format_args!(
                "lock request for window_id={} at {at:?}",
                crate::video::window_id(window as Window)
            ));
            (capture.lock)(window as Window, at);
        }
        Some(Action::Unlock { window, at, reason }) => {
            trace(format_args!(
                "unlock request for window_id={} ({reason}); cursor hinted to {at:?}; \
                 SDL absolute motion resumes, the game's cursor resyncs on the next one",
                crate::video::window_id(window as Window)
            ));
            (capture.unlock)(window as Window, at, reason);
        }
        None => {}
    }
}

/// `SDL_SetWindowRelativeMouseMode` for a hosted window: `None` when the
/// window is SDL's to handle.
pub(crate) fn set_relative_mouse_mode(window: Window, enabled: bool) -> Option<bool> {
    let capture = capture_for(window)?;
    // SDL's own mode stays off for a hosted window: on, it is the lock that
    // silences motion.
    crate::video::sdl_relative_mouse_mode_off(window);
    let id = crate::video::window_id(window);
    let action = match enabled {
        true => {
            let (x, y, buttons) = crate::video::mouse_state().unwrap_or((0.0, 0.0, 0));
            machine(|m| m.want(window as usize, id, (x, y), buttons))
        }
        false => machine(|m| m.unwant(window as usize, id, "cursor associated")),
    };
    run(capture, action);
    Some(true)
}

/// What a hosted window was asked for, or `None` when it is SDL's.
pub(crate) fn relative_mouse_mode(window: Window) -> Option<bool> {
    capture_for(window)?;
    Some(machine(|m| m.wanted(window as usize)))
}

/// A warp the host absorbs, by [`Machine::warp`]: no lifting SDL's
/// constraints around a momentary lock, which is what used to leave SDL's
/// motion dead.
pub(crate) fn absorbs_warp(window: Window, at: (f32, f32)) -> bool {
    capture_for(window).is_some() && machine(|m| m.warp(window as usize, at))
}

/// A global warp while the host holds or is taking a lock: SDL's own would
/// add a second constraint on the locked surface.
pub(crate) fn absorbs_global_warp() -> bool {
    CAPTURE.get().is_some() && machine(|m| m.captured().is_some())
}

/// Whether pins are the host's: a hosted window's lock holds the cursor
/// where it was, and SDL's own pointer is not the one to warp. Also whether
/// the host already gave the lock up for a drag's right button coming up,
/// which appkit's release suspension has to know: by the time it sees the
/// release the window no longer reads as relative.
pub fn hosts(window: Window) -> bool {
    capture_for(window).is_some()
}

/// Watch what SDL reports for the events that end or defer a capture.
/// `kind` and `id` are the raw type and window id, for the events the decoder
/// has no variant for.
pub(crate) fn observe(kind: u32, id: u32, event: &crate::video::Event) {
    use crate::video::Event;
    let Some(capture) = CAPTURE.get() else {
        return;
    };
    let action = match *event {
        Event::WindowFocus { window, gained } => machine(|m| m.focus(window, gained)),
        Event::WindowMouse { window, entered } => {
            let confirmed = (capture.confirmed)();
            machine(|m| m.crossing(window, entered, confirmed))
        }
        Event::MouseButton {
            window,
            button,
            down: false,
            ..
        } => machine(|m| m.button_up(window, button)),
        Event::MouseMotion { window, x, y, .. } => {
            if let Some(at) = machine(|m| m.motion(window, x, y)) {
                trace(format_args!(
                    "absolute motion resumed on window_id={window} at {at:?}; the game's \
                     cursor resyncs to it"
                ));
            }
            None
        }
        _ => match kind {
            WINDOW_SHOWN | WINDOW_HIDDEN => machine(|m| m.shown(id, kind == WINDOW_SHOWN)),
            _ => None,
        },
    };
    run(capture, action);
}

/// Whether `event` only reports [`place`] moving the locked cursor. The game
/// is not to see it: it knows its own warp, and the delta would turn the
/// camera by the cursor's distance from the middle.
pub(crate) fn is_echo(event: &crate::video::Event) -> bool {
    match *event {
        crate::video::Event::MouseMotion { window, x, y, .. } if CAPTURE.get().is_some() => {
            machine(|m| m.take_echo(window, x, y))
        }
        _ => false,
    }
}

/// `SDL_EVENT_WINDOW_SHOWN` and `SDL_EVENT_WINDOW_HIDDEN`.
pub(crate) const WINDOW_SHOWN: u32 = 0x202;
pub(crate) const WINDOW_HIDDEN: u32 = 0x203;

/// Bring a locked cursor to where the game last warped it. Once per pump, so
/// a game that warps many times in one frame moves it once.
pub fn place() {
    let Some(capture) = CAPTURE.get() else {
        return;
    };
    let confirmed = (capture.confirmed)();
    if let Some((window, at)) = machine(|m| m.place(confirmed)) {
        trace(format_args!(
            "locked cursor moved to {at:?} for window_id={}",
            crate::video::window_id(window as Window)
        ));
        (capture.place)(window as Window, at);
    }
}

/// Hand the host's relative motion to the captured window, as SDL's relative
/// mode would: a motion event at the game's cursor point carrying the deltas.
pub fn deliver(dx: f32, dy: f32) {
    let Some((window, _, at)) = machine(|m| m.captured()) else {
        return;
    };
    let buttons = crate::video::mouse_state().map_or(0, |(_, _, buttons)| buttons);
    crate::video::push_mouse_motion(window as Window, at, (dx, dy), buttons);
}

/// The window the host is capturing the pointer for, by SDL id, and the game's
/// cursor point in it: what [`deliver`] would aim deltas at. For the
/// development control surface, which feeds a drag through the same door
/// when there is a capture and as absolute motion when there is not.
pub fn captured() -> Option<(u32, (f32, f32))> {
    machine(|m| m.captured()).map(|(_, id, at)| (id, at))
}

/// Give every lock back, for a process about to end. The compositor would on
/// disconnect; this says so in the trace and puts the cursor back first.
pub fn release_all(reason: &'static str) {
    let Some(capture) = CAPTURE.get() else {
        return;
    };
    for action in machine(|m| m.release_all(reason)) {
        run(capture, Some(action));
    }
}

/// Drop a destroyed window. Its lock, if any, went with its surface.
pub fn forget(window: Window) {
    machine(|m| m.forget(window as usize));
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 0x10;
    const ID: u32 = 3;

    fn lock_at(at: (f32, f32)) -> Option<Action> {
        Some(Action::Lock { window: W, at })
    }

    fn unlock(at: (f32, f32), reason: &'static str) -> Option<Action> {
        Some(Action::Unlock {
            window: W,
            at,
            reason,
        })
    }

    #[test]
    fn press_lock_release_resync() {
        let mut m = Machine::new();
        // Right button down, the game disassociates: lock where the cursor is.
        assert_eq!(
            m.want(W, ID, (100.0, 50.0), RIGHT_MASK),
            lock_at((100.0, 50.0))
        );
        assert!(m.wanted(W));
        assert_eq!(m.captured(), Some((W, ID, (100.0, 50.0))));
        // The game recentres while locked: bookkeeping, no lock churn.
        assert!(m.warp(W, (101.0, 51.0)));
        assert_eq!(m.want(W, ID, (0.0, 0.0), RIGHT_MASK), None);
        // Motion during the lock is the host's, not a resync.
        assert_eq!(m.motion(ID, 5.0, 5.0), None);
        // Right button up: released with the hint at the game's cursor.
        assert_eq!(
            m.button_up(ID, BUTTON_RIGHT),
            unlock((101.0, 51.0), "right button up")
        );
        assert!(!m.wanted(W));
        assert_eq!(m.captured(), None);
        // The caller associating afterwards finds nothing left to release.
        assert_eq!(m.unwant(W, ID, "cursor associated"), None);
        // The warp the caller makes on release is absorbed: the hint did it.
        assert!(m.warp(W, (101.0, 51.0)));
        // The next absolute motion resyncs, once.
        assert_eq!(m.motion(ID, 300.0, 200.0), Some((300.0, 200.0)));
        assert_eq!(m.motion(ID, 301.0, 200.0), None);
        assert!(
            !m.warp(W, (1.0, 1.0)),
            "after the resync warps are SDL's again"
        );
    }

    /// Shift lock and first person: disassociated off-centre, then warped to
    /// the middle, every frame.
    #[test]
    fn a_warp_under_the_lock_moves_the_cursor_once() {
        let mut m = Machine::new();
        m.want(W, ID, (100.0, 50.0), 0);
        assert_eq!(m.place(true), None, "locked where it already is");
        m.warp(W, (400.0, 300.0));
        assert_eq!(m.place(false), None, "no lock is active yet to carry it");
        assert_eq!(m.place(true), Some((W, (400.0, 300.0))));
        m.warp(W, (400.0, 300.0));
        assert_eq!(m.place(true), None, "a repeated warp locks nothing again");
        // SDL reports the move once; the hand's own motion is not eaten.
        assert!(!m.take_echo(ID, 390.0, 300.0));
        assert!(m.take_echo(ID, 400.0, 300.0));
        assert!(!m.take_echo(ID, 400.0, 300.0));
        assert_eq!(
            m.unwant(W, ID, "cursor associated"),
            unlock((400.0, 300.0), "cursor associated")
        );
        assert_eq!(m.place(true), None, "nothing is held");
    }

    #[test]
    fn a_lock_taken_as_the_pointer_comes_back_is_brought_to_its_point() {
        let mut m = Machine::new();
        m.want(W, ID, (100.0, 50.0), 0);
        m.crossing(ID, false, false);
        m.crossing(ID, true, false);
        assert_eq!(m.place(true), Some((W, (100.0, 50.0))));
    }

    #[test]
    fn associating_releases_mouse_look() {
        let mut m = Machine::new();
        assert_eq!(m.want(W, ID, (10.0, 10.0), 0), lock_at((10.0, 10.0)));
        // A right click during mouse look does not end it.
        assert_eq!(m.button_up(ID, BUTTON_RIGHT), None);
        assert_eq!(
            m.unwant(W, ID, "cursor associated"),
            unlock((10.0, 10.0), "cursor associated")
        );
    }

    #[test]
    fn focus_loss_and_hiding_drop_the_mode() {
        let mut m = Machine::new();
        m.want(W, ID, (1.0, 2.0), 0);
        assert_eq!(m.focus(ID, false), unlock((1.0, 2.0), "focus lost"));
        assert!(!m.wanted(W), "as SDL drops relative mode on focus loss");
        assert_eq!(m.focus(ID, true), None, "the caller asks again");
        assert_eq!(m.want(W, ID, (3.0, 4.0), 0), lock_at((3.0, 4.0)));
        assert_eq!(m.shown(ID, false), unlock((3.0, 4.0), "window hidden"));
        assert_eq!(m.shown(ID, true), None);
    }

    #[test]
    fn a_pointer_off_the_window_defers_the_lock() {
        let mut m = Machine::new();
        m.want(W, ID, (1.0, 1.0), 0);
        assert_eq!(
            m.crossing(ID, false, false),
            unlock((1.0, 1.0), "mouse left")
        );
        assert!(
            m.wanted(W),
            "still wanted: no churn from a caller reasserting"
        );
        assert_eq!(m.want(W, ID, (9.0, 9.0), 0), None);
        assert_eq!(m.crossing(ID, true, false), lock_at((1.0, 1.0)));
    }

    #[test]
    fn a_leave_under_a_confirmed_lock_is_not_believed() {
        let mut m = Machine::new();
        m.want(W, ID, (1.0, 1.0), 0);
        assert_eq!(m.crossing(ID, false, true), None);
        assert_eq!(m.captured(), Some((W, ID, (1.0, 1.0))));
    }

    #[test]
    fn exit_releases_every_lock() {
        let mut m = Machine::new();
        m.want(W, ID, (1.0, 1.0), 0);
        assert_eq!(
            m.release_all("app exit"),
            vec![unlock((1.0, 1.0), "app exit").unwrap()]
        );
        assert!(m.release_all("app exit").is_empty());
    }

    #[test]
    fn events_for_unknown_windows_do_nothing() {
        let mut m = Machine::new();
        assert_eq!(m.focus(9, false), None);
        assert_eq!(m.button_up(9, BUTTON_RIGHT), None);
        assert_eq!(m.motion(9, 0.0, 0.0), None);
        assert!(!m.warp(W, (0.0, 0.0)));
    }

    #[test]
    fn an_unfocused_window_reasserting_every_frame_gets_no_lock() {
        let mut m = Machine::new();
        // Focus went before the window ever asked.
        assert_eq!(m.focus(ID, false), None);
        assert_eq!(m.want(W, ID, (5.0, 5.0), 0), None);
        assert_eq!(m.want(W, ID, (6.0, 6.0), 0), None);
        assert_eq!(m.focus(ID, true), lock_at((5.0, 5.0)));
    }
}
