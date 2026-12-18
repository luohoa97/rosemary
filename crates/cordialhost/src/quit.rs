//! Who ends the program when the user quits it from the host.
//!
//! Roblox's desktop client answers every quit it is asked for -- `-terminate:`
//! from Cmd+Q, `-performClose:`/`-windowShouldClose:` from a close button --
//! with its own "are you sure you want to leave" popup. Asked through the
//! guest, the header bar's close button and Ctrl+Q both brought that popup up
//! instead of quitting. Cordial's Android runtime never asks its engine:
//! closing the window ends the pump, and the engine is told it is stopping.
//! This is the same rule here: a quit the user makes at the host is the
//! host's, and the program is told it is terminating rather than asked.
//!
//! Pure, so that the chords can be tested without a display.

/// `ROSEMARY_HOST_QUIT`: `guest` hands host quit gestures to the program as
/// before, for comparing the two.
pub const QUIT_ENV: &str = "ROSEMARY_HOST_QUIT";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitMode {
    /// The host ends the program without asking it.
    Host,
    /// The program is asked, and may show its own popup.
    Guest,
}

impl QuitMode {
    /// An unset or empty value is the default; an unrecognised one is too,
    /// with a warning.
    pub fn parse(value: Option<&str>) -> QuitMode {
        match value.map(str::trim) {
            None | Some("") | Some("host") => QuitMode::Host,
            Some("guest") => QuitMode::Guest,
            Some(other) => {
                eprintln!("rosemary: host: {QUIT_ENV}={other} is not recognised; using host");
                QuitMode::Host
            }
        }
    }

    pub fn current() -> QuitMode {
        static MODE: std::sync::OnceLock<QuitMode> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| QuitMode::parse(std::env::var(QUIT_ENV).ok().as_deref()))
    }
}

/// GDK modifier bits.
mod gdk {
    pub const SHIFT: u32 = 1 << 0;
    pub const CONTROL: u32 = 1 << 2;
    pub const ALT: u32 = 1 << 3;
    pub const SUPER: u32 = 1 << 26;
    pub const HYPER: u32 = 1 << 27;
    pub const META: u32 = 1 << 28;
}

/// The host's own quit chord in a GTK key press: Ctrl+Q and nothing else held
/// but the locks.
///
/// Ctrl+W is deliberately not one. Control is crouch or sprint in many games
/// and W is forward, so a host that closed on Ctrl+W would end a session in
/// the middle of play; the guest's Cmd+W is handled on the program's side.
pub fn is_quit_chord(keyval: u32, state: u32) -> bool {
    const Q: u32 = 0x071;
    let others = gdk::SHIFT | gdk::ALT | gdk::SUPER | gdk::HYPER | gdk::META;
    keyval == Q && state & gdk::CONTROL != 0 && state & others == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_the_hosts_unless_the_guest_is_asked_for() {
        assert_eq!(QuitMode::parse(None), QuitMode::Host);
        assert_eq!(QuitMode::parse(Some("")), QuitMode::Host);
        assert_eq!(QuitMode::parse(Some("host")), QuitMode::Host);
        assert_eq!(QuitMode::parse(Some(" guest ")), QuitMode::Guest);
        assert_eq!(QuitMode::parse(Some("nonsense")), QuitMode::Host);
    }

    #[test]
    fn control_q_quits_and_nothing_near_it_does() {
        const LOCK: u32 = 1 << 1;
        const NUM: u32 = 1 << 4;
        assert!(is_quit_chord(0x71, gdk::CONTROL));
        assert!(is_quit_chord(0x71, gdk::CONTROL | LOCK | NUM));
        assert!(!is_quit_chord(0x71, 0), "a bare Q is the game's");
        assert!(!is_quit_chord(0x51, gdk::CONTROL | gdk::SHIFT));
        assert!(!is_quit_chord(0x71, gdk::CONTROL | gdk::ALT));
        assert!(!is_quit_chord(0x71, gdk::CONTROL | gdk::SUPER));
        assert!(!is_quit_chord(0x77, gdk::CONTROL), "Ctrl+W is the game's");
    }
}
