//! The client-view selection model: an identity-keyed highlight over a derived baseline,
//! the transient motion/click browse layer above it, the key/mouse handlers that
//! act on it, and the typed effects they return to the serve loop.

use crate::diag::record::SidebarKeyAction;
use crate::ids::PaneId;
use crate::mux::WidthAdjust;
use crate::store::snapshot::{SidebarRow, SidebarSnapshot, lead_unread_row, triage_key};

use crate::sidebar_pane::render::{
    BodyFilter, Browse, DashboardTab, DelegationPages, DelegationPin, EntryCursor, HitTarget,
    PaneNotice, PaneRefusal, UiState, ViewState, ViewportIntent, active_dashboard_tab,
    dashboard_has_tab, dashboard_rail, dashboard_tab_of_kind, dashboard_tabbed,
    selected_agent_kind, selected_sub_provider,
};
use crate::sidebar_pane::view::{BodyLens, VisibleRoster};

use crate::sidebar_pane::commands::{CardDirection, CardRequest};

use super::input::KeyAction;

/// Content lines a wheel tick moves the viewport — about one card line-group
/// per notch, so a flick traverses cards rather than crawling line by line.
const SCROLL_STEP: usize = 3;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct InputOutcome {
    pub(super) redraw: bool,
    pub(super) effects: Vec<InputEffect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InputEffect {
    /// Fire the one-way focus command. Mouse input pairs it with a browse pick;
    /// key jumps leave the highlight derived until the baseline catches up.
    Focus(PaneId),
    /// Focus the pane `q` returns to: a pane the user was in, not a card act, so the
    /// worker asks the hosting lookup nothing about it.
    Return(PaneId),
    /// Dispatch one resize step. Resize wakeups own repaint and persistence.
    Width(WidthAdjust),
    Reload,
    DismissAlert,
    /// Write the durable receipt in the loop, which owns runtime paths.
    MarkRead(String),
    MarkUnread(String),
    MarkAllRead,
    /// Persist and broadcast the shared cockpit lens from the loop, which owns
    /// the room runtime paths.
    SyncFilter(BodyLens),
    CardReply(
        std::sync::Arc<super::card_commands::CardInput>,
        crate::sidebar_pane::CardReply,
    ),
    /// Run `rimz sidebar close --pane` for this card's pane on a worker.
    Close(PaneId),
    /// Run `rimz agents resume <id>` for a paneless reopenable child on a worker.
    ReopenSubAgent(String),
    /// Open the palette popup: `action` names the failure chip/record, `args`
    /// picks its mode, `from_pane` the card it starts on. The loop adds the
    /// room and the tmux client.
    Palette {
        action: SidebarKeyAction,
        args: Vec<String>,
        from_pane: Option<PaneId>,
    },
    /// Write the configured, unpinned room width target and broadcast it.
    WidthReset,
    /// Clear the pane before the input's paint, so every cell repaints.
    Repaint,
}

impl InputOutcome {
    pub(super) fn redraw() -> Self {
        Self {
            redraw: true,
            ..Self::default()
        }
    }

    fn focus(pane: PaneId) -> Self {
        Self {
            effects: vec![InputEffect::Focus(pane)],
            ..Self::default()
        }
    }

    fn width(width: WidthAdjust) -> Self {
        Self {
            effects: vec![InputEffect::Width(width)],
            ..Self::default()
        }
    }

    fn dismiss() -> Self {
        Self {
            redraw: true,
            effects: vec![InputEffect::DismissAlert],
        }
    }

    /// Mark the selected row read / unread. No redraw here: the loop clears the
    /// row and repaints once after the durable write, so the frame never
    /// flashes the pre-clear state first.
    fn mark_read(row_id: String) -> Self {
        Self {
            effects: vec![InputEffect::MarkRead(row_id)],
            ..Self::default()
        }
    }

    fn mark_unread(row_id: String) -> Self {
        Self {
            effects: vec![InputEffect::MarkUnread(row_id)],
            ..Self::default()
        }
    }

    fn mark_all_read() -> Self {
        Self {
            effects: vec![InputEffect::MarkAllRead],
            ..Self::default()
        }
    }

    fn sync_filter(filter: BodyLens) -> Self {
        Self {
            redraw: true,
            effects: vec![InputEffect::SyncFilter(filter)],
        }
    }
}

/// Step the inbox triage list `forward` or backward from the current selection and focus its attention pane: the `n`/`N` walk through rows that need you in the visible roster, oldest episode first. A walk with nothing to triage does nothing.
fn inbox_jump(ui: &mut ViewState, snapshot: &SidebarSnapshot, forward: bool) -> InputOutcome {
    let roster = ui.visible_roster(snapshot);
    if let Some(index) = step_attention_in(&roster, ui.selected_index, forward)
        && let Some(pane) = roster.row(index).and_then(|row| row.attention_pane())
    {
        return InputOutcome::focus(pane.clone());
    }
    InputOutcome::default()
}

#[derive(Clone, Copy)]
enum End {
    Top,
    Bottom,
}

/// Move the browse pick to the first or last visible row — the `gg`/`G` Vim
/// jump. Selection only, no focus, over the same filtered row universe ordinary
/// selection walks. A no-op when already there or the body is empty.
fn select_end_row(ui: &mut ViewState, snapshot: &SidebarSnapshot, end: End) -> InputOutcome {
    let roster = ui.visible_roster(snapshot);
    let len = roster.len();
    if len == 0 {
        return InputOutcome::default();
    }
    let target = match end {
        End::Top => 0,
        End::Bottom => len - 1,
    };
    select_to_index_in(ui, &roster, target)
}

fn select_to_index(ui: &mut ViewState, snapshot: &SidebarSnapshot, target: usize) -> InputOutcome {
    let roster = ui.visible_roster(snapshot);
    select_to_index_in(ui, &roster, target)
}

fn select_to_index_in(
    ui: &mut ViewState,
    roster: &VisibleRoster<'_>,
    target: usize,
) -> InputOutcome {
    let len = roster.len();
    if len == 0 {
        return InputOutcome::default();
    }
    let target = target.min(len - 1);
    if ui.selected_index == Some(target) {
        return InputOutcome::default();
    }
    select_row_in(ui, roster, target);
    begin_or_continue_browse(ui);
    InputOutcome::redraw()
}

/// Move the browse pick directly to one visible roster ordinal without
/// stepping through nested card entries.
#[cfg(feature = "testkit")]
pub(super) fn select_visible_row(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    target: usize,
) -> InputOutcome {
    let roster = ui.visible_roster(snapshot);
    let len = roster.len();
    if len == 0 {
        return InputOutcome::default();
    }
    let target = target.min(len - 1);
    if ui.selected_index == Some(target) && ui.entry_cursor.is_none() {
        return InputOutcome::default();
    }
    select_row_in(ui, &roster, target);
    begin_or_continue_browse(ui);
    InputOutcome::redraw()
}

#[derive(Clone, Copy)]
enum ScreenRow {
    Top,
    Middle,
    Bottom,
}

/// Select the first (`H`), middle (`M`) or last (`L`) row the last paint drew. The painted
/// row resolves through its id to the live roster; when that row has left it, the nearest
/// painted row inward that is still listed takes its place (below the middle first, then
/// above it), and with none left the key does nothing.
fn select_screen_row(
    view: &mut ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
    at: ScreenRow,
) -> InputOutcome {
    let Some((first, last)) = ui.interactions.visible_row_span() else {
        return InputOutcome::default();
    };
    let painted = ui.painted_roster.get(first..=last).unwrap_or_default();
    let roster = view.visible_roster(snapshot);
    let live = |id: &String| roster.ordinal_of_id(id);
    let target = match at {
        ScreenRow::Top => painted.iter().find_map(live),
        ScreenRow::Middle => {
            let (above, below) = painted.split_at(painted.len().saturating_sub(1) / 2);
            below
                .iter()
                .find_map(live)
                .or_else(|| above.iter().rev().find_map(live))
        }
        ScreenRow::Bottom => painted.iter().rev().find_map(live),
    };
    match target {
        Some(target) => select_to_index_in(view, &roster, target),
        None => InputOutcome::default(),
    }
}

/// Step the selection by one painted screenful, or half of one.
fn select_page(
    view: &mut ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
    down: bool,
    half: bool,
) -> InputOutcome {
    let Some(selected) = view.selected_index else {
        return select_to_index(view, snapshot, 0);
    };
    let Some((first, last)) = ui.interactions.visible_row_span() else {
        return InputOutcome::default();
    };
    let page = last.saturating_sub(first).saturating_add(1);
    let page = if half { page / 2 } else { page }.max(1);
    let target = if down {
        selected.saturating_add(page)
    } else {
        selected.saturating_sub(page)
    };
    select_to_index(view, snapshot, target)
}

pub(super) fn handle_key(
    action: KeyAction,
    view: &mut ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
) -> InputOutcome {
    let previous = view.entry_cursor.clone();
    let entry_step = matches!(action, KeyAction::Up | KeyAction::Down);
    let notice_cleared = !matches!(action, KeyAction::Cancel | KeyAction::CancelSearch)
        && view.notice.take().is_some();
    view.validate_entry_cursor(snapshot);
    if view.toggles.search_draft.is_some()
        || matches!(
            action,
            KeyAction::Search
                | KeyAction::WorktreeUp
                | KeyAction::WorktreeDown
                | KeyAction::Top
                | KeyAction::Bottom
                | KeyAction::PageUp
                | KeyAction::PageDown
                | KeyAction::HalfPageUp
                | KeyAction::HalfPageDown
                | KeyAction::ScreenTop
                | KeyAction::ScreenMiddle
                | KeyAction::ScreenBottom
                | KeyAction::Slot(_)
                | KeyAction::LastCard
                | KeyAction::SearchNext
                | KeyAction::SearchPrev
        )
    {
        view.entry_cursor = None;
    }
    let mut outcome = key_outcome(action, view, ui, snapshot);
    let entry_changed = previous != view.entry_cursor;
    if entry_changed && entry_step {
        view.request(ViewportIntent::EntryStep);
    }
    outcome.redraw |= entry_changed || notice_cleared;
    outcome
}

fn key_outcome(
    action: KeyAction,
    view: &mut ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
) -> InputOutcome {
    match action {
        KeyAction::Search => {
            view.toggles.search_draft = Some(
                view.toggles
                    .make_up_filter
                    .query
                    .clone()
                    .unwrap_or_default(),
            );
            select_first_search_match(view, snapshot);
            InputOutcome::redraw()
        }
        KeyAction::QueryChar(ch) => {
            if let Some(draft) = &mut view.toggles.search_draft {
                draft.push(ch);
                select_first_search_match(view, snapshot);
                return InputOutcome::redraw();
            }
            InputOutcome::default()
        }
        KeyAction::Backspace => {
            let Some(draft) = &mut view.toggles.search_draft else {
                return InputOutcome::default();
            };
            if draft.pop().is_none() {
                return finish_search(view, snapshot, false);
            }
            select_first_search_match(view, snapshot);
            InputOutcome::redraw()
        }
        KeyAction::CancelSearch if view.toggles.search_draft.take().is_some() => {
            // The committed lens never saw the draft, so it stands as it was.
            reconcile_selection(view, snapshot, None);
            anchor_selection(view, snapshot);
            InputOutcome::redraw()
        }
        KeyAction::CancelSearch | KeyAction::Cancel => {
            let mut lens = view.toggles.make_up_filter.clone();
            if lens.query.take().is_some() {
                set_make_up_filter(view, snapshot, lens);
                reconcile_selection(view, snapshot, None);
                return InputOutcome::sync_filter(view.toggles.make_up_filter.clone());
            }
            if view.notice.take().is_some() {
                return InputOutcome::redraw();
            }
            InputOutcome::dismiss()
        }
        KeyAction::WidthNarrower => InputOutcome::width(WidthAdjust::Narrower),
        KeyAction::WidthWider => InputOutcome::width(WidthAdjust::Wider),
        KeyAction::Reload => InputOutcome {
            effects: vec![InputEffect::Reload],
            ..InputOutcome::default()
        },
        KeyAction::Up if view.toggles.search_draft.is_none() => step_entry(view, snapshot, false),
        KeyAction::Down if view.toggles.search_draft.is_none() => step_entry(view, snapshot, true),
        KeyAction::Up => select_to_index(
            view,
            snapshot,
            view.selected_index
                .map_or(0, |index| index.saturating_sub(1)),
        ),
        KeyAction::Down => select_to_index(
            view,
            snapshot,
            view.selected_index
                .map_or(0, |index| index.saturating_add(1)),
        ),
        KeyAction::WorktreeUp => select_adjacent_worktree(view, snapshot, -1),
        KeyAction::WorktreeDown => select_adjacent_worktree(view, snapshot, 1),
        KeyAction::Top => select_end_row(view, snapshot, End::Top),
        KeyAction::Bottom => select_end_row(view, snapshot, End::Bottom),
        KeyAction::PageUp => select_page(view, ui, snapshot, false, false),
        KeyAction::PageDown => select_page(view, ui, snapshot, true, false),
        KeyAction::HalfPageUp => select_page(view, ui, snapshot, false, true),
        KeyAction::HalfPageDown => select_page(view, ui, snapshot, true, true),
        KeyAction::ScreenTop => select_screen_row(view, ui, snapshot, ScreenRow::Top),
        KeyAction::ScreenMiddle => select_screen_row(view, ui, snapshot, ScreenRow::Middle),
        KeyAction::ScreenBottom => select_screen_row(view, ui, snapshot, ScreenRow::Bottom),
        KeyAction::Enter => {
            if let Some(draft) = &view.toggles.search_draft {
                let pane = (!draft.is_empty())
                    .then(|| view.selected_pane.clone())
                    .flatten();
                let mut outcome = finish_search(view, snapshot, true);
                if let Some(pane) = pane {
                    outcome.effects.push(InputEffect::Focus(pane));
                }
                return outcome;
            }
            match view.entry_cursor.clone() {
                Some(EntryCursor::SubAgent(pane)) => return InputOutcome::focus(pane),
                Some(EntryCursor::ReopenSubAgent(id)) => {
                    return effect(InputEffect::ReopenSubAgent(id));
                }
                Some(EntryCursor::DelegationPage) => {
                    let Some(row_id) = view
                        .selected_index
                        .and_then(|index| view.visible_roster(snapshot).row(index))
                        .map(|row| row.id.clone())
                    else {
                        return InputOutcome::default();
                    };
                    let on_screen = ui.interactions.delegation_pager(&row_id);
                    let Some(pages) = on_screen.or_else(|| {
                        ui.cursor_pager
                            .as_ref()
                            .filter(|(row, _)| *row == row_id)
                            .map(|&(_, pages)| pages)
                    }) else {
                        return InputOutcome::default();
                    };
                    // A pager the wheel scrolled off screen comes back into view to show the page.
                    // The done pile ends its card, so the card's last line is the pager, or the
                    // last listed entry once that page lists the rest.
                    let intent = if on_screen.is_some() {
                        ViewportIntent::Hold
                    } else {
                        ViewportIntent::RevealCardEnd(row_id.clone())
                    };
                    page_delegation(view, snapshot, row_id, pages);
                    view.request(intent);
                    return InputOutcome::redraw();
                }
                None => {}
            }
            // Focus the current visible row without moving the highlight — it
            // follows once the derived baseline catches up.
            match view.selected_pane.clone() {
                Some(pane) if view.selected_index.is_some() => InputOutcome::focus(pane),
                _ => InputOutcome::default(),
            }
        }
        KeyAction::SearchNext => search_jump(view, snapshot, CardDirection::Next),
        KeyAction::SearchPrev => search_jump(view, snapshot, CardDirection::Prev),
        KeyAction::MarkToggle => match view
            .selected_index
            .and_then(|index| agent_row_mark_target_at(snapshot, view, index))
        {
            Some(target) if target.unread => InputOutcome::mark_read(target.row_id),
            Some(target) => InputOutcome::mark_unread(target.row_id),
            None => InputOutcome::default(),
        },
        KeyAction::MarkAllRead => InputOutcome::mark_all_read(),
        KeyAction::ToggleInactive => {
            toggle_inactive(view, snapshot);
            view.request(ViewportIntent::RevealInactive);
            InputOutcome::redraw()
        }
        KeyAction::FoldToggle => {
            let Some((row_id, open)) = view
                .selected_index
                .and_then(|index| view.delegation_open(snapshot, index))
            else {
                return InputOutcome::default();
            };
            set_delegation_open(view, snapshot, row_id, !open);
            view.request(ViewportIntent::Hold);
            InputOutcome::redraw()
        }
        KeyAction::FoldOpenAll => {
            let keys = snapshot
                .worktree_groups
                .iter()
                .map(|group| group.key.clone());
            let before = view.toggles.expanded_groups.len();
            view.toggles.expanded_groups.extend(keys);
            fold_groups(view, snapshot, before)
        }
        KeyAction::FoldCloseAll => {
            let before = view.toggles.expanded_groups.len();
            view.toggles.expanded_groups.clear();
            fold_groups(view, snapshot, before)
        }
        KeyAction::Help => {
            view.toggles.help_visible = true;
            InputOutcome::redraw()
        }
        KeyAction::Filter(filter) => {
            let changed = match filter {
                None => set_make_up_filter(view, snapshot, BodyLens::default()),
                Some(filter) => toggle_make_up_filter(view, snapshot, filter),
            };
            if changed {
                InputOutcome::sync_filter(view.toggles.make_up_filter.clone())
            } else {
                InputOutcome::default()
            }
        }
        KeyAction::Slot(n) => card_key(view, snapshot, CardRequest::Slot { n }),
        KeyAction::LastCard => card_key(view, snapshot, CardRequest::Last),
        KeyAction::NeedsYou => {
            card_key(view, snapshot, CardRequest::FilterNeedsYou { toggle: true })
        }
        KeyAction::TabPrev => cycle_dashboard_tab(view, snapshot, -1),
        KeyAction::TabNext => cycle_dashboard_tab(view, snapshot, 1),
        KeyAction::Close => match selected_row_pane(view) {
            Some(pane) => effect(InputEffect::Close(pane)),
            None => refuse(view, PaneRefusal::NoCardToClose),
        },
        KeyAction::Palette { action, args } => effect(InputEffect::Palette {
            action,
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            from_pane: selected_row_pane(view),
        }),
        KeyAction::PaneReturn => match ui.return_pane.take() {
            Some(pane) => effect(InputEffect::Return(pane)),
            None => refuse(view, PaneRefusal::NoWorkPaneHere),
        },
        KeyAction::WidthReset => effect(InputEffect::WidthReset),
        KeyAction::Redraw => InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Repaint],
        },
        KeyAction::Other => InputOutcome::default(),
    }
}

