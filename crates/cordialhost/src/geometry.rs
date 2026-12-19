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

/// How far in from each edge the window's own corners are rounded:
/// libadwaita's window radius. GTK cannot be asked, and an error is only safe
/// one way: insetting too far costs a little blending, too little leaves black
/// corners where the compositor was told to skip them.
pub const WINDOW_CORNER_RADIUS: i32 = 12;

/// How tall the strip that keeps the host surface visible is: nothing while the
/// header bar shows, one pixel when it does not. A subsurface as large as its
/// parent leaves the compositor nothing of the parent to see, and a surface
/// nobody can see gets no frame callbacks. Adapted from Cordial's
/// `visibility_anchor_height` (GPL-3.0-or-later).
pub const fn visibility_anchor_height(top_bars_revealed: bool) -> i32 {
    if top_bars_revealed { 0 } else { 1 }
}

/// The rectangle an opaque region covers: the window, and not its surface,
/// which carries the client-side shadow. Declaring a shadow opaque leaves a
/// stale halo behind a dragged window and squares its corners. `None` for a
/// window with no size yet, which claims nothing rather than everything.
///
/// Adapted from Cordial's `host_window.rs` (GPL-3.0-or-later).
pub fn opaque_bounds(window: (i32, i32), transform: (f64, f64)) -> Option<Rect> {
    let (width, height) = window;
    (width > 0 && height > 0).then_some(Rect {
        x: transform.0.round() as i32,
        y: transform.1.round() as i32,
        width,
        height,
    })
}

/// `bounds` held inside what the surface can hold, its shadow margin kept on
/// the far side as on the near. A compositor may give the window less than the
/// widget's minimum (a drag to 600 px under a 623 px minimum), and an opaque
/// region reaching past the real window claims the shadow beside it, which
/// shows as a black block. Too small an answer only costs some blending.
pub fn within_surface(bounds: Rect, surface: (i32, i32)) -> Rect {
    Rect {
        width: bounds.width.min(surface.0 - 2 * bounds.x).max(0),
        height: bounds.height.min(surface.1 - 2 * bounds.y).max(0),
        ..bounds
    }
}

/// `bounds` with its rounded corners left out, as two overlapping bands. One
/// rectangle over a rounded window paints the corners black: GTK draws
/// nothing there and the compositor, told not to blend, shows the transparent
/// buffer as opaque black. A window too small to inset claims nothing.
pub fn corner_safe_rects(bounds: Rect, radius: i32) -> Vec<Rect> {
    let Rect {
        x,
        y,
        width: w,
        height: h,
    } = bounds;
    if radius <= 0 {
        return vec![bounds];
    }
    if w <= radius * 2 || h <= radius * 2 {
        return Vec::new();
    }
    vec![
        Rect {
            x: x + radius,
            y,
            width: w - radius * 2,
            height: h,
        },
        Rect {
            x,
            y: y + radius,
            width: w,
            height: h - radius * 2,
        },
    ]
}

/// Where the game's surface goes over one canvas, and how it is stacked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The game's surface: the canvas, reaching `overscan` further up.
    pub surface: Rect,
    /// How far the surface reaches up behind the header bar.
    pub overscan: i32,
    /// Below the host's own surface rather than above it.
    pub below: bool,
    /// The window paints nothing over the canvas, so a surface below it shows.
    pub see_through: bool,
    /// The surface reaches into the window's rounded top corners, which it
    /// would show through as a black nub: they are squared then. A surface
    /// that stops below the corner zone leaves them rounded.
    pub square_top: bool,
}

