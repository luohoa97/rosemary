//! `dlopen` and `dlsym`, spelled as the rest of this tree spells them.

use std::ffi::{CStr, c_void};

pub type Ptr = *mut c_void;

/// Open the first of `names` that exists. `RTLD_GLOBAL` and never closed, as
/// every other `dlopen` here: a callback already handed out must not dangle.
pub fn open(names: &[&CStr]) -> Option<Ptr> {
    names.iter().find_map(|name| {
        // SAFETY: a NUL-terminated soname.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL) };
        (!handle.is_null()).then_some(handle)
    })
}

/// One entry point of `handle` or of what it depends on.
///
/// # Safety
///
/// `T` must be the prototype the library declares for `name`.
pub unsafe fn entry<T: Copy>(handle: Ptr, name: &CStr) -> Option<T> {
    assert_eq!(
        size_of::<T>(),
        size_of::<Ptr>(),
        "an entry point is a bare function pointer"
    );
    // SAFETY: a handle from `dlopen` and a NUL-terminated name.
    let found = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if found.is_null() {
        return None;
    }
    // SAFETY: `T` is pointer-sized, checked above.
    Some(unsafe { *(&found as *const Ptr as *const T) })
}

/// A data symbol's address, such as a `wl_interface`.
pub fn data(handle: Ptr, name: &CStr) -> Option<Ptr> {
    // SAFETY: a handle from `dlopen` and a NUL-terminated name.
    let found = unsafe { libc::dlsym(handle, name.as_ptr()) };
    (!found.is_null()).then_some(found)
}
