//! `SMAppService` login items.
//!
//! macOS keeps a login item's state in a database the user edits under System
//! Settings. There is no such thing here, so the state is a marker file per
//! identifier in the guest's home, which is what makes `status` agree with the
//! last `register` across runs.
//!
//! A change is also announced on stderr as a [`NOTICE`] line, because the host
//! that launched this process is the one that knows how to start something at
//! login on this desktop; Rosemary does not. A host that ignores the line
//! still gets a login item that reads back correctly, and nothing starts.

use std::path::{Path, PathBuf};

use objc::object::Id;
use objc::sel::Sel;

/// `SMAppServiceStatusNotRegistered`.
pub const STATUS_NOT_REGISTERED: i64 = 0;
/// `SMAppServiceStatusEnabled`.
pub const STATUS_ENABLED: i64 = 1;
/// `SMAppServiceStatusNotFound`.
pub const STATUS_NOT_FOUND: i64 = 3;

/// What a change is announced as: `rosemary-login-item: <enabled|disabled> <id>`.
pub const NOTICE: &str = "rosemary-login-item:";

const MARKERS: &str = "Library/Application Support/Rosemary/login-items";

/// The marker for `identifier` under `home`, or `None` for an identifier that
/// is not a single plain path component.
fn marker(home: &Path, identifier: &str) -> Option<PathBuf> {
    let plain = !identifier.is_empty()
        && identifier != "."
        && identifier != ".."
        && !identifier.contains(['/', '\0']);
    plain.then(|| home.join(MARKERS).join(identifier))
}

fn is_enabled(home: &Path, identifier: &str) -> bool {
    marker(home, identifier).is_some_and(|path| path.is_file())
}

/// Record the state; false if it could not be written, so the caller reports
/// failure rather than a login item that will not read back.
fn set_enabled(home: &Path, identifier: &str, enabled: bool) -> bool {
    let Some(path) = marker(home, identifier) else {
        return false;
    };
    if enabled {
        path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
            && std::fs::write(&path, b"").is_ok()
    } else {
        match std::fs::remove_file(&path) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    }
}

/// Install this crate's classes and methods. Idempotent.
pub fn bootstrap() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        foundation::bootstrap();
        let class = corefoundation::base::abstract_class(c"SMAppService", None);
        class.metaclass().replace_method(
            objc::sel::get("loginItemServiceWithIdentifier:"),
            login_item_service as *const std::ffi::c_void,
            c"@24@0:8@16",
        );
        // The rest of the class methods Apple documents. A class this crate
        // defines must answer every selector a program can send it: an
        // unrecognized selector aborts the guest, and the Player sends
        // `mainAppService` at startup.
        class.metaclass().replace_method(
            objc::sel::get("mainAppService"),
            main_app_service as *const std::ffi::c_void,
            c"@16@0:8",
        );
        for name in ["agentServiceWithPlistName:", "daemonServiceWithPlistName:"] {
            class.metaclass().replace_method(
                objc::sel::get(name),
                login_item_service as *const std::ffi::c_void,
                c"@24@0:8@16",
            );
        }
        class.metaclass().replace_method(
            objc::sel::get("statusForLegacyURL:"),
            status_for_legacy as *const std::ffi::c_void,
            c"q24@0:8@16",
        );
        class.metaclass().replace_method(
            objc::sel::get("openSystemSettingsLoginItems"),
            open_settings as *const std::ffi::c_void,
            c"v16@0:8",
        );
        class.replace_method(
            objc::sel::get("registerAndReturnError:"),
            register as *const std::ffi::c_void,
            c"c24@0:8^@16",
        );
        class.replace_method(
            objc::sel::get("unregisterAndReturnError:"),
            unregister as *const std::ffi::c_void,
            c"c24@0:8^@16",
        );
        class.replace_method(
            objc::sel::get("status"),
            status as *const std::ffi::c_void,
            c"q16@0:8",
        );
    });
}

