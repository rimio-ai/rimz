//! The host's image permit, alone in its file.

/// The room host's leave for one paint pass to take a pixel slot and write kitty
/// graphics. Every exit that does either requires one, except pane-local Zellij
/// cleanup in [`super::CursorResidency::clear_pane_local`] (Zellij image ids are
/// per pane, so an unpermitted exit must still delete its own placements); a
/// pass mints it, and nothing stores it. It has this file to itself so that no
/// sibling can name its private field: `cargo xtask invariants` holds the rest
/// of the boundary.
pub(in crate::sidebar_pane) struct ImagePermit(());

impl ImagePermit {
    /// The host's grant, for a pane on a client's screen or a jump landing on it.
    /// `cargo xtask invariants` admits this call only in the app's permit mint.
    pub(in crate::sidebar_pane) fn grant_by_host() -> Self {
        Self(())
    }

    /// For painter and pixel unit tests and the scenario player (both live
    /// playback on the contributor's terminal and headless `--pixel auto`
    /// capture into its disposable slot pool).
    #[cfg(any(test, feature = "testkit"))]
    pub(in crate::sidebar_pane) const fn for_test() -> Self {
        Self(())
    }
}
