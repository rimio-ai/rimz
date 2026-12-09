//! Ratatui rendering for the sidebar snapshot model.
//!
//! `draw_to_terminal` is the live entry point; `render_fixed` is the
//! offscreen variant used by the vt100-backed snapshot tests. Section
//! composition lives in `sections`; vocabulary labels in `labels`;
//! pure formatting helpers in `fmt`.
//!
//! `draw_to_terminal` takes an optional `Alert` alongside the snapshot; the
//! fixed renders carry none. The alert is the active refresh-loop health line
//! pinned to the bottom of the sidebar while the loop is unhealthy, showing
//! its reason and elapsed time until recovery clears it. This is the
//! reload-recovery contract documented in
//! [`docs/internals/sidebar/sidebar.md`](../../docs/internals/sidebar/sidebar.md).
//! Hook-drainer outages render directly from snapshot facts without degrading
//! refresh health.

mod animation;
mod chrome;
mod compose;
mod fmt;
mod frame_rows;
mod heights;
mod interaction;
mod labels;
mod layout;
mod odometer;
pub(super) mod scroll_ease;
mod scrollbar;
mod sections;
mod theme;
mod ui_state;

use self::animation::{AnimationCadence, animation_cadence};
use self::chrome::{hairline_rule, help_lines};
#[cfg(test)]
pub(in crate::sidebar_pane) use self::compose::compose_lines;
use self::compose::compose_lines_with_meter;
#[cfg(test)]
use self::compose::lead_unread;
#[cfg(test)]
use self::compose::{auto_scroll_to_selection, build_bottom_chrome, scroll_thumb};
pub(in crate::sidebar_pane) use self::frame_rows::SectionLabel;
use self::interaction::RenderedBlock;
pub(in crate::sidebar_pane) use self::interaction::{FrameInteractions, HitRegion, HitTarget};
pub(in crate::sidebar_pane) use self::sections::agent_card_cost_usd;
pub(in crate::sidebar_pane) use self::ui_state::cockpit_spend_target;
pub(in crate::sidebar_pane) use self::ui_state::{
    Alert, DelegationPages, DelegationPin, EntryCursor, FrameTime, Newborn, PaneNotice,
    PaneRefusal, PresentationToggles, UiState, ViewState, ViewportIntent, ViewportRequest,
};
pub(in crate::sidebar_pane) use self::ui_state::{
    Browse, DashboardTab, FrozenOrder, FrozenRow, LayoutFreeze,
};
pub(in crate::sidebar_pane) use crate::sidebar_pane::view::BodyFilter;
use crate::tui::write_buffer_line_ansi;
use odometer::CLICK_PHASES;
pub(in crate::sidebar_pane) use odometer::{CostRolls, TallyAnim};
pub(in crate::sidebar_pane) use scroll_ease::{SCROLL_EASE_FRAME, ScrollEase};
pub(in crate::sidebar_pane) use scrollbar::ScrollbarFade;

use std::io::{self, Write};
use std::num::NonZeroU16;
use std::time::Duration;

use crate::agents::{AgentStatus, TurnPhase};
use crate::config::{AnimationRole, CardDensityMode};
use crate::sidebar_pane::pets::PetAction;
#[cfg(test)]
use crate::sidebar_pane::view::VisibleRoster;
use crate::sidebar_pane::view::group_can_fold;
use crate::store::snapshot::{ProcessState, SidebarRow, SidebarSnapshot};
use ratatui::backend::{Backend, ClearType, CrosstermBackend, TestBackend};
use ratatui::buffer::CellDiffOption;
use ratatui::layout::Rect;
use ratatui::text::Text;
use ratatui::widgets::{Clear, Paragraph};
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};

use self::animation::ResolvedAnimations;
use self::sections::DashboardMode;
use self::theme::Theme;

#[cfg(test)]
fn age_heat_amount_for_test(age_secs: i64, ceiling_secs: i64) -> f32 {
    let first_quarter = ceiling_secs / 4;
    debug_assert!(age_secs > first_quarter);
    let heat_span = ceiling_secs - first_quarter;
    ((age_secs - first_quarter) as f32 / heat_span as f32).min(1.0)
}

