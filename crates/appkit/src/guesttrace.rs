//! `ROSEMARY_TRACE_HOST`: every call the guest makes on a window that changes
//! or reads its chrome, with the value applied or answered and a monotonic
//! timestamp, so a row the guest draws can be lined up with the calls that
//! preceded it.
//!
//! A getter is asked every layout pass, so it is said for the first three
//! reads and then only when its answer changes.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Instant;

use objc::object::Id;

struct Read {
    count: u32,
    last: String,
}

static READS: Mutex<Option<HashMap<&'static str, Read>>> = Mutex::new(None);

fn millis() -> u128 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis()
}

fn say(args: std::fmt::Arguments) {
    eprintln!("rosemary: host: guest: [{}ms] {args}", millis());
}

/// A call that sets or does something: always said.
pub(crate) fn call(receiver: Id, name: &str, detail: std::fmt::Arguments) {
    if sdl3::trace_host() {
        say(format_args!("{receiver:p} {name} {detail}"));
    }
}

/// A call that reads something: said for the first three answers of that
/// name and whenever the answer differs from the last one.
pub(crate) fn read(receiver: Id, name: &'static str, value: std::fmt::Arguments) {
    if !sdl3::trace_host() {
        return;
    }
    let value = value.to_string();
    let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = reads
        .get_or_insert_with(HashMap::new)
        .entry(name)
        .or_insert(Read {
            count: 0,
            last: String::new(),
        });
    let changed = entry.last != value;
    entry.count += 1;
    if entry.count <= 3 || changed {
        entry.last.clone_from(&value);
        drop(reads);
        say(format_args!("{receiver:p} {name} -> {value}"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_clock_does_not_run_backwards() {
        let first = super::millis();
        assert!(super::millis() >= first);
    }
}
