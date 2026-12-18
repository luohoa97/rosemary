//! Momentum for a touchpad scroll.
//!
//! On a Mac the OS ends a two-finger scroll with its own stream of momentum
//! events; Wayland and SDL deliver only the finger's deltas and then silence,
//! so a guest that animates from `momentumPhase` sees a drag that stops dead,
//! which reads as no velocity. This synthesises the stream: a gesture phase
//! machine fed by precise wheel events, an exponentially averaged velocity, and
//! a decaying coast once input has been idle for [`IDLE`].
//!
//! The machine takes time as an argument and holds no clock, so the decay and
//! the phases are testable without waiting. Only precise (touchpad) events
//! reach it; a notched wheel never starts a gesture and so never coasts.
//!
//! The constants are by feel against a Mac's behaviour, not measured against
//! one. INFERRED: what a given guest does with the phases.

use crate::nsevent::phase;

/// One SDL wheel unit, in points. A notch is a few lines on a Mac and a line
/// is about this tall, which is also the divisor Cordial's Android build uses
/// the other way round.
pub const POINTS_PER_UNIT: f64 = 10.0;

/// Silence after which a gesture is over and the coast begins.
pub const IDLE: f64 = 0.050;

/// The step the decay is defined over: one 60 Hz frame.
pub const FRAME: f64 = 1.0 / 60.0;

/// Velocity kept per frame. A Mac's coast is in this neighbourhood.
pub const DECAY: f64 = 0.955;

/// Slowest release speed, in points per frame, that still coasts: a slow
/// drag that lifts off should stop where it is.
pub const START_SPEED: f64 = 1.5;

/// Speed, in points per frame, below which the coast ends.
pub const STOP_SPEED: f64 = 0.4;

/// Weight of the newest sample in the velocity average.
const ALPHA: f64 = 0.5;

/// Bounds on the interval a sample's speed is read over, so one stray event
/// after a pause cannot read as a flick.
const MIN_DT: f64 = 0.004;
const MAX_DT: f64 = 0.064;

/// Longest catch-up in frames when the pump was late.
const MAX_FRAMES: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Idle,
    Gesture,
    /// The gesture has ended; `started` is whether `Began` has gone out.
    Coast {
        started: bool,
    },
}

/// What the caller must emit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// `phase = Ended`, no delta.
    GestureEnded,
    /// A momentum event: `phase` is a `momentumPhase`, the delta in points.
    Momentum { phase: u64, dx: f64, dy: f64 },
    /// `momentumPhase = Ended`, no delta.
    MomentumEnded,
}

#[derive(Clone, Copy, Debug)]
pub struct Inertia {
    stage: Stage,
    /// Points per frame.
    vx: f64,
    vy: f64,
    last_input: f64,
    last_step: f64,
}

/// What a precise event needs before it is delivered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Input {
    /// `NSEventPhase` for the event itself.
    pub phase: u64,
    /// A coast was running and this input stops it: deliver this first.
    pub ended: Option<Step>,
}

impl Inertia {
    pub const fn new() -> Self {
        Inertia {
            stage: Stage::Idle,
            vx: 0.0,
            vy: 0.0,
            last_input: 0.0,
            last_step: 0.0,
        }
    }

    /// A precise wheel event of `dx`, `dy` points at `now` seconds.
    pub fn input(&mut self, now: f64, dx: f64, dy: f64) -> Input {
        let ended = match self.stage {
            Stage::Coast { started: true } => Some(Step::MomentumEnded),
            _ => None,
        };
        let phase = if self.stage == Stage::Gesture {
            let dt = (now - self.last_input).clamp(MIN_DT, MAX_DT);
            let scale = FRAME / dt;
            self.vx = ALPHA * dx * scale + (1.0 - ALPHA) * self.vx;
            self.vy = ALPHA * dy * scale + (1.0 - ALPHA) * self.vy;
            phase::CHANGED
        } else {
            // The first delta of a gesture is read as one frame's worth.
            self.vx = dx;
            self.vy = dy;
            phase::BEGAN
        };
        self.stage = Stage::Gesture;
        self.last_input = now;
        Input { phase, ended }
    }

