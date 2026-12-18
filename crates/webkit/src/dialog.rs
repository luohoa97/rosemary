//! A web view shown as an `AdwDialog` over a host window.
//!
//! Modelled on Cordial's own web window (`cordial-shell/src/webview.rs`,
//! GPL-3.0-or-later, same author): a header bar showing the page's host, the
//! web view as the toolbar view's content, and a dialog of the size the page
//! was given. Libadwaita is opened by soname when the first dialog is wanted,
//! as `cordialhost` opens it, so this crate gains no link-time dependency.
//! A system without libadwaita 1.5 gets a modal `GtkWindow` transient for the
//! host window instead, which closes and tells the guest the same way.
//!
//! GTK objects are not thread safe: everything here runs on the thread the
//! host's GTK runs on, which `host::Parent::OtherThread` guards.

use std::ffi::{CStr, c_char, c_int};
use std::sync::OnceLock;

use crate::gtk::Ptr;
use crate::host::{self, Host, Parent};

macro_rules! api {
    ($( $name:ident: fn($($arg:ty),* $(,)?) $(-> $ret:ty)?; )*) => {
        #[allow(non_snake_case)]
        pub struct Adw {
            $( pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?, )*
        }

        fn resolve(handle: Ptr) -> Result<Adw, &'static str> {
            Ok(Adw {
                // SAFETY: each field's type is the prototype libadwaita (or
                // GTK, which its handle reaches through its dependencies)
                // declares for the symbol of the same name.
                $( $name: unsafe { entry(handle, concat!(stringify!($name), "\0")) }
                    .ok_or(stringify!($name))?, )*
            })
        }
    };
}

api! {
    adw_dialog_new: fn() -> Ptr;
    adw_dialog_set_child: fn(Ptr, Ptr);
    adw_dialog_set_title: fn(Ptr, *const c_char);
    adw_dialog_set_content_width: fn(Ptr, c_int);
    adw_dialog_set_content_height: fn(Ptr, c_int);
    adw_dialog_present: fn(Ptr, Ptr);
    adw_dialog_force_close: fn(Ptr);
    adw_toolbar_view_new: fn() -> Ptr;
    adw_toolbar_view_add_top_bar: fn(Ptr, Ptr);
    adw_toolbar_view_set_content: fn(Ptr, Ptr);
    adw_header_bar_new: fn() -> Ptr;
    adw_header_bar_set_title_widget: fn(Ptr, Ptr);
    adw_window_title_new: fn(*const c_char, *const c_char) -> Ptr;
    adw_window_title_set_title: fn(Ptr, *const c_char);
}

/// # Safety
///
/// `T` must be the prototype the library declares for `name`, which must end
/// in a NUL.
unsafe fn entry<T: Copy>(handle: Ptr, name: &str) -> Option<T> {
    assert_eq!(
        size_of::<T>(),
        size_of::<Ptr>(),
        "an entry point is a bare function pointer"
    );
    let name = CStr::from_bytes_with_nul(name.as_bytes()).ok()?;
    // SAFETY: a handle from `dlopen` and a NUL-terminated name.
    let found = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if found.is_null() {
        return None;
    }
    // SAFETY: `T` is pointer-sized, checked above.
    Some(unsafe { *(&found as *const Ptr as *const T) })
}