fn draw_into(
    frame: &mut Frame<'_>,
    snapshot: &SidebarSnapshot,
    alert: Option<&Alert>,
    view: &mut ViewState,
    ui: &mut UiState,
    area: Rect,
) {
    // Borderless: the sidebar already sits inside a framed mux pane, so a second
    // 4-sided border double-frames it and eats two precious columns. The body
    // fills the whole area; a title line and faint hairline rules carry the
    // structure the border used to.
    //
    // The composed maps and the resolved scroll offset are byproducts of the
    // draw: store them so the mouse hit-test and the next frame's viewport read
    // the geometry of the frame the user is actually looking at.
    prune_expanded_groups(snapshot, view);
    prune_delegation_state(snapshot, view);
    let theme = ui.theme(&snapshot.theme);
    let mut meter_pixels = ui.meter_pixels.take();
    let mut card_heights = std::mem::take(&mut ui.card_heights);
    let composed = compose_lines_with_meter(
        snapshot,
        alert,
        view,
        ui,
        theme.as_ref(),
        area.width,
        area.height,
        meter_pixels.as_mut(),
        Some(&mut card_heights),
    );
    ui.meter_pixels = meter_pixels;
    ui.card_heights = card_heights;
    view.note_layout(&composed);
    let top_height = composed.top_height;
    let bottom_height = composed.bottom_height;
    ui.sections = composed.sections;
    ui.sections
        .resize(usize::from(area.height), SectionLabel::default());
    ui.painted_roster = view
        .visible_roster(snapshot)
        .rows()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    ui.interactions = composed.interactions;
    ui.cursor_pager = composed.cursor_pager;
    view.scrollbar.shift(composed.correction);
    view.scrollbar
        .observe(composed.visible_scroll_offset, view.frame_ms);
    view.scroll_ease = composed.scroll_ease;
    view.scroll_ease
        .observe(composed.scroll_offset, view.frame_ms);
    view.scroll_offset = composed.scroll_offset;
    ui.drawn_scroll_max = Some(composed.scroll_max);
    ui.painted_rows = composed.painted_rows;
    view.anchored_rows = composed.anchored_rows;
    view.anchor_banner_shown = composed.banner_shown;
    view.drawn_selection = composed.drawn_selection;
    view.held_expansions = composed.held_expansions;
    view.birth_hold = composed.birth_hold;
    for id in composed.laid_out {
        if let Some(born) = view.newborns.get_mut(&id) {
            born.laid_out = true;
        }
    }
    ui.scroll_zone_top = top_height;
    ui.banner_shown = composed.banner_shown;
    ui.skipped_shown =
        compose::shown_skipped(snapshot, alert, view).map(|skipped| skipped.digest.clone());
    ui.anchor_clamped = composed.anchor_clamped;
    view.viewport = ViewportRequest::default();
    // Never wrapped: composed line `i` is buffer row `i` for every map stored above, and a line
    // wider than the pane is cut at its edge.
    let paragraph = Paragraph::new(Text::from(composed.lines));
    frame.render_widget(paragraph, area);
    paint_hyperlinks(frame, &ui.interactions, area);
    if view.toggles.help_visible
        && let Some(rect) = draw_help_overlay(
            frame,
            theme.as_ref(),
            crate::config::SidebarConfig::key_label(&snapshot.sidebar.focus_key),
            crate::config::SidebarConfig::key_label(&snapshot.sidebar.zoom_key),
            &snapshot.keys,
            area,
            (top_height, bottom_height),
        )
    {
        let start = usize::from(rect.y - area.y);
        let end = usize::from(rect.bottom() - area.y);
        ui.sections[start..end].fill(SectionLabel("chrome".to_owned()));
        if let Some(pixels) = &mut ui.meter_pixels {
            pixels.occlude_rect(rect, area);
        }
    }
}