/// Lay the game's surface out over `canvas`.
///
/// `requested` is how far the program's content reaches up under a titlebar it
/// expects to be transparent and laid over it: a Mac window that is
/// full-size-content with a transparent titlebar, whose program draws a row of
/// its own there and lays the rest out below it. The surface is made that much
/// taller and moved that much up, behind the header bar, and put below the
/// host's surface so the opaque header bar covers the row, as the titlebar
/// does on a Mac. The canvas itself, and so the part of the game anyone sees,
/// does not move. Never past the top of the host's surface, which the canvas's
/// own offset bounds: above a window there is the desktop, which would show it.
///
/// With the header bar hidden there is nothing to hide the row behind. Full
/// screen, the row goes above the output instead: the surface reaches up past
/// the top of the host's surface by the whole request, where no output shows
/// it, and stays above the window, which is opaque and would hide the game.
/// This used to drop the overscan in full screen, and the program drew its row
/// at the top of the screen regardless: a grey strip labelled "Roblox" over
/// the home page after F11 on 0.5.20. A window with its header hidden and not
/// full screen (title bar Hidden) still has the desktop above it, so it gets
/// the canvas and shows the row. A dialog puts the surface below whatever the
/// overscan is; only an overscan behind the header bar makes the window
/// see-through, because a dialog wants the game out of sight.
pub fn layout(
    canvas: Rect,
    requested: i32,
    header_revealed: bool,
    fullscreen: bool,
    dialog_up: bool,
) -> Layout {
    let (overscan, behind_header) = match (header_revealed, fullscreen) {
        (true, _) => {
            let overscan = requested.clamp(0, canvas.y.max(0));
            (overscan, overscan > 0)
        }
        (false, true) => (requested.max(0), false),
        (false, false) => (0, false),
    };
    Layout {
        surface: Rect {
            x: canvas.x,
            y: canvas.y - overscan,
            width: canvas.width,
            height: canvas.height + overscan,
        },
        overscan,
        below: dialog_up || behind_header,
        see_through: behind_header,
        square_top: behind_header && canvas.y - overscan < WINDOW_CORNER_RADIUS,
    }
}

/// What the host's input and opaque regions were last written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Regions {
    pub canvas: Rect,
    pub dialog_up: bool,
    /// The game's surface is below the host's, so the host's input region is
    /// what decides whether the pointer over the canvas reaches the game.
    pub below: bool,
    /// GTK's frame counter for the window when they were written.
    pub frame: i64,
    /// The surface and window widget sizes, which change with the canvas
    /// unmoved when a drag goes below the widget's minimum width.
    pub sizes: ((i32, i32), (i32, i32)),
}

/// Whether the regions want writing again, given what they were last written
/// for.
///
/// Not only when the canvas or a dialog changes. GTK sets an input region of
/// its own, the whole window less its shadow, when it lays the toplevel out,
/// and a layout need not move the canvas; with the game's surface below the
/// window, that region over the canvas hands the pointer to the window. After
/// leaving full screen on 0.5.21 no pointer event reached the game again,
/// though keys did: INFERRED to be GTK's region outliving the last one written
/// here (`Subsurface::set_parent_input_region` has the rest). So while the
/// surface is below they are written again after every frame GTK draws, and
/// once more when it goes below, which moves nothing. Above the window the
/// game's surface takes the pointer over the canvas whatever the window's
/// region says, and a frame is no cue.
pub fn regions_due(last: Option<Regions>, now: Regions) -> bool {
    let Some(last) = last else {
        return true;
    };
    last.canvas != now.canvas
        || last.dialog_up != now.dialog_up
        || last.below != now.below
        || last.sizes != now.sizes
        || (now.below && last.frame != now.frame)
}

