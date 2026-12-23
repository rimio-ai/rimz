//! Search the room's published cards and run explicit RimZ commands.

mod actions;
mod command_form;
mod commands;
mod keys;
mod launch;
mod model;
mod mouse;
mod new_draft;
mod output;
mod picker;
mod plan;
mod prompt_editor;
mod score;
mod settings;
mod tab_select;
mod ui;

#[cfg(test)]
mod tests;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use jiff::Timestamp;
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::terminal::{self, ClearType};
use ratatui::crossterm::{cursor, execute};
use rimz::RuntimePaths;
use rimz::StatePaths;
use rimz::agents::ModelCatalog;
use rimz::agents::login::RoomLoginSet;
use rimz::config::{MachineConfig, ThemeConfig, ThemeMode};
use rimz::ids::{AskId, MuxClientId, MuxName, PaneId};
use rimz::launcher::answer_channel::LAUNCH_ANSWERS_ENV;
use rimz::mux::room_settings::RoomKeysRecord;
use rimz::mux::{ClientFocusOptions, ClientView, PopupOutcome, PopupRequest};
use rimz::sidebar::consumer::{PublishedSnapshotReader, published_frame_exists};
use rimz::store::snapshot::SidebarSnapshot;
use rimz::tui::{BracketedPaste, MouseCapture, Screen, TerminalModeGuard};
use rimz::workspace::ResolvedWorkspace;
use serde::{Deserialize, Serialize};

use crate::cli::agents_cmd::draft::{
    DraftParse, DraftPlace, LaunchDraft, Slot, TeamDraft, TeamDraftParse, set_flag,
};
use crate::cli::catalog::TerminalAfter;

use super::usage::UsageError;
use super::{Ctx, GlobalFlags};
use actions::TeamSeatLoader;
use command_form::{CommandCompleterLoader, WorktreeVerdictLoader};
use commands::{CommandCatalogCache, CommandExec};
use launch::{
    FoldedHistory, LaunchDataState, LaunchPollEvent, LaunchSetup, PendingLaunch, Place,
    RunningLaunch, place_flag_text, same_path, splits_pane,
};
use model::{
    Action, CLOSED_WINDOW, CONTINUE_FOCUS_POLL_INTERVAL, CatalogLoadApply, ChildOutcome, ClosedRow,
    ClosedState, ConfigWatch, ContinueFocusDecision, Effect, KeyOutcome, LaunchChildOutcome,
    Notice, NoticeTone, PaletteDraft, PaletteEvent, PaletteState, RevalidationDecision,
    RevalidationTick, RoomRoster, clamp_char_boundary, command_line, has_new_draft_options,
    room_roster_with_root_at,
};
use new_draft::{LaunchingSummary, PreviewEnv, PreviewRequest, PreviewWorker, has_extra_flag};
use output::{
    ActOutcome, ActPoll, RunningAct, RunningOutput, command_path_for_args,
    format_act_failure_notice, format_handoff_banner,
};
use plan::{ExplainChildOutcome, RunningExplain};
use settings::PendingSettingWrite;
use tab_select::TabSelectEndpoint;
use ui::{PaletteTheme, RenderOutcome, render};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const EVENT_POLL: Duration = Duration::from_millis(250);
const LAUNCH_LOADING_SLOW_AFTER: Duration = Duration::from_millis(150);
const LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(10);

enum LaunchLoader {
    Idle,
    Pending {
        started: Instant,
        rx: mpsc::Receiver<(LaunchDataState, Option<Arc<PreviewEnv>>)>,
    },
    Done,
}

impl LaunchLoader {
    fn new() -> Self {
        Self::Idle
    }

    fn ensure_started(
        &mut self,
        workspace: &ResolvedWorkspace,
        runtime_paths: &RuntimePaths,
        state_paths: &StatePaths,
        mux: MuxName,
        state: &mut PaletteState,
    ) -> bool {
        if !matches!(self, Self::Idle) {
            return false;
        }
        let workspace = workspace.clone();
        let runtime_paths = runtime_paths.clone();
        let state_paths = state_paths.clone();
        self.start_with_env(Instant::now(), state, move || {
            load_launch(&workspace, &runtime_paths, &state_paths, mux)
        })
    }

    fn start_with_env(
        &mut self,
        started: Instant,
        state: &mut PaletteState,
        work: impl FnOnce() -> (LaunchDataState, Option<Arc<PreviewEnv>>) + Send + 'static,
    ) -> bool {
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("rimz-palette-launch".to_owned())
            .spawn(move || {
                let _ = tx.send(work());
            }) {
            Ok(_) => {
                *self = Self::Pending { started, rx };
                false
            }
            Err(error) => {
                *self = Self::Done;
                state.set_launch_state(LaunchDataState::ConfigError(format!(
                    "loading machine config: {error}"
                )));
                true
            }
        }
    }

    fn poll(
        &mut self,
        now: Instant,
        state: &mut PaletteState,
        preview: Option<&mut PreviewWorker>,
    ) -> bool {
        let Self::Pending { started, rx } = self else {
            return false;
        };
        match rx.try_recv() {
            Ok((data, preview_env)) => {
                *self = Self::Done;
                if let (Some(env), Some(worker)) = (preview_env, preview) {
                    worker.set_env(env);
                }
                state.set_launch_state(data);
                true
            }
            Err(TryRecvError::Disconnected) => {
                *self = Self::Done;
                state.set_launch_state(LaunchDataState::ConfigError(
                    "loading machine config: launch loader stopped unexpectedly".to_owned(),
                ));
                true
            }
            Err(TryRecvError::Empty) => {
                if now.duration_since(*started) >= LAUNCH_LOADING_SLOW_AFTER {
                    state.mark_launch_loading_slow()
                } else {
                    false
                }
            }
        }
    }

    fn poll_timeout(&self, default: Duration) -> Duration {
        match self {
            Self::Pending { .. } => default.min(LAUNCH_POLL_INTERVAL),
            Self::Idle | Self::Done => default,
        }
    }
}

enum ClosedLoader {
    Idle,
    Pending {
        rx: mpsc::Receiver<std::result::Result<Vec<ClosedRow>, String>>,
    },
    Done,
}

impl ClosedLoader {
    fn new() -> Self {
        Self::Idle
    }

    fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    fn ensure_started(
        &mut self,
        workspace: &ResolvedWorkspace,
        state_paths: &StatePaths,
        runtime: &RuntimePaths,
        live: &Arc<SidebarSnapshot>,
        state: &mut PaletteState,
    ) -> bool {
        if !matches!(self, Self::Idle) {
            return false;
        }
        let workspace = workspace.clone();
        let state_paths = state_paths.clone();
        let runtime = runtime.clone();
        let live = Arc::clone(live);
        self.start_with(state, move || {
            load_closed_rows(&workspace, &state_paths, &runtime, &live, Timestamp::now())
        })
    }

    fn start_with(
        &mut self,
        state: &mut PaletteState,
        work: impl FnOnce() -> std::result::Result<Vec<ClosedRow>, String> + Send + 'static,
    ) -> bool {
        if !matches!(self, Self::Idle) {
            return false;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("palette-closed-load".into())
            .spawn(move || {
                let _ = tx.send(work());
            }) {
            Ok(_) => {
                *self = Self::Pending { rx };
                state.set_closed_state(ClosedState::Loading)
            }
            Err(error) => {
                *self = Self::Done;
                state.set_closed_state(ClosedState::Failed(format!(
                    "cannot start closed agents worker: {error}"
                )))
            }
        }
    }

    fn poll(&mut self, state: &mut PaletteState) -> bool {
        let Self::Pending { rx } = self else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(rows)) => {
                *self = Self::Done;
                state.set_closed_state(ClosedState::Ready(rows))
            }
            Ok(Err(error)) => {
                *self = Self::Done;
                state.set_closed_state(ClosedState::Failed(error))
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                *self = Self::Done;
                state.set_closed_state(ClosedState::Failed(
                    "closed agents worker exited".to_owned(),
                ))
            }
        }
    }
}

enum AppliedKeysLoader {
    Idle,
    Pending {
        rx: mpsc::Receiver<Option<RoomKeysRecord>>,
        read_at: Timestamp,
    },
    Done {
        read_at: Timestamp,
    },
}

impl AppliedKeysLoader {
    fn new() -> Self {
        Self::Idle
    }

    fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    fn start_with(
        &mut self,
        state: &PaletteState,
        work: impl FnOnce() -> Option<RoomKeysRecord> + Send + 'static,
    ) {
        if matches!(self, Self::Idle) {
            *self = Self::spawn(work, state.now());
        }
    }

    fn spawn(
        work: impl FnOnce() -> Option<RoomKeysRecord> + Send + 'static,
        read_at: Timestamp,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("palette-applied-keys".into())
            .spawn(move || {
                let _ = tx.send(work());
            }) {
            Ok(_) => Self::Pending { rx, read_at },
            Err(_) => Self::Done { read_at },
        }
    }

    fn read_now(
        &mut self,
        state: &mut PaletteState,
        read: impl FnOnce() -> Option<RoomKeysRecord>,
    ) -> bool {
        if !matches!(self, Self::Idle) {
            return false;
        }
        let read_at = state.now();
        *self = Self::Done { read_at };
        state.apply_room_keys_record(read(), read_at)
    }

    fn reread_if_due<R>(&mut self, state: &PaletteState, read: impl FnOnce() -> R)
    where
        R: FnOnce() -> Option<RoomKeysRecord> + Send + 'static,
    {
        let Self::Done { read_at } = *self else {
            return;
        };
        if state.room_keys_reread_in(read_at, state.now()) == Some(Duration::ZERO) {
            *self = Self::spawn(read(), state.now());
        }
    }

    fn reread_deadline(&self, state: &PaletteState, now: Timestamp) -> Option<Duration> {
        let Self::Done { read_at } = *self else {
            return None;
        };
        state.room_keys_reread_in(read_at, now)
    }

    fn poll(&mut self, state: &mut PaletteState) -> bool {
        let Self::Pending { rx, read_at } = self else {
            return false;
        };
        let read_at = *read_at;
        let record = match rx.try_recv() {
            Ok(record) => Some(record),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        *self = Self::Done { read_at };
        record.is_some_and(|record| state.apply_room_keys_record(record, read_at))
    }
}

enum CatalogLoader {
    Idle,
    Pending {
        rx: mpsc::Receiver<Arc<CommandCatalogCache>>,
        keys_generation: u64,
    },
    Done,
}

impl CatalogLoader {
    fn new() -> Self {
        Self::Idle
    }

    fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    fn ensure_started(&mut self, state: &mut PaletteState, now: Instant) -> bool {
        if !matches!(self, Self::Idle) {
            return false;
        }
        let room_keymap = state.room_keys().room_keymap.clone();
        self.start_with(state, now, move || {
            Arc::new(CommandCatalogCache::build(room_keymap))
        })
    }