fn paint_hyperlinks(frame: &mut Frame<'_>, interactions: &FrameInteractions, area: Rect) {
    for (rows, columns, url) in interactions.hyperlinks() {
        let url = crate::osc::osc_text(url);
        if url.is_empty() {
            continue;
        }
        for row in rows.clone() {
            let Ok(row) = u16::try_from(row) else {
                continue;
            };
            if row >= area.height {
                continue;
            }
            for column in columns.clone() {
                if column >= area.width {
                    continue;
                }
                let Some(cell) = frame
                    .buffer_mut()
                    .cell_mut((area.x.saturating_add(column), area.y.saturating_add(row)))
                else {
                    continue;
                };
                if cell.diff_option == CellDiffOption::Skip || cell.symbol().is_empty() {
                    continue;
                }
                let symbol = cell.symbol().to_owned();
                cell.set_symbol(&format!("\x1b]8;;{url}\x1b\\{symbol}\x1b]8;;\x1b\\"));
                cell.set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
            }
        }
    }
}

fn draw_help_overlay(
    frame: &mut Frame<'_>,
    theme: &Theme,
    focus_key: Option<&str>,
    zoom_key: Option<&str>,
    keys: &crate::config::keys::sidebar::SidebarKeymap,
    area: Rect,
    chrome_heights: (usize, usize),
) -> Option<Rect> {
    if area.width == 0 {
        return None;
    }

    let area_bottom = area.bottom();
    let (top_height, bottom_height) = chrome_heights;
    let region_top = area
        .y
        .saturating_add(top_height.min(usize::from(u16::MAX)) as u16)
        .min(area_bottom);
    let mut region_bottom = area_bottom
        .saturating_sub(bottom_height.min(usize::from(u16::MAX)) as u16)
        .min(area_bottom);
    if region_bottom < region_top {
        region_bottom = region_top;
    }
    let region_h = region_bottom.saturating_sub(region_top);
    if region_h == 0 {
        return None;
    }

    let lines = help_lines(theme, focus_key, zoom_key, keys, usize::from(area.width));
    let box_w = lines
        .iter()
        .map(|line| line.width())
        .max()
        .unwrap_or(0)
        .min(usize::from(area.width)) as u16;
    let box_h = (lines.len() as u16).min(region_h);
    if box_w == 0 || box_h == 0 {
        return None;
    }

    let x = area.right().saturating_sub(box_w).max(area.x);
    let y = region_bottom.saturating_sub(box_h).max(region_top);
    let width = box_w.min(area.right().saturating_sub(x));
    if width == 0 {
        return None;
    }

    let rect = Rect {
        x,
        y,
        width,
        height: box_h,
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(Text::from(lines)), rect);
    Some(rect)
}

/// Keeps a key only while its group can still fold, and never for a collapsing
/// inactive group while the inactive section is closed: an active group's
/// `+K more` key would otherwise outlive its turning inactive and draw it
/// unfolded below the chip. A process-only group draws there anyway and keeps
/// its `+K more` toggle.
fn prune_expanded_groups(snapshot: &SidebarSnapshot, ui: &mut ViewState) {
    let peek_open = ui.toggles.inactive_peek.is_some();
    ui.toggles.expanded_groups.retain(|key| {
        snapshot.worktree_groups.iter().any(|group| {
            group.key == *key && (peek_open || !group.collapses()) && group_can_fold(group)
        })
    });
}

/// Pins live while their row stays and the parent's user turn is the one they were
/// pinned in; delegation pages while the card still shows them.
fn prune_delegation_state(snapshot: &SidebarSnapshot, ui: &mut ViewState) {
    let agent = |id: &str| {
        snapshot
            .worktree_groups
            .iter()
            .flat_map(|group| group.rows.iter())
            .find(|row| row.id == id)
            .and_then(SidebarRow::as_agent)
    };
    ui.toggles
        .delegation_overrides
        .retain(|id, pin| agent(id).is_some_and(|agent| agent.user_turn_started_at == pin.turn));
    ui.prune_delegation_pages(snapshot);
    ui.validate_entry_cursor(snapshot);
}

fn selected_row<'a>(snapshot: &'a SidebarSnapshot, ui: &ViewState) -> Option<&'a SidebarRow> {
    ui.visible_roster(snapshot).row(ui.selected_index?)
}