/// The parts of the surface that take input as the host's own: everything
/// outside the canvas, so a click on the canvas goes to the game's subsurface
/// and one on the header bar to GTK. `modal` (a dialog over the canvas) gives
/// the whole surface back to GTK.
///
/// The surface is widened to reach the canvas if a configure has left it
/// briefly smaller. Disjoint strips, so no region arithmetic is needed.
pub fn input_rects(surface: (i32, i32), canvas: Rect, modal: bool) -> Vec<Rect> {
    let w = surface.0.max(canvas.x + canvas.width);
    let h = surface.1.max(canvas.y + canvas.height);
    if modal {
        return vec![Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        }];
    }
    let (right, bottom) = (canvas.x + canvas.width, canvas.y + canvas.height);
    [
        // Above, below, then left and right of the canvas's own rows.
        (0, 0, w, canvas.y),
        (0, bottom, w, h - bottom),
        (0, canvas.y, canvas.x, canvas.height),
        (right, canvas.y, w - right, canvas.height),
    ]
    .into_iter()
    .filter(|&(_, _, width, height)| width > 0 && height > 0)
    .map(|(x, y, width, height)| Rect {
        x,
        y,
        width,
        height,
    })
    .collect()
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
    fn an_opaque_window_wider_than_its_surface_is_held_inside_it() {
        let bounds = opaque_bounds((623, 400), (25.0, 25.0)).unwrap();
        let held = within_surface(bounds, (650, 469));
        assert_eq!((held.x, held.width), (25, 600));
        assert_eq!(held.height, 400);
        let fits = within_surface(opaque_bounds((600, 400), (25.0, 25.0)).unwrap(), (650, 469));
        assert_eq!(fits.width, 600);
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
    fn r(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn the_opaque_window_is_the_window_and_not_its_shadowed_surface() {
        // Surface 1636x911 around a 1596x871 window, as measured under sway.
        assert_eq!(
            opaque_bounds((1596, 871), (20.0, 20.0)),
            Some(r(20, 20, 1596, 871))
        );
        assert_eq!(opaque_bounds((0, 0), (20.0, 20.0)), None);
        assert_eq!(opaque_bounds((1596, 0), (0.0, 0.0)), None);
    }

    #[test]
    fn rounded_corners_are_left_out_of_the_opaque_rectangles() {
        let rects = corner_safe_rects(r(20, 20, 1596, 871), 12);
        assert_eq!(rects, vec![r(32, 20, 1572, 871), r(20, 32, 1596, 847)]);
        // The corner square is in neither band.
        let covered = |px: i32, py: i32| {
            rects
                .iter()
                .any(|b| px >= b.x && px < b.x + b.width && py >= b.y && py < b.y + b.height)
        };
        assert!(!covered(20, 20) && !covered(31, 31));
        assert!(covered(32, 20) && covered(20, 32) && covered(800, 400));
    }

    #[test]
    fn a_window_too_small_to_inset_claims_nothing() {
        assert!(corner_safe_rects(r(0, 0, 24, 400), 12).is_empty());
        assert!(corner_safe_rects(r(0, 0, 400, 24), 12).is_empty());
        assert_eq!(
            corner_safe_rects(r(0, 0, 400, 400), 0),
            vec![r(0, 0, 400, 400)]
        );
    }

    #[test]
    fn the_anchor_is_one_pixel_exactly_when_the_header_bar_is_hidden() {
        assert_eq!(visibility_anchor_height(true), 0);
        assert_eq!(visibility_anchor_height(false), 1);
    }

    #[test]
    fn input_is_everything_but_the_canvas() {
        let rects = input_rects((1280, 767), r(0, 47, 1280, 720), false);
        assert_eq!(rects, vec![r(0, 0, 1280, 47)]);
        let area: i32 = rects.iter().map(|b| b.width * b.height).sum();
        assert_eq!(area, 1280 * 767 - 1280 * 720);
    }

    #[test]
    fn a_canvas_inside_a_shadow_leaves_four_strips() {
        let rects = input_rects((1636, 911), r(20, 67, 1280, 720), false);
        let area: i32 = rects.iter().map(|b| b.width * b.height).sum();
        assert_eq!(rects.len(), 4);
        assert_eq!(area, 1636 * 911 - 1280 * 720);
    }

    #[test]
    fn no_overscan_is_the_canvas_above_the_window() {
        let canvas = r(0, 47, 1280, 720);
        assert_eq!(
            layout(canvas, 0, true, false, false),
            Layout {
                surface: canvas,
                overscan: 0,
                below: false,
                see_through: false,
                square_top: false
            }
        );
    }

    #[test]
    fn overscan_stopping_below_the_corners_keeps_them_rounded() {
        let tall = layout(r(0, 47, 1280, 720), 28, true, false, false);
        assert!(tall.see_through && !tall.square_top);
        let compact = layout(r(0, 30, 1280, 720), 28, true, false, false);
        assert!(compact.see_through && compact.square_top);
    }

    #[test]
    fn an_overscan_reaches_up_behind_the_header_bar_and_goes_below_it() {
        // A floating window: shadow 28, header bar 47, so the canvas is at 75.
        let canvas = r(28, 75, 1280, 720);
        let l = layout(canvas, 28, true, false, false);
        assert_eq!(l.surface, r(28, 47, 1280, 748));
        assert_eq!(l.overscan, 28);
        assert!(l.below && l.see_through);
        // The canvas's own rows are the surface's last ones: nothing visible
        // moved, and the surface is as much taller as it moved up.
        assert_eq!(l.surface.y + l.surface.height, canvas.y + canvas.height);
        assert_eq!(l.surface.x, canvas.x);
    }

    #[test]
    fn a_hidden_header_bar_out_of_full_screen_leaves_nothing_to_hide_behind() {
        // Title bar Hidden, windowed: the desktop is above the window.
        let canvas = r(28, 28, 1280, 720);
        let l = layout(canvas, 28, false, false, false);
        assert_eq!(
            (l.surface, l.overscan, l.below, l.see_through),
            (canvas, 0, false, false)
        );
    }

    #[test]
    fn full_screen_puts_the_row_above_the_output() {
        // 1600x900 output; the canvas is one pixel short for the visibility
        // anchor.
        let canvas = r(0, 0, 1600, 899);
        let l = layout(canvas, 28, false, true, false);
        assert_eq!(l.surface, r(0, -28, 1600, 927));
        assert_eq!(l.overscan, 28);
        // Above the opaque window, which would otherwise cover the game.
        assert!(!l.below && !l.see_through);
        // The canvas's own rows are the surface's last ones.
        assert_eq!(l.surface.y + l.surface.height, canvas.y + canvas.height);
        // A game page asks for nothing and gets the canvas.
        assert_eq!(layout(canvas, 0, false, true, false).surface, canvas);
        assert_eq!(layout(canvas, -5, false, true, false).surface, canvas);
        // Full screen with a dialog up: below, and not see-through.
        let l = layout(canvas, 28, false, true, true);
        assert_eq!((l.surface.y, l.below, l.see_through), (-28, true, false));
    }

    #[test]
    fn the_regions_are_written_again_after_every_frame_while_below() {
        let canvas = r(28, 75, 1280, 720);
        let at = |below, frame| Regions {
            canvas,
            dialog_up: false,
            below,
            frame,
            sizes: ((0, 0), (0, 0)),
        };
        assert!(regions_due(None, at(false, 0)));
        // Above the window, a frame alone is no cue.
        assert!(!regions_due(Some(at(false, 3)), at(false, 3)));
        assert!(!regions_due(Some(at(false, 3)), at(false, 9)));
        // Going below with the canvas where it was: the leave-full-screen
        // case, where the last canvas change came before the restack.
        assert!(regions_due(Some(at(false, 9)), at(true, 9)));
        // Below, and GTK has drawn since: it may have laid the window out
        // and set its own region over the canvas.
        assert!(regions_due(Some(at(true, 9)), at(true, 10)));
        assert!(!regions_due(Some(at(true, 10)), at(true, 10)));
        // The canvas or a dialog changing is a cue either way.
        let moved = Regions {
            canvas: r(0, 47, 1280, 720),
            ..at(false, 10)
        };
        assert!(regions_due(Some(at(false, 10)), moved));
        let dialog = Regions {
            dialog_up: true,
            ..at(false, 10)
        };
        assert!(regions_due(Some(at(false, 10)), dialog));
        // A narrower window with the canvas unmoved is one too.
        let narrower = Regions {
            sizes: ((630, 700), (623, 650)),
            ..at(false, 10)
        };
        assert!(regions_due(Some(at(false, 10)), narrower));
    }

    #[test]
    fn a_dialog_and_an_overscan_both_put_the_surface_below() {
        let canvas = r(0, 47, 1280, 720);
        let dialog = layout(canvas, 0, true, false, true);
        assert_eq!(
            (dialog.surface, dialog.below, dialog.see_through),
            (canvas, true, false)
        );
        let both = layout(canvas, 28, true, false, true);
        assert_eq!(both.surface, r(0, 19, 1280, 748));
        assert!(both.below && both.see_through);
    }

    #[test]
    fn an_overscan_never_reaches_past_the_top_of_the_surface() {
        let l = layout(r(0, 20, 640, 480), 28, true, false, false);
        assert_eq!((l.surface, l.overscan), (r(0, 0, 640, 500), 20));
        assert_eq!(
            layout(r(0, 47, 640, 480), -5, true, false, false).overscan,
            0
        );
    }

    #[test]
    fn the_hidden_row_is_under_the_hosts_input_and_the_canvas_is_not() {
        // Below the host's surface, the game gets a pointer only where the
        // host's input region leaves a hole: the canvas, and not the row
        // behind the header bar, which the header bar keeps.
        let canvas = r(0, 47, 1280, 720);
        let l = layout(canvas, 28, true, false, false);
        let rects = input_rects((1280, 767), canvas, false);
        let host_takes = |px: i32, py: i32| {
            rects
                .iter()
                .any(|b| px >= b.x && px < b.x + b.width && py >= b.y && py < b.y + b.height)
        };
        for y in l.surface.y..canvas.y {
            assert!(host_takes(640, y), "row {y} of the hidden strip");
        }
        assert!(!host_takes(640, canvas.y) && !host_takes(0, 766) && !host_takes(1279, 400));
    }

    #[test]
    fn a_dialog_takes_the_whole_surface_and_a_short_surface_is_widened() {
        assert_eq!(
            input_rects((1280, 767), r(0, 47, 1280, 720), true),
            vec![r(0, 0, 1280, 767)]
        );
        assert_eq!(
            input_rects((1000, 700), r(0, 47, 1280, 720), true),
            vec![r(0, 0, 1280, 767)]
        );
    }
}