/// The highlighted card's pane, as `Enter` reads it.
fn selected_row_pane(view: &ViewState) -> Option<PaneId> {
    view.selected_index.and(view.selected_pane.clone())
}

fn effect(effect: InputEffect) -> InputOutcome {
    InputOutcome {
        effects: vec![effect],
        ..InputOutcome::default()
    }
}

/// Show `refusal` as the pane notice.
fn refuse(view: &mut ViewState, refusal: PaneRefusal) -> InputOutcome {
    view.notice = Some(PaneNotice::Refused(refusal));
    InputOutcome::redraw()
}

/// Run a room card request from an in-pane key: a refusal becomes the pane
/// notice.
fn card_key(
    view: &mut ViewState,
    snapshot: &SidebarSnapshot,
    request: CardRequest,
) -> InputOutcome {
    let (mut outcome, _reply, refusal) = super::card_commands::reduce(&request, view, snapshot);
    if let Some(refusal) = refusal {
        view.notice = Some(PaneNotice::Refused(refusal));
        outcome.redraw = true;
    }
    outcome
}

/// `n`/`N`: under a committed search, walk the filtered roster's cards and
/// focus; otherwise walk the inbox of rows that need you.
fn search_jump(
    view: &mut ViewState,
    snapshot: &SidebarSnapshot,
    direction: CardDirection,
) -> InputOutcome {
    if view.toggles.search_draft.is_none() && view.toggles.make_up_filter.query.is_some() {
        let walk = CardRequest::Walk {
            direction,
            worktree: false,
        };
        return card_key(view, snapshot, walk);
    }
    inbox_jump(view, snapshot, direction == CardDirection::Next)
}

