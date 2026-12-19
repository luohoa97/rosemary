//! Holding the game to a slow frame rate while its window is in the background.
//!
//! The host decides when (a window that lost focus, or one nobody can see) and
//! says so with [`set_background_interval`]; this only spaces presents apart.
//! The wait is taken on the guest's own thread, at the present call, so the
//! guest's render loop slows with it instead of queueing frames nobody sees.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Nanoseconds between presents while throttled; zero means not throttled.
static INTERVAL_NANOS: AtomicU64 = AtomicU64::new(0);
static LAST_PRESENT: Mutex<Option<Instant>> = Mutex::new(None);

/// Space presents at least `interval` apart from now on, or stop doing so.
pub fn set_background_interval(interval: Option<Duration>) {
    let nanos = interval.map_or(0, |i| i.as_nanos().min(u64::MAX as u128) as u64);
    INTERVAL_NANOS.store(nanos, Ordering::Relaxed);
}

/// How long to wait before a present at `now`, given the previous one.
fn wait_needed(last: Option<Instant>, now: Instant, interval: Duration) -> Duration {
    match last {
        Some(last) if !interval.is_zero() => interval.saturating_sub(now.saturating_duration_since(last)),
        _ => Duration::ZERO,
    }
}

/// Called at every present. Costs one atomic load when not throttled.
pub(crate) fn pace() {
    let nanos = INTERVAL_NANOS.load(Ordering::Relaxed);
    if nanos == 0 {
        return;
    }
    let interval = Duration::from_nanos(nanos);
    let wait = {
        let last = LAST_PRESENT.lock().unwrap_or_else(|e| e.into_inner());
        wait_needed(*last, Instant::now(), interval)
    };
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
    *LAST_PRESENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_out_the_rest_of_the_interval_and_no_more() {
        let start = Instant::now();
        let gap = Duration::from_millis(100);
        assert_eq!(wait_needed(Some(start), start + Duration::from_millis(30), gap), Duration::from_millis(70));
        assert_eq!(wait_needed(Some(start), start + Duration::from_millis(250), gap), Duration::ZERO);
    }

    #[test]
    fn a_first_present_and_an_unset_interval_never_wait() {
        let now = Instant::now();
        assert_eq!(wait_needed(None, now, Duration::from_millis(100)), Duration::ZERO);
        assert_eq!(wait_needed(Some(now), now, Duration::ZERO), Duration::ZERO);
    }
}