    fn start_with(
        &mut self,
        state: &mut PaletteState,
        now: Instant,
        work: impl FnOnce() -> Arc<CommandCatalogCache> + Send + 'static,
    ) -> bool {
        if !matches!(self, Self::Idle) {
            return false;
        }
        let keys_generation = state.keys_generation();
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("palette-catalog-load".into())
            .spawn(move || {
                let _ = tx.send(work());
            }) {
            Ok(_) => {
                *self = Self::Pending {
                    rx,
                    keys_generation,
                };
                state.begin_catalog_load(now)
            }
            Err(_) => {
                *self = Self::Done;
                state.fallback_catalog_load_sync()
            }
        }
    }

    fn poll(&mut self, state: &mut PaletteState) -> bool {
        let Self::Pending {
            rx,
            keys_generation,
        } = self
        else {
            return false;
        };
        let keys_generation = *keys_generation;
        match rx.try_recv() {
            Ok(cache) => match state.finish_catalog_load(cache, keys_generation) {
                CatalogLoadApply::Applied { dirty } => {
                    *self = Self::Done;
                    dirty
                }
                CatalogLoadApply::StaleKeymap => {
                    *self = Self::Idle;
                    self.ensure_started(state, Instant::now())
                }
            },
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                *self = Self::Done;
                state.fallback_catalog_load_sync()
            }
        }
    }
}

fn load_closed_rows(
    workspace: &ResolvedWorkspace,
    state_paths: &StatePaths,
    runtime: &RuntimePaths,
    live: &SidebarSnapshot,
    now: Timestamp,
) -> std::result::Result<Vec<ClosedRow>, String> {
    let worktree_cfg = MachineConfig::load_settings_lenient()
        .agents
        .worktree
        .clone();
    let worktree_name = |recorded: &Path| -> Option<String> {
        rimz::worktree::worktree_name_for_path(workspace, &worktree_cfg, recorded)
            .map(ToOwned::to_owned)
    };
    let reader = rimz::address::AddressContext {
        channel: None,
        origin: rimz::address::ChannelOrigin::Stamped,
    };
    let (agents, audit_agents) = rimz::address::closed::closed_roster(
        state_paths,
        runtime,
        live,
        &reader,
        now,
        CLOSED_WINDOW,
        worktree_name,
    )
    .map_err(|err| err.to_string())?;
    let peers: Vec<&rimz::agents::AgentState> =
        audit_agents.iter().chain(live.agents.iter()).collect();
    let mut definitions: Option<
        Option<(
            rimz::config::Selection,
            rimz::config::effective::LaunchAgents,
        )>,
    > = None;
    let mut rows = Vec::with_capacity(agents.len());
    for agent in agents {
        let state_row = if agent.blocked.is_some() {
            None
        } else {
            live.agents
                .iter()
                .find(|candidate| {
                    candidate.kind == agent.kind && candidate.agent_id == agent.session
                })
                .or_else(|| {
                    audit_agents.iter().find(|candidate| {
                        candidate.kind == agent.kind && candidate.agent_id == agent.session
                    })
                })
        };
        let session_backed = agent.blocked.is_some()
            || state_row.is_none_or(rimz::harness::resume::resume_session_present);
        let recorded_profile = state_row
            .and_then(|row| row.profile.as_deref())
            .or(agent.profile.as_deref())
            .filter(|s| !s.is_empty());
        let needs_config_check = agent.blocked.is_none()
            && session_backed
            && (recorded_profile.is_some() || agent.team.as_deref().is_some_and(|s| !s.is_empty()));
        let seat_config = if needs_config_check
            && let Some((selection, effective)) = definitions
                .get_or_insert_with(|| {
                    let machine = MachineConfig::load().ok()?;
                    let effective =
                        rimz::config::effective::load(&machine, &workspace.project_root).ok()?;
                    let selection = rimz::config::Selection::new(&machine.tiers);
                    Some((selection, effective))
                })
                .as_ref()
        {
            rimz::harness::resume::check_recorded_seat_config(
                effective,
                selection,
                state_row,
                &peers,
                &agent.kind,
                recorded_profile,
                agent.team.as_deref(),
                agent.role.as_deref(),
                agent.parent.is_some(),
            )
        } else {
            rimz::harness::resume::RecordedSeatConfig::Ready
        };
        rows.push(ClosedRow::new(agent, session_backed).with_seat_config(seat_config));
    }
    Ok(rows)
}

fn loop_poll_timeout(loader: &LaunchLoader, launching: bool, preview_busy: bool) -> Duration {
    let mut timeout = loader.poll_timeout(EVENT_POLL);
    if launching {
        timeout = timeout.min(crate::cli::spinner::SPINNER_TICK);
    }
    if preview_busy {
        timeout = timeout.min(LAUNCH_POLL_INTERVAL);
    }
    timeout
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum SeedMode {
    #[default]
    Cards,
    Commands,
    Worktrees,
    New,
    Keys,
}

impl SeedMode {
    fn mode(self) -> Mode {
        match self {
            Self::Cards | Self::Worktrees => Mode::Cards,
            Self::Commands => Mode::Commands,
            Self::New => Mode::New,
            Self::Keys => Mode::Keys,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Cards => "cards",
            Self::Commands => "commands",
            Self::Worktrees => "worktrees",
            Self::New => "new",
            Self::Keys => "keys",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Cards,
    Commands,
    New,
    Keys,
}

impl Mode {
    fn from_query(query: &str) -> Self {
        match query.chars().next() {
            Some('>') => Self::Commands,
            Some('+') => Self::New,
            Some('?') => Self::Keys,
            _ => Self::Cards,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Cards => "",
            Self::Commands => ">",
            Self::New => "+",
            Self::Keys => "?",
        }
    }
}

#[derive(Debug, Args)]
pub(super) struct PaletteArgs {
    /// Seed the query: cards, > commands, # worktrees, + new agent, or ? keys.
    #[arg(long, value_enum, default_value = "cards")]
    mode: SeedMode,
    /// Address this room rather than the current directory's room.
    #[arg(long)]
    session_name: Option<String>,
    /// Opener pane whose card Commands targets and New uses for the default checkout.
    #[arg(long)]
    from_pane: Option<PaneId>,
    #[arg(long, hide = true)]
    focus_pane: Option<PaneId>,
    /// Open in a centred multiplexer popup.
    #[arg(long)]
    popup: bool,
    #[arg(long, hide = true)]
    popup_child: bool,
    /// Attached tmux client to open on (tmux only).
    #[arg(long, requires = "popup")]
    client: Option<String>,
    /// With --mode new, seed -w --from-trunk in the query.
    #[arg(long)]
    new_worktree: bool,
    /// Run this room's last palette launch again, or open New mode if none exists.
    #[arg(long, conflicts_with_all = ["mode", "new_worktree"])]
    repeat: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LastLaunchKind {
    #[default]
    Agent,
    Team,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LastLaunch {
    #[serde(default)]
    kind: LastLaunchKind,
    args: Vec<String>,
    launched_at: u64,
}

fn last_launch_kind(args: &[String]) -> LastLaunchKind {
    if args.first().map(String::as_str) == Some("teams")
        && args.get(1).map(String::as_str) == Some("launch")
    {
        LastLaunchKind::Team
    } else {
        LastLaunchKind::Agent
    }
}

fn check_new_worktree(mode: SeedMode, new_worktree: bool) -> Result<()> {
    if new_worktree && mode != SeedMode::New {
        return Err(UsageError::new("--new-worktree needs --mode new".to_owned()).into());
    }
    Ok(())
}

fn read_last_launch_record(path: &Path) -> Option<LastLaunch> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<LastLaunch>(&bytes).ok())
        .filter(|record| !record.args.is_empty())
}

#[cfg(test)]
fn read_last_launch(path: &Path) -> Option<Vec<String>> {
    read_last_launch_record(path).map(|record| record.args)
}

fn record_last_launch_if_succeeded(path: &Path, args: &[String], outcome: &LaunchChildOutcome) {
    if matches!(outcome, LaunchChildOutcome::Success) {
        let record = LastLaunch {
            kind: last_launch_kind(args),
            args: args.to_vec(),
            launched_at: rimz::utils::time::unix_now_ms(),
        };
        if let Err(error) = rimz::disk::atomic::write_temp_then_rename_cache(path, &record) {
            tracing::warn!(%error, path = %path.display(), "cannot record the palette launch");
        }
    }
}

const DRAFT_SAVE_DEBOUNCE: Duration = Duration::from_secs(1);

fn read_palette_draft(path: &Path) -> Option<PaletteDraft> {
    let bytes = std::fs::read(path).ok()?;
    let mut draft: PaletteDraft = serde_json::from_slice(&bytes).ok()?;
    if !has_new_draft_options(&draft.query) || draft.updated_at_timestamp().is_none() {
        return None;
    }
    draft.cursor = clamp_char_boundary(&draft.query, draft.cursor);
    draft.target_name = draft.target_name.filter(|name| !name.trim().is_empty());
    draft.selected_id = draft.selected_id.filter(|id| !id.trim().is_empty());
    Some(draft)
}

fn same_draft_content(a: Option<&PaletteDraft>, b: Option<&PaletteDraft>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.same_content(b),
        (None, None) => true,
        _ => false,
    }
}

struct DraftKeeper {
    path: PathBuf,
    last_disk: Option<PaletteDraft>,
    pending: Option<(Option<PaletteDraft>, Instant)>,
}

impl DraftKeeper {
    fn new(path: PathBuf, initial: Option<PaletteDraft>) -> Self {
        Self {
            path,
            last_disk: initial,
            pending: None,
        }
    }

    fn observe(&mut self, state: &PaletteState, now: Instant, now_ms: u64) {
        let desired = state.desired_draft();
        if same_draft_content(desired.as_ref(), self.last_disk.as_ref()) {
            self.pending = None;
            return;
        }
        if state.is_running_new_draft_launch() {
            self.pending = None;
            self.apply(desired, now_ms);
            return;
        }
        if let Some((pending, due_at)) = &self.pending
            && same_draft_content(pending.as_ref(), desired.as_ref())
        {
            if now >= *due_at {
                let desired = self.pending.take().and_then(|(desired, _)| desired);
                self.apply(desired, now_ms);
            }
            return;
        }
        self.pending = Some((desired, now.checked_add(DRAFT_SAVE_DEBOUNCE).unwrap_or(now)));
    }

    fn deadline(&self, now: Instant) -> Option<Duration> {
        self.pending
            .as_ref()
            .map(|(_, due_at)| due_at.saturating_duration_since(now))
    }

    fn flush(&mut self, state: &PaletteState, now_ms: u64) {
        self.pending = None;
        let desired = state.desired_draft();
        if !same_draft_content(desired.as_ref(), self.last_disk.as_ref()) {
            self.apply(desired, now_ms);
        }
    }

    fn apply(&mut self, mut desired: Option<PaletteDraft>, now_ms: u64) {
        let is_new_edit = desired.as_ref().is_some_and(|draft| draft.updated_at == 0);
        if !is_new_edit
            && let Some(on_disk) = read_palette_draft(&self.path)
            && !same_draft_content(Some(&on_disk), self.last_disk.as_ref())
        {
            self.last_disk = desired;
            return;
        }
        let result = match desired.as_mut() {
            Some(draft) => {
                if draft.updated_at == 0 {
                    draft.updated_at = now_ms;
                }
                rimz::disk::atomic::write_private_temp_then_rename(&self.path, draft)
                    .map_err(|err| err.to_string())
            }
            None => match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err.to_string()),
            },
        };
        if let Err(error) = result {
            tracing::warn!(%error, path = %self.path.display(), "cannot update the palette draft");
        }
        self.last_disk = desired;
    }
}