/// Settle a fold or unfold of every group; `before` is the unfolded count.
fn fold_groups(view: &mut ViewState, snapshot: &SidebarSnapshot, before: usize) -> InputOutcome {
    if view.toggles.expanded_groups.len() == before {
        return InputOutcome::default();
    }
    anchor_selection(view, snapshot);
    view.request(ViewportIntent::Hold);
    InputOutcome::redraw()
}

fn select_first_search_match(ui: &mut ViewState, snapshot: &SidebarSnapshot) {
    let roster = ui.visible_roster(snapshot);
    select_row_in(ui, &roster, 0);
    ui.browse = None;
}

fn step_entry(view: &mut ViewState, snapshot: &SidebarSnapshot, down: bool) -> InputOutcome {
    let Some(index) = view.selected_index else {
        return select_to_index(view, snapshot, 0);
    };
    let stops = view.entry_stops(snapshot, index);
    let position = view
        .entry_cursor
        .as_ref()
        .and_then(|cursor| stops.iter().position(|stop| stop == cursor));
    if down {
        if let Some(stop) = stops.get(position.map_or(0, |position| position + 1)) {
            view.entry_cursor = Some(stop.clone());
            begin_or_continue_browse(view);
            return InputOutcome::redraw();
        }
        return select_to_index(view, snapshot, index.saturating_add(1));
    }
    if let Some(position) = position {
        view.entry_cursor = position
            .checked_sub(1)
            .map(|position| stops[position].clone());
        begin_or_continue_browse(view);
        return InputOutcome::redraw();
    }
    let Some(previous) = index.checked_sub(1) else {
        return InputOutcome::default();
    };
    let last_stop = view.entry_stops(snapshot, previous).pop();
    let outcome = select_to_index(view, snapshot, previous);
    view.entry_cursor = last_stop;
    outcome
}