/// Whether a visible card's open delegation section holds something in motion:
/// a live child's head or a running shell job's working animation. Either
/// needs the fast grid whatever the parent's own status, so a sleeping parent
/// waiting on its children still animates them.
fn visible_delegation_motion(snapshot: &SidebarSnapshot, ui: &ViewState) -> bool {
    let roster = ui.visible_roster(snapshot);
    let density = snapshot.theme.display.card_density;
    roster.groups().iter().any(|group| {
        group
            .range()
            .zip(group.rows(&roster).iter().copied())
            .any(|(row_index, row)| {
                let expansion = sections::CardExpansion::resolve(
                    &ui.toggles.delegation_overrides,
                    &ui.toggles.delegation_pages,
                    density,
                    row,
                    sections::row_selection_reach(
                        &roster,
                        group,
                        row_index,
                        ui.selected_index,
                        &ui.held_expansions,
                    ),
                    snapshot.now,
                );
                sections::delegation_motion(
                    row,
                    density,
                    expansion,
                    snapshot.theme.display.stale_after_secs,
                    snapshot.now,
                )
            })
    })
}

/// The provider kind the dashboard's tab focus derives from the selection: the
/// selected row's agent kind (agent rows carry the kind in `SidebarRow::name`),
/// or `None` for a process row or an empty room — the caller holds the last
/// agent kind while available, then falls back to the first tab. Reads the same
/// filtered universe that `selected_index` is an ordinal of, so the dashboard
/// follows selection honestly under a make-up filter.
pub(in crate::sidebar_pane) fn selected_agent_kind(
    snapshot: &SidebarSnapshot,
    ui: &ViewState,
) -> Option<crate::ids::AgentKind> {
    selected_row(snapshot, ui)
        .filter(|row| row.is_agent())
        .map(|row| crate::ids::AgentKind::new_unchecked(&row.name))
}

/// The selected agent card's kind and the backing credential it last reported:
/// the provider block's first choice, and the credential the view remembers.
pub(in crate::sidebar_pane) fn selected_sub_provider<'a>(
    snapshot: &'a SidebarSnapshot,
    ui: &ViewState,
) -> Option<(crate::ids::AgentKind, &'a str)> {
    let row = selected_row(snapshot, ui)?;
    let provider = row.as_agent()?.context.as_ref()?.sub_provider.as_deref()?;
    Some((crate::ids::AgentKind::new_unchecked(&row.name), provider))
}

pub(in crate::sidebar_pane) fn selected_pet_action(
    snapshot: &SidebarSnapshot,
    ui: &ViewState,
) -> PetAction {
    selected_row(snapshot, ui).map_or(PetAction::Idle, row_pet_action)
}

fn row_pet_action(row: &SidebarRow) -> PetAction {
    if let Some(agent) = row.as_agent() {
        let status = agent.status;
        if agent.compacting {
            return PetAction::Review;
        }
        if status == AgentStatus::Waiting {
            return PetAction::Ask;
        }
        if status == AgentStatus::Failed {
            return PetAction::Failed;
        }
        if status == AgentStatus::Paused {
            return PetAction::Waiting;
        }
        if status == AgentStatus::Running
            && agent
                .sub_agents
                .iter()
                .any(|child| child.holds_parent_turn())
        {
            return PetAction::Waiting;
        }
        return match (status, agent.phase) {
            (AgentStatus::Running, TurnPhase::Reasoning) => PetAction::Thinking,
            (AgentStatus::Running, _) => PetAction::Running,
            (AgentStatus::Idle | AgentStatus::Success | AgentStatus::Sleeping, _) => {
                PetAction::Idle
            }
            (AgentStatus::Waiting, _) => PetAction::Ask,
            (AgentStatus::Failed, _) => PetAction::Failed,
            (AgentStatus::Paused, _) => PetAction::Waiting,
        };
    }
    match row.process_state().unwrap_or(ProcessState::Idle) {
        ProcessState::Busy => PetAction::Running,
        ProcessState::Stuck => PetAction::Failed,
        ProcessState::Idle => PetAction::Idle,
    }
}