    /// Anything that is not a precise scroll - a click, a key, a stepped
    /// wheel - ends what is running, and the step to deliver for it.
    pub fn cancel(&mut self) -> Option<Step> {
        let step = match self.stage {
            Stage::Gesture => Some(Step::GestureEnded),
            Stage::Coast { started: true } => Some(Step::MomentumEnded),
            _ => None,
        };
        self.stage = Stage::Idle;
        step
    }

    /// Advance to `now`; at most one step.
    pub fn tick(&mut self, now: f64) -> Option<Step> {
        match self.stage {
            Stage::Idle => None,
            Stage::Gesture => {
                if now - self.last_input < IDLE {
                    return None;
                }
                self.stage = if self.speed() >= START_SPEED {
                    self.last_step = now;
                    Stage::Coast { started: false }
                } else {
                    Stage::Idle
                };
                Some(Step::GestureEnded)
            }
            Stage::Coast { started } => {
                let elapsed = now - self.last_step;
                if elapsed < FRAME {
                    return None;
                }
                let frames = (elapsed / FRAME).min(MAX_FRAMES);
                self.last_step = now;
                let keep = DECAY.powf(frames);
                self.vx *= keep;
                self.vy *= keep;
                if self.speed() < STOP_SPEED {
                    self.stage = Stage::Idle;
                    return started.then_some(Step::MomentumEnded);
                }
                self.stage = Stage::Coast { started: true };
                Some(Step::Momentum {
                    phase: if started {
                        phase::CHANGED
                    } else {
                        phase::BEGAN
                    },
                    dx: self.vx * frames,
                    dy: self.vy * frames,
                })
            }
        }
    }

    fn speed(&self) -> f64 {
        self.vx.hypot(self.vy)
    }
}

impl Default for Inertia {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Float slack, so a step of exactly [`FRAME`] or [`IDLE`] is not read as
    /// a hair short of it.
    const EPS: f64 = 1e-9;

    /// Steady 8 ms input of `dy` points, ending at the returned time.
    fn drag(m: &mut Inertia, from: f64, count: usize, dy: f64) -> f64 {
        let mut t = from;
        for _ in 0..count {
            m.input(t, 0.0, dy);
            t += 0.008;
        }
        t - 0.008
    }

    #[test]
    fn a_gesture_begins_then_changes() {
        let mut m = Inertia::new();
        assert_eq!(m.input(0.0, 0.0, 5.0).phase, phase::BEGAN);
        assert_eq!(m.input(0.008, 0.0, 5.0).phase, phase::CHANGED);
        assert_eq!(m.input(0.016, 0.0, 5.0).phase, phase::CHANGED);
    }

    #[test]
    fn nothing_ends_until_input_has_been_idle() {
        let mut m = Inertia::new();
        let last = drag(&mut m, 0.0, 6, 6.0);
        assert_eq!(m.tick(last + IDLE * 0.9), None);
        assert_eq!(m.tick(last + IDLE + EPS), Some(Step::GestureEnded));
    }