pub(super) fn finish_search(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    commit: bool,
) -> InputOutcome {
    let Some(draft) = ui.toggles.search_draft.take() else {
        return InputOutcome::default();
    };
    let mut lens = ui.toggles.make_up_filter.clone();
    lens.query = (commit && !draft.is_empty()).then_some(draft);
    let changed = set_make_up_filter(ui, snapshot, lens);
    if !commit {
        reconcile_selection(ui, snapshot, None);
    }
    if !changed {
        // The draft narrowed the body; ending it widens the roster back to the unchanged lens.
        anchor_selection(ui, snapshot);
        return InputOutcome::redraw();
    }
    InputOutcome::sync_filter(ui.toggles.make_up_filter.clone())
}

/// Step the dashboard's tab `step` entries left or right of the currently
/// active one through the rail order ([`dashboard_rail`]), lead first,
/// wrapping at the ends and landing on a tab the rail hides as readily as a
/// painted one — the manual layer over the dashboard default. A dashboard
/// with fewer than two tabs has nothing to cycle.
fn cycle_dashboard_tab(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    step: isize,
) -> InputOutcome {
    if !dashboard_tabbed(snapshot) {
        return InputOutcome::default();
    }
    let tabs = dashboard_rail(snapshot, ui);
    if tabs.len() < 2 {
        return InputOutcome::default();
    }
    let current = active_dashboard_tab(snapshot, ui)
        .and_then(|active| tabs.iter().position(|tab| *tab == active))
        .unwrap_or(0);
    let len = tabs.len() as isize;
    let next = (current as isize + step).rem_euclid(len) as usize;
    pick_dashboard_tab(ui, snapshot, tabs[next].clone());
    InputOutcome::redraw()
}

/// Pin a manual dashboard-tab pick. The first pick captures the
/// selection-derived kind it began from — the clear condition — and a later
/// pick only moves the tab, so a browse through the tabs keeps one anchor and
/// a genuine selection change still ends it (the [`Browse`] discipline).
fn pick_dashboard_tab(ui: &mut ViewState, snapshot: &SidebarSnapshot, login: crate::ids::LoginKey) {
    let derived_at_start = match ui.toggles.dashboard_tab.take() {
        Some(tab) => tab.derived_at_start,
        None => selected_agent_kind(snapshot, ui),
    };
    ui.toggles.dashboard_tab = Some(DashboardTab {
        login,
        derived_at_start,
    });
}

