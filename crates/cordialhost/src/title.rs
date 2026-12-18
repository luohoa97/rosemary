//! What the host window says and how much titlebar it shows.
//!
//! The values are the ones Cordial's launcher uses for its own window
//! (`cordial-protocol::TitleBar`, `cordial_runtime::window_title`), so a user's
//! choice carries over; this is a copy of the three lines that matter, kept
//! here because this tree cannot depend on that one.

/// The `xdg_toplevel` app id, which GNOME Shell and the desktop portals match
/// to a desktop entry. Cordial's own window carries the same one.
pub const APP_ID: &str = "Cordial";

/// `CORDIAL_TITLE_BAR`: `compact` or `hidden`; anything else is the default.
pub const TITLE_BAR_ENV: &str = "CORDIAL_TITLE_BAR";

/// `CORDIAL_WINDOW_TITLE`: the whole title, for a launcher that knows
/// its own version. Without it the title carries none: this tree's version is
/// Rosemary's, and a window headed "Cordial 0.5.0" told a user running
/// Cordial 0.35.0 the wrong build.
pub const TITLE_ENV: &str = "CORDIAL_WINDOW_TITLE";

/// What the window says when the launcher did not say: no version, because the
/// only one known here is Rosemary's own.
const FALLBACK_TITLE: &str = "Cordial (rosemary)";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TitleBar {
    #[default]
    Default,
    Compact,
    /// No header bar: the whole window is canvas.
    Hidden,
}

impl TitleBar {
    pub fn from_env() -> Self {
        Self::parse(std::env::var(TITLE_BAR_ENV).ok().as_deref())
    }

    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("compact") => Self::Compact,
            Some("hidden") => Self::Hidden,
            _ => Self::Default,
        }
    }

    /// Whether the header bar shows. Not under a full-screen game, and not
    /// ever when the user hid it.
    pub const fn revealed(self, fullscreen: bool) -> bool {
        match self {
            Self::Hidden => false,
            Self::Default | Self::Compact => !fullscreen,
        }
    }
}

/// The window's title: the launcher's, or `Cordial (rosemary)`.
pub fn window_title() -> String {
    title_from(std::env::var(TITLE_ENV).ok().as_deref())
}

fn title_from(override_: Option<&str>) -> String {
    match override_.filter(|title| !title.is_empty()) {
        Some(title) => title.to_owned(),
        None => FALLBACK_TITLE.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_bar_choices_are_the_launchers_spellings() {
        assert_eq!(TitleBar::parse(None), TitleBar::Default);
        assert_eq!(TitleBar::parse(Some("compact")), TitleBar::Compact);
        assert_eq!(TitleBar::parse(Some("hidden")), TitleBar::Hidden);
        assert_eq!(TitleBar::parse(Some("Hidden")), TitleBar::Default);
    }

    #[test]
    fn a_hidden_bar_stays_hidden_and_the_others_give_way_to_full_screen() {
        assert!(!TitleBar::Hidden.revealed(false));
        assert!(TitleBar::Default.revealed(false));
        assert!(!TitleBar::Compact.revealed(true));
    }

    #[test]
    fn the_title_names_rosemary_unless_the_launcher_says_otherwise() {
        let title = title_from(None);
        assert_eq!(title, "Cordial (rosemary)");
        assert!(
            !title.contains(env!("CARGO_PKG_VERSION")),
            "Rosemary's own version is not the build the user is running"
        );
        assert_eq!(title_from(Some("")), title);
        assert_eq!(
            title_from(Some("Cordial 1.2.3 (rosemary)")),
            "Cordial 1.2.3 (rosemary)"
        );
    }
}