fn extract_prompt_and_target(args: &[String]) -> Option<(String, String)> {
    let [cmd, sub, ..] = args else {
        return None;
    };
    if cmd == "teams" && sub == "launch" {
        let TeamDraftParse::Ready(draft) = TeamDraft::parse(&command_line(args)) else {
            return None;
        };
        let slots = draft.slots();
        let prompt = slots.prompt.filter(|text| !text.is_empty())?;
        return (!slots.team.is_empty()).then(|| (slots.team.to_owned(), prompt.to_owned()));
    }
    if cmd == "agents" && sub == "launch" {
        let DraftParse::Ready(draft) = LaunchDraft::parse(&command_line(args)) else {
            return None;
        };
        let slots = draft.slots();
        let prompt = slots.prompt.filter(|text| !text.is_empty())?;
        return (!slots.spec.is_empty()).then(|| (slots.spec.to_owned(), prompt.to_owned()));
    }
    None
}

const PROMPT_HISTORY_DELETED_NOTICE: &str = "prompt history is off; deleted prompts.jsonl";

fn purge_prompt_history_for_disabled() -> Option<Notice> {
    match rimz::prompt_history::delete() {
        Ok(true) => Some(Notice {
            tone: NoticeTone::Muted,
            text: PROMPT_HISTORY_DELETED_NOTICE.to_owned(),
        }),
        Ok(false) => None,
        Err(error) => Some(Notice {
            tone: NoticeTone::Alarm,
            text: format!("could not delete prompts.jsonl: {error}"),
        }),
    }
}

fn purge_prompt_history_if_disabled() -> Option<Notice> {
    if rimz::prompt_history::is_enabled() {
        return None;
    }
    purge_prompt_history_for_disabled()
}

fn record_prompt_history_if_succeeded(
    args: &[String],
    outcome: &LaunchChildOutcome,
    now: Timestamp,
) {
    if !matches!(outcome, LaunchChildOutcome::Success) {
        return;
    }
    let Some((target, prompt)) = extract_prompt_and_target(args) else {
        return;
    };
    if let Err(error) = rimz::prompt_history::record(&prompt, &target, now) {
        tracing::warn!(%error, "cannot record palette prompt history");
    }
}

pub(super) fn run(args: PaletteArgs, globals: &GlobalFlags) -> Result<()> {
    check_new_worktree(args.mode, args.new_worktree)?;
    require_terminal(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        args.popup,
    )?;
    let ctx = match &args.session_name {
        Some(session) => {
            let record = rimz::room::session::workspace_record_for_session(session)?
                .with_context(|| super::no_room(format_args!("for session {session}")))?;
            Ctx::for_workspace(record.workspace_id, globals.mux)?
        }
        None => Ctx::open(globals)?,
    };
    let mux = match &args.session_name {
        Some(session) => super::render::room::present_mux_pick(
            rimz::room::session::pick_mux_for_session(session, globals.mux),
        )?,
        None => rimz::mux::auto_detect_backend(globals.mux.or(ctx.workspace.mux_hint))?,
    };
    let (opener, focus_source) = resolve_palette_panes(&args, rimz::mux::own_pane_id(mux));
    if !args.popup {
        let mode = if args.repeat {
            SeedMode::New
        } else {
            args.mode
        };
        return run_terminal(
            &ctx,
            mode,
            mux,
            opener,
            args.new_worktree,
            args.repeat,
            args.popup_child,
        );
    }
    let backend = rimz::mux::backend_for(mux);
    let mut typing_pane = None;
    let client = match mux {
        MuxName::Tmux => {
            let read_view = || {
                backend.client_view(ClientFocusOptions {
                    session_name: Some(ctx.workspace.session_name.clone()),
                    ..Default::default()
                })
            };
            let view = if args.client.is_none() {
                read_view()?
            } else if cfg!(target_os = "linux") {
                read_view().unwrap_or_else(|error| {
                    tracing::debug!(
                        %error, "cannot read palette client's pane for typing exclusion"
                    );
                    ClientView::default()
                })
            } else {
                ClientView::default()
            };
            let client = popup_client(&ctx.workspace.session_name, args.client.as_deref(), &view)?;
            typing_pane = view
                .clients
                .iter()
                .find(|view| matches!(&view.client_id, MuxClientId::Tmux(name) if *name == client))
                .map(|view| view.pane_id.clone());
            Some(client)
        }
        MuxName::Zellij => {
            if args.client.is_some() {
                bail!("--client is only supported with --mux tmux");
            }
            None
        }
    };
    let request = PopupRequest {
        session_name: ctx.workspace.session_name.clone(),
        program: std::env::current_exe()?.to_string_lossy().into_owned(),
        args: popup_args(&args, &ctx.workspace.session_name, mux, opener.as_ref()),
        cwd: ctx.workspace.project_root.clone(),
        client,
        anchor_pane: focus_source,
        runtime_paths: Some(ctx.store.runtime_paths().clone()),
        size: ThemeConfig::load_lenient().display.popup,
    };
    if let Some(pane) = &typing_pane {
        rimz::mux::exclude_pane_input(ctx.store.runtime_paths(), pane);
    }
    let result = backend.open_popup(&request);
    if let Some(pane) = &typing_pane {
        rimz::mux::exclude_pane_input(ctx.store.runtime_paths(), pane);
    }
    let outcome = result?;
    if let PopupOutcome::Revealed(pane) = outcome
        && let Some(tab) = reopen_tab(&args)
    {
        tab_select::send(ctx.store.runtime_paths(), &pane, tab);
    }
    Ok(())
}

fn resolve_palette_panes(
    args: &PaletteArgs,
    own_pane: Option<PaneId>,
) -> (Option<PaneId>, Option<PaneId>) {
    let opener_source = if args.popup_child || args.focus_pane.is_some() {
        args.from_pane.clone()
    } else {
        args.from_pane.clone().or_else(|| own_pane.clone())
    };
    let focus_source = args
        .focus_pane
        .clone()
        .or_else(|| args.from_pane.clone())
        .or(own_pane);
    (accepted_opener(opener_source), focus_source)
}

fn accepted_opener(pane: Option<PaneId>) -> Option<PaneId> {
    pane.filter(|pane| {
        !matches!(
            rimz::mux::zellij::pane_topology::ZellijPaneId::try_from(pane),
            Ok(rimz::mux::zellij::pane_topology::ZellijPaneId::Plugin(_))
        )
    })
}

fn require_terminal(terminal: bool, popup: bool) -> Result<()> {
    if !terminal && !popup {
        bail!("rimz palette needs a terminal; run `rimz palette --popup`");
    }
    Ok(())
}

fn popup_client(session: &str, explicit: Option<&str>, view: &ClientView) -> Result<String> {
    if let Some(client) = explicit {
        return Ok(client.to_owned());
    }
    let mut clients = view
        .clients
        .iter()
        .filter_map(|client| match &client.client_id {
            MuxClientId::Tmux(name) => Some(name),
            MuxClientId::Zellij(_) => None,
        });
    let Some(client) = clients.next() else {
        bail!("no client is attached to session {session}; attach with `rimz attach`");
    };
    if clients.next().is_some() {
        bail!("several clients are attached to session {session}; pass --client <name>");
    }
    Ok(client.clone())
}

fn popup_args(
    args: &PaletteArgs,
    session: &str,
    mux: MuxName,
    opener: Option<&PaneId>,
) -> Vec<String> {
    let mut argv = vec!["palette".to_owned()];
    if args.repeat {
        argv.push("--repeat".to_owned());
    } else {
        argv.extend(["--mode".to_owned(), args.mode.name().to_owned()]);
    }
    if args.new_worktree {
        argv.push("--new-worktree".to_owned());
    }
    argv.extend([
        "--session-name".to_owned(),
        session.to_owned(),
        "--mux".to_owned(),
        mux.to_string(),
        "--popup-child".to_owned(),
    ]);
    if let Some(opener) = opener {
        argv.extend(["--from-pane".to_owned(), opener.to_string()]);
    }
    argv
}

fn spawn_launch_in_frame(
    ctx: &Ctx,
    mux: MuxName,
    state: &mut PaletteState,
    pending: PendingLaunch,
    record_last_launch: bool,
) -> Option<RunningLaunch> {
    state.begin_launch(pending.summary);
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(err) => {
            state.finish_launch(pending.plan.spawn_error_outcome(err.to_string()));
            return None;
        }
    };
    match RunningLaunch::spawn_plan(
        &program,
        &ctx.workspace,
        mux,
        state.split_opener(),
        pending.plan,
        record_last_launch,
    ) {
        Ok(running) => Some(running),
        Err(outcome) => {
            state.finish_launch(outcome);
            None
        }
    }
}

fn reopen_tab(args: &PaletteArgs) -> Option<Mode> {
    (!args.repeat).then(|| args.mode.mode())
}

const MAX_COALESCED_WHEEL_EVENTS: usize = 64;
const ESC_HOLD_WINDOW: Duration = Duration::from_millis(30);

fn is_wheel_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight,
            ..
        })
    )
}

fn is_lone_esc_press(event: &Event) -> bool {
    matches!(
        event,
        Event::Key(KeyEvent {
            code: KeyCode::Esc,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            ..
        })
    )
}

struct LoopDriver {
    dirty: bool,
    dirty_from_input: bool,
    first_frame_drawn: bool,
    page_size: usize,
    body_width: usize,
    defer_first_refresh: bool,
    next_refresh: Instant,
    pending_event: Option<Event>,
    was_dropping_tab_select: bool,
}

impl LoopDriver {
    fn new(defer_first_refresh: bool, next_refresh: Instant) -> Self {
        Self {
            dirty: true,
            dirty_from_input: false,
            first_frame_drawn: false,
            page_size: 1,
            body_width: 78,
            defer_first_refresh,
            next_refresh,
            pending_event: None,
            was_dropping_tab_select: false,
        }
    }

    fn record_tab_select_gate(&mut self, state: &PaletteState) {
        self.was_dropping_tab_select |= state.drops_tab_select();
    }

    fn mark_dirty(&mut self, changed: bool) {
        self.dirty |= changed;
    }

    fn apply_launch_outcome(
        &mut self,
        state: &mut PaletteState,
        outcome: LaunchChildOutcome,
        at: Instant,
    ) {
        state.finish_launch_at(outcome, at);
        if state.is_waiting_continue_focus() {
            self.next_refresh = at;
        }
        self.dirty = true;
    }

    fn tick_launch(&mut self, state: &mut PaletteState, elapsed: Duration, frame: usize) -> bool {
        let changed = state.tick_launch(elapsed, frame);
        self.mark_dirty(changed);
        changed
    }

