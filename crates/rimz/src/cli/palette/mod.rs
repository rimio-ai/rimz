//! Search the room's published cards and run explicit RimZ commands.

mod actions;
mod launch;
mod model;
mod new_draft;
mod picker;
mod plan;
mod prompt_editor;
mod score;
mod ui;

#[cfg(test)]
mod tests;

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use jiff::Timestamp;
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::terminal::{self, ClearType};
use ratatui::crossterm::{cursor, execute};
use rimz::RuntimePaths;
use rimz::StatePaths;
use rimz::agents::ModelCatalog;
use rimz::agents::login::RoomLoginSet;
use rimz::config::{MachineConfig, ThemeConfig, ThemeMode};
use rimz::ids::{MuxClientId, MuxName, PaneId};
use rimz::launcher::answer_channel::{
    AnswerHost, ChildMessage, LAUNCH_ANSWERS_ENV, LaunchAsk, LaunchRefusal, RecvStatus,
};
use rimz::mux::{ClientFocusOptions, ClientView, PopupRequest};
use rimz::sidebar::consumer::{PublishedSnapshotReader, published_frame_exists};
use rimz::store::snapshot::SidebarSnapshot;
use rimz::tui::{BracketedPaste, MouseCapture, Screen, TerminalModeGuard};
use rimz::workspace::ResolvedWorkspace;
use serde::{Deserialize, Serialize};

use crate::cli::agents_cmd::draft::{
    DraftParse, DraftPlace, LaunchDraft, Slot, TeamDraft, TeamDraftParse, set_flag,
};

use super::usage::UsageError;
use super::{Ctx, GlobalFlags};
use actions::TeamSeatLoader;
use launch::{FoldedHistory, LaunchDataState, LaunchSetup, Place, place_flag_text, same_path};
use model::{
    Action, ChildOutcome, Effect, KeyOutcome, LaunchChildOutcome, PaletteState,
    RevalidationDecision, RevalidationTick, candidates_with_root, command_line,
};
use new_draft::{LaunchingSummary, PreviewEnv, PreviewRequest, PreviewWorker, has_extra_flag};
use plan::{ExplainChildOutcome, RunningExplain};
use ui::{PaletteTheme, render};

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