fn identifier_of(service: Id) -> Option<String> {
    // SAFETY: only instances made by `login_item_service` reach these methods,
    // and each holds the pointer written there.
    let slot = unsafe { objc::object::indexed_ivars(service) } as *const *const String;
    let pointer = unsafe { slot.as_ref()? };
    // SAFETY: leaked from a Box at creation and never freed.
    unsafe { pointer.as_ref() }.cloned()
}

/// `+[SMAppService loginItemServiceWithIdentifier:]`
unsafe extern "C" fn login_item_service(class: Id, _sel: Sel, identifier: Id) -> Id {
    if identifier.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: an NSString, per the method's signature.
    let text = String::from_utf8_lossy(&unsafe { foundation::string::bytes(identifier as _) })
        .into_owned();
    let Some(class) = (unsafe { objc::class::from_ptr(class as *const _) }) else {
        return std::ptr::null_mut();
    };
    let service = objc::object::create_instance(class, size_of::<usize>());
    if service.is_null() {
        return service;
    }
    // SAFETY: the instance reserved a word past its ivars.
    unsafe {
        (objc::object::indexed_ivars(service) as *mut *const String)
            .write(Box::into_raw(Box::new(text)));
        corefoundation::api::CFAutorelease(service as _) as Id
    }
}

fn change(service: Id, enabled: bool) -> i8 {
    let Some(identifier) = identifier_of(service) else {
        return 0;
    };
    let home = foundation::host_home_directory();
    if !set_enabled(&home, &identifier, enabled) {
        return 0;
    }
    let word = if enabled { "enabled" } else { "disabled" };
    eprintln!("{NOTICE} {word} {identifier}");
    1
}

/// `+[SMAppService mainAppService]`: the running application, by its bundle
/// identifier.
unsafe extern "C" fn main_app_service(class: Id, sel: Sel) -> Id {
    let identifier = foundation::bundle::main()
        .and_then(|b| b.identifier().map(str::to_string))
        .unwrap_or_else(|| "main".to_string());
    let name = foundation::string::from_str(&identifier);
    // SAFETY: forwarding to the factory above with a fresh NSString.
    unsafe { login_item_service(class, sel, name) }
}

/// `+[SMAppService statusForLegacyURL:]`
///
/// FIXME (ACCURACY): legacy `SMLoginItemSetEnabled` items are not tracked, so
/// every one is not found.
unsafe extern "C" fn status_for_legacy(_class: Id, _sel: Sel, _url: Id) -> i64 {
    STATUS_NOT_FOUND
}

/// `+[SMAppService openSystemSettingsLoginItems]`: there is no such pane here.
unsafe extern "C" fn open_settings(_class: Id, _sel: Sel) {}

/// `-[SMAppService registerAndReturnError:]`
///
/// FIXME (ACCURACY): failure leaves `*error` untouched rather than building an
/// `NSError`; a caller that reads it after a NO gets nothing.
unsafe extern "C" fn register(service: Id, _sel: Sel, _error: *mut Id) -> i8 {
    change(service, true)
}

/// `-[SMAppService unregisterAndReturnError:]`. Unregistering what was never
/// registered succeeds, which is what leaves the state as asked.
unsafe extern "C" fn unregister(service: Id, _sel: Sel, _error: *mut Id) -> i8 {
    change(service, false)
}

/// `-[SMAppService status]`
unsafe extern "C" fn status(service: Id, _sel: Sel) -> i64 {
    match identifier_of(service) {
        Some(id) if is_enabled(&foundation::host_home_directory(), &id) => STATUS_ENABLED,
        _ => STATUS_NOT_REGISTERED,
    }
}