    fn poll_continue_focus(
        &mut self,
        now: Instant,
        state: &mut PaletteState,
        runner: impl FnOnce(&Action) -> ChildOutcome,
    ) {
        match state.poll_continue_focus(now) {
            ContinueFocusDecision::Idle | ContinueFocusDecision::Waiting => {}
            ContinueFocusDecision::TimedOut => {
                self.dirty = true;
            }
            ContinueFocusDecision::Focus(pane) => {
                let action = Action {
                    args: vec!["pane".to_owned(), "focus".to_owned(), pane.to_string()],
                    effect: Effect::Act,
                };
                let outcome = runner(&action);
                state.finish_continue_focus(outcome);
                self.dirty = true;
            }
        }
    }

    #[cfg(test)]
    fn poll_launch(
        &mut self,
        running_launch: &mut Option<RunningLaunch>,
        last_launch: &Path,
        state: &mut PaletteState,
    ) {
        self.poll_launch_at(running_launch, last_launch, state, None);
    }

    fn poll_launch_at(
        &mut self,
        running_launch: &mut Option<RunningLaunch>,
        last_launch: &Path,
        state: &mut PaletteState,
        now: Option<Instant>,
    ) {
        let Some(running) = running_launch.as_mut() else {
            return;
        };
        if let Some(event) = running.poll() {
            match event {
                LaunchPollEvent::Ask(ask) => {
                    state.open_launch_ask_with_context_at(
                        ask,
                        running.active_args(),
                        running.continue_ask_context(),
                        now,
                    );
                    self.dirty = true;
                }
                LaunchPollEvent::Exited(outcome) => {
                    let launched_args = running.active_args().to_vec();
                    let should_record = running.should_record_last_launch();
                    let was_declining = running.is_declining();
                    *running_launch = None;
                    if should_record {
                        record_last_launch_if_succeeded(last_launch, &launched_args, &outcome);
                        record_prompt_history_if_succeeded(
                            &launched_args,
                            &outcome,
                            Timestamp::now(),
                        );
                    }
                    if !(was_declining
                        && !state.is_launching()
                        && matches!(outcome, LaunchChildOutcome::Declined))
                    {
                        self.apply_launch_outcome(state, outcome, now.unwrap_or_else(Instant::now));
                    }
                }
            }
        } else if (!running.is_declining() || state.is_launching()) && state.launch_ask().is_none()
        {
            let elapsed = running.elapsed();
            let tick_nanos = crate::cli::spinner::SPINNER_TICK.as_nanos().max(1);
            let frame = (elapsed.as_nanos() / tick_nanos) as usize;
            self.tick_launch(state, elapsed, frame);
        }
    }

    #[cfg(test)]
    fn draw_if_dirty<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        state: &mut PaletteState,
        theme: &PaletteTheme,
    ) -> Result<(bool, Vec<PreviewRequest>)>
    where
        B::Error: std::error::Error + Send + Sync + 'static,
    {
        self.draw_if_dirty_at(terminal, state, theme, None)
    }

    fn draw_if_dirty_at<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        state: &mut PaletteState,
        theme: &PaletteTheme,
        now: Option<Instant>,
    ) -> Result<(bool, Vec<PreviewRequest>)>
    where
        B::Error: std::error::Error + Send + Sync + 'static,
    {
        if !self.dirty {
            return Ok((false, Vec::new()));
        }
        let mut outcome = RenderOutcome::default();
        terminal.draw(|frame| {
            self.page_size = ui::body_height(frame.area());
            self.body_width = ui::body_width(frame.area());
            outcome = render(frame, state, theme);
        })?;
        let from_input = self.dirty_from_input;
        self.dirty = false;
        self.dirty_from_input = false;
        state.commit_frame_hits(outcome.hits, now, from_input);
        if !self.first_frame_drawn {
            self.first_frame_drawn = true;
            #[cfg(feature = "testkit")]
            record_palette_first_frame();
        }
        Ok((true, outcome.preview_needed))
    }

    fn start_closed_if_ready<T>(
        &mut self,
        state: &mut PaletteState,
        closed_loader: &mut ClosedLoader,
        snapshot: Option<&T>,
        start: impl FnOnce(&mut ClosedLoader, &T, &mut PaletteState) -> bool,
    ) {
        if !self.first_frame_drawn || !matches!(closed_loader, ClosedLoader::Idle) {
            return;
        }
        let should_start = match state.mode() {
            Mode::Cards | Mode::Commands => state.worktree_scope_query().is_none(),
            Mode::New => state.new_draft_targets_partly_live_lane(),
            Mode::Keys => false,
        };
        if should_start && let Some(snapshot) = snapshot {
            self.mark_dirty(start(closed_loader, snapshot, state));
        }
    }

    fn start_catalog_if_ready(
        &mut self,
        state: &mut PaletteState,
        loader: &mut CatalogLoader,
        now: Instant,
        start: impl FnOnce(&mut CatalogLoader, &mut PaletteState, Instant) -> bool,
    ) {
        if self.first_frame_drawn && state.mode() == Mode::Commands && state.is_catalog_deferred() {
            self.mark_dirty(start(loader, state, now));
        }
    }

    fn load_room_keymap_if_ready(&mut self, state: &mut PaletteState) {
        if self.first_frame_drawn {
            self.mark_dirty(state.ensure_room_keymap_loaded());
        }
    }

    fn load_keys_before_draw(
        &mut self,
        state: &mut PaletteState,
        loader: &mut AppliedKeysLoader,
        read: impl FnOnce() -> Option<RoomKeysRecord> + Send + 'static,
    ) {
        if state.take_room_keys_reload_needed() {
            *loader = AppliedKeysLoader::new();
        }
        if state.mode() == Mode::Keys {
            self.mark_dirty(state.ensure_keys_loaded());
            self.load_applied_keys(state, loader, read);
        }
    }

    fn load_applied_keys(
        &mut self,
        state: &mut PaletteState,
        loader: &mut AppliedKeysLoader,
        read: impl FnOnce() -> Option<RoomKeysRecord> + Send + 'static,
    ) {
        if state.mode() == Mode::Keys {
            self.mark_dirty(loader.read_now(state, read));
        } else if self.first_frame_drawn {
            loader.start_with(state, read);
        }
    }

    #[cfg(test)]
    fn apply_event(
        &mut self,
        event: Option<Event>,
        state: &mut PaletteState,
    ) -> Option<KeyOutcome> {
        self.apply_event_at(event, state, None)
    }

    fn take_pending_event(&mut self) -> Option<Event> {
        self.pending_event.take()
    }

    fn next_palette_event<E>(
        &mut self,
        timeout: Duration,
        dropping_tab_select: bool,
        mut take_tab_select: impl FnMut() -> Option<Mode>,
        mut poll_terminal: impl FnMut(Duration) -> std::result::Result<bool, E>,
        mut read_terminal: impl FnMut() -> std::result::Result<Event, E>,
    ) -> std::result::Result<Option<PaletteEvent>, E> {
        if self.was_dropping_tab_select && !dropping_tab_select {
            let _ = take_tab_select();
        }
        self.was_dropping_tab_select = dropping_tab_select;
        if let Some(tab) = take_tab_select() {
            return Ok(Some(PaletteEvent::SelectTab(tab)));
        }
        let event = if let Some(pending) = self.take_pending_event() {
            pending
        } else {
            if !poll_terminal(timeout)? {
                return Ok(take_tab_select().map(PaletteEvent::SelectTab));
            }
            if let Some(tab) = take_tab_select() {
                return Ok(Some(PaletteEvent::SelectTab(tab)));
            }
            read_terminal()?
        };
        if is_lone_esc_press(&event) && poll_terminal(ESC_HOLD_WINDOW)? {
            let next = read_terminal()?;
            if let Event::Key(mut key) = next
                && key.kind == KeyEventKind::Press
                && key.code != KeyCode::Esc
                && !key.modifiers.contains(KeyModifiers::ALT)
            {
                key.modifiers |= KeyModifiers::ALT;
                return Ok(Some(PaletteEvent::Terminal(Event::Key(key))));
            }
            self.pending_event = Some(next);
        }
        Ok(Some(PaletteEvent::Terminal(event)))
    }

    fn apply_event_with_coalescing<E>(
        &mut self,
        first: Option<Event>,
        state: &mut PaletteState,
        mut now_fn: impl FnMut() -> Instant,
        mut try_read_ready: impl FnMut() -> std::result::Result<Option<Event>, E>,
    ) -> std::result::Result<Option<KeyOutcome>, E> {
        let Some(first) = first else {
            return Ok(None);
        };
        let first_is_wheel = is_wheel_event(&first);
        let mut outcome = self.apply_event_at(Some(first), state, Some(now_fn()));
        if !first_is_wheel {
            return Ok(outcome);
        }
        for _ in 1..MAX_COALESCED_WHEEL_EVENTS {
            let Some(next) = try_read_ready()? else {
                break;
            };
            if is_wheel_event(&next) {
                let next_outcome = self.apply_event_at(Some(next), state, Some(now_fn()));
                if next_outcome.is_some() {
                    outcome = next_outcome;
                }
            } else if matches!(next, Event::Mouse(_)) && state.ignores_non_wheel_mouse() {
                let _ = self.apply_event_at(Some(next), state, Some(now_fn()));
            } else if state.is_busy_without_ask()
                && !matches!(next, Event::Resize(_, _))
                && !is_lone_esc_press(&next)
            {
                let next_outcome = self.apply_event_at(Some(next), state, Some(now_fn()));
                if next_outcome.is_some() {
                    outcome = next_outcome;
                    break;
                }
            } else {
                self.pending_event = Some(next);
                break;
            }
        }
        Ok(outcome)
    }

    fn apply_event_at(
        &mut self,
        event: Option<Event>,
        state: &mut PaletteState,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        let event = event?;
        self.apply_palette_event_at(event.into(), state, now)
    }

    fn apply_palette_event_at(
        &mut self,
        event: PaletteEvent,
        state: &mut PaletteState,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        let is_resize = matches!(event, PaletteEvent::Terminal(Event::Resize(_, _)));
        let is_paste = matches!(event, PaletteEvent::Terminal(Event::Paste(_)));
        let ignore_paste_dirty = is_paste
            && (state.is_viewport_too_small()
                || state.is_busy_without_ask()
                || state.launch_ask().is_some());
        let outcome = state.handle_event(event, self.page_size, now);
        if is_resize {
            self.dirty = true;
        } else if (is_paste && !ignore_paste_dirty) || outcome.is_some() {
            self.dirty = true;
            self.dirty_from_input = true;
        }
        outcome
    }
}

fn seed_palette_state(mode: SeedMode, opener: Option<PaneId>, session_name: &str) -> PaletteState {
    let mut state = PaletteState::new(mode.mode(), opener, session_name);
    if mode == SeedMode::Worktrees {
        state.set_query("#".to_owned());
    }
    state
}

