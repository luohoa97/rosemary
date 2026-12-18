//! `ROSEMARY_TRACE_HOST`: name every view a hosted window has, so a titlebar
//! row seen in the guest's window that this crate never reports drawing can be
//! traced to the view, or the toplevel, that did draw it.
//!
//! Dumped once per change, found by hashing the dump, and looked at no more
//! than about once a second from the decor pump. Text is read only from views
//! that cannot hold something the user typed.

use std::collections::hash_map::DefaultHasher;
use std::ffi::CStr;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use foundation::geometry::NSRect;
use objc::object::Id;
use objc::sel::Sel;

const MAX_DEPTH: usize = 8;
const MAX_LINES: usize = 200;

struct Seen {
    checked: Option<Instant>,
    hash: u64,
}

static SEEN: Mutex<Seen> = Mutex::new(Seen {
    checked: None,
    hash: 0,
});

/// Called from the pump: dump the front window's views when they changed.
pub(crate) fn tick() {
    if !sdl3::trace_host() {
        return;
    }
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if seen
            .checked
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        seen.checked = Some(now);
    }
    let Some(window) = crate::window::front_to_back().first().copied() else {
        return;
    };
    let mut lines = Vec::new();
    dump_window(window, &mut lines);
    let mut hasher = DefaultHasher::new();
    lines.hash(&mut hasher);
    let hash = hasher.finish();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.hash == hash {
        return;
    }
    seen.hash = hash;
    for line in lines {
        eprintln!("rosemary: host: views: {line}");
    }
}

fn send_id(receiver: Id, sel: &str) -> Id {
    // SAFETY: `id (id, SEL)`; only selectors answering an object come here.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get(sel))
    }
}

fn send_bool(receiver: Id, sel: &str) -> bool {
    // SAFETY: `BOOL (id, SEL)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get(sel)) != 0
    }
}

fn send_f64(receiver: Id, sel: &str) -> f64 {
    // SAFETY: `CGFloat (id, SEL)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> f64 = std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get(sel))
    }
}

fn send_word(receiver: Id, sel: &str) -> usize {
    // SAFETY: `NSUInteger (id, SEL)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> usize = std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get(sel))
    }
}

fn responds(object: Id, sel: &str) -> bool {
    // SAFETY: a live object.
    unsafe { objc::object::class_of(object) }
        .is_some_and(|c| c.method(objc::sel::get(sel)).is_some())
}

fn is_kind(object: Id, name: &CStr) -> bool {
    let Some(class) = objc::class::lookup(name) else {
        return false;
    };
    // SAFETY: a live object.
    unsafe { objc::object::class_of(object) }
        .is_some_and(|c| c.chain().any(|c| std::ptr::eq(c, class)))
}

fn class_name(object: Id) -> String {
    if object.is_null() {
        return "nil".into();
    }
    // SAFETY: a live object.
    unsafe { objc::object::class_of(object) }
        .map_or("?", |c| c.name_str())
        .to_owned()
}

/// A view's bounds in window coordinates.
fn window_rect(view: Id) -> NSRect {
    let bounds = crate::view::bounds_of(view);
    // SAFETY: `NSRect (id, SEL, NSRect, id)`, through the `_stret` entry.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRect, Id) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        f(
            view,
            objc::sel::get("convertRect:toView:"),
            bounds,
            std::ptr::null_mut(),
        )
    }
}

/// The first 40 characters of a view's title-like text, or `None` where it
/// might be something typed: a secure or editable field, or the first
/// responder.
fn text_of(view: Id, first_responder: Id) -> Option<String> {
    if view == first_responder
        || is_kind(view, c"NSSecureTextField")
        || (responds(view, "isEditable") && send_bool(view, "isEditable"))
    {
        return None;
    }
    let sel = ["stringValue", "title", "string"]
        .into_iter()
        .find(|s| responds(view, s))?;
    let string = send_id(view, sel);
    if string.is_null() || !responds(string, "length") {
        return None;
    }
    // SAFETY: an `NSString`, by having a length and answering a text getter.
    let bytes = unsafe { foundation::string::bytes(string) };
    let text: String = String::from_utf8_lossy(&bytes)
        .chars()
        .take(40)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    Some(text)
}

fn dump_view(view: Id, depth: usize, first_responder: Id, lines: &mut Vec<String>) {
    if lines.len() >= MAX_LINES {
        return;
    }
    let r = window_rect(view);
    let layer = match send_bool(view, "wantsLayer") {
        true => class_name(send_id(view, "layer")),
        false => "none".into(),
    };
    let text = match text_of(view, first_responder) {
        Some(t) if !t.is_empty() => format!(" text {t:?}"),
        _ => String::new(),
    };
    lines.push(format!(
        "{}{} frame {},{},{},{} hidden={} alpha={} layer={layer}{text}",
        "  ".repeat(depth),
        class_name(view),
        r.origin.x,
        r.origin.y,
        r.size.width,
        r.size.height,
        send_bool(view, "isHidden"),
        send_f64(view, "alphaValue"),
    ));
    if depth >= MAX_DEPTH {
        return;
    }
    for child in crate::view::subviews_of(view) {
        dump_view(child, depth + 1, first_responder, lines);
    }
}

fn dump_window(window: Id, lines: &mut Vec<String>) {
    // SAFETY: a window this crate made.
    let sdl = unsafe { crate::window::sdl_window(window) };
    let title = send_id(window, "title");
    let title = match title.is_null() {
        true => String::new(),
        // SAFETY: `-title` answers an `NSString` or nil.
        false => String::from_utf8_lossy(&unsafe { foundation::string::bytes(title) })
            .chars()
            .take(40)
            .collect(),
    };
    let toolbar = send_id(window, "toolbar");
    lines.push(format!(
        "window {window:p} sdl {sdl:p} title {title:?} titleVisibility={} toolbar={} \
         styleMask={:#x} windows={}",
        send_word(window, "titleVisibility"),
        class_name(toolbar),
        send_word(window, "styleMask"),
        crate::window::all().len(),
    ));
    let first_responder = send_id(window, "firstResponder");
    let accessories = send_id(window, "titlebarAccessoryViewControllers");
    // SAFETY: an array this runtime made, or nil.
    if let Some(array) = unsafe { corefoundation::collections::array(accessories as _) } {
        for controller in array.values.iter().map(|c| *c as Id) {
            lines.push(format!(
                "accessory {} view {}",
                class_name(controller),
                class_name(send_id(controller, "view"))
            ));
        }
    }
    let content = crate::window::content_view_of(window);
    // SAFETY: the content view is a view this crate made, or null.
    let frame_view = unsafe { crate::view::superview_of(content) };
    let root = if frame_view.is_null() {
        content
    } else {
        frame_view
    };
    lines.push(format!(
        "frame view {} content view {}",
        class_name(frame_view),
        class_name(content)
    ));
    dump_view(root, 0, first_responder, lines);
}