pub(in crate::sidebar_pane) fn unread_pet_row_ids(
    snapshot: &SidebarSnapshot,
) -> impl Iterator<Item = String> + '_ {
    snapshot
        .worktree_groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .filter(|row| row.unread)
        .map(|row| row.id.clone())
}

/// The provider block the dashboard shows: the manual tab pick while its
/// panel is still on the dashboard, else the rail's lead
/// ([`dashboard_lead`]). A pick changes which tab is open, never the rail's
/// order. `None` only when the dashboard is empty.
pub(in crate::sidebar_pane) fn active_dashboard_tab(
    snapshot: &SidebarSnapshot,
    ui: &ViewState,
) -> Option<crate::ids::LoginKey> {
    dashboard_pick(snapshot, ui).or_else(|| dashboard_lead(snapshot, ui))
}

/// The manual tab pick while its panel is still on the dashboard.
fn dashboard_pick(snapshot: &SidebarSnapshot, ui: &ViewState) -> Option<crate::ids::LoginKey> {
    ui.toggles
        .dashboard_tab
        .as_ref()
        .filter(|tab| dashboard_has_tab(snapshot, &tab.login))
        .map(|tab| tab.login.clone())
}

/// The focused provider the tab rail leads with: the block of the live
/// selection-derived kind ([`selected_agent_kind`]), whichever account the
/// card runs on, else the block of the last agent kind the dashboard followed
/// while one is still present, else the first panel. `None` only when the
/// dashboard is empty.
fn dashboard_lead(snapshot: &SidebarSnapshot, ui: &ViewState) -> Option<crate::ids::LoginKey> {
    let panels = &snapshot.providers;
    selected_agent_kind(snapshot, ui)
        .and_then(|kind| dashboard_tab_of_kind(snapshot, &kind))
        .or_else(|| {
            ui.last_agent_kind
                .as_ref()
                .and_then(|kind| dashboard_tab_of_kind(snapshot, kind))
        })
        .or_else(|| panels.first().map(|panel| panel.login_key()))
}

/// The block a card of `kind` follows to.
pub(in crate::sidebar_pane) fn dashboard_tab_of_kind(
    snapshot: &SidebarSnapshot,
    kind: &crate::ids::AgentKind,
) -> Option<crate::ids::LoginKey> {
    snapshot
        .providers
        .iter()
        .find(|panel| panel.kind == kind.as_str())
        .map(|panel| panel.login_key())
}

/// The tab rail's order, the one the rail paints and `←`/`→` step through: the
/// lead ([`dashboard_lead`]), then the rest in snapshot order.
pub(in crate::sidebar_pane) fn dashboard_rail(
    snapshot: &SidebarSnapshot,
    ui: &ViewState,
) -> Vec<crate::ids::LoginKey> {
    sections::rail_order(&snapshot.providers, dashboard_lead(snapshot, ui).as_ref())
        .map(|panel| panel.login_key())
        .collect()
}

pub(in crate::sidebar_pane) fn dashboard_has_tab(
    snapshot: &SidebarSnapshot,
    login: &crate::ids::LoginKey,
) -> bool {
    snapshot
        .providers
        .iter()
        .any(|panel| panel.login_key() == *login)
}

/// Whether the dashboard paints a tab rail. Pets keep the dashboard tabbed so
/// the pet overlay rides one provider block at a time; without pets, a single
/// provider keeps the historical bare block.
pub(in crate::sidebar_pane) fn dashboard_tabbed(snapshot: &SidebarSnapshot) -> bool {
    dashboard_mode(snapshot) != DashboardMode::Stacked
}

fn dashboard_mode(snapshot: &SidebarSnapshot) -> DashboardMode {
    if snapshot.theme.pets.enabled {
        return DashboardMode::Pet;
    }
    if snapshot
        .theme
        .display
        .provider_tabs
        .tabs(snapshot.providers.len())
    {
        DashboardMode::Tabbed
    } else {
        DashboardMode::Stacked
    }
}

fn dashboard_present(snapshot: &SidebarSnapshot, alert_active: bool) -> bool {
    !alert_active && (!snapshot.providers.is_empty() || snapshot.theme.pets.enabled)
}

