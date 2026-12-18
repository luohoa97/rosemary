//! `ROSEMARY_TRACE_HOST`, read once and then switchable at run time.
//!
//! The variable used to be latched in a `OnceLock` in each module that reads
//! it, so a trace could only be had by restarting the game, which loses the
//! state the trace was wanted for: a camera that dies after a teleport is not
//! there any more once the client has been relaunched with the variable set.
//! The development control surface's `trace` verb flips this instead.

use std::sync::atomic::{AtomicU8, Ordering};

/// 0: not read yet; 1: off; 2: on.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether the host trace is on: the variable's answer until [`set`] says
/// otherwise.
pub fn on() -> bool {
    match STATE.load(Ordering::Relaxed) {
        0 => {
            let on = std::env::var_os("ROSEMARY_TRACE_HOST").is_some();
            // A `set` that raced this read wins.
            let _ = STATE.compare_exchange(0, 1 + on as u8, Ordering::Relaxed, Ordering::Relaxed);
            STATE.load(Ordering::Relaxed) == 2
        }
        state => state == 2,
    }
}

pub fn set(on: bool) {
    STATE.store(1 + on as u8, Ordering::Relaxed);
}