    #[test]
    fn a_fast_release_coasts_and_decays_to_an_end() {
        let mut m = Inertia::new();
        let last = drag(&mut m, 0.0, 10, 12.0);
        let mut t = last + IDLE + EPS;
        assert_eq!(m.tick(t), Some(Step::GestureEnded));
        let mut deltas = Vec::new();
        let mut ended = false;
        for _ in 0..2000 {
            t += FRAME + EPS;
            match m.tick(t) {
                Some(Step::Momentum { phase, dy, .. }) => {
                    if deltas.is_empty() {
                        assert_eq!(phase, super::phase::BEGAN);
                    } else {
                        assert_eq!(phase, super::phase::CHANGED);
                    }
                    deltas.push(dy);
                }
                Some(Step::MomentumEnded) => {
                    ended = true;
                    break;
                }
                other => assert_eq!(other, None),
            }
        }
        assert!(ended, "the coast never ended");
        assert!(deltas.len() > 20, "{} steps", deltas.len());
        assert!(deltas.windows(2).all(|w| w[1] < w[0] && w[1] > 0.0));
        // Per-frame ratio is the decay, one frame at a time.
        let ratio = deltas[1] / deltas[0];
        assert!((ratio - DECAY).abs() < 1e-6, "{ratio}");
        assert!(*deltas.last().unwrap() >= STOP_SPEED);
    }

    #[test]
    fn a_slow_release_does_not_coast() {
        let mut m = Inertia::new();
        let last = drag(&mut m, 0.0, 10, 0.4);
        assert_eq!(m.tick(last + IDLE + EPS), Some(Step::GestureEnded));
        assert_eq!(m.tick(last + IDLE + 1.0), None);
    }

    #[test]
    fn a_late_pump_catches_up_by_frames_not_by_steps() {
        let mut a = Inertia::new();
        let mut b = Inertia::new();
        for m in [&mut a, &mut b] {
            let last = drag(m, 0.0, 10, 12.0);
            m.tick(last + IDLE + EPS);
        }
        let t0 = 9.0 * 0.008 + IDLE + EPS;
        // One step over two frames covers what two single frames do.
        let Some(Step::Momentum { dy: two, .. }) = a.tick(t0 + 2.0 * FRAME + EPS) else {
            panic!("no step");
        };
        let Some(Step::Momentum { dy: one, .. }) = b.tick(t0 + FRAME + EPS) else {
            panic!("no step");
        };
        assert!(two > one && two < 2.0 * one * 1.01, "{one} {two}");
    }

    #[test]
    fn new_input_during_a_coast_ends_it_and_begins_a_gesture() {
        let mut m = Inertia::new();
        let last = drag(&mut m, 0.0, 10, 12.0);
        let mut t = last + IDLE + EPS;
        m.tick(t);
        t += FRAME + EPS;
        assert!(matches!(m.tick(t), Some(Step::Momentum { .. })));
        let input = m.input(t + 0.004, 0.0, 3.0);
        assert_eq!(input.ended, Some(Step::MomentumEnded));
        assert_eq!(input.phase, phase::BEGAN);
    }

    #[test]
    fn a_click_ends_a_gesture_or_a_coast_once() {
        let mut m = Inertia::new();
        assert_eq!(m.cancel(), None);
        m.input(0.0, 0.0, 9.0);
        assert_eq!(m.cancel(), Some(Step::GestureEnded));
        assert_eq!(m.cancel(), None);
        let last = drag(&mut m, 1.0, 10, 12.0);
        m.tick(last + IDLE + EPS);
        // Gesture over but no momentum event sent yet: nothing to end.
        assert_eq!(m.cancel(), None);
        assert_eq!(m.tick(last + 1.0), None);
        let last = drag(&mut m, 5.0, 10, 12.0);
        let t = last + IDLE + EPS;
        m.tick(t);
        m.tick(t + FRAME + EPS);
        assert_eq!(m.cancel(), Some(Step::MomentumEnded));
        assert_eq!(m.tick(t + 1.0), None);
    }

    #[test]
    fn velocity_follows_direction() {
        let mut m = Inertia::new();
        let last = drag(&mut m, 0.0, 10, -12.0);
        m.tick(last + IDLE + EPS);
        let Some(Step::Momentum { dx, dy, .. }) = m.tick(last + IDLE + FRAME + 2.0 * EPS) else {
            panic!("no step");
        };
        assert_eq!(dx, 0.0);
        assert!(dy < 0.0);
    }
}
