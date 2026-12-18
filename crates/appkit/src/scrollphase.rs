//! The phases of a touchpad scroll, read off the event stream and nothing else.
//!
//! A Mac marks a two-finger scroll with `NSEventPhaseBegan` on its first event,
//! `Changed` while the fingers move and `Ended` when they lift. SDL delivers the
//! deltas and no phase, so the beginning and the end are inferred from the
//! stream itself: the first precise event after quiet is `Began`, the ones that
//! follow within [`GAP`] of the last are `Changed`, and a [`GAP`] of silence
//! closes the gesture with one zero-delta `Ended`.
//!
//! Nothing here invents motion. No velocity is kept, no delta is made up and
//! there is no momentum: the guest is told what the device did, and what a
//! scroll view does after the fingers lift is its own business.
//!
//! The machine takes time as an argument and holds no clock, so the gap is
//! testable without waiting.

use crate::nsevent::phase;

/// One SDL precise wheel unit, in points. SDL's Wayland backend divides the
/// compositor's axis distance, which is in surface-local units, by ten to make
/// a unit, so ten points is the distance the compositor reported. INFERRED from
/// SDL's source rather than measured on this host.
pub const POINTS_PER_UNIT: f64 = 10.0;

/// Silence, in seconds, after which a gesture is over. A touchpad reports at
/// the display rate or faster while fingers move, so this is several frames.
pub const GAP: f64 = 0.080;

/// What a precise event needs before it is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Input {
    /// `NSEventPhase` for the event itself.
    pub phase: u64,
    /// The previous gesture went quiet without the pump noticing, so its
    /// `Ended` is owed before this event.
    pub ended: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Phases {
    active: bool,
    last: f64,
}

impl Phases {
    pub const fn new() -> Self {
        Phases {
            active: false,
            last: 0.0,
        }
    }

    /// A precise wheel event at `now` seconds.
    pub fn input(&mut self, now: f64) -> Input {
        let stale = self.active && now - self.last > GAP;
        let phase = if self.active && !stale {
            phase::CHANGED
        } else {
            phase::BEGAN
        };
        self.active = true;
        self.last = now;
        Input {
            phase,
            ended: stale,
        }
    }

    /// Anything that is not a precise scroll ends the gesture: whether it was
    /// running, so the caller owes an `Ended`.
    pub fn cancel(&mut self) -> bool {
        std::mem::replace(&mut self.active, false)
    }

    /// Advance to `now`; true when the gap has closed the gesture.
    pub fn tick(&mut self, now: f64) -> bool {
        if self.active && now - self.last > GAP {
            self.active = false;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_event_begins_and_the_rest_change() {
        let mut p = Phases::new();
        assert_eq!(p.input(0.0).phase, phase::BEGAN);
        assert_eq!(p.input(0.016).phase, phase::CHANGED);
        assert_eq!(p.input(0.032).phase, phase::CHANGED);
    }

    #[test]
    fn a_gap_ends_the_gesture_once() {
        let mut p = Phases::new();
        p.input(0.0);
        assert!(!p.tick(GAP - 0.001));
        assert!(p.tick(GAP + 0.001));
        assert!(!p.tick(1.0));
    }

    #[test]
    fn an_event_after_a_gap_the_pump_missed_ends_then_begins() {
        let mut p = Phases::new();
        p.input(0.0);
        let next = p.input(GAP + 0.5);
        assert!(next.ended);
        assert_eq!(next.phase, phase::BEGAN);
        assert_eq!(p.input(GAP + 0.52).phase, phase::CHANGED);
    }

    #[test]
    fn cancel_reports_whether_a_gesture_was_running() {
        let mut p = Phases::new();
        assert!(!p.cancel());
        p.input(0.0);
        assert!(p.cancel());
        assert!(!p.cancel());
        assert_eq!(p.input(0.1).phase, phase::BEGAN);
    }

    #[test]
    fn nothing_but_gesture_phases_is_ever_produced() {
        let mut p = Phases::new();
        for i in 0..200 {
            let got = p.input(i as f64 * 0.01);
            assert!(got.phase == phase::BEGAN || got.phase == phase::CHANGED);
        }
    }
}
