//! What the host's GTK keyboard events become on SDL's side.
//!
//! A compositor sends `wl_keyboard.enter` to the toplevel's surface and never
//! to a subsurface, so SDL's own keyboard on the game's window hears nothing
//! and the host forwards what GTK hears. These are the pure maps for that,
//! with no GTK in them so that they test without a display.
//!
//! The evdev table is SDL3's Linux one (`SDL_evdev_scancode_table`) written
//! out again as a function rather than copied: only the keys a game takes,
//! which is the standard 105-key layout and the keypad.

// The generated constants file itself, so that this crate stays free of
// `sdl3`'s dependencies and the numbers cannot drift from the ones it uses.
#[allow(dead_code)]
#[path = "../../sdl3/src/keycodes.rs"]
mod codes;
use codes::{keymod, scancode as sc};

/// What the host heard, in the order it heard it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Key {
        scancode: u32,
        key: u32,
        modifiers: u16,
        down: bool,
        repeat: bool,
    },
    /// Text the input method committed.
    Text(String),
    /// Text it has not: `cursor` characters in, and empty once it is gone.
    Preedit { text: String, cursor: i32 },
}

/// A release for every key still held, as `(hardware keycode, keyval)` pairs,
/// for a window that lost focus: its key-up events go to whoever has focus now.
pub fn release_all(held: &[(u32, u32)]) -> Vec<Input> {
    held.iter()
        .map(|&(keycode, keyval)| {
            let scancode = scancode_from_gdk(keycode);
            Input::Key {
                scancode,
                key: keycode_from_keyval(keyval, scancode),
                modifiers: modifiers(0, scancode, false),
                down: false,
                repeat: false,
            }
        })
        .collect()
}

/// `SDLK_SCANCODE_MASK`: keycodes of keys with no character are their
/// scancode with this set.
const SCANCODE_MASK: u32 = 1 << 30;

/// SDL's scancode for a GDK hardware keycode, which is the evdev code plus 8.
/// Zero (`SDL_SCANCODE_UNKNOWN`) for a key not in the table.
pub fn scancode_from_gdk(keycode: u32) -> u32 {
    let Some(evdev) = keycode.checked_sub(8) else {
        return sc::UNKNOWN;
    };
    match evdev {
        1 => sc::ESCAPE,
        // 2..=10 are 1..9 and 11 is 0, which SDL puts after 9.
        2..=11 => sc::KEY_1 + (evdev - 2),
        12 => sc::MINUS,
        13 => sc::EQUALS,
        14 => sc::BACKSPACE,
        15 => sc::TAB,
        16 => sc::Q,
        17 => sc::W,
        18 => sc::E,
        19 => sc::R,
        20 => sc::T,
        21 => sc::Y,
        22 => sc::U,
        23 => sc::I,
        24 => sc::O,
        25 => sc::P,
        26 => sc::LEFTBRACKET,
        27 => sc::RIGHTBRACKET,
        28 => sc::RETURN,
        29 => sc::LCTRL,
        30 => sc::A,
        31 => sc::S,
        32 => sc::D,
        33 => sc::F,
        34 => sc::G,
        35 => sc::H,
        36 => sc::J,
        37 => sc::K,
        38 => sc::L,
        39 => sc::SEMICOLON,
        40 => sc::APOSTROPHE,
        41 => sc::GRAVE,
        42 => sc::LSHIFT,
        43 => sc::BACKSLASH,
        44 => sc::Z,
        45 => sc::X,
        46 => sc::C,
        47 => sc::V,
        48 => sc::B,
        49 => sc::N,
        50 => sc::M,
        51 => sc::COMMA,
        52 => sc::PERIOD,
        53 => sc::SLASH,
        54 => sc::RSHIFT,
        55 => sc::KP_MULTIPLY,
        56 => sc::LALT,
        57 => sc::SPACE,
        58 => sc::CAPSLOCK,
        59..=68 => sc::F1 + (evdev - 59),
        69 => sc::NUMLOCKCLEAR,
        70 => sc::SCROLLLOCK,
        71 => sc::KP_7,
        72 => sc::KP_8,
        73 => sc::KP_9,
        74 => sc::KP_MINUS,
        75 => sc::KP_4,
        76 => sc::KP_5,
        77 => sc::KP_6,
        78 => sc::KP_PLUS,
        79 => sc::KP_1,
        80 => sc::KP_2,
        81 => sc::KP_3,
        82 => sc::KP_0,
        83 => sc::KP_PERIOD,
        86 => sc::NONUSBACKSLASH,
        87 => sc::F11,
        88 => sc::F12,
        96 => sc::KP_ENTER,
        97 => sc::RCTRL,
        98 => sc::KP_DIVIDE,
        99 => sc::PRINTSCREEN,
        100 => sc::RALT,
        102 => sc::HOME,
        103 => sc::UP,
        104 => sc::PAGEUP,
        105 => sc::LEFT,
        106 => sc::RIGHT,
        107 => sc::END,
        108 => sc::DOWN,
        109 => sc::PAGEDOWN,
        110 => sc::INSERT,
        111 => sc::DELETE,
        119 => sc::PAUSE,
        125 => sc::LGUI,
        126 => sc::RGUI,
        127 => sc::APPLICATION,
        _ => sc::UNKNOWN,
    }
}

