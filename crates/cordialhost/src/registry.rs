//! Which host window holds which of the program's windows.
//!
//! Lives here rather than in `rosemary`, whose own tests need libcurl to
//! link, so that these can run where there is no display.
//!
//! Pure bookkeeping, with no GTK or SDL in it, so that the rules can be tested
//! without a display: what an adopted window gets, what a remade one keeps,
//! when a host window goes, and what its close button means.
//!
//! The program's window is named by its SDL window's address and a host window
//! by a number of its own, because the address is reused by SDL and the
//! program's window is replaced by another one when it is remade.

use crate::quit::QuitMode;

/// An SDL window, by address.
pub type Key = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostId(u64);

#[derive(Debug)]
struct Entry {
    id: HostId,
    /// The program's window in it, or `None` while the window has none: the
    /// first one before the program has made any, and the last one after the
    /// program has closed all of them.
    sdl: Option<Key>,
    /// Whether a pump has seen `sdl` live. A window is in the host before the
    /// program's own table lists it, and is not gone for being missing from
    /// that table at that moment.
    seen: bool,
    /// The window the game's title belongs to: the first, which is made for
    /// the program and not for one of its windows.
    game: bool,
}

#[derive(Debug, Default)]
pub struct Registry {
    entries: Vec<Entry>,
    next: u64,
}

/// What a window that is to be adopted gets.
#[derive(Debug, PartialEq, Eq)]
pub enum Slot {
    /// A host window with nothing in it.
    Reuse(HostId),
    /// The game's host window, which still holds the program window `.1`: a
    /// new titled window takes its place there. A teleport makes the next
    /// game window before it closes the last, so the host is occupied when
    /// the new one asks, and a window of its own for it was a second
    /// toplevel beside the first, with the input on neither.
    Take(HostId, Key),
    /// There is no game host window: make one.
    Create,
}

/// What a host window's close button asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Close {
    /// Ask the program to close its window, which decides.
    Ask(Key),
    /// There is nothing of the program's in it, and other windows remain.
    Destroy,
    /// There is nothing of the program's in it, and nothing else remains.
    Exit,
    /// The game's own window, under [`QuitMode::Host`]: the host ends the
    /// program without asking it, because asking is what brings up Roblox's
    /// leave-confirmation popup (`crate::quit`).
    Quit,
}