fn loop_poll_timeout(loader: &LaunchLoader, launching: bool, preview_busy: bool) -> Duration {
    let mut timeout = loader.poll_timeout(EVENT_POLL);
    if launching {
        timeout = timeout.min(crate::cli::spinner::SPINNER_TICK);
    } else if preview_busy {
        timeout = timeout.min(LAUNCH_POLL_INTERVAL);
    }
    timeout
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum Mode {
    #[default]
    Cards,
    Commands,
    Worktrees,
    New,
}

impl Mode {
    fn from_query(query: &str) -> Self {
        match query.chars().next() {
            Some('>') => Self::Commands,
            Some('#') => Self::Worktrees,
            Some('+') => Self::New,
            _ => Self::Cards,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Cards => "",
            Self::Commands => ">",
            Self::Worktrees => "#",
            Self::New => "+",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Cards => "cards",
            Self::Commands => "commands",
            Self::Worktrees => "worktrees",
            Self::New => "new",
        }
    }
}

#[derive(Debug, Args)]
pub(super) struct PaletteArgs {
    /// Seed the query: cards, > commands, # worktrees, or + new agent.
    #[arg(long, value_enum, default_value = "cards")]
    mode: Mode,
    /// Address this room rather than the current directory's room.
    #[arg(long)]
    session_name: Option<String>,
    /// Opener pane whose card Commands targets and New uses for the default checkout.
    #[arg(long)]
    from_pane: Option<PaneId>,
    /// Open in a centred multiplexer popup.
    #[arg(long)]
    popup: bool,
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

fn check_new_worktree(mode: Mode, new_worktree: bool) -> Result<()> {
    if new_worktree && mode != Mode::New {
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

fn extract_prompt_and_target(args: &[String]) -> Option<(String, String)> {
    let [cmd, sub, target, rest @ ..] = args else {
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
    if cmd != "agents" || sub != "launch" || target.is_empty() {
        return None;
    }
    let mut prompt: Option<&str> = None;
    let mut idx = 0;
    while idx < rest.len() {
        let arg = rest[idx].as_str();
        if arg == "--" {
            break;
        }
        if arg == "--prompt" {
            if let Some(value) = rest.get(idx + 1) {
                prompt = Some(value.as_str());
                idx += 2;
                continue;
            }
            break;
        }
        if let Some(value) = arg.strip_prefix("--prompt=") {
            prompt = Some(value);
        }
        idx += 1;
    }
    let prompt = prompt.filter(|text| !text.is_empty())?;
    Some((target.clone(), prompt.to_owned()))
}

fn record_prompt_history_if_succeeded(
    args: &[String],
    outcome: &LaunchChildOutcome,
    enabled: bool,
    now: Timestamp,
) {
    if !enabled || !matches!(outcome, LaunchChildOutcome::Success) {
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
    let opener = args
        .from_pane
        .clone()
        .or_else(|| rimz::mux::own_pane_id(mux));
    if !args.popup {
        let mode = if args.repeat { Mode::New } else { args.mode };
        return run_terminal(&ctx, mode, mux, opener, args.new_worktree, args.repeat);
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
        anchor_pane: opener,
        size: ThemeConfig::load_lenient().display.popup,
    };
    if let Some(pane) = &typing_pane {
        rimz::mux::exclude_pane_input(ctx.store.runtime_paths(), pane);
    }
    let result = backend.open_popup(&request);
    if let Some(pane) = &typing_pane {
        rimz::mux::exclude_pane_input(ctx.store.runtime_paths(), pane);
    }
    result?;
    Ok(())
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
    ]);
    if let Some(opener) = opener {
        argv.extend(["--from-pane".to_owned(), opener.to_string()]);
    }
    argv
}

fn spawn_launch_in_frame(
    ctx: &Ctx,
    state: &mut PaletteState,
    summary: LaunchingSummary,
    args: Vec<String>,
    record_last_launch: bool,
) -> Option<RunningLaunch> {
    state.begin_launch(summary);
    match std::env::current_exe()
        .map_err(|err| err.to_string())
        .and_then(|program| {
            RunningLaunch::spawn(&program, &ctx.workspace, args, record_last_launch)
        }) {
        Ok(running) => Some(running),
        Err(error) => {
            state.finish_launch(LaunchChildOutcome::SpawnError(error));
            None
        }
    }
}

struct LoopDriver {
    dirty: bool,
    page_size: usize,
    defer_first_refresh: bool,
    next_refresh: Instant,
}

impl LoopDriver {
    fn new(defer_first_refresh: bool, next_refresh: Instant) -> Self {
        Self {
            dirty: true,
            page_size: 1,
            defer_first_refresh,
            next_refresh,
        }
    }

    fn mark_dirty(&mut self, changed: bool) {
        self.dirty |= changed;
    }

    fn apply_launch_outcome(&mut self, state: &mut PaletteState, outcome: LaunchChildOutcome) {
        state.finish_launch(outcome);
        self.dirty = true;
    }

    fn tick_launch(&mut self, state: &mut PaletteState, elapsed: Duration, frame: usize) -> bool {
        let changed = state.tick_launch(elapsed, frame);
        self.mark_dirty(changed);
        changed
    }

    fn poll_launch(
        &mut self,
        running_launch: &mut Option<RunningLaunch>,
        last_launch: &Path,
        state: &mut PaletteState,
    ) {
        let Some(running) = running_launch.as_mut() else {
            return;
        };
        if let Some(event) = running.poll() {
            match event {
                LaunchPollEvent::Ask(ask) => {
                    state.open_launch_ask(ask, &running.args);
                    self.dirty = true;
                }
                LaunchPollEvent::Exited(outcome) => {
                    let launched_args = running.args.clone();
                    let should_record = running.record_last_launch && !running.declining;
                    let was_declining = running.declining;
                    *running_launch = None;
                    if should_record {
                        record_last_launch_if_succeeded(last_launch, &launched_args, &outcome);
                        let prompt_history_enabled = state.launch_setup().map_or_else(
                            || {
                                MachineConfig::load_settings_lenient()
                                    .palette
                                    .prompt_history
                            },
                            |setup| setup.prompt_history_enabled,
                        );
                        record_prompt_history_if_succeeded(
                            &launched_args,
                            &outcome,
                            prompt_history_enabled,
                            Timestamp::now(),
                        );
                    }
                    if !(was_declining && matches!(outcome, LaunchChildOutcome::Declined)) {
                        self.apply_launch_outcome(state, outcome);
                    }
                }
            }
        } else if !running.declining && state.launch_ask().is_none() {
            let elapsed = running.started.elapsed();
            let tick_nanos = crate::cli::spinner::SPINNER_TICK.as_nanos().max(1);
            let frame = (elapsed.as_nanos() / tick_nanos) as usize;
            self.tick_launch(state, elapsed, frame);
        }
    }

    fn draw_if_dirty<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        state: &mut PaletteState,
        theme: &PaletteTheme,
    ) -> Result<(bool, Vec<PreviewRequest>)>
    where
        B::Error: std::error::Error + Send + Sync + 'static,
    {
        if !self.dirty {
            return Ok((false, Vec::new()));
        }
        let mut preview_needed = Vec::new();
        terminal.draw(|frame| {
            self.page_size = ui::body_height(frame.area());
            preview_needed = render(frame, state, theme);
        })?;
        self.dirty = false;
        Ok((true, preview_needed))
    }

    #[cfg(test)]
    fn apply_event(
        &mut self,
        event: Option<Event>,
        state: &mut PaletteState,
    ) -> Option<KeyOutcome> {
        self.apply_event_at(event, state, None)
    }

    fn apply_event_at(
        &mut self,
        event: Option<Event>,
        state: &mut PaletteState,
        now: Option<Instant>,
    ) -> Option<KeyOutcome> {
        match event {
            Some(Event::Resize(_, _)) => {
                self.dirty = true;
                None
            }
            Some(Event::Paste(text)) => {
                state.handle_paste(&text);
                self.dirty = true;
                None
            }
            Some(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                self.dirty = true;
                Some(state.handle_key_at(key.code, key.modifiers, self.page_size, now))
            }
            _ => None,
        }
    }
}

fn run_terminal(
    ctx: &Ctx,
    mode: Mode,
    mux: MuxName,
    opener: Option<PaneId>,
    new_worktree: bool,
    repeat: bool,
) -> Result<()> {
    let mut guard = Some(TerminalModeGuard::enable_with_paste(
        MouseCapture::Off,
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
    let theme_config = ThemeConfig::load_lenient();
    let truecolor = !no_color
        && matches!(theme_config.effective_theme_mode(), ThemeMode::Auto)
        && rimz::tui::truecolor();
    let theme = PaletteTheme::resolve(&theme_config, truecolor, no_color);
    let mut state = PaletteState::new(mode, opener, &ctx.workspace.session_name);
    let last_launch = ctx.runtime().palette_last_launch_path();
    let mut running_launch: Option<RunningLaunch> = None;
    let mut running_explain: Option<RunningExplain> = None;
    let mut reader =
        PublishedSnapshotReader::new(ctx.runtime().clone(), &ctx.workspace.session_name, None);
    let mut launch_loader = LaunchLoader::new();
    let mut team_seat_loader = TeamSeatLoader::new();
    let mut preview_worker = PreviewWorker::new();
    let mut next_refresh = Instant::now();
    if repeat {
        let (_, snapshot) = refresh(&mut state, &mut reader, ctx);
        if let Some(snapshot) = snapshot {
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
                state.set_repeat_query(replay.query, replay.args.clone());
                running_launch =
                    spawn_launch_in_frame(ctx, &mut state, replay.summary, replay.args, true);
            }
            None => state.set_repeat_none_notice(),
        }
    } else if mode == Mode::New && new_worktree {
        state.seed_new_worktree();
    }
    // Opening in `+` draws the empty launch frame before reading the room snapshot or waiting
    // on profiles, overlapping the first snapshot read with the launch worker.
    let mut driver = LoopDriver::new(mode == Mode::New && !repeat, next_refresh);
    loop {
        let now = Instant::now();
        driver.poll_launch(&mut running_launch, &last_launch, &mut state);
        if state.closed {
            return Ok(());
        }
        if state.mode() == Mode::New {
            driver.mark_dirty(launch_loader.ensure_started(
                &ctx.workspace,
                ctx.runtime(),
                ctx.store.paths(),
                mux,
                &mut state,
            ));
        }
        driver.mark_dirty(launch_loader.poll(now, &mut state, Some(&mut preview_worker)));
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
        match state.tick_revalidation(now) {
            RevalidationTick::Idle | RevalidationTick::Waiting => {}
            RevalidationTick::Redraw => driver.mark_dirty(true),
            RevalidationTick::TimedOut(launch) => {
                preview_worker.cancel_pending();
                running_launch =
                    spawn_launch_in_frame(ctx, &mut state, launch.summary, launch.args, true);
                driver.mark_dirty(true);
            }
        }
        preview_worker.flush_due(now);
        let (preview_changed, checked_launch) = preview_worker.poll_checked(&mut state, now);
        driver.mark_dirty(preview_changed);
        if let Some(launch) = checked_launch {
            preview_worker.cancel_pending();
            running_launch =
                spawn_launch_in_frame(ctx, &mut state, launch.summary, launch.args, true);
            driver.mark_dirty(true);
        }
        if !driver.defer_first_refresh && now >= driver.next_refresh {
            let (changed, snapshot) = refresh(&mut state, &mut reader, ctx);
            driver.mark_dirty(changed);
            if let Some(snapshot) = snapshot {
                preview_worker.set_snapshot(Some(snapshot));
            }
            driver.next_refresh = Instant::now() + REFRESH_INTERVAL;
        }
        let (drew, preview_needed) = driver.draw_if_dirty(&mut terminal, &mut state, &theme)?;
        if driver.defer_first_refresh {
            driver.defer_first_refresh = false;
            let (changed, snapshot) = refresh(&mut state, &mut reader, ctx);
            driver.mark_dirty(changed);
            if let Some(snapshot) = snapshot {
                preview_worker.set_snapshot(Some(snapshot));
            }
            driver.next_refresh = Instant::now() + REFRESH_INTERVAL;
            driver.mark_dirty(launch_loader.poll(
                Instant::now(),
                &mut state,
                Some(&mut preview_worker),
            ));
            if driver.dirty {
                continue;
            }
        }
        if drew {
            let sync_now = Instant::now();
            let drawn = state.last_drawn_preview().cloned();
            state.sync_preview(drawn.clone(), sync_now);
            if !state.is_checking() {
                if state.is_launching() || drawn.is_none() {
                    preview_worker.cancel_pending();
                } else if !preview_needed.is_empty() {
                    preview_worker.schedule_batch(
                        preview_needed,
                        state.preview_trigger(),
                        sync_now,
                    );
                }
            }
        }
        let poll_now = Instant::now();
        let mut timeout = loop_poll_timeout(
            &launch_loader,
            running_launch.is_some()
                || running_explain.is_some()
                || state.is_checking()
                || team_seat_loader.is_busy(),
            preview_worker.is_busy(),
        );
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
        let event = if event::poll(timeout)? {
            Some(event::read()?)
        } else {
            None
        };
        let Some(outcome) = driver.apply_event_at(event, &mut state, Some(Instant::now())) else {
            continue;
        };
        match outcome {
            KeyOutcome::Continue => {}
            KeyOutcome::OpenExternalEditor => {
                if let Some(initial) = state.prompt_editor_text() {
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
                    driver.mark_dirty(true);
                }
            }
            KeyOutcome::Close => return Ok(()),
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
                running_launch =
                    spawn_launch_in_frame(ctx, &mut state, pending.summary, pending.args, false);
                driver.mark_dirty(true);
            }
            KeyOutcome::OpenPlan => {
                let open_now = Instant::now();
                if let Some(target) = state.open_plan_view(open_now) {
                    running_explain = None;
                    let spawned = match std::env::current_exe() {
                        Ok(program) => RunningExplain::spawn(&program, &ctx.workspace, &target),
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
            KeyOutcome::Activate => {
                let Some(action) = state.selected_action() else {
                    continue;
                };
                match action.effect {
                    Effect::Launch => {
                        let check_now = Instant::now();
                        match state.request_launch(check_now) {
                            RevalidationDecision::Launch(launch) => {
                                preview_worker.cancel_pending();
                                running_launch = spawn_launch_in_frame(
                                    ctx,
                                    &mut state,
                                    launch.summary,
                                    launch.args,
                                    true,
                                );
                                driver.mark_dirty(true);
                            }
                            RevalidationDecision::Check(reqs) => {
                                if !preview_worker.request_immediate_batch(reqs)
                                    && let Some(launch) = state.fail_revalidation_to_launch()
                                {
                                    running_launch = spawn_launch_in_frame(
                                        ctx,
                                        &mut state,
                                        launch.summary,
                                        launch.args,
                                        true,
                                    );
                                }
                                driver.mark_dirty(true);
                            }
                            RevalidationDecision::Blocked => {}
                        }
                    }
                    Effect::Show => {
                        drop(guard.take());
                        state.activate(|selected| run_child(ctx, selected));
                        if let Some(notice) = &state.notice {
                            writeln!(super::render::err(), "{}", notice.text)?;
                        }
                        wait_for_key()?;
                        if state.closed {
                            return Ok(());
                        }
                    }
                    Effect::Act => {
                        state.activate(|selected| run_child(ctx, selected));
                        if state.closed {
                            return Ok(());
                        }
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
        return (state.refresh(Vec::new(), false), None);
    }
    match reader.read_with_config(ctx.store.paths(), MachineConfig::load_settings_lenient()) {
        Ok(snapshot) => {
            let changed = state.refresh(
                candidates_with_root(&snapshot, Some(&ctx.workspace.project_root)),
                true,
            );
            (changed, Some(Arc::new(snapshot)))
        }
        Err(error) => (
            state.set_read_error(format!("reading the room: {error}")),
            None,
        ),
    }
}

fn build_launch_data(
    machine: Arc<MachineConfig>,
    sources: &rimz::config::AgentSpecSources,
    project_root: &Path,
    runtime_paths: &RuntimePaths,
    state_paths: &StatePaths,
    mux: MuxName,
) -> (LaunchDataState, Option<Arc<PreviewEnv>>) {
    let now = Timestamp::now();
    let setup = launch_setup(
        &machine,
        sources,
        project_root,
        runtime_paths,
        state_paths,
        mux,
        now,
    );
    let repo_root = setup.trees.is_some().then(|| project_root.to_path_buf());
    let preview_env = Arc::new(PreviewEnv {
        machine,
        project_root: project_root.to_path_buf(),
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
    match MachineConfig::load_with_agent_spec_sources() {
        Ok((machine, sources)) => build_launch_data(
            Arc::new(machine),
            &sources,
            &workspace.project_root,
            runtime_paths,
            state_paths,
            mux,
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
    mux: MuxName,
    now: Timestamp,
) -> LaunchSetup {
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
    let history = match rimz::launch_history::view(now, profile_exists) {
        Ok(view) => FoldedHistory::from_view(view, &profiles, &catalog),
        Err(_) => FoldedHistory::from_unreadable_history(&machine.palette, &profiles, &catalog),
    };
    let effective = rimz::config::effective::load(machine, project_root).ok();
    let resolved_efforts = launch::resolve_recent_efforts(
        &history,
        machine,
        effective.as_ref(),
        Some((runtime_paths, state_paths)),
        now,
    );
    let teams = launch::load_teams(machine, sources, effective.as_ref(), now);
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
    let (prompt_history, prompt_history_deleted_notice) = if machine.palette.prompt_history {
        (rimz::prompt_history::load().unwrap_or_default(), false)
    } else {
        let deleted = matches!(rimz::prompt_history::delete(), Ok(true));
        (Vec::new(), deleted)
    };
    let editor_name = rimz::tui::editor::display_name();
    let use_zellij_editor_chord =
        mux == MuxName::Zellij && machine.room.style == rimz::config::RoomStyle::Native;
    LaunchSetup {
        profiles,
        teams,
        root: project_root.to_owned(),
        trees,
        catalog,
        history,
        resolved_efforts,
        prompt_history_enabled: machine.palette.prompt_history,
        prompt_history,
        prompt_history_deleted_notice,
        editor_name,
        use_zellij_editor_chord,
        now,
    }
}

pub(super) fn child_command(
    program: &Path,
    workspace: &ResolvedWorkspace,
    args: &[String],
) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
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

enum LaunchPollEvent {
    Ask(LaunchAsk),
    Exited(LaunchChildOutcome),
}

struct RunningLaunch {
    args: Vec<String>,
    record_last_launch: bool,
    declining: bool,
    started: Instant,
    child: std::process::Child,
    stderr: std::fs::File,
    answer_host: Option<AnswerHost>,
    pending_refusal: Option<LaunchRefusal>,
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

fn create_stderr_capture_file() -> io::Result<std::fs::File> {
    create_capture_file("launch.stderr")
}

fn read_captured_stderr(file: &mut std::fs::File) -> String {
    read_captured_text(file)
}

impl RunningLaunch {
    fn spawn(
        program: &Path,
        workspace: &ResolvedWorkspace,
        args: Vec<String>,
        record_last_launch: bool,
    ) -> std::result::Result<Self, String> {
        let command = launch_command(program, workspace, &args);
        Self::spawn_command_with_record(command, args, record_last_launch)
    }

    #[cfg(test)]
    fn spawn_command(command: Command, args: Vec<String>) -> std::result::Result<Self, String> {
        Self::spawn_command_with_record(command, args, true)
    }

    fn spawn_command_with_record(
        mut command: Command,
        args: Vec<String>,
        record_last_launch: bool,
    ) -> std::result::Result<Self, String> {
        let stderr = create_stderr_capture_file().map_err(|err| err.to_string())?;
        let stderr_stdio = stderr.try_clone().map_err(|err| err.to_string())?;
        let pending_host = match AnswerHost::attach(&mut command) {
            Ok(host) => Some(host),
            Err(err) if err.kind() == io::ErrorKind::Unsupported => None,
            Err(err) => return Err(err.to_string()),
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_stdio));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = command.spawn().map_err(|err| err.to_string())?;
        let answer_host =
            pending_host.map(rimz::launcher::answer_channel::PendingAnswerHost::after_spawn);
        Ok(Self {
            args,
            record_last_launch,
            declining: false,
            started: Instant::now(),
            child,
            stderr,
            answer_host,
            pending_refusal: None,
        })
    }

    fn send_answer(&mut self, answer: bool) -> io::Result<()> {
        match self.answer_host.as_mut() {
            Some(host) => host.send_answer(answer),
            None => Ok(()),
        }
    }

    fn mark_declining(&mut self) {
        self.declining = true;
    }

    fn drain_channel(&mut self) -> Option<LaunchAsk> {
        let host = self.answer_host.as_mut()?;
        loop {
            match host.try_recv() {
                RecvStatus::Message(ChildMessage::Ask(ask)) => {
                    if !self.declining {
                        return Some(ask);
                    }
                }
                RecvStatus::Message(ChildMessage::Refused(refusal)) => {
                    self.pending_refusal = Some(refusal);
                }
                RecvStatus::Pending | RecvStatus::Closed => return None,
            }
        }
    }

    fn poll(&mut self) -> Option<LaunchPollEvent> {
        if let Some(ask) = self.drain_channel() {
            return Some(LaunchPollEvent::Ask(ask));
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                let _ = self.drain_channel();
                let stderr = if status.success() {
                    String::new()
                } else {
                    read_captured_stderr(&mut self.stderr)
                };
                Some(LaunchPollEvent::Exited(
                    LaunchChildOutcome::from_exit_with_refusal(
                        status.code(),
                        stderr,
                        self.pending_refusal.take(),
                    ),
                ))
            }
            Ok(None) => None,
            Err(error) => Some(LaunchPollEvent::Exited(LaunchChildOutcome::SpawnError(
                error.to_string(),
            ))),
        }
    }
}

fn launch_command(program: &Path, workspace: &ResolvedWorkspace, args: &[String]) -> Command {
    let mut command = child_command(program, workspace, args);
    command
        .env_remove("TMUX_PANE")
        .env_remove("ZELLIJ_PANE_ID")
        .env(rimz::launch_history::PALETTE_LAUNCH_ENV, "1");
    command
}

fn run_child(ctx: &Ctx, action: &Action) -> ChildOutcome {
    let outcome = (|| -> Result<_> {
        let program = std::env::current_exe()?;
        let mut command = child_command(&program, &ctx.workspace, &action.args);
        let (status, stderr) = match action.effect {
            Effect::Show => (command.status()?, String::new()),
            Effect::Act => {
                let output = command.stdin(Stdio::null()).output()?;
                (
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                )
            }
            Effect::Launch => bail!("launch actions run through RunningLaunch"),
        };
        Ok((status, stderr))
    })();
    match outcome {
        Ok((status, _)) if status.success() => ChildOutcome::Success,
        Ok((status, stderr)) => ChildOutcome::Failure(if stderr.is_empty() {
            status.to_string()
        } else {
            format!("{status}: {stderr}")
        }),
        Err(error) => ChildOutcome::Failure(error.to_string()),
    }
}

fn wait_for_key() -> Result<()> {
    writeln!(super::render::out(), "\nPress any key to close")?;
    let _guard =
        TerminalModeGuard::enable_with_paste(MouseCapture::Off, Screen::Main, BracketedPaste::On)?;
    loop {
        if matches!(event::read()?, Event::Key(key) if key.kind != KeyEventKind::Release) {
            return Ok(());
        }
    }
}