fn open_palette_state(mode: SeedMode, opener: Option<PaneId>, session_name: &str) -> PaletteState {
    let mut state = seed_palette_state(mode, opener, session_name);
    state.defer_catalog_load();
    if let Some(notice) = purge_prompt_history_if_disabled() {
        state.set_prompt_history_notice(notice);
    }
    state
}

fn resolve_palette_theme(
    config: &ThemeConfig,
    no_color: bool,
    detected_truecolor: &mut Option<bool>,
) -> PaletteTheme {
    let truecolor = if !no_color && matches!(config.effective_theme_mode(), ThemeMode::Auto) {
        *detected_truecolor.get_or_insert_with(rimz::tui::truecolor)
    } else {
        false
    };
    PaletteTheme::resolve(config, truecolor, no_color)
}

fn run_terminal(
    ctx: &Ctx,
    mode: SeedMode,
    mux: MuxName,
    opener: Option<PaneId>,
    new_worktree: bool,
    repeat: bool,
    popup_child: bool,
) -> Result<()> {
    let config_watch = ConfigWatch::new(
        MachineConfig::config_path(),
        MachineConfig::theme_path(),
        rimz::mux::room_settings::keys_record_path(ctx.runtime(), mux),
    );
    let mut state = open_palette_state(mode, opener, &ctx.workspace.session_name)
        .with_mux(mux)
        .with_config_watch(config_watch);
    let draft_path = ctx.runtime().palette_draft_path();
    let initial_draft = read_palette_draft(&draft_path);
    let mut draft_keeper = DraftKeeper::new(draft_path, initial_draft.clone());
    if let Some(draft) = initial_draft {
        state.set_kept_draft_offer(draft);
    }
    if !repeat && mode == SeedMode::New && new_worktree {
        state.seed_new_worktree();
    }
    let result = run_terminal_loop(
        ctx,
        mode,
        mux,
        repeat,
        popup_child,
        &mut state,
        &mut draft_keeper,
    );
    draft_keeper.flush(&state, rimz::utils::time::unix_now_ms());
    result
}