/// What a turn of the pump found changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reaped {
    /// Windows that lost their program window, which are to let go of what
    /// they held of it.
    pub emptied: Vec<HostId>,
    /// Windows to be destroyed: emptied, and not the last.
    pub destroy: Vec<HostId>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a host window with nothing in it. `game` is the first, which
    /// carries the game's title.
    pub fn add_host(&mut self, game: bool) -> HostId {
        let id = HostId(self.next);
        self.next += 1;
        self.entries.push(Entry {
            id,
            sdl: None,
            seen: false,
            game,
        });
        id
    }

    /// Where a new window goes: an empty host window if there is one, which
    /// is the first window's, waiting; failing that the game's, taken over
    /// from the window in it. One host window per process.
    pub fn plan_adopt(&self) -> Slot {
        if let Some(entry) = self.entries.iter().find(|entry| entry.sdl.is_none()) {
            return Slot::Reuse(entry.id);
        }
        self.entries
            .iter()
            .find(|entry| entry.game)
            .and_then(|entry| entry.sdl.map(|old| Slot::Take(entry.id, old)))
            .unwrap_or(Slot::Create)
    }

    pub fn bind(&mut self, id: HostId, sdl: Key) {
        if let Some(entry) = self.entry_mut(id) {
            entry.sdl = Some(sdl);
            entry.seen = false;
        }
    }

    pub fn host_of(&self, sdl: Key) -> Option<HostId> {
        self.entries
            .iter()
            .find(|entry| entry.sdl == Some(sdl))
            .map(|entry| entry.id)
    }

    /// `new` is `old`'s window now: the same host window, which does not
    /// notice. `None` when `old` was nobody's.
    pub fn replace(&mut self, old: Key, new: Key) -> Option<HostId> {
        let id = self.host_of(old)?;
        self.bind(id, new);
        Some(id)
    }

    /// Whether the window's title is the program's to set. The game's is the
    /// launcher's, which names the build; the program's other windows say what
    /// they are.
    pub fn follows_program_title(&self, id: HostId) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| !entry.game)
    }

    /// The window a dialog is shown over: the game's, while there is one.
    pub fn preferred(&self) -> Option<HostId> {
        self.entries
            .iter()
            .find(|entry| entry.game)
            .or(self.entries.first())
            .map(|entry| entry.id)
    }

    /// Take stock of the program's windows, `live`.
    ///
    /// A host window whose program window has gone is emptied, and destroyed
    /// unless it is the last: a program that closes every window and makes
    /// another later has a window to make it in, and the user has one to look
    /// at and to close.
    pub fn reap(&mut self, live: &[Key]) -> Reaped {
        let mut reaped = Reaped::default();
        for entry in &mut self.entries {
            let Some(sdl) = entry.sdl else { continue };
            if live.contains(&sdl) {
                entry.seen = true;
            } else if entry.seen {
                entry.sdl = None;
                entry.seen = false;
                reaped.emptied.push(entry.id);
            }
        }
        let occupied = self.entries.iter().any(|entry| entry.sdl.is_some());
        // The one that stays, when none is occupied: the game's, which is
        // where the program's next window goes and what the title belongs to.
        let keep = self
            .entries
            .iter()
            .find(|entry| entry.game)
            .or(self.entries.first())
            .map(|entry| entry.id);
        for entry in &self.entries {
            if entry.sdl.is_none() && (occupied || Some(entry.id) != keep) {
                reaped.destroy.push(entry.id);
            }
        }
        self.entries
            .retain(|entry| !reaped.destroy.contains(&entry.id));
        reaped
    }

    /// What the window's close button asks for. Only the game's window quits
    /// from the host: another titled window is one of the program's own,
    /// which it closes as it likes.
    pub fn close(&self, id: HostId, mode: QuitMode) -> Option<Close> {
        let entry = self.entries.iter().find(|entry| entry.id == id)?;
        Some(match entry.sdl {
            Some(_) if entry.game && mode == QuitMode::Host => Close::Quit,
            Some(sdl) => Close::Ask(sdl),
            None if self.entries.len() > 1 => Close::Destroy,
            None => Close::Exit,
        })
    }

    pub fn remove(&mut self, id: HostId) {
        self.entries.retain(|entry| entry.id != id);
    }

    fn entry_mut(&mut self, id: HostId) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|entry| entry.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Key = 0xa000;
    const B: Key = 0xb000;
    const C: Key = 0xc000;

    /// The host window `open_host` makes, with the program's first window in
    /// it, which a pump has seen.
    fn with_game() -> (Registry, HostId) {
        let mut registry = Registry::new();
        let game = registry.add_host(true);
        assert_eq!(registry.plan_adopt(), Slot::Reuse(game));
        registry.bind(game, A);
        registry.reap(&[A]);
        (registry, game)
    }

    #[test]
    fn the_first_window_goes_in_the_host_that_was_waiting_and_the_next_takes_its_place() {
        let (mut registry, game) = with_game();
        assert_eq!(registry.host_of(A), Some(game));
        assert_eq!(registry.plan_adopt(), Slot::Take(game, A));
        assert_eq!(registry.replace(A, B), Some(game));
        assert_eq!(registry.host_of(B), Some(game));
        assert_eq!(registry.host_of(A), None);
    }

    #[test]
    fn a_registry_with_no_game_host_makes_one() {
        let mut registry = Registry::new();
        assert_eq!(registry.plan_adopt(), Slot::Create);
        let other = registry.add_host(false);
        registry.bind(other, A);
        assert_eq!(registry.plan_adopt(), Slot::Create);
    }

    #[test]
    fn a_remade_window_keeps_its_host() {
        let (mut registry, game) = with_game();
        assert_eq!(registry.replace(A, B), Some(game));
        assert_eq!(registry.host_of(A), None, "the old window is nobody's");
        assert_eq!(registry.host_of(B), Some(game));
        assert_eq!(registry.plan_adopt(), Slot::Take(game, B));
    }

    #[test]
    fn a_window_nobody_holds_is_not_replaced() {
        let (mut registry, _) = with_game();
        assert_eq!(registry.replace(C, B), None);
    }

    #[test]
    fn a_remade_window_is_not_gone_while_the_program_has_not_listed_it() {
        // The host takes the replacement before the program's table has it.
        let (mut registry, game) = with_game();
        registry.replace(A, B);
        let reaped = registry.reap(&[]);
        assert_eq!(reaped, Reaped::default());
        assert_eq!(registry.host_of(B), Some(game));
        // Listed, then gone: that is a closed window.
        registry.reap(&[B]);
        assert_eq!(registry.reap(&[]).emptied, vec![game]);
    }

    #[test]
    fn the_old_window_going_after_a_remake_does_not_empty_the_host() {
        let (mut registry, game) = with_game();
        registry.replace(A, B);
        let reaped = registry.reap(&[B]);
        assert_eq!(reaped, Reaped::default());
        assert_eq!(registry.host_of(B), Some(game));
    }

    #[test]
    fn closing_a_second_window_destroys_its_host_and_leaves_the_first() {
        let (mut registry, game) = with_game();
        let second = registry.add_host(false);
        registry.bind(second, B);
        registry.reap(&[A, B]);
        let reaped = registry.reap(&[A]);
        assert_eq!(reaped.emptied, vec![second]);
        assert_eq!(reaped.destroy, vec![second]);
        assert_eq!(registry.host_of(A), Some(game));
        assert_eq!(registry.close(game, QuitMode::Guest), Some(Close::Ask(A)));
        assert_eq!(registry.close(second, QuitMode::Guest), None, "it is gone");
    }

    #[test]
    fn the_first_host_going_first_leaves_the_second_and_a_titled_one() {
        let (mut registry, game) = with_game();
        let second = registry.add_host(false);
        registry.bind(second, B);
        registry.reap(&[A, B]);
        let reaped = registry.reap(&[B]);
        assert_eq!(reaped.destroy, vec![game]);
        assert_eq!(registry.close(second, QuitMode::Guest), Some(Close::Ask(B)));
    }

    #[test]
    fn the_last_host_window_stays_empty_and_closing_it_ends_the_program() {
        let (mut registry, game) = with_game();
        let reaped = registry.reap(&[]);
        assert_eq!(reaped.emptied, vec![game]);
        assert!(reaped.destroy.is_empty(), "something is left to look at");
        assert_eq!(registry.close(game, QuitMode::Guest), Some(Close::Exit));
        // The program's next window goes in it.
        assert_eq!(registry.plan_adopt(), Slot::Reuse(game));
    }

    #[test]
    fn closing_an_empty_window_while_others_remain_only_destroys_it() {
        let mut registry = Registry::new();
        let game = registry.add_host(true);
        let second = registry.add_host(false);
        assert_eq!(registry.close(game, QuitMode::Guest), Some(Close::Destroy));
        registry.remove(game);
        assert_eq!(registry.close(second, QuitMode::Guest), Some(Close::Exit));
    }

    #[test]
    fn when_every_window_goes_at_once_the_game_s_is_the_one_that_stays() {
        let (mut registry, game) = with_game();
        let second = registry.add_host(false);
        registry.bind(second, B);
        registry.reap(&[A, B]);
        let reaped = registry.reap(&[]);
        assert_eq!(reaped.destroy, vec![second]);
        assert_eq!(registry.close(game, QuitMode::Guest), Some(Close::Exit));
    }

    #[test]
    fn the_games_close_button_quits_from_the_host_and_asks_nothing() {
        let (mut registry, game) = with_game();
        let second = registry.add_host(false);
        registry.bind(second, B);
        assert_eq!(registry.close(game, QuitMode::Host), Some(Close::Quit));
        assert_eq!(
            registry.close(second, QuitMode::Host),
            Some(Close::Ask(B)),
            "the program's other windows are still its own to close"
        );
        assert_eq!(
            Registry::new().close(game, QuitMode::Host),
            None,
            "no such window"
        );
    }

    #[test]
    fn an_empty_games_window_still_exits_under_the_host() {
        let (mut registry, game) = with_game();
        registry.reap(&[]);
        assert_eq!(registry.close(game, QuitMode::Host), Some(Close::Exit));
    }

    #[test]
    fn each_close_button_asks_only_its_own_window() {
        let (mut registry, game) = with_game();
        let second = registry.add_host(false);
        registry.bind(second, B);
        assert_eq!(registry.close(game, QuitMode::Guest), Some(Close::Ask(A)));
        assert_eq!(registry.close(second, QuitMode::Guest), Some(Close::Ask(B)));
    }

    #[test]
    fn only_the_games_window_keeps_the_launchers_title() {
        let (mut registry, game) = with_game();
        let second = registry.add_host(false);
        assert!(!registry.follows_program_title(game));
        assert!(registry.follows_program_title(second));
    }

    #[test]
    fn a_dialog_goes_over_the_game_s_window_while_it_exists() {
        let (mut registry, game) = with_game();
        let second = registry.add_host(false);
        assert_eq!(registry.preferred(), Some(game));
        registry.remove(game);
        assert_eq!(registry.preferred(), Some(second));
        registry.remove(second);
        assert_eq!(registry.preferred(), None);
    }
}