pub(in crate::sidebar_pane) fn pets_on_dashboard(
    snapshot: &SidebarSnapshot,
    alert_active: bool,
) -> bool {
    snapshot.theme.pets.enabled && dashboard_present(snapshot, alert_active)
}

pub(in crate::sidebar_pane) fn pet_motion_enabled(
    animations: &ResolvedAnimations,
    action: PetAction,
) -> bool {
    let role = match action {
        PetAction::Idle => AnimationRole::Idle,
        PetAction::Thinking => AnimationRole::Thinking,
        PetAction::Running => AnimationRole::Working,
        PetAction::Waiting => AnimationRole::Delegating,
        PetAction::Review => AnimationRole::Compacting,
        PetAction::Ask => AnimationRole::Waiting,
        PetAction::Failed => AnimationRole::Failed,
    };
    !animations.role(role).motion_quieted()
}

/// The repaint grid while something on screen moves, `None` when nothing does.
/// `frame_ms` is the observed driver-clock time, which the serve loop may sample
/// ahead of `view.frame_ms`.
pub(in crate::sidebar_pane) fn animation_interval(
    snapshot: &SidebarSnapshot,
    view: &ViewState,
    ui: &UiState,
    frame_ms: FrameTime,
    alert_active: bool,
) -> Option<Duration> {
    if view.scroll_ease.in_flight() {
        return Some(SCROLL_EASE_FRAME);
    }
    let refresh_ms = snapshot.theme.display.resolved_refresh_ms();
    let base = crate::sidebar::timing::animation_frame(refresh_ms);
    // Closing and reopening marks lapse at their bounds, so frames keep coming
    // while either is set and the paint pass drops them on time.
    if !view.closing.is_empty() || !view.reopening.is_empty() {
        return Some(base);
    }
    let Some(theme) = ui.cached_theme(&snapshot.theme) else {
        return Some(base);
    };
    // A logo mark rasterizing on its worker lands on the next frame drawn.
    if ui
        .meter_pixels
        .as_ref()
        .is_some_and(|pixels| pixels.logos.loading())
    {
        return Some(base);
    }
    // A scrollbar fade needs the fast grid to read as motion; it is brief and
    // self-terminating, so the cost is bounded to the settle window. Continuous
    // row pulse rides the breath cadence below.
    if view.toggles.help_visible || view.scrollbar.fading(frame_ms, refresh_ms) {
        return Some(base);
    }
    let cadence = animation_cadence(snapshot, &theme.animations);
    if visible_delegation_motion(snapshot, view) || cadence == AnimationCadence::Fast {
        return Some(base);
    }
    // The money rolls click once per `CLICK_PHASES` base frames, so a rolling room
    // samples on the matching money grid — one paint per distinct click, and
    // the one-click settle flash can never fall between samples. A fast room
    // (a working spinner) keeps the fast grid; the roll's painted value simply
    // holds across the extra frames. A slow-cadence room drops to the money
    // grid while a climb is in flight — the cosmetic breath repaints
    // idempotently, and the climb window bounds the extra paints.
    let money_rolling = view.tally.any_rolling(frame_ms, refresh_ms)
        || view.cost_rolls.any_rolling(frame_ms, refresh_ms);
    let money_grid = || crate::sidebar::timing::money_animation_frame(refresh_ms, CLICK_PHASES);
    // The dashboard pet paints on its track cadence, but a money climb in the
    // still-visible cockpit must keep sampling on the money grid, so a rolling
    // room takes the faster of the two.
    if pets_on_dashboard(snapshot, alert_active)
        && let Some(pet_interval) = ui.pet.as_ref().and_then(|pet| pet.frame_interval)
    {
        return Some(if money_rolling {
            pet_interval.min(money_grid())
        } else {
            pet_interval
        });
    }
    if money_rolling {
        return Some(money_grid());
    }
    if cadence == AnimationCadence::Breath {
        return Some(crate::sidebar::timing::breath_animation_frame(refresh_ms));
    }
    None
}