/// The Objective-C class objects exported by ServiceManagement.framework.
pub fn data_symbols() -> Vec<(String, u64)> {
    bootstrap();
    let class = objc::class::lookup(c"SMAppService").expect("SMAppService is registered");
    vec![
        (
            "_OBJC_CLASS_$_SMAppService".to_string(),
            objc::class::ptr(class) as usize as u64,
        ),
        (
            "_OBJC_METACLASS_$_SMAppService".to_string(),
            objc::class::ptr(class.metaclass()) as usize as u64,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn registering_is_read_back_and_unregistering_clears_it() {
        let home = scratch("roundtrip");
        let id = "com.roblox.RobloxPlayer.MenuBar";
        assert!(!is_enabled(&home, id));
        assert!(set_enabled(&home, id, true));
        assert!(is_enabled(&home, id));
        assert!(set_enabled(&home, id, false));
        assert!(!is_enabled(&home, id));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn unregistering_what_was_never_registered_succeeds() {
        let home = scratch("never");
        assert!(set_enabled(&home, "com.example.Nothing", false));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_identifier_that_is_a_path_is_refused() {
        let home = scratch("path");
        for bad in ["", ".", "..", "a/b", "../x"] {
            assert!(!set_enabled(&home, bad, true), "{bad:?}");
        }
        assert!(!home.join(MARKERS).exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_class_and_metaclass_are_exported() {
        let symbols = data_symbols();
        for name in ["_OBJC_CLASS_$_SMAppService", "_OBJC_METACLASS_$_SMAppService"] {
            assert!(symbols.iter().any(|(n, a)| n == name && *a != 0), "{name}");
        }
    }

    #[test]
    fn the_objective_c_methods_register_and_read_back() {
        let home = scratch("methods");
        // SAFETY: this is the crate's only test that reads HOME.
        unsafe { std::env::set_var("HOME", &home) };
        bootstrap();
        let class = objc::class::lookup(c"SMAppService").unwrap();
        let class_id = objc::class::ptr(class) as Id;
        let make: unsafe extern "C" fn(Id, Sel, Id) -> Id = unsafe {
            std::mem::transmute(
                class
                    .metaclass()
                    .method(objc::sel::get("loginItemServiceWithIdentifier:"))
                    .unwrap()
                    .implementation(),
            )
        };
        let call = |name: &str| -> usize {
            class.method(objc::sel::get(name)).unwrap().implementation() as usize
        };
        let name = foundation::string::from_str("com.roblox.RobloxPlayer.MenuBar");
        let service = unsafe { make(class_id, objc::sel::get("loginItemServiceWithIdentifier:"), name) };
        assert!(!service.is_null());
        type Change = unsafe extern "C" fn(Id, Sel, *mut Id) -> i8;
        type Status = unsafe extern "C" fn(Id, Sel) -> i64;
        let register: Change = unsafe { std::mem::transmute(call("registerAndReturnError:")) };
        let unregister: Change = unsafe { std::mem::transmute(call("unregisterAndReturnError:")) };
        let status: Status = unsafe { std::mem::transmute(call("status")) };
        let sel = objc::sel::get("status");
        unsafe {
            assert_eq!(status(service, sel), STATUS_NOT_REGISTERED);
            assert_eq!(register(service, sel, std::ptr::null_mut()), 1);
            assert_eq!(status(service, sel), STATUS_ENABLED);
            assert_eq!(unregister(service, sel, std::ptr::null_mut()), 1);
            assert_eq!(status(service, sel), STATUS_NOT_REGISTERED);
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Every selector Roblox's Player references on the class, found in its
    /// strings, plus the rest of Apple's public surface for it. A missing one
    /// aborts the guest at startup, which a build once shipped.
    #[test]
    fn every_selector_a_program_can_send_the_class_is_answered() {
        bootstrap();
        let class = objc::class::lookup(c"SMAppService").unwrap();
        for name in [
            "mainAppService",
            "loginItemServiceWithIdentifier:",
            "agentServiceWithPlistName:",
            "daemonServiceWithPlistName:",
            "statusForLegacyURL:",
            "openSystemSettingsLoginItems",
        ] {
            assert!(class.metaclass().method(objc::sel::get(name)).is_some(), "+{name}");
        }
        for name in ["registerAndReturnError:", "unregisterAndReturnError:", "status"] {
            assert!(class.method(objc::sel::get(name)).is_some(), "-{name}");
        }
    }
}
