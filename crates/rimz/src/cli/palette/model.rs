//! Published candidates, fuzzy ranking, and the palette's selection state.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use rimz::address::closed::{ClosedAgent, ClosedBlock, ClosedClock, Reopen};
use rimz::address::{
    AddressContext, ChannelOrigin, addressable_agents, agent_handle, resolve_many,
};
use rimz::agents::{
    AgentState, AgentStatus, AskKind, CompactRequest, ModelCatalog, ParkDemotion, find_definition,
    single_line_description,
};
use rimz::config::keys::{KeyChord, KeyMode, RoomKeymap};
use rimz::config::quick::{CurrentValue, QuickSetting};
use rimz::config::tiers::ModelTier;
use rimz::config::{AnimationRole, CombinationKey, MachineConfig};
use rimz::ids::{AskId, MuxName, PaneId};
use rimz::launcher::answer_channel::{LaunchAsk, LaunchRefusal};
use rimz::mux::room_settings::{RoomKeysRecord, RoomKeysState};
use rimz::store::snapshot::{
    AgentCard, CardDescription, InboxKey, InboxTier, NeedsYou, NeedsYouAsk, PrStack, ProcessCard,
    ProcessState, RowCard, SidebarRow, SidebarSnapshot, SidebarSubAgent, SidebarWorktreeGroup,
    SidebarWorktreeKind, WaitClock, WorktreeCi, WorktreeMarker, WorktreePrQueue, WorktreePrState,
    inbox_key, needs_you,
};
use rimz::tui::text_area::{TextAreaOutcome, sanitize_paste};
use rimz::worktree::WorktreeClass;
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthStr;

use crate::cli::agents_cmd::draft::{
    DraftParse, LaunchDraft, Slot, TeamDraft, TeamDraftParse, TeamSlot, lex_spanned, quote_word,
    set_flag, set_team_flag,
};
use crate::cli::catalog::{CatalogEntry, RunKind};
use crate::cli::complete::CompleterId;

use super::Mode;
use super::actions::{
    ActionTarget, CardActionInvoke, CardActionsState, CardCohort, CardPlace, TeamSeatLoadOutcome,
    TeamSeatLoadState, classify_card_place, extract_card_cohort,
};
use super::command_form::{
    COMPLETER_SLOW_THRESHOLD, CommandArgEdit, CommandCompleterResult, CommandFieldState,
    CommandFormFieldId, CommandFormView, CommandParseStatus, CommandPickerKind,
    CommandPickerOptionId, CommandPickerView, CompleterLoadState, ParsedCommandLine,
    WorktreeVerdictResult, WorktreeVerdictState, build_command_form, build_command_picker_view,
    extract_arg_values, format_command_query, missing_required_via_clap, parse_command_argv,
    parse_command_line, preview_args_for_field, rewrite_command_argv, text_edit_for_field,
};
pub(super) use super::commands::CommandGroup;
use super::commands::{
    CommandCatalogCache, CommandEntriesInput, CommandExec, CommandHistoryState, CommandRowData,
    CommandRowKind, build_command_entries, command_args_with_session, effective_run_for_args,
    initial_command_selection, is_teams_launch_args, record_palette_command,
    seed_new_query_for_args, target_address_for_history,
};
use super::keys::{
    KeyRowData, KeyRowKind, KeysData, NOT_TAKEN_NOTICE, NOT_TAKEN_TAIL, PENDING_RELOAD_NOTICE,
    PrefixHint, RoomKey, TAKING_KEYS_NOTICE, build_key_entries, format_resolver_notice,
};
use super::launch::{
    ContinueFocusTarget, ContinuePlan, ContinueReason, ContinueReport, ContinueRunKind,
    ContinueSeatId, ContinueSeatOutcome, ContinueStopKind, LaunchDataState, LaunchSetup,
    PendingLaunch, Place, PlaceOption, Profile, RecentDisplay, RecentRow, SeatOutcomeKind, Team,
    canonicalize_pin_key, classify_continue_reason, fold_model_name, opener_place,
    push_catalog_aliases, recent_display, recent_entry_id, resolve_cwd_path, root_checkout_name,
    same_path, split_new_query, worktree_flag_text,
};
use super::mouse::{
    BreadcrumbTarget, CLICK_GUARD, ClickGuard, DOUBLE_CLICK_WINDOW, FormRowTarget, FrameHits,
    HitTarget, InputFieldHit, LastClick, RowHitId, TabMemory, TabSnapshot, WheelZoneKind,
};
use super::new_draft::{
    CachedWorktreeClass, DefaultPlace, DraftBlock, DraftParser, DraftSummary, LaunchingSummary,
    LaunchingVerb, NewDraftView, OwnedPlace, PreviewKey, PreviewOutcome, PreviewRequest,
    PreviewResult, PreviewState, PreviewTrigger, PreviewViewState, REVALIDATION_TIMEOUT,
    ResolveInput, WORKTREE_CLASS_MAX_AGE, canonical_worktree_key, collect_live_team_lanes,
    edit_touches_model_or_tier_flag, first_unseen_warning, format_revalidation_warning,
    resolve_new_draft,
};
use super::output::{
    ActOutcome, ActRunningState, OutputKeyAction, OutputOrigin, OutputViewState,
    command_path_for_args,
};
use super::picker::{
    ActiveField, FormField, PickerChoice, PickerContext, PickerView, apply_choice_to_query,
    apply_text_field_to_query, build_picker_view,
};
use super::plan::{ExplainChildOutcome, PlanSeatTarget, PlanSpec, PlanTarget, PlanViewState};
use super::prompt_editor::{
    PromptEditorState, PromptHistoryCursor, PromptHistoryId, PromptHistoryState, line_count_label,
    matching_history_indices, resolve_history_selected,
};
#[cfg(test)]
pub(super) use super::score::fuzzy_score;
use super::score::{
    CardField, ClosedField, FieldHit, ProfileField, RecentField, TeamField, score_card,
    score_closed, score_profile, score_recent, score_team, score_worktree_scope,
};
use super::settings::{
    PendingSettingWrite, SettingPickerState, SettingPickerView, SettingsState,
    build_setting_picker_view, is_theme_key, setting_by_key, setting_row_footer,
};
use super::ui::ScrollState;

pub(super) const CLOSED_EMPTY_QUERY_CAP: usize = 10;
pub(super) const CLOSED_WINDOW: Duration = Duration::from_secs(7 * 24 * 3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClosedMute {
    WorktreeGone,
    ParentEnded,
    ParentGone,
    ParentNoLivePane,
    BlockedOther,
    NoSession,
    ProfileUnresolved,
}

impl ClosedMute {
    pub(super) const fn footer_hint(self) -> &'static str {
        match self {
            Self::WorktreeGone => "worktree gone",
            Self::ParentEnded => "parent has ended",
            Self::ParentGone => "parent session is gone",
            Self::ParentNoLivePane => "parent has no live pane",
            Self::BlockedOther => "cannot be reopened",
            Self::NoSession => "no resumable session",
            Self::ProfileUnresolved => "profile does not resolve",
        }
    }

    pub(super) fn notice(self, handle: &str) -> String {
        format!("cannot resume {handle}: {}", self.footer_hint())
    }

    pub(super) fn details_body(self, row: &ClosedRow) -> String {
        match self {
            Self::WorktreeGone => match row.agent.worktree.as_deref().filter(|s| !s.is_empty()) {
                Some(wt) => format!("Its worktree {wt} is gone; reopen is disabled."),
                None => "Its worktree is gone; reopen is disabled.".to_owned(),
            },
            Self::ParentEnded => match row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
                Some(parent) => format!("Parent {parent} has ended; reopen is disabled."),
                None => "Its parent has ended; reopen is disabled.".to_owned(),
            },
            Self::ParentGone => "Its parent session is gone; reopen is disabled.".to_owned(),
            Self::ParentNoLivePane => match row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
                Some(parent) => format!("Parent {parent} has no live pane; reopen is disabled."),
                None => "Its parent has no live pane; reopen is disabled.".to_owned(),
            },
            Self::BlockedOther => "This agent cannot be reopened.".to_owned(),
            Self::NoSession => "No resumable session is saved for this agent.".to_owned(),
            Self::ProfileUnresolved => {
                "Its profile no longer resolves; reopen is disabled.".to_owned()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AgentQualifier {
    None,
    Lane(String),
    PetName(String),
}

impl AgentQualifier {
    pub(super) fn slot_text(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Lane(lane) => Some(format!("#{lane}")),
            Self::PetName(name) => Some(format!("@{name}")),
        }
    }

    pub(super) fn format_label(&self, handle: &str) -> String {
        match self {
            Self::None => handle.to_owned(),
            Self::Lane(lane) => format!("{handle}#{lane}"),
            Self::PetName(name) => rimz::address::handle_with_name(handle, Some(name)),
        }
    }
}

enum LiveLaneOccupancy<'a> {
    One(&'a str),
    Many,
}

impl<'a> LiveLaneOccupancy<'a> {
    fn record(
        map: &mut HashMap<(&'a str, Option<&'a str>), Self>,
        label: &'a str,
        lane: Option<&'a str>,
        id: &'a str,
    ) {
        use std::collections::hash_map::Entry;
        match map.entry((label, lane)) {
            Entry::Vacant(slot) => {
                slot.insert(Self::One(id));
            }
            Entry::Occupied(mut slot) => {
                if matches!(slot.get(), Self::One(existing) if *existing != id) {
                    slot.insert(Self::Many);
                }
            }
        }
    }

    fn has_other(&self, id: &str) -> bool {
        match self {
            Self::One(existing) => *existing != id,
            Self::Many => true,
        }
    }
}

enum HandleLanes {
    One(Option<String>),
    Multiple,
}

impl HandleLanes {
    fn record(map: &mut HashMap<String, Self>, handle: String, lane: Option<String>) {
        use std::collections::hash_map::Entry;
        match map.entry(handle) {
            Entry::Vacant(slot) => {
                slot.insert(Self::One(lane));
            }
            Entry::Occupied(mut slot) => {
                if let Self::One(existing) = slot.get()
                    && *existing != lane
                {
                    slot.insert(Self::Multiple);
                }
            }
        }
    }

    fn has_other_lane(&self, lane: &str) -> bool {
        match self {
            Self::One(existing) => existing.as_deref() != Some(lane),
            Self::Multiple => true,
        }
    }
}

pub(super) struct QualifierIndex<'a> {
    state: &'a PaletteState,
    live_same_lane: HashMap<(&'a str, Option<&'a str>), LiveLaneOccupancy<'a>>,
    lanes_by_handle: HashMap<String, HandleLanes>,
    closed_parsed: HashMap<&'a str, (String, Option<String>)>,
}

impl<'a> QualifierIndex<'a> {
    fn build(state: &'a PaletteState, visible_closed: &[&'a ClosedRow]) -> Self {
        let cards = &state.cards;
        let mut live_same_lane = HashMap::with_capacity(cards.len());
        let mut lanes_by_handle = HashMap::with_capacity(cards.len() + visible_closed.len());
        for card in cards {
            if !card.agent {
                continue;
            }
            LiveLaneOccupancy::record(
                &mut live_same_lane,
                card.label.as_str(),
                card.lane.as_deref(),
                card.id.as_str(),
            );
            let lane = card
                .lane
                .as_deref()
                .filter(|lane| !lane.is_empty())
                .map(str::to_owned);
            HandleLanes::record(&mut lanes_by_handle, card.label.clone(), lane);
        }
        let mut closed_parsed = HashMap::with_capacity(visible_closed.len());
        for row in visible_closed {
            let (base, parsed_lane) = row.parsed_address();
            let lane = state.resolve_closed_lane(row, parsed_lane);
            if let Some(ref known_lane) = lane {
                HandleLanes::record(&mut lanes_by_handle, base.clone(), Some(known_lane.clone()));
            }
            closed_parsed
                .entry(row.agent.session.as_str())
                .or_insert((base, lane));
        }
        Self {
            state,
            live_same_lane,
            lanes_by_handle,
            closed_parsed,
        }
    }

    pub(super) fn card_qualifier(&self, card: &Candidate) -> AgentQualifier {
        if !card.agent {
            return AgentQualifier::None;
        }
        let same_lane_twin = self
            .live_same_lane
            .get(&(card.label.as_str(), card.lane.as_deref()))
            .is_some_and(|occ| occ.has_other(card.id.as_str()));
        if same_lane_twin {
            return if !card.name.is_empty() && rimz::address::name_differs(&card.label, &card.name)
            {
                AgentQualifier::PetName(card.name.clone())
            } else {
                AgentQualifier::None
            };
        }
        let Some(lane) = card.lane.as_deref().filter(|lane| !lane.is_empty()) else {
            return AgentQualifier::None;
        };
        if self
            .lanes_by_handle
            .get(card.label.as_str())
            .is_some_and(|lanes| lanes.has_other_lane(lane))
        {
            AgentQualifier::Lane(lane.to_owned())
        } else {
            AgentQualifier::None
        }
    }

    fn closed_identity(&self, row: &ClosedRow) -> (Cow<'_, str>, Option<Cow<'_, str>>) {
        if let Some((base, lane)) = self.closed_parsed.get(row.agent.session.as_str()) {
            return (
                Cow::Borrowed(base.as_str()),
                lane.as_deref().map(Cow::Borrowed),
            );
        }
        let (base, parsed_lane) = row.parsed_address();
        let lane = self.state.resolve_closed_lane(row, parsed_lane);
        (Cow::Owned(base), lane.map(Cow::Owned))
    }

    pub(super) fn closed_qualifier(&self, row: &ClosedRow) -> AgentQualifier {
        let (base, lane) = self.closed_identity(row);
        self.closed_qualifier_for(&base, lane.as_deref())
    }

    fn closed_qualifier_for(&self, base: &str, lane: Option<&str>) -> AgentQualifier {
        let Some(lane) = lane.filter(|lane| !lane.is_empty()) else {
            return AgentQualifier::None;
        };
        if self
            .lanes_by_handle
            .get(base)
            .is_some_and(|lanes| lanes.has_other_lane(lane))
        {
            AgentQualifier::Lane(lane.to_owned())
        } else {
            AgentQualifier::None
        }
    }

    pub(super) fn card_display_label(&self, card: &Candidate) -> String {
        self.card_qualifier(card).format_label(&card.label)
    }

    pub(super) fn closed_display_label(&self, row: &ClosedRow) -> String {
        let (base, lane) = self.closed_identity(row);
        self.closed_qualifier_for(&base, lane.as_deref())
            .format_label(&base)
    }

    pub(super) fn closed_search_target<'b>(
        &'b self,
        row: &'a ClosedRow,
    ) -> (Cow<'b, str>, Cow<'a, str>) {
        let (base, lane) = self.closed_identity(row);
        let qualifier = self.closed_qualifier_for(&base, lane.as_deref());
        let address = closed_search_address(row, &base, &qualifier);
        (base, address)
    }
}

pub(super) fn closed_search_address<'a>(
    row: &'a ClosedRow,
    base_handle: &str,
    qualifier: &AgentQualifier,
) -> Cow<'a, str> {
    match qualifier {
        AgentQualifier::Lane(_) => {
            let displayed = qualifier.format_label(base_handle);
            if displayed != row.agent.handle {
                Cow::Owned(displayed)
            } else {
                Cow::Borrowed(row.agent.handle.as_str())
            }
        }
        AgentQualifier::PetName(_) | AgentQualifier::None => {
            Cow::Borrowed(row.agent.handle.as_str())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClosedRow {
    pub(super) agent: ClosedAgent,
    pub(super) worktree_path_display: Option<String>,
    pub(super) session_backed: bool,
    pub(super) config_mute: Option<ClosedMute>,
    pub(super) solo_fallback: Option<rimz::harness::resume::SoloFallbackReason>,
}

impl ClosedRow {
    pub(super) fn new(agent: ClosedAgent, session_backed: bool) -> Self {
        let worktree_path_display = agent
            .worktree_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|path| rimz::theme::fmt::home_relative_path(Path::new(path)));
        Self {
            agent,
            worktree_path_display,
            session_backed,
            config_mute: None,
            solo_fallback: None,
        }
    }

    pub(super) fn with_seat_config(
        mut self,
        config: rimz::harness::resume::RecordedSeatConfig,
    ) -> Self {
        match config {
            rimz::harness::resume::RecordedSeatConfig::Ready => {
                self.config_mute = None;
                self.solo_fallback = None;
            }
            rimz::harness::resume::RecordedSeatConfig::SoloFallback(reason) => {
                self.config_mute = None;
                self.solo_fallback = Some(reason);
            }
            rimz::harness::resume::RecordedSeatConfig::ProfileUnresolved => {
                self.config_mute = Some(ClosedMute::ProfileUnresolved);
                self.solo_fallback = None;
            }
        }
        self
    }

    pub(super) fn solo_fallback(&self) -> Option<rimz::harness::resume::SoloFallbackReason> {
        self.mute()
            .is_none()
            .then_some(self.solo_fallback)
            .flatten()
    }

    pub(super) fn solo_list_note(&self) -> Option<&'static str> {
        match self.solo_fallback()? {
            rimz::harness::resume::SoloFallbackReason::TeamNotDefined => {
                Some("reopens as a solo agent · team gone")
            }
            rimz::harness::resume::SoloFallbackReason::RolelessTeam => {
                Some("reopens as a solo agent · team has no roles")
            }
            rimz::harness::resume::SoloFallbackReason::RoleNotInTeam => {
                Some("reopens as a solo agent · role gone")
            }
            rimz::harness::resume::SoloFallbackReason::TeamPostureRejected => {
                Some("reopens as a solo agent · team posture rejected")
            }
        }
    }

    pub(super) fn solo_clause(&self) -> Option<String> {
        let team = self.agent.team.as_deref().filter(|s| !s.is_empty());
        let role = self.agent.role.as_deref().filter(|s| !s.is_empty());
        Some(match self.solo_fallback()? {
            rimz::harness::resume::SoloFallbackReason::TeamNotDefined => match team {
                Some(team) => format!("team {team} is gone"),
                None => "its team is gone".to_owned(),
            },
            rimz::harness::resume::SoloFallbackReason::RolelessTeam => match team {
                Some(team) => format!("team {team} has no roles"),
                None => "its team has no roles".to_owned(),
            },
            rimz::harness::resume::SoloFallbackReason::RoleNotInTeam => match (team, role) {
                (Some(team), Some(role)) => format!("role {role} is gone from {team}"),
                (None, Some(role)) => format!("role {role} is gone"),
                _ => "its role is gone".to_owned(),
            },
            rimz::harness::resume::SoloFallbackReason::TeamPostureRejected => match team {
                Some(team) => format!("team {team} posture rejected"),
                None => "its team posture was rejected".to_owned(),
            },
        })
    }

    pub(super) fn is_child(&self) -> bool {
        self.agent.parent.is_some()
    }

    pub(super) fn parsed_address(&self) -> (String, Option<String>) {
        let (base, channel) = match rimz::address::parse_selector(&self.agent.handle) {
            Ok((selector, channel)) => {
                let base = if self.agent.handle.starts_with('@') && !selector.starts_with('@') {
                    format!("@{selector}")
                } else {
                    selector
                };
                (base, channel)
            }
            Err(_) => (self.agent.handle.clone(), None),
        };
        let lane = channel.filter(|s| !s.is_empty()).or_else(|| {
            self.agent
                .worktree
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        (base, lane)
    }

    pub(super) fn base_handle(&self) -> String {
        self.parsed_address().0
    }

    pub(super) fn display_with_label(&self, label: &str) -> String {
        if self.is_child() {
            format!("↳ {}", label.trim_start_matches('@'))
        } else {
            label.to_owned()
        }
    }

    pub(super) fn row_handle(&self) -> String {
        self.display_with_label(&self.base_handle())
    }

    pub(super) fn display_handle(&self) -> String {
        if self.is_child() {
            format!("↳ {}", self.agent.handle.trim_start_matches('@'))
        } else {
            self.agent.handle.clone()
        }
    }

    pub(super) fn short_session(&self) -> String {
        let raw = self.agent.session.as_str();
        let mut chars = raw.chars();
        let prefix: String = chars.by_ref().take(8).collect();
        if chars.next().is_some() {
            format!("{prefix}…")
        } else {
            prefix
        }
    }

    pub(super) fn mute(&self) -> Option<ClosedMute> {
        match self.agent.blocked {
            Some(ClosedBlock::WorktreeGone) => Some(ClosedMute::WorktreeGone),
            Some(ClosedBlock::ParentEnded) => Some(ClosedMute::ParentEnded),
            Some(ClosedBlock::ParentGone) => Some(ClosedMute::ParentGone),
            Some(ClosedBlock::ParentNoLivePane) => Some(ClosedMute::ParentNoLivePane),
            Some(_) => Some(ClosedMute::BlockedOther),
            None if !self.session_backed => Some(ClosedMute::NoSession),
            None => self.config_mute,
        }
    }

    pub(super) fn reopen_args(&self) -> Vec<String> {
        let mut args = self.agent.reopen.argv();
        if !args.iter().any(|arg| arg == "--bg") {
            args.push("--bg".to_owned());
        }
        args
    }

    pub(super) fn reopen_action(&self) -> Action {
        Action {
            args: self.reopen_args(),
            effect: Effect::Launch,
        }
    }
}

pub(super) fn format_closed_age(clock: ClosedClock, now: Timestamp) -> String {
    match clock {
        ClosedClock::Ended(since) => format_age_bucket(since, now, false),
        ClosedClock::Activity(since) => format_age_bucket(since, now, true),
    }
}

pub(super) fn format_closed_details_ago(clock: ClosedClock, now: Timestamp) -> String {
    match clock {
        ClosedClock::Ended(since) => format_details_ago(since, now),
        ClosedClock::Activity(since) => {
            let base = format_details_ago(since, now);
            if base == "just now" {
                base
            } else {
                format!("~{base}")
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum ClosedState {
    #[default]
    NotLoaded,
    Loading,
    Ready(Vec<ClosedRow>),
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowStatusHead {
    Agent(AnimationRole),
    Process {
        state: ProcessState,
        role: AnimationRole,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowAgeClock {
    None,
    ObservedWait(Timestamp),
    FallbackWait(Timestamp),
    Activity(Timestamp),
}

pub(super) fn format_row_age(clock: RowAgeClock, now: Timestamp) -> Option<(String, bool)> {
    match clock {
        RowAgeClock::None => None,
        RowAgeClock::ObservedWait(since) => Some((format_age_bucket(since, now, false), true)),
        RowAgeClock::FallbackWait(since) => Some((format_age_bucket(since, now, true), false)),
        RowAgeClock::Activity(since) => Some((format_age_bucket(since, now, false), false)),
    }
}

pub(super) fn format_details_ago(since: Timestamp, now: Timestamp) -> String {
    let secs = now.as_second().saturating_sub(since.as_second()).max(0);
    if secs < 60 {
        "just now".to_owned()
    } else {
        format!("{} ago", format_age_bucket(since, now, false))
    }
}

fn format_age_bucket(since: Timestamp, now: Timestamp, approx: bool) -> String {
    let secs = now.as_second().saturating_sub(since.as_second()).max(0);
    let body = if secs < 60 {
        "<1m".to_owned()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        let days = secs / 86_400;
        if days > 99 {
            return ">99d".to_owned();
        }
        format!("{days}d")
    };
    if approx { format!("~{body}") } else { body }
}

fn synth_inbox_key(
    status: Option<AgentStatus>,
    unread: bool,
    last_activity: Timestamp,
    needs: Option<&NeedsYou>,
    ordinal: usize,
) -> InboxKey {
    let card = match status {
        Some(status) => RowCard::Agent(std::sync::Arc::new(AgentCard {
            status,
            ..Default::default()
        })),
        None => RowCard::Process(ProcessCard::default()),
    };
    let row = SidebarRow {
        id: String::new(),
        name: String::new(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity,
        card,
    };
    inbox_key(&row, needs, ordinal)
}

#[cfg(test)]
pub(super) fn status_head_from_str(agent: bool, status: &str) -> RowStatusHead {
    if !agent {
        let state = match status {
            "busy" => ProcessState::Busy,
            "stuck" => ProcessState::Stuck,
            _ => ProcessState::Idle,
        };
        let role = SidebarRow {
            id: String::new(),
            name: String::new(),
            pane: None,
            worktree_path: None,
            checkout: None,
            worktree_branch: None,
            channel: None,
            lane: None,
            unread: false,
            inactive: false,
            archived: false,
            attention_score: 0,
            attention_at_ms: None,
            last_activity: Timestamp::UNIX_EPOCH,
            card: RowCard::Process(ProcessCard {
                state,
                ..Default::default()
            }),
        }
        .status_head();
        return RowStatusHead::Process { state, role };
    }
    if status == "compacting" {
        return RowStatusHead::Agent(AnimationRole::Compacting);
    }
    let parsed = match status {
        "waiting" => AgentStatus::Waiting,
        "failed" => AgentStatus::Failed,
        "running" => AgentStatus::Running,
        "success" => AgentStatus::Success,
        "paused" => AgentStatus::Paused,
        "sleeping" => AgentStatus::Sleeping,
        _ => AgentStatus::Idle,
    };
    RowStatusHead::Agent(rimz::theme::agent_status_head(parsed))
}

pub(super) fn rest_inbox_key(ordinal: usize) -> InboxKey {
    synth_inbox_key(
        Some(AgentStatus::Idle),
        false,
        Timestamp::UNIX_EPOCH,
        None,
        ordinal,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) id: String,
    pub(super) pane: Option<PaneId>,
    pub(super) target: String,
    pub(super) focus_target: Option<String>,
    pub(super) agent: bool,
    pub(super) compact: bool,
    pub(super) label: String,
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) status: String,
    pub(super) description: String,
    pub(super) row_description: String,
    pub(super) lane: Option<String>,
    pub(super) worktree: String,
    pub(super) branch: String,
    pub(super) pr: Option<u64>,
    pub(super) group_key: String,
    pub(super) checkout: Option<PathBuf>,
    pub(super) place: CardPlace,
    pub(super) cohort: Option<CardCohort>,
    pub(super) team: Option<String>,
    pub(super) role: Option<String>,
    pub(super) status_head: RowStatusHead,
    pub(super) age_clock: RowAgeClock,
    pub(super) unread: bool,
    pub(super) inbox_key: InboxKey,
    pub(super) ask_kind: Option<NeedsYouAsk>,
    pub(super) ask_detail: Option<String>,
    pub(super) plan_ask_id: Option<AskId>,
    pub(super) extra_asks: usize,
    pub(super) error_or_pause_reason: Option<String>,
    pub(super) unloaded: bool,
    pub(super) model_display: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) fast: bool,
    pub(super) last_activity: Option<Timestamp>,
    pub(super) registered_at: Option<Timestamp>,
    pub(super) context_percent: Option<u8>,
    pub(super) resumable: bool,
}

impl Candidate {
    pub(super) fn focus_target(&self) -> &str {
        self.focus_target.as_deref().unwrap_or(&self.target)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RoomGroup {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) label_qualifier: Option<String>,
    pub(super) branch: String,
    pub(super) kind: SidebarWorktreeKind,
    pub(super) root_lane: bool,
    pub(super) worktree_backed: bool,
    pub(super) inactive: bool,
    pub(super) team: Option<String>,
    pub(super) ci: Option<WorktreeCi>,
    pub(super) pr_number: Option<u64>,
    pub(super) pr_state: Option<WorktreePrState>,
    pub(super) pr_queue: Option<WorktreePrQueue>,
    pub(super) pr_conflicting: bool,
    pub(super) pr_stack: PrStack,
    pub(super) pr_marker: Option<WorktreeMarker>,
    pub(super) landed_glyph: bool,
    pub(super) stands_without_rows: bool,
    pub(super) place: CardPlace,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RoomRoster {
    pub(super) cards: Vec<Candidate>,
    pub(super) groups: Vec<RoomGroup>,
    pub(super) sidebar_panes: Vec<PaneId>,
}

impl RoomRoster {
    #[cfg(test)]
    pub(super) fn from_cards(cards: Vec<Candidate>) -> Self {
        let mut groups: Vec<RoomGroup> = Vec::new();
        for card in &cards {
            if let Some(existing) = groups.iter_mut().find(|g| g.key == card.group_key) {
                if existing.branch.is_empty() && !card.branch.is_empty() {
                    existing.branch = card.branch.clone();
                }
                if existing.pr_number.is_none() && card.pr.is_some() {
                    existing.pr_number = card.pr;
                }
            } else {
                let kind = match &card.place {
                    CardPlace::OtherCheckout { .. } => SidebarWorktreeKind::External,
                    CardPlace::RoomCheckout { .. }
                    | CardPlace::Worktree { .. }
                    | CardPlace::Unknown => SidebarWorktreeKind::Worktree,
                };
                groups.push(RoomGroup {
                    key: card.group_key.clone(),
                    label: card.worktree.clone(),
                    label_qualifier: None,
                    branch: card.branch.clone(),
                    kind,
                    root_lane: card.group_key == "root",
                    worktree_backed: false,
                    inactive: false,
                    team: None,
                    ci: None,
                    pr_number: card.pr,
                    pr_state: None,
                    pr_queue: None,
                    pr_conflicting: false,
                    pr_stack: PrStack::default(),
                    pr_marker: None,
                    landed_glyph: false,
                    stands_without_rows: false,
                    place: card.place.clone(),
                });
            }
        }
        Self {
            cards,
            groups,
            sidebar_panes: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    Act,
    Show,
    Launch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Action {
    pub(super) args: Vec<String>,
    pub(super) effect: Effect,
}

pub(super) fn suggest_name<'a>(
    input: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let needle = input.to_ascii_lowercase();
    let lowered: Vec<(String, &'a str)> = candidates
        .into_iter()
        .map(|name| (name.to_ascii_lowercase(), name))
        .collect();
    let matched =
        rimz::utils::suggest::nearest_name(&needle, lowered.iter().map(|(low, _)| low.as_str()))?;
    lowered
        .iter()
        .find(|(low, _)| low.as_str() == matched)
        .map(|&(_, orig)| orig)
}

pub(super) fn command_line(args: &[String]) -> String {
    let mut line = String::from("rimz");
    for word in args {
        line.push(' ');
        line.push_str(&quote_word(word));
    }
    line
}

impl Action {
    pub(super) fn command_line(&self) -> String {
        command_line(&self.args)
    }

    pub(super) fn split_trailing_prompt(&self) -> Option<(String, String)> {
        if let [prefix @ .., flag, value] = self.args.as_slice()
            && flag == "--prompt"
        {
            return Some((
                format!("$ {} --prompt ", command_line(prefix)),
                value.clone(),
            ));
        }
        if let [prefix @ .., combined] = self.args.as_slice()
            && let Some(value) = combined.strip_prefix("--prompt=")
        {
            return Some((
                format!("$ {} --prompt=", command_line(prefix)),
                value.to_owned(),
            ));
        }
        if let [cmd, sub, ..] = self.args.as_slice()
            && cmd == "teams"
            && sub == "launch"
            && self.args.len() >= 4
            && let TeamDraftParse::Ready(draft) = TeamDraft::parse(&command_line(&self.args))
            && let Some(prompt) = draft.slots().prompt
            && self.args.last().map(String::as_str) == Some(prompt)
        {
            return Some((
                format!("$ {} ", command_line(&self.args[..self.args.len() - 1])),
                prompt.to_owned(),
            ));
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FooterCommand {
    pub(super) text: String,
    pub(super) prompt: Option<(String, String)>,
    pub(super) muted_suffix: Option<String>,
    pub(super) enabled: bool,
}

impl FooterCommand {
    pub(super) fn from_action(action: &Action, enabled: bool) -> Self {
        if let Some((prefix, value)) = action.split_trailing_prompt() {
            if value.contains('\n') {
                let first_line = value.split('\n').next().unwrap_or("");
                let preview = format!("{first_line}…");
                return Self {
                    text: format!("{prefix}{}", quote_word(&preview)),
                    prompt: Some((prefix, first_line.to_owned())),
                    muted_suffix: None,
                    enabled,
                };
            }
            return Self {
                text: format!("$ {}", action.command_line()),
                prompt: Some((prefix, value)),
                muted_suffix: None,
                enabled,
            };
        }
        Self {
            text: format!("$ {}", action.command_line()),
            prompt: None,
            muted_suffix: None,
            enabled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MatchField {
    Card(CardField),
    Closed(ClosedField),
    Profile(ProfileField),
    Recent(RecentField),
    Team(TeamField),
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NewRowRef {
    Pin(usize),
    Recent(usize),
    Profile(usize),
    Team(usize),
}

pub(super) enum SelectedNewRow<'a> {
    Recent {
        row: &'a RecentRow,
        profile: &'a Profile,
        display: RecentDisplay,
    },
    Profile(&'a Profile),
    Team(&'a Team),
}

impl<'a> SelectedNewRow<'a> {
    pub(super) fn profile(&self) -> Option<&'a Profile> {
        match self {
            Self::Recent { profile, .. } | Self::Profile(profile) => Some(profile),
            Self::Team(_) => None,
        }
    }

    pub(super) fn name(&self) -> &'a str {
        match self {
            Self::Recent { profile, .. } | Self::Profile(profile) => &profile.name,
            Self::Team(team) => &team.name,
        }
    }

    pub(super) fn row_key(&self) -> Option<&'a rimz::config::CombinationKey> {
        match self {
            Self::Recent { row, .. } => Some(&row.key),
            Self::Profile(_) | Self::Team(_) => None,
        }
    }

    pub(super) fn row_id(&self) -> String {
        match self {
            Self::Recent { row, .. } => recent_entry_id(&row.key),
            Self::Profile(profile) => format!("profile:{}", profile.name),
            Self::Team(team) => format!("team:{}", team.name),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MatchHighlight {
    pub(super) field: MatchField,
    pub(super) indices: Vec<usize>,
    pub(super) extra: Vec<(MatchField, Vec<usize>)>,
}

impl MatchHighlight {
    pub(super) fn from_indices(field: MatchField, indices: Vec<usize>) -> Option<Self> {
        (!indices.is_empty()).then_some(Self {
            field,
            indices,
            extra: Vec::new(),
        })
    }

    pub(super) fn from_hits<F>(
        hits: Vec<FieldHit<F>>,
        mut wrap: impl FnMut(F) -> MatchField,
    ) -> Option<Self> {
        let mut iter = hits.into_iter().filter(|hit| !hit.indices.is_empty());
        let first = iter.next()?;
        let extra = iter.map(|hit| (wrap(hit.field), hit.indices)).collect();
        Some(Self {
            field: wrap(first.field),
            indices: first.indices,
            extra,
        })
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (MatchField, &[usize])> {
        std::iter::once((self.field, self.indices.as_slice())).chain(
            self.extra
                .iter()
                .map(|(field, indices)| (*field, indices.as_slice())),
        )
    }

    pub(super) fn indices_for(&self, field: MatchField) -> &[usize] {
        self.iter()
            .find_map(|(hit_field, indices)| (hit_field == field).then_some(indices))
            .unwrap_or(&[])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NewSection {
    BestMatch,
    Recent,
    Profiles,
    Teams,
}

pub(super) struct Entry {
    pub(super) id: String,
    pub(super) label: String,
    #[cfg(test)]
    pub(super) meta: String,
    #[cfg(test)]
    pub(super) detail: String,
    pub(super) group: Option<CommandGroup>,
    pub(super) new_row: Option<NewRowRef>,
    pub(super) new_section: Option<NewSection>,
    pub(super) recent_display: Option<RecentDisplay>,
    pub(super) rowless_group: Option<String>,
    pub(super) closed_session: Option<String>,
    pub(super) command_muted_suffix: Option<String>,
    pub(super) continue_launch: Option<Box<PendingLaunch>>,
    pub(super) highlight: Option<MatchHighlight>,
    pub(super) action: Option<Action>,
    pub(super) command_row: Option<Box<CommandRowData>>,
    pub(super) key_row: Option<Box<KeyRowData>>,
}

pub(super) const REPEAT_NONE_NOTICE: &str =
    "no palette launch to repeat in this room; pick one here";

pub(super) enum ChildOutcome {
    Success,
    Failure(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SplitHostFailure {
    pub(super) cause: String,
    pub(super) error: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LaunchChildOutcome {
    Success,
    Declined,
    Refused {
        refusal: LaunchRefusal,
    },
    Failed {
        exit_code: Option<i32>,
        stderr: String,
    },
    SplitFailed {
        exit_code: Option<i32>,
        stderr: String,
        host_failure: Option<SplitHostFailure>,
    },
    SpawnError(String),
    ContinueClean(Box<ContinueReport>),
    ContinueOutcome(Box<ContinueReport>),
    ContinueRefused {
        refusal: LaunchRefusal,
        report: Box<ContinueReport>,
        resume_plan: Box<ContinuePlan>,
    },
}

impl LaunchChildOutcome {
    #[cfg(test)]
    pub(super) fn from_exit(exit_code: Option<i32>, stderr: String) -> Self {
        Self::from_exit_with_refusal(exit_code, stderr, None)
    }

    pub(super) fn from_exit_with_refusal(
        exit_code: Option<i32>,
        stderr: String,
        refusal: Option<LaunchRefusal>,
    ) -> Self {
        let declined_code = i32::from(rimz::launcher::LaunchOutcome::DECLINED_EXIT_CODE);
        match (exit_code, refusal) {
            (Some(0), _) => Self::Success,
            (Some(code), _) if code == declined_code => Self::Declined,
            (Some(1), Some(refusal)) => Self::Refused { refusal },
            (other, _) => Self::Failed {
                exit_code: other,
                stderr,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CheckingStatus {
    pub(super) profile: String,
    pub(super) model: Option<String>,
    pub(super) elapsed: Duration,
    pub(super) frame: usize,
}

impl CheckingStatus {
    pub(super) fn is_visible(&self) -> bool {
        self.elapsed >= super::output::ACT_RUNNING_SHOW_AFTER
    }

    pub(super) fn footer_text(&self) -> String {
        match &self.model {
            Some(model) => format!("checking {} on {model}…", self.profile),
            None => format!("checking {}…", self.profile),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RevalidationDecision {
    Launch(PendingLaunch),
    Check(Vec<PreviewRequest>),
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RevalidationTick {
    Idle,
    Waiting,
    Redraw,
    TimedOut(PendingLaunch),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreviewApplyOutcome {
    Ignored,
    Updated,
    Launch(PendingLaunch),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchFailureOwner {
    pub(super) mode: Mode,
    pub(super) entry_id: Option<String>,
    pub(super) card_target: Option<String>,
}

impl LaunchFailureOwner {
    fn matches(&self, mode: Mode, entry_id: Option<&str>, card_target: Option<&str>) -> bool {
        self.mode == mode
            && self.entry_id.as_deref() == entry_id
            && (self.mode != Mode::Commands || self.card_target.as_deref() == card_target)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchingStatus {
    pub(super) summary: LaunchingSummary,
    pub(super) elapsed: Duration,
    pub(super) frame: usize,
    pub(super) owner: Option<LaunchFailureOwner>,
}

impl LaunchingStatus {
    pub(super) fn is_visible(&self) -> bool {
        self.elapsed >= super::output::ACT_RUNNING_SHOW_AFTER
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchFailure {
    pub(super) exit_code: Option<i32>,
    pub(super) notice: String,
    pub(super) detail: String,
    pub(super) owner: Option<LaunchFailureOwner>,
}

impl LaunchFailure {
    pub(super) fn is_work_in_progress_refusal(&self) -> bool {
        extract_error_line(&self.detail).is_some_and(|line| line.contains("has work in progress"))
    }
}

pub(super) const CONTINUE_FOCUS_TIMEOUT: Duration = Duration::from_millis(2000);
pub(super) const CONTINUE_FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinueOutcomeState {
    pub(super) report: ContinueReport,
    pub(super) selected: Option<ContinueSeatId>,
    pub(super) scroll: usize,
}

impl ContinueOutcomeState {
    pub(super) fn new(report: ContinueReport) -> Self {
        let initial = report.initial_selected();
        let selected = report.seats.get(initial).map(ContinueSeatOutcome::id);
        Self {
            report,
            selected,
            scroll: 0,
        }
    }

    pub(super) fn selected_index(&self) -> usize {
        if self.report.seats.is_empty() {
            return 0;
        }
        self.selected
            .as_ref()
            .and_then(|target| {
                self.report
                    .seats
                    .iter()
                    .position(|seat| seat.id() == *target)
            })
            .unwrap_or(0)
    }

    pub(super) fn selected_seat(&self) -> Option<&ContinueSeatOutcome> {
        self.report.seats.get(self.selected_index())
    }

    pub(super) fn select_seat(&mut self, id: &ContinueSeatId) -> bool {
        if !self.report.seats.iter().any(|seat| seat.id() == *id) {
            return false;
        }
        self.selected = Some(id.clone());
        true
    }
}

pub(super) fn reopen_pending_launch(row: &ClosedRow, label: String) -> PendingLaunch {
    PendingLaunch::continue_seats(
        ContinuePlan::for_reopen(row, label.clone()),
        LaunchingSummary::for_reopen(label),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinueFocusWait {
    pub(super) status: LaunchingStatus,
    pub(super) report: ContinueReport,
    pub(super) target: ContinueFocusTarget,
    pub(super) started_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ContinueFocusDecision {
    Idle,
    Waiting,
    Focus(PaneId),
    TimedOut,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum LaunchExecState {
    #[default]
    Idle,
    Launching(LaunchingStatus),
    WaitingFocus(Box<ContinueFocusWait>),
    Failed(LaunchFailure),
    ContinueResult(Box<ContinueReport>),
}

fn format_started_seat_list(seats: &[String]) -> String {
    if seats.len() == 1 {
        seats[0].clone()
    } else {
        format!("{} seats", seats.len())
    }
}

fn continue_report_notice(report: &ContinueReport) -> Option<Notice> {
    match &report.stop {
        ContinueStopKind::Completed => {
            if let Some(summary) = report.prior_outcome_summary()
                && report.has_fresh()
            {
                return Some(Notice {
                    tone: NoticeTone::Warn,
                    text: summary,
                });
            }
            if report.is_clean() {
                let text = if report.is_reopen() {
                    format!(
                        "{} resumed; pane is still publishing",
                        report.instance_label()
                    )
                } else {
                    format!(
                        "{} resumed; panes are still publishing",
                        report.instance_label()
                    )
                };
                return Some(Notice {
                    tone: NoticeTone::Warn,
                    text,
                });
            }
            None
        }
        ContinueStopKind::Declined { seat } => {
            if let Some(prior) = report.prior_outcome_summary_brief() {
                Some(Notice {
                    tone: if report.has_fresh() {
                        NoticeTone::Warn
                    } else {
                        NoticeTone::Muted
                    },
                    text: format!("stopped at {seat}; {prior}"),
                })
            } else if report.is_reopen() {
                Some(Notice {
                    tone: NoticeTone::Muted,
                    text: format!("reopen stopped for {seat}; nothing changed"),
                })
            } else {
                Some(Notice {
                    tone: NoticeTone::Muted,
                    text: format!("stopped at {seat}; nothing changed"),
                })
            }
        }
        ContinueStopKind::Refused { seat } => report.prior_outcome_summary().map(|prior| Notice {
            tone: if report.has_fresh() {
                NoticeTone::Warn
            } else {
                NoticeTone::Muted
            },
            text: format!("launch refused at {seat}; {prior}"),
        }),
        ContinueStopKind::Failed { .. } => None,
    }
}

fn build_continue_failure(
    report: &ContinueReport,
    owner: Option<LaunchFailureOwner>,
) -> Option<LaunchFailure> {
    let ContinueStopKind::Failed {
        seat,
        exit_code,
        stderr,
        unattempted,
    } = &report.stop
    else {
        return None;
    };
    if report.is_reopen() {
        let reason = report
            .seats
            .first()
            .and_then(|outcome| match &outcome.kind {
                SeatOutcomeKind::NotReopened { reason } => Some(reason.clone()),
                _ => None,
            })
            .unwrap_or_else(|| {
                classify_continue_reason(&extract_failure_notice(*exit_code, stderr))
            });
        let notice = match *exit_code {
            Some(code) => format!("{} · exit {code}", reason.short),
            None => reason.short,
        };
        return Some(LaunchFailure {
            exit_code: *exit_code,
            notice,
            detail: reason.detail,
            owner,
        });
    }
    let summary = extract_failure_notice(*exit_code, stderr);
    let mut qualifiers = Vec::new();
    if *unattempted > 0 {
        let noun = if *unattempted == 1 { "seat" } else { "seats" };
        qualifiers.push(format!("{unattempted} {noun} not attempted"));
    }
    if let Some(prior) = report.prior_outcome_summary() {
        qualifiers.push(prior);
    }
    let notice = if qualifiers.is_empty() {
        format!("launch failed on {seat}: {summary}")
    } else {
        format!(
            "launch failed on {seat} ({}): {summary}",
            qualifiers.join("; ")
        )
    };
    let reordered = reorder_failure_stderr(stderr);
    let stderr_detail = if reordered.is_empty() {
        summary
    } else {
        reordered
    };
    let header_line = if *unattempted > 0 {
        let noun = if *unattempted == 1 { "seat" } else { "seats" };
        format!("{seat} · {unattempted} {noun} not attempted")
    } else {
        seat.clone()
    };
    Some(LaunchFailure {
        exit_code: *exit_code,
        notice,
        detail: format!("{header_line}\n{stderr_detail}"),
        owner,
    })
}

fn card_matches_seat(card: &Candidate, team: &str, role: &str, lane: &str) -> bool {
    if card.pane.is_none() {
        return false;
    }
    let card_team = card
        .cohort
        .as_ref()
        .map(|cohort| cohort.team.as_str())
        .or(card.team.as_deref());
    if card_team != Some(team) {
        return false;
    }
    let lane_matches = card.cohort.as_ref().is_some_and(|cohort| {
        cohort.lane.as_deref() == Some(lane) || cohort.worktree_lane(&card.place) == Some(lane)
    }) || card.worktree == lane
        || matches!(&card.place, CardPlace::Worktree { name, .. } if name == lane);
    if !lane_matches {
        return false;
    }
    if let Some(card_role) = card.role.as_deref() {
        return card_role == role;
    }
    let bare = card.label.strip_prefix('@').unwrap_or(&card.label);
    let bare = bare.split_once('#').map_or(bare, |(head, _)| head);
    bare == role || card.name == role
}

fn focus_pane_action(pane: &PaneId) -> Action {
    Action {
        args: vec!["pane".to_owned(), "focus".to_owned(), pane.to_string()],
        effect: Effect::Act,
    }
}

pub(super) fn extract_error_line(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr.lines().collect();
    if let Some(idx) = lines.iter().rposition(|line| line.starts_with("error:")) {
        let first = lines[idx]["error:".len()..].trim();
        if !first.is_empty() {
            return Some(first.to_owned());
        }
        for cont in &lines[idx + 1..] {
            if cont.starts_with("  ") {
                let trimmed = cont.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            } else if !cont.trim().is_empty() {
                break;
            }
        }
    }

    let mut in_warning = false;
    for line in &lines {
        if line.starts_with("rimz: warning:") || line.starts_with("warning:") {
            in_warning = true;
            continue;
        }
        if in_warning {
            if line.starts_with("  ") || line.trim().is_empty() {
                continue;
            }
            in_warning = false;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }

    None
}

pub(super) fn extract_failure_notice(exit_code: Option<i32>, stderr: &str) -> String {
    if let Some(line) = extract_error_line(stderr) {
        return line;
    }

    match exit_code {
        Some(code) => format!("exit {code}"),
        None => "terminated by signal".to_owned(),
    }
}

fn first_error_cause(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr.lines().collect();
    let idx = lines.iter().rposition(|line| line.starts_with("error:"))?;
    lines[idx + 1..]
        .iter()
        .take_while(|line| line.starts_with("  "))
        .map(|line| line.trim())
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn reorder_failure_stderr(stderr: &str) -> String {
    let mut error_lines = Vec::new();
    let mut other_lines = Vec::new();
    let mut in_error = false;
    for line in stderr.trim().lines() {
        if line.starts_with("error:") {
            in_error = true;
            error_lines.push(line);
        } else if in_error && line.starts_with("  ") {
            error_lines.push(line);
        } else {
            in_error = false;
            other_lines.push(line);
        }
    }
    error_lines.extend(other_lines);
    error_lines.join("\n")
}

/// The snapshot's addressable agents, which every card looks its identity up in.
struct Roster<'a> {
    snapshot: &'a SidebarSnapshot,
    peers: Vec<&'a AgentState>,
}

struct Identity {
    target: String,
    label: String,
    name: String,
    agent: bool,
    compact: bool,
}

impl<'a> Roster<'a> {
    fn agent(&self, id: &str) -> Option<&'a AgentState> {
        self.peers
            .iter()
            .copied()
            .find(|agent| agent.agent_id.as_str() == id)
    }

    /// The first form that names exactly this agent whatever lane the child runs in: a handle
    /// counts only with its `#lane`, since a bare one scopes to the reader's lane.
    fn target(&self, agent: &AgentState, pane: Option<&PaneId>) -> String {
        let any_lane = AddressContext {
            channel: None,
            origin: ChannelOrigin::Explicit,
        };
        let handle =
            rimz::address::lane_label(agent).map(|_| agent_handle(agent, &self.peers, true));
        let session = (!agent.agent_id.is_provisional()).then(|| format!("@{}", agent.agent_id));
        [handle, session]
            .into_iter()
            .flatten()
            .find(|form| {
                resolve_many(self.snapshot, form, None, &any_lane)
                    .is_ok_and(|matches| matches.as_slice() == [agent])
            })
            .unwrap_or_else(|| {
                pane.map(ToString::to_string)
                    .unwrap_or_else(|| agent.agent_id.to_string())
            })
    }

    /// A row with no agent behind it (a process, a wired pane before its session binds) has only
    /// its pane to name it by.
    fn identity(
        &self,
        agent: Option<&AgentState>,
        pane: Option<&PaneId>,
        fallback_id: &str,
        fallback_label: &str,
    ) -> Identity {
        let Some(agent) = agent else {
            return Identity {
                target: pane
                    .map(ToString::to_string)
                    .unwrap_or_else(|| fallback_id.to_owned()),
                label: fallback_label.to_owned(),
                name: String::new(),
                agent: pane.is_none(),
                compact: false,
            };
        };
        Identity {
            target: self.target(agent, pane),
            label: agent_handle(agent, &self.peers, false),
            name: agent.name.clone().unwrap_or_default(),
            agent: true,
            compact: find_definition(agent.kind.as_str()).is_some_and(|definition| {
                definition
                    .plan_compact(CompactRequest::Plain)
                    .is_available()
                    && definition.spec().capabilities.native_signals.turn_started
            }),
        }
    }
}

#[cfg(test)]
pub(super) fn candidates(snapshot: &SidebarSnapshot) -> Vec<Candidate> {
    room_roster_with_root(snapshot, None).cards
}

#[cfg(test)]
pub(super) fn room_roster_with_root(
    snapshot: &SidebarSnapshot,
    fallback_root: Option<&Path>,
) -> RoomRoster {
    room_roster_with_root_at(snapshot, fallback_root, snapshot.now)
}

pub(super) fn room_roster_with_root_at(
    snapshot: &SidebarSnapshot,
    fallback_root: Option<&Path>,
    now: Timestamp,
) -> RoomRoster {
    let roster = Roster {
        snapshot,
        peers: addressable_agents(snapshot),
    };
    let cohorts = rimz::address::team_cohorts(snapshot.agents.iter());
    let demotion = ParkDemotion::default();
    let mut cards = Vec::new();
    let mut groups = Vec::with_capacity(snapshot.worktree_groups.len());
    let mut ordinal = 0usize;
    for group in snapshot.worktree_groups.iter() {
        let group_branch = group
            .branch
            .clone()
            .or_else(|| {
                group
                    .rows
                    .iter()
                    .find_map(|row| row.worktree_branch.clone())
            })
            .unwrap_or_default();
        let group_checkout = group
            .place
            .as_ref()
            .map(|place| place.path.as_path())
            .or_else(|| {
                group
                    .root_lane
                    .then(|| snapshot.project_root.as_deref().or(fallback_root))
                    .flatten()
            });
        let group_place =
            classify_card_place(snapshot, fallback_root, Some(group), None, group_checkout);
        let landed_glyph = group.shows_merged_glyph();
        let stands_without_rows =
            group.pr_state == Some(WorktreePrState::Open) || !group.workflows.is_empty();
        groups.push(RoomGroup {
            key: group.key.clone(),
            label: group.label.clone(),
            label_qualifier: group.label_qualifier.clone(),
            branch: group_branch,
            kind: group.kind,
            root_lane: group.root_lane,
            worktree_backed: group.worktree_backed(),
            inactive: group.inactive.is_some(),
            team: group.team.clone(),
            ci: group.ci,
            pr_number: group.pr_number,
            pr_state: group.pr_state,
            pr_queue: group.pr_queue,
            pr_conflicting: group.pr_conflicting,
            pr_stack: group.pr_stack.clone(),
            pr_marker: group.pr_marker(),
            landed_glyph,
            stands_without_rows,
            place: group_place,
        });
        for row in group.rows.iter() {
            let row_ordinal = row.pane.as_ref().map(|_| {
                let current = ordinal;
                ordinal += 1;
                current
            });
            let mut child_cards = Vec::new();
            for child in row.sub_agents() {
                if child.pane.is_none() {
                    continue;
                }
                child_cards.push(child_card(
                    &roster,
                    fallback_root,
                    group,
                    row,
                    child,
                    &demotion,
                    now,
                    ordinal,
                ));
                ordinal += 1;
            }
            if let (Some(pane), Some(row_ordinal)) = (&row.pane, row_ordinal) {
                let delegated_to_own_card = row.delegated_wait().is_some_and(|wait| {
                    child_cards.iter().any(|card| {
                        card.id == wait.child_id && card.inbox_key.tier() == InboxTier::NeedsYou
                    })
                });
                cards.push(row_card(
                    &roster,
                    fallback_root,
                    group,
                    row,
                    &pane.pane_id,
                    &cohorts,
                    &demotion,
                    now,
                    row_ordinal,
                    delegated_to_own_card,
                ));
            }
            cards.extend(child_cards);
        }
    }
    for card in &cards {
        if !groups.iter().any(|g| g.key == card.group_key) {
            groups.push(RoomGroup {
                key: card.group_key.clone(),
                label: card.worktree.clone(),
                label_qualifier: None,
                branch: card.branch.clone(),
                kind: SidebarWorktreeKind::Channel,
                root_lane: false,
                worktree_backed: false,
                inactive: false,
                team: None,
                ci: None,
                pr_number: card.pr,
                pr_state: None,
                pr_queue: None,
                pr_conflicting: false,
                pr_stack: PrStack::default(),
                pr_marker: None,
                landed_glyph: false,
                stands_without_rows: false,
                place: card.place.clone(),
            });
        }
    }
    RoomRoster {
        cards,
        groups,
        sidebar_panes: Vec::new(),
    }
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn non_epoch(ts: Timestamp) -> Option<Timestamp> {
    (ts != Timestamp::UNIX_EPOCH).then_some(ts)
}

#[expect(
    clippy::too_many_arguments,
    reason = "projects one sidebar row into a palette candidate with snapshot context"
)]
fn row_card(
    roster: &Roster<'_>,
    fallback_root: Option<&Path>,
    group: &SidebarWorktreeGroup,
    row: &SidebarRow,
    pane: &PaneId,
    cohorts: &[rimz::address::TeamCohort<'_>],
    demotion: &ParkDemotion,
    now: Timestamp,
    ordinal: usize,
    delegated_to_own_card: bool,
) -> Candidate {
    let card = row.as_agent();
    let agent_state = roster.agent(&row.id);
    let needs = agent_state.and_then(|agent| needs_you(agent, Some(row), None, demotion, now));
    let key = if delegated_to_own_card {
        rest_inbox_key(ordinal)
    } else {
        inbox_key(row, needs.as_ref(), ordinal)
    };
    let focus_target = (!delegated_to_own_card && key.tier() == InboxTier::NeedsYou)
        .then(|| row.attention_pane())
        .flatten()
        .filter(|attention_pane| *attention_pane != pane)
        .map(|attention_pane| {
            row.delegated_wait()
                .and_then(|wait| roster.agent(&wait.child_id))
                .map_or_else(
                    || attention_pane.to_string(),
                    |child_state| roster.target(child_state, Some(attention_pane)),
                )
        });
    let status = card.map_or_else(
        || match row.process_state().unwrap_or_default() {
            ProcessState::Idle => "idle",
            ProcessState::Busy => "busy",
            ProcessState::Stuck => "stuck",
        },
        |card| row.attention_status().unwrap_or(card.status).as_str(),
    );
    let description_text = card
        .and_then(|card| {
            card.description
                .as_deref()
                .or(card.task.as_deref())
                .or(card.first_prompt.as_deref())
        })
        .or_else(|| {
            row.as_process()
                .and_then(|card| card.command_detail.as_deref())
        })
        .and_then(single_line_description)
        .unwrap_or_default();
    let (
        status_head,
        age_clock,
        row_description,
        ask_kind,
        ask_detail,
        plan_ask_id,
        extra_asks,
        error_or_pause_reason,
        unloaded,
        model_display,
        effort,
        fast,
        registered_at,
    ) = match card {
        Some(card) => {
            let eff = row.attention_status().unwrap_or(card.status);
            let head = if card.compacting && !eff.is_actionable() {
                AnimationRole::Compacting
            } else {
                rimz::theme::agent_status_head(eff)
            };
            let age_clock = if head == AnimationRole::Compacting {
                RowAgeClock::None
            } else {
                match eff {
                    AgentStatus::Waiting => match needs.as_ref() {
                        Some(needs) => match needs.clock {
                            WaitClock::Asked | WaitClock::Raised | WaitClock::ReviewShown => {
                                RowAgeClock::ObservedWait(needs.since)
                            }
                            WaitClock::NoRequest | WaitClock::Activity => {
                                RowAgeClock::FallbackWait(needs.since)
                            }
                        },
                        None => RowAgeClock::FallbackWait(row.last_activity),
                    },
                    AgentStatus::Running => RowAgeClock::None,
                    AgentStatus::Failed
                    | AgentStatus::Paused
                    | AgentStatus::Success
                    | AgentStatus::Idle
                    | AgentStatus::Sleeping => RowAgeClock::Activity(row.last_activity),
                }
            };
            let plan_excerpt = (eff == AgentStatus::Waiting)
                .then(|| card.plan_excerpt())
                .flatten();
            let plan_ask_id = plan_excerpt.and_then(|_| {
                agent_state
                    .and_then(|state| state.open_ask.as_ref())
                    .filter(|ask| ask.kind == AskKind::PlanApproval)
                    .map(|ask| ask.id.clone())
            });
            let row_desc = plan_excerpt
                .map(str::to_owned)
                .or_else(|| card.open_ask().and_then(single_line_description))
                .or_else(|| {
                    needs
                        .as_ref()
                        .filter(|n| n.status.is_actionable())
                        .and_then(|n| n.reason.as_deref())
                        .and_then(single_line_description)
                })
                .or_else(|| match card.description(now) {
                    CardDescription::Error(text)
                    | CardDescription::Retrying(text)
                    | CardDescription::Wait(text)
                    | CardDescription::Activity(text)
                    | CardDescription::PredecessorEnded(text) => single_line_description(&text),
                    CardDescription::None => None,
                })
                .unwrap_or_else(|| description_text.clone());
            let ask_kind = needs.as_ref().and_then(|n| n.ask.clone());
            let ask_detail = if eff == AgentStatus::Waiting {
                plan_excerpt
                    .map(str::to_owned)
                    .or_else(|| non_empty_trimmed(card.open_ask()))
                    .or_else(|| non_empty_trimmed(needs.as_ref().and_then(|n| n.reason.as_deref())))
                    .or_else(|| card.delegated_wait.as_ref().map(|wait| wait.label()))
            } else {
                None
            };
            let extra_asks = if eff == AgentStatus::Waiting {
                let card_extra = card.extra_questions + card.queued_asks.len();
                let state_extra = agent_state.map_or(0, |a| {
                    a.open_ask.as_ref().map_or(0, |ask| ask.extra_questions) + a.queued_asks.len()
                });
                card_extra.max(state_extra)
            } else {
                0
            };
            let error_or_pause_reason = if matches!(eff, AgentStatus::Failed | AgentStatus::Paused)
            {
                non_empty_trimmed(card.turn_error_label.as_deref())
                    .or_else(|| match card.description(now) {
                        CardDescription::Error(text) => non_empty_trimmed(Some(text.as_str())),
                        _ => None,
                    })
                    .or_else(|| non_empty_trimmed(needs.as_ref().and_then(|n| n.reason.as_deref())))
            } else {
                None
            };
            let model_display = non_empty_trimmed(
                card.context
                    .as_ref()
                    .and_then(|ctx| ctx.model_display_name.as_deref()),
            )
            .or_else(|| {
                non_empty_trimmed(
                    agent_state
                        .and_then(|state| state.context.as_ref())
                        .and_then(|ctx| ctx.model_display_name.as_deref()),
                )
            })
            .or_else(|| non_empty_trimmed(card.model.as_deref()))
            .or_else(|| non_empty_trimmed(agent_state.and_then(|state| state.model.as_deref())))
            .or_else(|| {
                non_empty_trimmed(
                    card.context
                        .as_ref()
                        .and_then(|ctx| ctx.model_id.as_deref()),
                )
            })
            .or_else(|| {
                non_empty_trimmed(
                    agent_state
                        .and_then(|state| state.context.as_ref())
                        .and_then(|ctx| ctx.model_id.as_deref()),
                )
            });
            let effort =
                non_empty_trimmed(card.context.as_ref().and_then(|ctx| ctx.effort.as_deref()))
                    .or_else(|| {
                        non_empty_trimmed(
                            agent_state
                                .and_then(|state| state.context.as_ref())
                                .and_then(|ctx| ctx.effort.as_deref()),
                        )
                    })
                    .or_else(|| non_empty_trimmed(card.effort.as_deref()))
                    .or_else(|| {
                        non_empty_trimmed(agent_state.and_then(|state| state.effort.as_deref()))
                    });
            let fast = card
                .context
                .as_ref()
                .and_then(|ctx| ctx.fast)
                .or_else(|| {
                    agent_state
                        .and_then(|state| state.context.as_ref())
                        .and_then(|ctx| ctx.fast)
                })
                .unwrap_or(card.fast);
            let registered_at = card
                .registered_at
                .or_else(|| agent_state.and_then(|state| state.registered_at))
                .and_then(non_epoch);
            (
                RowStatusHead::Agent(head),
                age_clock,
                row_desc,
                ask_kind,
                ask_detail,
                plan_ask_id,
                extra_asks,
                error_or_pause_reason,
                card.unloaded,
                model_display,
                effort,
                fast,
                registered_at,
            )
        }
        None => (
            RowStatusHead::Process {
                state: row.process_state().unwrap_or_default(),
                role: row.status_head(),
            },
            RowAgeClock::None,
            description_text.clone(),
            None,
            None,
            None,
            0,
            None,
            false,
            None,
            None,
            false,
            None,
        ),
    };
    let Identity {
        target,
        label,
        name,
        agent,
        compact,
    } = roster.identity(agent_state, Some(pane), &row.id, row.display_name());
    let checkout = row
        .lane_path()
        .or_else(|| agent_state.and_then(AgentState::lane_path))
        .map(PathBuf::from);
    let lane = agent_state
        .and_then(|state| state.lane.as_ref())
        .or(row.lane.as_ref());
    let place = classify_card_place(
        roster.snapshot,
        fallback_root,
        Some(group),
        lane,
        checkout.as_deref(),
    );
    let cohort = extract_card_cohort(agent_state, row, cohorts);
    let team = agent_state
        .and_then(|state| state.team.clone())
        .or_else(|| card.and_then(|card| card.team.clone()))
        .or_else(|| cohort.as_ref().map(|cohort| cohort.team.clone()));
    Candidate {
        id: row.id.clone(),
        pane: Some(pane.clone()),
        target,
        focus_target,
        agent,
        compact,
        label,
        name,
        kind: row.as_agent().map(|_| row.name.clone()).unwrap_or_default(),
        status: status.to_owned(),
        description: description_text,
        row_description,
        lane: agent_state.and_then(rimz::address::lane_label),
        worktree: group.label.clone(),
        branch: row.worktree_branch.clone().unwrap_or_default(),
        pr: group.pr_number,
        group_key: group.key.clone(),
        checkout,
        place,
        cohort,
        team,
        role: agent_state.and_then(|state| state.role.clone()),
        status_head,
        age_clock,
        unread: row.unread,
        inbox_key: key,
        ask_kind,
        ask_detail,
        plan_ask_id,
        extra_asks,
        error_or_pause_reason,
        unloaded,
        model_display,
        effort,
        fast,
        last_activity: non_epoch(row.last_activity),
        registered_at,
        context_percent: row.context_fill().and_then(|fill| fill.display_percent()),
        resumable: agent_state.is_some_and(AgentState::resumable),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "projects one nested subagent into a palette candidate with snapshot context"
)]
fn child_card(
    roster: &Roster<'_>,
    fallback_root: Option<&Path>,
    group: &SidebarWorktreeGroup,
    row: &SidebarRow,
    child: &SidebarSubAgent,
    demotion: &ParkDemotion,
    now: Timestamp,
    ordinal: usize,
) -> Candidate {
    let state = roster.agent(&child.id);
    let needs = state.and_then(|agent| needs_you(agent, None, Some(child), demotion, now));
    let eff = needs.as_ref().map_or(child.status, |n| n.status);
    let head = if child.compacting && !eff.is_actionable() {
        AnimationRole::Compacting
    } else {
        rimz::theme::agent_status_head(eff)
    };
    let key = if child.pane.is_some() {
        synth_inbox_key(
            Some(eff),
            false,
            child.last_activity,
            needs.as_ref(),
            ordinal,
        )
    } else {
        synth_inbox_key(
            Some(AgentStatus::Idle),
            false,
            child.last_activity,
            None,
            ordinal,
        )
    };
    let age_clock = if head == AnimationRole::Compacting {
        RowAgeClock::None
    } else {
        match eff {
            AgentStatus::Waiting => match needs.as_ref() {
                Some(needs) => match needs.clock {
                    WaitClock::Asked | WaitClock::Raised | WaitClock::ReviewShown => {
                        RowAgeClock::ObservedWait(needs.since)
                    }
                    WaitClock::NoRequest | WaitClock::Activity => {
                        RowAgeClock::FallbackWait(needs.since)
                    }
                },
                None => RowAgeClock::FallbackWait(child.last_activity),
            },
            AgentStatus::Running => RowAgeClock::None,
            AgentStatus::Failed
            | AgentStatus::Paused
            | AgentStatus::Success
            | AgentStatus::Idle
            | AgentStatus::Sleeping => RowAgeClock::Activity(child.last_activity),
        }
    };
    let parent_lane = roster.agent(&row.id).and_then(rimz::address::lane_label);
    let own_lane = state
        .and_then(rimz::address::lane_label)
        .filter(|lane| Some(lane) != parent_lane.as_ref());
    let home = match &own_lane {
        Some(lane) => {
            let at_root = state.is_some_and(AgentState::in_trunk);
            let lane_key = format!("channel:{lane}");
            roster.snapshot.worktree_groups.iter().find(|group| {
                if at_root {
                    group.root_lane
                } else {
                    group.key == lane_key
                }
            })
        }
        None => Some(group),
    };
    let worktree = home.map_or_else(
        || own_lane.clone().unwrap_or_default(),
        |home| home.label.clone(),
    );
    let branch = state.map_or(&row.worktree_branch, |state| &state.worktree_branch);
    let Identity {
        target,
        label,
        name,
        agent,
        compact,
    } = roster.identity(state, child.pane.as_ref(), &child.id, &child.name);
    let checkout = state
        .and_then(AgentState::lane_path)
        .or(row.lane_path())
        .map(PathBuf::from);
    let lane = state.and_then(|s| s.lane.as_ref()).or(row.lane.as_ref());
    let place = classify_card_place(
        roster.snapshot,
        fallback_root,
        home,
        lane,
        checkout.as_deref(),
    );
    let description_text = child
        .description
        .as_deref()
        .or(child.task.as_deref())
        .or(child.first_prompt.as_deref())
        .and_then(single_line_description)
        .unwrap_or_default();
    let plan_ask = (eff == AgentStatus::Waiting)
        .then(|| {
            state
                .filter(|a| a.is_awaiting_input() && a.raised_ask.is_none())
                .and_then(|a| a.open_ask.as_ref())
                .filter(|ask| ask.kind == AskKind::PlanApproval && ask.plan_excerpt.is_some())
        })
        .flatten();
    let plan_excerpt = plan_ask.and_then(|ask| ask.plan_excerpt.as_deref());
    let plan_ask_id = plan_ask.map(|ask| ask.id.clone());
    let row_description = plan_excerpt
        .map(str::to_owned)
        .or_else(|| {
            needs
                .as_ref()
                .filter(|n| n.status.is_actionable())
                .and_then(|n| n.reason.as_deref())
                .and_then(single_line_description)
        })
        .or_else(|| {
            child
                .turn_error_label
                .as_deref()
                .and_then(single_line_description)
        })
        .unwrap_or_else(|| description_text.clone());
    let ask_kind = needs.as_ref().and_then(|n| n.ask.clone());
    let ask_detail = if eff == AgentStatus::Waiting {
        plan_excerpt
            .map(str::to_owned)
            .or_else(|| non_empty_trimmed(needs.as_ref().and_then(|n| n.reason.as_deref())))
    } else {
        None
    };
    let extra_asks = if eff == AgentStatus::Waiting {
        state.map_or(0, |a| {
            a.open_ask.as_ref().map_or(0, |ask| ask.extra_questions) + a.queued_asks.len()
        })
    } else {
        0
    };
    let error_or_pause_reason = if matches!(eff, AgentStatus::Failed | AgentStatus::Paused) {
        non_empty_trimmed(child.turn_error_label.as_deref())
            .or_else(|| non_empty_trimmed(needs.as_ref().and_then(|n| n.reason.as_deref())))
    } else {
        None
    };
    let model_display = non_empty_trimmed(
        state
            .and_then(|s| s.context.as_ref())
            .and_then(|ctx| ctx.model_display_name.as_deref()),
    )
    .or_else(|| non_empty_trimmed(child.model.as_deref()))
    .or_else(|| non_empty_trimmed(state.and_then(|s| s.model.as_deref())))
    .or_else(|| {
        non_empty_trimmed(
            state
                .and_then(|s| s.context.as_ref())
                .and_then(|ctx| ctx.model_id.as_deref()),
        )
    });
    let effort = non_empty_trimmed(
        state
            .and_then(|s| s.context.as_ref())
            .and_then(|ctx| ctx.effort.as_deref()),
    )
    .or_else(|| non_empty_trimmed(child.effort.as_deref()))
    .or_else(|| non_empty_trimmed(state.and_then(|s| s.effort.as_deref())));
    let fast = state
        .and_then(|s| s.context.as_ref())
        .and_then(|ctx| ctx.fast)
        .unwrap_or(child.fast);
    Candidate {
        id: child.id.clone(),
        pane: child.pane.clone(),
        target,
        focus_target: None,
        agent,
        compact,
        label,
        name,
        kind: child.kind.to_string(),
        status: eff.as_str().to_owned(),
        description: description_text,
        row_description,
        lane: state.and_then(rimz::address::lane_label),
        branch: branch.clone().unwrap_or_default(),
        pr: home.and_then(|home| home.pr_number),
        group_key: home.map_or_else(|| format!("lane:{worktree}"), |home| home.key.clone()),
        worktree,
        checkout,
        place,
        cohort: None,
        team: state.and_then(|s| s.team.clone()),
        role: state.and_then(|s| s.role.clone()),
        status_head: RowStatusHead::Agent(head),
        age_clock,
        unread: false,
        inbox_key: key,
        ask_kind,
        ask_detail,
        plan_ask_id,
        extra_asks,
        error_or_pause_reason,
        unloaded: false,
        model_display,
        effort,
        fast,
        last_activity: non_epoch(child.last_activity),
        registered_at: state.and_then(|s| s.registered_at).and_then(non_epoch),
        context_percent: None,
        resumable: child.reopenable || state.is_some_and(AgentState::resumable),
    }
}

fn default_commands_cache() -> &'static Arc<CommandCatalogCache> {
    static CACHE: OnceLock<Arc<CommandCatalogCache>> = OnceLock::new();
    CACHE.get_or_init(|| Arc::new(CommandCatalogCache::build(RoomKeymap::default())))
}

fn default_keys_data() -> &'static Arc<KeysData> {
    static DATA: OnceLock<Arc<KeysData>> = OnceLock::new();
    DATA.get_or_init(|| Arc::new(KeysData::from_machine(&MachineConfig::default())))
}

#[cfg(test)]
pub(super) fn command_entries(target: Option<&Candidate>, session: &str) -> Vec<Entry> {
    let wrapped = target.map(|card| ActionTarget::LiveCard {
        label: card.label.clone(),
        card: Box::new(card.clone()),
    });
    let settings = SettingsState::default();
    build_command_entries(
        "",
        CommandEntriesInput {
            cache: Some(default_commands_cache()),
            target: wrapped.as_ref(),
            team_load: &TeamSeatLoadState::NotNeeded,
            history: &[],
            settings: &settings,
            reload_after_setting: None,
            session,
        },
    )
}

fn card_entry(card: &Candidate, highlight: Option<MatchHighlight>) -> Entry {
    #[cfg(test)]
    let detail = {
        let mut details = vec![
            card.name.clone(),
            card.description.clone(),
            card.worktree.clone(),
            card.branch.clone(),
        ];
        if let Some(pr) = card.pr {
            details.push(format!("#{pr}"));
        }
        details
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("  ")
    };
    Entry {
        id: card.id.clone(),
        label: card.label.clone(),
        #[cfg(test)]
        meta: format!("{}  {}", card.kind, card.status),
        #[cfg(test)]
        detail,
        group: None,
        new_row: None,
        new_section: None,
        recent_display: None,
        rowless_group: None,
        closed_session: None,
        command_muted_suffix: None,
        continue_launch: None,
        highlight,
        action: Some(Action {
            args: vec![
                "pane".into(),
                "focus".into(),
                card.focus_target().to_owned(),
            ],
            effect: Effect::Act,
        }),
        command_row: None,
        key_row: None,
    }
}

fn rowless_group_entry(group: &RoomGroup) -> Entry {
    Entry {
        id: format!("rowless:{}", group.key),
        label: group.label.clone(),
        #[cfg(test)]
        meta: String::new(),
        #[cfg(test)]
        detail: String::new(),
        group: None,
        new_row: None,
        new_section: None,
        recent_display: None,
        rowless_group: Some(group.key.clone()),
        closed_session: None,
        command_muted_suffix: None,
        continue_launch: None,
        highlight: None,
        action: None,
        command_row: None,
        key_row: None,
    }
}

fn closed_entry(row: &ClosedRow, highlight: Option<MatchHighlight>) -> Entry {
    #[cfg(test)]
    let detail = {
        let mut details = Vec::new();
        if let Some(desc) = row.agent.description.as_deref() {
            details.push(desc.to_owned());
        }
        if let Some(wt) = row.agent.worktree.as_deref() {
            details.push(wt.to_owned());
        }
        if let Some(branch) = row.agent.branch.as_deref() {
            details.push(branch.to_owned());
        }
        details.join("  ")
    };
    Entry {
        id: format!("closed:{}", row.agent.session),
        label: row.row_handle(),
        #[cfg(test)]
        meta: format!("{}  closed", row.agent.kind),
        #[cfg(test)]
        detail,
        group: None,
        new_row: None,
        new_section: None,
        recent_display: None,
        rowless_group: None,
        closed_session: Some(row.agent.session.as_str().to_owned()),
        command_muted_suffix: None,
        continue_launch: None,
        highlight,
        action: None,
        command_row: None,
        key_row: None,
    }
}

/// The new id of a card whose row was republished on the same pane: a row moves from a pane or
/// provisional id to its session id when the agent registers.
fn same_card(previous: &[Candidate], cards: &[Candidate], id: &str) -> Option<String> {
    if cards.iter().any(|card| card.id == id) {
        return None;
    }
    let pane = previous.iter().find(|card| card.id == id)?.pane.as_ref()?;
    cards
        .iter()
        .find(|card| {
            card.pane.as_ref() == Some(pane) && previous.iter().all(|old| old.id != card.id)
        })
        .map(|card| card.id.clone())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum InputMode {
    #[default]
    Typing,
    Navigating,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PaletteEvent {
    Terminal(Event),
    SelectTab(Mode),
}

impl From<Event> for PaletteEvent {
    fn from(event: Event) -> Self {
        Self::Terminal(event)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum KeyOutcome {
    Continue,
    Close,
    Activate,
    OpenPlan,
    ShowAskPlan {
        agent_id: String,
        ask_id: AskId,
    },
    OpenExternalEditor,
    AnswerLaunch(bool),
    ResumeLaunch(Box<PendingLaunch>),
    CancelOutput,
    RerunOutput,
    CancelAct,
    RunSettingWrite {
        setting: &'static QuickSetting,
        argv: Vec<String>,
        display_value: String,
        is_unset: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LaunchAskOrigin {
    New,
    Agents,
    Continue {
        seat: String,
        earlier_started: Vec<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AskChoice {
    Decline,
    Accept,
}

impl AskChoice {
    pub(super) const fn index(self) -> usize {
        match self {
            Self::Decline => 0,
            Self::Accept => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchAskState {
    pub(super) ask: LaunchAsk,
    pub(super) origin: LaunchAskOrigin,
    pub(super) selected: AskChoice,
    pub(super) scroll: usize,
    pub(super) profile: String,
    pub(super) footer: FooterCommand,
    pub(super) opened_at: Option<Instant>,
    pub(super) pending_accept_at: Option<Instant>,
    literal_paths: Vec<String>,
}

impl LaunchAskState {
    pub(super) const SHORT_NOTICE: &'static str = "waiting on your answer; nothing has changed yet";
    pub(super) const ABORTED_NOTICE: &'static str = "launch aborted; nothing changed";

    pub(super) fn select_choice(&mut self, choice: AskChoice) -> bool {
        let changed = self.selected != choice;
        self.selected = choice;
        changed
    }

    pub(super) fn text(&self) -> &str {
        match &self.ask {
            LaunchAsk::UnmanagedCheckout { text, .. } | LaunchAsk::CrossRepo { text, .. } => text,
        }
    }

    pub(super) fn literal_paths(&self) -> &[String] {
        &self.literal_paths
    }

    pub(super) fn decline_label(&self) -> String {
        match &self.origin {
            LaunchAskOrigin::New => "no, back to the form".to_owned(),
            LaunchAskOrigin::Agents => "no, back to the list".to_owned(),
            LaunchAskOrigin::Continue { seat, .. } => {
                format!("no, stop here ({seat} stays closed)")
            }
        }
    }

    pub(super) fn yes_label(&self) -> String {
        match &self.ask {
            LaunchAsk::UnmanagedCheckout { name, .. } => format!("yes, enter {name}"),
            LaunchAsk::CrossRepo { .. } => "yes, create it at the Git root".to_owned(),
        }
    }

    pub(super) fn short_notice(&self) -> String {
        match &self.origin {
            LaunchAskOrigin::Continue {
                earlier_started, ..
            } if !earlier_started.is_empty() => format!(
                "waiting on your answer; {} already started",
                format_started_seat_list(earlier_started)
            ),
            _ => Self::SHORT_NOTICE.to_owned(),
        }
    }

    pub(super) fn notice(&self) -> Notice {
        let text = match &self.origin {
            LaunchAskOrigin::Continue {
                seat,
                earlier_started,
            } => {
                if earlier_started.is_empty() {
                    format!("{seat} is waiting on your answer; nothing has changed yet")
                } else {
                    format!(
                        "{seat} is waiting on your answer; {} already started",
                        format_started_seat_list(earlier_started)
                    )
                }
            }
            LaunchAskOrigin::New | LaunchAskOrigin::Agents => {
                if self.profile.is_empty() {
                    Self::SHORT_NOTICE.to_owned()
                } else {
                    format!(
                        "{} is waiting on your answer; nothing has changed yet",
                        self.profile
                    )
                }
            }
        };
        Notice {
            tone: NoticeTone::Warn,
            text,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RefusalOption {
    Back,
    Resume {
        label: String,
        target: String,
        tag: &'static str,
        args: Vec<String>,
    },
    RetryFresh {
        name: String,
        fallback_args: Vec<String>,
    },
}

impl RefusalOption {
    pub(super) fn label(&self, in_agents_mode: bool) -> String {
        match self {
            Self::Back => if in_agents_mode {
                "back to the list"
            } else {
                "back to the form"
            }
            .to_owned(),
            Self::Resume { label, .. } => label.clone(),
            Self::RetryFresh { name, .. } => format!("launch fresh in {name} anyway"),
        }
    }

    pub(super) const fn right_tag(&self) -> Option<&'static str> {
        match self {
            Self::Back => None,
            Self::Resume { tag, .. } => Some(tag),
            Self::RetryFresh { .. } => Some("--existing"),
        }
    }

    pub(super) const fn enter_verb(&self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Resume { .. } => "resume",
            Self::RetryFresh { .. } => "launch fresh",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchRefusedState {
    pub(super) name: String,
    pub(super) facts: Vec<String>,
    pub(super) options: Vec<RefusalOption>,
    pub(super) selected: Option<RefusalOption>,
    pub(super) scroll: usize,
    pub(super) in_agents_mode: bool,
    pub(super) continue_report: Option<ContinueReport>,
    pub(super) continue_plan: Option<ContinuePlan>,
}

impl LaunchRefusedState {
    pub(super) fn from_refusal(
        refusal: LaunchRefusal,
        in_agents_mode: bool,
        continue_report: Option<ContinueReport>,
        continue_plan: Option<ContinuePlan>,
    ) -> Self {
        match refusal {
            LaunchRefusal::WorkInProgress {
                name,
                facts,
                existing,
                resume,
            } => {
                let mut options = vec![RefusalOption::Back];
                if let Some(resume_argv) = resume {
                    let args = strip_rimz_prefix(resume_argv);
                    if !args.is_empty() {
                        let (label, target, tag) = classify_resume_args(&args, &name);
                        options.push(RefusalOption::Resume {
                            label,
                            target,
                            tag,
                            args,
                        });
                    }
                }
                options.push(RefusalOption::RetryFresh {
                    name: name.clone(),
                    fallback_args: strip_rimz_prefix(existing),
                });
                let selected = options.first().cloned();
                Self {
                    name,
                    facts,
                    options,
                    selected,
                    scroll: 0,
                    in_agents_mode,
                    continue_report,
                    continue_plan,
                }
            }
        }
    }

    pub(super) fn selected_index(&self) -> usize {
        if self.options.is_empty() {
            return 0;
        }
        self.selected
            .as_ref()
            .and_then(|target| self.options.iter().position(|opt| opt == target))
            .unwrap_or(0)
    }

    pub(super) fn selected_option(&self) -> Option<&RefusalOption> {
        self.options.get(self.selected_index())
    }

    pub(super) fn select_option(&mut self, option: &RefusalOption) -> bool {
        if !self.options.iter().any(|opt| opt == option) {
            return false;
        }
        self.selected = Some(option.clone());
        true
    }

    pub(super) fn notice(&self) -> Notice {
        let text = match self
            .continue_report
            .as_ref()
            .filter(|report| report.has_started_or_resumed())
        {
            Some(report) => format!(
                "{} has work in progress; {} already started",
                self.name,
                format_started_seat_list(&report.started_seats())
            ),
            None => format!("{} has work in progress; the launch refused", self.name),
        };
        Notice {
            tone: NoticeTone::Alarm,
            text,
        }
    }
}

fn strip_rimz_prefix(mut argv: Vec<String>) -> Vec<String> {
    if argv.first().map(String::as_str) == Some("rimz") {
        argv.remove(0);
    }
    argv
}

fn classify_resume_args(args: &[String], worktree_name: &str) -> (String, String, &'static str) {
    let strs: Vec<&str> = args.iter().map(String::as_str).collect();
    match strs.as_slice() {
        ["teams", "resume", target, ..] => (
            format!("resume {target}"),
            (*target).to_owned(),
            "teams resume",
        ),
        ["agents", "launch", spec, ..] | ["agents", spec, ..] => {
            (format!("resume {spec}"), (*spec).to_owned(), "--continue")
        }
        _ => (
            format!("resume {worktree_name}"),
            worktree_name.to_owned(),
            "resume",
        ),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BodyTakeover {
    Plan(Box<PlanViewState>),
    Output(Box<OutputViewState>),
    LaunchAsk(Box<LaunchAskState>),
    LaunchRefused(Box<LaunchRefusedState>),
    ContinueOutcome(Box<ContinueOutcomeState>),
    PromptEditor(Box<PromptEditorState>),
    PromptHistory(Box<PromptHistoryState>),
    CardActions(Box<CardActionsState>),
}

impl BodyTakeover {
    pub(super) const fn is_full_width(&self) -> bool {
        match self {
            Self::Plan(_) | Self::Output(_) => true,
            Self::LaunchAsk(_)
            | Self::LaunchRefused(_)
            | Self::ContinueOutcome(_)
            | Self::PromptEditor(_)
            | Self::PromptHistory(_)
            | Self::CardActions(_) => false,
        }
    }
}

pub(super) fn add_existing_to_query(raw: &str, name: &str) -> String {
    let place_flag = worktree_flag_text(name);
    let with_place = set_flag(raw, Slot::Place, Some(&place_flag));
    set_flag(&with_place, Slot::Existing, Some("--existing"))
}

pub(super) fn add_existing_to_team_query(raw: &str, name: &str) -> String {
    let place_flag = worktree_flag_text(name);
    let with_place = set_team_flag(raw, TeamSlot::Place, Some(&place_flag));
    set_team_flag(&with_place, TeamSlot::Existing, Some("--existing"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeTone {
    Muted,
    Success,
    Warn,
    Alarm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Notice {
    pub(super) tone: NoticeTone,
    pub(super) text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum RoomState {
    #[default]
    Unpublished,
    Published,
    ReadError(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListMessageTone {
    Muted,
    Warn,
    Alarm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListMessage {
    pub(super) tone: ListMessageTone,
    pub(super) text: String,
}

#[derive(Clone, Debug)]
struct RevalidationState {
    key: PreviewKey,
    launch: PendingLaunch,
    model_label: Option<String>,
    expected_seats: Vec<String>,
    shown_warnings: Vec<crate::cli::agents_cmd::draft::PreviewWarning>,
    shown_seat_warnings: HashMap<String, Vec<crate::cli::agents_cmd::draft::PreviewWarning>>,
    collected_seats: HashMap<String, PreviewOutcome>,
    started_at: Instant,
    elapsed: Duration,
    frame: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NewWarningAck {
    key: PreviewKey,
    short_text: String,
}

pub(super) const PASTE_BURST_WINDOW: Duration = Duration::from_millis(8);
pub(super) const ASK_SETTLE_WINDOW: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
struct BurstAnchor {
    query: String,
    cursor: usize,
    selected: usize,
    scroll: usize,
    input_mode: InputMode,
    inserted_len: usize,
}

#[derive(Clone, Debug)]
struct BurstCapture {
    pasted_lines: usize,
    started_from_list: bool,
}

const CATALOG_SLOW_THRESHOLD: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowSelectResult {
    Absent,
    Unchanged,
    Selected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatalogLoadState {
    Sync,
    Deferred,
    Loading { started: Instant, slow: bool },
    Ready,
}

#[derive(Clone, Debug)]
pub(super) enum CatalogLoadApply {
    Applied { dirty: bool },
    StaleKeymap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PendingKeysState {
    Clean,
    JustSent,
    InSession {
        after_setting: Option<&'static str>,
    },
    RecordMismatch {
        room_label: String,
        saved_label: String,
        after_setting: &'static str,
        attempt: KeysAttempt,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeysAttempt {
    Unsent,
    NotTaken { tried_at: Option<Timestamp> },
}

fn unix_ms(at: Timestamp) -> u64 {
    u64::try_from(at.as_millisecond()).unwrap_or(0)
}

const KEYS_RECORD_REREAD_MS: u64 = 500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PaletteDraft {
    pub(super) query: String,
    pub(super) cursor: usize,
    #[serde(default)]
    pub(super) selected_id: Option<String>,
    #[serde(default)]
    pub(super) scroll: usize,
    #[serde(default)]
    pub(super) seeded_room_checkout: bool,
    #[serde(default)]
    pub(super) target_name: Option<String>,
    pub(super) updated_at: u64,
}

impl PaletteDraft {
    pub(super) fn same_content(&self, other: &Self) -> bool {
        self.query == other.query
            && self.cursor == other.cursor
            && self.selected_id == other.selected_id
            && self.seeded_room_checkout == other.seeded_room_checkout
            && self.target_name == other.target_name
    }

    pub(super) fn updated_at_timestamp(&self) -> Option<Timestamp> {
        let ms = i64::try_from(self.updated_at).ok()?;
        Timestamp::from_millisecond(ms).ok()
    }

    pub(super) fn age_label(&self, now: Timestamp) -> String {
        self.updated_at_timestamp()
            .map_or_else(|| "just now".to_owned(), |ts| format_details_ago(ts, now))
    }
}

pub(super) fn has_new_draft_options(query: &str) -> bool {
    let Some(raw) = query.strip_prefix('+') else {
        return false;
    };
    let (_, rest) = split_new_query(raw);
    !rest.trim().is_empty()
}

pub(super) fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut pos = idx.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn is_new_draft_launch(status: &LaunchingStatus) -> bool {
    status.summary.verb == LaunchingVerb::Launch
        && status
            .owner
            .as_ref()
            .is_some_and(|owner| owner.mode == Mode::New)
}

fn is_new_draft_query(query: &str, baseline: &str) -> bool {
    query != baseline && has_new_draft_options(query)
}

fn rewrite_raw_query(
    old_query: &str,
    old_cursor: usize,
    mut updated_raw: String,
) -> (String, usize) {
    let options_without_profile = if updated_raw.trim().is_empty() {
        updated_raw.clear();
        false
    } else if let Some(rest) = options_without_profile(&updated_raw) {
        updated_raw = format!(" {rest}");
        true
    } else {
        false
    };
    let new_query = format!("+{updated_raw}");
    if new_query == old_query {
        let cursor = if options_without_profile {
            1
        } else {
            clamp_char_boundary(&new_query, old_cursor)
        };
        return (new_query, cursor);
    }
    let old_raw = old_query.strip_prefix('+').unwrap_or("");
    let (old_filter, _) = split_new_query(old_raw);
    let (new_filter, _) = split_new_query(&updated_raw);
    let new_cursor = if options_without_profile {
        1
    } else if old_filter.is_empty() && !new_filter.is_empty() {
        let filter_end =
            new_filter.as_ptr() as usize - updated_raw.as_ptr() as usize + new_filter.len();
        1 + filter_end
    } else {
        old_cursor.checked_sub(1).map_or(0, |raw_cursor| {
            1 + adjust_raw_cursor_after_rewrite(old_raw, &updated_raw, raw_cursor)
        })
    };
    let new_cursor = clamp_char_boundary(&new_query, new_cursor);
    (new_query, new_cursor)
}

#[derive(Clone)]
pub(super) struct PaletteState {
    pub(super) query: String,
    pub(super) cursor: usize,
    pub(super) selected: usize,
    pub(super) scroll: usize,
    pub(super) input_scroll: usize,
    pub(super) input_mode: InputMode,
    pub(super) notice: Option<Notice>,
    notice_owner: Option<LaunchFailureOwner>,
    history_load_notice: Option<String>,
    prompt_history_notice: Option<Notice>,
    pub(super) closed: bool,
    pub(super) field: Option<ActiveField>,
    pub(super) command_field: Option<CommandFieldState>,
    commands_cache: Option<Arc<CommandCatalogCache>>,
    catalog_load: CatalogLoadState,
    command_history: CommandHistoryState,
    settings: SettingsState,
    setting_picker: Option<SettingPickerState>,
    keys_data: Option<Arc<KeysData>>,
    keys_generation: u64,
    mux: MuxName,
    pending_setting_write: Option<PendingSettingWrite>,
    theme_reload_needed: bool,
    room_keys_record: Option<RoomKeysRecord>,
    room_keys_read_at: Timestamp,
    room_keys_reload_needed: bool,
    config_watch: Option<ConfigWatch>,
    in_session_pending_reload: bool,
    in_session_reload_after: Option<&'static str>,
    reload_act_in_flight: bool,
    command_completer_seq: u64,
    command_completer_pending: Option<(u64, CompleterId)>,
    worktree_verdict_pending: Option<u64>,
    takeover: Option<BodyTakeover>,
    act_running: Option<ActRunningState>,
    act_running_owner: Option<LaunchFailureOwner>,
    commands_team_load: Option<(String, TeamSeatLoadState)>,
    cards: Vec<Candidate>,
    groups: Vec<RoomGroup>,
    sidebar_panes: Vec<PaneId>,
    closed_state: ClosedState,
    opener: Option<PaneId>,
    session: String,
    card_target: Option<String>,
    room_state: RoomState,
    launch: LaunchDataState,
    launch_exec: LaunchExecState,
    revalidation: Option<RevalidationState>,
    skip_next_revalidation: bool,
    new_warning_ack: Option<NewWarningAck>,
    repeat_args: Option<Vec<String>>,
    prefer_team_on_new: bool,
    seeded_room_checkout: bool,
    new_baseline: String,
    kept_draft_offer: Option<PaletteDraft>,
    draft_offer_hidden: bool,
    draft_parser: Option<DraftParser>,
    preview: PreviewState,
    preview_trigger: PreviewTrigger,
    last_drawn_preview: Option<(PreviewKey, usize)>,
    worktree_classes: HashMap<String, CachedWorktreeClass>,
    pending_pin_efforts: HashMap<rimz::config::CombinationKey, PreviewRequest>,
    last_key_at: Option<Instant>,
    burst_anchor: Option<BurstAnchor>,
    burst_capture: Option<BurstCapture>,
    now: Timestamp,
    initial_selection_pending: bool,
    frame_hits: FrameHits,
    click_guard: Option<ClickGuard>,
    last_click: Option<LastClick>,
    tab_memory: TabMemory,
    viewport_too_small: bool,
    room_key: RoomKeyState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchedFileStamp {
    Missing,
    Present {
        len: u64,
        modified: Option<std::time::SystemTime>,
        dev: u64,
        ino: u64,
    },
}

impl WatchedFileStamp {
    fn read(path: &std::path::Path) -> Self {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(path) else {
            return Self::Missing;
        };
        Self::Present {
            len: meta.len(),
            modified: meta.modified().ok(),
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ConfigWatch {
    paths: [PathBuf; 3],
    stamps: [WatchedFileStamp; 3],
}

impl ConfigWatch {
    pub(super) fn new(
        config_path: PathBuf,
        theme_path: PathBuf,
        keys_record_path: PathBuf,
    ) -> Self {
        let paths = [config_path, theme_path, keys_record_path];
        let stamps = std::array::from_fn(|i| WatchedFileStamp::read(&paths[i]));
        Self { paths, stamps }
    }

    fn poll_changed(&mut self) -> bool {
        let next = std::array::from_fn(|i| WatchedFileStamp::read(&self.paths[i]));
        if next == self.stamps {
            return false;
        }
        self.stamps = next;
        true
    }
}

#[derive(Clone, Debug, Default)]
enum RoomKeyState {
    #[default]
    Idle,
    Prefix {
        chord: KeyChord,
        silent: bool,
    },
    Outside(String),
}

impl PaletteState {
    pub(super) fn new(mode: Mode, opener: Option<PaneId>, session: &str) -> Self {
        let query = mode.prefix().to_owned();
        let cursor = query.len();
        Self {
            query,
            cursor,
            selected: 0,
            scroll: 0,
            input_scroll: 0,
            input_mode: InputMode::Typing,
            notice: None,
            notice_owner: None,
            history_load_notice: None,
            prompt_history_notice: None,
            closed: false,
            field: None,
            command_field: None,
            commands_cache: None,
            catalog_load: CatalogLoadState::Sync,
            command_history: CommandHistoryState::Unloaded,
            settings: SettingsState::Unloaded,
            setting_picker: None,
            keys_data: None,
            keys_generation: 0,
            mux: MuxName::Tmux,
            pending_setting_write: None,
            theme_reload_needed: false,
            room_keys_record: None,
            room_keys_read_at: Timestamp::UNIX_EPOCH,
            room_keys_reload_needed: false,
            config_watch: None,
            in_session_pending_reload: false,
            in_session_reload_after: None,
            reload_act_in_flight: false,
            command_completer_seq: 0,
            command_completer_pending: None,
            worktree_verdict_pending: None,
            takeover: None,
            act_running: None,
            act_running_owner: None,
            commands_team_load: None,
            cards: Vec::new(),
            groups: Vec::new(),
            sidebar_panes: Vec::new(),
            closed_state: ClosedState::NotLoaded,
            opener,
            session: session.to_owned(),
            card_target: None,
            room_state: RoomState::Unpublished,
            launch: LaunchDataState::default(),
            launch_exec: LaunchExecState::Idle,
            revalidation: None,
            skip_next_revalidation: false,
            new_warning_ack: None,
            repeat_args: None,
            prefer_team_on_new: false,
            seeded_room_checkout: false,
            new_baseline: "+".to_owned(),
            kept_draft_offer: None,
            draft_offer_hidden: false,
            draft_parser: None,
            preview: PreviewState::default(),
            preview_trigger: PreviewTrigger::ListSelection,
            last_drawn_preview: None,
            worktree_classes: HashMap::new(),
            pending_pin_efforts: HashMap::new(),
            last_key_at: None,
            burst_anchor: None,
            burst_capture: None,
            now: Timestamp::now(),
            initial_selection_pending: matches!(mode, Mode::Cards | Mode::Commands | Mode::New),
            frame_hits: FrameHits::default(),
            click_guard: None,
            last_click: None,
            tab_memory: TabMemory::default(),
            viewport_too_small: false,
            room_key: RoomKeyState::Idle,
        }
    }

    pub(super) fn set_viewport_too_small(&mut self, too_small: bool) {
        self.viewport_too_small = too_small;
    }

    pub(super) fn is_viewport_too_small(&self) -> bool {
        self.viewport_too_small
    }

    pub(super) fn editable_query_parts(&self) -> (usize, &str, usize) {
        let prefix_len = self.input_sigil().map_or(0, str::len);
        let editable = if self.query.len() >= prefix_len && self.query.is_char_boundary(prefix_len)
        {
            &self.query[prefix_len..]
        } else {
            ""
        };
        let raw = self.cursor.saturating_sub(prefix_len).min(editable.len());
        let cursor_in_editable = if editable.is_char_boundary(raw) {
            raw
        } else {
            editable.len()
        };
        (prefix_len, editable, cursor_in_editable)
    }

    #[cfg(test)]
    pub(super) fn frame_hits(&self) -> &FrameHits {
        &self.frame_hits
    }

    pub(super) fn suppress_leading_header_snap(&self) -> bool {
        self.last_click.is_some()
    }

    pub(super) fn commit_frame_hits(
        &mut self,
        hits: FrameHits,
        now: Option<Instant>,
        user_input: bool,
    ) {
        if user_input || self.frame_hits.size != hits.size {
            self.click_guard = None;
            self.frame_hits = hits;
            return;
        }
        let guard_active = now.is_some_and(|at| {
            self.click_guard
                .as_ref()
                .is_some_and(|guard| at < guard.until)
        });
        if guard_active {
            self.frame_hits = hits;
            return;
        }
        self.click_guard = None;
        if let Some(at) = now
            && self.frame_hits.size != (0, 0)
            && self.frame_hits.content_moved_before(&hits)
        {
            let prev = std::mem::replace(&mut self.frame_hits, hits);
            self.click_guard = Some(ClickGuard {
                until: at + CLICK_GUARD,
                hits: prev,
            });
        } else {
            self.frame_hits = hits;
        }
    }

    pub(super) fn clear_frame_hits(&mut self) {
        self.frame_hits = FrameHits::default();
        self.click_guard = None;
        self.last_click = None;
    }

    fn active_hits_for_click(&self, now: Option<Instant>) -> &FrameHits {
        if let (Some(at), Some(guard)) = (now, self.click_guard.as_ref())
            && at < guard.until
        {
            return &guard.hits;
        }
        &self.frame_hits
    }

    pub(super) fn handle_event(
        &mut self,
        event: impl Into<PaletteEvent>,
        page_size: usize,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        match event.into() {
            PaletteEvent::SelectTab(mode) => self.switch_tab(mode).then_some(KeyOutcome::Continue),
            PaletteEvent::Terminal(Event::Resize(width, height)) => {
                self.set_viewport_too_small(super::ui::is_too_small(width, height));
                self.clear_frame_hits();
                None
            }
            PaletteEvent::Terminal(Event::Paste(_) | Event::Mouse(_))
                if self.viewport_too_small =>
            {
                None
            }
            PaletteEvent::Terminal(Event::Paste(text)) => {
                self.room_key = RoomKeyState::Idle;
                self.handle_paste(&text);
                None
            }
            PaletteEvent::Terminal(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                let had_room_notice = matches!(self.room_key, RoomKeyState::Outside(_));
                if let Some(changed) = self.take_room_key(key.code, key.modifiers) {
                    return (changed || had_room_notice).then_some(KeyOutcome::Continue);
                }
                self.handle_terminal_key(key, page_size, now)
                    .or(had_room_notice.then_some(KeyOutcome::Continue))
            }
            PaletteEvent::Terminal(Event::Mouse(mouse)) => {
                let cancelled = matches!(mouse.kind, MouseEventKind::Down(_))
                    && matches!(self.room_key, RoomKeyState::Prefix { .. });
                if cancelled {
                    self.room_key = RoomKeyState::Idle;
                }
                self.handle_mouse_at(mouse, page_size, now)
                    .or(cancelled.then_some(KeyOutcome::Continue))
            }
            PaletteEvent::Terminal(_) => None,
        }
    }

    fn take_room_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<bool> {
        let keys = self.keys_data.clone()?;
        let previous = std::mem::take(&mut self.room_key);
        let chord = super::keys::key_chord(code, modifiers);
        let dropped = self.drops_tab_select();
        if let RoomKeyState::Prefix {
            chord: prefix,
            silent,
        } = previous
        {
            self.disarm_pending_keys();
            if silent || dropped {
                return Some(false);
            }
            if chord == Some(KeyChord::Esc) {
                return Some(true);
            }
            match chord.and_then(|chord| {
                keys.room_key(KeyMode::Prefix, chord)
                    .or_else(|| keys.room_key(KeyMode::Normal, chord))
            }) {
                Some(RoomKey::Tab(tab)) => {
                    self.switch_tab(tab);
                }
                _ => {
                    let key = chord.map_or_else(|| code.to_string(), |chord| chord.to_string());
                    self.room_key =
                        RoomKeyState::Outside(format!("{prefix} {key} works outside the palette"));
                }
            }
            return Some(true);
        }
        let chord = chord?;
        let room_key = keys.room_key(KeyMode::Normal, chord)?;
        self.disarm_pending_keys();
        if dropped {
            if room_key == RoomKey::Prefix {
                self.room_key = RoomKeyState::Prefix {
                    chord,
                    silent: true,
                };
            }
            return Some(false);
        }
        Some(match room_key {
            RoomKey::Tab(tab) => self.switch_tab(tab),
            RoomKey::Prefix => {
                self.room_key = RoomKeyState::Prefix {
                    chord,
                    silent: false,
                };
                true
            }
            RoomKey::Elsewhere => {
                self.room_key = RoomKeyState::Outside(format!("{chord} works outside the palette"));
                true
            }
        })
    }

    fn disarm_pending_keys(&mut self) {
        if let Some(editor) = self.prompt_editor_mut() {
            editor.pending_ctrl_x = false;
        }
        if let Some(ask) = self.launch_ask_mut() {
            ask.pending_accept_at = None;
        }
    }

    pub(super) fn room_prefix_hint(&self) -> Option<PrefixHint> {
        let RoomKeyState::Prefix {
            chord,
            silent: false,
        } = self.room_key
        else {
            return None;
        };
        if self.drops_tab_select() {
            return None;
        }
        Some(self.keys_data().prefix_hint(chord))
    }

    fn handle_terminal_key(
        &mut self,
        key: KeyEvent,
        page_size: usize,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        if self.viewport_too_small && !is_too_small_allowed_key(key.code, key.modifiers) {
            return None;
        }
        let busy_without_ask = self.is_busy_without_ask();
        let was_checking = self.is_checking();
        let ask_before = self
            .launch_ask()
            .map(|ask| (ask.selected, ask.pending_accept_at));
        let outcome = self.handle_key_at(key.code, key.modifiers, page_size, now);
        if outcome == KeyOutcome::Continue {
            if busy_without_ask && was_checking == self.is_checking() {
                return None;
            }
            if let Some(before) = ask_before
                && self
                    .launch_ask()
                    .is_some_and(|ask| (ask.selected, ask.pending_accept_at) == before)
            {
                return None;
            }
        }
        Some(outcome)
    }

    fn handle_mouse_at(
        &mut self,
        mouse: MouseEvent,
        page_size: usize,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        if mouse
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
        {
            return None;
        }
        let in_launch_ask = self.launch_ask().is_some();
        if !in_launch_ask && (self.is_launching() || self.is_act_running() || self.is_checking()) {
            return None;
        }
        let is_wheel = matches!(
            mouse.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        );
        if self
            .output_view()
            .is_some_and(|view| view.status.is_running())
            && !is_wheel
        {
            self.last_click = None;
            return None;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let target = self
                    .active_hits_for_click(now)
                    .hit_at(mouse.column, mouse.row);
                if in_launch_ask {
                    return match target {
                        Some(HitTarget::Row(id @ RowHitId::LaunchAsk(_))) => {
                            self.handle_left_click_row(id, now)
                        }
                        _ => {
                            self.last_click = None;
                            None
                        }
                    };
                }
                match target {
                    Some(HitTarget::Row(row_id)) => self.handle_left_click_row(row_id, now),
                    Some(HitTarget::Tab(mode)) => {
                        self.last_click = None;
                        self.switch_tab(mode).then_some(KeyOutcome::Continue)
                    }
                    Some(HitTarget::Breadcrumb(crumb)) => {
                        self.last_click = None;
                        self.handle_breadcrumb_click(crumb)
                            .then_some(KeyOutcome::Continue)
                    }
                    Some(HitTarget::InputField { hit, x }) => {
                        self.last_click = None;
                        self.handle_input_field_click(hit, x)
                            .then_some(KeyOutcome::Continue)
                    }
                    Some(HitTarget::FormRow(FormRowTarget::NewField(field))) => {
                        self.last_click = None;
                        self.handle_new_form_row_click(field)
                            .then_some(KeyOutcome::Continue)
                    }
                    Some(HitTarget::FormRow(FormRowTarget::CommandField(field_id))) => {
                        self.last_click = None;
                        self.handle_command_form_row_click(field_id, now)
                            .then_some(KeyOutcome::Continue)
                    }
                    Some(HitTarget::Strip) => {
                        self.last_click = None;
                        self.handle_strip_click(now).then_some(KeyOutcome::Continue)
                    }
                    Some(HitTarget::PromptEditor { col, row }) => {
                        self.last_click = None;
                        self.handle_prompt_editor_click(col, row)
                            .then_some(KeyOutcome::Continue)
                    }
                    None => {
                        self.last_click = None;
                        None
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                self.last_click = None;
                if in_launch_ask {
                    return None;
                }
                match self
                    .active_hits_for_click(now)
                    .hit_at(mouse.column, mouse.row)
                {
                    Some(HitTarget::Row(row_id)) => self.handle_right_click_row(row_id, now),
                    _ => None,
                }
            }
            MouseEventKind::ScrollUp => {
                self.handle_vertical_wheel(mouse.column, mouse.row, false, page_size)
            }
            MouseEventKind::ScrollDown => {
                self.handle_vertical_wheel(mouse.column, mouse.row, true, page_size)
            }
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {
                let right = matches!(mouse.kind, MouseEventKind::ScrollRight);
                match self.frame_hits.wheel_zone_at(mouse.column, mouse.row) {
                    Some(WheelZoneKind::OutputView) => {
                        let moved = self
                            .output_view_mut()
                            .is_some_and(|view| view.wheel_scroll_horiz(right));
                        if moved {
                            self.last_click = None;
                        }
                        moved.then_some(KeyOutcome::Continue)
                    }
                    _ => None,
                }
            }
            MouseEventKind::Up(_)
            | MouseEventKind::Drag(_)
            | MouseEventKind::Moved
            | MouseEventKind::Down(MouseButton::Middle) => None,
        }
    }

    fn handle_vertical_wheel(
        &mut self,
        column: u16,
        row: u16,
        down: bool,
        page_size: usize,
    ) -> Option<KeyOutcome> {
        const TEXT_WHEEL_STEP: usize = 3;
        let moved = match self.frame_hits.wheel_zone_at(column, row) {
            Some(WheelZoneKind::List) => self.handle_list_wheel(if down { 1 } else { -1 }),
            Some(WheelZoneKind::OutputView) => self.output_view_mut().is_some_and(|view| {
                if down {
                    view.wheel_scroll_down(TEXT_WHEEL_STEP, page_size)
                } else {
                    view.wheel_scroll_up(TEXT_WHEEL_STEP, page_size)
                }
            }),
            Some(WheelZoneKind::PlanView) => {
                let delta = if down {
                    TEXT_WHEEL_STEP as isize
                } else {
                    -(TEXT_WHEEL_STEP as isize)
                };
                self.scroll_plan(delta, page_size)
            }
            Some(WheelZoneKind::PromptEditor) => {
                let delta = if down {
                    TEXT_WHEEL_STEP as isize
                } else {
                    -(TEXT_WHEEL_STEP as isize)
                };
                self.prompt_editor_mut().is_some_and(|editor| {
                    editor.pending_ctrl_x = false;
                    let wrap_width = editor.last_wrap_width.max(1);
                    let viewport_height = editor.last_viewport_height.max(1);
                    editor.area.scroll_by(delta, wrap_width, viewport_height)
                })
            }
            None => false,
        };
        if moved {
            self.last_click = None;
        }
        moved.then_some(KeyOutcome::Continue)
    }

    fn handle_new_form_row_click(&mut self, target: FormField) -> bool {
        if self.mode() != Mode::New
            || self.launch.is_loading()
            || self.setting_picker.is_some()
            || self.command_field.is_some()
        {
            return false;
        }
        if self.takeover.is_some() && self.prompt_editor().is_none() {
            return false;
        }
        if self.active_form_field() == Some(target) {
            return false;
        }

        let committed = if let Some(return_mode) =
            self.prompt_editor().map(|editor| editor.return_input_mode)
        {
            let prev_query = self.query.clone();
            self.commit_prompt_editor();
            self.takeover = None;
            let next_mode = if target.is_text() {
                InputMode::Typing
            } else {
                return_mode
            };
            Some((return_mode, next_mode, self.query != prev_query))
        } else if let Some(active) = self.field.clone() {
            let prev_query = self.query.clone();
            if active.kind.is_text() {
                self.commit_active_text_field();
            } else if active.touched {
                let _ = self.commit_active_picker_choice();
            }
            let next_mode = if target.is_text() {
                InputMode::Typing
            } else if active.kind.is_text() {
                active.return_input_mode
            } else {
                self.input_mode
            };
            Some((
                active.return_input_mode,
                next_mode,
                self.query != prev_query,
            ))
        } else {
            None
        };

        let entries = self.entries();
        let available = self
            .resolve_committed_new_draft(&entries)
            .is_some_and(|draft| target.is_available(&draft.summary));
        match committed {
            Some((return_mode, next_mode, committed_change)) => {
                if available {
                    self.open_field(target, return_mode, next_mode);
                } else {
                    self.field = None;
                    self.input_mode = return_mode;
                }
                if committed_change {
                    self.preview_trigger = PreviewTrigger::Immediate;
                }
                self.clear_transient_notice(true);
                true
            }
            None => {
                if !available {
                    return false;
                }
                let next_mode = if target.is_text() {
                    InputMode::Typing
                } else {
                    self.input_mode
                };
                self.open_field(target, self.input_mode, next_mode);
                self.clear_transient_notice(true);
                true
            }
        }
    }

    fn handle_command_form_row_click(
        &mut self,
        target_id: CommandFormFieldId,
        now: Option<Instant>,
    ) -> bool {
        if self.mode() != Mode::Commands
            || self.takeover.is_some()
            || self.setting_picker.is_some()
            || self.field.is_some()
        {
            return false;
        }
        if let Some(active) = self.command_field.clone() {
            if active.field_id == target_id {
                return false;
            }
            let next_args = self.commit_active_command_field(&active);
            let form = build_command_form(active.entry, &next_args, None, 4);
            if !form.field_ids().contains(&target_id) {
                self.command_field = None;
                self.clear_command_field_pending();
                self.input_mode = active.return_input_mode;
                self.clear_transient_notice(false);
                return true;
            }
            let next_mode = if active.is_text_editor() {
                active.return_input_mode
            } else {
                self.input_mode
            };
            self.open_command_field_by_id(
                active.entry,
                target_id,
                next_args,
                active.original_query,
                active.return_input_mode,
                next_mode,
                now,
            );
            return true;
        }
        let entries = self.entries();
        let Some(entry) = entries.get(self.selected) else {
            return false;
        };
        if entry.continue_launch.is_some() {
            return false;
        }
        let Some(row) = entry.command_row.as_deref() else {
            return false;
        };
        let Some(cat_entry) = row.entry else {
            return false;
        };
        if !row.has_visible_args() {
            return false;
        }
        let base_args = self.command_row_base_args(row);
        let form = build_command_form(cat_entry, &base_args, None, 4);
        if !form.field_ids().contains(&target_id) {
            return false;
        }
        self.open_command_field_by_id(
            cat_entry,
            target_id,
            base_args,
            self.query.clone(),
            self.input_mode,
            self.input_mode,
            now,
        );
        true
    }

    fn handle_strip_click(&mut self, now: Option<Instant>) -> bool {
        if self.setting_picker.is_some() {
            return false;
        }
        match self.mode() {
            Mode::New => {
                if self.launch.is_loading() {
                    return false;
                }
                if self.field.is_some() {
                    self.cycle_field(true);
                    self.clear_transient_notice(true);
                    return true;
                }
                if self.prompt_editor().is_some() {
                    self.cycle_prompt_editor(true);
                    self.clear_transient_notice(true);
                    return true;
                }
                if self.takeover.is_some() {
                    return false;
                }
                let entries = self.entries();
                let Some(base) = self.resolve_committed_new_draft(&entries) else {
                    return false;
                };
                let first = FormField::first(&base.summary);
                let next_mode = if first.is_text() {
                    InputMode::Typing
                } else {
                    self.input_mode
                };
                self.open_field(first, self.input_mode, next_mode);
                self.clear_transient_notice(true);
                true
            }
            Mode::Commands => {
                if self.takeover.is_some() || self.field.is_some() {
                    return false;
                }
                if self.command_field.is_some() {
                    self.cycle_command_field(true, now);
                    return true;
                }
                self.open_command_field_from_list(true, now);
                self.command_field.is_some()
            }
            Mode::Cards | Mode::Keys => false,
        }
    }

    fn handle_prompt_editor_click(&mut self, col: u16, row: u16) -> bool {
        let Some(editor) = self.prompt_editor_mut() else {
            return false;
        };
        editor.pending_ctrl_x = false;
        let wrap_width = editor.last_wrap_width.max(1);
        let moved = editor.area.place_cursor_at(col, row, wrap_width);
        if moved {
            self.clear_transient_notice(true);
        }
        moved
    }

    fn handle_left_click_row(
        &mut self,
        row_id: RowHitId,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        if let RowHitId::CommandPicker(ref field_id, ref option_id) = row_id
            && let Some(active) = self.command_field.clone()
            && active.field_id == *field_id
            && matches!(active.kind, CommandPickerKind::Flags)
        {
            let picker = self.resolve_command_picker_view(&active);
            let opt = picker.rows.iter().find(|opt| opt.id() == *option_id)?;
            let updated = rewrite_command_argv(
                active.entry,
                &active.base_args,
                &CommandArgEdit::ToggleFlag {
                    arg_id: opt.value.clone(),
                },
            );
            if let Some(field) = self.command_field.as_mut() {
                field.selected = Some(option_id.clone());
                field.base_args = updated.clone();
                field.touched = true;
            }
            self.commit_command_args_to_query(active.entry, &updated);
            self.last_click = None;
            return Some(KeyOutcome::Continue);
        }

        let select_res = self.select_row_by_hit_id(&row_id);
        if select_res == RowSelectResult::Absent {
            self.last_click = None;
            return None;
        }
        let is_double = match (now, self.last_click.as_ref()) {
            (Some(at), Some(prev)) => {
                prev.row_id == row_id
                    && at.saturating_duration_since(prev.at) <= DOUBLE_CLICK_WINDOW
            }
            _ => false,
        };
        if is_double {
            self.last_click = None;
            return self.activate_row_by_hit_id(&row_id, now);
        }
        self.last_click = now.map(|at| LastClick { at, row_id });
        match select_res {
            RowSelectResult::Selected => Some(KeyOutcome::Continue),
            RowSelectResult::Unchanged | RowSelectResult::Absent => None,
        }
    }

    fn select_row_by_hit_id(&mut self, id: &RowHitId) -> RowSelectResult {
        match id {
            RowHitId::Entry(entry_id) => {
                if self.takeover.is_some()
                    || self.field.is_some()
                    || self.command_field.is_some()
                    || self.setting_picker.is_some()
                {
                    return RowSelectResult::Absent;
                }
                if self.mode() == Mode::New && self.launch.is_loading() {
                    return RowSelectResult::Absent;
                }
                let entries = self.entries();
                let Some(pos) = entries.iter().position(|entry| entry.id == *entry_id) else {
                    return RowSelectResult::Absent;
                };
                self.initial_selection_pending = false;
                if self.mode() == Mode::Cards && entries[pos].rowless_group.is_none() {
                    self.card_target = Some(entries[pos].id.clone());
                }
                if pos == self.selected {
                    return RowSelectResult::Unchanged;
                }
                self.selected = pos;
                self.preview_trigger = PreviewTrigger::ListSelection;
                self.clear_transient_notice(self.mode() == Mode::New);
                self.repeat_args = None;
                self.prefer_team_on_new = false;
                if self.has_launch_result() {
                    self.launch_exec = LaunchExecState::Idle;
                }
                RowSelectResult::Selected
            }
            RowHitId::NewPicker(field_kind, choice) => {
                if !self
                    .field
                    .as_ref()
                    .is_some_and(|f| f.kind == *field_kind && !f.kind.is_text())
                {
                    return RowSelectResult::Absent;
                }
                let entries = self.entries();
                let (_, picker) = self.resolve_new_draft_and_picker(&entries);
                let Some(picker) = picker else {
                    return RowSelectResult::Absent;
                };
                let Some(pos) = picker.choices.iter().position(|c| c == choice) else {
                    return RowSelectResult::Absent;
                };
                let current = picker.selected.unwrap_or(0);
                if pos == current {
                    return RowSelectResult::Unchanged;
                }
                if let Some(active) = self.field.as_mut() {
                    active.selected = Some(choice.clone());
                    active.touched = true;
                }
                self.preview_trigger = PreviewTrigger::PickerHighlight;
                self.clear_transient_notice(true);
                RowSelectResult::Selected
            }
            RowHitId::CommandPicker(field_id, option_id) => {
                let Some(active) = self
                    .command_field
                    .clone()
                    .filter(|f| f.field_id == *field_id && !f.is_text_editor())
                else {
                    return RowSelectResult::Absent;
                };
                let picker = self.resolve_command_picker_view(&active);
                let Some(pos) = picker.rows.iter().position(|opt| opt.id() == *option_id) else {
                    return RowSelectResult::Absent;
                };
                if pos == picker.selected {
                    return RowSelectResult::Unchanged;
                }
                if let Some(field) = self.command_field.as_mut() {
                    field.selected = Some(option_id.clone());
                    field.touched = true;
                }
                self.clear_transient_notice(false);
                RowSelectResult::Selected
            }
            RowHitId::SettingPicker(key, value) => {
                if !self
                    .setting_picker
                    .as_ref()
                    .is_some_and(|p| p.setting.key == *key)
                {
                    return RowSelectResult::Absent;
                }
                let Some(view) = self.resolve_setting_picker() else {
                    return RowSelectResult::Absent;
                };
                let Some(pos) = view.rows.iter().position(|row| row.value == *value) else {
                    return RowSelectResult::Absent;
                };
                if pos == view.selected {
                    return RowSelectResult::Unchanged;
                }
                if let Some(picker) = self.setting_picker.as_mut() {
                    picker.selected = Some(value.clone());
                }
                self.clear_transient_notice(false);
                RowSelectResult::Selected
            }
            RowHitId::CardAction(kind) => {
                let Some(actions) = self.card_actions_mut() else {
                    return RowSelectResult::Absent;
                };
                let prev = actions.selected;
                if !actions.select_kind(*kind) {
                    return RowSelectResult::Absent;
                }
                if actions.selected == prev {
                    return RowSelectResult::Unchanged;
                }
                self.clear_notice();
                RowSelectResult::Selected
            }
            RowHitId::LaunchAsk(choice) => {
                let Some(ask) = self.launch_ask_mut() else {
                    return RowSelectResult::Absent;
                };
                if ask.select_choice(*choice) {
                    RowSelectResult::Selected
                } else {
                    RowSelectResult::Unchanged
                }
            }
            RowHitId::LaunchRefused(option) => {
                let Some(refused) = self.launch_refused_mut() else {
                    return RowSelectResult::Absent;
                };
                let prev = refused.selected_index();
                if !refused.select_option(option) {
                    return RowSelectResult::Absent;
                }
                if refused.selected_index() == prev {
                    RowSelectResult::Unchanged
                } else {
                    RowSelectResult::Selected
                }
            }
            RowHitId::ContinueOutcome(seat_id) => {
                let Some(outcome) = self.continue_outcome_mut() else {
                    return RowSelectResult::Absent;
                };
                let prev = outcome.selected_index();
                if !outcome.select_seat(seat_id) {
                    return RowSelectResult::Absent;
                }
                if outcome.selected_index() == prev {
                    return RowSelectResult::Unchanged;
                }
                self.clear_notice();
                RowSelectResult::Selected
            }
            RowHitId::PromptHistory(hist_id) => {
                let (Some(history), Some(setup)) = (self.prompt_history(), self.launch.ready())
                else {
                    return RowSelectResult::Absent;
                };
                let matches = matching_history_indices(&setup.prompt_history, &history.filter);
                let Some(pos) = matches.iter().position(|&idx| {
                    PromptHistoryId::from_entry(&setup.prompt_history[idx]) == *hist_id
                }) else {
                    return RowSelectResult::Absent;
                };
                let current = resolve_history_selected(
                    &setup.prompt_history,
                    &matches,
                    history.selected.as_ref(),
                );
                if pos == current {
                    return RowSelectResult::Unchanged;
                }
                if let Some(history) = self.prompt_history_mut() {
                    history.selected = Some(hist_id.clone());
                }
                self.clear_transient_notice(true);
                RowSelectResult::Selected
            }
        }
    }

    fn activate_row_by_hit_id(
        &mut self,
        id: &RowHitId,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        match id {
            RowHitId::Entry(_) => self.activate_selected_list_entry(now),
            RowHitId::NewPicker(_, _) => self.activate_selected_new_picker(),
            RowHitId::CommandPicker(_, _) => self.activate_selected_command_picker(now),
            RowHitId::SettingPicker(_, _) => self.activate_selected_setting_picker(),
            RowHitId::CardAction(_) => self.activate_selected_card_action(),
            RowHitId::LaunchAsk(_) => Some(self.activate_selected_launch_ask(now)),
            RowHitId::LaunchRefused(_) => self.activate_selected_launch_refused(),
            RowHitId::ContinueOutcome(_) => self.activate_selected_continue_outcome(),
            RowHitId::PromptHistory(_) => self.activate_selected_prompt_history(),
        }
    }

    fn handle_right_click_row(
        &mut self,
        row_id: RowHitId,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        match &row_id {
            RowHitId::CardAction(_)
            | RowHitId::LaunchAsk(_)
            | RowHitId::LaunchRefused(_)
            | RowHitId::ContinueOutcome(_)
            | RowHitId::PromptHistory(_)
            | RowHitId::SettingPicker(_, _) => None,
            RowHitId::NewPicker(_, _) => {
                if self.select_row_by_hit_id(&row_id) == RowSelectResult::Absent {
                    return None;
                }
                if let Some(active) = self.field.as_mut() {
                    active.touched = true;
                }
                self.cycle_field(true);
                Some(KeyOutcome::Continue)
            }
            RowHitId::CommandPicker(field_id, _) => {
                let active = self.command_field.as_ref()?;
                if active.field_id != *field_id
                    || active.is_text_editor()
                    || matches!(active.kind, CommandPickerKind::Flags)
                {
                    return None;
                }
                if self.select_row_by_hit_id(&row_id) == RowSelectResult::Absent {
                    return None;
                }
                if let Some(field) = self.command_field.as_mut() {
                    field.touched = true;
                }
                self.cycle_command_field(true, now);
                Some(KeyOutcome::Continue)
            }
            RowHitId::Entry(entry_id) => {
                if self.takeover.is_some()
                    || self.field.is_some()
                    || self.command_field.is_some()
                    || self.setting_picker.is_some()
                {
                    return None;
                }
                match self.mode() {
                    Mode::Cards => {
                        if self.select_row_by_hit_id(&row_id) == RowSelectResult::Absent {
                            return None;
                        }
                        self.open_card_actions();
                        Some(KeyOutcome::Continue)
                    }
                    Mode::New => {
                        if self.launch.is_loading() {
                            return None;
                        }
                        let setup = self.launch.ready()?;
                        let entries = self.entries();
                        let pos = entries.iter().position(|e| e.id == *entry_id)?;
                        self.new_row_for_entry(setup, &entries[pos])?;
                        if self.select_row_by_hit_id(&row_id) == RowSelectResult::Absent {
                            return None;
                        }
                        let entries = self.entries();
                        let base = self.resolve_committed_new_draft(&entries)?;
                        let first = FormField::first(&base.summary);
                        self.open_field(first, self.input_mode, self.input_mode);
                        Some(KeyOutcome::Continue)
                    }
                    Mode::Commands => {
                        let entries = self.entries();
                        let entry = entries.iter().find(|e| e.id == *entry_id)?;
                        if entry.continue_launch.is_some() {
                            return None;
                        }
                        let row = entry.command_row.as_deref()?;
                        match row.kind {
                            CommandRowKind::Setting(setting) => {
                                if self.select_row_by_hit_id(&row_id) == RowSelectResult::Absent {
                                    return None;
                                }
                                self.open_setting_picker(setting, Mode::Commands);
                                Some(KeyOutcome::Continue)
                            }
                            CommandRowKind::Reload => None,
                            _ => {
                                let cat_entry = row.entry?;
                                if !row.has_visible_args() {
                                    return None;
                                }
                                let base_args = self.command_row_base_args(row);
                                let form = build_command_form(cat_entry, &base_args, None, 4);
                                if form.field_ids().is_empty() {
                                    return None;
                                }
                                if self.select_row_by_hit_id(&row_id) == RowSelectResult::Absent {
                                    return None;
                                }
                                self.open_command_field_from_list(true, now);
                                Some(KeyOutcome::Continue)
                            }
                        }
                    }
                    Mode::Keys => {
                        let entries = self.entries();
                        let entry = entries.iter().find(|e| e.id == *entry_id)?;
                        if !entry
                            .key_row
                            .as_deref()
                            .is_some_and(|row| matches!(row.kind, KeyRowKind::NativeRoomStyle))
                        {
                            return None;
                        }
                        let setting = setting_by_key("room.style")?;
                        if self.select_row_by_hit_id(&row_id) == RowSelectResult::Absent {
                            return None;
                        }
                        self.open_setting_picker(setting, Mode::Keys);
                        Some(KeyOutcome::Continue)
                    }
                }
            }
        }
    }

    fn handle_list_wheel(&mut self, delta: isize) -> bool {
        if let Some(ask) = self.launch_ask_mut() {
            let choice = if delta > 0 {
                AskChoice::Accept
            } else {
                AskChoice::Decline
            };
            return ask.select_choice(choice);
        }
        if self.launch_refused().is_some() {
            return self.move_refused_selection(delta);
        }
        if self.continue_outcome().is_some() {
            return self.move_continue_outcome(delta);
        }
        if self.card_actions().is_some() {
            return self.move_card_actions_selection(delta);
        }
        if self.prompt_history().is_some() {
            let moved = self.move_prompt_history_selection(delta);
            if moved {
                self.clear_transient_notice(true);
            }
            return moved;
        }
        if self.takeover.is_some() {
            return false;
        }
        if self.setting_picker.is_some() {
            return self.move_setting_picker_selection(delta);
        }
        if let Some(active) = self.command_field.as_ref() {
            if active.is_text_editor() {
                return false;
            }
            return self.move_command_picker_selection(delta);
        }
        if let Some(active) = self.field.as_ref() {
            if active.kind.is_text() {
                return false;
            }
            return self.move_picker_selection(delta);
        }
        if self.mode() == Mode::New && self.launch.is_loading() {
            return false;
        }
        let entries = self.entries();
        if entries.is_empty() {
            return false;
        }
        let next = self
            .selected
            .saturating_add_signed(delta)
            .min(entries.len() - 1);
        if next == self.selected {
            return false;
        }
        self.move_selection(delta);
        true
    }

    fn handle_input_field_click(&mut self, hit: InputFieldHit, click_x: u16) -> bool {
        if self.setting_picker.is_some() || self.command_field.is_some() || self.field.is_some() {
            if self.input_mode == InputMode::Navigating {
                self.input_mode = InputMode::Typing;
                return true;
            }
            return false;
        }
        if self.takeover.is_some() {
            return false;
        }
        let (prefix_len, editable, cursor_in_editable) = self.editable_query_parts();
        let (before, after) = editable.split_at(cursor_in_editable);
        let offset_in_editable = if let Some(cursor_x) = hit.cursor_x {
            if click_x < cursor_x {
                scrolled_click_byte_offset(before, hit.text_x, hit.scroll, click_x)
            } else if click_x == cursor_x {
                before.len()
            } else {
                let after_col = usize::from(click_x - cursor_x - 1);
                before.len() + rimz::tui::text_area::byte_offset_for_column(after, after_col)
            }
        } else if hit.nav_trimmed_leading_space && click_x < hit.text_x && hit.scroll == 0 {
            0
        } else {
            let nav_skip = usize::from(hit.nav_trimmed_leading_space).min(editable.len());
            let nav_text = if editable.is_char_boundary(nav_skip) {
                &editable[nav_skip..]
            } else {
                editable
            };
            let actual_skip = editable.len() - nav_text.len();
            actual_skip + scrolled_click_byte_offset(nav_text, hit.text_x, hit.scroll, click_x)
        };
        let (next_query, next_cursor) = if self.mode() == Mode::New
            && let Some(rest) = options_without_profile(editable)
            && offset_in_editable <= rest.as_ptr() as usize - editable.as_ptr() as usize
        {
            (format!("+ {rest}"), 1)
        } else {
            (self.query.clone(), prefix_len + offset_in_editable)
        };
        let changed = self.input_mode != InputMode::Typing
            || self.cursor != next_cursor
            || self.query != next_query;
        self.input_mode = InputMode::Typing;
        self.query = next_query;
        self.cursor = next_cursor;
        changed
    }

    fn close_setting_picker(&mut self) -> bool {
        let Some(active) = self.setting_picker.take() else {
            return false;
        };
        self.input_mode = active.return_input_mode;
        self.clear_transient_notice(false);
        true
    }

    fn close_command_field(&mut self, clear_notice: bool) -> bool {
        let Some(active) = self.command_field.take() else {
            return false;
        };
        if active.is_text_editor()
            && !active.editing_new_worktree
            && active.touched
            && let Some(edit) = text_edit_for_field(&active)
        {
            let updated = rewrite_command_argv(active.entry, &active.base_args, &edit);
            self.commit_command_args_to_query(active.entry, &updated);
        }
        self.clear_command_field_pending();
        self.input_mode = active.return_input_mode;
        if clear_notice {
            self.clear_transient_notice(false);
        }
        true
    }

    fn close_new_field(&mut self) -> bool {
        let Some(active_kind) = self.field.as_ref().map(|f| f.kind) else {
            return false;
        };
        if active_kind.is_text() {
            self.commit_active_text_field();
        }
        let return_mode = self
            .field
            .take()
            .map_or(InputMode::Typing, |f| f.return_input_mode);
        self.input_mode = return_mode;
        if !active_kind.is_text() {
            self.preview_trigger = PreviewTrigger::ListSelection;
            self.clear_transient_notice(true);
        }
        true
    }

    fn close_card_actions(&mut self) -> bool {
        if !matches!(self.takeover, Some(BodyTakeover::CardActions(_))) {
            return false;
        }
        if let Some(BodyTakeover::CardActions(actions)) = self.takeover.take() {
            self.input_mode = actions.return_input_mode;
        }
        self.clear_notice();
        true
    }

    fn close_plan(&mut self) -> bool {
        let Some(return_mode) = self.plan_view().map(|plan| plan.return_input_mode) else {
            return false;
        };
        self.close_takeover();
        if self.field.is_none() {
            self.input_mode = return_mode;
        }
        true
    }

    fn close_prompt_editor(&mut self) -> bool {
        let Some(return_mode) = self.prompt_editor().map(|editor| editor.return_input_mode) else {
            return false;
        };
        self.commit_prompt_editor();
        self.takeover = None;
        self.input_mode = return_mode;
        true
    }

    fn close_prompt_history_to_editor(&mut self) -> bool {
        if !matches!(self.takeover, Some(BodyTakeover::PromptHistory(_))) {
            return false;
        }
        if let Some(BodyTakeover::PromptHistory(hist)) = self.takeover.take() {
            self.takeover = Some(BodyTakeover::PromptEditor(Box::new(hist.editor)));
        }
        self.clear_transient_notice(true);
        true
    }

    fn handle_breadcrumb_click(&mut self, target: BreadcrumbTarget) -> bool {
        match target {
            BreadcrumbTarget::OutputClearFind => self
                .output_view_mut()
                .is_some_and(|view| !view.status.is_running() && view.clear_find()),
            BreadcrumbTarget::OutputClose => {
                if self
                    .output_view()
                    .is_some_and(|view| !view.status.is_running())
                {
                    self.close_output_back();
                    true
                } else {
                    false
                }
            }
            BreadcrumbTarget::OutputCloseToAgents => {
                if !self
                    .output_view()
                    .is_some_and(|view| !view.status.is_running())
                {
                    return false;
                }
                let return_mode = match self.takeover.take() {
                    Some(BodyTakeover::Output(view)) => match view.origin {
                        OutputOrigin::CardActions(actions) => Some(actions.return_input_mode),
                        _ => None,
                    },
                    other => {
                        self.takeover = other;
                        return false;
                    }
                };
                if let Some(mode) = return_mode {
                    self.input_mode = mode;
                }
                self.clear_notice();
                true
            }
            BreadcrumbTarget::CloseCardActions => self.close_card_actions(),
            BreadcrumbTarget::CloseContinueOutcome => self.close_continue_outcome(),
            BreadcrumbTarget::ClosePlan => self.close_plan(),
            BreadcrumbTarget::ClosePromptEditor => self.close_prompt_editor(),
            BreadcrumbTarget::ClosePromptHistoryToEditor => self.close_prompt_history_to_editor(),
            BreadcrumbTarget::ClosePromptHistoryToList => {
                self.close_prompt_history_to_editor() && self.close_prompt_editor()
            }
            BreadcrumbTarget::CloseSettingPicker => self.close_setting_picker(),
            BreadcrumbTarget::CloseCommandField => self.close_command_field(true),
            BreadcrumbTarget::CloseNewField => self.close_new_field(),
        }
    }

    fn prepare_leave_tab(&mut self) -> Option<Box<OutputViewState>> {
        self.close_setting_picker();
        self.close_command_field(false);
        self.close_new_field();
        if self.close_prompt_history_to_editor() {
            self.close_prompt_editor();
            return None;
        }
        if self.close_prompt_editor()
            || self.close_card_actions()
            || self.close_plan()
            || self.close_continue_outcome()
        {
            return None;
        }
        match self.takeover.take() {
            Some(BodyTakeover::Output(view)) => Some(view),
            Some(BodyTakeover::LaunchRefused(_)) | None => None,
            Some(other) => {
                self.takeover = Some(other);
                None
            }
        }
    }

    fn save_current_tab_snapshot(&mut self) {
        let finished_output = self.prepare_leave_tab();
        let mode = self.mode();
        let entries = self.entries();
        let selected_id = (mode != Mode::Keys || self.selected != 0)
            .then(|| entries.get(self.selected).map(|entry| entry.id.clone()))
            .flatten();
        let live_draft = (mode == Mode::New)
            .then(|| self.live_new_draft_from_current())
            .flatten();
        self.tab_memory.save(
            mode,
            TabSnapshot {
                query: self.query.clone(),
                cursor: self.cursor,
                selected_id,
                scroll: self.scroll,
                input_scroll: self.input_scroll,
                input_mode: self.input_mode,
                repeat_args: self.repeat_args.clone(),
                prefer_team_on_new: self.prefer_team_on_new,
                seeded_room_checkout: self.seeded_room_checkout,
                live_draft,
                finished_output,
            },
        );
    }

    fn switch_tab(&mut self, target: Mode) -> bool {
        if self.drops_tab_select() {
            return false;
        }
        let reloaded = self.check_watched_config_files();
        if self.mode() == target {
            return reloaded;
        }
        self.save_current_tab_snapshot();
        self.revalidation = None;
        self.new_warning_ack = None;
        self.clear_notice();
        if self.has_launch_result() {
            self.launch_exec = LaunchExecState::Idle;
        }
        self.last_click = None;
        if let Some(snap) = self.tab_memory.take(target) {
            self.query = snap.query;
            self.cursor = snap.cursor.min(self.query.len());
            self.input_scroll = snap.input_scroll;
            self.input_mode = snap.input_mode;
            self.repeat_args = snap.repeat_args;
            self.prefer_team_on_new = snap.prefer_team_on_new;
            self.seeded_room_checkout = snap.seeded_room_checkout;
            if target == Mode::New {
                self.draft_offer_hidden = false;
            }
            self.takeover = snap.finished_output.map(BodyTakeover::Output);
            self.preview_trigger = PreviewTrigger::QueryIdle;
            self.initial_selection_pending = false;
            let entries = self.entries();
            if let Some(id) = snap.selected_id.as_deref()
                && let Some(pos) = entries.iter().position(|entry| entry.id == id)
            {
                self.selected = pos;
            } else if self.is_commands_empty_query() {
                self.selected = initial_command_selection(&entries);
            } else {
                self.selected = 0;
            }
            self.scroll = snap.scroll.min(entries.len().saturating_sub(1));
            if target == Mode::Cards
                && let Some(entry) = entries.get(self.selected)
                && entry.rowless_group.is_none()
            {
                self.card_target = Some(entry.id.clone());
            }
        } else {
            self.query = target.prefix().to_owned();
            self.cursor = self.query.len();
            self.input_mode = InputMode::Typing;
            self.scroll = 0;
            self.input_scroll = 0;
            self.repeat_args = None;
            self.prefer_team_on_new = false;
            self.seeded_room_checkout = false;
            if target == Mode::New {
                self.reset_new_draft_baseline("+");
            }
            self.takeover = None;
            self.preview_trigger = PreviewTrigger::QueryIdle;
            self.initial_selection_pending = (target == Mode::Commands
                && self.is_catalog_pending())
                || (target == Mode::New && self.launch.is_loading());
            let entries = self.entries();
            self.selected = match target {
                Mode::Cards => self.initial_card_selection(&entries),
                Mode::Commands => initial_command_selection(&entries),
                Mode::New | Mode::Keys => 0,
            };
            if target == Mode::Cards
                && let Some(entry) = entries.get(self.selected)
                && entry.rowless_group.is_none()
            {
                self.card_target = Some(entry.id.clone());
            }
        }
        true
    }

    pub(super) fn takeover(&self) -> Option<&BodyTakeover> {
        self.takeover.as_ref()
    }

    pub(super) fn plan_view(&self) -> Option<&PlanViewState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::Plan(plan)) => Some(plan),
            _ => None,
        }
    }

    pub(super) fn plan_view_mut(&mut self) -> Option<&mut PlanViewState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::Plan(plan)) => Some(plan),
            _ => None,
        }
    }

    pub(super) fn output_view(&self) -> Option<&OutputViewState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::Output(view)) => Some(view),
            _ => None,
        }
    }

    pub(super) fn output_view_mut(&mut self) -> Option<&mut OutputViewState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::Output(view)) => Some(view),
            _ => None,
        }
    }

    pub(super) fn act_running(&self) -> Option<&ActRunningState> {
        self.act_running.as_ref()
    }

    pub(super) fn is_act_running(&self) -> bool {
        self.act_running.is_some()
    }

    pub(super) fn with_mux(mut self, mux: MuxName) -> Self {
        self.mux = mux;
        self
    }

    pub(super) fn with_config_watch(mut self, watch: ConfigWatch) -> Self {
        self.config_watch = Some(watch);
        self
    }

    pub(super) fn check_watched_config_files(&mut self) -> bool {
        if self.settings.is_in_memory() {
            return false;
        }
        let Some(watch) = self.config_watch.as_mut() else {
            return false;
        };
        if !watch.poll_changed() {
            return false;
        }
        self.theme_reload_needed = true;
        self.room_keys_reload_needed = true;
        self.keep_selected_row(|state| {
            if !matches!(state.settings, SettingsState::Unloaded) {
                state.settings.reload_from_disk();
            }
            state.reload_saved_keys();
            true
        });
        true
    }

    pub(super) fn mux(&self) -> MuxName {
        self.mux
    }

    pub(super) fn settings(&self) -> &SettingsState {
        &self.settings
    }

    pub(super) fn setting_picker(&self) -> Option<&SettingPickerState> {
        self.setting_picker.as_ref()
    }

    pub(super) fn setting_picker_mut(&mut self) -> Option<&mut SettingPickerState> {
        self.setting_picker.as_mut()
    }

    pub(super) fn keys_data(&self) -> &KeysData {
        self.keys_data
            .as_deref()
            .unwrap_or_else(|| default_keys_data().as_ref())
    }

    pub(super) fn resolve_setting_picker(&self) -> Option<SettingPickerView> {
        let picker = self.setting_picker.as_ref()?;
        let current = self.settings.value_of(picker.setting.key);
        Some(build_setting_picker_view(picker, current))
    }

    pub(super) fn preview_theme_scheme(&self) -> Option<String> {
        let picker = self.setting_picker.as_ref()?;
        if picker.setting.key != "theme.scheme" {
            return None;
        }
        let view = self.resolve_setting_picker()?;
        view.selected_row().map(|row| row.value.display.clone())
    }

    pub(super) fn take_theme_reload_needed(&mut self) -> bool {
        std::mem::take(&mut self.theme_reload_needed)
    }

    pub(super) fn take_room_keys_reload_needed(&mut self) -> bool {
        std::mem::take(&mut self.room_keys_reload_needed)
    }

    pub(super) fn begin_act(&mut self, args: &[String], command_path: String) {
        let cmd = command_line(args);
        let display_command = cmd.strip_prefix("rimz ").unwrap_or(&cmd).to_owned();
        self.begin_act_with_display(display_command, command_path);
    }

    pub(super) fn begin_act_with_display(&mut self, display_command: String, command_path: String) {
        self.clear_notice();
        self.act_running_owner = Some(self.current_launch_owner());
        self.act_running = Some(ActRunningState::starting(display_command, command_path));
    }

    pub(super) fn begin_setting_write(&mut self, pending: PendingSettingWrite) {
        let display = format!("setting {}…", pending.setting.key);
        let command_path = format!("config set {}", pending.setting.key);
        self.pending_setting_write = Some(pending);
        self.begin_act_with_display(display, command_path);
    }

    pub(super) fn begin_reload_act(&mut self) {
        self.reload_act_in_flight = true;
    }

    pub(super) fn tick_act(&mut self, elapsed: Duration, frame: usize, canceling: bool) -> bool {
        let Some(act) = self.act_running.as_mut() else {
            return false;
        };
        let was_visible = act.is_visible();
        let prev_frame = act.frame % crate::cli::spinner::SPINNER_FRAMES.len();
        let prev_secs = (act.elapsed >= Duration::from_secs(2)).then_some(act.elapsed.as_secs());
        let prev_canceling = act.canceling;
        act.elapsed = elapsed;
        act.frame = frame;
        act.canceling = canceling;
        let is_visible = act.is_visible();
        if !is_visible && !was_visible {
            return false;
        }
        let next_secs = (elapsed >= Duration::from_secs(2)).then_some(elapsed.as_secs());
        was_visible != is_visible
            || prev_canceling != canceling
            || frame % crate::cli::spinner::SPINNER_FRAMES.len() != prev_frame
            || next_secs != prev_secs
    }

    pub(super) fn finish_act(&mut self, outcome: ActOutcome) {
        let finished_path = self.act_running.take().map(|running| running.command_path);
        let act_owner = self
            .act_running_owner
            .take()
            .unwrap_or_else(|| self.current_launch_owner());
        if let Some(pending) = self.pending_setting_write.take() {
            match outcome {
                ActOutcome::Success => {
                    let return_input_mode = self
                        .setting_picker
                        .take()
                        .map_or(InputMode::Typing, |picker| picker.return_input_mode);
                    self.input_mode = return_input_mode;
                    if self.settings.is_in_memory() {
                        let next_value = if pending.is_unset {
                            CurrentValue::Unset
                        } else {
                            CurrentValue::Set(pending.display_value.clone())
                        };
                        self.settings
                            .apply_in_memory(pending.setting.key, next_value);
                    } else {
                        self.settings.reload_from_disk();
                    }
                    if is_theme_key(pending.setting.key) {
                        self.theme_reload_needed = true;
                    }
                    self.reload_saved_keys();
                    let after = pending
                        .setting
                        .after_write(&pending.display_value, self.settings.effective_room_style());
                    self.set_plain_notice(Notice {
                        tone: NoticeTone::Success,
                        text: after.sentence,
                    });
                    if self.room_keys_record.is_some() {
                        let pending_reload = self.is_pending_reload();
                        if pending_reload && after.offers_reload {
                            self.in_session_reload_after = Some(pending.setting.key);
                            self.select_reload_row();
                        } else if !pending_reload {
                            self.in_session_pending_reload = false;
                            self.in_session_reload_after = None;
                            let len = self.entries().len();
                            self.selected = self.selected.min(len.saturating_sub(1));
                            self.scroll = self.scroll.min(len.saturating_sub(1));
                        }
                    } else if after.offers_reload {
                        self.in_session_pending_reload = true;
                        self.in_session_reload_after = Some(pending.setting.key);
                        self.select_reload_row();
                    }
                }
                ActOutcome::Failed { notice } => {
                    self.set_row_notice_for(
                        Notice {
                            tone: NoticeTone::Alarm,
                            text: notice,
                        },
                        act_owner,
                    );
                    let entries = self.entries();
                    self.clear_stale_row_notice(&entries);
                }
                ActOutcome::Canceled {
                    command_path,
                    killed,
                } => {
                    let verb = if killed { "killed" } else { "canceled" };
                    self.set_row_notice_for(
                        Notice {
                            tone: NoticeTone::Muted,
                            text: format!("{verb} {command_path}"),
                        },
                        act_owner,
                    );
                    let entries = self.entries();
                    self.clear_stale_row_notice(&entries);
                }
            }
            return;
        }
        let finished_reload = std::mem::take(&mut self.reload_act_in_flight)
            || finished_path.as_deref() == Some("reload");
        let succeeded = outcome == ActOutcome::Success;
        match outcome {
            ActOutcome::Success => {
                self.closed = true;
            }
            ActOutcome::Failed { notice } => {
                self.set_row_notice_for(
                    Notice {
                        tone: NoticeTone::Alarm,
                        text: notice,
                    },
                    act_owner,
                );
                let entries = self.entries();
                self.clear_stale_row_notice(&entries);
            }
            ActOutcome::Canceled {
                command_path,
                killed,
            } => {
                let verb = if killed { "killed" } else { "canceled" };
                self.set_row_notice_for(
                    Notice {
                        tone: NoticeTone::Muted,
                        text: format!("{verb} {command_path}"),
                    },
                    act_owner,
                );
                let entries = self.entries();
                self.clear_stale_row_notice(&entries);
            }
        }
        if finished_reload {
            self.finish_reload_run(succeeded);
        }
    }

    pub(super) fn open_output_view_from_commands(
        &mut self,
        args: Vec<String>,
        records_history: bool,
        stream_follow_default: bool,
    ) {
        let entries = self.entries();
        let (parsed, _, _) = self.resolve_command_view(&entries);
        let (entry, form_args, command_path) = if let Some(parsed) = parsed {
            (
                Some(parsed.entry),
                parsed.display_args,
                parsed.entry.path.join(" "),
            )
        } else if let Some(row) = entries
            .get(self.selected)
            .and_then(|e| e.command_row.as_deref())
        {
            let path = row.entry.map_or_else(
                || command_path_for_args(&row.base_args),
                |cat| cat.path.join(" "),
            );
            (row.entry, row.base_args.clone(), path)
        } else {
            let path = command_path_for_args(&args);
            (None, args.clone(), path)
        };
        let origin = OutputOrigin::Commands { entry, form_args };
        let view = OutputViewState::starting(
            origin,
            command_path,
            args,
            records_history,
            stream_follow_default,
        );
        self.clear_notice();
        self.command_field = None;
        self.clear_command_field_pending();
        self.takeover = Some(BodyTakeover::Output(Box::new(view)));
    }

    pub(super) fn open_output_view_from_keys(
        &mut self,
        args: Vec<String>,
        records_history: bool,
        stream_follow_default: bool,
    ) {
        let command_path = command_path_for_args(&args);
        let view = OutputViewState::starting(
            OutputOrigin::Keys,
            command_path,
            args,
            records_history,
            stream_follow_default,
        );
        self.clear_notice();
        self.command_field = None;
        self.clear_command_field_pending();
        self.takeover = Some(BodyTakeover::Output(Box::new(view)));
    }

    fn take_card_actions_origin(&mut self) -> OutputOrigin {
        match self.takeover.take() {
            Some(BodyTakeover::CardActions(actions)) => OutputOrigin::CardActions(actions),
            other => {
                self.takeover = other;
                OutputOrigin::Commands {
                    entry: None,
                    form_args: Vec::new(),
                }
            }
        }
    }

    pub(super) fn open_output_view_from_actions(&mut self, args: Vec<String>) {
        let command_path = command_path_for_args(&args);
        let origin = self.take_card_actions_origin();
        let view = OutputViewState::starting(origin, command_path, args, false, false);
        self.clear_notice();
        self.takeover = Some(BodyTakeover::Output(Box::new(view)));
    }

    pub(super) fn open_static_output_from_actions(
        &mut self,
        command_path: String,
        lines: Vec<String>,
    ) {
        let origin = self.take_card_actions_origin();
        let view = OutputViewState::static_text(origin, command_path, lines);
        self.clear_notice();
        self.takeover = Some(BodyTakeover::Output(Box::new(view)));
    }

    pub(super) fn restart_output_view(&mut self) -> Option<(Vec<String>, bool)> {
        let view = self.output_view_mut()?;
        if view.status.is_static() {
            return None;
        }
        view.restart();
        Some((view.args.clone(), view.records_history))
    }

    pub(super) fn fail_output_start(&mut self, error: String) {
        if let Some(view) = self.output_view_mut() {
            view.set_start_error(error);
        }
    }

    pub(super) fn launch_ask(&self) -> Option<&LaunchAskState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::LaunchAsk(ask)) => Some(ask),
            _ => None,
        }
    }

    pub(super) fn launch_ask_mut(&mut self) -> Option<&mut LaunchAskState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::LaunchAsk(ask)) => Some(ask),
            _ => None,
        }
    }

    pub(super) fn launch_refused(&self) -> Option<&LaunchRefusedState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::LaunchRefused(refused)) => Some(refused),
            _ => None,
        }
    }

    pub(super) fn launch_refused_mut(&mut self) -> Option<&mut LaunchRefusedState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::LaunchRefused(refused)) => Some(refused),
            _ => None,
        }
    }

    pub(super) fn prompt_editor(&self) -> Option<&PromptEditorState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::PromptEditor(editor)) => Some(editor),
            _ => None,
        }
    }

    pub(super) fn prompt_editor_mut(&mut self) -> Option<&mut PromptEditorState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::PromptEditor(editor)) => Some(editor),
            _ => None,
        }
    }

    pub(super) fn prompt_history(&self) -> Option<&PromptHistoryState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::PromptHistory(history)) => Some(history),
            _ => None,
        }
    }

    pub(super) fn prompt_history_mut(&mut self) -> Option<&mut PromptHistoryState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::PromptHistory(history)) => Some(history),
            _ => None,
        }
    }

    pub(super) fn card_actions(&self) -> Option<&CardActionsState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::CardActions(actions)) => Some(actions),
            _ => None,
        }
    }

    pub(super) fn card_actions_mut(&mut self) -> Option<&mut CardActionsState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::CardActions(actions)) => Some(actions),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn set_prompt_history_for_test(
        &mut self,
        entries: Vec<rimz::prompt_history::PromptEntry>,
    ) {
        if let Some(setup) = self.launch.ready_mut() {
            setup.prompt_history = entries;
        }
    }

    pub(super) fn pending_team_seat_load(&self) -> Option<&str> {
        if let Some(team) = self.card_actions().and_then(CardActionsState::pending_team) {
            return Some(team);
        }
        if self.mode() == Mode::Commands
            && let Some(team) = self.command_target_team()
        {
            let loaded = self
                .commands_team_load
                .as_ref()
                .is_some_and(|(cached, state)| {
                    cached == team
                        && !matches!(
                            state,
                            TeamSeatLoadState::Loading { .. } | TeamSeatLoadState::NotNeeded
                        )
                });
            if !loaded {
                return Some(team);
            }
        }
        None
    }

    pub(super) fn apply_team_seat_load(
        &mut self,
        team: &str,
        outcome: TeamSeatLoadOutcome,
    ) -> bool {
        if let Some(actions) = self.card_actions_mut() {
            return actions.apply_load(team, outcome);
        }
        if self.mode() == Mode::Commands && self.command_target_team() == Some(team) {
            let next = match outcome {
                TeamSeatLoadOutcome::Loaded(seats) => TeamSeatLoadState::Loaded(seats),
                TeamSeatLoadOutcome::NotDefined => TeamSeatLoadState::NotDefined,
                TeamSeatLoadOutcome::Failed(error) => TeamSeatLoadState::Failed(error),
            };
            if self
                .commands_team_load
                .as_ref()
                .is_some_and(|(cached, state)| cached == team && *state == next)
            {
                return false;
            }
            let selected_id = self
                .entries()
                .get(self.selected)
                .map(|entry| entry.id.clone());
            self.commands_team_load = Some((team.to_owned(), next));
            let entries = self.entries();
            if let Some(id) = selected_id
                && let Some(pos) = entries.iter().position(|entry| entry.id == id)
            {
                self.selected = pos;
            } else if entries.is_empty() {
                self.selected = 0;
            } else {
                self.selected = self.selected.min(entries.len() - 1);
            }
            self.clear_stale_launch_failure(&entries);
            self.clear_stale_row_notice(&entries);
            return true;
        }
        false
    }

    pub(super) fn selected_prompt_history_entry(
        &self,
    ) -> Option<&rimz::prompt_history::PromptEntry> {
        let history = self.prompt_history()?;
        let setup = self.launch.ready()?;
        let matches = matching_history_indices(&setup.prompt_history, &history.filter);
        let selected_idx =
            resolve_history_selected(&setup.prompt_history, &matches, history.selected.as_ref());
        let idx = *matches.get(selected_idx)?;
        setup.prompt_history.get(idx)
    }

    pub(super) fn active_form_field(&self) -> Option<FormField> {
        if self.prompt_editor().is_some() || self.prompt_history().is_some() {
            Some(FormField::Prompt)
        } else {
            self.field.as_ref().map(|f| f.kind)
        }
    }

    pub(super) fn continue_outcome(&self) -> Option<&ContinueOutcomeState> {
        match self.takeover.as_ref() {
            Some(BodyTakeover::ContinueOutcome(outcome)) => Some(outcome),
            _ => None,
        }
    }

    pub(super) fn continue_outcome_mut(&mut self) -> Option<&mut ContinueOutcomeState> {
        match self.takeover.as_mut() {
            Some(BodyTakeover::ContinueOutcome(outcome)) => Some(outcome),
            _ => None,
        }
    }

    pub(super) fn published_seat_card(
        &self,
        team: &str,
        role: &str,
        lane: &str,
    ) -> Option<&Candidate> {
        let mut matches = self
            .cards
            .iter()
            .filter(|card| card_matches_seat(card, team, role, lane));
        let first = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(first)
    }

    fn published_card_by_id(&self, id: &str) -> Option<&Candidate> {
        if id.is_empty() {
            return None;
        }
        let mut by_id = self
            .cards
            .iter()
            .filter(|card| card.id == id && card.pane.is_some());
        let first = by_id.next()?;
        by_id.next().is_none().then_some(first)
    }

    pub(super) fn published_target_card(&self, target: &ContinueFocusTarget) -> Option<&Candidate> {
        if let Some(id) = target.receipt_id()
            && let Some(card) = self.published_card_by_id(id)
        {
            return Some(card);
        }
        match target {
            ContinueFocusTarget::TeamSeat { seat, .. } => {
                self.published_seat_card(&seat.team, &seat.role, &seat.lane)
            }
            ContinueFocusTarget::Session {
                id, handle, seat, ..
            } => {
                if let Some(card) = self.published_card_by_id(id) {
                    return Some(card);
                }
                if let Some(seat) = seat
                    && let Some(card) = self.published_seat_card(&seat.team, &seat.role, &seat.lane)
                {
                    return Some(card);
                }
                let bare = handle.trim_start_matches('@');
                if !bare.is_empty() {
                    let mut by_launch = self.cards.iter().filter(|card| {
                        rimz::ids::AgentSessionId::from(card.id.as_str()).is_provisional()
                            && card.pane.is_some()
                            && card.name.trim_start_matches('@') == bare
                    });
                    if let Some(first) = by_launch.next()
                        && by_launch.next().is_none()
                    {
                        return Some(first);
                    }
                }
                None
            }
        }
    }

    pub(super) fn published_target_pane(&self, target: &ContinueFocusTarget) -> Option<&PaneId> {
        self.published_target_card(target)
            .and_then(|card| card.pane.as_ref())
    }

    pub(super) fn has_launch_takeover(&self) -> bool {
        self.launch_ask().is_some()
            || self.launch_refused().is_some()
            || self.continue_outcome().is_some()
    }

    #[cfg(test)]
    pub(super) fn open_launch_ask(&mut self, ask: LaunchAsk, launch_args: &[String]) {
        self.open_launch_ask_at(ask, launch_args, None);
    }

    #[cfg(test)]
    pub(super) fn open_launch_ask_at(
        &mut self,
        ask: LaunchAsk,
        launch_args: &[String],
        opened_at: Option<Instant>,
    ) {
        self.open_launch_ask_with_context_at(ask, launch_args, None, opened_at);
    }

    pub(super) fn open_launch_ask_with_context_at(
        &mut self,
        ask: LaunchAsk,
        launch_args: &[String],
        continue_context: Option<(String, Vec<String>)>,
        opened_at: Option<Instant>,
    ) {
        let profile = self
            .launching_status()
            .map(|status| status.summary.profile.clone())
            .or_else(|| {
                let entries = self.entries();
                self.selected_new_row(&entries)
                    .map(|row| row.name().to_owned())
            })
            .unwrap_or_default();
        let origin = match continue_context {
            Some((seat, earlier_started)) => LaunchAskOrigin::Continue {
                seat,
                earlier_started,
            },
            None if self.mode() == Mode::New => LaunchAskOrigin::New,
            None => LaunchAskOrigin::Agents,
        };
        let action = Action {
            args: launch_args.to_vec(),
            effect: Effect::Launch,
        };
        let footer = FooterCommand::from_action(&action, true);
        let raw_paths: Vec<&str> = match &ask {
            LaunchAsk::UnmanagedCheckout { path, .. } => vec![path],
            LaunchAsk::CrossRepo {
                room_root,
                git_root,
                ..
            } => vec![room_root, git_root],
        };
        let literal_paths = raw_paths
            .into_iter()
            .map(|path| rimz::theme::fmt::home_relative_path(Path::new(path)))
            .collect();
        self.takeover = Some(BodyTakeover::LaunchAsk(Box::new(LaunchAskState {
            ask,
            origin,
            selected: AskChoice::Decline,
            scroll: 0,
            profile,
            footer,
            opened_at,
            pending_accept_at: None,
            literal_paths,
        })));
    }

    pub(super) fn tick_launch_ask(&mut self, now: Instant) -> bool {
        let due = self
            .launch_ask()
            .and_then(|ask| ask.pending_accept_at)
            .is_some_and(|deadline| now >= deadline);
        if !due {
            return false;
        }
        self.takeover = None;
        true
    }

    pub(super) fn launch_ask_deadline(&self, now: Instant) -> Option<Duration> {
        let deadline = self.launch_ask()?.pending_accept_at?;
        Some(deadline.saturating_duration_since(now))
    }

    pub(super) fn close_takeover(&mut self) -> bool {
        self.takeover.take().is_some()
    }

    pub(super) fn open_plan_view(&mut self, now: Instant) -> Option<PlanTarget> {
        if self.mode() != Mode::New
            || self.launch.is_loading()
            || self.is_launching()
            || self.is_checking()
        {
            return None;
        }
        let entries = self.entries();
        let (draft, _) = self.resolve_new_draft_and_picker(&entries);
        let draft = draft?;
        if draft.block.is_some() {
            return None;
        }
        let action = draft.action?;
        if action.effect != Effect::Launch {
            return None;
        }
        let first_request = draft.preview_requests.first()?;
        let selected = self.selected_new_row(&entries)?;
        let mut spec = match selected {
            SelectedNewRow::Team(team) => {
                let parsed = match TeamDraft::parse(&first_request.query) {
                    TeamDraftParse::Ready(parsed) => parsed,
                    TeamDraftParse::Pending(_) | TeamDraftParse::Error(_) => return None,
                };
                let seats: Vec<PlanSeatTarget> = team
                    .seats
                    .iter()
                    .filter(|seat| seat.previewable)
                    .map(|seat| PlanSeatTarget {
                        role: seat.role.clone(),
                        is_leader: seat.is_leader,
                        explain_argv: parsed.seat_explain_argv(&seat.role),
                    })
                    .collect();
                if seats.is_empty() {
                    return None;
                }
                PlanSpec::Team {
                    team: team.name.clone(),
                    seats,
                }
            }
            SelectedNewRow::Recent { .. } | SelectedNewRow::Profile(_) => {
                let explain_argv = match LaunchDraft::parse(&first_request.query) {
                    DraftParse::Ready(parsed) => parsed.explain_argv(),
                    DraftParse::Pending(_) | DraftParse::Error(_) => return None,
                };
                PlanSpec::Agent { explain_argv }
            }
        };
        let setup = self.launch.ready()?;
        match &mut spec {
            PlanSpec::Agent { explain_argv } => {
                absolutize_prompt_file_flags(explain_argv, &setup.root);
            }
            PlanSpec::Team { seats, .. } => {
                for seat in seats {
                    absolutize_prompt_file_flags(&mut seat.explain_argv, &setup.root);
                }
            }
        }
        let opener = opener_place(setup, self.current_checkout().as_deref());
        let explain_cwd = resolve_explain_cwd(setup, &opener, &draft.summary);
        let model_label = if draft.summary.effective_model_label.is_empty() {
            draft.launch_summary.model.clone()
        } else {
            Some(draft.summary.effective_model_label)
        };
        let prompt_bytes = draft
            .summary
            .prompt
            .as_deref()
            .filter(|text| !text.is_empty())
            .map(str::len);
        let key = first_request.key.clone();
        let target = PlanTarget {
            key,
            launch: PendingLaunch::single(action.args, draft.launch_summary),
            preview_requests: draft.preview_requests,
            model_label,
            spec,
            explain_cwd,
            prompt_bytes,
            preview_error_detail: draft.preview_error_detail,
        };
        let return_input_mode = self
            .prompt_editor()
            .map(|editor| editor.return_input_mode)
            .unwrap_or(self.input_mode);
        self.commit_prompt_editor();
        if let Some(is_text) = self.field.as_ref().map(|active| active.kind.is_text()) {
            if is_text {
                self.commit_active_text_field();
                if let Some(active) = self.field.as_mut() {
                    active.touched = false;
                }
            } else {
                self.commit_active_picker_choice();
            }
        }
        self.new_warning_ack = None;
        self.takeover = Some(BodyTakeover::Plan(Box::new(PlanViewState::loading(
            target.clone(),
            now,
            return_input_mode,
        ))));
        Some(target)
    }

    pub(super) fn apply_explain_outcome(
        &mut self,
        outcome: ExplainChildOutcome,
        now: Instant,
    ) -> bool {
        let Some(plan) = self.plan_view_mut() else {
            return false;
        };
        match outcome {
            ExplainChildOutcome::Loaded(report) => plan.set_loaded(*report, now),
            ExplainChildOutcome::LoadedTeam(plans) => plan.set_loaded_team(plans, now),
            ExplainChildOutcome::Failed { message, detail } => plan.set_error(message, detail),
        }
        true
    }

    #[cfg(test)]
    pub(super) fn set_plan_loaded_for_test(
        &mut self,
        plan: super::plan::ExplainPlan,
        now: Instant,
    ) {
        if let Some(view) = self.plan_view_mut() {
            view.set_loaded(plan, now);
        }
    }

    #[cfg(test)]
    pub(super) fn set_plan_loaded_team_for_test(
        &mut self,
        plans: Vec<super::plan::ExplainPlan>,
        now: Instant,
    ) {
        if let Some(view) = self.plan_view_mut() {
            view.set_loaded_team(plans, now);
        }
    }

    #[cfg(test)]
    pub(super) fn set_plan_error_for_test(&mut self, message: String, detail: Option<String>) {
        if let Some(view) = self.plan_view_mut() {
            view.set_error(message, detail);
        }
    }

    pub(super) fn tick_plan_loading(&mut self, now: Instant) -> bool {
        self.plan_view_mut()
            .is_some_and(|plan| plan.tick_loading(now))
    }

    pub(super) fn is_checking(&self) -> bool {
        self.revalidation.is_some()
    }

    pub(super) fn checking_status(&self) -> Option<CheckingStatus> {
        let check = self.revalidation.as_ref()?;
        Some(CheckingStatus {
            profile: check.launch.summary.profile.clone(),
            model: check.model_label.clone(),
            elapsed: check.elapsed,
            frame: check.frame,
        })
    }

    pub(super) fn new_warning_ack_for(&self, key: Option<&PreviewKey>) -> Option<&str> {
        let ack = self.new_warning_ack.as_ref()?;
        (key == Some(&ack.key)).then_some(ack.short_text.as_str())
    }

    fn shown_seat_warnings_for(
        &self,
        key: &PreviewKey,
        seats: &[String],
    ) -> HashMap<String, Vec<crate::cli::agents_cmd::draft::PreviewWarning>> {
        if seats.is_empty() || self.preview.active_key.as_ref() != Some(key) {
            return HashMap::new();
        }
        let mut shown = HashMap::with_capacity(seats.len());
        for role in seats {
            let Some(res) = self.preview.seat_results.get(role) else {
                return HashMap::new();
            };
            if res.key != *key {
                return HashMap::new();
            }
            match &res.outcome {
                PreviewOutcome::Resolved(preview) => {
                    shown.insert(role.clone(), preview.warnings.clone());
                }
                PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => {
                    return HashMap::new();
                }
            }
        }
        shown
    }

    pub(super) fn request_launch(&mut self, now: Instant) -> RevalidationDecision {
        let skip_revalidation = std::mem::take(&mut self.skip_next_revalidation);
        if self.mode() != Mode::New || self.launch.is_loading() || self.is_launching() {
            return RevalidationDecision::Blocked;
        }
        if let Some(plan) = self.plan_view() {
            if !plan.can_launch() {
                return RevalidationDecision::Blocked;
            }
            let target = plan.target.clone();
            let expected_seats: Vec<String> = target
                .preview_requests
                .iter()
                .filter_map(|req| req.seat.clone())
                .collect();
            let plan_fresh = plan.loaded_fresh_at(now);
            let preview_fresh = self
                .preview
                .is_fresh(&target.key, expected_seats.len(), now);
            if plan_fresh || preview_fresh {
                self.takeover = None;
                self.field = None;
                self.new_warning_ack = None;
                return RevalidationDecision::Launch(target.launch);
            }
            let shown_warnings = if expected_seats.is_empty() {
                self.current_preview()
                    .filter(|res| res.key == target.key)
                    .and_then(|res| match &res.outcome {
                        PreviewOutcome::Resolved(preview) => Some(preview.warnings.clone()),
                        PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => None,
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let shown_seat_warnings = self.shown_seat_warnings_for(&target.key, &expected_seats);
            self.new_warning_ack = None;
            self.preview
                .sync_key(Some(target.key.clone()), expected_seats.len(), now);
            self.revalidation = Some(RevalidationState {
                key: target.key,
                launch: target.launch,
                model_label: target.model_label,
                expected_seats,
                shown_warnings,
                shown_seat_warnings,
                collected_seats: HashMap::new(),
                started_at: now,
                elapsed: Duration::ZERO,
                frame: 0,
            });
            return RevalidationDecision::Check(target.preview_requests);
        }
        let entries = self.entries();
        let Some(draft) = self.resolve_new_draft(&entries) else {
            return RevalidationDecision::Blocked;
        };
        if draft.block.is_some() {
            return RevalidationDecision::Blocked;
        }
        let Some(action) = draft.action else {
            return RevalidationDecision::Blocked;
        };
        if action.effect != Effect::Launch {
            return RevalidationDecision::Blocked;
        }
        let pending = PendingLaunch::single(action.args, draft.launch_summary);
        if skip_revalidation || draft.preview_requests.is_empty() {
            self.new_warning_ack = None;
            return RevalidationDecision::Launch(pending);
        }
        let key = draft.preview_requests[0].key.clone();
        let expected_seats: Vec<String> = draft
            .preview_requests
            .iter()
            .filter_map(|req| req.seat.clone())
            .collect();
        if self.preview.is_fresh(&key, expected_seats.len(), now) {
            self.new_warning_ack = None;
            return RevalidationDecision::Launch(pending);
        }
        let shown_warnings = if expected_seats.is_empty() {
            self.current_preview()
                .filter(|res| res.key == key)
                .and_then(|res| match &res.outcome {
                    PreviewOutcome::Resolved(preview) => Some(preview.warnings.clone()),
                    PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => None,
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let shown_seat_warnings = self.shown_seat_warnings_for(&key, &expected_seats);
        let model_label = if draft.summary.effective_model_label.is_empty() {
            pending.summary.model.clone()
        } else {
            Some(draft.summary.effective_model_label)
        };
        self.new_warning_ack = None;
        self.preview
            .sync_key(Some(key.clone()), expected_seats.len(), now);
        self.revalidation = Some(RevalidationState {
            key,
            launch: pending,
            model_label,
            expected_seats,
            shown_warnings,
            shown_seat_warnings,
            collected_seats: HashMap::new(),
            started_at: now,
            elapsed: Duration::ZERO,
            frame: 0,
        });
        RevalidationDecision::Check(draft.preview_requests)
    }

    pub(super) fn cancel_revalidation(&mut self) -> bool {
        self.revalidation.take().is_some()
    }

    pub(super) fn fail_revalidation_to_launch(&mut self) -> Option<PendingLaunch> {
        let launch = self.revalidation.take().map(|check| check.launch)?;
        self.close_takeover();
        self.field = None;
        self.new_warning_ack = None;
        Some(launch)
    }

    pub(super) fn tick_revalidation(&mut self, now: Instant) -> RevalidationTick {
        let Some(check) = self.revalidation.as_mut() else {
            return RevalidationTick::Idle;
        };
        let elapsed = now.saturating_duration_since(check.started_at);
        if elapsed >= REVALIDATION_TIMEOUT {
            let check = self
                .revalidation
                .take()
                .expect("revalidation present right after check");
            self.close_takeover();
            self.field = None;
            self.new_warning_ack = None;
            let any_refused = check.expected_seats.iter().any(|seat| {
                matches!(
                    check.collected_seats.get(seat),
                    Some(PreviewOutcome::Refused(_))
                )
            });
            if any_refused {
                return RevalidationTick::Redraw;
            }
            return RevalidationTick::TimedOut(check.launch);
        }
        let tick_nanos = crate::cli::spinner::SPINNER_TICK.as_nanos().max(1);
        let spinner_len = crate::cli::spinner::SPINNER_FRAMES.len();
        let was_visible = check.elapsed >= super::output::ACT_RUNNING_SHOW_AFTER;
        let prev_frame = check.frame % spinner_len;
        let prev_secs =
            (check.elapsed >= Duration::from_secs(2)).then_some(check.elapsed.as_secs());
        let next_frame = (elapsed.as_nanos() / tick_nanos) as usize;
        check.elapsed = elapsed;
        check.frame = next_frame;
        let is_visible = elapsed >= super::output::ACT_RUNNING_SHOW_AFTER;
        if !was_visible && !is_visible {
            return RevalidationTick::Waiting;
        }
        let next_secs = (elapsed >= Duration::from_secs(2)).then_some(elapsed.as_secs());
        if was_visible != is_visible
            || next_frame % spinner_len != prev_frame
            || next_secs != prev_secs
        {
            RevalidationTick::Redraw
        } else {
            RevalidationTick::Waiting
        }
    }

    pub(super) fn revalidation_deadline(&self, now: Instant) -> Option<Duration> {
        let check = self.revalidation.as_ref()?;
        let timeout_at = check
            .started_at
            .checked_add(REVALIDATION_TIMEOUT)
            .unwrap_or(now);
        let to_timeout = timeout_at.saturating_duration_since(now);
        Some(to_timeout.min(crate::cli::spinner::SPINNER_TICK))
    }

    pub(super) fn apply_preview_result_checked(
        &mut self,
        result: PreviewResult,
    ) -> PreviewApplyOutcome {
        let matched_check = self
            .revalidation
            .as_ref()
            .is_some_and(|check| check.key == result.key);
        if !matched_check {
            return if self.apply_preview_result(result) {
                PreviewApplyOutcome::Updated
            } else {
                PreviewApplyOutcome::Ignored
            };
        }
        let is_team_check = self
            .revalidation
            .as_ref()
            .is_some_and(|check| !check.expected_seats.is_empty());
        if is_team_check {
            let Some(role) = result.seat.clone() else {
                return PreviewApplyOutcome::Ignored;
            };
            let matches_seat = self
                .revalidation
                .as_ref()
                .is_some_and(|check| check.expected_seats.iter().any(|s| s == &role));
            if !matches_seat {
                return PreviewApplyOutcome::Ignored;
            }
            let outcome_clone = result.outcome.clone();
            self.apply_preview_result(result);
            let all_collected = {
                let check = self
                    .revalidation
                    .as_mut()
                    .expect("revalidation present right after seat check");
                check.collected_seats.insert(role, outcome_clone);
                check.collected_seats.len() >= check.expected_seats.len()
            };
            if !all_collected {
                return PreviewApplyOutcome::Updated;
            }
            let check = self
                .revalidation
                .take()
                .expect("revalidation present right after seat collection");
            let now_ts = self
                .launch
                .ready()
                .map_or_else(jiff::Timestamp::now, |setup| setup.now());
            let any_refused = check.expected_seats.iter().any(|seat| {
                matches!(
                    check.collected_seats.get(seat),
                    Some(PreviewOutcome::Refused(_))
                )
            });
            if any_refused {
                self.takeover = None;
                self.field = None;
                self.new_warning_ack = None;
                return PreviewApplyOutcome::Updated;
            }
            for seat in &check.expected_seats {
                if let Some(PreviewOutcome::Resolved(preview)) = check.collected_seats.get(seat) {
                    let shown = check
                        .shown_seat_warnings
                        .get(seat)
                        .map_or(&[][..], Vec::as_slice);
                    if let Some(unseen) = first_unseen_warning(&preview.warnings, shown) {
                        let short_text =
                            format!("@{seat}: {}", format_revalidation_warning(unseen, now_ts));
                        self.takeover = None;
                        self.field = None;
                        self.new_warning_ack = Some(NewWarningAck {
                            key: check.key,
                            short_text,
                        });
                        return PreviewApplyOutcome::Updated;
                    }
                }
            }
            self.takeover = None;
            self.field = None;
            self.new_warning_ack = None;
            return PreviewApplyOutcome::Launch(check.launch);
        }
        let check = self
            .revalidation
            .take()
            .expect("revalidation present right after key match");
        let now_ts = self
            .launch
            .ready()
            .map_or_else(jiff::Timestamp::now, |setup| setup.now());
        match &result.outcome {
            PreviewOutcome::Resolved(preview) => {
                if let Some(unseen) = first_unseen_warning(&preview.warnings, &check.shown_warnings)
                {
                    let short_text = format_revalidation_warning(unseen, now_ts);
                    let key = result.key.clone();
                    self.apply_preview_result(result);
                    self.takeover = None;
                    self.field = None;
                    self.new_warning_ack = Some(NewWarningAck { key, short_text });
                    PreviewApplyOutcome::Updated
                } else {
                    self.apply_preview_result(result);
                    self.takeover = None;
                    self.field = None;
                    self.new_warning_ack = None;
                    PreviewApplyOutcome::Launch(check.launch)
                }
            }
            PreviewOutcome::Refused(_) => {
                self.apply_preview_result(result);
                self.takeover = None;
                self.field = None;
                self.new_warning_ack = None;
                PreviewApplyOutcome::Updated
            }
            PreviewOutcome::Failed { .. } => {
                self.apply_preview_result(result);
                self.takeover = None;
                self.field = None;
                self.new_warning_ack = None;
                PreviewApplyOutcome::Launch(check.launch)
            }
        }
    }

    pub(super) fn is_launching(&self) -> bool {
        matches!(
            self.launch_exec,
            LaunchExecState::Launching(_) | LaunchExecState::WaitingFocus(_)
        )
    }

    pub(super) fn is_busy_without_ask(&self) -> bool {
        self.launch_ask().is_none()
            && (self.is_launching() || self.is_act_running() || self.is_checking())
    }

    pub(super) fn ignores_non_wheel_mouse(&self) -> bool {
        self.is_busy_without_ask()
            || self
                .output_view()
                .is_some_and(|view| view.status.is_running())
    }

    pub(super) fn drops_tab_select(&self) -> bool {
        self.viewport_too_small || self.launch_ask().is_some() || self.ignores_non_wheel_mouse()
    }

    pub(super) fn is_waiting_continue_focus(&self) -> bool {
        matches!(self.launch_exec, LaunchExecState::WaitingFocus(_))
    }

    pub(super) fn launching_status(&self) -> Option<&LaunchingStatus> {
        match &self.launch_exec {
            LaunchExecState::Launching(status) => Some(status),
            LaunchExecState::WaitingFocus(wait) => Some(&wait.status),
            _ => None,
        }
    }

    pub(super) fn launch_failure(&self) -> Option<&LaunchFailure> {
        match &self.launch_exec {
            LaunchExecState::Failed(failure) => Some(failure),
            _ => None,
        }
    }

    pub(super) fn continue_result(&self) -> Option<&ContinueReport> {
        match &self.launch_exec {
            LaunchExecState::ContinueResult(report) => Some(report),
            _ => None,
        }
    }

    fn has_launch_result(&self) -> bool {
        matches!(
            self.launch_exec,
            LaunchExecState::Failed(_) | LaunchExecState::ContinueResult(_)
        )
    }

    pub(super) fn continue_focus_deadline(&self, now: Instant) -> Option<Duration> {
        let LaunchExecState::WaitingFocus(wait) = &self.launch_exec else {
            return None;
        };
        let elapsed = now.saturating_duration_since(wait.started_at);
        let remaining = CONTINUE_FOCUS_TIMEOUT.saturating_sub(elapsed);
        Some(CONTINUE_FOCUS_POLL_INTERVAL.min(remaining))
    }

    pub(super) fn poll_continue_focus(&mut self, now: Instant) -> ContinueFocusDecision {
        let LaunchExecState::WaitingFocus(wait) = &self.launch_exec else {
            return ContinueFocusDecision::Idle;
        };
        if let Some(pane) = self.published_target_pane(&wait.target) {
            return ContinueFocusDecision::Focus(pane.clone());
        }
        if now.saturating_duration_since(wait.started_at) >= CONTINUE_FOCUS_TIMEOUT {
            let LaunchExecState::WaitingFocus(wait) = std::mem::take(&mut self.launch_exec) else {
                return ContinueFocusDecision::Idle;
            };
            self.open_continue_outcome(wait.report, None);
            return ContinueFocusDecision::TimedOut;
        }
        ContinueFocusDecision::Waiting
    }

    pub(super) fn finish_continue_focus(&mut self, outcome: ChildOutcome) {
        match outcome {
            ChildOutcome::Success => {
                self.takeover = None;
                self.launch_exec = LaunchExecState::Idle;
                self.closed = true;
            }
            ChildOutcome::Failure(error) => {
                let notice = Notice {
                    tone: NoticeTone::Alarm,
                    text: error.lines().next().unwrap_or_default().to_owned(),
                };
                if let LaunchExecState::WaitingFocus(wait) = std::mem::take(&mut self.launch_exec) {
                    self.open_continue_outcome(wait.report, Some(notice));
                } else {
                    self.set_row_notice(notice);
                }
                self.closed = false;
            }
        }
    }

    fn open_continue_outcome(&mut self, report: ContinueReport, override_notice: Option<Notice>) {
        let failure = build_continue_failure(&report, None);
        self.takeover = Some(BodyTakeover::ContinueOutcome(Box::new(
            ContinueOutcomeState::new(report.clone()),
        )));
        self.launch_exec = match failure {
            Some(failure) => LaunchExecState::Failed(failure),
            None => LaunchExecState::ContinueResult(Box::new(report)),
        };
        self.notice = override_notice;
        self.notice_owner = None;
        self.clear_load_notices();
        self.closed = false;
    }

    #[cfg(test)]
    pub(super) fn current_launch_summary(&self) -> Option<LaunchingSummary> {
        if self.mode() != Mode::New {
            return None;
        }
        let entries = self.entries();
        self.resolve_new_draft(&entries)
            .map(|draft| draft.launch_summary)
    }

    fn current_launch_owner(&self) -> LaunchFailureOwner {
        let mode = self.mode();
        LaunchFailureOwner {
            mode,
            entry_id: self.selected_entry_id(),
            card_target: (mode == Mode::Commands)
                .then(|| self.card_target.clone())
                .flatten(),
        }
    }

    fn clear_notice(&mut self) {
        self.notice = None;
        self.notice_owner = None;
    }

    fn set_plain_notice(&mut self, notice: Notice) {
        self.notice = Some(notice);
        self.notice_owner = None;
    }

    fn set_row_notice(&mut self, notice: Notice) {
        let owner = self.current_launch_owner();
        self.set_row_notice_for(notice, owner);
    }

    fn set_row_notice_for(&mut self, notice: Notice, owner: LaunchFailureOwner) {
        self.notice = Some(notice);
        self.notice_owner = Some(owner);
    }

    fn clear_stale_row_notice(&mut self, entries: &[Entry]) {
        let stale = self.notice_owner.as_ref().is_some_and(|owner| {
            !owner.matches(
                self.mode(),
                entries.get(self.selected).map(|entry| entry.id.as_str()),
                self.card_target.as_deref(),
            )
        });
        if stale {
            self.clear_notice();
        }
    }

    fn clear_stale_launch_failure(&mut self, entries: &[Entry]) {
        if self.continue_outcome().is_some() {
            return;
        }
        let stale = matches!(
            &self.launch_exec,
            LaunchExecState::Failed(LaunchFailure {
                owner: Some(owner),
                ..
            }) if !owner.matches(
                self.mode(),
                entries.get(self.selected).map(|entry| entry.id.as_str()),
                self.card_target.as_deref(),
            )
        );
        if stale {
            self.launch_exec = LaunchExecState::Idle;
        }
    }

    pub(super) fn begin_launch(&mut self, summary: LaunchingSummary) {
        self.field = None;
        self.takeover = None;
        self.revalidation = None;
        self.new_warning_ack = None;
        let owner = Some(self.current_launch_owner());
        self.launch_exec = LaunchExecState::Launching(LaunchingStatus {
            summary,
            elapsed: Duration::ZERO,
            frame: 0,
            owner,
        });
        self.clear_notice();
        self.clear_load_notices();
        self.closed = false;
    }

    fn clear_load_notices(&mut self) {
        self.history_load_notice = None;
        self.prompt_history_notice = None;
        self.draft_offer_hidden = true;
    }

    fn clear_transient_notice(&mut self, in_new: bool) {
        self.new_warning_ack = None;
        if self.mode() == Mode::Commands {
            self.command_history.mark_unreadable_noticed();
        }
        self.notice_owner = None;
        if self.notice.take().is_none() {
            if in_new && self.history_load_notice.take().is_some() {
                return;
            }
            if self.prompt_history_notice.take().is_some() {
                return;
            }
            if in_new {
                self.draft_offer_hidden = true;
            }
        }
    }

    pub(super) fn set_prompt_history_notice(&mut self, notice: Notice) {
        self.prompt_history_notice = Some(notice);
    }

    pub(super) fn set_kept_draft_offer(&mut self, draft: PaletteDraft) {
        self.kept_draft_offer = Some(draft);
        self.draft_offer_hidden = false;
    }

    pub(super) fn is_running_new_draft_launch(&self) -> bool {
        self.launch_ask().is_none()
            && matches!(
                &self.launch_exec,
                LaunchExecState::Launching(status) if is_new_draft_launch(status)
            )
    }

    pub(super) fn desired_draft(&self) -> Option<PaletteDraft> {
        self.live_new_draft()
            .or_else(|| self.kept_draft_offer.clone())
    }

    fn live_new_draft(&self) -> Option<PaletteDraft> {
        if self.is_running_new_draft_launch() {
            return None;
        }
        if self.mode() == Mode::New {
            self.live_new_draft_from_current()
        } else {
            self.tab_memory
                .get(Mode::New)
                .and_then(|snap| snap.live_draft.clone())
        }
    }

    fn live_new_draft_from_current(&self) -> Option<PaletteDraft> {
        let uncommitted: Option<(FormField, &str)> = match &self.takeover {
            Some(BodyTakeover::PromptEditor(editor)) if editor.touched => {
                Some((FormField::Prompt, editor.area.text()))
            }
            Some(BodyTakeover::PromptHistory(hist)) if hist.editor.touched => {
                Some((FormField::Prompt, hist.editor.area.text()))
            }
            _ => self
                .field
                .as_ref()
                .filter(|active| active.kind.is_text() && active.touched)
                .map(|active| (active.kind, active.text.as_str())),
        };
        if uncommitted.is_none() && !is_new_draft_query(&self.query, &self.new_baseline) {
            return None;
        }
        let entries = self.entries();
        let (query, cursor) = if let Some((kind, text)) = uncommitted
            && let Some(selected) = self.selected_new_row(&entries)
        {
            let raw = self.query.strip_prefix('+').unwrap_or("");
            let updated_raw = apply_text_field_to_query(raw, kind, text, &selected);
            rewrite_raw_query(&self.query, self.cursor, updated_raw)
        } else {
            (
                self.query.clone(),
                clamp_char_boundary(&self.query, self.cursor),
            )
        };
        if !is_new_draft_query(&query, &self.new_baseline) {
            return None;
        }
        let selected_id = entries.get(self.selected).map(|entry| entry.id.clone());
        let target_name = query
            .strip_prefix('+')
            .filter(|raw| !split_new_query(raw).0.is_empty())
            .and_then(|_| self.selected_new_row(&entries))
            .map(|row| row.name().to_owned());
        Some(PaletteDraft {
            query,
            cursor,
            selected_id,
            scroll: self.scroll,
            seeded_room_checkout: self.seeded_room_checkout,
            target_name,
            updated_at: 0,
        })
    }

    fn reset_new_draft_baseline(&mut self, baseline: impl Into<String>) {
        if let Some(mut draft) = self
            .tab_memory
            .take(Mode::New)
            .and_then(|snap| snap.live_draft)
        {
            draft.updated_at = unix_ms(self.now);
            self.kept_draft_offer = Some(draft);
        }
        self.new_baseline = baseline.into();
        self.draft_offer_hidden = false;
    }

    fn is_new_query_at_baseline_or_empty(&self) -> bool {
        self.query == "+" || self.query == self.new_baseline
    }

    fn restore_kept_draft(&mut self) -> bool {
        if self.mode() != Mode::New
            || !self.is_new_query_at_baseline_or_empty()
            || self.launch.ready().is_none()
        {
            return false;
        }
        let Some(draft) = self.kept_draft_offer.take() else {
            return false;
        };
        self.field = None;
        self.command_field = None;
        self.clear_command_field_pending();
        self.setting_picker = None;
        self.takeover = None;
        self.revalidation = None;
        self.new_warning_ack = None;
        self.repeat_args = None;
        self.prefer_team_on_new = false;
        if self.has_launch_result() {
            self.launch_exec = LaunchExecState::Idle;
        }
        self.query = draft.query;
        self.cursor = clamp_char_boundary(&self.query, draft.cursor);
        self.input_mode = InputMode::Typing;
        self.new_baseline = "+".to_owned();
        self.seeded_room_checkout = draft.seeded_room_checkout;
        self.initial_selection_pending = false;
        self.preview_trigger = PreviewTrigger::QueryIdle;
        self.clear_notice();
        self.draft_offer_hidden = true;
        let entries = self.entries();
        if let Some(id) = draft.selected_id.as_deref()
            && let Some(pos) = entries.iter().position(|entry| entry.id == id)
        {
            self.selected = pos;
            self.scroll = draft.scroll;
        } else {
            self.selected = 0;
            self.scroll = 0;
        }
        true
    }

    fn kept_draft_offer_texts(&self) -> Option<(String, Option<String>)> {
        if self.mode() != Mode::New
            || self.draft_offer_hidden
            || !matches!(self.launch_exec, LaunchExecState::Idle)
            || self.field.is_some()
            || self.takeover.is_some()
            || self.launch.ready().is_none()
            || !self.is_new_query_at_baseline_or_empty()
        {
            return None;
        }
        let draft = self.kept_draft_offer.as_ref()?;
        let age = draft.age_label(self.now);
        let nameless = format!("unsent draft kept {age} · ^r brings it back");
        match draft.target_name.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => Some((
                format!("unsent {name} draft kept {age} · ^r brings it back"),
                Some(nameless),
            )),
            None => Some((nameless, None)),
        }
    }

    fn kept_draft_offer_notice(&self) -> Option<Notice> {
        let (text, _) = self.kept_draft_offer_texts()?;
        Some(Notice {
            tone: NoticeTone::Muted,
            text,
        })
    }

    pub(super) fn kept_draft_offer_short_notice(&self, active: &Notice) -> Option<String> {
        let (full, short) = self.kept_draft_offer_texts()?;
        (active.tone == NoticeTone::Muted && active.text == full)
            .then_some(short)
            .flatten()
    }

    #[cfg(test)]
    pub(super) fn kept_draft_offer(&self) -> Option<&PaletteDraft> {
        self.kept_draft_offer.as_ref()
    }

    #[cfg(test)]
    pub(super) fn with_kept_draft_offer(mut self, draft: PaletteDraft) -> Self {
        self.set_kept_draft_offer(draft);
        self
    }

    #[cfg(test)]
    pub(super) fn seeded_room_checkout(&self) -> bool {
        self.seeded_room_checkout
    }

    pub(super) fn tick_launch(&mut self, elapsed: Duration, frame: usize) -> bool {
        let status = match &mut self.launch_exec {
            LaunchExecState::Launching(status) => status,
            LaunchExecState::WaitingFocus(wait) => &mut wait.status,
            _ => return false,
        };
        let spinner_len = crate::cli::spinner::SPINNER_FRAMES.len();
        let was_visible = status.is_visible();
        let prev_frame = status.frame % spinner_len;
        let next_frame = frame % spinner_len;
        let prev_elapsed =
            (status.elapsed >= Duration::from_secs(2)).then_some(status.elapsed.as_secs());
        let next_elapsed = (elapsed >= Duration::from_secs(2)).then_some(elapsed.as_secs());
        status.elapsed = elapsed;
        status.frame = frame;
        let is_visible = status.is_visible();
        if !was_visible && !is_visible {
            return false;
        }
        was_visible != is_visible || prev_frame != next_frame || prev_elapsed != next_elapsed
    }

    fn fail_launch(
        &mut self,
        exit_code: Option<i32>,
        detail: String,
        summary: String,
        owner: LaunchFailureOwner,
    ) {
        self.takeover = None;
        let notice_text = format!("launch failed: {summary}");
        let detail = if detail.is_empty() { summary } else { detail };
        self.launch_exec = LaunchExecState::Failed(LaunchFailure {
            exit_code,
            notice: notice_text,
            detail,
            owner: Some(owner),
        });
        let entries = self.entries();
        self.clear_stale_launch_failure(&entries);
        self.clear_notice();
        self.clear_load_notices();
        self.closed = false;
    }

    pub(super) fn finish_launch(&mut self, outcome: LaunchChildOutcome) {
        self.finish_launch_at(outcome, Instant::now());
    }

    pub(super) fn finish_launch_at(&mut self, outcome: LaunchChildOutcome, now: Instant) {
        let was_new_draft_launch = self.launching_status().is_some_and(is_new_draft_launch);
        let launch_owner = self
            .launching_status()
            .and_then(|status| status.owner.clone())
            .unwrap_or_else(|| self.current_launch_owner());
        match outcome {
            LaunchChildOutcome::Success => {
                if was_new_draft_launch && self.mode() == Mode::New {
                    self.new_baseline = self.query.clone();
                }
                self.takeover = None;
                self.launch_exec = LaunchExecState::Idle;
                self.draft_offer_hidden = true;
                self.closed = true;
            }
            LaunchChildOutcome::Declined => {
                self.takeover = None;
                self.launch_exec = LaunchExecState::Idle;
                self.set_row_notice_for(
                    Notice {
                        tone: NoticeTone::Muted,
                        text: LaunchAskState::ABORTED_NOTICE.to_owned(),
                    },
                    launch_owner,
                );
                let entries = self.entries();
                self.clear_stale_row_notice(&entries);
                self.clear_load_notices();
                self.closed = false;
            }
            LaunchChildOutcome::Refused { refusal } => {
                let in_agents_mode = self.mode() != Mode::New;
                self.launch_exec = LaunchExecState::Idle;
                self.takeover = Some(BodyTakeover::LaunchRefused(Box::new(
                    LaunchRefusedState::from_refusal(refusal, in_agents_mode, None, None),
                )));
                self.clear_notice();
                self.clear_load_notices();
                self.closed = false;
            }
            LaunchChildOutcome::ContinueRefused {
                refusal,
                report,
                resume_plan,
            } => {
                self.launch_exec = LaunchExecState::Idle;
                self.takeover = Some(BodyTakeover::LaunchRefused(Box::new(
                    LaunchRefusedState::from_refusal(
                        refusal,
                        true,
                        Some(*report),
                        Some(*resume_plan),
                    ),
                )));
                self.clear_notice();
                self.clear_load_notices();
                self.closed = false;
            }
            LaunchChildOutcome::Failed { exit_code, stderr } => {
                let summary = extract_failure_notice(exit_code, &stderr);
                let detail = reorder_failure_stderr(&stderr);
                self.fail_launch(exit_code, detail, summary, launch_owner);
            }
            LaunchChildOutcome::SplitFailed {
                exit_code,
                stderr,
                host_failure,
            } => {
                let summary = extract_failure_notice(exit_code, &stderr);
                let detail = reorder_failure_stderr(&stderr);
                let (cause, detail) = match host_failure {
                    Some(failure) if detail.is_empty() => (Some(failure.cause), failure.error),
                    Some(failure) => (Some(failure.cause), format!("{}\n{detail}", failure.error)),
                    None => (first_error_cause(&stderr), detail),
                };
                let summary = match cause {
                    Some(cause) => format!("{summary}: {cause}"),
                    None => summary,
                };
                self.fail_launch(exit_code, detail, summary, launch_owner);
            }
            LaunchChildOutcome::SpawnError(err) => {
                self.takeover = None;
                let trimmed = err.trim();
                let msg = if trimmed.is_empty() {
                    "could not start launch child"
                } else {
                    trimmed
                };
                let notice_text = format!("launch failed: {msg}");
                self.launch_exec = LaunchExecState::Failed(LaunchFailure {
                    exit_code: None,
                    notice: notice_text,
                    detail: msg.to_owned(),
                    owner: Some(launch_owner),
                });
                let entries = self.entries();
                self.clear_stale_launch_failure(&entries);
                self.clear_notice();
                self.clear_load_notices();
                self.closed = false;
            }
            LaunchChildOutcome::ContinueClean(report) => {
                let status = self.launching_status().cloned().unwrap_or_else(|| {
                    let summary = match &report.kind {
                        ContinueRunKind::Reopen { handle, .. } => {
                            LaunchingSummary::for_reopen(handle.clone())
                        }
                        ContinueRunKind::Continue => {
                            LaunchingSummary::for_continue(report.team.clone(), report.lane.clone())
                        }
                    };
                    LaunchingStatus {
                        summary,
                        elapsed: Duration::ZERO,
                        frame: 0,
                        owner: None,
                    }
                });
                self.takeover = None;
                self.clear_notice();
                self.clear_load_notices();
                if let Some(first) = report.first_reopened_seat() {
                    let target = first.focus_target.clone();
                    self.launch_exec = LaunchExecState::WaitingFocus(Box::new(ContinueFocusWait {
                        status,
                        report: *report,
                        target,
                        started_at: now,
                    }));
                    self.closed = false;
                } else {
                    self.launch_exec = LaunchExecState::Idle;
                    self.closed = true;
                }
            }
            LaunchChildOutcome::ContinueOutcome(report) => {
                let report = *report;
                if matches!(report.stop, ContinueStopKind::Declined { .. })
                    && !report.has_started_or_resumed()
                {
                    self.takeover = None;
                    self.launch_exec = LaunchExecState::Idle;
                    self.notice = continue_report_notice(&report);
                    self.notice_owner = None;
                    self.clear_load_notices();
                    self.closed = false;
                    return;
                }
                if report.is_reopen() && matches!(report.stop, ContinueStopKind::Failed { .. }) {
                    self.takeover = None;
                    self.launch_exec = match build_continue_failure(&report, Some(launch_owner)) {
                        Some(failure) => LaunchExecState::Failed(failure),
                        None => LaunchExecState::Idle,
                    };
                    let entries = self.entries();
                    self.clear_stale_launch_failure(&entries);
                    self.clear_notice();
                    self.clear_load_notices();
                    self.closed = false;
                    return;
                }
                self.open_continue_outcome(report, None);
            }
        }
    }

    pub(super) fn set_repeat_none_notice(&mut self) {
        self.set_plain_notice(Notice {
            tone: NoticeTone::Warn,
            text: REPEAT_NONE_NOTICE.to_owned(),
        });
    }

    #[cfg(test)]
    pub(super) fn with_launch_state(mut self, launch: LaunchDataState) -> Self {
        self.set_launch_state(launch);
        self
    }

    #[cfg(test)]
    pub(super) fn with_launch(self, launch: LaunchSetup) -> Self {
        self.with_launch_state(LaunchDataState::Ready(Box::new(launch)))
    }

    #[cfg(test)]
    pub(super) fn with_draft_parser(mut self, parser: DraftParser) -> Self {
        self.draft_parser = Some(parser);
        self
    }

    pub(super) fn seed_new_worktree(&mut self) {
        self.query = "+ -w --from-trunk".to_owned();
        self.cursor = 1;
        self.input_scroll = 0;
        self.input_mode = InputMode::Typing;
        self.reset_new_draft_baseline(self.query.clone());
    }

    #[cfg(test)]
    pub(super) fn preview_requests_needed(&self) -> Vec<PreviewRequest> {
        if self.mode() != Mode::New {
            return Vec::new();
        }
        let entries = self.entries();
        self.resolve_new_draft(&entries)
            .map(|draft| draft.preview_needed)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn preview_request_needed(&self) -> Option<PreviewRequest> {
        self.preview_requests_needed().into_iter().next()
    }

    pub(super) fn current_preview(&self) -> Option<&PreviewResult> {
        self.preview.result.as_ref()
    }

    pub(super) fn preview_trigger(&self) -> PreviewTrigger {
        self.preview_trigger
    }

    pub(super) fn set_last_drawn_preview(&mut self, target: Option<(PreviewKey, usize)>) {
        self.last_drawn_preview = target;
    }

    pub(super) fn last_drawn_preview(&self) -> Option<&(PreviewKey, usize)> {
        self.last_drawn_preview.as_ref()
    }

    fn current_preview_target(&self) -> Option<(PreviewKey, usize)> {
        if self.mode() != Mode::New {
            return None;
        }
        let entries = self.entries();
        self.resolve_new_draft(&entries).and_then(|draft| {
            draft
                .preview_key
                .map(|key| (key, draft.expected_preview_seats))
        })
    }

    pub(super) fn sync_preview(&mut self, target: Option<(PreviewKey, usize)>, now: Instant) {
        match target {
            Some((key, seats)) => self.preview.sync_key(Some(key), seats, now),
            None => self.preview.sync_key(None, 0, now),
        }
    }

    #[cfg(test)]
    pub(super) fn sync_preview_key(&mut self, key: Option<PreviewKey>, now: Instant) {
        let seats = key
            .as_ref()
            .and_then(|k| {
                self.current_preview_target()
                    .filter(|(ck, _)| ck == k)
                    .map(|(_, s)| s)
            })
            .unwrap_or(0);
        self.preview.sync_key(key, seats, now);
    }

    pub(super) fn tick_preview_resolving(&mut self, now: Instant) -> bool {
        self.preview.tick_resolving(now)
    }

    pub(super) fn preview_resolving_deadline(&self, now: Instant) -> Option<Duration> {
        self.preview.resolving_deadline(now)
    }

    pub(super) fn pending_pin_requests(&self) -> impl Iterator<Item = &PreviewRequest> {
        self.pending_pin_efforts.values()
    }

    pub(super) fn apply_preview_result(&mut self, result: PreviewResult) -> bool {
        let current = self.current_preview_target();
        let matched_pins: Vec<rimz::config::CombinationKey> = self
            .pending_pin_efforts
            .iter()
            .filter_map(|(pin_key, pending_req)| {
                (pending_req.key == result.key && pending_req.seat == result.seat)
                    .then_some(pin_key.clone())
            })
            .collect();
        let resolved_effort = match &result.outcome {
            PreviewOutcome::Resolved(preview) => Some(preview.effort.clone().unwrap_or_default()),
            PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => None,
        };
        let mut changed = self
            .preview
            .apply_result(result, current.as_ref().map(|(k, s)| (k, *s)));
        for pin_key in matched_pins {
            self.pending_pin_efforts.remove(&pin_key);
            if let Some(value) = &resolved_effort
                && let Some(setup) = self.launch.ready_mut()
                && setup.history.pins.iter().any(|row| row.key == pin_key)
                && setup.resolved_efforts.insert(pin_key, value.clone()) != Some(value.clone())
            {
                changed = true;
            }
        }
        changed
    }

    #[cfg(test)]
    pub(super) fn worktree_names_to_classify(&self) -> Vec<String> {
        self.worktree_names_to_classify_at(Instant::now())
    }

    pub(super) fn worktree_names_to_classify_at(&self, now: Instant) -> Vec<String> {
        if self.mode() != Mode::New {
            return Vec::new();
        }
        let Some(setup) = self.launch.ready() else {
            return Vec::new();
        };
        if setup.trees.is_none() {
            return Vec::new();
        }
        let mut names = Vec::new();
        let mut consider = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            let Ok(req) = rimz::worktree::parse_requested_name(trimmed) else {
                return;
            };
            let fresh = self.worktree_classes.get(&req.name).is_some_and(|entry| {
                now.saturating_duration_since(entry.cached_at) < WORKTREE_CLASS_MAX_AGE
            });
            if setup.tree_for(&req.name).is_none() && !fresh && !names.contains(&req.name) {
                names.push(req.name);
            }
        };
        let entries = self.entries();
        if let Some(draft) = self.resolve_committed_new_draft(&entries)
            && let Some(OwnedPlace::Worktree { name, .. }) = &draft.summary.place
        {
            consider(name);
        }
        if let Some(active) = self.field.as_ref()
            && active.kind == FormField::Where
        {
            consider(&active.text);
        }
        names
    }

    #[cfg(test)]
    pub(super) fn apply_worktree_class(
        &mut self,
        name: String,
        class: Option<WorktreeClass>,
    ) -> bool {
        self.apply_worktree_class_at(name, class, Instant::now())
    }

    pub(super) fn apply_worktree_class_at(
        &mut self,
        name: String,
        class: Option<WorktreeClass>,
        now: Instant,
    ) -> bool {
        let key = canonical_worktree_key(&name);
        let prev = self
            .worktree_classes
            .get(&key)
            .and_then(|entry| entry.class);
        self.worktree_classes.retain(|_, entry| {
            now.saturating_duration_since(entry.cached_at) < WORKTREE_CLASS_MAX_AGE
        });
        self.worktree_classes.insert(
            key,
            CachedWorktreeClass {
                class,
                cached_at: now,
            },
        );
        prev != class
    }

    pub(super) fn set_launch_state(&mut self, launch: LaunchDataState) {
        let was_ready = matches!(self.launch, LaunchDataState::Ready(_));
        let keep_selection =
            was_ready && !self.initial_selection_pending && self.mode() == Mode::New;
        let prev_selected_id = keep_selection
            .then(|| {
                self.entries()
                    .get(self.selected)
                    .map(|entry| entry.id.clone())
            })
            .flatten();
        let load_notice = launch
            .ready()
            .and_then(|setup| setup.history.load_notice.clone());
        let prompt_history_notice = launch
            .ready()
            .and_then(|setup| setup.prompt_history_notice.clone());
        self.launch = launch;
        self.history_load_notice = load_notice;
        if let Some(notice) = prompt_history_notice {
            self.prompt_history_notice = Some(notice);
        }
        self.preview_trigger = PreviewTrigger::ListSelection;
        if self.mode() == Mode::New {
            let entries = self.entries();
            self.selected = if matches!(self.launch, LaunchDataState::Ready(_))
                && let Some(replayed_args) = self.repeat_args.as_deref()
            {
                self.select_repeat_row(replayed_args)
            } else if let Some(prev_id) = prev_selected_id
                && let Some(pos) = entries.iter().position(|entry| entry.id == prev_id)
            {
                pos
            } else {
                0
            };
            self.select_first_team_if_preferred();
            self.scroll = if was_ready {
                self.scroll.min(entries.len().saturating_sub(1))
            } else {
                0
            };
            if !matches!(self.launch, LaunchDataState::Ready(_)) {
                self.field = None;
                if self.prompt_editor().is_some() || self.prompt_history().is_some() {
                    self.takeover = None;
                }
            }
            self.clear_stale_launch_failure(&entries);
            self.clear_stale_row_notice(&entries);
        }
        if self.is_direct_esc_close() {
            self.input_mode = InputMode::Typing;
        }
    }

    fn omit_opener_place(&self) -> bool {
        self.repeat_args.is_some() || self.seeded_room_checkout
    }

    fn resolve_draft_for_row(
        &self,
        setup: &LaunchSetup,
        selected: &SelectedNewRow<'_>,
        opener_place: &PlaceOption,
        (filter, rest): (&str, &str),
        active_field: Option<FormField>,
        omit_opener_place: bool,
    ) -> NewDraftView {
        let live_team_lanes = match selected {
            SelectedNewRow::Team(team) => collect_live_team_lanes(&self.cards, team),
            SelectedNewRow::Recent { .. } | SelectedNewRow::Profile(_) => Vec::new(),
        };
        let opener_split = self.opener_split_label();
        resolve_new_draft(&ResolveInput {
            setup,
            selected,
            opener_place,
            omit_opener_place,
            opener_split: opener_split.as_deref(),
            filter,
            rest,
            live_team_lanes: &live_team_lanes,
            preview: &self.preview,
            worktree_classes: &self.worktree_classes,
            parser: self.draft_parser.as_ref(),
            active_field,
        })
    }

    fn select_repeat_row(&self, replayed_args: &[String]) -> usize {
        let Some(setup) = self.launch.ready() else {
            return 0;
        };
        let Some(opener_place) = self.opener_place_option() else {
            return 0;
        };
        let entries = self.entries();
        let raw = self.query.strip_prefix('+').unwrap_or("");
        let (filter, rest) = split_new_query(raw);
        for (idx, entry) in entries.iter().enumerate() {
            let Some(selected) = self.new_row_for_entry(setup, entry) else {
                continue;
            };
            let draft = self.resolve_draft_for_row(
                setup,
                &selected,
                &opener_place,
                (filter, rest),
                None,
                self.omit_opener_place(),
            );
            if draft.action.as_ref().map(|a| a.args.as_slice()) == Some(replayed_args) {
                return idx;
            }
        }
        if replayed_args.first().map(String::as_str) == Some("teams") {
            let target_team = replayed_args
                .get(2)
                .map(|raw| raw.split('#').next().unwrap_or(raw.as_str()));
            return entries
                .iter()
                .position(|entry| {
                    matches!(
                        entry.new_row,
                        Some(NewRowRef::Team(idx))
                            if setup.teams.get(idx).map(|t| t.name.as_str()) == target_team
                    )
                })
                .unwrap_or(0);
        }
        let target_profile = replayed_args.get(2).map(String::as_str);
        entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.new_row,
                    Some(NewRowRef::Profile(idx))
                        if setup.profiles.get(idx).map(|p| p.name.as_str()) == target_profile
                )
            })
            .unwrap_or(0)
    }

    /// Transitions `Loading { slow: false }` to `Loading { slow: true }` after the 150 ms
    /// threshold; returns whether the state changed.
    pub(super) fn mark_launch_loading_slow(&mut self) -> bool {
        if let LaunchDataState::Loading { slow } = &mut self.launch
            && !*slow
        {
            *slow = true;
            return true;
        }
        false
    }

    pub(super) fn launch_state(&self) -> &LaunchDataState {
        &self.launch
    }

    pub(super) fn set_read_error(&mut self, error: String) -> bool {
        self.apply_room_update(RoomRoster::default(), RoomState::ReadError(error))
    }

    pub(super) fn session(&self) -> &str {
        &self.session
    }

    pub(super) fn launch_setup(&self) -> Option<&LaunchSetup> {
        self.launch.ready()
    }

    pub(super) fn card_by_id(&self, id: &str) -> Option<&Candidate> {
        self.cards.iter().find(|card| card.id == id)
    }

    pub(super) fn group_by_key(&self, key: &str) -> Option<&RoomGroup> {
        self.groups.iter().find(|group| group.key == key)
    }

    pub(super) fn groups(&self) -> &[RoomGroup] {
        &self.groups
    }

    pub(super) fn lifted_count_for_group(&self, key: &str) -> usize {
        self.cards
            .iter()
            .filter(|card| card.group_key == key && card.inbox_key.tier() != InboxTier::Rest)
            .count()
    }

    pub(super) fn now(&self) -> Timestamp {
        self.now
    }

    pub(super) fn tick_ages(&mut self, now: Timestamp) -> bool {
        let old_now = self.now;
        let keys_changed = self.tick_room_keys(now);
        if self.mode() == Mode::New {
            let draft_changed = self.kept_draft_offer_notice().is_some()
                && self
                    .kept_draft_offer
                    .as_ref()
                    .is_some_and(|draft| draft.age_label(old_now) != draft.age_label(now));
            return keys_changed || draft_changed;
        }
        if self.mode() == Mode::Commands {
            return keys_changed
                || self.command_target().is_some_and(|target| match target {
                    ActionTarget::Closed { row, .. } => {
                        format_closed_age(row.agent.closed, old_now)
                            != format_closed_age(row.agent.closed, now)
                    }
                    ActionTarget::LiveCard { .. } | ActionTarget::RowlessGroup(_) => false,
                });
        }
        if self.mode() != Mode::Cards {
            return keys_changed;
        }
        let cards_changed = self.cards.iter().any(|card| {
            format_row_age(card.age_clock, old_now) != format_row_age(card.age_clock, now)
                || card.last_activity.is_some_and(|ts| {
                    format_details_ago(ts, old_now) != format_details_ago(ts, now)
                })
                || card.registered_at.is_some_and(|ts| {
                    format_details_ago(ts, old_now) != format_details_ago(ts, now)
                })
        });
        let closed_changed = match &self.closed_state {
            ClosedState::Ready(rows) => rows.iter().any(|row| {
                format_closed_age(row.agent.closed, old_now)
                    != format_closed_age(row.agent.closed, now)
                    || format_closed_details_ago(row.agent.closed, old_now)
                        != format_closed_details_ago(row.agent.closed, now)
            }),
            ClosedState::NotLoaded | ClosedState::Loading | ClosedState::Failed(_) => false,
        };
        cards_changed || closed_changed
    }

    fn closed_row_raw(&self, session: &str) -> Option<&ClosedRow> {
        match &self.closed_state {
            ClosedState::Ready(rows) => rows
                .iter()
                .find(|row| row.agent.session.as_str() == session),
            ClosedState::NotLoaded | ClosedState::Loading | ClosedState::Failed(_) => None,
        }
    }

    fn live_card_for_closed_row(&self, row: &ClosedRow) -> Option<&Candidate> {
        self.cards.iter().find(|card| {
            card.pane.is_some()
                && (card.id == row.agent.session.as_str()
                    || matches!(
                        &row.agent.reopen,
                        Reopen::TeamSeat { team, role, worktree }
                            if card_matches_seat(card, team, role, worktree)
                    ))
        })
    }

    pub(super) fn visible_closed_rows(&self) -> Vec<&ClosedRow> {
        if !matches!(self.room_state, RoomState::Published) {
            return Vec::new();
        }
        let ClosedState::Ready(rows) = &self.closed_state else {
            return Vec::new();
        };
        if rows.is_empty() {
            return Vec::new();
        }
        let live_ids: HashSet<&str> = self
            .cards
            .iter()
            .filter(|card| card.pane.is_some())
            .map(|card| card.id.as_str())
            .collect();
        let live_team_cards: Vec<&Candidate> = self
            .cards
            .iter()
            .filter(|card| card.pane.is_some() && (card.cohort.is_some() || card.team.is_some()))
            .collect();
        rows.iter()
            .filter(|row| {
                if live_ids.contains(row.agent.session.as_str()) {
                    return false;
                }
                match &row.agent.reopen {
                    Reopen::TeamSeat {
                        team,
                        role,
                        worktree,
                    } => !live_team_cards
                        .iter()
                        .any(|card| card_matches_seat(card, team, role, worktree)),
                    Reopen::Session { .. } => true,
                }
            })
            .collect()
    }

    pub(super) fn closed_by_session(&self, session: &str) -> Option<&ClosedRow> {
        if !matches!(self.room_state, RoomState::Published) {
            return None;
        }
        self.closed_row_raw(session)
            .filter(|row| self.live_card_for_closed_row(row).is_none())
    }

    pub(super) fn closed_entry_row(&self, entry: &Entry) -> Option<&ClosedRow> {
        entry
            .closed_session
            .as_deref()
            .and_then(|session| self.closed_by_session(session))
    }

    pub(super) fn matched_group_for_closed(&self, row: &ClosedRow) -> Option<&RoomGroup> {
        if let Some(wt) = row.agent.worktree.as_deref()
            && let Some(group) = self
                .groups
                .iter()
                .find(|group| group.label == wt || group.key == wt)
        {
            return Some(group);
        }
        if let Some(raw_path) = row.agent.worktree_path.as_deref() {
            let target = rimz::utils::path::normalize_path_lexical(Path::new(raw_path));
            return self.groups.iter().find(|group| {
                group
                    .place
                    .path()
                    .is_some_and(|path| rimz::utils::path::normalize_path_lexical(path) == target)
            });
        }
        None
    }

    pub(super) fn has_live_agents_rows(&self) -> bool {
        !self.cards.is_empty() || self.groups.iter().any(|group| group.stands_without_rows)
    }

    pub(super) fn has_closed_rows(&self) -> bool {
        if !matches!(self.room_state, RoomState::Published) {
            return false;
        }
        match &self.closed_state {
            ClosedState::Ready(rows) => rows
                .iter()
                .any(|row| self.live_card_for_closed_row(row).is_none()),
            ClosedState::NotLoaded | ClosedState::Loading | ClosedState::Failed(_) => false,
        }
    }

    pub(super) fn has_closed_section_visible(&self) -> bool {
        matches!(
            self.closed_state,
            ClosedState::Loading | ClosedState::Failed(_)
        ) || self.has_closed_rows()
    }

    pub(super) fn has_agents_rows(&self) -> bool {
        self.has_live_agents_rows() || self.has_closed_rows()
    }

    pub(super) fn closed_state(&self) -> &ClosedState {
        &self.closed_state
    }

    fn closed_place(&self, row: &ClosedRow) -> CardPlace {
        if matches!(row.agent.blocked, Some(ClosedBlock::WorktreeGone)) {
            return CardPlace::Unknown;
        }
        if let Some(group) = self.matched_group_for_closed(row)
            && group.place.is_known()
        {
            return group.place.clone();
        }
        if let Some(wt) = row.agent.worktree.as_deref().filter(|s| !s.is_empty()) {
            let path = row
                .agent
                .worktree_path
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(wt));
            return CardPlace::Worktree {
                name: wt.to_owned(),
                path,
            };
        }
        if let Some(raw_path) = row.agent.worktree_path.as_deref().filter(|s| !s.is_empty())
            && let Some(display) = &row.worktree_path_display
        {
            let path = Path::new(raw_path);
            if self.is_room_checkout_path(path) {
                return CardPlace::RoomCheckout {
                    name: root_checkout_name(path),
                    path: path.to_path_buf(),
                };
            }
            return CardPlace::OtherCheckout {
                path: path.to_path_buf(),
                display: display.clone(),
            };
        }
        CardPlace::Unknown
    }

    fn closed_cohort(&self, row: &ClosedRow, place: &CardPlace) -> Option<CardCohort> {
        if row.is_child() {
            return None;
        }
        let team = row.agent.team.as_deref().filter(|s| !s.is_empty())?;
        let lane = row
            .agent
            .worktree
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| match place {
                CardPlace::Worktree { name, .. } | CardPlace::RoomCheckout { name, .. } => {
                    Some(name.clone())
                }
                CardPlace::OtherCheckout { path, .. } => Some(root_checkout_name(path)),
                CardPlace::Unknown => None,
            });
        let mut matched_lane = None;
        let mut live_roles = Vec::new();
        let mut live_ordinals = Vec::new();
        let mut live_count = 0usize;
        let mut matched_cards = 0usize;
        for card in &self.cards {
            let Some(cohort) = card.cohort.as_ref() else {
                continue;
            };
            if cohort.team != team {
                continue;
            }
            let same_lane = lane.is_some() && cohort.lane == lane;
            let same_place = place.is_known() && card.place == *place;
            if !same_lane && !same_place {
                continue;
            }
            matched_cards += 1;
            if matched_lane.is_none() {
                matched_lane = cohort.lane.clone();
            }
            for role in &cohort.live_roles {
                if !live_roles.iter().any(|existing| existing == role) {
                    live_roles.push(role.clone());
                }
            }
            for &ord in &cohort.live_ordinals {
                if !live_ordinals.contains(&ord) {
                    live_ordinals.push(ord);
                }
            }
            live_count = live_count.max(cohort.live_count);
        }
        Some(CardCohort {
            team: team.to_owned(),
            lane: matched_lane.or(lane),
            live_roles,
            live_ordinals,
            live_count: live_count.max(matched_cards),
        })
    }

    fn is_room_checkout_path(&self, path: &Path) -> bool {
        self.launch
            .ready()
            .is_some_and(|setup| same_path(path, &setup.root))
            || self.groups.iter().any(|group| {
                group.root_lane && group.place.path().is_some_and(|p| same_path(path, p))
            })
            || self.cards.iter().any(|card| {
                matches!(&card.place, CardPlace::RoomCheckout { path: p, .. } if same_path(path, p))
            })
    }

    fn resolve_closed_lane(&self, row: &ClosedRow, parsed_lane: Option<String>) -> Option<String> {
        if let Some(lane) = parsed_lane.filter(|lane| !lane.is_empty()) {
            return Some(lane);
        }
        let raw_path = row
            .agent
            .worktree_path
            .as_deref()
            .filter(|s| !s.is_empty())?;
        self.is_room_checkout_path(Path::new(raw_path))
            .then(|| rimz::ids::LaneName::trunk().as_str().to_owned())
    }

    pub(super) fn qualifier_index_with_closed<'a>(
        &'a self,
        visible_closed: &[&'a ClosedRow],
    ) -> QualifierIndex<'a> {
        QualifierIndex::build(self, visible_closed)
    }

    pub(super) fn qualifier_index(&self) -> QualifierIndex<'_> {
        let visible_closed = self.visible_closed_rows();
        self.qualifier_index_with_closed(&visible_closed)
    }

    pub(super) fn card_display_label(&self, card: &Candidate) -> String {
        self.qualifier_index().card_display_label(card)
    }

    pub(super) fn closed_display_label(&self, row: &ClosedRow) -> String {
        self.qualifier_index().closed_display_label(row)
    }

    fn live_action_target(&self, card: Candidate) -> ActionTarget {
        let label = self.card_display_label(&card);
        ActionTarget::LiveCard {
            card: Box::new(card),
            label,
        }
    }

    fn closed_action_target(&self, row: ClosedRow) -> ActionTarget {
        let label = self.closed_display_label(&row);
        let place = self.closed_place(&row);
        let cohort = self.closed_cohort(&row, &place);
        ActionTarget::Closed {
            row: Box::new(row),
            label,
            place,
            cohort,
        }
    }

    pub(super) fn set_closed_state(&mut self, closed_state: ClosedState) -> bool {
        if self.closed_state == closed_state {
            return false;
        }
        let holds_a_choice =
            self.mode() != Mode::Cards || self.selected > 0 || self.has_agents_rows();
        let selected = self
            .entries()
            .get(self.selected)
            .filter(|_| holds_a_choice)
            .map(|entry| entry.id.clone());
        self.closed_state = closed_state;
        self.card_target = self.card_target.take().and_then(|id| {
            if let Some(session) = id.strip_prefix("closed:") {
                if self.cards.iter().any(|card| card.id == session) {
                    Some(session.to_owned())
                } else if self.closed_by_session(session).is_some()
                    || !matches!(self.closed_state, ClosedState::Ready(_))
                {
                    Some(id)
                } else {
                    None
                }
            } else {
                Some(id)
            }
        });
        let entries = self.entries();
        if self.initial_selection_pending
            && self.mode() == Mode::Cards
            && self.query.is_empty()
            && self.has_agents_rows()
        {
            self.selected = self.initial_card_selection(&entries);
            self.initial_selection_pending = false;
        } else if self.initial_selection_pending && self.is_commands_empty_query() {
            self.selected = initial_command_selection(&entries);
            if self.can_settle_initial_commands_selection() {
                self.initial_selection_pending = false;
            }
        } else {
            self.selected = entries
                .iter()
                .position(|entry| Some(&entry.id) == selected.as_ref())
                .unwrap_or_else(|| {
                    if self.is_commands_empty_query() {
                        initial_command_selection(&entries)
                    } else {
                        0
                    }
                });
        }
        let closed_refresh = match self.card_actions() {
            Some(actions) => match &actions.target {
                ActionTarget::Closed { row, .. } => {
                    let session = row.agent.session.as_str();
                    if let Some(updated) = self.closed_by_session(session).cloned() {
                        Some(Ok(self.closed_action_target(updated)))
                    } else if let Some(live) =
                        self.cards.iter().find(|card| card.id == session).cloned()
                    {
                        Some(Ok(self.live_action_target(live)))
                    } else if matches!(self.closed_state, ClosedState::Ready(_)) {
                        Some(Err((row.display_handle(), actions.return_input_mode)))
                    } else {
                        None
                    }
                }
                ActionTarget::LiveCard { card, label } => {
                    let live = self
                        .cards
                        .iter()
                        .find(|candidate| candidate.id == card.id)
                        .cloned()
                        .unwrap_or_else(|| (**card).clone());
                    let updated_label = self.card_display_label(&live);
                    (updated_label != *label).then_some(Ok(ActionTarget::LiveCard {
                        card: Box::new(live),
                        label: updated_label,
                    }))
                }
                ActionTarget::RowlessGroup(_) => None,
            },
            None => None,
        };
        match closed_refresh {
            Some(Ok(updated)) => {
                if let Some(actions) = self.card_actions_mut() {
                    actions.update_target(updated);
                }
            }
            Some(Err((label, return_input_mode))) => {
                self.takeover = None;
                self.input_mode = return_input_mode;
                self.set_plain_notice(Notice {
                    tone: NoticeTone::Warn,
                    text: format!("{label} left the room"),
                });
            }
            None => {}
        }
        if self.is_direct_esc_close() {
            self.input_mode = InputMode::Typing;
        }
        self.clear_stale_launch_failure(&entries);
        self.clear_stale_row_notice(&entries);
        true
    }

    pub(super) fn input_sigil(&self) -> Option<&'static str> {
        match self.mode() {
            Mode::Cards if self.query.starts_with('#') => Some("#"),
            Mode::Cards => None,
            Mode::Commands => Some(">"),
            Mode::New => Some("+"),
            Mode::Keys => Some("?"),
        }
    }

    pub(super) fn worktree_scope_query(&self) -> Option<&str> {
        (self.mode() == Mode::Cards)
            .then(|| self.query.strip_prefix('#').map(str::trim))
            .flatten()
    }

    pub(super) fn opener_place_option(&self) -> Option<PlaceOption> {
        let setup = self.launch.ready()?;
        let current = self.current_checkout();
        Some(opener_place(setup, current.as_deref()))
    }

    fn resolve_committed_new_draft(&self, entries: &[Entry]) -> Option<NewDraftView> {
        if self.mode() != Mode::New {
            return None;
        }
        let setup = self.launch.ready()?;
        let selected = self.selected_new_row(entries)?;
        let opener_place = self.opener_place_option()?;
        let raw = self.query.strip_prefix('+').unwrap_or("");
        let (filter, rest) = split_new_query(raw);
        Some(self.resolve_draft_for_row(
            setup,
            &selected,
            &opener_place,
            (filter, rest),
            None,
            self.omit_opener_place(),
        ))
    }

    fn with_picker_context<R>(
        &self,
        entries: &[Entry],
        summary: &DraftSummary,
        f: impl FnOnce(&PickerContext<'_>) -> R,
    ) -> Option<R> {
        let setup = self.launch.ready()?;
        let selected = self.selected_new_row(entries)?;
        let opener_place = self.opener_place_option()?;
        let opener_split = self.opener_split_label();
        let ctx = PickerContext {
            setup,
            selected_row: &selected,
            summary,
            opener_place: &opener_place,
            opener_split: opener_split.as_deref(),
            cards: &self.cards,
            worktree_classes: &self.worktree_classes,
        };
        Some(f(&ctx))
    }

    pub(super) fn resolve_new_draft_and_picker(
        &self,
        entries: &[Entry],
    ) -> (Option<NewDraftView>, Option<PickerView>) {
        if self.mode() != Mode::New {
            return (None, None);
        }
        let Some(setup) = self.launch.ready() else {
            return (None, None);
        };
        let Some(selected) = self.selected_new_row(entries) else {
            return (None, None);
        };
        let Some(opener_place) = self.opener_place_option() else {
            return (None, None);
        };
        let raw = self.query.strip_prefix('+').unwrap_or("");
        let (filter, rest) = split_new_query(raw);
        let base_omit = self.omit_opener_place();
        if let Some(editor) = self.prompt_editor() {
            let base = self.resolve_draft_for_row(
                setup,
                &selected,
                &opener_place,
                (filter, rest),
                Some(FormField::Prompt),
                base_omit,
            );
            if !editor.touched {
                return (Some(base), None);
            }
            let preview_raw =
                apply_text_field_to_query(raw, FormField::Prompt, editor.area.text(), &selected);
            let (preview_filter, preview_rest) = split_new_query(&preview_raw);
            let preview_omit = self.seeded_room_checkout;
            let preview = if preview_filter == filter
                && preview_rest.trim_end() == rest.trim_end()
                && preview_omit == base_omit
            {
                base
            } else {
                self.resolve_draft_for_row(
                    setup,
                    &selected,
                    &opener_place,
                    (preview_filter, preview_rest),
                    Some(FormField::Prompt),
                    preview_omit,
                )
            };
            return (Some(preview), None);
        }
        if self.prompt_history().is_some() {
            if let Some(entry) = self.selected_prompt_history_entry() {
                let preview_raw =
                    apply_text_field_to_query(raw, FormField::Prompt, &entry.text, &selected);
                let (preview_filter, preview_rest) = split_new_query(&preview_raw);
                let preview = self.resolve_draft_for_row(
                    setup,
                    &selected,
                    &opener_place,
                    (preview_filter, preview_rest),
                    Some(FormField::Prompt),
                    base_omit,
                );
                return (Some(preview), None);
            }
            let base = self.resolve_draft_for_row(
                setup,
                &selected,
                &opener_place,
                (filter, rest),
                Some(FormField::Prompt),
                base_omit,
            );
            return (Some(base), None);
        }
        let active = self.field.as_ref();
        let base = self.resolve_draft_for_row(
            setup,
            &selected,
            &opener_place,
            (filter, rest),
            active.map(|field| field.kind),
            base_omit,
        );
        let Some(active) = active else {
            return (Some(base), None);
        };
        let opener_split = self.opener_split_label();
        let ctx = PickerContext {
            setup,
            selected_row: &selected,
            summary: &base.summary,
            opener_place: &opener_place,
            opener_split: opener_split.as_deref(),
            cards: &self.cards,
            worktree_classes: &self.worktree_classes,
        };
        let picker = build_picker_view(&ctx, active);
        let preview_raw = if active.kind.is_text() {
            if active.touched {
                apply_text_field_to_query(raw, active.kind, &active.text, &selected)
            } else {
                raw.to_owned()
            }
        } else if let Some(choice) = picker.selected_choice() {
            apply_choice_to_query(raw, &ctx, choice).0
        } else {
            raw.to_owned()
        };
        let (preview_filter, preview_rest) = split_new_query(&preview_raw);
        let where_leaves_root = active.kind == FormField::Where
            && !matches!(
                picker.selected_choice(),
                Some(PickerChoice::WhereRoot) | None
            );
        let preview_omit = (self.seeded_room_checkout
            || (self.repeat_args.is_some() && !active.touched))
            && !where_leaves_root;
        let mut preview = if preview_filter == filter
            && preview_rest.trim_end() == rest.trim_end()
            && preview_omit == base_omit
        {
            base
        } else {
            self.resolve_draft_for_row(
                setup,
                &selected,
                &opener_place,
                (preview_filter, preview_rest),
                Some(active.kind),
                preview_omit,
            )
        };
        if !active.kind.is_text() && picker.selectable_count() == 0 {
            preview.footer.enabled = false;
        }
        (Some(preview), Some(picker))
    }

    pub(super) fn resolve_new_draft(&self, entries: &[Entry]) -> Option<NewDraftView> {
        self.resolve_new_draft_and_picker(entries).0
    }

    pub(super) fn selected_new_row(&self, entries: &[Entry]) -> Option<SelectedNewRow<'_>> {
        let setup = self.launch.ready()?;
        let entry = entries.get(self.selected)?;
        self.new_row_for_entry(setup, entry)
    }

    fn new_row_for_entry<'a>(
        &self,
        setup: &'a LaunchSetup,
        entry: &Entry,
    ) -> Option<SelectedNewRow<'a>> {
        match entry.new_row? {
            NewRowRef::Pin(idx) => {
                let row = setup.history.pins.get(idx)?;
                let profile = setup.profile(row.key.profile())?;
                let display = entry
                    .recent_display
                    .clone()
                    .unwrap_or_else(|| setup.recent_display(&row.key, profile));
                Some(SelectedNewRow::Recent {
                    row,
                    profile,
                    display,
                })
            }
            NewRowRef::Recent(idx) => {
                let row = setup.history.recents.get(idx)?;
                let profile = setup.profile(row.key.profile())?;
                let display = entry
                    .recent_display
                    .clone()
                    .unwrap_or_else(|| setup.recent_display(&row.key, profile));
                Some(SelectedNewRow::Recent {
                    row,
                    profile,
                    display,
                })
            }
            NewRowRef::Profile(idx) => setup.profiles.get(idx).map(SelectedNewRow::Profile),
            NewRowRef::Team(idx) => setup.teams.get(idx).map(SelectedNewRow::Team),
        }
    }

    pub(super) fn live_team_lanes(&self, team: &str) -> Vec<String> {
        let mut lanes: Vec<String> = Vec::new();
        for card in &self.cards {
            if card.pane.is_none() {
                continue;
            }
            let Some(cohort) = &card.cohort else {
                continue;
            };
            if cohort.team != team || cohort.live_count == 0 {
                continue;
            }
            if let Some(lane) = cohort.lane.as_deref()
                && !lanes.iter().any(|existing| existing == lane)
            {
                lanes.push(lane.to_owned());
            }
        }
        lanes.sort();
        lanes
    }

    pub(super) fn live_team_count(&self, team: &str) -> usize {
        let mut lanes: Vec<&str> = Vec::new();
        let mut has_external = false;
        for card in &self.cards {
            if card.pane.is_none() {
                continue;
            }
            let Some(cohort) = &card.cohort else {
                continue;
            };
            if cohort.team != team || cohort.live_count == 0 {
                continue;
            }
            match cohort.lane.as_deref() {
                Some(lane) => {
                    if !lanes.contains(&lane) {
                        lanes.push(lane);
                    }
                }
                None => has_external = true,
            }
        }
        lanes.len() + usize::from(has_external)
    }

    pub(super) fn draft_history_row(&self, draft: Option<&NewDraftView>) -> Option<&RecentRow> {
        let setup = self.launch.ready()?;
        let pin_key = draft.and_then(|d| d.pin_key.as_ref())?;
        let profile = setup.profile(pin_key.profile())?;
        let matches = |row: &&RecentRow| {
            row.key == *pin_key
                || canonicalize_pin_key(&row.key, profile, &setup.catalog) == *pin_key
        };
        setup
            .history
            .pins
            .iter()
            .find(matches)
            .or_else(|| setup.history.recents.iter().find(matches))
    }

    pub(super) fn is_selected_pinned_with_draft(&self, draft: Option<&NewDraftView>) -> bool {
        self.draft_history_row(draft).is_some_and(|row| row.pinned)
    }

    #[cfg(test)]
    pub(super) fn is_selected_pinned(&self, entries: &[Entry]) -> bool {
        let draft = self.resolve_new_draft(entries);
        self.is_selected_pinned_with_draft(draft.as_ref())
    }

    pub(super) fn is_direct_esc_close(&self) -> bool {
        match self.mode() {
            Mode::Cards => {
                !matches!(self.room_state, RoomState::Published) || !self.has_agents_rows()
            }
            Mode::Commands | Mode::Keys => false,
            Mode::New => !matches!(self.launch, LaunchDataState::Ready(_)),
        }
    }

    #[cfg(test)]
    pub(super) fn handle_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> KeyOutcome {
        self.handle_key_at(code, modifiers, page_size, None)
    }

    pub(super) fn handle_paste(&mut self, raw: &str) {
        self.last_click = None;
        self.initial_selection_pending = false;
        self.burst_anchor = None;
        self.burst_capture = None;
        if let Some(ask) = self.launch_ask_mut() {
            ask.pending_accept_at = None;
        }
        if self.is_launching()
            || self.is_checking()
            || self.is_act_running()
            || matches!(
                self.takeover,
                Some(
                    BodyTakeover::Plan(_)
                        | BodyTakeover::LaunchAsk(_)
                        | BodyTakeover::LaunchRefused(_)
                        | BodyTakeover::ContinueOutcome(_)
                        | BodyTakeover::CardActions(_)
                )
            )
        {
            return;
        }
        if let Some(view) = self.output_view_mut() {
            view.handle_paste(raw);
            return;
        }
        if let Some(editor) = self.prompt_editor_mut() {
            editor.area.insert_paste(raw);
            editor.touched = true;
            editor.history_cursor = None;
            editor.unsent_draft.clear();
            editor.pending_ctrl_x = false;
            self.preview_trigger = PreviewTrigger::QueryIdle;
            self.clear_transient_notice(true);
            return;
        }
        if let Some(history) = self.prompt_history_mut() {
            let flat = flatten_single_line_paste(raw);
            if !flat.is_empty() {
                history.filter.push_str(&flat);
                history.selected = None;
                history.scroll = 0;
                self.clear_transient_notice(true);
            }
            return;
        }
        if let Some(picker) = self.setting_picker.as_mut() {
            let flat = flatten_single_line_paste(raw);
            if flat.is_empty() {
                return;
            }
            picker.filter.push_str(&flat);
            picker.selected = None;
            picker.scroll = 0;
            self.input_mode = InputMode::Typing;
            self.clear_transient_notice(false);
            return;
        }
        if let Some(active) = self.command_field.as_mut() {
            let flat = flatten_single_line_paste(raw);
            if flat.is_empty() {
                return;
            }
            let is_text = active.is_text_editor();
            active.text.push_str(&flat);
            active.touched = true;
            if !is_text {
                active.selected = None;
                active.scroll = 0;
            }
            self.input_mode = InputMode::Typing;
            self.clear_transient_notice(false);
            return;
        }
        if let Some(active) = self.field.as_mut() {
            let flat = flatten_single_line_paste(raw);
            if flat.is_empty() {
                return;
            }
            let is_text = active.kind.is_text();
            active.text.push_str(&flat);
            active.touched = true;
            if !is_text {
                active.selected = None;
                active.scroll = 0;
            }
            self.input_mode = InputMode::Typing;
            self.preview_trigger = if is_text {
                PreviewTrigger::QueryIdle
            } else {
                PreviewTrigger::PickerHighlight
            };
            self.clear_transient_notice(true);
            return;
        }

        let sanitized = sanitize_paste(raw);
        let joined = sanitized.replace("\\\n", "");
        let trimmed = joined.trim_end_matches('\n');
        if trimmed.is_empty() {
            return;
        }
        if trimmed.contains('\n') && self.mode() == Mode::New {
            let entries = self.entries();
            if let Some(base) = self.resolve_committed_new_draft(&entries) {
                let existing = base.summary.prompt.as_deref().unwrap_or("");
                let mut editor = PromptEditorState::new(existing, self.input_mode);
                if editor.area.is_empty() {
                    editor.area.set_text(trimmed);
                } else {
                    editor.area.insert_str("\n\n");
                    editor.area.insert_str(trimmed);
                }
                editor.touched = true;
                self.field = None;
                self.input_mode = InputMode::Typing;
                self.takeover = Some(BodyTakeover::PromptEditor(Box::new(editor)));
                self.preview_trigger = PreviewTrigger::QueryIdle;
                let lines = trimmed.split('\n').count();
                self.set_plain_notice(Notice {
                    tone: NoticeTone::Muted,
                    text: format!("pasted {} into the prompt", line_count_label(lines)),
                });
                return;
            }
        }
        let flat: String = trimmed
            .chars()
            .map(|ch| if matches!(ch, '\n' | '\t') { ' ' } else { ch })
            .collect();
        if flat.is_empty() {
            return;
        }
        let mut query = self.query.clone();
        let pos = self.cursor.min(query.len());
        query.insert_str(pos, &flat);
        self.input_mode = InputMode::Typing;
        let end = pos + flat.len();
        self.apply_query_edit(query, end, QueryEditSource::Typed(pos..end));
    }

    pub(super) fn handle_key_at(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
        now: Option<Instant>,
    ) -> KeyOutcome {
        self.last_click = None;
        self.initial_selection_pending = false;
        self.skip_next_revalidation = false;
        let in_burst = match (now, self.last_key_at) {
            (Some(at), Some(prev)) => at.saturating_duration_since(prev) <= PASTE_BURST_WINDOW,
            _ => false,
        };
        self.last_key_at = now;
        if !in_burst {
            self.burst_capture = None;
            self.burst_anchor = None;
        }
        let is_bare_enter = code == KeyCode::Enter
            && !modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::CONTROL);
        if matches!(self.takeover, Some(BodyTakeover::LaunchAsk(_))) {
            if let Some(ask) = self.launch_ask_mut() {
                ask.pending_accept_at = None;
            }
            let is_plain_y = code == KeyCode::Char('y') && modifiers == KeyModifiers::NONE;
            if in_burst && (is_bare_enter || is_plain_y) {
                return KeyOutcome::Continue;
            }
            return self.handle_ask_key_at(code, modifiers, now);
        }
        if self.is_launching() {
            return match (code, modifiers) {
                (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                    KeyOutcome::Close
                }
                _ => KeyOutcome::Continue,
            };
        }
        if let Some(act) = self.act_running.as_mut() {
            return match (code, modifiers) {
                (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                    KeyOutcome::Close
                }
                (KeyCode::Esc, _) => {
                    if !act.canceling {
                        act.canceling = true;
                        KeyOutcome::CancelAct
                    } else {
                        KeyOutcome::Continue
                    }
                }
                _ => KeyOutcome::Continue,
            };
        }
        if self.is_checking() {
            return match (code, modifiers) {
                (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                    KeyOutcome::Close
                }
                (KeyCode::Esc, _) => {
                    self.cancel_revalidation();
                    KeyOutcome::Continue
                }
                _ => KeyOutcome::Continue,
            };
        }
        if matches!(self.takeover, Some(BodyTakeover::Output(_))) {
            return self.handle_output_key(code, modifiers, page_size, now);
        }
        if matches!(self.takeover, Some(BodyTakeover::Plan(_))) {
            if is_bare_enter && in_burst {
                return KeyOutcome::Continue;
            }
            return self.handle_plan_key(code, modifiers, page_size);
        }
        if matches!(self.takeover, Some(BodyTakeover::LaunchRefused(_))) {
            if is_bare_enter && in_burst {
                return KeyOutcome::Continue;
            }
            return self.handle_refused_key(code, modifiers);
        }
        if matches!(self.takeover, Some(BodyTakeover::ContinueOutcome(_))) {
            if is_bare_enter && in_burst {
                return KeyOutcome::Continue;
            }
            return self.handle_continue_outcome_key(code, modifiers, page_size);
        }
        if matches!(self.takeover, Some(BodyTakeover::CardActions(_))) {
            if is_bare_enter && in_burst {
                return KeyOutcome::Continue;
            }
            return self.handle_card_actions_key(code, modifiers);
        }
        if matches!(self.takeover, Some(BodyTakeover::PromptEditor(_))) {
            return self.handle_prompt_editor_key(code, modifiers, in_burst);
        }
        if matches!(self.takeover, Some(BodyTakeover::PromptHistory(_))) {
            if is_bare_enter && in_burst {
                if let Some(history) = self.prompt_history_mut() {
                    history.filter.push(' ');
                    history.selected = None;
                    history.scroll = 0;
                }
                self.clear_transient_notice(true);
                return KeyOutcome::Continue;
            }
            return self.handle_prompt_history_key(code, modifiers, page_size);
        }
        if self.setting_picker.is_some() {
            if is_bare_enter && in_burst {
                if let Some(picker) = self.setting_picker.as_mut() {
                    picker.filter.push(' ');
                    picker.selected = None;
                    picker.scroll = 0;
                }
                self.input_mode = InputMode::Typing;
                self.clear_transient_notice(false);
                return KeyOutcome::Continue;
            }
            return self.handle_setting_picker_key(code, modifiers, page_size);
        }
        if self.command_field.is_some() {
            if is_bare_enter && in_burst {
                if let Some(active) = self.command_field.as_mut() {
                    let is_text = active.is_text_editor();
                    active.text.push(' ');
                    active.touched = true;
                    if !is_text {
                        active.selected = None;
                        active.scroll = 0;
                    }
                    self.input_mode = InputMode::Typing;
                    self.clear_transient_notice(false);
                }
                return KeyOutcome::Continue;
            }
            return self.handle_command_field_key(code, modifiers, page_size, now);
        }
        if self.field.is_some() {
            if is_bare_enter && in_burst {
                if let Some(active) = self.field.as_mut() {
                    let is_text = active.kind.is_text();
                    active.text.push(' ');
                    active.touched = true;
                    if !is_text {
                        active.selected = None;
                        active.scroll = 0;
                    }
                    self.input_mode = InputMode::Typing;
                    self.preview_trigger = if is_text {
                        PreviewTrigger::QueryIdle
                    } else {
                        PreviewTrigger::PickerHighlight
                    };
                    self.clear_transient_notice(true);
                }
                return KeyOutcome::Continue;
            }
            return self.handle_field_key(code, modifiers, page_size);
        }
        if is_bare_enter && in_burst {
            return self.handle_list_burst_enter();
        }
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) => self.handle_esc(),
            (KeyCode::Tab, _) => {
                if self.mode() == Mode::New {
                    let entries = self.entries();
                    if let Some(base) = self.resolve_committed_new_draft(&entries) {
                        let first = FormField::first(&base.summary);
                        self.open_field(first, self.input_mode, self.input_mode);
                    }
                } else if self.mode() == Mode::Cards {
                    self.open_card_actions();
                } else if self.mode() == Mode::Commands {
                    let entries = self.entries();
                    if let Some(row) = entries
                        .get(self.selected)
                        .and_then(|entry| entry.command_row.as_deref())
                    {
                        match row.kind {
                            CommandRowKind::Setting(setting) => {
                                self.open_setting_picker(setting, Mode::Commands);
                                return KeyOutcome::Continue;
                            }
                            CommandRowKind::Reload => {
                                return KeyOutcome::Continue;
                            }
                            _ => {}
                        }
                    }
                    self.open_command_field_from_list(true, now);
                } else if self.mode() == Mode::Keys {
                    let entries = self.entries();
                    if entries
                        .get(self.selected)
                        .and_then(|entry| entry.key_row.as_deref())
                        .is_some_and(|row| matches!(row.kind, KeyRowKind::NativeRoomStyle))
                        && let Some(setting) = setting_by_key("room.style")
                    {
                        self.open_setting_picker(setting, Mode::Keys);
                    }
                }
                KeyOutcome::Continue
            }
            (KeyCode::BackTab, _) => {
                if self.mode() == Mode::New {
                    self.open_field(FormField::Prompt, self.input_mode, InputMode::Typing);
                } else if self.mode() == Mode::Commands {
                    self.open_command_field_from_list(false, now);
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('j' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_selection(if code == KeyCode::Char('j') { 1 } else { -1 });
                KeyOutcome::Continue
            }
            (KeyCode::Up, _) => {
                self.move_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) => {
                self.move_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.move_selection(-(page_size.max(1) as isize));
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.move_selection(page_size.max(1) as isize);
                KeyOutcome::Continue
            }
            (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.clear_field();
                KeyOutcome::Continue
            }
            (KeyCode::Char('o'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if self.can_open_plan() {
                    KeyOutcome::OpenPlan
                } else {
                    KeyOutcome::Continue
                }
            }
            (KeyCode::Char('s'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if self.mode() == Mode::New {
                    self.toggle_pin();
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('r'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if self.mode() == Mode::New {
                    self.restore_kept_draft();
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('x'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if self.mode() == Mode::New {
                    self.forget_selected_recent();
                } else if self.mode() == Mode::Commands {
                    self.forget_selected_command_recent();
                }
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_list_entry(now)
                .unwrap_or(KeyOutcome::Continue),
            (KeyCode::Backspace, _) => {
                self.burst_anchor = None;
                self.input_mode = InputMode::Typing;
                self.backspace();
                KeyOutcome::Continue
            }
            (KeyCode::Char(character), mods)
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if self.input_mode == InputMode::Navigating {
                    match character {
                        'j' => {
                            self.burst_anchor = None;
                            self.move_selection(1);
                        }
                        'k' => {
                            self.burst_anchor = None;
                            self.move_selection(-1);
                        }
                        '/' => {
                            self.burst_anchor = None;
                            self.input_mode = InputMode::Typing;
                        }
                        other => {
                            if now.is_some() {
                                self.record_burst_char(other, in_burst);
                            }
                            self.input_mode = InputMode::Typing;
                            self.type_char(other);
                        }
                    }
                } else {
                    if now.is_some() {
                        self.record_burst_char(character, in_burst);
                    }
                    self.type_char(character);
                }
                KeyOutcome::Continue
            }
            _ => {
                self.burst_anchor = None;
                KeyOutcome::Continue
            }
        }
    }

    fn activate_selected_list_entry(&mut self, now: Option<Instant>) -> Option<KeyOutcome> {
        if self.mode() == Mode::New && self.launch.is_loading() {
            return None;
        }
        if self.mode() == Mode::Cards {
            let entries = self.entries();
            if let Some(entry) = entries.get(self.selected) {
                if let Some(row) = self.closed_entry_row(entry).cloned() {
                    let label = self.closed_display_label(&row);
                    if let Some(mute) = row.mute() {
                        self.set_row_notice(Notice {
                            tone: NoticeTone::Alarm,
                            text: mute.notice(&label),
                        });
                        return Some(KeyOutcome::Continue);
                    }
                    self.clear_notice();
                    return Some(KeyOutcome::ResumeLaunch(Box::new(reopen_pending_launch(
                        &row, label,
                    ))));
                }
                if let Some(group_key) = entry.rowless_group.as_deref()
                    && let Some(place) = self
                        .group_by_key(group_key)
                        .map(|group| group.place.clone())
                {
                    self.seed_new_from_card(&place);
                    return Some(KeyOutcome::Continue);
                }
            }
        }
        if self.mode() == Mode::Commands {
            let entries = self.entries();
            if let Some(entry) = entries.get(self.selected) {
                if let Some(pending) = entry.continue_launch.as_ref() {
                    self.clear_notice();
                    return Some(KeyOutcome::ResumeLaunch(pending.clone()));
                }
                let (parsed, _, _) = self.resolve_command_view(&entries);
                if let Some(parsed) = parsed.as_ref() {
                    return match &parsed.status {
                        CommandParseStatus::Pending { .. } | CommandParseStatus::Error { .. } => {
                            None
                        }
                        CommandParseStatus::MissingRequired { arg_id, .. } => {
                            self.open_command_missing_required(
                                parsed.entry,
                                parsed.display_args.clone(),
                                arg_id,
                                now,
                            );
                            Some(KeyOutcome::Continue)
                        }
                        CommandParseStatus::Ready => {
                            if parsed.effective_run == RunKind::OpenNew {
                                let seed = seed_new_query_for_args(&parsed.display_args);
                                self.open_new_from_commands(
                                    seed,
                                    is_teams_launch_args(&parsed.display_args),
                                );
                                let typed = entry
                                    .command_row
                                    .as_deref()
                                    .is_some_and(|row| row.command_line_mode);
                                let args = extract_arg_values(parsed.entry, &parsed.display_args);
                                if typed
                                    && ["prompt", "prompt_flag"]
                                        .iter()
                                        .any(|id| args.values.contains_key(*id))
                                {
                                    self.new_baseline = "+".to_owned();
                                }
                                return Some(KeyOutcome::Continue);
                            }
                            if parsed.effective_run == RunKind::OpenKeys {
                                self.set_query("?".to_owned());
                                return Some(KeyOutcome::Continue);
                            }
                            Some(KeyOutcome::Activate)
                        }
                    };
                }
                if let Some(row) = entry.command_row.as_deref() {
                    if let CommandRowKind::Setting(setting) = row.kind {
                        self.open_setting_picker(setting, Mode::Commands);
                        return Some(KeyOutcome::Continue);
                    }
                    if matches!(row.kind, CommandRowKind::Reload) {
                        self.begin_reload_act();
                        return Some(KeyOutcome::Activate);
                    }
                    if row.run == RunKind::OpenNew {
                        let seed = seed_new_query_for_args(&row.base_args);
                        self.open_new_from_commands(seed, is_teams_launch_args(&row.base_args));
                        return Some(KeyOutcome::Continue);
                    }
                    if row.run == RunKind::OpenKeys {
                        self.set_query("?".to_owned());
                        return Some(KeyOutcome::Continue);
                    }
                    if let Some(cat_entry) = row.entry
                        && row.missing_required.is_some()
                        && let Some((arg_id, _)) =
                            missing_required_via_clap(cat_entry, &row.base_args)
                    {
                        self.open_command_missing_required(
                            cat_entry,
                            row.base_args.clone(),
                            &arg_id,
                            now,
                        );
                        return Some(KeyOutcome::Continue);
                    }
                }
            }
            return self.selected_command_exec().map(|_| KeyOutcome::Activate);
        }
        if self.mode() == Mode::Keys {
            let entries = self.entries();
            if let Some(row) = entries
                .get(self.selected)
                .and_then(|entry| entry.key_row.as_deref())
            {
                return match &row.kind {
                    KeyRowKind::NativeRoomStyle => {
                        if let Some(setting) = setting_by_key("room.style") {
                            self.open_setting_picker(setting, Mode::Keys);
                            Some(KeyOutcome::Continue)
                        } else {
                            None
                        }
                    }
                    KeyRowKind::PaletteTab {
                        mode,
                        seed_worktree,
                    } => {
                        let target_mode = *mode;
                        let seed_wt = *seed_worktree;
                        if seed_wt && target_mode == Mode::New {
                            self.save_current_tab_snapshot();
                            self.set_query(target_mode.prefix().to_owned());
                            self.seed_new_worktree();
                            Some(KeyOutcome::Continue)
                        } else {
                            self.switch_tab(target_mode).then_some(KeyOutcome::Continue)
                        }
                    }
                    KeyRowKind::ReloadRow => {
                        self.begin_reload_act();
                        Some(KeyOutcome::Activate)
                    }
                    KeyRowKind::RimzCommand { .. } | KeyRowKind::CustomRun { .. } => {
                        Some(KeyOutcome::Activate)
                    }
                    KeyRowKind::KeysHelp
                    | KeyRowKind::MuxAction
                    | KeyRowKind::ModeSwitch(_)
                    | KeyRowKind::SidebarAction
                    | KeyRowKind::CustomExcluded(_)
                    | KeyRowKind::Family { .. } => None,
                };
            }
            return None;
        }
        self.selected_action().map(|_| KeyOutcome::Activate)
    }

    fn record_burst_char(&mut self, ch: char, in_burst: bool) {
        if !in_burst || self.burst_anchor.is_none() {
            self.burst_anchor = Some(BurstAnchor {
                query: self.query.clone(),
                cursor: self.cursor,
                selected: self.selected,
                scroll: self.scroll,
                input_mode: self.input_mode,
                inserted_len: ch.len_utf8(),
            });
        } else if let Some(anchor) = self.burst_anchor.as_mut() {
            anchor.inserted_len += ch.len_utf8();
        }
    }

    fn handle_list_burst_enter(&mut self) -> KeyOutcome {
        if self.mode() != Mode::New {
            self.burst_anchor = None;
            self.input_mode = InputMode::Typing;
            self.type_char(' ');
            return KeyOutcome::Continue;
        }
        let saved_query = self.query.clone();
        let saved_cursor = self.cursor;
        let saved_selected = self.selected;
        let saved_scroll = self.scroll;
        let mut prefix = String::new();
        let mut return_mode = self.input_mode;
        if let Some(anchor) = self.burst_anchor.take() {
            let start = anchor.cursor;
            let end = start.saturating_add(anchor.inserted_len);
            if end <= self.query.len()
                && self.query.is_char_boundary(start)
                && self.query.is_char_boundary(end)
                && self.query.starts_with(&anchor.query[..start])
                && self.query[end..] == anchor.query[start..]
            {
                prefix = self.query[start..end].to_owned();
                self.query = anchor.query;
                self.cursor = anchor.cursor;
                self.selected = anchor.selected;
                self.scroll = anchor.scroll;
                self.input_mode = anchor.input_mode;
                return_mode = anchor.input_mode;
            }
        }
        let entries = self.entries();
        let Some(base) = self.resolve_committed_new_draft(&entries) else {
            self.query = saved_query;
            self.cursor = saved_cursor;
            self.selected = saved_selected;
            self.scroll = saved_scroll;
            self.input_mode = InputMode::Typing;
            self.type_char(' ');
            return KeyOutcome::Continue;
        };
        let existing = base.summary.prompt.as_deref().unwrap_or("");
        let mut editor = PromptEditorState::new(existing, return_mode);
        if editor.area.is_empty() {
            editor.area.set_text(format!("{prefix}\n"));
        } else {
            editor.area.insert_str("\n\n");
            editor.area.insert_str(&prefix);
            editor.area.insert_newline();
        }
        editor.touched = true;
        self.field = None;
        self.input_mode = InputMode::Typing;
        self.takeover = Some(BodyTakeover::PromptEditor(Box::new(editor)));
        self.preview_trigger = PreviewTrigger::QueryIdle;
        self.burst_capture = Some(BurstCapture {
            pasted_lines: 2,
            started_from_list: true,
        });
        self.set_plain_notice(Notice {
            tone: NoticeTone::Muted,
            text: format!("pasted {} into the prompt", line_count_label(2)),
        });
        KeyOutcome::Continue
    }

    fn open_field(
        &mut self,
        kind: FormField,
        return_input_mode: InputMode,
        target_input_mode: InputMode,
    ) {
        let entries = self.entries();
        let Some(base) = self.resolve_committed_new_draft(&entries) else {
            return;
        };
        let initial_text = match kind {
            FormField::Name => base.summary.name.clone(),
            FormField::Prompt => base.summary.prompt.clone(),
            _ => None,
        }
        .unwrap_or_default();
        if kind == FormField::Prompt {
            self.field = None;
            self.input_mode = InputMode::Typing;
            self.takeover = Some(BodyTakeover::PromptEditor(Box::new(
                PromptEditorState::new(&initial_text, return_input_mode),
            )));
            self.preview_trigger = PreviewTrigger::QueryIdle;
            return;
        }
        let mut active = ActiveField {
            kind,
            text: initial_text,
            selected: None,
            scroll: 0,
            return_input_mode,
            touched: false,
        };
        if !kind.is_text()
            && let Some(Some(checked_choice)) =
                self.with_picker_context(&entries, &base.summary, |ctx| {
                    let view = build_picker_view(ctx, &active);
                    view.checked_index
                        .and_then(|idx| view.choices.get(idx).cloned())
                        .or_else(|| view.choices.first().cloned())
                })
        {
            active.selected = Some(checked_choice);
        }
        self.input_mode = if kind.is_text() {
            InputMode::Typing
        } else {
            target_input_mode
        };
        self.field = Some(active);
        self.preview_trigger = PreviewTrigger::PickerHighlight;
    }

    fn commit_raw_query(&mut self, updated_raw: String, removal_notice: Option<Notice>) {
        let (new_query, new_cursor) = rewrite_raw_query(&self.query, self.cursor, updated_raw);
        if new_query == self.query {
            self.cursor = new_cursor;
            self.notice = removal_notice;
            self.notice_owner = None;
            return;
        }
        let prev_row_id = self.selected_entry_id();
        self.apply_query_edit(new_query, new_cursor, QueryEditSource::Picker);
        if let Some(prev_id) = prev_row_id
            && let Some(idx) = self.entries().iter().position(|entry| entry.id == prev_id)
        {
            self.selected = idx;
        }
        self.notice = removal_notice;
        self.notice_owner = None;
    }

    fn commit_active_picker_choice(&mut self) -> bool {
        let Some(active) = self.field.clone() else {
            return false;
        };
        let entries = self.entries();
        let Some(base) = self.resolve_committed_new_draft(&entries) else {
            return false;
        };
        let raw = self.query.strip_prefix('+').unwrap_or("");
        let Some(Some((updated_raw, removal_notice))) =
            self.with_picker_context(&entries, &base.summary, |ctx| {
                let view = build_picker_view(ctx, &active);
                let choice = view.selected_choice()?;
                Some(apply_choice_to_query(raw, ctx, choice))
            })
        else {
            return false;
        };
        if active.kind == FormField::Where {
            self.seeded_room_checkout = false;
        }
        self.commit_raw_query(updated_raw, removal_notice);
        self.preview_trigger = PreviewTrigger::Immediate;
        true
    }

    fn commit_active_text_field(&mut self) {
        let Some(active) = self.field.as_ref() else {
            return;
        };
        if !active.touched {
            return;
        }
        let entries = self.entries();
        let Some(selected) = self.selected_new_row(&entries) else {
            return;
        };
        let raw = self.query.strip_prefix('+').unwrap_or("");
        let updated_raw = apply_text_field_to_query(raw, active.kind, &active.text, &selected);
        self.commit_raw_query(updated_raw, None);
        self.preview_trigger = PreviewTrigger::Immediate;
    }

    fn commit_prompt_editor(&mut self) {
        let Some(text) = self
            .prompt_editor()
            .filter(|editor| editor.touched)
            .map(|editor| editor.area.text().to_owned())
        else {
            return;
        };
        let entries = self.entries();
        let Some(selected) = self.selected_new_row(&entries) else {
            return;
        };
        let raw = self.query.strip_prefix('+').unwrap_or("");
        let updated_raw = apply_text_field_to_query(raw, FormField::Prompt, &text, &selected);
        self.commit_raw_query(updated_raw, None);
        if let Some(editor) = self.prompt_editor_mut() {
            editor.touched = false;
        }
        self.preview_trigger = PreviewTrigger::Immediate;
    }

    fn cycle_prompt_editor(&mut self, forward: bool) {
        let Some(return_input_mode) = self.prompt_editor().map(|editor| editor.return_input_mode)
        else {
            return;
        };
        let prev_query = self.query.clone();
        self.commit_prompt_editor();
        self.takeover = None;
        let committed_change = self.query != prev_query;
        let entries = self.entries();
        let Some(updated) = self.resolve_committed_new_draft(&entries) else {
            self.field = None;
            return;
        };
        let next_kind = FormField::Prompt.step(forward, &updated.summary);
        let next_mode = if next_kind.is_text() {
            InputMode::Typing
        } else {
            return_input_mode
        };
        self.open_field(next_kind, return_input_mode, next_mode);
        if committed_change {
            self.preview_trigger = PreviewTrigger::Immediate;
        }
    }

    fn handle_prompt_editor_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        in_burst: bool,
    ) -> KeyOutcome {
        let had_ctrl_x = self
            .prompt_editor_mut()
            .is_some_and(|editor| std::mem::take(&mut editor.pending_ctrl_x));
        if matches!(
            (code, modifiers),
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return KeyOutcome::Close;
        }
        if had_ctrl_x
            && matches!(
                (code, modifiers),
                (KeyCode::Char('e' | 'E'), mods) if mods.contains(KeyModifiers::CONTROL)
            )
        {
            return KeyOutcome::OpenExternalEditor;
        }
        if matches!(
            (code, modifiers),
            (KeyCode::Char('g' | 'G'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return KeyOutcome::OpenExternalEditor;
        }
        if matches!(
            (code, modifiers),
            (KeyCode::Char('x' | 'X'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            if let Some(editor) = self.prompt_editor_mut() {
                editor.pending_ctrl_x = true;
            }
            return KeyOutcome::Continue;
        }
        if matches!(
            (code, modifiers),
            (KeyCode::Char('o'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return if self.can_open_plan() {
                KeyOutcome::OpenPlan
            } else {
                KeyOutcome::Continue
            };
        }
        if matches!(
            (code, modifiers),
            (KeyCode::Char('r'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            if self
                .launch_setup()
                .is_some_and(|setup| setup.prompt_history_enabled)
                && let Some(BodyTakeover::PromptEditor(editor)) = self.takeover.take()
            {
                self.takeover = Some(BodyTakeover::PromptHistory(Box::new(PromptHistoryState {
                    editor: *editor,
                    filter: String::new(),
                    selected: None,
                    scroll: 0,
                })));
                self.clear_transient_notice(true);
            }
            return KeyOutcome::Continue;
        }
        match (code, modifiers) {
            (KeyCode::Esc, _) => {
                self.close_prompt_editor();
                return KeyOutcome::Continue;
            }
            (KeyCode::Tab, _) => {
                self.cycle_prompt_editor(true);
                return KeyOutcome::Continue;
            }
            (KeyCode::BackTab, _) => {
                self.cycle_prompt_editor(false);
                return KeyOutcome::Continue;
            }
            (KeyCode::Enter, mods)
                if !mods.intersects(
                    KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::CONTROL,
                ) =>
            {
                if in_burst {
                    if let Some(editor) = self.prompt_editor_mut() {
                        editor.area.insert_newline();
                        editor.touched = true;
                        editor.history_cursor = None;
                        editor.unsent_draft.clear();
                    }
                    self.preview_trigger = PreviewTrigger::QueryIdle;
                    if let Some(capture) = self.burst_capture.as_mut()
                        && capture.started_from_list
                    {
                        capture.pasted_lines += 1;
                        let lines = capture.pasted_lines;
                        self.set_plain_notice(Notice {
                            tone: NoticeTone::Muted,
                            text: format!("pasted {} into the prompt", line_count_label(lines)),
                        });
                    } else {
                        self.clear_transient_notice(true);
                    }
                    return KeyOutcome::Continue;
                }
                let entries = self.entries();
                let blocked = self
                    .resolve_new_draft(&entries)
                    .is_none_or(|draft| draft.block.is_some());
                if blocked {
                    return KeyOutcome::Continue;
                }
                self.close_prompt_editor();
                return KeyOutcome::Activate;
            }
            _ => {}
        }
        let outcome = match self.prompt_editor_mut() {
            Some(editor) => {
                let wrap_width = editor.last_wrap_width.max(1);
                editor.area.handle_key(code, modifiers, wrap_width)
            }
            None => return KeyOutcome::Continue,
        };
        match outcome {
            TextAreaOutcome::Edited => {
                if let Some(editor) = self.prompt_editor_mut() {
                    editor.touched = true;
                    editor.history_cursor = None;
                    editor.unsent_draft.clear();
                }
                self.preview_trigger = PreviewTrigger::QueryIdle;
                let keep_paste_notice = in_burst
                    && self
                        .burst_capture
                        .as_ref()
                        .is_some_and(|capture| capture.started_from_list);
                if !keep_paste_notice {
                    self.clear_transient_notice(true);
                }
            }
            TextAreaOutcome::TopBoundary => self.walk_prompt_history(true),
            TextAreaOutcome::BottomBoundary => self.walk_prompt_history(false),
            TextAreaOutcome::Moved | TextAreaOutcome::Ignored => {}
        }
        KeyOutcome::Continue
    }

    pub(super) fn prompt_editor_text(&self) -> Option<String> {
        self.prompt_editor()
            .map(|editor| editor.area.text().to_owned())
    }

    pub(super) fn apply_external_editor_outcome(
        &mut self,
        outcome: Result<rimz::tui::editor::EditOutcome, rimz::tui::editor::EditorErr>,
    ) {
        self.clear_load_notices();
        match outcome {
            Ok(rimz::tui::editor::EditOutcome::Edited { editor, text }) => {
                let Some(ed) = self.prompt_editor_mut() else {
                    return;
                };
                ed.area.set_text(text);
                ed.touched = true;
                ed.history_cursor = None;
                ed.unsent_draft.clear();
                ed.pending_ctrl_x = false;
                let lines = ed.area.line_count();
                self.preview_trigger = PreviewTrigger::QueryIdle;
                self.set_plain_notice(Notice {
                    tone: NoticeTone::Muted,
                    text: format!("prompt from {editor}: {}", line_count_label(lines)),
                });
            }
            Ok(rimz::tui::editor::EditOutcome::NonZeroExit { editor, code }) => {
                let text = match code {
                    Some(code) => format!("{editor} exited {code}; the prompt is unchanged"),
                    None => format!("{editor} exited abnormally; the prompt is unchanged"),
                };
                self.set_plain_notice(Notice {
                    tone: NoticeTone::Warn,
                    text,
                });
            }
            Err(error) => {
                self.set_plain_notice(Notice {
                    tone: NoticeTone::Alarm,
                    text: error.to_string(),
                });
            }
        }
    }

    fn walk_prompt_history(&mut self, older: bool) {
        let Some(setup) = self.launch.ready() else {
            return;
        };
        if !setup.prompt_history_enabled {
            return;
        }
        let history_len = setup.prompt_history.len();
        let current = self.prompt_editor().and_then(|e| e.history_cursor);
        let next = if older {
            match current {
                None => setup
                    .prompt_history
                    .first()
                    .map(|entry| (Some(PromptHistoryCursor::At(0)), entry.text.clone(), true)),
                Some(PromptHistoryCursor::At(idx)) => idx.checked_add(1).and_then(|next_idx| {
                    setup.prompt_history.get(next_idx).map(|entry| {
                        (
                            Some(PromptHistoryCursor::At(next_idx)),
                            entry.text.clone(),
                            false,
                        )
                    })
                }),
                Some(PromptHistoryCursor::Between(idx)) => {
                    setup.prompt_history.get(idx).map(|entry| {
                        (
                            Some(PromptHistoryCursor::At(idx)),
                            entry.text.clone(),
                            false,
                        )
                    })
                }
            }
        } else {
            match current {
                None => None,
                Some(PromptHistoryCursor::At(idx) | PromptHistoryCursor::Between(idx)) => {
                    let clamped = idx.min(history_len);
                    match clamped.checked_sub(1).and_then(|prev_idx| {
                        setup.prompt_history.get(prev_idx).map(|entry| {
                            (
                                Some(PromptHistoryCursor::At(prev_idx)),
                                entry.text.clone(),
                                false,
                            )
                        })
                    }) {
                        Some(step) => Some(step),
                        None => {
                            let draft = self
                                .prompt_editor()
                                .map(|e| e.unsent_draft.clone())
                                .unwrap_or_default();
                            Some((None, draft, false))
                        }
                    }
                }
            }
        };
        let Some((next_cursor, next_text, save_draft)) = next else {
            return;
        };
        if let Some(editor) = self.prompt_editor_mut() {
            if save_draft {
                editor.unsent_draft = editor.area.text().to_owned();
            }
            editor.history_cursor = next_cursor;
            if next_cursor.is_none() {
                editor.unsent_draft.clear();
            }
            editor.area.set_text(next_text);
            editor.touched = true;
        }
        self.preview_trigger = PreviewTrigger::QueryIdle;
        self.clear_transient_notice(true);
    }

    fn handle_prompt_history_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> KeyOutcome {
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) => {
                self.close_prompt_history_to_editor();
                KeyOutcome::Continue
            }
            (KeyCode::Up, _) => {
                self.move_prompt_history_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) => {
                self.move_prompt_history_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_prompt_history_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_prompt_history_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.move_prompt_history_selection(-(page_size.max(1) as isize));
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.move_prompt_history_selection(page_size.max(1) as isize);
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_prompt_history()
                .unwrap_or(KeyOutcome::Continue),
            (KeyCode::Char('x'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.forget_selected_prompt_history();
                KeyOutcome::Continue
            }
            (KeyCode::Backspace, _) => {
                if let Some(history) = self.prompt_history_mut()
                    && history.filter.pop().is_some()
                {
                    history.selected = None;
                    history.scroll = 0;
                }
                self.clear_transient_notice(true);
                KeyOutcome::Continue
            }
            (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if let Some(history) = self.prompt_history_mut()
                    && !history.filter.is_empty()
                {
                    history.filter.clear();
                    history.selected = None;
                    history.scroll = 0;
                }
                self.clear_transient_notice(true);
                KeyOutcome::Continue
            }
            (KeyCode::Char(ch), mods)
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(history) = self.prompt_history_mut() {
                    history.filter.push(ch);
                    history.selected = None;
                    history.scroll = 0;
                }
                self.clear_transient_notice(true);
                KeyOutcome::Continue
            }
            _ => KeyOutcome::Continue,
        }
    }

    fn activate_selected_prompt_history(&mut self) -> Option<KeyOutcome> {
        let text = self
            .selected_prompt_history_entry()
            .map(|entry| entry.text.clone())?;
        if let Some(BodyTakeover::PromptHistory(mut hist)) = self.takeover.take() {
            hist.editor.area.set_text(text);
            hist.editor.touched = true;
            hist.editor.history_cursor = None;
            hist.editor.unsent_draft.clear();
            self.takeover = Some(BodyTakeover::PromptEditor(Box::new(hist.editor)));
            self.preview_trigger = PreviewTrigger::QueryIdle;
            self.clear_transient_notice(true);
            return Some(KeyOutcome::Continue);
        }
        None
    }

    fn move_prompt_history_selection(&mut self, delta: isize) -> bool {
        let next_id = match (self.prompt_history(), self.launch.ready()) {
            (Some(history), Some(setup)) => {
                let matches = matching_history_indices(&setup.prompt_history, &history.filter);
                if matches.is_empty() {
                    return false;
                }
                let current = resolve_history_selected(
                    &setup.prompt_history,
                    &matches,
                    history.selected.as_ref(),
                );
                let next = current.saturating_add_signed(delta).min(matches.len() - 1);
                if next == current {
                    return false;
                }
                setup
                    .prompt_history
                    .get(matches[next])
                    .map(PromptHistoryId::from_entry)
            }
            _ => return false,
        };
        if let Some(history) = self.prompt_history_mut() {
            history.selected = next_id;
            return true;
        }
        false
    }

    fn forget_selected_prompt_history(&mut self) {
        let Some(text) = self
            .selected_prompt_history_entry()
            .map(|entry| entry.text.clone())
        else {
            return;
        };
        if let Err(err) = rimz::prompt_history::forget(&text) {
            self.set_plain_notice(Notice {
                tone: NoticeTone::Alarm,
                text: format!("could not forget prompt: {err}"),
            });
            return;
        }
        let adjusted_cursor = match (
            self.prompt_history().and_then(|h| h.editor.history_cursor),
            self.launch.ready(),
        ) {
            (Some(cursor), Some(setup)) => {
                let (idx, was_between) = match cursor {
                    PromptHistoryCursor::At(idx) => (idx, false),
                    PromptHistoryCursor::Between(idx) => (idx, true),
                };
                let removed_before = setup
                    .prompt_history
                    .iter()
                    .take(idx)
                    .filter(|entry| entry.text == text)
                    .count();
                let removed_at = !was_between
                    && setup
                        .prompt_history
                        .get(idx)
                        .is_some_and(|entry| entry.text == text);
                Some((
                    idx.saturating_sub(removed_before),
                    was_between || removed_at,
                ))
            }
            _ => None,
        };
        let prev_idx = match (self.prompt_history(), self.launch.ready()) {
            (Some(history), Some(setup)) => {
                let matches = matching_history_indices(&setup.prompt_history, &history.filter);
                resolve_history_selected(&setup.prompt_history, &matches, history.selected.as_ref())
            }
            _ => 0,
        };
        if let Some(setup) = self.launch.ready_mut() {
            setup.prompt_history.retain(|entry| entry.text != text);
        }
        let new_len = self
            .launch
            .ready()
            .map_or(0, |setup| setup.prompt_history.len());
        let next_selected = match (self.prompt_history(), self.launch.ready()) {
            (Some(history), Some(setup)) => {
                let matches = matching_history_indices(&setup.prompt_history, &history.filter);
                if matches.is_empty() {
                    None
                } else {
                    let idx = prev_idx.min(matches.len() - 1);
                    setup
                        .prompt_history
                        .get(matches[idx])
                        .map(PromptHistoryId::from_entry)
                }
            }
            _ => None,
        };
        if let Some(history) = self.prompt_history_mut() {
            history.selected = next_selected;
            if let Some((shifted, between)) = adjusted_cursor {
                let clamped = shifted.min(new_len);
                history.editor.history_cursor = Some(if between {
                    PromptHistoryCursor::Between(clamped)
                } else {
                    PromptHistoryCursor::At(clamped)
                });
            }
        }
        self.clear_transient_notice(true);
    }

    fn move_picker_selection(&mut self, delta: isize) -> bool {
        let entries = self.entries();
        let (_, picker) = self.resolve_new_draft_and_picker(&entries);
        let Some(picker) = picker else {
            return false;
        };
        let count = picker.selectable_count();
        if count == 0 {
            return false;
        }
        let current = picker.selected.unwrap_or(0);
        let next = current.saturating_add_signed(delta).min(count - 1);
        if next != current
            && let Some(choice) = picker.choices.get(next).cloned()
            && let Some(active) = self.field.as_mut()
        {
            active.selected = Some(choice);
            active.touched = true;
            self.preview_trigger = PreviewTrigger::PickerHighlight;
            self.clear_transient_notice(true);
            return true;
        }
        false
    }

    fn cycle_field(&mut self, forward: bool) {
        let Some(active) = self.field.clone() else {
            return;
        };
        let prev_query = self.query.clone();
        if active.kind.is_text() {
            self.commit_active_text_field();
        } else if active.touched {
            let _ = self.commit_active_picker_choice();
        }
        let committed_change = self.query != prev_query;
        let entries = self.entries();
        let Some(updated) = self.resolve_committed_new_draft(&entries) else {
            self.field = None;
            return;
        };
        let next_kind = active.kind.step(forward, &updated.summary);
        let next_mode = if next_kind.is_text() {
            InputMode::Typing
        } else if active.kind.is_text() {
            active.return_input_mode
        } else {
            self.input_mode
        };
        self.open_field(next_kind, active.return_input_mode, next_mode);
        if committed_change {
            self.preview_trigger = PreviewTrigger::Immediate;
        }
    }

    fn can_open_plan(&self) -> bool {
        if self.mode() != Mode::New
            || self.launch.is_loading()
            || self.is_launching()
            || self.is_checking()
        {
            return false;
        }
        let entries = self.entries();
        let (draft, _) = self.resolve_new_draft_and_picker(&entries);
        draft.is_some_and(|view| {
            view.block.is_none()
                && view
                    .action
                    .as_ref()
                    .is_some_and(|action| action.effect == Effect::Launch)
                && !view.preview_requests.is_empty()
        })
    }

    fn accept_launch_ask(&mut self) -> KeyOutcome {
        self.takeover = None;
        KeyOutcome::AnswerLaunch(true)
    }

    fn decline_launch_ask(&mut self) -> KeyOutcome {
        self.takeover = None;
        if self.launching_status().is_some_and(|status| {
            matches!(
                status.summary.verb,
                LaunchingVerb::Continue | LaunchingVerb::Reopen
            )
        }) {
            return KeyOutcome::AnswerLaunch(false);
        }
        self.launch_exec = LaunchExecState::Idle;
        self.set_row_notice(Notice {
            tone: NoticeTone::Muted,
            text: LaunchAskState::ABORTED_NOTICE.to_owned(),
        });
        self.clear_load_notices();
        KeyOutcome::AnswerLaunch(false)
    }

    fn ask_within_settle(&self, now: Option<Instant>) -> bool {
        let (Some(at), Some(opened)) = (now, self.launch_ask().and_then(|ask| ask.opened_at))
        else {
            return false;
        };
        at.saturating_duration_since(opened) < ASK_SETTLE_WINDOW
    }

    fn activate_selected_launch_ask(&mut self, now: Option<Instant>) -> KeyOutcome {
        if self
            .launch_ask()
            .is_some_and(|ask| ask.selected == AskChoice::Accept)
        {
            if self.ask_within_settle(now) {
                return KeyOutcome::Continue;
            }
            self.accept_launch_ask()
        } else {
            self.decline_launch_ask()
        }
    }

    fn handle_ask_key_at(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        now: Option<Instant>,
    ) -> KeyOutcome {
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) | (KeyCode::Char('n'), KeyModifiers::NONE) => {
                self.decline_launch_ask()
            }
            (KeyCode::Char('y'), KeyModifiers::NONE) => {
                if self.ask_within_settle(now) {
                    return KeyOutcome::Continue;
                }
                if let Some(at) = now {
                    if let Some(ask) = self.launch_ask_mut() {
                        ask.pending_accept_at =
                            Some(at.checked_add(PASTE_BURST_WINDOW).unwrap_or(at));
                    }
                    KeyOutcome::Continue
                } else {
                    self.accept_launch_ask()
                }
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                if let Some(ask) = self.launch_ask_mut() {
                    ask.selected = AskChoice::Decline;
                }
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                if let Some(ask) = self.launch_ask_mut() {
                    ask.selected = AskChoice::Accept;
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if let Some(ask) = self.launch_ask_mut() {
                    ask.selected = AskChoice::Decline;
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if let Some(ask) = self.launch_ask_mut() {
                    ask.selected = AskChoice::Accept;
                }
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self.activate_selected_launch_ask(now),
            _ => KeyOutcome::Continue,
        }
    }

    fn handle_refused_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> KeyOutcome {
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) => {
                self.close_refused_takeover();
                KeyOutcome::Continue
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                self.move_refused_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                self.move_refused_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_refused_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_refused_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_launch_refused()
                .unwrap_or(KeyOutcome::Continue),
            _ => KeyOutcome::Continue,
        }
    }

    fn activate_selected_launch_refused(&mut self) -> Option<KeyOutcome> {
        let chosen = self.launch_refused().and_then(|refused| {
            refused
                .selected_option()
                .cloned()
                .map(|opt| (refused.name.clone(), opt, refused.continue_plan.clone()))
        });
        let (worktree_name, option, continue_plan) = chosen?;
        let continue_summary = |plan: &ContinuePlan| match &plan.kind {
            ContinueRunKind::Reopen { handle, .. } => LaunchingSummary::for_reopen(handle.clone()),
            ContinueRunKind::Continue => {
                LaunchingSummary::for_continue(plan.team.clone(), plan.lane.clone())
            }
        };
        match option {
            RefusalOption::Back => {
                self.close_refused_takeover();
                Some(KeyOutcome::Continue)
            }
            RefusalOption::Resume {
                target,
                tag,
                mut args,
                ..
            } => {
                if let Some(mut plan) = continue_plan
                    && !plan.steps.is_empty()
                {
                    if args.first().map(String::as_str) == Some("agents")
                        && !args.iter().any(|arg| arg == "--bg")
                    {
                        args.push("--bg".to_owned());
                    }
                    plan.steps[0].resume_args = args;
                    plan.first_step_fresh_reason = None;
                    let summary = continue_summary(&plan);
                    self.close_takeover();
                    return Some(KeyOutcome::ResumeLaunch(Box::new(
                        PendingLaunch::continue_seats(plan, summary),
                    )));
                }
                self.close_takeover();
                let place = if tag == "teams resume" {
                    String::new()
                } else {
                    format!("#{worktree_name}")
                };
                Some(KeyOutcome::ResumeLaunch(Box::new(PendingLaunch::single(
                    args,
                    LaunchingSummary::for_resume(target, place),
                ))))
            }
            RefusalOption::RetryFresh {
                name,
                mut fallback_args,
            } => {
                if let Some(mut plan) = continue_plan
                    && !plan.steps.is_empty()
                {
                    if fallback_args.is_empty() {
                        return None;
                    }
                    if fallback_args.first().map(String::as_str) == Some("agents")
                        && !fallback_args.iter().any(|arg| arg == "--bg")
                    {
                        fallback_args.push("--bg".to_owned());
                    }
                    plan.steps[0].resume_args = fallback_args;
                    plan.steps[0].fresh_args = None;
                    plan.first_step_fresh_reason = Some(ContinueReason::fresh_after_refusal());
                    let summary = continue_summary(&plan);
                    self.close_takeover();
                    return Some(KeyOutcome::ResumeLaunch(Box::new(
                        PendingLaunch::continue_seats(plan, summary),
                    )));
                }
                if self.mode() != Mode::New {
                    if fallback_args.is_empty() {
                        return None;
                    }
                    self.close_takeover();
                    let summary = self.retry_fresh_summary(&fallback_args, &name);
                    return Some(KeyOutcome::ResumeLaunch(Box::new(PendingLaunch::single(
                        fallback_args,
                        summary,
                    ))));
                }
                if self.launch.is_loading() {
                    return None;
                }
                let entries = self.entries();
                let is_team = matches!(
                    self.selected_new_row(&entries),
                    Some(SelectedNewRow::Team(_))
                );
                let raw = self.query.strip_prefix('+').unwrap_or("").to_owned();
                let updated_raw = if is_team {
                    add_existing_to_team_query(&raw, &name)
                } else {
                    add_existing_to_query(&raw, &name)
                };
                self.close_takeover();
                self.commit_raw_query(updated_raw, None);
                if self.selected_action().is_some() {
                    self.skip_next_revalidation = true;
                    Some(KeyOutcome::Activate)
                } else {
                    Some(KeyOutcome::Continue)
                }
            }
        }
    }

    fn retry_fresh_summary(&self, args: &[String], worktree_name: &str) -> LaunchingSummary {
        let root = self
            .launch
            .ready()
            .map_or_else(|| Path::new(worktree_name), |setup| setup.root.as_path());
        let cmd = command_line(args);
        if args.first().map(String::as_str) == Some("teams") {
            if let TeamDraftParse::Ready(draft) = TeamDraft::parse(&cmd) {
                return LaunchingSummary::from_team_draft(&draft, root);
            }
        } else if args.first().map(String::as_str) == Some("agents")
            && let DraftParse::Ready(draft) = LaunchDraft::parse(&cmd)
        {
            return LaunchingSummary::from_draft(&draft, root);
        }
        LaunchingSummary {
            profile: worktree_name.to_owned(),
            model: None,
            place: worktree_name.to_owned(),
            short_place: worktree_name.to_owned(),
            verb: LaunchingVerb::Launch,
        }
    }

    fn open_card_actions(&mut self) {
        if self.mode() != Mode::Cards {
            return;
        }
        let entries = self.entries();
        let Some(entry) = entries.get(self.selected) else {
            return;
        };
        let target = if let Some(row) = self.closed_entry_row(entry).cloned() {
            self.closed_action_target(row)
        } else if let Some(group_key) = entry.rowless_group.as_deref() {
            let Some(group) = self.group_by_key(group_key).cloned() else {
                return;
            };
            ActionTarget::RowlessGroup(Box::new(group))
        } else {
            let Some(card) = self.card_by_id(&entry.id).cloned() else {
                return;
            };
            self.live_action_target(card)
        };
        self.clear_notice();
        if self.has_launch_result() {
            self.launch_exec = LaunchExecState::Idle;
        }
        self.takeover = Some(BodyTakeover::CardActions(Box::new(CardActionsState::open(
            target,
            self.input_mode,
        ))));
    }

    fn handle_card_actions_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> KeyOutcome {
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) => {
                self.close_card_actions();
                KeyOutcome::Continue
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                if let Some(actions) = self.card_actions_mut() {
                    actions.selected = actions.selected.saturating_sub(1);
                }
                self.clear_notice();
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                if let Some(actions) = self.card_actions_mut() {
                    actions.selected =
                        (actions.selected + 1).min(actions.row_count().saturating_sub(1));
                }
                self.clear_notice();
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if let Some(actions) = self.card_actions_mut() {
                    actions.selected = actions.selected.saturating_sub(1);
                }
                self.clear_notice();
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                if let Some(actions) = self.card_actions_mut() {
                    actions.selected =
                        (actions.selected + 1).min(actions.row_count().saturating_sub(1));
                }
                self.clear_notice();
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_card_action()
                .unwrap_or(KeyOutcome::Continue),
            _ => KeyOutcome::Continue,
        }
    }

    fn move_card_actions_selection(&mut self, delta: isize) -> bool {
        let Some(actions) = self.card_actions_mut() else {
            return false;
        };
        let len = actions.row_count();
        if len == 0 {
            return false;
        }
        let next = actions.selected.saturating_add_signed(delta).min(len - 1);
        if next == actions.selected {
            return false;
        }
        actions.selected = next;
        self.clear_notice();
        true
    }

    fn activate_selected_card_action(&mut self) -> Option<KeyOutcome> {
        let invoke = self
            .card_actions()
            .and_then(CardActionsState::invoke_selected)?;
        match invoke {
            CardActionInvoke::SeedNew(place) => {
                self.seed_new_from_card(&place);
                Some(KeyOutcome::Continue)
            }
            CardActionInvoke::ContinueTeam(pending) => {
                self.close_takeover();
                self.clear_notice();
                Some(KeyOutcome::ResumeLaunch(Box::new(pending)))
            }
            CardActionInvoke::RunAction(_) => Some(KeyOutcome::Activate),
            CardActionInvoke::ShowAskPlan { agent_id, ask_id } => {
                Some(KeyOutcome::ShowAskPlan { agent_id, ask_id })
            }
            CardActionInvoke::Muted(text) => {
                self.set_row_notice(Notice {
                    tone: NoticeTone::Alarm,
                    text,
                });
                Some(KeyOutcome::Continue)
            }
        }
    }

    fn seed_new_from_card(&mut self, place: &CardPlace) {
        let Some(query) = place.new_query_seed() else {
            return;
        };
        if self.mode() == Mode::Cards {
            self.save_current_tab_snapshot();
        }
        self.takeover = None;
        self.field = None;
        self.revalidation = None;
        self.new_warning_ack = None;
        self.launch_exec = LaunchExecState::Idle;
        self.repeat_args = None;
        self.seeded_room_checkout = place.is_room_checkout();
        self.clear_notice();
        self.query = query;
        self.cursor = 1;
        self.selected = 0;
        self.scroll = 0;
        self.input_scroll = 0;
        self.input_mode = InputMode::Typing;
        self.preview_trigger = PreviewTrigger::QueryIdle;
        self.reset_new_draft_baseline(self.query.clone());
    }

    fn handle_output_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
        now: Option<Instant>,
    ) -> KeyOutcome {
        let Some(view) = self.output_view_mut() else {
            return KeyOutcome::Continue;
        };
        match view.handle_key(code, modifiers, page_size) {
            OutputKeyAction::Continue => KeyOutcome::Continue,
            OutputKeyAction::ClosePalette => KeyOutcome::Close,
            OutputKeyAction::CancelRunning => KeyOutcome::CancelOutput,
            OutputKeyAction::Rerun => KeyOutcome::RerunOutput,
            OutputKeyAction::Back => {
                self.close_output_back();
                KeyOutcome::Continue
            }
            OutputKeyAction::OpenForm => {
                self.close_output_to_form(now);
                KeyOutcome::Continue
            }
        }
    }

    fn close_output_back(&mut self) {
        let Some(BodyTakeover::Output(view)) = self.takeover.take() else {
            return;
        };
        if let OutputOrigin::CardActions(mut actions) = view.origin {
            let mut disappeared: Option<(String, InputMode)> = None;
            let read_error = matches!(self.room_state, RoomState::ReadError(_));
            match &actions.target {
                ActionTarget::LiveCard { card, .. } => {
                    if let Some(updated) = self.cards.iter().find(|c| c.id == card.id).cloned() {
                        let target = self.live_action_target(updated);
                        actions.update_target(target);
                    } else if !read_error {
                        disappeared = Some((card.label.clone(), actions.return_input_mode));
                    }
                }
                ActionTarget::RowlessGroup(group) => {
                    if let Some(updated) = self
                        .groups
                        .iter()
                        .find(|g| g.key == group.key && g.stands_without_rows)
                    {
                        actions
                            .update_target(ActionTarget::RowlessGroup(Box::new(updated.clone())));
                    } else if !read_error {
                        disappeared =
                            Some((format!("#{}", group.label), actions.return_input_mode));
                    }
                }
                ActionTarget::Closed { .. } => {}
            }
            if let Some((label, return_mode)) = disappeared {
                self.input_mode = return_mode;
                self.set_plain_notice(Notice {
                    tone: NoticeTone::Warn,
                    text: format!("{label} left the room"),
                });
            } else {
                self.takeover = Some(BodyTakeover::CardActions(actions));
            }
        }
    }

    fn close_output_to_form(&mut self, now: Option<Instant>) {
        let Some(BodyTakeover::Output(view)) = self.takeover.take() else {
            return;
        };
        if let OutputOrigin::Commands {
            entry: Some(cat_entry),
            form_args,
        } = view.origin
        {
            let form = build_command_form(cat_entry, &form_args, None, 4);
            if let Some(first_id) = form.field_ids().first().cloned() {
                self.open_command_field_by_id(
                    cat_entry,
                    first_id,
                    form_args,
                    self.query.clone(),
                    self.input_mode,
                    self.input_mode,
                    now,
                );
            }
        }
    }

    fn handle_plan_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> KeyOutcome {
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) => {
                self.close_plan();
                KeyOutcome::Continue
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                self.scroll_plan(-1, page_size);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                self.scroll_plan(1, page_size);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.scroll_plan(-1, page_size);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.scroll_plan(1, page_size);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.scroll_plan(-(page_size.max(1) as isize), page_size);
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.scroll_plan(page_size.max(1) as isize, page_size);
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => {
                if self.plan_view().is_some_and(PlanViewState::can_launch) {
                    KeyOutcome::Activate
                } else {
                    KeyOutcome::Continue
                }
            }
            _ => KeyOutcome::Continue,
        }
    }

    fn close_refused_takeover(&mut self) {
        let report = match self.takeover.take() {
            Some(BodyTakeover::LaunchRefused(refused)) => refused.continue_report,
            other => {
                self.takeover = other;
                None
            }
        };
        if let Some(report) = report
            && report.has_started_or_resumed()
        {
            self.open_continue_outcome(report, None);
        }
    }

    fn close_continue_outcome(&mut self) -> bool {
        if self.continue_outcome().is_none() {
            return false;
        }
        let highlighted_id = self
            .continue_outcome()
            .and_then(ContinueOutcomeState::selected_seat)
            .and_then(|seat| self.published_target_card(&seat.focus_target))
            .map(|card| card.id.clone());
        self.close_takeover();
        self.clear_notice();
        if let Some(id) = highlighted_id {
            self.card_target = Some(id.clone());
            if let Some(pos) = self.entries().iter().position(|entry| entry.id == id) {
                self.selected = pos;
            }
        }
        true
    }

    fn activate_selected_continue_outcome(&mut self) -> Option<KeyOutcome> {
        let seat = self
            .continue_outcome()
            .and_then(ContinueOutcomeState::selected_seat)
            .cloned()?;
        if !seat.is_focusable() {
            return None;
        }
        if self.published_target_pane(&seat.focus_target).is_some() {
            return Some(KeyOutcome::Activate);
        }
        if matches!(seat.kind, SeatOutcomeKind::WasLive) {
            return None;
        }
        self.set_plain_notice(Notice {
            tone: NoticeTone::Warn,
            text: format!(
                "{} is starting; try again in a moment",
                seat.display_handle()
            ),
        });
        Some(KeyOutcome::Continue)
    }

    fn handle_continue_outcome_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> KeyOutcome {
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) => {
                self.close_continue_outcome();
                KeyOutcome::Continue
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                self.move_continue_outcome(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                self.move_continue_outcome(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_continue_outcome(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_continue_outcome(1);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.move_continue_outcome(-(page_size.max(1) as isize));
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.move_continue_outcome(page_size.max(1) as isize);
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_continue_outcome()
                .unwrap_or(KeyOutcome::Continue),
            _ => KeyOutcome::Continue,
        }
    }

    fn move_refused_selection(&mut self, delta: isize) -> bool {
        let Some(refused) = self.launch_refused_mut() else {
            return false;
        };
        let len = refused.options.len();
        if len == 0 {
            return false;
        }
        let current = refused.selected_index();
        let next = current.saturating_add_signed(delta).min(len - 1);
        if next != current {
            refused.selected = refused.options.get(next).cloned();
            return true;
        }
        false
    }

    fn move_continue_outcome(&mut self, delta: isize) -> bool {
        let Some(outcome) = self.continue_outcome_mut() else {
            return false;
        };
        let len = outcome.report.seats.len();
        if len == 0 {
            return false;
        }
        let current = outcome.selected_index();
        let next = current.saturating_add_signed(delta).min(len - 1);
        if next != current {
            outcome.selected = outcome.report.seats.get(next).map(ContinueSeatOutcome::id);
            self.clear_notice();
            return true;
        }
        false
    }

    fn scroll_plan(&mut self, delta: isize, fallback_viewport: usize) -> bool {
        let Some(plan) = self.plan_view_mut() else {
            return false;
        };
        let prev = plan.scroll.offset;
        scroll_viewport_lines(
            &mut plan.scroll,
            plan.last_total_lines,
            plan.last_viewport_height,
            delta,
            fallback_viewport,
        );
        plan.scroll.offset != prev
    }

    fn handle_field_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> KeyOutcome {
        let Some(active_kind) = self.field.as_ref().map(|f| f.kind) else {
            return KeyOutcome::Continue;
        };
        if matches!(
            (code, modifiers),
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return KeyOutcome::Close;
        }
        if matches!(
            (code, modifiers),
            (KeyCode::Char('o'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return if self.can_open_plan() {
                KeyOutcome::OpenPlan
            } else {
                KeyOutcome::Continue
            };
        }
        if matches!(
            (code, modifiers),
            (KeyCode::Char('s' | 'x'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return KeyOutcome::Continue;
        }

        if active_kind.is_text() {
            return match (code, modifiers) {
                (KeyCode::Esc, _) => {
                    self.close_new_field();
                    KeyOutcome::Continue
                }
                (KeyCode::Tab, _) => {
                    self.cycle_field(true);
                    KeyOutcome::Continue
                }
                (KeyCode::BackTab, _) => {
                    self.cycle_field(false);
                    KeyOutcome::Continue
                }
                (KeyCode::Enter, _) => {
                    let entries = self.entries();
                    let blocked = self
                        .resolve_new_draft(&entries)
                        .is_none_or(|draft| draft.block.is_some());
                    if blocked {
                        return KeyOutcome::Continue;
                    }
                    self.close_new_field();
                    KeyOutcome::Continue
                }
                (KeyCode::Backspace, _) => {
                    if let Some(active) = self.field.as_mut()
                        && active.text.pop().is_some()
                    {
                        active.touched = true;
                        self.preview_trigger = PreviewTrigger::QueryIdle;
                    }
                    self.clear_transient_notice(true);
                    KeyOutcome::Continue
                }
                (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                    if let Some(active) = self.field.as_mut()
                        && !active.text.is_empty()
                    {
                        active.text.clear();
                        active.touched = true;
                        self.preview_trigger = PreviewTrigger::QueryIdle;
                    }
                    self.clear_transient_notice(true);
                    KeyOutcome::Continue
                }
                (KeyCode::Char(ch), mods)
                    if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if let Some(active) = self.field.as_mut() {
                        active.text.push(ch);
                        active.touched = true;
                        self.preview_trigger = PreviewTrigger::QueryIdle;
                    }
                    self.clear_transient_notice(true);
                    KeyOutcome::Continue
                }
                _ => KeyOutcome::Continue,
            };
        }

        match (code, modifiers) {
            (KeyCode::Up, _) => {
                self.move_picker_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) => {
                self.move_picker_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_picker_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_picker_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.move_picker_selection(-(page_size.max(1) as isize));
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.move_picker_selection(page_size.max(1) as isize);
                KeyOutcome::Continue
            }
            (KeyCode::Esc, _) => {
                match self.input_mode {
                    InputMode::Typing => self.input_mode = InputMode::Navigating,
                    InputMode::Navigating => {
                        self.close_new_field();
                    }
                }
                KeyOutcome::Continue
            }
            (KeyCode::Backspace, _) => {
                let empty_filter = self.field.as_ref().is_some_and(|f| f.text.is_empty());
                if empty_filter {
                    self.close_new_field();
                } else {
                    self.input_mode = InputMode::Typing;
                    if let Some(active) = self.field.as_mut() {
                        active.text.pop();
                        active.selected = None;
                        active.scroll = 0;
                    }
                    self.preview_trigger = PreviewTrigger::PickerHighlight;
                    self.clear_transient_notice(true);
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.input_mode = InputMode::Typing;
                if let Some(active) = self.field.as_mut() {
                    active.text.clear();
                    active.selected = None;
                    active.scroll = 0;
                }
                self.preview_trigger = PreviewTrigger::PickerHighlight;
                self.clear_transient_notice(true);
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_new_picker()
                .unwrap_or(KeyOutcome::Continue),
            (KeyCode::Tab, _) => {
                self.cycle_field(true);
                KeyOutcome::Continue
            }
            (KeyCode::BackTab, _) => {
                self.cycle_field(false);
                KeyOutcome::Continue
            }
            (KeyCode::Char(ch), mods)
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if self.input_mode == InputMode::Navigating {
                    match ch {
                        'j' => {
                            self.move_picker_selection(1);
                            return KeyOutcome::Continue;
                        }
                        'k' => {
                            self.move_picker_selection(-1);
                            return KeyOutcome::Continue;
                        }
                        _ => self.input_mode = InputMode::Typing,
                    }
                }
                if let Some(active) = self.field.as_mut() {
                    active.text.push(ch);
                    active.selected = None;
                    active.scroll = 0;
                    active.touched = true;
                }
                self.preview_trigger = PreviewTrigger::PickerHighlight;
                self.clear_transient_notice(true);
                KeyOutcome::Continue
            }
            _ => KeyOutcome::Continue,
        }
    }

    fn activate_selected_new_picker(&mut self) -> Option<KeyOutcome> {
        if self.commit_active_picker_choice() {
            let return_mode = self
                .field
                .take()
                .map_or(InputMode::Typing, |f| f.return_input_mode);
            self.input_mode = return_mode;
            Some(KeyOutcome::Continue)
        } else {
            None
        }
    }

    pub(super) fn clamp_scroll_for_text(editable_text: &str, avail_width: usize) -> usize {
        if UnicodeWidthStr::width(editable_text) <= avail_width {
            return 0;
        }
        let suffix_budget = avail_width.saturating_sub(1);
        let clusters: Vec<_> = super::ui::grapheme_clusters(editable_text).collect();
        let mut width = 0usize;
        let mut start = editable_text.chars().count();
        for (chars, cluster) in clusters.into_iter().rev() {
            let cluster_w = UnicodeWidthStr::width(cluster);
            if width + cluster_w > suffix_budget {
                break;
            }
            width += cluster_w;
            start = chars.start;
        }
        start
    }

    fn toggle_pin(&mut self) {
        let entries = self.entries();
        let Some(entry) = entries.get(self.selected) else {
            return;
        };
        let Some(row_ref) = entry.new_row else {
            return;
        };
        if matches!(row_ref, NewRowRef::Team(_)) {
            return;
        }
        let prev_row_id = entry.id.clone();
        let prev_result_row = self.has_launch_result().then(|| Some(prev_row_id.clone()));
        let Some(draft) = self.resolve_new_draft(&entries) else {
            return;
        };
        let Some(pin_key) = draft.pin_key else {
            return;
        };
        let settled_effort = (pin_key.effort().is_none()
            && draft.preview_state == PreviewViewState::Fresh)
            .then(|| draft.summary.effective_effort.unwrap_or_default());
        let Some(setup) = self.launch.ready() else {
            return;
        };
        let Some(profile) = setup.profile(pin_key.profile()) else {
            return;
        };
        let resolved_effort = setup
            .resolved_efforts
            .get(&pin_key)
            .map(String::as_str)
            .or(settled_effort.as_deref());
        let combo = recent_display(&pin_key, profile, &setup.catalog, resolved_effort)
            .combo_text(&profile.name);
        let existing_pin_idx = setup.history.pins.iter().position(|pin| {
            pin.key == pin_key || canonicalize_pin_key(&pin.key, profile, &setup.catalog) == pin_key
        });

        if let Some(pin_idx) = existing_pin_idx {
            let row = &setup.history.pins[pin_idx];
            let mut keys = Vec::with_capacity(row.member_keys.len() + 1);
            for member in &row.member_keys {
                if !keys.contains(member) {
                    keys.push(member.clone());
                }
            }
            if !keys.contains(&row.key) {
                keys.push(row.key.clone());
            }
            let kept_id = entry.id.clone();

            for key in &keys {
                if let Err(err) = rimz::launch_history::unpin(key) {
                    self.set_row_notice(Notice {
                        tone: NoticeTone::Alarm,
                        text: format!("could not unpin: {err}"),
                    });
                    return;
                }
            }
            if let Some(setup) = self.launch.ready_mut() {
                let mut row = setup.history.pins.remove(pin_idx);
                if row.stats.is_some() {
                    row.pinned = false;
                    setup.history.recents.push(row);
                    setup.history.sort_recents();
                }
            }
            for key in &keys {
                self.pending_pin_efforts.remove(key);
            }
            let updated = self.entries();
            self.selected = updated
                .iter()
                .position(|item| item.id == kept_id)
                .unwrap_or_else(|| self.selected.min(updated.len().saturating_sub(1)));
            self.clear_launch_result_if_row_changed(prev_result_row);
            if self.selected_entry_id().as_deref() != Some(prev_row_id.as_str()) {
                self.repeat_args = None;
            }
            self.set_plain_notice(Notice {
                tone: NoticeTone::Muted,
                text: format!("unpinned {combo}"),
            });
            return;
        }

        let promote_recent = setup.history.recents.iter().position(|row| {
            row.key == pin_key || canonicalize_pin_key(&row.key, profile, &setup.catalog) == pin_key
        });
        let kept_id = match (row_ref, promote_recent) {
            (NewRowRef::Recent(rec_idx), Some(promoted)) if rec_idx == promoted => {
                recent_entry_id(&pin_key)
            }
            _ => entry.id.clone(),
        };

        if let Err(err) = rimz::launch_history::pin(&pin_key) {
            self.set_row_notice(Notice {
                tone: NoticeTone::Alarm,
                text: format!("could not pin: {err}"),
            });
            return;
        }
        let mut pending_pin_request = None;
        if let Some(setup) = self.launch.ready_mut() {
            let promoted_effort = promote_recent
                .and_then(|rec_idx| setup.history.recents.get(rec_idx))
                .and_then(|row| setup.resolved_efforts.get(&row.key))
                .cloned();
            if let Some(effort) = promoted_effort.or(settled_effort) {
                setup
                    .resolved_efforts
                    .entry(pin_key.clone())
                    .or_insert(effort);
            } else if pin_key.effort().is_none()
                && !setup.resolved_efforts.contains_key(&pin_key)
                && let Some(req) = draft.preview_needed.into_iter().next()
            {
                pending_pin_request = Some((pin_key.clone(), req));
            }
            let row = if let Some(rec_idx) = promote_recent {
                let mut existing = setup.history.recents.remove(rec_idx);
                if !existing.member_keys.contains(&pin_key) {
                    existing.member_keys.push(pin_key.clone());
                }
                existing.key = pin_key;
                existing.pinned = true;
                existing
            } else {
                RecentRow {
                    key: pin_key.clone(),
                    member_keys: vec![pin_key],
                    pinned: true,
                    stats: None,
                }
            };
            setup.history.pins.push(row);
        }
        if let Some((key, req)) = pending_pin_request {
            self.pending_pin_efforts.insert(key, req);
        }
        let updated = self.entries();
        self.selected = updated
            .iter()
            .position(|item| item.id == kept_id)
            .unwrap_or_else(|| self.selected.min(updated.len().saturating_sub(1)));
        self.clear_launch_result_if_row_changed(prev_result_row);
        if self.selected_entry_id().as_deref() != Some(prev_row_id.as_str()) {
            self.repeat_args = None;
        }
        self.set_plain_notice(Notice {
            tone: NoticeTone::Muted,
            text: format!("pinned {combo}"),
        });
    }

    fn forget_selected_recent(&mut self) {
        let entries = self.entries();
        let Some(row_ref) = entries.get(self.selected).and_then(|entry| entry.new_row) else {
            return;
        };
        let Some(setup) = self.launch.ready() else {
            return;
        };
        let (is_pin, idx, row) = match row_ref {
            NewRowRef::Pin(idx) => {
                let Some(row) = setup.history.pins.get(idx) else {
                    return;
                };
                (true, idx, row)
            }
            NewRowRef::Recent(idx) => {
                let Some(row) = setup.history.recents.get(idx) else {
                    return;
                };
                (false, idx, row)
            }
            NewRowRef::Profile(_) | NewRowRef::Team(_) => return,
        };
        let Some(profile) = setup.profile(row.key.profile()) else {
            return;
        };
        let combo = setup
            .recent_display(&row.key, profile)
            .combo_text(&profile.name);
        let mut keys = Vec::with_capacity(row.member_keys.len() + 1);
        for member in &row.member_keys {
            if !keys.contains(member) {
                keys.push(member.clone());
            }
        }
        if !keys.contains(&row.key) {
            keys.push(row.key.clone());
        }

        let mut removed_pin = is_pin;
        for key in &keys {
            match rimz::launch_history::forget(key) {
                Ok(outcome) => removed_pin |= outcome.removed_pin,
                Err(err) => {
                    self.set_row_notice(Notice {
                        tone: NoticeTone::Alarm,
                        text: format!("could not forget: {err}"),
                    });
                    return;
                }
            }
        }
        if let Some(setup) = self.launch.ready_mut() {
            if is_pin {
                setup.history.pins.remove(idx);
            } else {
                setup.history.recents.remove(idx);
            }
        }
        for key in &keys {
            self.pending_pin_efforts.remove(key);
        }
        let updated_len = self.entries().len();
        self.selected = self.selected.min(updated_len.saturating_sub(1));
        self.repeat_args = None;
        if self.has_launch_result() {
            self.launch_exec = LaunchExecState::Idle;
        }
        self.set_plain_notice(Notice {
            tone: NoticeTone::Muted,
            text: if removed_pin {
                format!("forgot {combo} and removed its pin")
            } else {
                format!("forgot {combo}")
            },
        });
    }

    fn commands_cache_opt(&self) -> Option<&CommandCatalogCache> {
        if let Some(cache) = self.commands_cache.as_deref() {
            return Some(cache);
        }
        match self.catalog_load {
            CatalogLoadState::Deferred | CatalogLoadState::Loading { .. } => None,
            CatalogLoadState::Sync | CatalogLoadState::Ready => {
                Some(default_commands_cache().as_ref())
            }
        }
    }

    pub(super) fn defer_catalog_load(&mut self) {
        if self.commands_cache.is_none() && matches!(self.catalog_load, CatalogLoadState::Sync) {
            self.catalog_load = CatalogLoadState::Deferred;
        }
    }

    pub(super) fn is_catalog_deferred(&self) -> bool {
        self.commands_cache.is_none() && matches!(self.catalog_load, CatalogLoadState::Deferred)
    }

    pub(super) fn is_catalog_pending(&self) -> bool {
        self.commands_cache.is_none()
            && matches!(
                self.catalog_load,
                CatalogLoadState::Deferred | CatalogLoadState::Loading { .. }
            )
    }

    pub(super) fn show_catalog_loading_row(&self) -> bool {
        self.commands_cache.is_none()
            && matches!(
                self.catalog_load,
                CatalogLoadState::Loading { slow: true, .. }
            )
    }

    pub(super) fn begin_catalog_load(&mut self, now: Instant) -> bool {
        if self.commands_cache.is_some() || !matches!(self.catalog_load, CatalogLoadState::Deferred)
        {
            return false;
        }
        self.catalog_load = CatalogLoadState::Loading {
            started: now,
            slow: false,
        };
        false
    }

    pub(super) fn tick_catalog_loading(&mut self, now: Instant) -> bool {
        let CatalogLoadState::Loading { started, slow } = &mut self.catalog_load else {
            return false;
        };
        if *slow {
            return false;
        }
        if now.saturating_duration_since(*started) >= CATALOG_SLOW_THRESHOLD {
            *slow = true;
            return self.mode() == Mode::Commands;
        }
        false
    }

    pub(super) fn catalog_loading_deadline(&self, now: Instant) -> Option<Duration> {
        let CatalogLoadState::Loading {
            started,
            slow: false,
        } = self.catalog_load
        else {
            return None;
        };
        Some(CATALOG_SLOW_THRESHOLD.saturating_sub(now.saturating_duration_since(started)))
    }

    pub(super) fn keys_generation(&self) -> u64 {
        self.keys_generation
    }

    fn can_settle_initial_commands_selection(&self) -> bool {
        !self.is_catalog_pending() && (self.opener.is_none() || self.has_agents_rows())
    }

    pub(super) fn finish_catalog_load(
        &mut self,
        cache: Arc<CommandCatalogCache>,
        loaded_generation: u64,
    ) -> CatalogLoadApply {
        if self.commands_cache.is_none() && loaded_generation != self.keys_generation {
            return CatalogLoadApply::StaleKeymap;
        }
        let prev_selected_id = (self.mode() == Mode::Commands)
            .then(|| {
                self.entries()
                    .get(self.selected)
                    .map(|entry| entry.id.clone())
            })
            .flatten();
        if self.commands_cache.is_none() {
            self.commands_cache = Some(cache);
        }
        self.catalog_load = CatalogLoadState::Ready;
        if self.mode() != Mode::Commands {
            return CatalogLoadApply::Applied { dirty: false };
        }
        let entries = self.entries();
        if self.initial_selection_pending && self.is_commands_empty_query() {
            self.selected = initial_command_selection(&entries);
            if self.can_settle_initial_commands_selection() {
                self.initial_selection_pending = false;
            }
        } else if let Some(prev_id) = prev_selected_id {
            self.selected = entries
                .iter()
                .position(|entry| entry.id == prev_id)
                .unwrap_or_else(|| {
                    if self.is_commands_empty_query() {
                        initial_command_selection(&entries)
                    } else {
                        0
                    }
                });
        } else {
            self.selected = if self.is_commands_empty_query() {
                initial_command_selection(&entries)
            } else {
                0
            };
        }
        self.scroll = self.scroll.min(entries.len().saturating_sub(1));
        self.clear_stale_launch_failure(&entries);
        self.clear_stale_row_notice(&entries);
        CatalogLoadApply::Applied { dirty: true }
    }

    pub(super) fn fallback_catalog_load_sync(&mut self) -> bool {
        if self.commands_cache.is_some() {
            self.catalog_load = CatalogLoadState::Ready;
            return false;
        }
        let cache = Arc::new(CommandCatalogCache::build(
            self.room_keys().room_keymap.clone(),
        ));
        matches!(
            self.finish_catalog_load(cache, self.keys_generation),
            CatalogLoadApply::Applied { dirty: true }
        )
    }

    pub(super) fn ensure_commands_loaded(&mut self, now: Timestamp) -> bool {
        let prev_selected_id = (self.mode() == Mode::Commands)
            .then(|| {
                self.entries()
                    .get(self.selected)
                    .map(|entry| entry.id.clone())
            })
            .flatten();
        let mut changed = false;
        if !self.is_catalog_pending() {
            changed |= self.ensure_room_keymap_loaded();
            if self.commands_cache.is_none() {
                let room_keymap = self.room_keys().room_keymap.clone();
                self.commands_cache = Some(Arc::new(CommandCatalogCache::build(room_keymap)));
                self.catalog_load = CatalogLoadState::Ready;
                changed = true;
            }
        }
        if matches!(self.settings, SettingsState::Unloaded) {
            self.settings = SettingsState::load_from_disk();
            changed = true;
        }
        if matches!(self.command_history, CommandHistoryState::Unloaded) {
            self.command_history = CommandHistoryState::load_from_disk(now);
            changed = true;
        }
        if changed && self.mode() == Mode::Commands {
            let entries = self.entries();
            if self.initial_selection_pending && self.is_commands_empty_query() {
                self.selected = initial_command_selection(&entries);
                if self.can_settle_initial_commands_selection() {
                    self.initial_selection_pending = false;
                }
            } else if let Some(prev_id) = prev_selected_id
                && let Some(pos) = entries.iter().position(|entry| entry.id == prev_id)
            {
                self.selected = pos;
            } else {
                self.selected = if self.is_commands_empty_query() {
                    initial_command_selection(&entries)
                } else {
                    0
                };
            }
        }
        changed
    }

    pub(super) fn room_keys(&mut self) -> Arc<KeysData> {
        Arc::clone(self.keys_data.get_or_insert_with(|| {
            Arc::new(KeysData::from_machine(
                &MachineConfig::load_settings_lenient(),
            ))
        }))
    }

    pub(super) fn ensure_room_keymap_loaded(&mut self) -> bool {
        if self.keys_data.is_some() {
            return false;
        }
        self.room_keys();
        true
    }

    pub(super) fn ensure_keys_loaded(&mut self) -> bool {
        let mut changed = self.ensure_room_keymap_loaded();
        if matches!(self.settings, SettingsState::Unloaded) {
            self.settings = SettingsState::load_from_disk();
            changed = true;
        }
        changed
    }

    fn open_setting_picker(&mut self, setting: &'static QuickSetting, return_mode: Mode) {
        let current = self.settings.value_of(setting.key);
        let picker = SettingPickerState::open(setting, current, return_mode, self.input_mode);
        self.setting_picker = Some(picker);
        self.input_mode = InputMode::Typing;
        self.clear_transient_notice(false);
    }

    fn move_setting_picker_selection(&mut self, delta: isize) -> bool {
        let Some(view) = self.resolve_setting_picker() else {
            return false;
        };
        let count = view.rows.len();
        if count == 0 {
            return false;
        }
        let next = view.selected.saturating_add_signed(delta).min(count - 1);
        if next != view.selected
            && let Some(row) = view.rows.get(next)
            && let Some(picker) = self.setting_picker.as_mut()
        {
            picker.selected = Some(row.value.clone());
            self.clear_transient_notice(false);
            return true;
        }
        false
    }

    fn activate_selected_setting_picker(&mut self) -> Option<KeyOutcome> {
        let active = self.setting_picker.clone()?;
        let view = self.resolve_setting_picker()?;
        let row = view.selected_row()?;
        if row.is_current {
            self.setting_picker = None;
            self.input_mode = active.return_input_mode;
            self.set_plain_notice(Notice {
                tone: NoticeTone::Muted,
                text: "unchanged".to_owned(),
            });
            return Some(KeyOutcome::Continue);
        }
        let is_unset =
            row.value.is_default && row.value.argv.get(1).map(String::as_str) == Some("unset");
        Some(KeyOutcome::RunSettingWrite {
            setting: active.setting,
            argv: row.value.argv.clone(),
            display_value: row.value.display.clone(),
            is_unset,
        })
    }

    fn handle_setting_picker_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> KeyOutcome {
        let Some(active) = self.setting_picker.clone() else {
            return KeyOutcome::Continue;
        };
        if matches!(
            (code, modifiers),
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return KeyOutcome::Close;
        }
        match (code, modifiers) {
            (KeyCode::Up, _) => {
                self.move_setting_picker_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) => {
                self.move_setting_picker_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_setting_picker_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_setting_picker_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.move_setting_picker_selection(-(page_size.max(1) as isize));
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.move_setting_picker_selection(page_size.max(1) as isize);
                KeyOutcome::Continue
            }
            (KeyCode::Esc, _) => {
                match self.input_mode {
                    InputMode::Typing => self.input_mode = InputMode::Navigating,
                    InputMode::Navigating => {
                        self.close_setting_picker();
                    }
                }
                KeyOutcome::Continue
            }
            (KeyCode::Backspace, _) => {
                if active.filter.is_empty() {
                    self.close_setting_picker();
                } else {
                    self.input_mode = InputMode::Typing;
                    if let Some(picker) = self.setting_picker.as_mut() {
                        picker.filter.pop();
                        picker.selected = None;
                        picker.scroll = 0;
                    }
                    self.clear_transient_notice(false);
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.input_mode = InputMode::Typing;
                if let Some(picker) = self.setting_picker.as_mut() {
                    picker.filter.clear();
                    picker.selected = None;
                    picker.scroll = 0;
                }
                self.clear_transient_notice(false);
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_setting_picker()
                .unwrap_or(KeyOutcome::Continue),
            (KeyCode::Char(ch), mods)
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if self.input_mode == InputMode::Navigating {
                    match ch {
                        'j' => {
                            self.move_setting_picker_selection(1);
                        }
                        'k' => {
                            self.move_setting_picker_selection(-1);
                        }
                        'g' => {
                            if let Some(view) = self.resolve_setting_picker()
                                && let Some(first) = view.rows.first()
                                && let Some(picker) = self.setting_picker.as_mut()
                            {
                                picker.selected = Some(first.value.clone());
                                picker.scroll = 0;
                            }
                            self.clear_transient_notice(false);
                        }
                        'G' => {
                            if let Some(view) = self.resolve_setting_picker()
                                && let Some(last) = view.rows.last()
                                && let Some(picker) = self.setting_picker.as_mut()
                            {
                                picker.selected = Some(last.value.clone());
                            }
                            self.clear_transient_notice(false);
                        }
                        '/' => {
                            self.input_mode = InputMode::Typing;
                            return KeyOutcome::Continue;
                        }
                        _ => {
                            self.input_mode = InputMode::Typing;
                        }
                    }
                    if self.input_mode == InputMode::Navigating {
                        return KeyOutcome::Continue;
                    }
                }
                if let Some(picker) = self.setting_picker.as_mut() {
                    picker.filter.push(ch);
                    picker.selected = None;
                    picker.scroll = 0;
                }
                self.clear_transient_notice(false);
                KeyOutcome::Continue
            }
            _ => KeyOutcome::Continue,
        }
    }

    #[cfg(test)]
    pub(super) fn with_settings(&mut self, values: Vec<(&'static QuickSetting, CurrentValue)>) {
        self.settings = SettingsState::from_values(values);
    }

    #[cfg(test)]
    pub(super) fn with_keys_data(&mut self, data: KeysData) {
        self.keys_data = Some(Arc::new(data));
        self.keys_generation = self.keys_generation.wrapping_add(1);
    }

    #[cfg(test)]
    pub(super) fn with_pending_reload(&mut self, pending: bool) {
        self.in_session_pending_reload = pending;
        if !pending {
            self.in_session_reload_after = None;
        }
    }

    #[cfg(test)]
    pub(super) fn with_room_keys_record(&mut self, record: Option<RoomKeysRecord>) {
        self.room_keys_record = record;
        self.room_keys_read_at = self.now;
        if self.room_keys_record.is_some() {
            self.in_session_pending_reload = false;
        }
    }

    fn room_keys_as_of_ms(&self, now: Timestamp) -> u64 {
        let now_ms = unix_ms(now);
        unix_ms(self.room_keys_read_at)
            .max(now_ms.saturating_sub(KEYS_RECORD_REREAD_MS))
            .min(now_ms)
    }

    fn room_keys_state_at(&self, now: Timestamp) -> Option<RoomKeysState> {
        let record = self.room_keys_record.as_ref()?;
        let data = self.keys_data.as_deref()?;
        Some(record.state(data.room_fingerprint(), self.room_keys_as_of_ms(now)))
    }

    pub(super) fn pending_keys_state(&self) -> PendingKeysState {
        if let Some(record) = self.room_keys_record.as_ref()
            && let Some(data) = self.keys_data.as_deref()
        {
            let attempt =
                match record.state(data.room_fingerprint(), self.room_keys_as_of_ms(self.now)) {
                    RoomKeysState::Bound => return PendingKeysState::Clean,
                    RoomKeysState::JustSent { .. } => return PendingKeysState::JustSent,
                    RoomKeysState::Pending => KeysAttempt::Unsent,
                    RoomKeysState::NotTaken { sent_at_ms } => KeysAttempt::NotTaken {
                        tried_at: sent_at_ms
                            .and_then(|ms| i64::try_from(ms).ok())
                            .and_then(|ms| Timestamp::from_millisecond(ms).ok()),
                    },
                };
            let saved = &data.room_keymap;
            let after_setting = self.in_session_reload_after.unwrap_or(
                if record.applied.room_style != saved.room_style() {
                    "room.style"
                } else {
                    "keys.keymap"
                },
            );
            return PendingKeysState::RecordMismatch {
                room_label: record.applied.label(),
                saved_label: saved.label(),
                after_setting,
                attempt,
            };
        }
        if self.in_session_pending_reload {
            PendingKeysState::InSession {
                after_setting: self.in_session_reload_after,
            }
        } else {
            PendingKeysState::Clean
        }
    }

    pub(super) fn room_keys_reread_in(
        &self,
        last_read: Timestamp,
        now: Timestamp,
    ) -> Option<Duration> {
        let Some(RoomKeysState::JustSent { lapses_at_ms, .. }) = self.room_keys_state_at(now)
        else {
            return None;
        };
        let last_ms = unix_ms(last_read);
        let mut due_ms = last_ms.saturating_add(KEYS_RECORD_REREAD_MS);
        if last_ms < lapses_at_ms {
            due_ms = due_ms.min(lapses_at_ms);
        }
        Some(Duration::from_millis(due_ms.saturating_sub(unix_ms(now))))
    }

    pub(super) fn room_keys_lapse_deadline(&self, now: Timestamp) -> Option<Duration> {
        let Some(RoomKeysState::JustSent { lapses_at_ms, .. }) = self.room_keys_state_at(now)
        else {
            return None;
        };
        Some(Duration::from_millis(
            lapses_at_ms
                .saturating_add(KEYS_RECORD_REREAD_MS)
                .saturating_sub(unix_ms(now)),
        ))
    }

    pub(super) fn is_pending_reload(&self) -> bool {
        matches!(
            self.pending_keys_state(),
            PendingKeysState::InSession { .. } | PendingKeysState::RecordMismatch { .. }
        )
    }

    fn pending_reload_after_setting(&self) -> Option<&'static str> {
        match self.pending_keys_state() {
            PendingKeysState::Clean | PendingKeysState::JustSent => None,
            PendingKeysState::InSession { after_setting } => after_setting,
            PendingKeysState::RecordMismatch { after_setting, .. } => Some(after_setting),
        }
    }

    fn pending_reload_notice(&self) -> Option<Notice> {
        let (tone, text) = match self.pending_keys_state() {
            PendingKeysState::Clean => return None,
            PendingKeysState::JustSent => (NoticeTone::Muted, TAKING_KEYS_NOTICE.to_owned()),
            PendingKeysState::RecordMismatch {
                attempt: KeysAttempt::NotTaken { .. },
                ..
            } => (
                NoticeTone::Warn,
                format!("{NOT_TAKEN_NOTICE}{NOT_TAKEN_TAIL}"),
            ),
            PendingKeysState::InSession { .. }
            | PendingKeysState::RecordMismatch {
                attempt: KeysAttempt::Unsent,
                ..
            } => (NoticeTone::Warn, PENDING_RELOAD_NOTICE.to_owned()),
        };
        Some(Notice { tone, text })
    }

    fn select_reload_row(&mut self) {
        let entries = self.entries();
        if self.mode() == Mode::Commands {
            if let Some(idx) = entries
                .iter()
                .position(|entry| entry.id == "setting:reload")
            {
                self.selected = idx;
            }
        } else if self.mode() == Mode::Keys {
            self.selected = 0;
            self.scroll = 0;
        }
    }

    fn finish_reload_run(&mut self, succeeded: bool) {
        if succeeded {
            self.in_session_pending_reload = false;
            self.in_session_reload_after = None;
        }
        self.room_keys_reload_needed = true;
        if !self.closed {
            self.keep_selected_row(|state| {
                if !matches!(state.settings, SettingsState::Unloaded) {
                    state.settings.reload_from_disk();
                }
                state.reload_saved_keys();
                true
            });
        }
    }

    fn reload_saved_keys(&mut self) {
        if self.settings.is_in_memory() {
            return;
        }
        let next = KeysData::from_machine(&MachineConfig::reload_settings_lenient());
        if self.keys_data.as_deref().map(KeysData::room_fingerprint)
            != Some(next.room_fingerprint())
        {
            if self.commands_cache.is_some() {
                self.commands_cache = Some(Arc::new(CommandCatalogCache::build(
                    next.room_keymap.clone(),
                )));
                self.catalog_load = CatalogLoadState::Ready;
            }
            self.keys_generation = self.keys_generation.wrapping_add(1);
        }
        self.keys_data = Some(Arc::new(next));
    }

    pub(super) fn apply_room_keys_record(
        &mut self,
        record: Option<RoomKeysRecord>,
        read_at: Timestamp,
    ) -> bool {
        self.update_room_keys(|state| {
            state.room_keys_record = record;
            state.room_keys_read_at = read_at;
            if state.room_keys_record.is_some() {
                state.in_session_pending_reload = false;
            }
        })
    }

    fn tick_room_keys(&mut self, now: Timestamp) -> bool {
        let old_now = self.now;
        if self.room_keys_state_at(now) != self.room_keys_state_at(old_now) {
            return self.update_room_keys(|state| state.now = now);
        }
        self.now = now;
        matches!(self.mode(), Mode::Keys | Mode::Commands)
            && matches!(
                self.pending_keys_state(),
                PendingKeysState::RecordMismatch {
                    attempt: KeysAttempt::NotTaken { tried_at: Some(tried) },
                    ..
                } if format_details_ago(tried, old_now) != format_details_ago(tried, now)
            )
    }

    fn update_room_keys(&mut self, change: impl FnOnce(&mut Self)) -> bool {
        let prev_state = self.pending_keys_state();
        self.keep_selected_row(|state| {
            change(state);
            state.pending_keys_state() != prev_state
        })
    }

    fn keep_selected_row(&mut self, change: impl FnOnce(&mut Self) -> bool) -> bool {
        let mode = self.mode();
        let prev_selected_id = matches!(mode, Mode::Keys | Mode::Commands)
            .then(|| self.selected_entry_id())
            .flatten();
        if !change(self) || !matches!(mode, Mode::Keys | Mode::Commands) {
            return false;
        }
        let entries = self.entries();
        let keep_top = mode == Mode::Keys && self.selected == 0;
        if !keep_top
            && let Some(prev_id) = prev_selected_id
            && let Some(pos) = entries.iter().position(|entry| entry.id == prev_id)
        {
            self.selected = pos;
        } else if mode == Mode::Commands && self.is_commands_empty_query() {
            self.selected = initial_command_selection(&entries);
        } else {
            self.selected = self.selected.min(entries.len().saturating_sub(1));
        }
        self.scroll = if keep_top {
            0
        } else {
            self.scroll.min(entries.len().saturating_sub(1))
        };
        true
    }

    #[cfg(test)]
    pub(super) fn open_setting_picker_for_test(&mut self, key: &str) {
        if let Some(setting) = setting_by_key(key) {
            let mode = self.mode();
            self.open_setting_picker(setting, mode);
        }
    }

    #[cfg(test)]
    pub(super) fn with_command_keymap(&mut self, keymap: RoomKeymap) {
        self.commands_cache = Some(Arc::new(CommandCatalogCache::build(keymap)));
        self.catalog_load = CatalogLoadState::Ready;
    }

    #[cfg(test)]
    pub(super) fn with_command_history(&mut self, uses: Vec<rimz::command_history::CommandUse>) {
        self.command_history = CommandHistoryState::Loaded {
            uses,
            in_memory_only: true,
        };
        if self.is_commands_empty_query() {
            let entries = self.entries();
            self.selected = initial_command_selection(&entries);
            if self.can_settle_initial_commands_selection() {
                self.initial_selection_pending = false;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn with_command_history_error(&mut self, path: PathBuf) {
        self.command_history = CommandHistoryState::Unreadable {
            path,
            noticed: false,
        };
    }

    #[cfg(test)]
    pub(super) fn set_command_completer_state(&mut self, state: CompleterLoadState) {
        if let Some(field) = self.command_field.as_mut() {
            if matches!(state, CompleterLoadState::Failed(_)) {
                field.force_text_fallback = true;
                self.input_mode = InputMode::Typing;
            }
            field.completer_state = state;
        }
    }

    pub(super) fn command_field(&self) -> Option<&CommandFieldState> {
        self.command_field.as_ref()
    }

    pub(super) fn command_field_mut(&mut self) -> Option<&mut CommandFieldState> {
        self.command_field.as_mut()
    }

    fn clear_command_field_pending(&mut self) {
        self.command_completer_pending = None;
        self.worktree_verdict_pending = None;
    }

    pub(super) fn is_worktree_command_field_open(&self) -> bool {
        self.command_field
            .as_ref()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Worktree { .. }))
    }

    pub(super) fn take_pending_command_completer(&mut self) -> Option<(u64, CompleterId)> {
        self.command_completer_pending.take()
    }

    pub(super) fn take_pending_worktree_verdicts(&mut self) -> Option<u64> {
        let req_id = self.worktree_verdict_pending.take()?;
        self.command_field
            .as_ref()
            .is_some_and(|field| {
                field.request_id == req_id
                    && matches!(field.kind, CommandPickerKind::Worktree { .. })
            })
            .then_some(req_id)
    }

    pub(super) fn apply_worktree_verdicts(&mut self, result: WorktreeVerdictResult) -> bool {
        let Some(field) = self.command_field.as_ref() else {
            return false;
        };
        if field.request_id != result.request_id
            || !matches!(field.kind, CommandPickerKind::Worktree { .. })
        {
            return false;
        }
        let before_selected = if matches!(field.completer_state, CompleterLoadState::Ready(_)) {
            let view = self.resolve_command_picker_view(field);
            view.selected_row().map(|row| (view.selected, row.id()))
        } else {
            None
        };
        let new_verdicts = match result.outcome {
            Ok(verdicts) => WorktreeVerdictState::Ready(verdicts),
            Err(_) => WorktreeVerdictState::Failed,
        };
        if let Some(field) = self.command_field.as_mut() {
            field.worktree_verdicts = new_verdicts;
            if let Some((_, ref before_id)) = before_selected
                && field.selected.as_ref() != Some(before_id)
            {
                field.selected = Some(before_id.clone());
            }
        }
        if let Some((before_idx, _)) = before_selected
            && let Some(field) = self.command_field.as_ref()
        {
            let after_idx = self.resolve_command_picker_view(field).selected;
            if let Some(field) = self.command_field.as_mut() {
                if after_idx > before_idx {
                    field.scroll = field.scroll.saturating_add(after_idx - before_idx);
                } else if after_idx < before_idx {
                    field.scroll = field.scroll.saturating_sub(before_idx - after_idx);
                }
            }
        }
        true
    }

    #[cfg(test)]
    pub(super) fn set_worktree_verdicts(
        &mut self,
        verdicts: std::collections::BTreeMap<String, rimz::worktree::WorktreeStateWord>,
    ) {
        if let Some(field) = self.command_field.as_mut() {
            field.worktree_verdicts = WorktreeVerdictState::Ready(verdicts);
        }
    }

    pub(super) fn apply_command_completer_result(
        &mut self,
        result: CommandCompleterResult,
    ) -> bool {
        let Some(field) = self.command_field.as_mut() else {
            return false;
        };
        if field.request_id != result.request_id {
            return false;
        }
        match result.outcome {
            Ok(candidates) => {
                field.completer_state = CompleterLoadState::Ready(candidates);
                field.selected = None;
                field.scroll = 0;
            }
            Err(err) => {
                field.completer_state = CompleterLoadState::Failed(err);
                field.force_text_fallback = true;
                self.input_mode = InputMode::Typing;
            }
        }
        if let Some(checked_id) = self.checked_command_picker_id()
            && let Some(field) = self.command_field.as_mut()
        {
            field.selected = Some(checked_id);
        }
        true
    }

    pub(super) fn tick_command_completer(&mut self, now: Instant) -> bool {
        self.command_field
            .as_mut()
            .is_some_and(|field| field.tick_slow(now))
    }

    pub(super) fn command_completer_deadline(&self, now: Instant) -> Option<Duration> {
        let field = self.command_field.as_ref()?;
        if let CompleterLoadState::Loading {
            started,
            slow: false,
        } = field.completer_state
        {
            let show_at = started.checked_add(COMPLETER_SLOW_THRESHOLD).unwrap_or(now);
            return Some(show_at.saturating_duration_since(now));
        }
        None
    }

    pub(super) fn is_commands_typed_query(&self) -> bool {
        self.mode() == Mode::Commands
            && !self.query.strip_prefix('>').unwrap_or("").trim().is_empty()
    }

    pub(super) fn is_commands_empty_query(&self) -> bool {
        self.mode() == Mode::Commands && !self.is_commands_typed_query()
    }

    pub(super) fn resolve_command_view(
        &self,
        entries: &[Entry],
    ) -> (
        Option<ParsedCommandLine>,
        Option<CommandFormView>,
        Option<CommandPickerView>,
    ) {
        if self.mode() != Mode::Commands {
            return (None, None, None);
        }
        let target_id = self
            .command_target()
            .and_then(|target| target.card().map(|c| c.id.clone()));
        if let Some(field) = self.command_field.as_ref() {
            let base_form =
                build_command_form(field.entry, &field.base_args, Some(&field.field_id), 4);
            let picker = build_command_picker_view(
                field,
                &self.cards,
                &self.groups,
                target_id.as_deref(),
                &base_form.hidden_options,
            );
            let preview_args = preview_args_for_field(field, &picker);
            let parsed = parse_command_argv(field.entry, &preview_args, &self.session, true, false);
            let form = build_command_form(field.entry, &preview_args, Some(&field.field_id), 4);
            return (Some(parsed), Some(form), Some(picker));
        }
        let Some(entry) = entries.get(self.selected) else {
            return (None, None, None);
        };
        if entry.continue_launch.is_some() {
            return (None, None, None);
        }
        let Some(row) = entry.command_row.as_deref() else {
            return (None, None, None);
        };
        let Some(cat_entry) = row.entry else {
            return (None, None, None);
        };
        let include_session = row.group != CommandGroup::Target;
        let parsed = if row.command_line_mode {
            let raw = self.query.strip_prefix('>').unwrap_or("");
            parse_command_line(raw, &self.session).unwrap_or_else(|| {
                parse_command_argv(cat_entry, &row.base_args, &self.session, true, false)
            })
        } else {
            parse_command_argv(
                cat_entry,
                &row.base_args,
                &self.session,
                include_session,
                false,
            )
        };
        let form = row
            .has_visible_args()
            .then(|| build_command_form(cat_entry, &parsed.display_args, None, 4));
        (Some(parsed), form, None)
    }

    pub(super) fn finish_output_view_run(&mut self) {
        let Some(view) = self.output_view() else {
            return;
        };
        if view.command_path == "reload" {
            let succeeded = matches!(
                view.status,
                super::output::OutputStatus::Exited { code: Some(0), .. }
            );
            self.finish_reload_run(succeeded);
        }
    }

    pub(super) fn selected_key_exec(&self) -> Option<(CommandExec, Option<Vec<String>>)> {
        if self.mode() != Mode::Keys || self.takeover.is_some() {
            return None;
        }
        let entries = self.entries();
        let entry = entries.get(self.selected)?;
        let row = entry.key_row.as_deref()?;
        match &row.kind {
            KeyRowKind::ReloadRow => Some((
                CommandExec::Act(vec!["reload".to_owned()]),
                Some(vec!["reload".to_owned()]),
            )),
            KeyRowKind::RimzCommand { argv } | KeyRowKind::CustomRun { argv } => {
                let args = super::keys::key_rimz_args_with_session(
                    argv,
                    &self.session,
                    self.opener.as_ref(),
                );
                let stripped = super::commands::strip_room_flags_owned(argv);
                if let Some(class) = super::keys::classify_stripped_key_argv(&stripped, true) {
                    let exec = if class.run == RunKind::OpenNew {
                        CommandExec::OpenNew {
                            seed_query: seed_new_query_for_args(&stripped),
                            prefer_team: is_teams_launch_args(&stripped),
                        }
                    } else {
                        CommandExec::from_run_kind(class.run, args)
                    };
                    let history_args = exec.records_history().then(|| argv.clone());
                    Some((exec, history_args))
                } else {
                    Some((CommandExec::Act(args), None))
                }
            }
            _ => None,
        }
    }

    pub(super) fn selected_command_exec(&self) -> Option<CommandExec> {
        if self.mode() != Mode::Commands || self.takeover.is_some() {
            return None;
        }
        let entries = self.entries();
        let entry = entries.get(self.selected)?;
        if entry.continue_launch.is_some() {
            return None;
        }
        let (parsed, _, _) = self.resolve_command_view(&entries);
        if let Some(parsed) = parsed {
            let args = parsed.runnable_args()?;
            if parsed.effective_run == RunKind::OpenNew {
                return Some(CommandExec::OpenNew {
                    seed_query: seed_new_query_for_args(&parsed.display_args),
                    prefer_team: is_teams_launch_args(&parsed.display_args),
                });
            }
            return Some(CommandExec::from_run_kind(parsed.effective_run, args));
        }
        let row = entry.command_row.as_deref()?;
        if matches!(row.kind, CommandRowKind::Setting(_)) {
            return None;
        }
        if row.run == RunKind::OpenNew {
            return Some(CommandExec::OpenNew {
                seed_query: seed_new_query_for_args(&row.base_args),
                prefer_team: is_teams_launch_args(&row.base_args),
            });
        }
        if row.missing_required.is_some() {
            return None;
        }
        let args = if row.group == CommandGroup::Target {
            row.base_args.clone()
        } else {
            command_args_with_session(row.entry, &row.base_args, &self.session)
        };
        let run = row
            .entry
            .map_or(row.run, |cat| effective_run_for_args(cat, &row.base_args));
        Some(CommandExec::from_run_kind(run, args))
    }

    pub(super) fn open_new_from_commands(&mut self, seed_query: String, prefer_team: bool) {
        if self.mode() == Mode::Commands {
            self.save_current_tab_snapshot();
        }
        let front_cursor = seed_query
            .strip_prefix('+')
            .and_then(options_without_profile)
            .is_some();
        let baseline = seed_query.clone();
        self.set_query(seed_query);
        self.reset_new_draft_baseline(baseline);
        if front_cursor {
            self.cursor = 1.min(self.query.len());
        }
        self.prefer_team_on_new = prefer_team;
        self.select_first_team_if_preferred();
    }

    fn select_first_team_if_preferred(&mut self) {
        if !self.prefer_team_on_new
            || self.mode() != Mode::New
            || !matches!(self.launch, LaunchDataState::Ready(_))
        {
            return;
        }
        let entries = self.entries();
        if let Some(pos) = entries
            .iter()
            .position(|entry| matches!(entry.new_row, Some(NewRowRef::Team(_))))
        {
            self.selected = pos;
        }
    }

    pub(super) fn selected_is_continue_launch(&self) -> bool {
        self.entries()
            .get(self.selected)
            .is_some_and(|entry| entry.continue_launch.is_some())
    }

    pub(super) fn record_command_run(&mut self, args: &[String], now: Timestamp) {
        let target = self.command_target();
        let target_addr = target.as_ref().and_then(target_address_for_history);
        let skip_disk = matches!(
            self.command_history,
            CommandHistoryState::Loaded {
                in_memory_only: true,
                ..
            } | CommandHistoryState::Unreadable { .. }
        );
        if skip_disk {
            return;
        }
        let prev = (self.mode() == Mode::Commands).then(|| {
            let entries = self.entries();
            entries.get(self.selected).map(|entry| {
                let base_args = entry
                    .command_row
                    .as_deref()
                    .map(|row| row.base_args.clone());
                (entry.id.clone(), base_args)
            })
        });
        let _ = record_palette_command(args, target_addr.as_deref(), now);
        self.command_history = CommandHistoryState::load_from_disk(now);
        if let Some(Some((prev_id, prev_base_args))) = prev {
            let entries = self.entries();
            let restored = entries
                .iter()
                .position(|entry| entry.id == prev_id)
                .or_else(|| {
                    let prev_base = prev_base_args.as_deref()?;
                    entries.iter().position(|entry| {
                        entry
                            .command_row
                            .as_deref()
                            .is_some_and(|row| row.base_args.as_slice() == prev_base)
                    })
                });
            if let Some(pos) = restored {
                self.selected = pos;
            } else {
                self.selected = self.selected.min(entries.len().saturating_sub(1));
            }
            self.scroll = self.scroll.min(entries.len().saturating_sub(1));
        }
    }

    fn resolve_command_picker_view(&self, active: &CommandFieldState) -> CommandPickerView {
        let base_form =
            build_command_form(active.entry, &active.base_args, Some(&active.field_id), 4);
        let target_id = self
            .command_target()
            .and_then(|target| target.card().map(|c| c.id.clone()));
        build_command_picker_view(
            active,
            &self.cards,
            &self.groups,
            target_id.as_deref(),
            &base_form.hidden_options,
        )
    }

    fn checked_command_picker_id(&self) -> Option<CommandPickerOptionId> {
        let field = self.command_field.as_ref()?;
        let picker = self.resolve_command_picker_view(field);
        picker
            .rows
            .iter()
            .find(|opt| opt.checked)
            .or_else(|| picker.rows.first())
            .map(super::command_form::CommandPickerOption::id)
    }

    fn command_row_base_args(&self, row: &CommandRowData) -> Vec<String> {
        if row.command_line_mode {
            let raw = self.query.strip_prefix('>').unwrap_or("");
            parse_command_line(raw, &self.session)
                .map(|parsed| parsed.display_args)
                .unwrap_or_else(|| row.base_args.clone())
        } else {
            row.base_args.clone()
        }
    }

    fn open_command_field_from_list(&mut self, forward: bool, now: Option<Instant>) {
        let entries = self.entries();
        let Some(entry) = entries.get(self.selected) else {
            return;
        };
        if entry.continue_launch.is_some() {
            return;
        }
        let Some(row) = entry.command_row.as_deref() else {
            return;
        };
        let Some(cat_entry) = row.entry else {
            return;
        };
        if !row.has_visible_args() {
            return;
        }
        let base_args = self.command_row_base_args(row);
        let form = build_command_form(cat_entry, &base_args, None, 4);
        let ids = form.field_ids();
        let chosen = if forward {
            ids.first().cloned()
        } else {
            ids.last().cloned()
        };
        let Some(field_id) = chosen else {
            return;
        };
        self.open_command_field_by_id(
            cat_entry,
            field_id,
            base_args,
            self.query.clone(),
            self.input_mode,
            self.input_mode,
            now,
        );
    }

    fn open_command_missing_required(
        &mut self,
        entry: &'static crate::cli::catalog::CatalogEntry,
        base_args: Vec<String>,
        arg_id: &str,
        now: Option<Instant>,
    ) {
        self.open_command_field_by_id(
            entry,
            CommandFormFieldId::Arg(arg_id.to_owned()),
            base_args,
            self.query.clone(),
            self.input_mode,
            InputMode::Typing,
            now,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "opens a command argument field with its catalog entry, argv, query, and return mode"
    )]
    fn open_command_field_by_id(
        &mut self,
        entry: &'static crate::cli::catalog::CatalogEntry,
        field_id: CommandFormFieldId,
        base_args: Vec<String>,
        original_query: String,
        return_input_mode: InputMode,
        target_input_mode: InputMode,
        now: Option<Instant>,
    ) {
        let mut field = CommandFieldState::open(
            entry,
            field_id,
            base_args,
            original_query,
            return_input_mode,
        );
        if let Some(completer) = field.completer_id() {
            self.command_completer_seq = self.command_completer_seq.wrapping_add(1).max(1);
            let req_id = self.command_completer_seq;
            field.request_id = req_id;
            field.completer_state = CompleterLoadState::Loading {
                started: now.unwrap_or_else(Instant::now),
                slow: false,
            };
            self.command_completer_pending = Some((req_id, completer));
            self.worktree_verdict_pending =
                matches!(field.kind, CommandPickerKind::Worktree { .. }).then_some(req_id);
        } else {
            self.clear_command_field_pending();
        }
        let is_text = field.is_text_editor();
        self.command_field = Some(field);
        if !is_text
            && let Some(checked_id) = self.checked_command_picker_id()
            && let Some(active) = self.command_field.as_mut()
        {
            active.selected = Some(checked_id);
        }
        self.input_mode = if is_text {
            InputMode::Typing
        } else {
            target_input_mode
        };
        self.clear_transient_notice(false);
    }

    fn commit_command_args_to_query(&mut self, entry: &CatalogEntry, args: &[String]) {
        let new_query = format_command_query(entry, args);
        if new_query == self.query {
            return;
        }
        self.cursor = new_query.len();
        self.query = new_query;
        self.selected = 0;
        self.scroll = 0;
        self.input_scroll = 0;
        self.initial_selection_pending = false;
        self.clear_transient_notice(false);
    }

    fn move_command_picker_selection(&mut self, delta: isize) -> bool {
        let Some(field) = self.command_field.as_ref() else {
            return false;
        };
        let picker = self.resolve_command_picker_view(field);
        let count = picker.rows.len();
        if count == 0 {
            return false;
        }
        let next = picker.selected.saturating_add_signed(delta).min(count - 1);
        if next != picker.selected
            && let Some(opt) = picker.rows.get(next)
            && let Some(active) = self.command_field.as_mut()
        {
            active.selected = Some(opt.id());
            active.touched = true;
            self.clear_transient_notice(false);
            return true;
        }
        false
    }

    fn activate_selected_command_picker(&mut self, now: Option<Instant>) -> Option<KeyOutcome> {
        let active = self.command_field.clone()?;
        if matches!(active.kind, CommandPickerKind::Flags) {
            self.command_field = None;
            self.clear_command_field_pending();
            self.input_mode = active.return_input_mode;
            return Some(KeyOutcome::Continue);
        }
        let picker = self.resolve_command_picker_view(&active);
        let opt = picker.selected_row()?;
        if matches!(active.kind, CommandPickerKind::MoreOptions) {
            let arg_id = opt.value.clone();
            self.open_command_field_by_id(
                active.entry,
                CommandFormFieldId::Arg(arg_id),
                active.base_args,
                active.original_query,
                active.return_input_mode,
                InputMode::Typing,
                now,
            );
            return Some(KeyOutcome::Continue);
        }
        if opt.is_new_worktree {
            if let Some(field) = self.command_field.as_mut() {
                field.editing_new_worktree = true;
                field.text.clear();
                field.touched = false;
            }
            self.input_mode = InputMode::Typing;
            return Some(KeyOutcome::Continue);
        }
        let updated = preview_args_for_field(&active, &picker);
        self.commit_command_args_to_query(active.entry, &updated);
        self.command_field = None;
        self.clear_command_field_pending();
        self.input_mode = active.return_input_mode;
        Some(KeyOutcome::Continue)
    }

    fn commit_active_command_field(&mut self, active: &CommandFieldState) -> Vec<String> {
        if active.is_text_editor() {
            if active.touched {
                let updated = match text_edit_for_field(active) {
                    Some(edit) => rewrite_command_argv(active.entry, &active.base_args, &edit),
                    None => active.base_args.clone(),
                };
                self.commit_command_args_to_query(active.entry, &updated);
                updated
            } else {
                active.base_args.clone()
            }
        } else if matches!(active.kind, CommandPickerKind::Flags) {
            if active.touched {
                self.commit_command_args_to_query(active.entry, &active.base_args);
            }
            active.base_args.clone()
        } else if matches!(active.kind, CommandPickerKind::MoreOptions) {
            active.base_args.clone()
        } else if active.touched {
            let picker = self.resolve_command_picker_view(active);
            let updated = preview_args_for_field(active, &picker);
            self.commit_command_args_to_query(active.entry, &updated);
            updated
        } else {
            active.base_args.clone()
        }
    }

    fn cycle_command_field(&mut self, forward: bool, now: Option<Instant>) {
        let Some(active) = self.command_field.clone() else {
            return;
        };
        let next_args = self.commit_active_command_field(&active);

        let form = build_command_form(active.entry, &next_args, Some(&active.field_id), 4);
        let ids = form.field_ids();
        if ids.is_empty() {
            self.command_field = None;
            self.clear_command_field_pending();
            self.input_mode = active.return_input_mode;
            return;
        }
        let current_pos = ids
            .iter()
            .position(|id| *id == active.field_id)
            .unwrap_or(0);
        let next_pos = if forward {
            (current_pos + 1) % ids.len()
        } else {
            (current_pos + ids.len() - 1) % ids.len()
        };
        let next_id = ids[next_pos].clone();
        let next_mode = if active.is_text_editor() {
            active.return_input_mode
        } else {
            self.input_mode
        };
        self.open_command_field_by_id(
            active.entry,
            next_id,
            next_args,
            active.original_query,
            active.return_input_mode,
            next_mode,
            now,
        );
    }

    fn handle_command_field_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
        now: Option<Instant>,
    ) -> KeyOutcome {
        let Some(active) = self.command_field.clone() else {
            return KeyOutcome::Continue;
        };
        if matches!(
            (code, modifiers),
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL)
        ) {
            return KeyOutcome::Close;
        }

        if active.is_text_editor() {
            return match (code, modifiers) {
                (KeyCode::Esc, _) => {
                    if active.editing_new_worktree {
                        if let Some(field) = self.command_field.as_mut() {
                            field.editing_new_worktree = false;
                            field.text.clear();
                            field.selected = None;
                            field.scroll = 0;
                            field.touched = false;
                        }
                        self.input_mode = InputMode::Typing;
                        return KeyOutcome::Continue;
                    }
                    self.close_command_field(false);
                    KeyOutcome::Continue
                }
                (KeyCode::Tab, _) => {
                    self.cycle_command_field(true, now);
                    KeyOutcome::Continue
                }
                (KeyCode::BackTab, _) => {
                    self.cycle_command_field(false, now);
                    KeyOutcome::Continue
                }
                (KeyCode::Enter, _) => {
                    if active.touched
                        && let Some(edit) = text_edit_for_field(&active)
                    {
                        let updated = rewrite_command_argv(active.entry, &active.base_args, &edit);
                        self.commit_command_args_to_query(active.entry, &updated);
                    }
                    self.command_field = None;
                    self.clear_command_field_pending();
                    self.input_mode = active.return_input_mode;
                    KeyOutcome::Continue
                }
                (KeyCode::Backspace, _) => {
                    if let Some(field) = self.command_field.as_mut()
                        && field.text.pop().is_some()
                    {
                        field.touched = true;
                    }
                    self.clear_transient_notice(false);
                    KeyOutcome::Continue
                }
                (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                    if let Some(field) = self.command_field.as_mut()
                        && !field.text.is_empty()
                    {
                        field.text.clear();
                        field.touched = true;
                    }
                    self.clear_transient_notice(false);
                    KeyOutcome::Continue
                }
                (KeyCode::Char(ch), mods)
                    if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if let Some(field) = self.command_field.as_mut() {
                        field.text.push(ch);
                        field.touched = true;
                    }
                    self.clear_transient_notice(false);
                    KeyOutcome::Continue
                }
                _ => KeyOutcome::Continue,
            };
        }

        if matches!(active.kind, CommandPickerKind::Flags)
            && code == KeyCode::Char(' ')
            && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            let base_form =
                build_command_form(active.entry, &active.base_args, Some(&active.field_id), 4);
            let target_id = self
                .command_target()
                .and_then(|target| target.card().map(|c| c.id.clone()));
            let picker = build_command_picker_view(
                &active,
                &self.cards,
                &self.groups,
                target_id.as_deref(),
                &base_form.hidden_options,
            );
            if let Some(opt) = picker.selected_row() {
                let updated = rewrite_command_argv(
                    active.entry,
                    &active.base_args,
                    &CommandArgEdit::ToggleFlag {
                        arg_id: opt.value.clone(),
                    },
                );
                if let Some(field) = self.command_field.as_mut() {
                    field.base_args = updated.clone();
                    field.touched = true;
                }
                self.commit_command_args_to_query(active.entry, &updated);
            }
            return KeyOutcome::Continue;
        }

        match (code, modifiers) {
            (KeyCode::Up, _) => {
                self.move_command_picker_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) => {
                self.move_command_picker_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_command_picker_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n' | 'j'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_command_picker_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.move_command_picker_selection(-(page_size.max(1) as isize));
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.move_command_picker_selection(page_size.max(1) as isize);
                KeyOutcome::Continue
            }
            (KeyCode::Esc, _) => {
                match self.input_mode {
                    InputMode::Typing => self.input_mode = InputMode::Navigating,
                    InputMode::Navigating => {
                        self.close_command_field(true);
                    }
                }
                KeyOutcome::Continue
            }
            (KeyCode::Backspace, _) => {
                if active.text.is_empty() {
                    self.close_command_field(true);
                } else {
                    self.input_mode = InputMode::Typing;
                    if let Some(field) = self.command_field.as_mut() {
                        field.text.pop();
                        field.selected = None;
                        field.scroll = 0;
                    }
                    self.clear_transient_notice(false);
                }
                KeyOutcome::Continue
            }
            (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.input_mode = InputMode::Typing;
                if let Some(field) = self.command_field.as_mut() {
                    field.text.clear();
                    field.selected = None;
                    field.scroll = 0;
                }
                self.clear_transient_notice(false);
                KeyOutcome::Continue
            }
            (KeyCode::Tab, _) => {
                self.cycle_command_field(true, now);
                KeyOutcome::Continue
            }
            (KeyCode::BackTab, _) => {
                self.cycle_command_field(false, now);
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => self
                .activate_selected_command_picker(now)
                .unwrap_or(KeyOutcome::Continue),
            (KeyCode::Char(ch), mods)
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if self.input_mode == InputMode::Navigating {
                    match ch {
                        'j' => {
                            self.move_command_picker_selection(1);
                        }
                        'k' => {
                            self.move_command_picker_selection(-1);
                        }
                        '/' => self.input_mode = InputMode::Typing,
                        other => {
                            self.input_mode = InputMode::Typing;
                            if let Some(field) = self.command_field.as_mut() {
                                field.text.push(other);
                                field.selected = None;
                                field.scroll = 0;
                                field.touched = true;
                            }
                            self.clear_transient_notice(false);
                        }
                    }
                } else {
                    if let Some(field) = self.command_field.as_mut() {
                        field.text.push(ch);
                        field.selected = None;
                        field.scroll = 0;
                        field.touched = true;
                    }
                    self.clear_transient_notice(false);
                }
                KeyOutcome::Continue
            }
            _ => KeyOutcome::Continue,
        }
    }

    fn forget_selected_command_recent(&mut self) {
        let entries = self.entries();
        let Some(entry) = entries.get(self.selected) else {
            return;
        };
        let Some(row) = entry.command_row.as_deref() else {
            return;
        };
        let Some(history_argv) = row.recent_history_argv() else {
            return;
        };
        let argv = history_argv.to_vec();
        let display = row.path_display.clone();
        match self.command_history.forget(&argv) {
            Ok(true) => {
                let updated = self.entries();
                if updated.is_empty() {
                    self.selected = 0;
                } else {
                    self.selected = self.selected.min(updated.len() - 1);
                }
                self.set_plain_notice(Notice {
                    tone: NoticeTone::Muted,
                    text: format!("forgot {display}"),
                });
            }
            Ok(false) => {}
            Err(err) => {
                self.set_row_notice(Notice {
                    tone: NoticeTone::Alarm,
                    text: format!("could not forget command: {err}"),
                });
            }
        }
    }

    fn handle_esc(&mut self) -> KeyOutcome {
        if self.is_direct_esc_close() {
            return KeyOutcome::Close;
        }
        match self.input_mode {
            InputMode::Typing => {
                self.input_mode = InputMode::Navigating;
                KeyOutcome::Continue
            }
            InputMode::Navigating => KeyOutcome::Close,
        }
    }

    fn clear_field(&mut self) {
        self.input_mode = InputMode::Typing;
        let prefix = self.mode().prefix().to_owned();
        if self.query != prefix {
            self.set_query(prefix);
        }
    }

    pub(super) fn active_notice_with_draft_and_picker(
        &self,
        draft: Option<&NewDraftView>,
        picker: Option<&PickerView>,
        command_parsed: Option<&ParsedCommandLine>,
        large: bool,
    ) -> Option<Notice> {
        if let Some(ask) = self.launch_ask() {
            return Some(ask.notice());
        }
        if let RoomKeyState::Outside(text) = &self.room_key {
            return Some(Notice {
                tone: NoticeTone::Muted,
                text: text.clone(),
            });
        }
        if let Some(view) = self.output_view() {
            return view.start_error_notice();
        }
        if self.is_launching()
            || self.is_checking()
            || self.is_act_running()
            || self.plan_view().is_some()
        {
            return None;
        }
        if let Some(refused) = self.launch_refused() {
            return Some(refused.notice());
        }
        if let Some(notice) = picker.and_then(|view| view.notice.as_ref()) {
            return Some(notice.clone());
        }
        if self.mode() == Mode::Commands
            && let Some(err) = command_parsed.and_then(|parsed| parsed.status.error_notice())
        {
            return Some(Notice {
                tone: NoticeTone::Warn,
                text: err,
            });
        }
        if self.mode() == Mode::New
            && let Some(block) = draft.and_then(|view| view.block.as_ref())
        {
            return match block {
                DraftBlock::Error { notice, .. } => Some(Notice {
                    tone: NoticeTone::Alarm,
                    text: notice.clone(),
                }),
                DraftBlock::Pending { .. } => None,
            };
        }
        if self.mode() == Mode::New
            && let Some(short) =
                self.new_warning_ack_for(draft.and_then(|view| view.preview_key.as_ref()))
        {
            return Some(Notice {
                tone: NoticeTone::Warn,
                text: format!("new since you looked: {short}"),
            });
        }
        if let Some(notice) = &self.notice {
            return Some(notice.clone());
        }
        if let Some(failure) = self.launch_failure() {
            return Some(Notice {
                tone: NoticeTone::Alarm,
                text: failure.notice.clone(),
            });
        }
        if let Some(report) = self.continue_result()
            && let Some(notice) = continue_report_notice(report)
        {
            return Some(notice);
        }
        if self.mode() == Mode::Commands
            && let Some(text) = self.command_history.unreadable_notice()
        {
            return Some(Notice {
                tone: NoticeTone::Warn,
                text,
            });
        }
        if self.mode() == Mode::New
            && matches!(self.launch_exec, LaunchExecState::Idle)
            && let Some(text) = &self.history_load_notice
        {
            return Some(Notice {
                tone: NoticeTone::Warn,
                text: text.clone(),
            });
        }
        if matches!(self.launch_exec, LaunchExecState::Idle)
            && let Some(notice) = &self.prompt_history_notice
        {
            return Some(notice.clone());
        }
        if self.mode() == Mode::New
            && let Some(warning) = draft.and_then(|view| view.warning.as_ref())
        {
            return Some(Notice {
                tone: NoticeTone::Warn,
                text: warning.clone(),
            });
        }
        if let Some(notice) = self.kept_draft_offer_notice() {
            return Some(notice);
        }
        if self.mode() == Mode::Commands
            && let RoomState::ReadError(error) = &self.room_state
        {
            return Some(Notice {
                tone: NoticeTone::Alarm,
                text: error.clone(),
            });
        }
        if self.mode() == Mode::Keys && self.setting_picker.is_none() && self.takeover.is_none() {
            if let Some(notice) = self.pending_reload_notice() {
                return Some(notice);
            }
            if let Some(text) = format_resolver_notice(&self.keys_data().resolver_notices) {
                return Some(Notice {
                    tone: NoticeTone::Warn,
                    text,
                });
            }
        }
        if self.mode() == Mode::Commands
            && large
            && self.setting_picker.is_none()
            && self.command_field.is_none()
            && self.takeover.is_none()
            && let Some(notice) = self.pending_reload_notice()
        {
            return Some(notice);
        }
        None
    }

    #[cfg(test)]
    pub(super) fn active_notice(&self) -> Option<Notice> {
        let entries = match self.mode() {
            Mode::New | Mode::Commands => Some(self.entries()),
            Mode::Cards | Mode::Keys => None,
        };
        let (draft, picker) = match (self.mode(), entries.as_deref()) {
            (Mode::New, Some(list)) => self.resolve_new_draft_and_picker(list),
            _ => (None, None),
        };
        let command_parsed = match (self.mode(), entries.as_deref()) {
            (Mode::Commands, Some(list)) => self.resolve_command_view(list).0,
            _ => None,
        };
        self.active_notice_with_draft_and_picker(
            draft.as_ref(),
            picker.as_ref(),
            command_parsed.as_ref(),
            true,
        )
    }

    pub(super) fn list_message_for(
        &self,
        entries_empty: bool,
        picker: Option<&PickerView>,
    ) -> Option<ListMessage> {
        if self.setting_picker.is_some() || self.command_field.is_some() {
            return None;
        }
        if let Some(picker) = picker {
            return picker.empty_message.map(|text| ListMessage {
                tone: ListMessageTone::Muted,
                text: text.to_owned(),
            });
        }
        match self.mode() {
            Mode::Cards => match &self.room_state {
                RoomState::Unpublished => Some(ListMessage {
                    tone: ListMessageTone::Warn,
                    text: "no sidebar has published this room yet; run `rimz sidebar repair`"
                        .to_owned(),
                }),
                RoomState::ReadError(error) => Some(ListMessage {
                    tone: ListMessageTone::Alarm,
                    text: error.clone(),
                }),
                RoomState::Published => {
                    if !self.has_live_agents_rows() {
                        if self.query.trim().is_empty() && self.has_closed_section_visible() {
                            return None;
                        }
                        if !self.has_closed_rows() {
                            if !self.query.trim().is_empty()
                                && self.worktree_scope_query().is_none()
                                && matches!(self.closed_state, ClosedState::Loading)
                            {
                                return Some(ListMessage {
                                    tone: ListMessageTone::Muted,
                                    text: "no matching card; still reading closed agents…"
                                        .to_owned(),
                                });
                            }
                            return Some(ListMessage {
                                tone: ListMessageTone::Muted,
                                text: "no cards yet".to_owned(),
                            });
                        }
                    }
                    if entries_empty {
                        Some(ListMessage {
                            tone: ListMessageTone::Muted,
                            text: if self.worktree_scope_query().is_some() {
                                "no matching worktree"
                            } else if matches!(self.closed_state, ClosedState::Loading) {
                                "no matching card; still reading closed agents…"
                            } else {
                                "no matching card"
                            }
                            .to_owned(),
                        })
                    } else {
                        None
                    }
                }
            },
            Mode::Commands => {
                if !entries_empty {
                    None
                } else if self.show_catalog_loading_row() {
                    Some(ListMessage {
                        tone: ListMessageTone::Muted,
                        text: "reading commands…".to_owned(),
                    })
                } else if self.is_catalog_pending() {
                    None
                } else {
                    Some(ListMessage {
                        tone: ListMessageTone::Muted,
                        text: "no matching command".to_owned(),
                    })
                }
            }
            Mode::Keys => entries_empty.then(|| ListMessage {
                tone: ListMessageTone::Muted,
                text: "no matching key".to_owned(),
            }),
            Mode::New => match &self.launch {
                LaunchDataState::Loading { slow: false } => None,
                LaunchDataState::Loading { slow: true } => Some(ListMessage {
                    tone: ListMessageTone::Muted,
                    text: "loading profiles…".to_owned(),
                }),
                LaunchDataState::NoLiveRoom(message) => Some(ListMessage {
                    tone: ListMessageTone::Warn,
                    text: message.clone(),
                }),
                LaunchDataState::ConfigError(message) => Some(ListMessage {
                    tone: ListMessageTone::Alarm,
                    text: message.clone(),
                }),
                LaunchDataState::Ready(setup) => {
                    if !entries_empty {
                        None
                    } else {
                        let raw = self.query.strip_prefix('+').unwrap_or("");
                        let (filter, _) = split_new_query(raw);
                        if filter.is_empty()
                            && setup.teams.is_empty()
                            && setup.teams_load_notice.is_some()
                        {
                            return None;
                        }
                        let suggestion = (!filter.is_empty())
                            .then(|| {
                                let needle = filter
                                    .split_once('#')
                                    .filter(|(base, _)| !base.is_empty())
                                    .map_or(filter, |(base, _)| base);
                                suggest_name(
                                    needle,
                                    setup
                                        .profiles
                                        .iter()
                                        .map(|profile| profile.name.as_str())
                                        .chain(setup.teams.iter().map(|team| team.name.as_str())),
                                )
                            })
                            .flatten();
                        let text = match suggestion {
                            Some(name) => format!("no matching profile; did you mean {name}?"),
                            None => "no matching profile".to_owned(),
                        };
                        Some(ListMessage {
                            tone: ListMessageTone::Muted,
                            text,
                        })
                    }
                }
            },
        }
    }

    #[cfg(test)]
    pub(super) fn list_message(&self) -> Option<ListMessage> {
        self.list_message_for(self.entries().is_empty(), None)
    }

    pub(super) fn clamped_scroll(
        scroll: usize,
        total_rows: usize,
        selected_row: Option<usize>,
        viewport_height: usize,
    ) -> usize {
        if viewport_height == 0 || total_rows == 0 {
            return 0;
        }
        let max_scroll = total_rows.saturating_sub(viewport_height);
        let mut scroll = scroll.min(max_scroll);
        if let Some(selected_row) = selected_row {
            if selected_row < scroll {
                scroll = selected_row;
            } else if selected_row >= scroll + viewport_height {
                scroll = selected_row + 1 - viewport_height;
            }
            scroll = scroll.min(max_scroll);
        }
        scroll
    }

    #[cfg(test)]
    pub(super) fn clamp_scroll(
        &mut self,
        total_rows: usize,
        selected_row: Option<usize>,
        viewport_height: usize,
    ) {
        self.scroll = Self::clamped_scroll(self.scroll, total_rows, selected_row, viewport_height);
    }

    /// Clamps `input_scroll` (character index into `editable_text`) so the cursor at the end stays
    /// visible within `avail_width` display columns (including the leading `…` when scrolled).
    pub(super) fn clamp_input_scroll(&mut self, editable_text: &str, avail_width: usize) {
        self.input_scroll = Self::clamp_scroll_for_text(editable_text, avail_width);
    }

    fn refused_footer_command(
        &self,
        refused: &LaunchRefusedState,
        entries: &[Entry],
    ) -> FooterCommand {
        match refused.selected_option() {
            Some(RefusalOption::Back) | None => FooterCommand {
                text: "nothing to run".to_owned(),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            },
            Some(RefusalOption::Resume { args, .. }) => {
                let action = Action {
                    args: args.clone(),
                    effect: Effect::Launch,
                };
                FooterCommand::from_action(&action, true)
            }
            Some(RefusalOption::RetryFresh {
                name,
                fallback_args,
            }) => {
                if self.mode() == Mode::New
                    && let (Some(setup), Some(selected), Some(opener_place)) = (
                        self.launch.ready(),
                        self.selected_new_row(entries),
                        self.opener_place_option(),
                    )
                {
                    let raw = self.query.strip_prefix('+').unwrap_or("");
                    let retry_raw = if matches!(selected, SelectedNewRow::Team(_)) {
                        add_existing_to_team_query(raw, name)
                    } else {
                        add_existing_to_query(raw, name)
                    };
                    let (retry_filter, retry_rest) = split_new_query(&retry_raw);
                    let retry_draft = self.resolve_draft_for_row(
                        setup,
                        &selected,
                        &opener_place,
                        (retry_filter, retry_rest),
                        None,
                        false,
                    );
                    if retry_draft.action.is_some() {
                        return retry_draft.footer;
                    }
                }
                FooterCommand {
                    text: format!("$ {}", command_line(fallback_args)),
                    prompt: None,
                    muted_suffix: None,
                    enabled: true,
                }
            }
        }
    }

    pub(super) fn footer_display_with_draft(
        &self,
        entries: &[Entry],
        draft: Option<&NewDraftView>,
        command_parsed: Option<&ParsedCommandLine>,
    ) -> FooterCommand {
        if let Some(ask) = self.launch_ask() {
            return ask.footer.clone();
        }
        if let Some(refused) = self.launch_refused() {
            return self.refused_footer_command(refused, entries);
        }
        if let Some(outcome) = self.continue_outcome() {
            if let Some(seat) = outcome.selected_seat()
                && seat.is_focusable()
            {
                if let Some(pane) = self.published_target_pane(&seat.focus_target) {
                    return FooterCommand::from_action(&focus_pane_action(pane), true);
                }
                return FooterCommand {
                    text: "starting…".to_owned(),
                    prompt: None,
                    muted_suffix: None,
                    enabled: false,
                };
            }
            return FooterCommand {
                text: "nothing to run".to_owned(),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            };
        }
        if let Some(view) = self.output_view() {
            if view.status.is_static() {
                return FooterCommand {
                    text: "full plan from transcript".to_owned(),
                    prompt: None,
                    muted_suffix: None,
                    enabled: false,
                };
            }
            return FooterCommand {
                text: format!("$ {}", command_line(&view.args)),
                prompt: None,
                muted_suffix: None,
                enabled: view.status.is_exited(),
            };
        }
        if let Some(actions) = self.card_actions() {
            return actions.footer_command();
        }
        if let Some(plan) = self.plan_view() {
            return match plan.target.launch.single_args() {
                Some(args) => FooterCommand::from_action(
                    &Action {
                        args: args.to_vec(),
                        effect: Effect::Launch,
                    },
                    plan.can_launch(),
                ),
                None => FooterCommand {
                    text: "nothing to run".to_owned(),
                    prompt: None,
                    muted_suffix: None,
                    enabled: false,
                },
            };
        }
        if self.prompt_history().is_some() && self.selected_prompt_history_entry().is_none() {
            return FooterCommand {
                text: "nothing to run".to_owned(),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            };
        }
        if let Some(view) = self.resolve_setting_picker() {
            return match view.selected_row() {
                Some(row) => FooterCommand {
                    text: format!("$ {}", command_line(&row.value.argv)),
                    prompt: None,
                    muted_suffix: None,
                    enabled: true,
                },
                None => FooterCommand {
                    text: "nothing to run".to_owned(),
                    prompt: None,
                    muted_suffix: None,
                    enabled: false,
                },
            };
        }
        if self.mode() == Mode::New {
            match &self.launch {
                LaunchDataState::Loading { .. }
                | LaunchDataState::NoLiveRoom(_)
                | LaunchDataState::ConfigError(_) => {
                    return FooterCommand {
                        text: "nothing to run".to_owned(),
                        prompt: None,
                        muted_suffix: None,
                        enabled: false,
                    };
                }
                LaunchDataState::Ready(_) => {
                    return draft.map_or_else(
                        || FooterCommand {
                            text: "nothing to run".to_owned(),
                            prompt: None,
                            muted_suffix: None,
                            enabled: false,
                        },
                        |view| view.footer.clone(),
                    );
                }
            }
        }
        if self.mode() == Mode::Commands {
            if let Some(parsed) = command_parsed {
                return parsed.footer_command();
            }
            if let Some(entry) = entries.get(self.selected) {
                if let Some(pending) = entry.continue_launch.as_deref() {
                    let text = pending
                        .continue_plan()
                        .and_then(|plan| plan.steps.first())
                        .map(|step| format!("$ {}", command_line(&step.resume_args)))
                        .unwrap_or_else(|| format!("$ rimz {}", entry.label));
                    return FooterCommand {
                        text,
                        prompt: None,
                        muted_suffix: entry.command_muted_suffix.clone(),
                        enabled: true,
                    };
                }
                if let Some(row) = entry.command_row.as_deref() {
                    if let CommandRowKind::Setting(setting) = row.kind {
                        return FooterCommand {
                            text: setting_row_footer(setting),
                            prompt: None,
                            muted_suffix: None,
                            enabled: false,
                        };
                    }
                    if matches!(row.kind, CommandRowKind::Reload) {
                        return FooterCommand {
                            text: "$ rimz reload".to_owned(),
                            prompt: None,
                            muted_suffix: None,
                            enabled: true,
                        };
                    }
                    if row.run == RunKind::OpenNew {
                        return FooterCommand {
                            text: "opens New with this launch".to_owned(),
                            prompt: None,
                            muted_suffix: None,
                            enabled: false,
                        };
                    }
                    if row.run == RunKind::OpenKeys {
                        return FooterCommand {
                            text: "opens the Keys tab".to_owned(),
                            prompt: None,
                            muted_suffix: None,
                            enabled: false,
                        };
                    }
                    let full_args =
                        command_args_with_session(row.entry, &row.base_args, &self.session);
                    return FooterCommand {
                        text: format!("$ {}", command_line(&full_args)),
                        prompt: None,
                        muted_suffix: entry.command_muted_suffix.clone(),
                        enabled: row.missing_required.is_none(),
                    };
                }
            }
            return FooterCommand {
                text: if self.is_catalog_pending() {
                    String::new()
                } else {
                    "nothing to run".to_owned()
                },
                prompt: None,
                muted_suffix: None,
                enabled: false,
            };
        }
        if self.mode() == Mode::Keys {
            return entries
                .get(self.selected)
                .and_then(|entry| entry.key_row.as_deref())
                .map(|row| row.footer_command(&self.session, self.opener.as_ref()))
                .unwrap_or_else(|| FooterCommand {
                    text: "nothing to run".to_owned(),
                    prompt: None,
                    muted_suffix: None,
                    enabled: false,
                });
        }
        if self.mode() == Mode::Cards
            && let Some(entry) = entries.get(self.selected)
            && let Some(row) = self.closed_entry_row(entry)
        {
            return FooterCommand::from_action(&row.reopen_action(), row.mute().is_none());
        }
        if self.mode() == Mode::Cards
            && let Some(group_key) = entries
                .get(self.selected)
                .and_then(|entry| entry.rowless_group.as_deref())
            && let Some(group) = self.group_by_key(group_key)
        {
            return FooterCommand {
                text: format!("opens New in {}", group.label),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            };
        }
        if let Some(entry) = entries.get(self.selected) {
            if let Some(pending) = entry.continue_launch.as_deref() {
                let text = pending
                    .continue_plan()
                    .and_then(|plan| plan.steps.first())
                    .map(|step| format!("$ {}", command_line(&step.resume_args)))
                    .unwrap_or_else(|| format!("$ rimz {}", entry.label));
                return FooterCommand {
                    text,
                    prompt: None,
                    muted_suffix: entry.command_muted_suffix.clone(),
                    enabled: true,
                };
            }
            if let Some(action) = entry.action.as_ref() {
                return FooterCommand::from_action(action, true);
            }
        }
        FooterCommand {
            text: "nothing to run".to_owned(),
            prompt: None,
            muted_suffix: None,
            enabled: false,
        }
    }

    #[cfg(test)]
    pub(super) fn footer_display(&self) -> FooterCommand {
        let entries = self.entries();
        let draft = (self.mode() == Mode::New)
            .then(|| self.resolve_new_draft(&entries))
            .flatten();
        let command_parsed = (self.mode() == Mode::Commands)
            .then(|| self.resolve_command_view(&entries).0)
            .flatten();
        self.footer_display_with_draft(&entries, draft.as_ref(), command_parsed.as_ref())
    }

    #[cfg(test)]
    pub(super) fn footer_command(&self) -> (String, bool) {
        let display = self.footer_display();
        (display.text, display.enabled)
    }

    fn selected_entry_id(&self) -> Option<String> {
        self.entries()
            .get(self.selected)
            .map(|entry| entry.id.clone())
    }

    fn clear_launch_result_if_row_changed(&mut self, prev_row: Option<Option<String>>) {
        if let Some(prev_row) = prev_row
            && (self.mode() != Mode::New || self.selected_entry_id() != prev_row)
        {
            self.launch_exec = LaunchExecState::Idle;
        }
    }

    fn typed_model_override_for(
        &self,
        profile_name: &str,
        raw_query: &str,
    ) -> (Option<String>, Option<ModelTier>) {
        let (_, rest) = split_new_query(raw_query);
        let rest_trimmed = rest.trim();
        if rest_trimmed.is_empty() {
            return (None, None);
        }
        let parse_input = format!("{profile_name} {rest_trimmed}");
        let parsed = match self.draft_parser.as_ref() {
            Some(parser) => parser(&parse_input),
            None => LaunchDraft::parse(&parse_input),
        };
        match parsed {
            DraftParse::Ready(draft) => {
                let slots = draft.slots();
                (slots.model.map(str::to_owned), slots.tier)
            }
            DraftParse::Pending(_) | DraftParse::Error(_) => (None, None),
        }
    }

    fn move_replaced_recent_to_profile(&mut self, new_raw: &str, raw_edit: std::ops::Range<usize>) {
        if !edit_touches_model_or_tier_flag(new_raw, raw_edit) {
            return;
        }
        let Some(setup) = self.launch.ready() else {
            return;
        };
        let entries = self.launch_entries(new_raw);
        let Some(NewRowRef::Recent(recent_idx)) =
            entries.get(self.selected).and_then(|entry| entry.new_row)
        else {
            return;
        };
        let Some(row) = setup.history.recents.get(recent_idx) else {
            return;
        };
        let Some((profile_idx, profile)) = setup
            .profiles
            .iter()
            .enumerate()
            .find(|(_, profile)| profile.name == row.key.profile())
        else {
            return;
        };
        let new_override = self.typed_model_override_for(&profile.name, new_raw);
        if new_override == (None, None) {
            return;
        }
        if !typed_override_replaces_recent_model(
            &row.key,
            profile,
            &setup.catalog,
            new_override.0.as_deref(),
            new_override.1,
        ) {
            return;
        }
        if let Some(target_idx) = entries
            .iter()
            .position(|entry| entry.new_row == Some(NewRowRef::Profile(profile_idx)))
        {
            self.selected = target_idx;
        }
    }

    fn apply_query_edit(&mut self, query: String, cursor: usize, source: QueryEditSource) {
        let prev_result_row = self.has_launch_result().then(|| self.selected_entry_id());
        let old_mode = self.mode();
        let old_filter = (old_mode == Mode::New).then(|| {
            let raw = self.query.strip_prefix('+').unwrap_or("");
            split_new_query(raw).0.to_owned()
        });
        let new_mode = Mode::from_query(&query);
        let new_raw =
            (new_mode == Mode::New).then(|| query.strip_prefix('+').unwrap_or("").to_owned());
        let same_new_filter = old_mode == Mode::New
            && new_mode == Mode::New
            && old_filter.as_deref() == new_raw.as_deref().map(|raw| split_new_query(raw).0);
        self.query = query;
        self.cursor = cursor.min(self.query.len());
        self.command_field = None;
        self.clear_command_field_pending();
        self.setting_picker = None;
        self.initial_selection_pending = false;
        if old_mode != Mode::New && new_mode == Mode::New {
            self.reset_new_draft_baseline("+");
        }
        if !same_new_filter {
            self.selected = if self.is_commands_empty_query() {
                initial_command_selection(&self.entries())
            } else {
                0
            };
            self.scroll = 0;
        }
        self.prefer_team_on_new = false;
        if let QueryEditSource::Typed(edit) = source
            && let Some(raw) = new_raw.as_deref()
        {
            let raw_edit = edit.start.saturating_sub(1)..edit.end.saturating_sub(1);
            self.move_replaced_recent_to_profile(raw, raw_edit);
        }
        self.input_scroll = 0;
        self.preview_trigger = PreviewTrigger::QueryIdle;
        self.clear_transient_notice(old_mode == Mode::New);
        self.repeat_args = None;
        if new_mode != Mode::New {
            self.seeded_room_checkout = false;
        }
        self.clear_launch_result_if_row_changed(prev_result_row);
        if old_mode != Mode::Keys && new_mode == Mode::Keys {
            self.check_watched_config_files();
        }
    }

    pub(super) fn type_char(&mut self, character: char) {
        if self.query == ">" && matches!(character, '?' | '+') {
            let query = character.to_string();
            let end = query.len();
            self.apply_query_edit(query, end, QueryEditSource::Typed(0..end));
            return;
        }
        let mut query = self.query.clone();
        let pos = self.cursor.min(query.len());
        query.insert(pos, character);
        let end = pos + character.len_utf8();
        self.apply_query_edit(query, end, QueryEditSource::Typed(pos..end));
    }

    pub(super) fn backspace(&mut self) {
        if self.query.is_empty() {
            return;
        }
        let pos = self.cursor.min(self.query.len());
        let prefix_len = self.mode().prefix().len();
        if pos == prefix_len && self.query.len() > prefix_len {
            return;
        }
        let Some(prev) = self.query[..pos].char_indices().next_back().map(|(i, _)| i) else {
            return;
        };
        let mut query = self.query.clone();
        query.drain(prev..pos);
        self.apply_query_edit(query, prev, QueryEditSource::Typed(prev..prev));
    }

    pub(super) fn split_opener(&self) -> Option<&PaneId> {
        self.opener
            .as_ref()
            .filter(|pane| pane.mux() == self.mux && !self.sidebar_panes.contains(pane))
    }

    pub(super) fn opener_split_label(&self) -> Option<String> {
        let opener = self.split_opener()?;
        Some(
            self.cards
                .iter()
                .find(|card| card.pane.as_ref() == Some(opener))
                .map_or_else(
                    || "your pane".to_owned(),
                    |card| {
                        if card.agent {
                            card.target.clone()
                        } else {
                            card.label.clone()
                        }
                    },
                ),
        )
    }

    pub(super) fn current_checkout(&self) -> Option<PathBuf> {
        let opener = self.opener.as_ref()?;
        self.cards
            .iter()
            .find(|card| card.pane.as_ref() == Some(opener))
            .and_then(|card| card.checkout.clone())
    }

    fn launch_entries(&self, raw_query: &str) -> Vec<Entry> {
        const UNFILTERED_RECENT_LIMIT: usize = 5;

        let Some(setup) = self.launch.ready() else {
            return Vec::new();
        };
        let (filter, _rest) = split_new_query(raw_query);

        let recent_entry = |row_ref: NewRowRef,
                            section: NewSection,
                            row: &RecentRow,
                            profile: &Profile,
                            display: RecentDisplay,
                            highlight: Option<MatchHighlight>| Entry {
            id: recent_entry_id(&row.key),
            label: display.combo_text(&profile.name),
            #[cfg(test)]
            meta: display.provider.clone(),
            #[cfg(test)]
            detail: profile.description.clone(),
            group: None,
            new_row: Some(row_ref),
            new_section: Some(section),
            recent_display: Some(display),
            rowless_group: None,
            closed_session: None,
            command_muted_suffix: None,
            continue_launch: None,
            highlight,
            action: None,
            command_row: None,
            key_row: None,
        };
        let profile_entry = |idx: usize,
                             section: NewSection,
                             profile: &Profile,
                             highlight: Option<MatchHighlight>| Entry {
            id: format!("profile:{}", profile.name),
            label: profile.name.clone(),
            #[cfg(test)]
            meta: profile.display_model(&setup.catalog).into_owned(),
            #[cfg(test)]
            detail: profile.description.clone(),
            group: None,
            new_row: Some(NewRowRef::Profile(idx)),
            new_section: Some(section),
            recent_display: None,
            rowless_group: None,
            closed_session: None,
            command_muted_suffix: None,
            continue_launch: None,
            highlight,
            action: None,
            command_row: None,
            key_row: None,
        };

        let team_entry = |idx: usize,
                          section: NewSection,
                          team: &Team,
                          highlight: Option<MatchHighlight>| Entry {
            id: format!("team:{}", team.name),
            label: team.name.clone(),
            #[cfg(test)]
            meta: format!("team · {}", team.layout),
            #[cfg(test)]
            detail: team.source.clone().unwrap_or_default(),
            group: None,
            new_row: Some(NewRowRef::Team(idx)),
            new_section: Some(section),
            recent_display: None,
            rowless_group: None,
            closed_session: None,
            command_muted_suffix: None,
            continue_launch: None,
            highlight,
            action: None,
            command_row: None,
            key_row: None,
        };

        let mut entries = Vec::new();
        let all_recents = setup
            .history
            .pins
            .iter()
            .enumerate()
            .map(|(idx, row)| (NewRowRef::Pin(idx), row));

        if filter.is_empty() {
            for (row_ref, row) in all_recents.chain(
                setup
                    .history
                    .recents
                    .iter()
                    .enumerate()
                    .take(UNFILTERED_RECENT_LIMIT)
                    .map(|(idx, row)| (NewRowRef::Recent(idx), row)),
            ) {
                let Some(profile) = setup.profile(row.key.profile()) else {
                    continue;
                };
                let display = setup.recent_display(&row.key, profile);
                entries.push(recent_entry(
                    row_ref,
                    NewSection::Recent,
                    row,
                    profile,
                    display,
                    None,
                ));
            }
            for (idx, profile) in setup.profiles.iter().enumerate() {
                entries.push(profile_entry(idx, NewSection::Profiles, profile, None));
            }
            for (idx, team) in setup.teams.iter().enumerate() {
                entries.push(team_entry(idx, NewSection::Teams, team, None));
            }
            return entries;
        }

        let (mut exact_recents, mut fuzzy_recents): (Vec<_>, Vec<_>) = all_recents
            .chain(
                setup
                    .history
                    .recents
                    .iter()
                    .enumerate()
                    .map(|(idx, row)| (NewRowRef::Recent(idx), row)),
            )
            .filter_map(|(row_ref, row)| {
                let profile = setup.profile(row.key.profile())?;
                let display = setup.recent_display(&row.key, profile);
                let matched = score_recent(filter, row, profile, &display, &setup.catalog)?;
                let exact = profile.name.eq_ignore_ascii_case(filter);
                let section = if exact {
                    NewSection::BestMatch
                } else {
                    NewSection::Recent
                };
                let rank = matched.rank();
                let highlight = MatchHighlight::from_indices(
                    MatchField::Recent(matched.field),
                    matched.matched.indices,
                );
                Some((
                    exact,
                    rank,
                    recent_entry(row_ref, section, row, profile, display, highlight),
                ))
            })
            .partition(|(exact, _, _)| *exact);
        exact_recents.sort_by_key(|(_, rank, _)| Reverse(*rank));
        fuzzy_recents.sort_by_key(|(_, rank, _)| Reverse(*rank));

        let (mut exact_profiles, mut fuzzy_profiles): (Vec<_>, Vec<_>) = setup
            .profiles
            .iter()
            .enumerate()
            .filter_map(|(idx, profile)| {
                let matched = score_profile(filter, profile, &setup.catalog)?;
                let exact = profile.name.eq_ignore_ascii_case(filter);
                let section = if exact {
                    NewSection::BestMatch
                } else {
                    NewSection::Profiles
                };
                let rank = matched.rank();
                let highlight = MatchHighlight::from_indices(
                    MatchField::Profile(matched.field),
                    matched.matched.indices,
                );
                Some((exact, rank, profile_entry(idx, section, profile, highlight)))
            })
            .partition(|(exact, _, _)| *exact);
        exact_profiles.sort_by_key(|(_, rank, _)| Reverse(*rank));
        fuzzy_profiles.sort_by_key(|(_, rank, _)| Reverse(*rank));

        let team_filter = filter
            .split_once('#')
            .filter(|(base, _)| !base.is_empty())
            .map_or(filter, |(base, _)| base);
        let (mut exact_teams, mut fuzzy_teams): (Vec<_>, Vec<_>) = setup
            .teams
            .iter()
            .enumerate()
            .filter_map(|(idx, team)| {
                let matched = score_team(team_filter, team)?;
                let exact = team.name.eq_ignore_ascii_case(team_filter);
                let section = if exact {
                    NewSection::BestMatch
                } else {
                    NewSection::Teams
                };
                let rank = matched.rank();
                let highlight = MatchHighlight::from_indices(
                    MatchField::Team(matched.field),
                    matched.matched.indices,
                );
                Some((exact, rank, team_entry(idx, section, team, highlight)))
            })
            .partition(|(exact, _, _)| *exact);
        exact_teams.sort_by_key(|(_, rank, _)| Reverse(*rank));
        fuzzy_teams.sort_by_key(|(_, rank, _)| Reverse(*rank));

        entries.extend(exact_recents.into_iter().map(|(_, _, entry)| entry));
        entries.extend(exact_profiles.into_iter().map(|(_, _, entry)| entry));
        entries.extend(exact_teams.into_iter().map(|(_, _, entry)| entry));
        entries.extend(fuzzy_recents.into_iter().map(|(_, _, entry)| entry));
        entries.extend(fuzzy_profiles.into_iter().map(|(_, _, entry)| entry));
        entries.extend(fuzzy_teams.into_iter().map(|(_, _, entry)| entry));

        entries
    }

    pub(super) fn mode(&self) -> Mode {
        Mode::from_query(&self.query)
    }

    pub(super) fn set_query(&mut self, query: String) {
        let old_mode = self.mode();
        let prev_result_row = self.has_launch_result().then(|| self.selected_entry_id());
        self.field = None;
        self.command_field = None;
        self.clear_command_field_pending();
        self.setting_picker = None;
        if self.prompt_editor().is_some() || self.prompt_history().is_some() {
            self.takeover = None;
        }
        self.cursor = query.len();
        self.query = query;
        self.initial_selection_pending = false;
        self.selected = if self.is_commands_empty_query() {
            initial_command_selection(&self.entries())
        } else {
            0
        };
        self.scroll = 0;
        self.input_scroll = 0;
        self.preview_trigger = PreviewTrigger::QueryIdle;
        self.clear_transient_notice(old_mode == Mode::New);
        self.repeat_args = None;
        self.prefer_team_on_new = false;
        self.seeded_room_checkout = false;
        if old_mode != Mode::New && self.mode() == Mode::New {
            self.reset_new_draft_baseline("+");
        }
        self.clear_launch_result_if_row_changed(prev_result_row);
        if old_mode != Mode::Keys && self.mode() == Mode::Keys {
            self.check_watched_config_files();
        }
    }

    pub(super) fn set_repeat_query(&mut self, query: String, args: Vec<String>) {
        let baseline = query.clone();
        self.set_query(query);
        self.reset_new_draft_baseline(baseline);
        self.repeat_args = Some(args);
        if matches!(self.launch, LaunchDataState::Ready(_))
            && let Some(replayed_args) = self.repeat_args.as_deref()
        {
            self.selected = self.select_repeat_row(replayed_args);
            self.scroll = 0;
        }
    }

    #[cfg(test)]
    pub(super) fn refresh(&mut self, cards: Vec<Candidate>, published: bool) -> bool {
        self.refresh_room(RoomRoster::from_cards(cards), published)
    }

    pub(super) fn refresh_room(&mut self, roster: RoomRoster, published: bool) -> bool {
        let room_state = if published {
            RoomState::Published
        } else {
            RoomState::Unpublished
        };
        self.apply_room_update(roster, room_state)
    }

    pub(super) fn refresh_room_at(
        &mut self,
        roster: RoomRoster,
        published: bool,
        now: Timestamp,
    ) -> bool {
        let room_state = if published {
            RoomState::Published
        } else {
            RoomState::Unpublished
        };
        let ages_changed = self.tick_ages(now);
        self.apply_room_update(roster, room_state) || ages_changed
    }

    fn apply_room_update(&mut self, roster: RoomRoster, room_state: RoomState) -> bool {
        if self.cards == roster.cards
            && self.groups == roster.groups
            && self.sidebar_panes == roster.sidebar_panes
            && self.room_state == room_state
        {
            return false;
        }
        let holds_a_choice =
            self.mode() != Mode::Cards || self.selected > 0 || self.has_agents_rows();
        let selected = self
            .entries()
            .get(self.selected)
            .filter(|_| holds_a_choice)
            .map(|entry| entry.id.clone());
        let previous = std::mem::replace(&mut self.cards, roster.cards);
        self.groups = roster.groups;
        self.sidebar_panes = roster.sidebar_panes;
        self.room_state = room_state;
        let selected = selected.map(|id| same_card(&previous, &self.cards, &id).unwrap_or(id));
        let read_error = matches!(self.room_state, RoomState::ReadError(_));
        self.card_target = self.card_target.take().and_then(|id| {
            if let Some(session) = id.strip_prefix("closed:") {
                if let Some(live) = self
                    .closed_row_raw(session)
                    .and_then(|row| self.live_card_for_closed_row(row))
                {
                    Some(live.id.clone())
                } else if self.cards.iter().any(|card| card.id == session) {
                    Some(session.to_owned())
                } else if read_error || self.closed_by_session(session).is_some() {
                    Some(id)
                } else {
                    None
                }
            } else {
                let id = same_card(&previous, &self.cards, &id).unwrap_or(id);
                (read_error || self.cards.iter().any(|card| card.id == id)).then_some(id)
            }
        });
        let entries = self.entries();
        if self.initial_selection_pending
            && self.mode() == Mode::Cards
            && self.query.is_empty()
            && self.has_agents_rows()
        {
            self.selected = self.initial_card_selection(&entries);
            self.initial_selection_pending = false;
        } else if self.initial_selection_pending && self.is_commands_empty_query() {
            self.selected = initial_command_selection(&entries);
            if self.can_settle_initial_commands_selection() {
                self.initial_selection_pending = false;
            }
        } else {
            self.selected = entries
                .iter()
                .position(|entry| Some(&entry.id) == selected.as_ref())
                .unwrap_or_else(|| {
                    if self.is_commands_empty_query() {
                        initial_command_selection(&entries)
                    } else {
                        0
                    }
                });
        }
        let target_refresh = match self.card_actions() {
            Some(actions) => match &actions.target {
                ActionTarget::Closed { row, .. } => {
                    let session = row.agent.session.as_str();
                    if let Some(live) = self.live_card_for_closed_row(row).cloned() {
                        Some(Ok(self.live_action_target(live)))
                    } else if let Some(updated) = self.closed_by_session(session).cloned() {
                        Some(Ok(self.closed_action_target(updated)))
                    } else if !read_error {
                        Some(Err((row.display_handle(), actions.return_input_mode)))
                    } else {
                        None
                    }
                }
                ActionTarget::LiveCard { card, .. } => {
                    let refreshed_id = same_card(&previous, &self.cards, &card.id)
                        .unwrap_or_else(|| card.id.clone());
                    if let Some(updated) = self.cards.iter().find(|c| c.id == refreshed_id).cloned()
                    {
                        Some(Ok(self.live_action_target(updated)))
                    } else if !read_error {
                        Some(Err((card.label.clone(), actions.return_input_mode)))
                    } else {
                        None
                    }
                }
                ActionTarget::RowlessGroup(group) => {
                    if let Some(updated) = self
                        .groups
                        .iter()
                        .find(|g| g.key == group.key && g.stands_without_rows)
                        .cloned()
                    {
                        Some(Ok(ActionTarget::RowlessGroup(Box::new(updated))))
                    } else if !read_error {
                        Some(Err((
                            format!("#{}", group.label),
                            actions.return_input_mode,
                        )))
                    } else {
                        None
                    }
                }
            },
            None => None,
        };
        let mut disappeared = None;
        if let Some(BodyTakeover::CardActions(actions)) = self.takeover.as_mut() {
            match target_refresh {
                Some(Ok(updated)) => actions.update_target(updated),
                Some(Err(gone)) => disappeared = Some(gone),
                None => {}
            }
        }
        if let Some((label, return_input_mode)) = disappeared {
            self.takeover = None;
            self.input_mode = return_input_mode;
            self.set_plain_notice(Notice {
                tone: NoticeTone::Warn,
                text: format!("{label} left the room"),
            });
        }
        if self.is_direct_esc_close() {
            self.input_mode = InputMode::Typing;
        }
        self.clear_stale_launch_failure(&entries);
        self.clear_stale_row_notice(&entries);
        true
    }

    pub(super) fn entries(&self) -> Vec<Entry> {
        let mode = self.mode();
        let raw_query = self
            .query
            .strip_prefix(mode.prefix())
            .unwrap_or(&self.query);
        let query = raw_query.trim();
        match mode {
            Mode::Cards => {
                if !matches!(self.room_state, RoomState::Published) {
                    return Vec::new();
                }
                match self.worktree_scope_query() {
                    Some(scope) => self.worktree_scope_entries(scope),
                    None => self.card_entries(query),
                }
            }
            Mode::Commands => {
                let target = self.command_target();
                let team_load = target
                    .as_ref()
                    .and_then(ActionTarget::cohort)
                    .and_then(|cohort| {
                        self.commands_team_load
                            .as_ref()
                            .filter(|(team, _)| team == &cohort.team)
                            .map(|(_, state)| state)
                    });
                build_command_entries(
                    raw_query,
                    CommandEntriesInput {
                        cache: self.commands_cache_opt(),
                        target: target.as_ref(),
                        team_load: team_load.unwrap_or(&TeamSeatLoadState::NotNeeded),
                        history: self.command_history.uses(),
                        settings: &self.settings,
                        reload_after_setting: self.pending_reload_after_setting(),
                        session: &self.session,
                    },
                )
            }
            Mode::New => self.launch_entries(query),
            Mode::Keys => build_key_entries(
                raw_query,
                self.keys_data(),
                self.mux,
                self.is_pending_reload(),
                &self.session,
                self.opener.as_ref(),
            ),
        }
    }

    fn initial_card_selection(&self, entries: &[Entry]) -> usize {
        if entries.is_empty() {
            return 0;
        }
        let is_opener =
            |card: &Candidate| self.opener.is_some() && card.pane.as_ref() == self.opener.as_ref();
        if let Some(idx) = entries.iter().position(|entry| {
            self.card_by_id(&entry.id).is_some_and(|card| {
                card.inbox_key.tier() == InboxTier::NeedsYou && !is_opener(card)
            })
        }) {
            return idx;
        }
        if let Some(idx) = entries.iter().position(|entry| {
            self.card_by_id(&entry.id)
                .is_some_and(|card| card.inbox_key.tier() == InboxTier::Unread && !is_opener(card))
        }) {
            return idx;
        }
        if let Some(idx) = entries
            .iter()
            .position(|entry| self.card_by_id(&entry.id).is_some_and(is_opener))
        {
            return idx;
        }
        0
    }

    fn empty_card_order(&self) -> Vec<&Candidate> {
        let mut needs: Vec<&Candidate> = self
            .cards
            .iter()
            .filter(|card| card.inbox_key.tier() == InboxTier::NeedsYou)
            .collect();
        needs.sort_by_key(|card| card.inbox_key);
        let mut unread: Vec<&Candidate> = self
            .cards
            .iter()
            .filter(|card| card.inbox_key.tier() == InboxTier::Unread)
            .collect();
        unread.sort_by_key(|card| card.inbox_key);

        let mut ordered = Vec::with_capacity(self.cards.len());
        ordered.extend(needs);
        ordered.extend(unread);
        for inactive in [false, true] {
            for group in self
                .groups
                .iter()
                .filter(|group| group.inactive == inactive)
            {
                ordered.extend(self.cards.iter().filter(|card| {
                    card.group_key == group.key && card.inbox_key.tier() == InboxTier::Rest
                }));
            }
        }
        ordered
    }

    fn empty_card_entries(&self) -> Vec<Entry> {
        let mut needs: Vec<&Candidate> = self
            .cards
            .iter()
            .filter(|card| card.inbox_key.tier() == InboxTier::NeedsYou)
            .collect();
        needs.sort_by_key(|card| card.inbox_key);
        let mut unread: Vec<&Candidate> = self
            .cards
            .iter()
            .filter(|card| card.inbox_key.tier() == InboxTier::Unread)
            .collect();
        unread.sort_by_key(|card| card.inbox_key);

        let mut entries = Vec::with_capacity(self.cards.len());
        for card in needs {
            entries.push(card_entry(card, None));
        }
        for card in unread {
            entries.push(card_entry(card, None));
        }
        for inactive in [false, true] {
            for group in self
                .groups
                .iter()
                .filter(|group| group.inactive == inactive)
            {
                let mut has_any = false;
                let mut pushed_rest = false;
                for card in self.cards.iter().filter(|card| card.group_key == group.key) {
                    has_any = true;
                    if card.inbox_key.tier() == InboxTier::Rest {
                        entries.push(card_entry(card, None));
                        pushed_rest = true;
                    }
                }
                if !has_any && !pushed_rest && group.stands_without_rows {
                    entries.push(rowless_group_entry(group));
                }
            }
        }
        for row in self
            .visible_closed_rows()
            .into_iter()
            .take(CLOSED_EMPTY_QUERY_CAP)
        {
            entries.push(closed_entry(row, None));
        }
        entries
    }

    fn card_entries(&self, query: &str) -> Vec<Entry> {
        if query.is_empty() {
            return self.empty_card_entries();
        }
        let mut cards = self
            .empty_card_order()
            .into_iter()
            .filter_map(|card| score_card(query, card).map(|matched| (matched, card)))
            .collect::<Vec<_>>();
        cards.sort_by_key(|(matched, _)| Reverse(matched.rank));
        let mut entries: Vec<Entry> = cards
            .into_iter()
            .map(|(matched, card)| {
                let highlight = MatchHighlight::from_hits(matched.hits, MatchField::Card);
                card_entry(card, highlight)
            })
            .collect();
        let visible_closed = self.visible_closed_rows();
        let qualifiers = self.qualifier_index_with_closed(&visible_closed);
        let mut closed = visible_closed
            .into_iter()
            .filter_map(|row| {
                let (base_handle, address) = qualifiers.closed_search_target(row);
                score_closed(query, row, &base_handle, &address).map(|matched| (matched, row))
            })
            .collect::<Vec<_>>();
        closed.sort_by_key(|(matched, _)| Reverse(matched.rank));
        entries.extend(closed.into_iter().map(|(matched, row)| {
            let highlight = MatchHighlight::from_hits(matched.hits, MatchField::Closed);
            closed_entry(row, highlight)
        }));
        entries
    }

    #[cfg(test)]
    pub(super) fn target(&self) -> Option<&Candidate> {
        self.card_target
            .as_ref()
            .and_then(|id| self.cards.iter().find(|card| card.id == *id))
            .or_else(|| {
                self.opener.as_ref().and_then(|pane| {
                    self.cards
                        .iter()
                        .find(|card| card.pane.as_ref() == Some(pane))
                })
            })
    }

    pub(super) fn command_target(&self) -> Option<ActionTarget> {
        if let Some(id) = self.card_target.as_deref() {
            if let Some(session) = id.strip_prefix("closed:") {
                if let Some(row) = self.closed_by_session(session).cloned() {
                    return Some(self.closed_action_target(row));
                }
                if let Some(card) = self.cards.iter().find(|card| card.id == session).cloned() {
                    return Some(self.live_action_target(card));
                }
            } else if let Some(card) = self.cards.iter().find(|card| card.id == id).cloned() {
                return Some(self.live_action_target(card));
            }
        }
        self.opener
            .as_ref()
            .and_then(|pane| {
                self.cards
                    .iter()
                    .find(|card| card.pane.as_ref() == Some(pane))
                    .cloned()
            })
            .map(|card| self.live_action_target(card))
    }

    fn command_target_team(&self) -> Option<&str> {
        if let Some(id) = self.card_target.as_deref() {
            if let Some(session) = id.strip_prefix("closed:") {
                if let Some(row) = self.closed_by_session(session) {
                    return (!row.is_child())
                        .then(|| row.agent.team.as_deref().filter(|s| !s.is_empty()))
                        .flatten();
                }
                if let Some(card) = self.cards.iter().find(|card| card.id == session) {
                    return card.cohort.as_ref().map(|cohort| cohort.team.as_str());
                }
            } else if let Some(card) = self.cards.iter().find(|card| card.id == id) {
                return card.cohort.as_ref().map(|cohort| cohort.team.as_str());
            }
        }
        self.opener
            .as_ref()
            .and_then(|pane| {
                self.cards
                    .iter()
                    .find(|card| card.pane.as_ref() == Some(pane))
            })
            .and_then(|card| card.cohort.as_ref())
            .map(|cohort| cohort.team.as_str())
    }

    fn worktree_scope_entries(&self, query: &str) -> Vec<Entry> {
        let mut active = Vec::new();
        let mut inactive = Vec::new();
        for group in &self.groups {
            let has_cards = self.cards.iter().any(|card| card.group_key == group.key);
            if !has_cards && !group.stands_without_rows {
                continue;
            }
            let Some(matched) =
                score_worktree_scope(query, &group.label, &group.branch, group.pr_number)
            else {
                continue;
            };
            let bucket = if group.inactive {
                &mut inactive
            } else {
                &mut active
            };
            bucket.push((matched.rank(), group));
        }
        if !query.is_empty() {
            active.sort_by_key(|(rank, _)| Reverse(*rank));
            inactive.sort_by_key(|(rank, _)| Reverse(*rank));
        }
        let mut entries = Vec::new();
        for (_, group) in active.into_iter().chain(inactive) {
            let mut has_any = false;
            for card in self.cards.iter().filter(|card| card.group_key == group.key) {
                has_any = true;
                entries.push(card_entry(card, None));
            }
            if !has_any && group.stands_without_rows {
                entries.push(rowless_group_entry(group));
            }
        }
        entries
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        if self.mode() == Mode::New && self.launch.is_loading() {
            return;
        }
        self.initial_selection_pending = false;
        let entries = self.entries();
        if entries.is_empty() {
            return;
        }
        let next = self
            .selected
            .saturating_add_signed(delta)
            .min(entries.len() - 1);
        if next != self.selected {
            self.selected = next;
            self.preview_trigger = PreviewTrigger::ListSelection;
            self.clear_transient_notice(self.mode() == Mode::New);
            self.repeat_args = None;
            self.prefer_team_on_new = false;
            if self.has_launch_result() {
                self.launch_exec = LaunchExecState::Idle;
            }
        }
        if self.mode() == Mode::Cards && entries[self.selected].rowless_group.is_none() {
            self.card_target = Some(entries[self.selected].id.clone());
        }
    }

    pub(super) fn selected_action(&self) -> Option<Action> {
        if let Some(actions) = self.card_actions() {
            return match actions.invoke_selected() {
                Some(CardActionInvoke::RunAction(action)) => Some(action),
                _ => None,
            };
        }
        if let Some(outcome) = self.continue_outcome() {
            let seat = outcome.selected_seat()?;
            if !seat.is_focusable() {
                return None;
            }
            let pane = self.published_target_pane(&seat.focus_target)?;
            return Some(focus_pane_action(pane));
        }
        if let Some(plan) = self.plan_view() {
            return plan
                .can_launch()
                .then(|| {
                    plan.target.launch.single_args().map(|args| Action {
                        args: args.to_vec(),
                        effect: Effect::Launch,
                    })
                })
                .flatten();
        }
        let entries = self.entries();
        if self.mode() == Mode::New {
            return self
                .resolve_new_draft(&entries)
                .and_then(|draft| draft.action);
        }
        if self.mode() == Mode::Commands {
            return self.selected_command_exec().and_then(|exec| {
                let effect = exec.legacy_effect()?;
                let args = exec.argv()?.to_vec();
                Some(Action { args, effect })
            });
        }
        entries
            .get(self.selected)
            .and_then(|entry| entry.action.clone())
    }

    #[cfg(test)]
    pub(super) fn footer(&self) -> String {
        self.footer_command().0
    }

    #[cfg(test)]
    pub(super) fn activate(&mut self, runner: impl FnOnce(&Action) -> ChildOutcome) {
        let Some(action) = self.selected_action() else {
            return;
        };
        match runner(&action) {
            ChildOutcome::Success => self.closed = true,
            ChildOutcome::Failure(error) => {
                let first = error.lines().next().unwrap_or_default().trim();
                let stripped = first
                    .strip_prefix("error:")
                    .map(str::trim_start)
                    .filter(|rest| !rest.is_empty())
                    .unwrap_or(first);
                self.set_row_notice(Notice {
                    tone: NoticeTone::Alarm,
                    text: stripped.to_owned(),
                });
                self.closed = matches!(action.effect, Effect::Show);
            }
        }
    }
}

fn flatten_single_line_paste(raw: &str) -> String {
    sanitize_paste(raw)
        .chars()
        .map(|ch| if matches!(ch, '\n' | '\t') { ' ' } else { ch })
        .collect()
}

fn absolutize_prompt_file_flags(args: &mut [String], root: &Path) {
    const FLAGS: [&str; 2] = ["--system-prompt-file", "--append-system-prompt-file"];
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--" {
            break;
        }
        if FLAGS.iter().any(|flag| args[i] == *flag) {
            if let Some(value) = args.get_mut(i + 1)
                && !value.is_empty()
                && Path::new(value.as_str()).is_relative()
            {
                *value = resolve_cwd_path(Path::new(value.as_str()), root)
                    .to_string_lossy()
                    .into_owned();
            }
            i += 2;
            continue;
        }
        for flag in FLAGS {
            if let Some(value) = args[i]
                .strip_prefix(flag)
                .and_then(|rest| rest.strip_prefix('='))
                && !value.is_empty()
                && Path::new(value).is_relative()
            {
                let resolved = resolve_cwd_path(Path::new(value), root);
                args[i] = format!("{flag}={}", resolved.display());
                break;
            }
        }
        i += 1;
    }
}

fn resolve_explain_cwd(
    setup: &LaunchSetup,
    opener: &PlaceOption,
    summary: &DraftSummary,
) -> PathBuf {
    match &summary.place {
        None => match (summary.default_place, &opener.place) {
            (DefaultPlace::Root | DefaultPlace::Channel, _)
            | (DefaultPlace::Opener, Place::Root) => setup.root.clone(),
            (DefaultPlace::Opener, Place::Tree(name)) => setup
                .tree_for(name)
                .filter(|tree| tree.path.is_dir())
                .map_or_else(|| setup.root.clone(), |tree| tree.path.clone()),
            (DefaultPlace::Opener, Place::Cwd(path)) => {
                if path.is_dir() {
                    path.clone()
                } else {
                    setup.root.clone()
                }
            }
        },
        Some(OwnedPlace::Worktree { name, from_trunk }) => {
            if name.is_empty() || *from_trunk {
                setup.root.clone()
            } else {
                setup
                    .tree_for(name)
                    .filter(|tree| tree.path.is_dir())
                    .map_or_else(|| setup.root.clone(), |tree| tree.path.clone())
            }
        }
        Some(OwnedPlace::Cwd(path)) => {
            let resolved = resolve_cwd_path(path, &setup.root);
            if resolved.is_dir() {
                resolved
            } else {
                setup.root.clone()
            }
        }
    }
}

fn scroll_viewport_lines(
    scroll: &mut ScrollState,
    last_total_lines: usize,
    last_viewport_height: usize,
    delta: isize,
    fallback_viewport: usize,
) {
    let viewport = if last_viewport_height > 0 {
        last_viewport_height
    } else {
        fallback_viewport.max(1)
    };
    let total = if last_total_lines > 0 {
        last_total_lines
    } else {
        usize::MAX / 2
    };
    scroll.scroll_by(delta, total, viewport);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum QueryEditSource {
    Typed(std::ops::Range<usize>),
    Picker,
}

fn typed_override_replaces_recent_model(
    key: &CombinationKey,
    profile: &Profile,
    catalog: &ModelCatalog,
    typed_model: Option<&str>,
    typed_tier: Option<ModelTier>,
) -> bool {
    let row_model = key.model().or_else(|| {
        (key.tier().is_none() && !profile.model.is_empty()).then_some(profile.model.as_str())
    });
    let row_tier = key
        .tier()
        .or_else(|| key.model().is_none().then_some(profile.tier).flatten());

    if let Some(tier) = typed_tier {
        if let Some(existing_tier) = row_tier {
            return existing_tier != tier;
        }
        return row_model.is_some();
    }
    let Some(model) = typed_model else {
        return false;
    };
    let Some(row_spelling) = row_model else {
        return row_tier.is_some();
    };
    let folded_row = fold_model_name(catalog, row_spelling);
    if fold_model_name(catalog, model).eq_ignore_ascii_case(folded_row) {
        return false;
    }
    if catalog.entry_for(model).is_some() {
        return true;
    }
    let mut spellings = vec![folded_row];
    push_catalog_aliases(&mut spellings, folded_row, row_spelling, catalog);
    let lowered = model.to_ascii_lowercase();
    !spellings
        .into_iter()
        .any(|spelling| spelling.to_ascii_lowercase().starts_with(&lowered))
}

fn options_without_profile(raw: &str) -> Option<&str> {
    let (filter, rest) = split_new_query(raw);
    (filter.is_empty() && !rest.is_empty()).then_some(rest)
}

fn adjust_raw_cursor_after_rewrite(old_raw: &str, new_raw: &str, cursor: usize) -> usize {
    let old = lex_spanned(old_raw).words;
    let new = lex_spanned(new_raw).words;
    let Some(at) = old.iter().rposition(|word| word.start < cursor) else {
        return cursor.min(new.first().map_or(new_raw.len(), |word| word.start));
    };
    let old_words: Vec<&str> = old
        .iter()
        .map(|word| &old_raw[word.start..word.end])
        .collect();
    let new_words: Vec<&str> = new
        .iter()
        .map(|word| &new_raw[word.start..word.end])
        .collect();
    for op in similar::capture_diff_slices(similar::Algorithm::Myers, &old_words, &new_words) {
        let similar::DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = op
        else {
            continue;
        };
        if at < old_index {
            return new[..new_index].last().map_or(0, |word| word.end);
        }
        if at < old_index + len {
            let new_at = new_index + (at - old_index);
            let limit = new.get(new_at + 1).map_or(new_raw.len(), |word| word.start);
            return (new[new_at].start + (cursor - old[at].start)).min(limit);
        }
    }
    new.last().map_or(0, |word| word.end)
}

fn is_too_small_allowed_key(code: KeyCode, modifiers: KeyModifiers) -> bool {
    matches!(code, KeyCode::Esc)
        || (code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL))
}

fn scrolled_click_byte_offset(text: &str, text_x: u16, scroll: usize, click_x: u16) -> usize {
    let visible = super::ui::scrolled_text_slice(text, scroll);
    let scroll_byte = text.len() - visible.len();
    let content_x = if scroll > 0 {
        text_x.saturating_add(1)
    } else {
        text_x
    };
    let desired_col = usize::from(click_x.saturating_sub(content_x));
    scroll_byte + rimz::tui::text_area::byte_offset_for_column(visible, desired_col)
}