/// SDL's keycode for a GDK keyval and the scancode of the key: the unshifted
/// character for one that has it, the scancode with the mask for one that has
/// not. Keys are reported without Shift applied, as SDL's own key events are.
pub fn keycode_from_keyval(keyval: u32, scancode: u32) -> u32 {
    let character = match keyval {
        // Latin-1 keyvals are the code points.
        0x20..=0x7e | 0xa0..=0xff => Some(keyval),
        // Unicode keyvals are the code point plus 0x01000000.
        0x0100_0100..=0x0110_ffff => Some(keyval - 0x0100_0000),
        0xff08 => return 0x08,
        0xff09 | 0xfe20 => return 0x09,
        0xff0d => return 0x0d,
        0xff1b => return 0x1b,
        0xffff => return 0x7f,
        _ => None,
    };
    match character.and_then(char::from_u32) {
        Some(c) => {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(one), None) => one as u32,
                _ => c as u32,
            }
        }
        None if scancode != sc::UNKNOWN => scancode | SCANCODE_MASK,
        None => 0,
    }
}

/// SDL's modifier bits for GDK's state, `GdkModifierType`, as it was before
/// this event. A modifier's own key adds or removes itself, as SDL reports
/// the state after the event.
///
/// GDK does not say which side a modifier is on, so the left is reported.
pub fn modifiers(state: u32, scancode: u32, down: bool) -> u16 {
    const SHIFT: u32 = 1 << 0;
    const LOCK: u32 = 1 << 1;
    const CONTROL: u32 = 1 << 2;
    const ALT: u32 = 1 << 3;
    const NUM: u32 = 1 << 4;
    const SUPER: u32 = 1 << 26;
    const META: u32 = 1 << 28;
    let mut bits = 0;
    for (gdk, sdl) in [
        (SHIFT, keymod::LSHIFT),
        (LOCK, keymod::CAPS),
        (CONTROL, keymod::LCTRL),
        (ALT, keymod::LALT),
        (NUM, keymod::NUM),
        (SUPER | META, keymod::LGUI),
    ] {
        if state & gdk != 0 {
            bits |= sdl;
        }
    }
    let own = match scancode {
        sc::LSHIFT | sc::RSHIFT => keymod::SHIFT,
        sc::LCTRL | sc::RCTRL => keymod::CTRL,
        sc::LALT | sc::RALT => keymod::ALT,
        sc::LGUI | sc::RGUI => keymod::GUI,
        _ => 0,
    };
    match down {
        true => bits | (own & side(scancode)),
        false => bits & !own,
    }
}