/// The `AdwDialog` entry points, or what is missing. Opened on the first
/// call, which is the engine's start in a host process and never otherwise.
fn adw() -> Result<&'static Adw, String> {
    static ADW: OnceLock<Result<Adw, String>> = OnceLock::new();
    ADW.get_or_init(|| {
        // SAFETY: a NUL-terminated soname. `RTLD_GLOBAL` and never closed, as
        // every other `dlopen` in this tree.
        let handle = unsafe {
            libc::dlopen(
                c"libadwaita-1.so.0".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_GLOBAL,
            )
        };
        if handle.is_null() {
            return Err("libadwaita-1.so.0 is not installed".to_string());
        }
        resolve(handle).map_err(|missing| {
            format!("{missing} is missing from libadwaita; web view dialogs need libadwaita 1.5")
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Where web views are shown when they are dialogs.
pub struct Dialogs {
    pub host: &'static Host,
    /// `None` where libadwaita is older than 1.5 or absent: each view is then
    /// a modal `GtkWindow` of its own, transient for the host window.
    pub adw: Option<&'static Adw>,
}

impl Dialogs {
    /// Whether web views are dialogs in this process: `Ok(None)` for the
    /// private compositor, which is every process without a host window.
    pub fn choose() -> Result<Option<Dialogs>, String> {
        let Some(host) = host::get() else {
            return Ok(None);
        };
        match (host.parent)() {
            Parent::None => Ok(None),
            Parent::OtherThread => Err(
                "the host window belongs to another thread, and GTK is on its display".to_string(),
            ),
            Parent::Window(_) => {
                // This used to be `adw()?`, which failed the whole engine on
                // a libadwaita without `AdwDialog`: the private compositor is
                // no way out once GTK is on the host's display, so the guest
                // got no web views at all, login page included. A plain window
                // over the host window is worse looking and still works.
                let adw = adw()
                    .map_err(|why| {
                        eprintln!(
                            "rosemary: webkit: {why}; web views are windows over the host window"
                        )
                    })
                    .ok();
                Ok(Some(Dialogs { host, adw }))
            }
        }
    }
}

/// What a view holds while its dialog is up. Both are references this owns.
#[derive(Clone, Copy)]
pub struct Shown {
    /// The `AdwDialog`, or the `GtkWindow` standing in for one.
    pub dialog: usize,
    /// The `AdwWindowTitle` in the header bar, which says whose page it is;
    /// zero for a window, whose title GTK's own header bar shows.
    pub title: usize,
    /// A `GtkWindow` of its own rather than an `AdwDialog`. It is a surface
    /// of its own as well, so the host's canvas need not be lowered for it.
    pub windowed: bool,
}

/// How big a dialog is when nothing says: Cordial's own web window.
const DEFAULT_SIZE: (i32, i32) = (900, 700);
/// The least and most a dialog is asked to be, in points. A dialog is clamped
/// to its parent by libadwaita, so the most only stops a page asking for a
/// monitor.
const SIZE_LIMITS: ((i32, i32), (i32, i32)) = ((480, 360), (1400, 1000));

/// The size to ask for a dialog showing a view `frame` points large, if it
/// has a frame.
pub fn size_for(frame: Option<(f64, f64)>) -> (i32, i32) {
    let Some((width, height)) = frame.filter(|(w, h)| *w >= 1.0 && *h >= 1.0) else {
        return DEFAULT_SIZE;
    };
    let ((min_w, min_h), (max_w, max_h)) = SIZE_LIMITS;
    (
        (width.round() as i32).clamp(min_w, max_w),
        (height.round() as i32).clamp(min_h, max_h),
    )
}

/// What to do about a view's dialog this turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Present,
    Close,
    Nothing,
}

/// Decide, from whether the view is on screen (`wanted`) and whether its dialog
/// is up, what to do. `dismissed` is the user's own closing of the dialog,
/// which holds until the guest takes the view off screen: without it a dialog
/// the user closed would be presented again by the next turn, for ever.
pub fn step(wanted: bool, up: bool, dismissed: &mut bool) -> Step {
    if !wanted {
        // The guest hid it or removed it, so the next showing is a new one.
        *dismissed = false;
        return if up { Step::Close } else { Step::Nothing };
    }
    match (up, *dismissed) {
        (true, _) | (false, true) => Step::Nothing,
        (false, false) => Step::Present,
    }
}

/// How many dialogs are up, so that the host is told about the first and the
/// last and not each.
#[derive(Default)]
pub struct Stacking(usize);

impl Stacking {
    /// A dialog went up. `Some(true)` when it is the first.
    pub fn opened(&mut self) -> Option<bool> {
        self.0 += 1;
        (self.0 == 1).then_some(true)
    }

    /// A dialog came down. `Some(false)` when it was the last.
    pub fn closed(&mut self) -> Option<bool> {
        self.0 = self.0.checked_sub(1)?;
        (self.0 == 0).then_some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_on_screen_gets_a_dialog_once() {
        let mut dismissed = false;
        assert_eq!(step(true, false, &mut dismissed), Step::Present);
        assert_eq!(step(true, true, &mut dismissed), Step::Nothing);
    }

    #[test]
    fn a_view_taken_off_screen_closes_its_dialog() {
        let mut dismissed = false;
        assert_eq!(step(false, true, &mut dismissed), Step::Close);
        assert_eq!(step(false, false, &mut dismissed), Step::Nothing);
    }

    #[test]
    fn a_dialog_the_user_closed_is_not_presented_again_until_the_guest_hides_the_view() {
        let mut dismissed = true;
        for _ in 0..3 {
            assert_eq!(step(true, false, &mut dismissed), Step::Nothing);
        }
        // Hidden, then shown: a new showing.
        assert_eq!(step(false, false, &mut dismissed), Step::Nothing);
        assert!(!dismissed);
        assert_eq!(step(true, false, &mut dismissed), Step::Present);
    }

    #[test]
    fn dialog_sizes_follow_the_view_within_limits() {
        assert_eq!(size_for(None), (900, 700));
        assert_eq!(size_for(Some((0.0, 0.0))), (900, 700));
        assert_eq!(size_for(Some((800.4, 600.6))), (800, 601));
        assert_eq!(size_for(Some((100.0, 100.0))), (480, 360));
        assert_eq!(size_for(Some((8000.0, 8000.0))), (1400, 1000));
    }

    #[test]
    fn the_host_hears_of_the_first_dialog_and_the_last() {
        let mut stack = Stacking::default();
        assert_eq!(stack.opened(), Some(true));
        assert_eq!(stack.opened(), None);
        assert_eq!(stack.closed(), None);
        assert_eq!(stack.closed(), Some(false));
        // A close with nothing up is a bug elsewhere, and is not an event.
        assert_eq!(stack.closed(), None);
        assert_eq!(stack.opened(), Some(true));
    }

    #[test]
    fn every_symbol_resolves_where_libadwaita_is_installed() {
        match adw() {
            Ok(_) => {}
            Err(why) if why.ends_with("is not installed") => eprintln!("skipped: {why}"),
            Err(why) => panic!("{why}"),
        }
    }
}