pub(super) fn handle_mouse_click(
    column: u16,
    row: u16,
    view: &mut ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
) -> InputOutcome {
    let target = ui.interactions.target_at(column, row);
    let pane = target
        .as_ref()
        .and_then(|target| click_focus_pane(target, view, ui, snapshot));
    let mut outcome = match target {
        Some(HitTarget::ProviderTab(kind)) => {
            pick_dashboard_tab(view, snapshot, kind);
            InputOutcome::redraw()
        }
        Some(HitTarget::BodyFilter(filter)) => {
            if toggle_make_up_filter(view, snapshot, filter) {
                InputOutcome::sync_filter(view.toggles.make_up_filter.clone())
            } else {
                InputOutcome::default()
            }
        }
        Some(HitTarget::UnreadBanner) => {
            let roster = view.visible_roster(snapshot);
            let lead = lead_unread_row(&snapshot.worktree_groups)
                .filter(|row| roster.ordinal_of_id(&row.id).is_some())
                .map(|row| row.id.clone());
            if lead.is_none() {
                view.scroll_offset = 0;
            }
            view.request(ViewportIntent::RevealRow(lead));
            InputOutcome::redraw()
        }
        Some(HitTarget::FocusMarker) => {
            let selected = view
                .selected_index
                .and_then(|index| view.visible_roster(snapshot).row(index))
                .map(|row| row.id.clone());
            view.request(ViewportIntent::RevealRow(selected));
            InputOutcome::redraw()
        }
        Some(HitTarget::ToggleGroup(group_key)) => {
            toggle_group_expanded(view, snapshot, group_key);
            view.request(ViewportIntent::Hold);
            InputOutcome::redraw()
        }
        Some(HitTarget::ExpandGroup { key, row }) => {
            view.toggles.expanded_groups.insert(key);
            anchor_selection(view, snapshot);
            view.request(ViewportIntent::RevealRow(pane.is_some().then_some(row)));
            InputOutcome::redraw()
        }
        Some(HitTarget::ToggleInactive) => {
            toggle_inactive(view, snapshot);
            view.request(ViewportIntent::RevealInactive);
            InputOutcome::redraw()
        }
        Some(HitTarget::MoreInactive) => {
            let Some(peek) = &mut view.toggles.inactive_peek else {
                return InputOutcome::default();
            };
            peek.pages = peek.pages.saturating_add(1);
            anchor_selection(view, snapshot);
            view.request(ViewportIntent::Hold);
            InputOutcome::redraw()
        }
        Some(HitTarget::ToggleDelegation { row, open }) => {
            set_delegation_open(view, snapshot, row, open);
            view.request(ViewportIntent::Hold);
            InputOutcome::redraw()
        }
        Some(HitTarget::PageDelegation { row, pages }) => {
            page_delegation(view, snapshot, row, pages);
            view.request(ViewportIntent::Hold);
            InputOutcome::redraw()
        }
        Some(HitTarget::ReopenSubAgent(id)) => effect(InputEffect::ReopenSubAgent(id)),
        Some(HitTarget::Row(_) | HitTarget::SubAgentPane(_) | HitTarget::Hyperlink(_)) | None => {
            InputOutcome::default()
        }
    };
    if let Some(pane) = pane {
        let focus = select_clicked_pane(view, snapshot, pane);
        outcome.redraw |= focus.redraw;
        outcome.effects.extend(focus.effects);
    }
    outcome
}

pub(super) fn click_focus_pane(
    target: &HitTarget,
    view: &ViewState,
    ui: &UiState,
    snapshot: &SidebarSnapshot,
) -> Option<PaneId> {
    match target {
        HitTarget::Row(index) => {
            let roster = view.visible_roster(snapshot);
            ui.painted_roster
                .get(*index)
                .and_then(|id| roster.ordinal_of_id(id))
                .and_then(|index| roster.pane_at_ordinal(index))
        }
        HitTarget::SubAgentPane(pane) => Some(pane.clone()),
        HitTarget::ToggleDelegation { row, .. } | HitTarget::ExpandGroup { row, .. } => snapshot
            .rows()
            .find(|candidate| candidate.id == *row)
            .and_then(|row| row.pane.as_ref())
            .map(|pane| pane.pane_id.clone()),
        HitTarget::ProviderTab(_)
        | HitTarget::BodyFilter(_)
        | HitTarget::ToggleGroup(_)
        | HitTarget::ToggleInactive
        | HitTarget::MoreInactive
        | HitTarget::PageDelegation { .. }
        | HitTarget::ReopenSubAgent(_)
        | HitTarget::UnreadBanner
        | HitTarget::FocusMarker
        | HitTarget::Hyperlink(_) => None,
    }
}

fn select_clicked_pane(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    pane: PaneId,
) -> InputOutcome {
    let roster = ui.visible_roster(snapshot);
    let Some(index) = snapshot
        .row_owning_pane(&pane)
        .and_then(|row| roster.ordinal_of_id(&row.id))
        .or_else(|| {
            roster
                .rows()
                .iter()
                .position(|row| row.pane_ids().any(|id| id == &pane))
        })
    else {
        // A fired booking's, a launched peer's or an awaited agent's entry whose card no
        // visible row owns takes the card that holds the entry, as an entry without a pane
        // does.
        let owner = roster
            .rows()
            .iter()
            .find(|row| {
                row.as_agent().is_some_and(|card| {
                    card.bookings
                        .iter()
                        .any(|booking| booking.live_pane() == Some(&pane))
                        || card
                            .launched
                            .iter()
                            .any(|launched| launched.live_pane() == Some(&pane))
                        || card
                            .awaited
                            .iter()
                            .any(|awaited| awaited.pane.as_ref() == Some(&pane))
                })
            })
            .and_then(|row| row.pane.as_ref())
            .map(|own| own.pane_id.clone())
            .filter(|own| *own != pane);
        return owner.map_or_else(InputOutcome::default, |own| {
            select_clicked_pane(ui, snapshot, own)
        });
    };
    select_row_in(ui, &roster, index);
    ui.entry_cursor = Some(EntryCursor::SubAgent(pane.clone()));
    ui.validate_entry_cursor(snapshot);
    begin_or_continue_browse(ui);
    InputOutcome {
        redraw: true,
        effects: vec![InputEffect::Focus(pane)],
    }
}