/// The one bit of a modifier group a key is.
fn side(scancode: u32) -> u16 {
    match scancode {
        sc::LSHIFT => keymod::LSHIFT,
        sc::RSHIFT => keymod::RSHIFT,
        sc::LCTRL => keymod::LCTRL,
        sc::RCTRL => keymod::RCTRL,
        sc::LALT => keymod::LALT,
        sc::RALT => keymod::RALT,
        sc::LGUI => keymod::LGUI,
        sc::RGUI => keymod::RGUI,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losing_focus_releases_every_held_key_once() {
        let released = release_all(&[(30 + 8, 0x61), (50 + 8, 0x6d)]);
        assert_eq!(released.len(), 2);
        for (input, scancode) in released.iter().zip([sc::A, sc::M]) {
            let Input::Key { scancode: got, down, repeat, .. } = input else { panic!("not a key") };
            assert_eq!((*got, *down, *repeat), (scancode, false, false));
        }
        assert!(release_all(&[]).is_empty());
    }

    #[test]
    fn letters_digits_and_editing_keys_map_from_evdev() {
        // GDK keycodes are evdev + 8: KEY_A is 30, KEY_1 is 2, KEY_0 is 11.
        assert_eq!(scancode_from_gdk(30 + 8), sc::A);
        assert_eq!(scancode_from_gdk(50 + 8), sc::M);
        assert_eq!(scancode_from_gdk(2 + 8), sc::KEY_1);
        assert_eq!(scancode_from_gdk(10 + 8), sc::KEY_9);
        assert_eq!(scancode_from_gdk(11 + 8), sc::KEY_0);
        assert_eq!(scancode_from_gdk(28 + 8), sc::RETURN);
        assert_eq!(scancode_from_gdk(14 + 8), sc::BACKSPACE);
        assert_eq!(scancode_from_gdk(57 + 8), sc::SPACE);
        assert_eq!(scancode_from_gdk(59 + 8), sc::F1);
        assert_eq!(scancode_from_gdk(68 + 8), sc::F10);
        assert_eq!(scancode_from_gdk(88 + 8), sc::F12);
        assert_eq!(scancode_from_gdk(103 + 8), sc::UP);
        assert_eq!(scancode_from_gdk(108 + 8), sc::DOWN);
        assert_eq!(scancode_from_gdk(111 + 8), sc::DELETE);
        assert_eq!(scancode_from_gdk(82 + 8), sc::KP_0);
        assert_eq!(scancode_from_gdk(125 + 8), sc::LGUI);
    }

    #[test]
    fn a_key_not_in_the_table_is_unknown_and_so_is_a_keycode_below_eight() {
        assert_eq!(scancode_from_gdk(7), sc::UNKNOWN);
        assert_eq!(scancode_from_gdk(0), sc::UNKNOWN);
        assert_eq!(scancode_from_gdk(84 + 8), sc::UNKNOWN);
        assert_eq!(scancode_from_gdk(9999), sc::UNKNOWN);
    }

    #[test]
    fn every_letter_has_its_own_scancode() {
        let mut seen: Vec<u32> = (0..256)
            .map(scancode_from_gdk)
            .filter(|s| *s != 0)
            .collect();
        let total = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), total, "two keys share a scancode");
    }

    #[test]
    fn a_printable_key_is_its_unshifted_character() {
        assert_eq!(keycode_from_keyval(0x61, sc::A), 'a' as u32);
        assert_eq!(
            keycode_from_keyval(0x41, sc::A),
            'a' as u32,
            "Shift is not applied"
        );
        assert_eq!(keycode_from_keyval(0x20, sc::SPACE), 0x20);
        assert_eq!(keycode_from_keyval(0x31, sc::KEY_1), '1' as u32);
        assert_eq!(keycode_from_keyval(0xe9, sc::UNKNOWN), 0xe9);
        assert_eq!(keycode_from_keyval(0x0100_0000 + 0x416, sc::UNKNOWN), 0x436);
    }

    #[test]
    fn keys_with_a_control_character_and_keys_with_none() {
        assert_eq!(keycode_from_keyval(0xff0d, sc::RETURN), 13);
        assert_eq!(keycode_from_keyval(0xff08, sc::BACKSPACE), 8);
        assert_eq!(keycode_from_keyval(0xff09, sc::TAB), 9);
        assert_eq!(keycode_from_keyval(0xff1b, sc::ESCAPE), 27);
        assert_eq!(keycode_from_keyval(0xffff, sc::DELETE), 0x7f);
        // Left arrow: no character, so its scancode behind the mask.
        assert_eq!(keycode_from_keyval(0xff51, sc::LEFT), sc::LEFT | (1 << 30));
        assert_eq!(keycode_from_keyval(0xff51, sc::UNKNOWN), 0);
    }

    #[test]
    fn modifier_state_maps_and_a_modifier_key_reports_itself() {
        assert_eq!(modifiers(0, sc::A, true), 0);
        assert_eq!(modifiers(1, sc::A, true), keymod::LSHIFT);
        assert_eq!(
            modifiers(1 << 2 | 1 << 3, sc::A, true),
            keymod::LCTRL | keymod::LALT
        );
        assert_eq!(
            modifiers(1 << 1 | 1 << 4, sc::A, true),
            keymod::CAPS | keymod::NUM
        );
        assert_eq!(modifiers(1 << 26, sc::A, true), keymod::LGUI);
        // Pressing right Shift: the state is from before, and SDL's is after.
        assert_eq!(modifiers(0, sc::RSHIFT, true), keymod::RSHIFT);
        // Letting go of the only Shift held leaves none.
        assert_eq!(modifiers(1, sc::LSHIFT, false), 0);
        assert_eq!(modifiers(1 | 1 << 2, sc::LSHIFT, false), keymod::LCTRL);
    }
}