fn run_terminal_loop(
    ctx: &Ctx,
    mode: SeedMode,
    mux: MuxName,
    repeat: bool,
    popup_child: bool,
    state: &mut PaletteState,
    draft_keeper: &mut DraftKeeper,
) -> Result<()> {
    let mut guard = Some(TerminalModeGuard::enable_with_paste(
        MouseCapture::Stdout,
        Screen::Alternate,
        BracketedPaste::On,
    )?);
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    // Clear directly instead of calling `terminal.clear()`, which queries cursor position with
    // ESC[6n and blocks startup on a terminal round-trip (or times out on non-answering PTYs).
    execute!(
        io::stdout(),
        terminal::Clear(ClearType::All),
        cursor::MoveTo(0, 0)
    )?;
    let no_color = rimz::tui::no_color();
    let mut saved_theme_config = ThemeConfig::load_lenient();
    let mut detected_truecolor: Option<bool> = None;
    let mut saved_theme =
        resolve_palette_theme(&saved_theme_config, no_color, &mut detected_truecolor);
    let mut preview_theme_cache: Option<(String, PaletteTheme)> = None;
    let last_launch = ctx.runtime().palette_last_launch_path();
    let tab_select_endpoint = popup_child
        .then(|| rimz::mux::own_pane_id(mux))
        .flatten()
        .and_then(|pane| TabSelectEndpoint::bind(ctx.runtime(), &pane));
    let mut running_launch: Option<RunningLaunch> = None;
    let mut running_explain: Option<RunningExplain> = None;
    let mut running_output: Option<RunningOutput> = None;
    let mut running_act: Option<RunningAct> = None;
    let mut reader =
        PublishedSnapshotReader::new(ctx.runtime().clone(), &ctx.workspace.session_name, None);
    let mut launch_loader = LaunchLoader::new();
    let mut closed_loader = ClosedLoader::new();
    let mut catalog_loader = CatalogLoader::new();
    let mut applied_keys_loader = AppliedKeysLoader::new();
    let read_applied_keys = || {
        let runtime = ctx.runtime().clone();
        move || rimz::mux::room_settings::applied_keys(&runtime, mux)
    };
    let mut team_seat_loader = TeamSeatLoader::new();
    let mut command_completer_loader = CommandCompleterLoader::new(
        Some(ctx.workspace.clone()),
        Some(ctx.store.paths().clone()),
        Some(ctx.runtime().clone()),
        Some(ctx.workspace.project_root.clone()),
    );
    let mut worktree_verdict_loader =
        WorktreeVerdictLoader::new(ctx.workspace.project_root.clone());
    let mut preview_worker = PreviewWorker::new();
    let mut last_snapshot: Option<Arc<SidebarSnapshot>> = None;
    let mut next_refresh = Instant::now();
    if repeat {
        let (_, snapshot) = refresh(state, &mut reader, ctx);
        if let Some(snapshot) = snapshot {
            last_snapshot = Some(Arc::clone(&snapshot));
            preview_worker.set_snapshot(Some(snapshot));
        }
        next_refresh = Instant::now() + REFRESH_INTERVAL;
        let opener_checkout = state.current_checkout();
        let prepared = read_last_launch_record(&last_launch).and_then(|record| {
            prepare_repeat_record(
                &record,
                &ctx.workspace.project_root,
                opener_checkout.as_deref(),
            )
        });
        match prepared {
            Some(replay) => {
                if let Some(pending) = start_repeat(state, replay) {
                    running_launch = spawn_launch_in_frame(ctx, mux, state, pending, true);
                }
            }
            None => state.set_repeat_none_notice(),
        }
    }
    // Opening in `+` draws the empty launch frame before reading the room snapshot or waiting
    // on profiles, overlapping the first snapshot read with the launch worker.
    let mut driver = LoopDriver::new(
        matches!(mode, SeedMode::New | SeedMode::Keys) && !repeat,
        next_refresh,
    );
    loop {
        driver.record_tab_select_gate(state);
        let now = Instant::now();
        driver.poll_launch_at(&mut running_launch, &last_launch, state, Some(now));
        driver.poll_continue_focus(now, state, |action| run_focus_child(ctx, mux, action));
        if state.output_view().is_none() {
            running_output = None;
        } else if let Some(running) = running_output.as_mut()
            && let Some(view) = state.output_view_mut()
        {
            let (changed, end) = running.poll_into(view);
            driver.mark_dirty(changed);
            if let Some(end) = end {
                running_output = None;
                state.finish_output_view_run(end);
            }
        }
        if let Some(running) = running_act.as_ref() {
            match running.poll() {
                ActPoll::Running { elapsed, frame } => {
                    driver.mark_dirty(state.tick_act(elapsed, frame));
                }
                ActPoll::Done(outcome) => {
                    running_act = None;
                    state.finish_act(outcome);
                    driver.mark_dirty(true);
                }
            }
        }
        if state.closed {
            return Ok(());
        }
        if state.tick_launch_ask(now) {
            if let Some(running) = running_launch.as_mut() {
                let _ = running.send_answer(true);
            }
            driver.mark_dirty(true);
        }
        if state.mode() == Mode::New {
            driver.mark_dirty(launch_loader.ensure_started(
                &ctx.workspace,
                ctx.runtime(),
                ctx.store.paths(),
                mux,
                state,
            ));
        }
        if state.mode() == Mode::Commands {
            driver.mark_dirty(state.ensure_commands_loaded(Timestamp::now()));
        }
        if driver.first_frame_drawn && !driver.defer_first_refresh && now >= driver.next_refresh {
            driver.mark_dirty(state.check_watched_config_files());
        }
        driver.load_keys_before_draw(state, &mut applied_keys_loader, read_applied_keys());
        if state.take_theme_reload_needed() {
            saved_theme_config = ThemeConfig::load_lenient();
            saved_theme =
                resolve_palette_theme(&saved_theme_config, no_color, &mut detected_truecolor);
            preview_theme_cache = None;
            driver.mark_dirty(true);
        }
        if let Some((req_id, completer)) = state.take_pending_command_completer() {
            command_completer_loader.request(req_id, completer);
        }
        if let Some(req_id) = state.take_pending_worktree_verdicts() {
            worktree_verdict_loader.request(req_id);
        }
        if state.command_field().is_none() {
            command_completer_loader.cancel();
        }
        if !state.is_worktree_command_field_open() {
            worktree_verdict_loader.cancel();
        }
        if let Some(result) = command_completer_loader.poll() {
            driver.mark_dirty(state.apply_command_completer_result(result));
        }
        if let Some(result) = worktree_verdict_loader.poll() {
            driver.mark_dirty(state.apply_worktree_verdicts(result));
        }
        driver.mark_dirty(state.tick_command_completer(now));
        driver.mark_dirty(launch_loader.poll(now, state, Some(&mut preview_worker)));
        driver.mark_dirty(closed_loader.poll(state));
        driver.mark_dirty(catalog_loader.poll(state));
        driver.mark_dirty(applied_keys_loader.poll(state));
        driver.mark_dirty(state.tick_catalog_loading(now));
        match state.pending_team_seat_load() {
            Some(team) => {
                team_seat_loader.ensure_started(ctx.workspace.project_root.clone(), team);
            }
            None => {
                team_seat_loader.cancel();
            }
        }
        if let Some((team, outcome)) = team_seat_loader.poll() {
            driver.mark_dirty(state.apply_team_seat_load(&team, outcome));
        }
        if state.plan_view().is_none() {
            running_explain = None;
        } else if let Some(explain) = running_explain.as_mut() {
            if let Some(outcome) = explain.poll() {
                running_explain = None;
                driver.mark_dirty(state.apply_explain_outcome(outcome, now));
            } else {
                driver.mark_dirty(state.tick_plan_loading(now));
            }
        }
        driver.mark_dirty(state.tick_preview_resolving(now));
        driver.mark_dirty(state.tick_ages(Timestamp::now()));
        applied_keys_loader.reread_if_due(state, read_applied_keys);
        match state.tick_revalidation(now) {
            RevalidationTick::Idle | RevalidationTick::Waiting => {}
            RevalidationTick::Redraw => driver.mark_dirty(true),
            RevalidationTick::TimedOut(launch) => {
                preview_worker.cancel_pending();
                running_launch = spawn_launch_in_frame(ctx, mux, state, launch, true);
                driver.mark_dirty(true);
            }
        }
        preview_worker.flush_due(now);
        let (preview_changed, checked_launch) = preview_worker.poll_checked_at(state, now);
        driver.mark_dirty(preview_changed);
        if let Some(launch) = checked_launch {
            preview_worker.cancel_pending();
            running_launch = spawn_launch_in_frame(ctx, mux, state, launch, true);
            driver.mark_dirty(true);
        }
        if !driver.defer_first_refresh && now >= driver.next_refresh {
            let (changed, snapshot) = refresh(state, &mut reader, ctx);
            driver.mark_dirty(changed);
            if let Some(snapshot) = snapshot {
                last_snapshot = Some(Arc::clone(&snapshot));
                preview_worker.set_snapshot(Some(snapshot));
            }
            let after_refresh = Instant::now();
            driver.poll_continue_focus(after_refresh, state, |action| {
                run_focus_child(ctx, mux, action)
            });
            if state.closed {
                return Ok(());
            }
            let refresh_gap = if state.is_waiting_continue_focus() {
                CONTINUE_FOCUS_POLL_INTERVAL
            } else {
                REFRESH_INTERVAL
            };
            driver.next_refresh = after_refresh + refresh_gap;
        }
        let active_theme = if let Some(scheme_name) = state.preview_theme_scheme() {
            let needs_rebuild = preview_theme_cache
                .as_ref()
                .is_none_or(|(cached, _)| cached != &scheme_name);
            if needs_rebuild {
                let mut preview_cfg = saved_theme_config.clone();
                preview_cfg.scheme = Some(scheme_name.clone());
                let resolved =
                    resolve_palette_theme(&preview_cfg, no_color, &mut detected_truecolor);
                preview_theme_cache = Some((scheme_name, resolved));
            }
            preview_theme_cache
                .as_ref()
                .map_or(&saved_theme, |(_, resolved)| resolved)
        } else {
            &saved_theme
        };
        let (drew, preview_needed) =
            driver.draw_if_dirty_at(&mut terminal, state, active_theme, Some(now))?;
        driver.load_room_keymap_if_ready(state);
        driver.load_applied_keys(state, &mut applied_keys_loader, read_applied_keys());
        if driver.defer_first_refresh {
            driver.defer_first_refresh = false;
            let (changed, snapshot) = refresh(state, &mut reader, ctx);
            driver.mark_dirty(changed);
            if let Some(snapshot) = snapshot {
                last_snapshot = Some(Arc::clone(&snapshot));
                preview_worker.set_snapshot(Some(snapshot));
            }
            driver.next_refresh = Instant::now() + REFRESH_INTERVAL;
            driver.mark_dirty(launch_loader.poll(Instant::now(), state, Some(&mut preview_worker)));
            driver.mark_dirty(applied_keys_loader.poll(state));
            if driver.dirty {
                continue;
            }
        }
        if drew {
            let sync_now = Instant::now();
            let drawn = state.last_drawn_preview().cloned();
            state.sync_preview(drawn.clone(), sync_now);
            if !state.is_checking() {
                if state.is_launching() {
                    preview_worker.cancel_pending();
                } else if drawn.is_none() {
                    preview_worker.cancel_pending_previews();
                } else if !preview_needed.is_empty() {
                    preview_worker.schedule_batch(
                        preview_needed,
                        state.preview_trigger(),
                        sync_now,
                    );
                }
            }
            if !state.is_launching() {
                let worktrees_needed = state.worktree_names_to_classify_at(sync_now);
                preview_worker.schedule_worktrees(worktrees_needed, sync_now);
            }
        }
        if drew || state.mode() != Mode::New {
            driver.start_closed_if_ready(
                state,
                &mut closed_loader,
                last_snapshot.as_ref(),
                |loader, snapshot, state| {
                    loader.ensure_started(
                        &ctx.workspace,
                        ctx.store.paths(),
                        ctx.runtime(),
                        snapshot,
                        state,
                    )
                },
            );
        }
        driver.start_catalog_if_ready(
            state,
            &mut catalog_loader,
            Instant::now(),
            |loader, state, at| loader.ensure_started(state, at),
        );
        let poll_now = Instant::now();
        draft_keeper.observe(state, poll_now, rimz::utils::time::unix_now_ms());
        let mut timeout = loop_poll_timeout(
            &launch_loader,
            running_launch.is_some()
                || running_explain.is_some()
                || state.is_checking()
                || state.is_waiting_continue_focus()
                || team_seat_loader.is_busy()
                || command_completer_loader.is_busy()
                || worktree_verdict_loader.is_busy(),
            preview_worker.is_busy()
                || closed_loader.is_pending()
                || catalog_loader.is_pending()
                || applied_keys_loader.is_pending()
                || running_output.is_some()
                || running_act.is_some(),
        );
        if let Some(wait) = state.catalog_loading_deadline(poll_now) {
            timeout = timeout.min(wait);
        }
        if let Some(wait) = state.command_completer_deadline(poll_now) {
            timeout = timeout.min(wait);
        }
        if let Some(wait) = state.launch_ask_deadline(poll_now) {
            timeout = timeout.min(wait);
        }
        if let Some(wait) = state.continue_focus_deadline(poll_now) {
            timeout = timeout.min(wait);
        }
        if let Some(wait) = applied_keys_loader.reread_deadline(state, Timestamp::now()) {
            timeout = timeout.min(wait);
        }
        if let Some(wait) = state.room_keys_lapse_deadline(Timestamp::now()) {
            timeout = timeout.min(wait);
        }
        if let Some(wait) = draft_keeper.deadline(poll_now) {
            timeout = timeout.min(wait);
        }
        if !state.is_launching() {
            if let Some(wait) = state.revalidation_deadline(poll_now) {
                timeout = timeout.min(wait);
            }
            if let Some(wait) = preview_worker.next_deadline(poll_now) {
                timeout = timeout.min(wait);
            }
            if let Some(wait) = state.preview_resolving_deadline(poll_now) {
                timeout = timeout.min(wait);
            }
        }
        let next_event = driver.next_palette_event(
            timeout,
            state.drops_tab_select(),
            || {
                tab_select_endpoint
                    .as_ref()
                    .and_then(TabSelectEndpoint::take_latest)
            },
            event::poll,
            event::read,
        )?;
        let Some(outcome) = (match next_event {
            Some(PaletteEvent::Terminal(event)) => {
                driver.apply_event_with_coalescing(Some(event), state, Instant::now, || {
                    if event::poll(Duration::ZERO)? {
                        Ok::<Option<Event>, io::Error>(Some(event::read()?))
                    } else {
                        Ok(None)
                    }
                })?
            }
            Some(event @ PaletteEvent::SelectTab(_)) => {
                driver.apply_palette_event_at(event, state, Some(Instant::now()))
            }
            None => None,
        }) else {
            continue;
        };
        match outcome {
            KeyOutcome::Continue => {
                if state.output_view().is_none()
                    && let Some(running) = running_output.take()
                {
                    running.cancel_and_drain();
                }
            }
            KeyOutcome::OpenExternalEditor => {
                if let Some(initial) = state.prompt_editor_text() {
                    draft_keeper.flush(state, rimz::utils::time::unix_now_ms());
                    if let Some(active) = guard.as_mut() {
                        active.suspend()?;
                    }
                    let edit_outcome = rimz::tui::editor::edit_text(
                        &initial,
                        &ctx.workspace.project_root,
                        ctx.runtime(),
                    );
                    if let Some(active) = guard.as_mut() {
                        active.resume()?;
                    }
                    execute!(
                        io::stdout(),
                        terminal::Clear(ClearType::All),
                        cursor::MoveTo(0, 0)
                    )?;
                    terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
                    state.apply_external_editor_outcome(edit_outcome);
                    if let Some(endpoint) = tab_select_endpoint.as_ref() {
                        let _ = endpoint.take_latest();
                    }
                    driver.mark_dirty(true);
                }
            }
            KeyOutcome::Close => {
                if let Some(running) = running_output.take() {
                    running.cancel_and_drain();
                }
                if let Some(running) = running_act.take() {
                    running.cancel_and_drain();
                }
                return Ok(());
            }
            KeyOutcome::CancelOutput => {
                if let Some(running) = running_output.as_ref() {
                    running.cancel();
                }
                driver.mark_dirty(true);
            }
            KeyOutcome::RerunOutput => {
                if let Some((args, should_record)) = state.restart_output_view() {
                    if should_record {
                        state.record_command_run(&args, Timestamp::now());
                    }
                    running_output =
                        spawn_output_in_frame(ctx, mux, &args, driver.body_width, state);
                    driver.mark_dirty(true);
                }
            }
            KeyOutcome::CancelAct => {
                if let Some(running) = running_act.as_ref() {
                    running.cancel();
                }
                driver.mark_dirty(true);
            }
            KeyOutcome::RunSettingWrite {
                setting,
                argv,
                display_value,
                is_unset,
            } => {
                running_act = spawn_setting_write_in_frame(
                    ctx,
                    mux,
                    PendingSettingWrite {
                        setting,
                        display_value,
                        is_unset,
                    },
                    &argv,
                    state,
                );
                driver.mark_dirty(true);
            }
            KeyOutcome::AnswerLaunch(answer) => {
                if let Some(running) = running_launch.as_mut() {
                    if !answer {
                        running.mark_declining();
                    }
                    let _ = running.send_answer(answer);
                }
            }
            KeyOutcome::ResumeLaunch(pending) => {
                preview_worker.cancel_pending();
                running_launch = spawn_launch_in_frame(ctx, mux, state, *pending, false);
                driver.mark_dirty(true);
            }
            KeyOutcome::OpenPlan => {
                let open_now = Instant::now();
                if let Some(target) = state.open_plan_view(open_now) {
                    running_explain = None;
                    let spawned = match std::env::current_exe() {
                        Ok(program) => {
                            RunningExplain::spawn(&program, &ctx.workspace, mux, &target)
                        }
                        Err(error) => Err(error.to_string()),
                    };
                    match spawned {
                        Ok(child) => running_explain = Some(child),
                        Err(error) => {
                            state.apply_explain_outcome(
                                ExplainChildOutcome::Failed {
                                    message: error,
                                    detail: None,
                                },
                                open_now,
                            );
                        }
                    }
                    driver.mark_dirty(true);
                }
            }
            KeyOutcome::ShowAskPlan { agent_id, ask_id } => {
                if let Some(running) = running_output.take() {
                    running.cancel_and_drain();
                }
                let lines = load_ask_plan_lines(
                    ctx.store.paths(),
                    last_snapshot.as_deref(),
                    &agent_id,
                    &ask_id,
                );
                state.open_static_output_from_actions("plan".to_owned(), lines);
                driver.mark_dirty(true);
            }
            KeyOutcome::Activate => {
                let command_exec = if state.mode() == Mode::Commands && state.takeover().is_none() {
                    state.selected_command_exec().map(|exec| {
                        let should_record = exec.records_history();
                        (exec, None, should_record, true)
                    })
                } else if state.mode() == Mode::Keys && state.takeover().is_none() {
                    state.selected_key_exec().map(|(exec, history_args)| {
                        let should_record = history_args.is_some();
                        (exec, history_args, should_record, false)
                    })
                } else {
                    None
                };
                if let Some((exec, history_args, should_record, from_commands)) = command_exec {
                    match exec {
                        CommandExec::OpenNew {
                            seed_query,
                            prefer_team,
                        } => {
                            state.open_new_from_commands(seed_query, prefer_team);
                            driver.mark_dirty(true);
                        }
                        CommandExec::OpenKeys { .. } => {
                            state.set_query("?".to_owned());
                            driver.mark_dirty(true);
                        }
                        CommandExec::Act(args) => {
                            if should_record {
                                state.record_command_run(
                                    history_args.as_deref().unwrap_or(&args),
                                    Timestamp::now(),
                                );
                            }
                            running_act = spawn_act_in_frame(ctx, mux, &args, state);
                            driver.mark_dirty(true);
                        }
                        CommandExec::Output(args) => {
                            if should_record {
                                state.record_command_run(
                                    history_args.as_deref().unwrap_or(&args),
                                    Timestamp::now(),
                                );
                            }
                            if from_commands {
                                state.open_output_view_from_commands(
                                    args.clone(),
                                    should_record,
                                    false,
                                );
                            } else {
                                state.open_output_view_from_keys(
                                    args.clone(),
                                    should_record,
                                    false,
                                );
                            }
                            running_output =
                                spawn_output_in_frame(ctx, mux, &args, driver.body_width, state);
                            driver.mark_dirty(true);
                        }
                        CommandExec::Stream(args) => {
                            if should_record {
                                state.record_command_run(
                                    history_args.as_deref().unwrap_or(&args),
                                    Timestamp::now(),
                                );
                            }
                            if from_commands {
                                state.open_output_view_from_commands(
                                    args.clone(),
                                    should_record,
                                    true,
                                );
                            } else {
                                state.open_output_view_from_keys(args.clone(), should_record, true);
                            }
                            running_output =
                                spawn_output_in_frame(ctx, mux, &args, driver.body_width, state);
                            driver.mark_dirty(true);
                        }
                        CommandExec::Terminal { args, after } => {
                            if should_record {
                                state.record_command_run(
                                    history_args.as_deref().unwrap_or(&args),
                                    Timestamp::now(),
                                );
                            }
                            draft_keeper.flush(state, rimz::utils::time::unix_now_ms());
                            let should_close = run_terminal_handoff(
                                ctx,
                                mux,
                                &args,
                                after,
                                &saved_theme,
                                &mut guard,
                                &mut terminal,
                            )?;
                            if should_close {
                                return Ok(());
                            }
                            if let Some(endpoint) = tab_select_endpoint.as_ref() {
                                let _ = endpoint.take_latest();
                            }
                            driver.next_refresh = Instant::now();
                            driver.mark_dirty(true);
                        }
                    }
                    continue;
                }
                if state.mode() == Mode::Commands
                    && state.takeover().is_none()
                    && !state.selected_is_continue_launch()
                {
                    continue;
                }
                if state.mode() == Mode::Keys && state.takeover().is_none() {
                    continue;
                }
                let Some(action) = state.selected_action() else {
                    continue;
                };
                match action.effect {
                    Effect::Launch => {
                        let check_now = Instant::now();
                        match state.request_launch(check_now) {
                            RevalidationDecision::Launch(launch) => {
                                preview_worker.cancel_pending();
                                running_launch =
                                    spawn_launch_in_frame(ctx, mux, state, launch, true);
                                driver.mark_dirty(true);
                            }
                            RevalidationDecision::Check(reqs) => {
                                if !preview_worker.request_immediate_batch(reqs)
                                    && let Some(launch) = state.fail_revalidation_to_launch()
                                {
                                    running_launch =
                                        spawn_launch_in_frame(ctx, mux, state, launch, true);
                                }
                                driver.mark_dirty(true);
                            }
                            RevalidationDecision::Blocked => {}
                        }
                    }
                    Effect::Show => {
                        let args = action.args;
                        state.open_output_view_from_actions(args.clone());
                        running_output =
                            spawn_output_in_frame(ctx, mux, &args, driver.body_width, state);
                        driver.mark_dirty(true);
                    }
                    Effect::Act => {
                        running_act = spawn_act_in_frame(ctx, mux, &action.args, state);
                        driver.mark_dirty(true);
                    }
                }
            }
        }
    }
}