/// A wheel tick: move the viewport, never the selection. The next paint takes
/// this offset as authoritative, then anchors the cards in its target window.
/// Clamp to the last drawn range so queued ticks can reverse at the bottom
/// without an intervening paint. The draw still resolves geometry changes.
pub(super) fn handle_scroll(down: bool, view: &mut ViewState, ui: &mut UiState) -> InputOutcome {
    view.request(ViewportIntent::Wheel);
    view.scroll_offset = if down {
        view.scroll_offset
            .saturating_add(SCROLL_STEP)
            .min(ui.drawn_scroll_max.unwrap_or(usize::MAX))
    } else {
        view.scroll_offset.saturating_sub(SCROLL_STEP)
    };
    InputOutcome::redraw()
}

fn toggle_inactive(view: &mut ViewState, snapshot: &SidebarSnapshot) {
    if view.toggles.inactive_peek.take().is_some() {
        for group in snapshot
            .worktree_groups
            .iter()
            .filter(|group| group.inactive.is_some())
        {
            view.toggles.expanded_groups.remove(&group.key);
        }
    } else {
        view.toggles.inactive_peek = Some(Default::default());
    }
    anchor_selection(view, snapshot);
}

fn toggle_group_expanded(ui: &mut ViewState, snapshot: &SidebarSnapshot, group_key: String) {
    if !ui.toggles.expanded_groups.remove(&group_key)
        && !snapshot
            .worktree_groups
            .iter()
            .any(|group| group.key == group_key && group.collapses())
    {
        ui.toggles.expanded_groups.insert(group_key);
    }
    anchor_selection(ui, snapshot);
}

/// A header click sets an agent card's section open or closed until the
/// parent's user turn moves.
fn set_delegation_open(ui: &mut ViewState, snapshot: &SidebarSnapshot, row_id: String, open: bool) {
    let Some(agent) = snapshot
        .rows()
        .find(|row| row.id == row_id)
        .and_then(SidebarRow::as_agent)
    else {
        return;
    };
    let turn = agent.user_turn_started_at;
    ui.toggles
        .delegation_overrides
        .insert(row_id, DelegationPin { open, turn });
    anchor_selection(ui, snapshot);
}

/// Store the pages a pager's activation asks for, ten more finished delegation entries than
/// the paint that composed it drew, without moving focus or the card's selection. Pages
/// stamped with an earlier user turn of the parent are inert, so paging starts over.
fn page_delegation(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    row_id: String,
    pages: DelegationPages,
) {
    ui.toggles.delegation_pages.insert(row_id, pages);
    anchor_selection(ui, snapshot);
}

/// Flip the make-up filter a bucket click asked for: the active bucket clears
/// back to show-all, any other becomes the pick. A pure toggle — no captured
/// baseline, unlike [`DashboardTab`], because there is no derived default to
/// fall back to. The body reshapes and the selection re-anchors at once: a
/// highlight whose row the filter hides clears, or clamps during a search draft.
fn toggle_make_up_filter(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    filter: BodyFilter,
) -> bool {
    let target = if ui.toggles.make_up_filter.filter == Some(filter) {
        None
    } else if filter.total(&snapshot.worktree_groups) > 0 {
        Some(filter)
    } else {
        return false;
    };
    let mut lens = ui.toggles.make_up_filter.clone();
    lens.filter = target;
    set_make_up_filter(ui, snapshot, lens)
}

pub(super) fn set_make_up_filter(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    lens: BodyLens,
) -> bool {
    if ui.toggles.make_up_filter == lens {
        return false;
    }
    ui.toggles.make_up_filter = lens;
    anchor_selection(ui, snapshot);
    true
}

/// Jump the browse pick to the first shown row of the neighbouring worktree.
/// The walk uses the same filtered row universe as ordinary selection, so an
/// active make-up filter skips groups it emptied and the line map stays 1:1
/// with the highlighted row.
fn select_adjacent_worktree(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    step: isize,
) -> InputOutcome {
    let roster = ui.visible_roster(snapshot);
    let Some(selected) = ui.selected_index else {
        return select_to_index_in(ui, &roster, 0);
    };
    let selected = selected.min(roster.len().saturating_sub(1));
    let Some(target) = roster.neighboring_group_head(selected, step) else {
        return InputOutcome::default();
    };
    select_to_index_in(ui, &roster, target)
}

/// Point the highlight at a visible row by index — the identity-keyed selection
/// (`selected_pane`) plus its derived render index. A pure positioner for the
/// motion and click browse; focus keys resolve their target through the active
/// roster instead. A changed pick reveals on the
/// next draw only if no line of its card is visible.
pub(super) fn select_row_in(ui: &mut ViewState, roster: &VisibleRoster<'_>, index: usize) {
    ui.entry_cursor = None;
    ui.selected_pane = roster.pane_at_ordinal(index);
    ui.selected_index = (ui.selected_pane.is_some()
        || (ui.toggles.search_draft.is_some() && index < roster.len()))
    .then_some(index);
}

/// The id and unread bit of the visible agent row at `index`: the read/unread toggle target, unlike attention jumps, which may focus a waiting child's pane. `m` acts on inbox rows only, so a process row (no status) and an out-of-range index both yield `None`, making the key a no-op rather than a durable write the unread path would have to reject.
struct RowMarkTarget {
    row_id: String,
    unread: bool,
}

fn agent_row_mark_target_at(
    snapshot: &SidebarSnapshot,
    ui: &ViewState,
    index: usize,
) -> Option<RowMarkTarget> {
    ui.visible_roster(snapshot)
        .row(index)
        .filter(|row| row.status().is_some())
        .map(|row| RowMarkTarget {
            row_id: row.id.clone(),
            unread: row.unread,
        })
}

/// Pin the just-selected pane as the arrow-browse pick. The first arrow of a
/// browse captures the card baseline it began from, and a later arrow only moves
/// the pick. A card-baseline or agreed working-pane focus change ends it.
/// Roams matching rows, other tabs' rows included.
pub(super) fn begin_or_continue_browse(ui: &mut ViewState) {
    if let Some(pane) = ui.selected_pane.clone() {
        let baseline_at_start = match ui.browse.take() {
            Some(browse) => browse.baseline_at_start,
            None => ui.baseline_pane.clone(),
        };
        ui.browse = Some(Browse {
            pane,
            baseline_at_start,
        });
    }
}

fn clamp_selection_in(ui: &mut ViewState, roster: &VisibleRoster<'_>) {
    let Some(index) = ui.selected_index else {
        return;
    };
    let len = roster.len();
    if len == 0 {
        ui.selected_index = None;
    } else if index >= len {
        ui.selected_index = Some(len - 1);
    }
}

