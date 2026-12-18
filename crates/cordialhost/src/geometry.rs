//! Where the game's surface goes inside the host window, as plain numbers.
//!
//! Kept free of GTK so that the arithmetic can be tested where there is no
//! display. Everything here is in the toplevel `wl_surface`'s *logical*
//! coordinates: the unit GTK lays widgets out in, `wl_subsurface.set_position`
//! takes, and SDL sizes a window in. A buffer scale (integer or fractional)
//! only multiplies buffers, never these, so none enters here and none must be
//! applied to a rectangle that came from this module.

/// A rectangle in the window's surface coordinates, whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// What differs between where the game's surface was put last and where it
/// is to go now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub moved: bool,
    pub resized: bool,
}

impl Rect {
    /// The canvas's `bounds` in the toplevel widget's coordinates, moved into
    /// the surface's by `transform`, which is what
    /// `gtk_native_get_surface_transform` reports: how far in from the
    /// surface's edge the window's own origin is. A libadwaita window draws
    /// its shadow and resize border inside its surface, so that is not zero
    /// while the window floats and is zero while it is tiled or maximised,
    /// and it changes between the two without the canvas's own allocation
    /// changing at all.
    ///
    /// Rounded by edge and not by origin and size separately, so that a
    /// fractional layout (a fractional scale puts widgets on fractions of a
    /// logical pixel) never leaves the right or bottom edge a pixel past the
    /// canvas, which is what rounding the two apart does half the time.
    ///
    /// `None` for a canvas with no area yet.
    pub fn from_bounds(bounds: (f32, f32, f32, f32), transform: (f64, f64)) -> Option<Rect> {
        let (x, y, width, height) = bounds;
        let left = f64::from(x) + transform.0;
        let top = f64::from(y) + transform.1;
        let right = left + f64::from(width);
        let bottom = top + f64::from(height);
        let rect = Rect {
            x: left.round() as i32,
            y: top.round() as i32,
            width: (right.round() - left.round()) as i32,
            height: (bottom.round() - top.round()) as i32,
        };
        (rect.width > 0 && rect.height > 0).then_some(rect)
    }

    /// What it takes to get from `before`, which is `None` for a surface that
    /// has not been placed yet, to `self`.
    pub fn change_from(self, before: Option<Rect>) -> Change {
        match before {
            None => Change {
                moved: true,
                resized: true,
            },
            Some(before) => Change {
                moved: (before.x, before.y) != (self.x, self.y),
                resized: (before.width, before.height) != (self.width, self.height),
            },
        }
    }
}

/// Whether SDL has been brought to the size the canvas asks for.
///
/// `SDL_SetWindowSize` is a request: SDL answers it with a resize event when
/// it has acted, and a request made while the window's surface is still being
/// set up can be lost, which leaves the game drawing smaller than its canvas
/// until something unrelated resizes it. So the request is repeated, a bounded
/// number of times, until SDL reports the size asked for. Once it has, the
/// size is left alone: a program that sizes its own window afterwards is not
/// fought over it every turn.
#[derive(Debug, Default)]
pub struct Sizing {
    target: Option<(i32, i32)>,
    settled: bool,
    attempts: u32,
}

impl Sizing {
    /// How often one size is asked for before giving up on it.
    pub const MAX_ATTEMPTS: u32 = 30;

    /// Whether to ask SDL for `target` now, given the size it `reports`.
    pub fn wants_request(&mut self, target: (i32, i32), reports: Option<(i32, i32)>) -> bool {
        if self.target != Some(target) {
            *self = Self {
                target: Some(target),
                ..Self::default()
            };
        }
        if reports == Some(target) {
            self.settled = true;
        }
        if self.settled || self.attempts >= Self::MAX_ATTEMPTS {
            return false;
        }
        self.attempts += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_surface_transform_is_added_to_the_canvas_origin() {
        // A floating libadwaita window with a 28 pixel shadow and a 46 pixel
        // header bar: the canvas starts 28 in and 74 down in the surface.
        let rect = Rect::from_bounds((0.0, 46.0, 1280.0, 720.0), (28.0, 28.0));
        assert_eq!(
            rect,
            Some(Rect {
                x: 28,
                y: 74,
                width: 1280,
                height: 720
            })
        );
    }

    #[test]
    fn a_tiled_window_has_no_transform_and_the_canvas_is_where_layout_put_it() {
        let rect = Rect::from_bounds((0.0, 46.0, 3440.0, 1359.0), (0.0, 0.0)).unwrap();
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (0, 46, 3440, 1359)
        );
    }