fn refresh(
    state: &mut PaletteState,
    reader: &mut PublishedSnapshotReader,
    ctx: &Ctx,
) -> (bool, Option<Arc<SidebarSnapshot>>) {
    if !published_frame_exists(ctx.runtime(), &ctx.workspace.session_name) {
        return (state.refresh_room(RoomRoster::default(), false), None);
    }
    match reader.read_with_config(ctx.store.paths(), MachineConfig::load_settings_lenient()) {
        Ok(snapshot) => {
            let now = Timestamp::now();
            let roster = RoomRoster {
                sidebar_panes: published_sidebar_panes(ctx),
                ..room_roster_with_root_at(&snapshot, Some(&ctx.workspace.project_root), now)
            };
            let changed = state.refresh_room_at(roster, true, now);
            (changed, Some(Arc::new(snapshot)))
        }
        Err(error) => (
            state.set_read_error(format!("reading the room: {error}")),
            None,
        ),
    }
}

fn published_sidebar_panes(ctx: &Ctx) -> Vec<PaneId> {
    rimz::sidebar::cache::read_snapshot_cache(
        &ctx.runtime().pane_frame_path(),
        &ctx.workspace.session_name,
    )
    .map(|frame| {
        frame
            .to_pane_refs()
            .into_iter()
            .filter(rimz::pane::PaneRef::is_rimz_sidebar)
            .map(|pane| pane.pane_id)
            .collect()
    })
    .unwrap_or_default()
}

fn build_launch_data(
    machine: Arc<MachineConfig>,
    sources: &rimz::config::AgentSpecSources,
    workspace: &ResolvedWorkspace,
    runtime_paths: &RuntimePaths,
    state_paths: &StatePaths,
) -> (LaunchDataState, Option<Arc<PreviewEnv>>) {
    let setup = launch_setup(
        &machine,
        sources,
        &workspace.project_root,
        runtime_paths,
        state_paths,
        None,
    );
    let repo_root = setup
        .trees
        .is_some()
        .then(|| workspace.project_root.clone());
    let preview_env = Arc::new(PreviewEnv {
        machine,
        workspace: workspace.clone(),
        repo_root,
        runtime_paths: runtime_paths.clone(),
        state_paths: state_paths.clone(),
        now: None,
    });
    (LaunchDataState::Ready(Box::new(setup)), Some(preview_env))
}

fn load_launch(
    workspace: &ResolvedWorkspace,
    runtime_paths: &RuntimePaths,
    state_paths: &StatePaths,
    mux: MuxName,
) -> (LaunchDataState, Option<Arc<PreviewEnv>>) {
    if let Err(error) = rimz::room::require_live_mux(Some(mux), workspace) {
        return (LaunchDataState::NoLiveRoom(error.to_string()), None);
    }
    let child_workspace = ResolvedWorkspace {
        worktree_root: workspace.project_root.clone(),
        ..workspace.clone()
    };
    match MachineConfig::load_with_agent_spec_sources() {
        Ok((machine, sources)) => build_launch_data(
            Arc::new(machine),
            &sources,
            &child_workspace,
            runtime_paths,
            state_paths,
        ),
        Err(error) => (
            LaunchDataState::ConfigError(format!("loading machine config: {error:#}")),
            None,
        ),
    }
}

fn launch_setup(
    machine: &MachineConfig,
    sources: &rimz::config::AgentSpecSources,
    project_root: &Path,
    runtime_paths: &RuntimePaths,
    state_paths: &StatePaths,
    now: Option<Timestamp>,
) -> LaunchSetup {
    let load_now = now.unwrap_or_else(Timestamp::now);
    let reports = super::profile_report::available_profiles(
        &machine.agents.profiles,
        &machine.agents.commands,
        sources,
        rimz::config::effective::ProfileScope::Agents,
    );
    let (_, standalone) =
        super::profile_report::partition_team_profiles(reports, &machine.agents.teams);
    let profiles: Vec<launch::Profile> = standalone
        .into_iter()
        .map(|report| {
            let brand_kind = report.brand_kind().map(str::to_owned);
            let kind = report.harness.unwrap_or_else(|| {
                if report.source == "command" {
                    "command".to_owned()
                } else {
                    String::new()
                }
            });
            launch::Profile {
                name: report.name,
                kind,
                brand_kind,
                model: report.model.unwrap_or_default(),
                tier: report.tier,
                effort: report.effort.unwrap_or_default(),
                fast: report.fast,
                description: report.description.unwrap_or_default(),
            }
        })
        .collect();
    let logins = RoomLoginSet::resolve(&state_paths.workspace_record, Some(project_root), machine);
    let catalog = ModelCatalog::build(machine, runtime_paths, |kind| logins.default_key(kind));
    let profile_exists = |name: &str| profiles.iter().any(|profile| profile.name == name);
    let history = match rimz::launch_history::view(load_now, profile_exists) {
        Ok(view) => FoldedHistory::from_view(view, &profiles, &catalog),
        Err(_) => FoldedHistory::from_unreadable_history(&machine.palette, &profiles, &catalog),
    };
    let (effective, teams_load_notice) = match rimz::config::effective::load(machine, project_root)
    {
        Ok(effective) => (Some(effective), None),
        Err(error) => (
            None,
            Some(
                format!("{error:#}")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
        ),
    };
    let resolved_efforts = launch::resolve_recent_efforts(
        &history,
        machine,
        effective.as_ref(),
        Some((runtime_paths, state_paths)),
        load_now,
    );
    let teams = launch::load_teams(machine, sources, effective.as_ref(), load_now);
    let trees = rimz::worktree::discover_owned(project_root)
        .ok()
        .map(|owned| {
            owned
                .into_iter()
                .map(|tree| launch::Tree {
                    name: tree.marker.name,
                    path: tree.marker.worktree_path,
                    branch: tree.branch.unwrap_or_default(),
                })
                .collect()
        });
    let (prompt_history, prompt_history_notice) = if machine.palette.prompt_history {
        (rimz::prompt_history::load().unwrap_or_default(), None)
    } else {
        (Vec::new(), purge_prompt_history_for_disabled())
    };
    let editor_name = rimz::tui::editor::display_name();
    LaunchSetup {
        profiles,
        teams,
        teams_load_notice,
        root: project_root.to_owned(),
        trees,
        catalog,
        history,
        resolved_efforts,
        prompt_history_enabled: machine.palette.prompt_history,
        prompt_history,
        prompt_history_notice,
        editor_name,
        now,
    }
}

fn has_mux_flag_before_passthrough(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "--mux" || arg.starts_with("--mux=") {
            return true;
        }
    }
    false
}

fn strip_mux_flags_before_passthrough(
    args: &[String],
    keep_local_mux_from: Option<usize>,
) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut index = 0;
    let mut after_dd = false;
    while let Some(arg) = args.get(index) {
        if after_dd {
            out.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            after_dd = true;
            out.push(arg.clone());
            index += 1;
            continue;
        }
        let keep_mux = keep_local_mux_from.is_some_and(|start| index >= start);
        if !keep_mux {
            if arg == "--mux" {
                index += 2;
                continue;
            }
            if arg.starts_with("--mux=") {
                index += 1;
                continue;
            }
        }
        if matches!(arg.as_str(), "--tmux" | "--zellij") {
            index += 1;
            continue;
        }
        out.push(arg.clone());
        index += 1;
    }
    out
}

#[cfg(feature = "testkit")]
fn record_palette_first_frame() {
    use std::io::Write;

    if rimz::utils::env::var_os("RIMZ_TEST_PALETTE_MARK_FIRST_FRAME").is_none() {
        return;
    }
    let Some(path) = rimz::utils::env::var_os("RIMZ_TEST_MACHINE_CONFIG_LOAD_LOG") else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "first-frame");
    }
}