/// Leave selection behind when a view arrives from another pane before this pane's topology.
/// Clear the painted and held sources too, so arrival's freeze cannot reopen the old card.
pub(super) fn unseat_selection(ui: &mut ViewState) {
    ui.entry_cursor = None;
    ui.entry_focus = None;
    ui.baseline_pane = None;
    ui.browse = None;
    ui.selected_pane = None;
    ui.selected_index = None;
    ui.drawn_selection = None;
    ui.held_expansions.clear();
}

/// Reconcile the highlight after folding a new snapshot. Selection is *derived*
/// state: the baseline follows the view's agreed working-pane focus, sampled
/// from the mux and updated by its focus intent between pulls. One transient
/// view-owned layer rides above it:
/// [`Browse`] pick from a motion key or click. Clicks paint their pick at once;
/// key jumps wait for the baseline. Keyed on pane identity, never position.
///
/// `derived` is the view's focus derivation, pre-filtered at the call site to a
/// non-sidebar row. Sidebar focus, disagreement and non-row focus derive `None`.
///
/// Ordered rules:
/// 0. **Make-up filter.** The status filter clears when its bucket's
///    full-roster unit count drops to zero — the body's twin of a dashboard-tab
///    pick ending when its panel leaves. A held layout freeze defers the clear
///    only when deferred inactive admissions would keep that count nonzero.
///    The releasing pass checks final membership and reconciles selection
///    again after clearing. Otherwise first, because every rule below walks
///    the filtered universe.
/// 1. **Hold-last baseline.** A `Some` derivation advances `baseline_pane`; a
///    `None` holds it, so a momentary "no active row" gap (the sidebar itself
///    focused) never blanks or moves the highlight.
/// 2. **Browse.** A live browse pins its pick while the card baseline and agreed
///    working-pane focus hold; sibling-child focus changes end it too.
/// 3. **Follow the baseline** — the steady state.
/// 4. **Reanchor.** State whose pane left the room is dropped, and
///    `anchor_selection` re-derives `selected_index` by identity. A frameless
///    fold (`panes_produced_at_ms == None`) holds the selection, browse pick,
///    and baseline by pane identity; the index is withheld until a frame
///    returns, and the entry cursor, which needs it, drops.
/// 5. **Dashboard hold-last.** A selection-derived provider kind with a
///    dashboard panel advances the remembered dashboard default; non-agent
///    rows hold it.
/// 6. **Dashboard tab.** A manual tab pick ends when the selection-derived
///    provider kind genuinely changes from the value captured at pick time —
///    the dashboard's twin of the browse end-condition.
pub(super) fn reconcile_selection(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    derived: Option<PaneId>,
) {
    reconcile_selection_with_previous(ui, snapshot, derived, None);
}

pub(super) fn reconcile_selection_with_previous(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    derived: Option<PaneId>,
    previous: Option<&SidebarSnapshot>,
) {
    let focus = derived.as_ref().map(|card| {
        snapshot
            .focused_pane
            .as_ref()
            .filter(|focused| {
                snapshot
                    .row_owning_pane(focused)
                    .and_then(|row| row.pane.as_ref())
                    .is_some_and(|pane| pane.pane_id == *card)
            })
            .unwrap_or(card)
            .clone()
    });
    let focus_changed = focus
        .as_ref()
        .is_some_and(|focus| Some(focus) != ui.entry_focus.as_ref().or(ui.baseline_pane.as_ref()));
    if focus.is_some() {
        ui.entry_focus = focus;
    }
    if focus_changed {
        ui.browse = None;
        ui.entry_cursor = None;
    }
    reconcile_filter_and_baseline(ui, snapshot, derived, previous);
    reconcile_browse_and_selection(ui, snapshot);
    reconcile_dashboard(ui, snapshot);
    if focus_changed {
        ui.entry_cursor = ui.entry_focus.clone().map(EntryCursor::SubAgent);
    }
    ui.validate_entry_cursor(snapshot);
}

fn reconcile_filter_and_baseline(
    ui: &mut ViewState,
    snapshot: &SidebarSnapshot,
    derived: Option<PaneId>,
    previous: Option<&SidebarSnapshot>,
) {
    if let Some(filter) = ui.toggles.make_up_filter.filter
        && filter.total(&snapshot.worktree_groups) == 0
    {
        let held_total = previous
            .filter(|_| ui.freeze.is_some())
            .map_or(0, |previous| {
                let mut held = snapshot.clone();
                super::layout_freeze::defer_inactive_admission(
                    &mut held,
                    previous,
                    None,
                    &[],
                    true,
                );
                filter.total(&held.worktree_groups)
            });
        if held_total == 0 {
            ui.toggles.make_up_filter.filter = None;
        }
    }
    if let Some(pane) = derived {
        match ui.current_card.clone().or_else(|| ui.baseline_pane.clone()) {
            Some(from) => advance_card_history(ui, &from, &pane),
            None => {
                ui.older_cards.retain(|card| *card != pane);
                if ui.previous_card.as_ref() == Some(&pane) {
                    ui.previous_card = ui.older_cards.pop();
                }
            }
        }
        ui.current_card = Some(pane.clone());
        ui.baseline_pane = Some(pane);
    }
}

/// Record a move between cards. A repeat changes nothing, and neither end stays in older history.
pub(super) fn advance_card_history(ui: &mut ViewState, from: &PaneId, to: &PaneId) {
    if from == to {
        return;
    }
    if let Some(displaced) = ui.previous_card.take() {
        ui.older_cards.push(displaced);
    }
    ui.older_cards.retain(|card| card != from && card != to);
    ui.previous_card = Some(from.clone());
}

/// Drop departed cards from history, promoting the newest older card into a vacated previous.
/// A frameless fold lists no rows to judge by, so it keeps the history.
pub(super) fn prune_card_history(ui: &mut ViewState, snapshot: &SidebarSnapshot) {
    if snapshot.panes_produced_at_ms.is_none() {
        return;
    }
    let roster = VisibleRoster::baseline(snapshot);
    let listed = |card: &PaneId| roster.ordinal_of_pane(card).is_some();
    ui.current_card.take_if(|card| !listed(card));
    ui.older_cards.retain(|card| listed(card));
    if ui.previous_card.as_ref().is_some_and(|card| !listed(card)) {
        ui.previous_card = ui.older_cards.pop();
    }
}