pub(in crate::sidebar_pane) fn draw_to_terminal<B: Backend>(
    terminal: &mut Terminal<B>,
    snapshot: &SidebarSnapshot,
    alert: Option<&Alert>,
    view: &mut ViewState,
    ui: &mut UiState,
) -> Result<(), B::Error> {
    terminal
        .draw(|frame| draw_into(frame, snapshot, alert, view, ui, frame.area()))
        .map(|_| ())
}

pub fn render_fixed<W: Write>(
    writer: W,
    snapshot: &SidebarSnapshot,
    width: u16,
    height: u16,
) -> io::Result<()> {
    let backend = CrosstermBackend::new(writer);
    let viewport = Viewport::Fixed(Rect::new(0, 0, width, height));
    let mut terminal = Terminal::with_options(backend, TerminalOptions { viewport })?;
    Backend::clear_region(terminal.backend_mut(), ClearType::All)?;
    draw_to_terminal(
        &mut terminal,
        snapshot,
        None,
        &mut ViewState {
            selected_index: Some(0),
            ..Default::default()
        },
        &mut UiState::default(),
    )?;
    Ok(())
}

pub fn render_fixed_line_ansi<W: Write>(
    writer: W,
    snapshot: &SidebarSnapshot,
    width: u16,
    height: u16,
) -> io::Result<()> {
    render_line_ansi(writer, snapshot, width, Some(height), None)
}

/// Print matching physical rows of a full frame; `height = None` expands it to fit.
pub fn render_section_line_ansi<W: Write>(
    writer: W,
    snapshot: &SidebarSnapshot,
    width: u16,
    height: Option<u16>,
    section: &str,
) -> io::Result<()> {
    render_line_ansi(writer, snapshot, width, height, Some(section))
}

/// Render the one-shot `rimz sidebar frame --expand` view as line-oriented ANSI.
///
/// Every card uses expanded density, every worktree group bypasses its row cap,
/// and the offscreen viewport grows to the full composed height.
pub fn render_expanded_line_ansi<W: Write>(
    writer: W,
    snapshot: &SidebarSnapshot,
    width: u16,
) -> io::Result<()> {
    render_line_ansi(writer, snapshot, width, None, None)
}

fn render_line_ansi<W: Write>(
    mut writer: W,
    snapshot: &SidebarSnapshot,
    width: u16,
    height: Option<u16>,
    section: Option<&str>,
) -> io::Result<()> {
    let mut expanded = height.is_none().then(|| snapshot.clone());
    if let Some(snapshot) = &mut expanded {
        snapshot.theme.display.card_density = CardDensityMode::Expanded;
    }
    let snapshot = expanded.as_ref().unwrap_or(snapshot);
    let mut view = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    let mut ui = UiState::default();
    if height.is_none() {
        view.toggles.inactive_peek = Some(ui_state::InactivePeek {
            pages: std::num::NonZeroUsize::MAX,
        });
        view.toggles.expanded_groups = snapshot
            .worktree_groups
            .iter()
            .map(|group| group.key.clone())
            .collect();
    }
    let height = height.unwrap_or_else(|| {
        let theme = ui.theme(&snapshot.theme);
        let composed = compose_lines_with_meter(
            snapshot,
            None,
            &view,
            &ui,
            theme.as_ref(),
            width,
            u16::MAX,
            None,
            None,
        );
        u16::try_from(composed.content_height.clamp(1, usize::from(u16::MAX))).unwrap_or(u16::MAX)
    });

    let backend = TestBackend::new(width, height);
    let mut terminal = infallible(Terminal::new(backend));
    infallible(terminal.clear());
    infallible(draw_to_terminal(
        &mut terminal,
        snapshot,
        None,
        &mut view,
        &mut ui,
    ));
    let buffer = terminal.backend().buffer();
    if let Some(section) = section {
        for row in ui
            .frame_rows(buffer)
            .filter(|row| row.label.matches(section))
        {
            row.write_ansi(&mut writer)?;
        }
        return Ok(());
    }
    write_buffer_line_ansi(&mut writer, buffer)
}

fn infallible<T>(result: Result<T, std::convert::Infallible>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => match err {},
    }
}

#[cfg(test)]
mod tests;