pub(super) fn child_command(
    program: &Path,
    workspace: &ResolvedWorkspace,
    mux: MuxName,
    args: &[String],
) -> Command {
    let mut command = Command::new(program);
    let subcmd_start = crate::cli::catalog::leading_root_flags_len(args);
    let subcmd_args = &args[subcmd_start..];
    if !crate::cli::catalog::classify::forwards_room_mux(subcmd_args) {
        command.args(args);
    } else if has_mux_flag_before_passthrough(subcmd_args)
        && commands::subcmd_declares_local_arg(subcmd_args, "mux")
    {
        let stripped = strip_mux_flags_before_passthrough(args, Some(subcmd_start));
        command.args(&stripped);
    } else {
        let stripped = strip_mux_flags_before_passthrough(args, None);
        command.args(["--mux", mux.as_str()]).args(&stripped);
    }
    command
        .current_dir(&workspace.project_root)
        .env_remove(LAUNCH_ANSWERS_ENV)
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ));
    command
}

struct RepeatLaunch {
    query: String,
    args: Vec<String>,
    summary: LaunchingSummary,
}

fn start_repeat(state: &mut PaletteState, replay: RepeatLaunch) -> Option<PendingLaunch> {
    state.set_repeat_query(replay.query, replay.args.clone());
    (state.split_opener().is_some() || !splits_pane(&replay.args))
        .then(|| PendingLaunch::single(replay.args, replay.summary))
}

#[cfg(test)]
fn prepare_repeat(
    recorded: &[String],
    project_root: &Path,
    opener_checkout: Option<&Path>,
) -> Option<RepeatLaunch> {
    let record = LastLaunch {
        kind: last_launch_kind(recorded),
        args: recorded.to_vec(),
        launched_at: 0,
    };
    prepare_repeat_record(&record, project_root, opener_checkout)
}

fn prepare_repeat_record(
    record: &LastLaunch,
    project_root: &Path,
    opener_checkout: Option<&Path>,
) -> Option<RepeatLaunch> {
    match record.kind {
        LastLaunchKind::Agent => prepare_agent_repeat(&record.args, project_root, opener_checkout),
        LastLaunchKind::Team => prepare_team_repeat(&record.args, project_root),
    }
}

fn prepare_agent_repeat(
    recorded: &[String],
    project_root: &Path,
    opener_checkout: Option<&Path>,
) -> Option<RepeatLaunch> {
    let raw = command_line(recorded);
    let without_name = set_flag(&raw, Slot::Name, None);
    let DraftParse::Ready(mut draft) = LaunchDraft::parse(&without_name) else {
        return None;
    };
    if let Some(DraftPlace::Worktree {
        name,
        from_trunk: true,
    }) = draft.slots().place
        && !name.is_empty()
        && let Some(place_flag) = place_flag_text(&Place::Tree(name.to_owned()))
    {
        let without_trunk = set_flag(&without_name, Slot::Place, Some(&place_flag));
        if let DraftParse::Ready(reparsed) = LaunchDraft::parse(&without_trunk) {
            draft = reparsed;
        }
    } else if draft.slots().place.is_none()
        && !has_extra_flag(draft.slots().extras, "--channel")
        && opener_checkout.is_some_and(|checkout| !same_path(checkout, project_root))
        && let Some(place_flag) = place_flag_text(&Place::Cwd(project_root.to_owned()))
    {
        let with_root = set_flag(&without_name, Slot::Place, Some(&place_flag));
        if let DraftParse::Ready(reparsed) = LaunchDraft::parse(&with_root) {
            draft = reparsed;
        }
    }
    let args = draft.argv();
    let cmd_line = draft.command_line();
    let body = cmd_line.strip_prefix("rimz agents launch ")?;
    let summary = LaunchingSummary::from_draft(&draft, project_root);
    Some(RepeatLaunch {
        query: format!("+{body}"),
        args,
        summary,
    })
}

fn prepare_team_repeat(recorded: &[String], project_root: &Path) -> Option<RepeatLaunch> {
    if last_launch_kind(recorded) != LastLaunchKind::Team {
        return None;
    }
    let raw = command_line(recorded);
    let TeamDraftParse::Ready(draft) = TeamDraft::parse(&raw) else {
        return None;
    };
    let args = draft.argv();
    let cmd_line = draft.command_line();
    let body = cmd_line.strip_prefix("rimz teams launch ")?;
    let summary = LaunchingSummary::from_team_draft(&draft, project_root);
    Some(RepeatLaunch {
        query: format!("+{body}"),
        args,
        summary,
    })
}

pub(super) fn create_capture_file(tag: &str) -> io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let path = std::env::temp_dir().join(format!(
        "rimz-palette-{tag}-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let file = opts.open(&path)?;
    #[cfg(unix)]
    let _ = std::fs::remove_file(&path);
    Ok(file)
}

pub(super) fn read_captured_text(file: &mut std::fs::File) -> String {
    use std::io::{Read, Seek, SeekFrom};

    if file.seek(SeekFrom::Start(0)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let raw = String::from_utf8_lossy(&bytes);
    anstream::adapter::strip_str(&raw).to_string()
}

fn spawn_output_in_frame(
    ctx: &Ctx,
    mux: MuxName,
    args: &[String],
    columns: usize,
    state: &mut PaletteState,
) -> Option<RunningOutput> {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            state.fail_output_start(error.to_string());
            return None;
        }
    };
    let mut command = child_command(&program, &ctx.workspace, mux, args);
    command.env("COLUMNS", columns.to_string());
    match RunningOutput::spawn(command) {
        Ok(running) => Some(running),
        Err(error) => {
            state.fail_output_start(error.to_string());
            None
        }
    }
}

fn spawn_act_in_frame(
    ctx: &Ctx,
    mux: MuxName,
    args: &[String],
    state: &mut PaletteState,
) -> Option<RunningAct> {
    let command_path = command_path_for_args(args);
    state.begin_act(args, command_path.clone());
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            state.finish_act(ActOutcome::Failed {
                notice: format!("could not start: {error}"),
            });
            return None;
        }
    };
    let command = child_command(&program, &ctx.workspace, mux, args);
    match RunningAct::spawn(command, command_path) {
        Ok(running) => Some(running),
        Err(error) => {
            state.finish_act(ActOutcome::Failed {
                notice: format!("could not start: {error}"),
            });
            None
        }
    }
}

fn spawn_setting_write_in_frame(
    ctx: &Ctx,
    mux: MuxName,
    pending: PendingSettingWrite,
    args: &[String],
    state: &mut PaletteState,
) -> Option<RunningAct> {
    let command_path = format!("config set {}", pending.setting.key);
    state.begin_setting_write(pending);
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            state.finish_act(ActOutcome::Failed {
                notice: format!("could not start: {error}"),
            });
            return None;
        }
    };
    let command = child_command(&program, &ctx.workspace, mux, args);
    match RunningAct::spawn(command, command_path) {
        Ok(running) => Some(running),
        Err(error) => {
            state.finish_act(ActOutcome::Failed {
                notice: format!("could not start: {error}"),
            });
            None
        }
    }
}

fn run_terminal_handoff(
    ctx: &Ctx,
    mux: MuxName,
    args: &[String],
    after: TerminalAfter,
    theme: &PaletteTheme,
    guard: &mut Option<TerminalModeGuard>,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> Result<bool> {
    if let Some(active) = guard.as_mut() {
        active.suspend()?;
    }
    let cmd_display = command_line(args);
    {
        let mut out = super::render::out();
        writeln!(out, "$ {cmd_display}")?;
        out.flush()?;
    }
    let sigint_flag = Arc::new(AtomicBool::new(false));
    let sig_id = signal_hook::flag::register(signal_hook::consts::SIGINT, sigint_flag).ok();
    let status_result = std::env::current_exe().and_then(|program| {
        let mut command = child_command(&program, &ctx.workspace, mux, args);
        command.status()
    });
    if let Some(id) = sig_id {
        signal_hook::low_level::unregister(id);
    }
    if after == TerminalAfter::CloseOnSuccess && status_result.as_ref().is_ok_and(|s| s.success()) {
        return Ok(true);
    }
    let (prefix, status_part, suffix, is_alarm) =
        format_handoff_banner(&cmd_display, &status_result);
    {
        let mut out = super::render::out();
        let muted = theme.cli_muted();
        let status_style = if is_alarm { theme.cli_alarm() } else { muted };
        writeln!(
            out,
            "\n{}{}{}",
            super::render::paint(muted, &prefix),
            super::render::paint(status_style, &status_part),
            super::render::paint(muted, &suffix),
        )?;
        out.flush()?;
    }
    {
        let _wait_guard = TerminalModeGuard::enable_with_paste(
            MouseCapture::Off,
            Screen::Main,
            BracketedPaste::On,
        )?;
        loop {
            if matches!(event::read()?, Event::Key(key) if key.kind != KeyEventKind::Release) {
                break;
            }
        }
    }
    if let Some(active) = guard.as_mut() {
        active.resume()?;
    }
    execute!(
        io::stdout(),
        terminal::Clear(ClearType::All),
        cursor::MoveTo(0, 0)
    )?;
    *terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    Ok(false)
}

fn load_ask_plan_lines(
    paths: &StatePaths,
    snapshot: Option<&SidebarSnapshot>,
    agent_id: &str,
    ask_id: &AskId,
) -> Vec<String> {
    let lines = snapshot
        .and_then(|snap| {
            snap.agents.iter().find(|agent| {
                agent.agent_id == agent_id
                    && agent.open_ask.as_ref().is_some_and(|ask| &ask.id == ask_id)
            })
        })
        .and_then(|agent| {
            rimz::agents::read_open_ask(paths, agent, Some(ask_id))
                .ok()
                .flatten()
        })
        .and_then(|detail| detail.plan_body().map(str::to_owned))
        .map(|body| body.lines().map(str::to_owned).collect::<Vec<_>>())
        .filter(|lines| !lines.is_empty());
    lines.unwrap_or_else(|| vec!["plan text not available".to_owned()])
}

fn run_focus_child(ctx: &Ctx, mux: MuxName, action: &Action) -> ChildOutcome {
    let outcome = (|| -> Result<_> {
        let program = std::env::current_exe()?;
        let mut command = child_command(&program, &ctx.workspace, mux, &action.args);
        let output = command.stdin(Stdio::null()).output()?;
        let raw = String::from_utf8_lossy(&output.stderr);
        let clean = anstream::adapter::strip_str(&raw).to_string();
        let command_path = command_path_for_args(&action.args);
        Ok((
            output.status,
            format_act_failure_notice(&command_path, output.status.code(), &clean),
        ))
    })();
    match outcome {
        Ok((status, _)) if status.success() => ChildOutcome::Success,
        Ok((_, notice)) => ChildOutcome::Failure(notice),
        Err(error) => ChildOutcome::Failure(format!("could not start: {error}")),
    }
}