fn reconcile_browse_and_selection(ui: &mut ViewState, snapshot: &SidebarSnapshot) {
    let mut browse_pinned = false;
    if let Some(browse) = ui.browse.take()
        && ui.baseline_pane == browse.baseline_at_start
    {
        ui.selected_pane = Some(browse.pane.clone());
        ui.browse = Some(browse);
        browse_pinned = true;
    }
    if !browse_pinned
        && ui.toggles.search_draft.is_none()
        && let Some(pane) = ui.baseline_pane.clone()
    {
        ui.selected_pane = Some(pane);
    }

    if let Some(roster) = framed_selection_roster(ui, snapshot) {
        let baseline = VisibleRoster::baseline(snapshot);
        if let Some(pane) = ui.baseline_pane.clone()
            && baseline.ordinal_of_pane(&pane).is_none()
        {
            ui.baseline_pane = None;
        }
        if let Some(browse) = &ui.browse
            && roster.ordinal_of_pane(&browse.pane).is_none()
        {
            ui.browse = None;
        }
        anchor_selection_in(ui, &roster);
    }
    prune_card_history(ui, snapshot);
}

/// Record the selected card's kind and end a tab pick its selection outgrew. Runs on every
/// reconcile and after each input that moves the selection
/// (`crates/rimz/src/sidebar_pane/app/loop_state.rs::PaneState::reduce_input`), so the
/// frame that input paints already follows the new selection.
pub(super) fn reconcile_dashboard(ui: &mut ViewState, snapshot: &SidebarSnapshot) {
    let derived_kind = selected_agent_kind(snapshot, ui);
    if let Some(kind) = &derived_kind
        && dashboard_tab_of_kind(snapshot, kind).is_some()
    {
        ui.last_agent_kind = Some(kind.clone());
    }
    ui.last_sub_providers.retain(|kind, _| {
        snapshot
            .providers
            .iter()
            .any(|panel| panel.kind == kind.as_str())
    });
    if let Some((kind, provider)) = selected_sub_provider(snapshot, ui)
        && snapshot
            .providers
            .iter()
            .any(|panel| panel.kind == kind.as_str() && panel.for_sub_provider(provider).is_some())
    {
        ui.last_sub_providers.insert(kind, provider.to_owned());
    }
    if let Some(tab) = &ui.toggles.dashboard_tab {
        let derived_moved = derived_kind.is_some() && derived_kind != tab.derived_at_start;
        let tab_gone = !dashboard_has_tab(snapshot, &tab.login);
        if derived_moved || tab_gone {
            ui.toggles.dashboard_tab = None;
        }
    }
}

/// Re-derive `selected_index` from the identity-keyed `selected_pane`. When the
/// selected pane has left the room — or the make-up filter hides its row — drop
/// the dangling identity and index; the held baseline or the next
/// pick re-seats it. Without a frame, hold the pane identity and withhold the
/// index; the entry cursor, which needs the index, drops.
pub(super) fn anchor_selection(ui: &mut ViewState, snapshot: &SidebarSnapshot) {
    if let Some(roster) = framed_selection_roster(ui, snapshot) {
        anchor_selection_in(ui, &roster);
    }
    ui.validate_entry_cursor(snapshot);
}

fn framed_selection_roster<'a>(
    ui: &mut ViewState,
    snapshot: &'a SidebarSnapshot,
) -> Option<VisibleRoster<'a>> {
    if snapshot.panes_produced_at_ms.is_none() {
        ui.selected_index = None;
        return None;
    }
    Some(ui.visible_roster(snapshot))
}

fn anchor_selection_in(ui: &mut ViewState, roster: &VisibleRoster<'_>) {
    if let Some(pane) = ui.selected_pane.clone() {
        if let Some(index) = roster.ordinal_of_pane(&pane) {
            ui.selected_index = Some(index);
            return;
        }
        ui.selected_pane = None;
    }
    if ui.toggles.search_draft.is_none() {
        ui.selected_index = None;
        return;
    }
    ui.selected_index = Some(ui.selected_index.unwrap_or(0));
    clamp_selection_in(ui, roster);
    ui.selected_pane = ui
        .selected_index
        .and_then(|index| roster.pane_at_ordinal(index));
}

/// The visible-row index backing `pane_id` under the lens. Pass an empty lens for room membership regardless of body narrowing, and the active lens for rendered membership.
pub(super) fn row_index_of_pane(
    snapshot: &SidebarSnapshot,
    filter: &BodyLens,
    pane_id: &PaneId,
) -> Option<usize> {
    VisibleRoster::new(snapshot, filter, &Default::default(), None).ordinal_of_pane(pane_id)
}

/// The inbox triage list, stepped one row `forward` or backward from
/// `selected`. The list is unread needs-a-look rows (oldest episode first) then
/// read actionable rows (oldest first); `forward` wraps to the next, backward to
/// the previous, and a selection outside the list enters at the first row
/// forward or the last row backward.
fn step_attention_in(
    roster: &VisibleRoster<'_>,
    selected: Option<usize>,
    forward: bool,
) -> Option<usize> {
    let mut candidates = roster
        .rows()
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(index, row)| triage_key(row).map(|key| (index, key)))
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(_, key)| *key);
    let candidates = candidates
        .into_iter()
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return None;
    }
    let len = candidates.len();
    candidates
        .iter()
        .position(|index| Some(*index) == selected)
        .map(|position| {
            let stepped = if forward {
                position + 1
            } else {
                position + len - 1
            };
            candidates[stepped % len]
        })
        .or_else(|| {
            if forward {
                candidates.first().copied()
            } else {
                candidates.last().copied()
            }
        })
}

#[cfg(test)]
fn select_row(ui: &mut ViewState, snapshot: &SidebarSnapshot, index: usize) {
    let roster = ui.visible_roster(snapshot);
    select_row_in(ui, &roster, index);
}

#[cfg(test)]
fn step_attention_index(
    snapshot: &SidebarSnapshot,
    filter: &BodyLens,
    expanded_groups: &std::collections::BTreeSet<String>,
    selected: usize,
    forward: bool,
) -> Option<usize> {
    let roster = VisibleRoster::new(snapshot, filter, expanded_groups, None);
    step_attention_in(&roster, Some(selected), forward)
}

#[cfg(test)]
mod tests;