    #[test]
    fn the_same_canvas_lands_elsewhere_once_the_shadow_appears() {
        // The failure this exists for: tiled to floating moves the surface's
        // origin by the shadow while the canvas keeps its allocation, so a
        // position worked out before and not applied again is off by it.
        let tiled = Rect::from_bounds((0.0, 46.0, 1280.0, 720.0), (0.0, 0.0)).unwrap();
        let floating = Rect::from_bounds((0.0, 46.0, 1280.0, 720.0), (28.0, 28.0)).unwrap();
        let change = floating.change_from(Some(tiled));
        assert!(change.moved && !change.resized);
        assert_eq!((floating.x - tiled.x, floating.y - tiled.y), (28, 28));
    }

    #[test]
    fn edges_are_rounded_and_not_the_origin_and_the_size_apart() {
        // At scale 1.25 a canvas can sit at 0.4 and be 100.4 wide: its right
        // edge is 100.8, which is 101. Rounding the parts apart gives 0 and
        // 100, an edge at 100, a pixel short.
        let a = Rect::from_bounds((0.4, 0.0, 100.4, 10.0), (0.0, 0.0)).unwrap();
        assert_eq!((a.x, a.width), (0, 101));
        // At 0.6 and 100.6 the edge is 101.2, which is 101. The parts apart
        // give 1 and 101, an edge at 102, a pixel past the canvas.
        let b = Rect::from_bounds((0.6, 0.0, 100.6, 10.0), (0.0, 0.0)).unwrap();
        assert_eq!((b.x, b.width), (1, 100));
        assert_eq!(b.x + b.width, 101);
    }

    #[test]
    fn a_fractional_transform_is_rounded_with_the_origin() {
        let rect = Rect::from_bounds((0.0, 46.5, 640.0, 360.0), (13.75, 13.75)).unwrap();
        assert_eq!((rect.x, rect.y), (14, 60));
        assert_eq!((rect.width, rect.height), (640, 360));
    }

    #[test]
    fn a_canvas_with_no_area_is_not_a_place() {
        assert_eq!(Rect::from_bounds((0.0, 0.0, 0.0, 720.0), (0.0, 0.0)), None);
        assert_eq!(Rect::from_bounds((0.0, 0.0, 1280.0, 0.2), (0.0, 0.0)), None);
        assert_eq!(Rect::from_bounds((0.0, 0.0, -5.0, 10.0), (0.0, 0.0)), None);
    }

    #[test]
    fn a_surface_not_placed_yet_is_moved_and_resized() {
        let rect = Rect {
            x: 0,
            y: 46,
            width: 1280,
            height: 720,
        };
        let change = rect.change_from(None);
        assert!(change.moved && change.resized);
        let again = rect.change_from(Some(rect));
        assert!(!again.moved && !again.resized);
        let taller = Rect {
            height: 721,
            ..rect
        };
        let change = taller.change_from(Some(rect));
        assert!(!change.moved && change.resized);
    }

    #[test]
    fn a_size_is_asked_for_until_sdl_reports_it_and_then_left_alone() {
        let mut sizing = Sizing::default();
        assert!(sizing.wants_request((1280, 721), Some((1000, 665))));
        assert!(
            sizing.wants_request((1280, 721), Some((1000, 665))),
            "not yet"
        );
        assert!(
            !sizing.wants_request((1280, 721), Some((1280, 721))),
            "there"
        );
        assert!(
            !sizing.wants_request((1280, 721), Some((900, 500))),
            "the program resized its own window: not fought over"
        );
    }

    #[test]
    fn a_new_canvas_size_is_a_new_request() {
        let mut sizing = Sizing::default();
        assert!(!sizing.wants_request((1280, 721), Some((1280, 721))));
        assert!(sizing.wants_request((3440, 1359), Some((1280, 721))));
        assert!(!sizing.wants_request((3440, 1359), Some((3440, 1359))));
    }

    #[test]
    fn a_size_sdl_never_takes_is_given_up_on() {
        let mut sizing = Sizing::default();
        let asked = (0..100)
            .filter(|_| sizing.wants_request((640, 480), Some((100, 100))))
            .count();
        assert_eq!(asked as u32, Sizing::MAX_ATTEMPTS);
        assert!(
            sizing.wants_request((641, 480), Some((100, 100))),
            "a new size, a new count"
        );
    }
}
