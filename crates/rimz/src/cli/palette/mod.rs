//! Search the room's published cards and run explicit RimZ commands.

mod launch;
mod model;
mod new_draft;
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
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::terminal::{self, ClearType};
use ratatui::crossterm::{cursor, execute};
use rimz::RuntimePaths;
use rimz::StatePaths;
use rimz::agents::ModelCatalog;
use rimz::agents::login::RoomLoginSet;
use rimz::config::{MachineConfig, ThemeConfig, ThemeMode};
use rimz::ids::{MuxClientId, MuxName, PaneId};
use rimz::mux::{ClientFocusOptions, ClientView, PopupRequest};
use rimz::sidebar::consumer::{PublishedSnapshotReader, published_frame_exists};
use rimz::store::snapshot::SidebarSnapshot;
use rimz::tui::{MouseCapture, Screen, TerminalModeGuard};
use rimz::workspace::ResolvedWorkspace;
use serde::{Deserialize, Serialize};

use super::usage::UsageError;
use super::{Ctx, GlobalFlags};
use launch::{FoldedHistory, LaunchDataState, LaunchSetup};
use model::{Action, ChildOutcome, Effect, KeyOutcome, PaletteState, candidates};
use new_draft::{PreviewEnv, PreviewWorker};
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
    Done {
        preview_env: Option<Arc<PreviewEnv>>,
    },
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
        new_worktree: bool,
        state: &mut PaletteState,
    ) {
        if !matches!(self, Self::Idle) {
            return;
        }
        let workspace = workspace.clone();
        let runtime_paths = runtime_paths.clone();
        let state_paths = state_paths.clone();
        self.start_with_env(Instant::now(), state, move || {
            load_launch(&workspace, &runtime_paths, &state_paths, mux, new_worktree)
        });
    }

    #[cfg(test)]
    fn start_with(
        &mut self,
        started: Instant,
        state: &mut PaletteState,
        work: impl FnOnce() -> LaunchDataState + Send + 'static,
    ) {
        self.start_with_env(started, state, move || (work(), None));
    }

    fn start_with_env(
        &mut self,
        started: Instant,
        state: &mut PaletteState,
        work: impl FnOnce() -> (LaunchDataState, Option<Arc<PreviewEnv>>) + Send + 'static,
    ) {
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("rimz-palette-launch".to_owned())
            .spawn(move || {
                let _ = tx.send(work());
            }) {
            Ok(_) => *self = Self::Pending { started, rx },
            Err(error) => {
                *self = Self::Done { preview_env: None };
                state.set_launch_state(LaunchDataState::ConfigError(format!(
                    "loading machine config: {error}"
                )));
            }
        }
    }

    fn poll(&mut self, now: Instant, state: &mut PaletteState) -> bool {
        let Self::Pending { started, rx } = self else {
            return false;
        };
        match rx.try_recv() {
            Ok((data, preview_env)) => {
                *self = Self::Done { preview_env };
                state.set_launch_state(data);
                true
            }
            Err(TryRecvError::Disconnected) => {
                *self = Self::Done { preview_env: None };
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

    fn take_preview_env(&mut self) -> Option<Arc<PreviewEnv>> {
        match self {
            Self::Done { preview_env } => preview_env.take(),
            Self::Idle | Self::Pending { .. } => None,
        }
    }

    fn poll_timeout(&self, default: Duration) -> Duration {
        match self {
            Self::Pending { .. } => default.min(LAUNCH_POLL_INTERVAL),
            Self::Idle | Self::Done { .. } => default,
        }
    }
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
    /// Card to target until the palette selection moves.
    #[arg(long)]
    from_pane: Option<PaneId>,
    /// Open in a centred multiplexer popup.
    #[arg(long)]
    popup: bool,
    /// Attached tmux client to open on (tmux only).
    #[arg(long, requires = "popup")]
    client: Option<String>,
    /// With --mode new, preselect a new worktree from trunk.
    #[arg(long)]
    new_worktree: bool,
    /// Run this room's last palette launch again, without the palette.
    #[arg(long, conflicts_with_all = ["mode", "new_worktree"])]
    repeat: bool,
}

const NO_LAST_LAUNCH: &str =
    "no palette launch to repeat in this room; start one with rimz palette --mode new";

/// The room's last palette launch: `args` follow `rimz` exactly as they ran.
#[derive(Debug, Serialize, Deserialize)]
struct LastLaunch {
    args: Vec<String>,
    launched_at: u64,
}

fn check_new_worktree(mode: Mode, new_worktree: bool) -> Result<()> {
    if new_worktree && mode != Mode::New {
        return Err(UsageError::new("--new-worktree needs --mode new".to_owned()).into());
    }
    Ok(())
}

fn read_last_launch(path: &Path) -> Result<Vec<String>> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<LastLaunch>(&bytes).ok())
        .map(|record| record.args)
        .filter(|args| !args.is_empty())
        .context(NO_LAST_LAUNCH)
}

/// Runs a launch, and records it as the room's last palette launch once it exits 0.
fn launch_and_record(
    path: &Path,
    args: &[String],
    runner: impl FnOnce(&[String]) -> ChildOutcome,
) -> ChildOutcome {
    let outcome = runner(args);
    if matches!(outcome, ChildOutcome::Success) {
        let record = LastLaunch {
            args: args.to_vec(),
            launched_at: rimz::utils::time::unix_now_ms(),
        };
        if let Err(error) = rimz::disk::atomic::write_temp_then_rename_cache(path, &record) {
            tracing::warn!(%error, path = %path.display(), "cannot record the palette launch");
        }
    }
    outcome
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
    let repeat = args
        .repeat
        .then(|| read_last_launch(&ctx.runtime().palette_last_launch_path()))
        .transpose()?;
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
        return match repeat {
            Some(launch) => run_repeat(&ctx, launch),
            None => run_terminal(&ctx, args.mode, mux, opener, args.new_worktree),
        };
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

/// Runs the recorded launch in this terminal as the `+` mode runs one.
fn run_repeat(ctx: &Ctx, args: Vec<String>) -> Result<()> {
    let action = Action {
        args,
        effect: Effect::Launch,
    };
    writeln!(super::render::out(), "$ {}", action.command_line())?;
    let path = ctx.runtime().palette_last_launch_path();
    match launch_and_record(&path, &action.args, |_| run_child(ctx, &action)) {
        ChildOutcome::Success => Ok(()),
        ChildOutcome::Failure(error) => {
            writeln!(super::render::err(), "{error}")?;
            wait_for_key()?;
            bail!("palette launch failed: {error}")
        }
    }
}

fn run_terminal(
    ctx: &Ctx,
    mode: Mode,
    mux: MuxName,
    opener: Option<PaneId>,
    new_worktree: bool,
) -> Result<()> {
    let mut guard = Some(TerminalModeGuard::enable(
        MouseCapture::Off,
        Screen::Alternate,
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
    if mode == Mode::New && new_worktree {
        state.seed_new_worktree();
    }
    let mut reader =
        PublishedSnapshotReader::new(ctx.runtime().clone(), &ctx.workspace.session_name, None);
    let last_launch = ctx.runtime().palette_last_launch_path();
    let mut launch_loader = LaunchLoader::new();
    let mut preview_worker = PreviewWorker::new();
    let mut next_refresh = Instant::now();
    // Opening in `+` draws the empty launch frame before reading the room snapshot or waiting
    // on profiles, overlapping the first snapshot read with the launch worker.
    let mut defer_first_refresh = mode == Mode::New;
    loop {
        if state.mode() == Mode::New {
            launch_loader.ensure_started(
                &ctx.workspace,
                ctx.runtime(),
                ctx.store.paths(),
                mux,
                new_worktree,
                &mut state,
            );
        }
        launch_loader.poll(Instant::now(), &mut state);
        if let Some(env) = launch_loader.take_preview_env() {
            preview_worker.set_env(env);
        }
        preview_worker.poll(&mut state);
        if !defer_first_refresh && Instant::now() >= next_refresh {
            if let Some(snapshot) = refresh(&mut state, &mut reader, ctx) {
                preview_worker.set_snapshot(Some(snapshot));
            }
            next_refresh = Instant::now() + REFRESH_INTERVAL;
        }
        let mut page_size = 1usize;
        terminal.draw(|frame| {
            page_size = ui::body_height(frame.area());
            render(frame, &mut state, &theme);
        })?;
        if defer_first_refresh {
            defer_first_refresh = false;
            if let Some(snapshot) = refresh(&mut state, &mut reader, ctx) {
                preview_worker.set_snapshot(Some(snapshot));
            }
            next_refresh = Instant::now() + REFRESH_INTERVAL;
            let loaded = launch_loader.poll(Instant::now(), &mut state);
            if let Some(env) = launch_loader.take_preview_env() {
                preview_worker.set_env(env);
            }
            if loaded {
                continue;
            }
        }
        if let Some(req) = state.preview_request_needed() {
            preview_worker.request(req);
        }
        let mut timeout = launch_loader.poll_timeout(EVENT_POLL);
        if preview_worker.is_busy() {
            timeout = timeout.min(LAUNCH_POLL_INTERVAL);
        }
        if !event::poll(timeout)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match state.handle_key(key.code, key.modifiers, page_size) {
            KeyOutcome::Continue => {}
            KeyOutcome::Close => return Ok(()),
            KeyOutcome::Activate => {
                let effect = state.selected_action().map(|action| action.effect);
                let show = effect == Some(Effect::Show);
                if show || effect == Some(Effect::Launch) {
                    drop(guard.take());
                }
                state.activate(|action| match action.effect {
                    Effect::Launch => {
                        launch_and_record(&last_launch, &action.args, |_| run_child(ctx, action))
                    }
                    Effect::Act | Effect::Show => run_child(ctx, action),
                });
                if show || (effect == Some(Effect::Launch) && state.notice.is_some()) {
                    if let Some(notice) = &state.notice {
                        writeln!(super::render::err(), "{}", notice.text)?;
                    }
                    wait_for_key()?;
                }
                if state.closed {
                    return Ok(());
                }
            }
        }
    }
}

fn refresh(
    state: &mut PaletteState,
    reader: &mut PublishedSnapshotReader,
    ctx: &Ctx,
) -> Option<Arc<SidebarSnapshot>> {
    if !published_frame_exists(ctx.runtime(), &ctx.workspace.session_name) {
        state.refresh(Vec::new(), false);
        return None;
    }
    match reader.read_with_config(ctx.store.paths(), MachineConfig::load_settings_lenient()) {
        Ok(snapshot) => {
            state.refresh(candidates(&snapshot), true);
            Some(Arc::new(snapshot))
        }
        Err(error) => {
            state.set_read_error(format!("reading the room: {error}"));
            None
        }
    }
}

/// Loads the `+` mode's live-room check, profiles, model catalog, launch history, and managed
/// worktrees off the draw path the first time the palette enters `+`.
fn load_launch(
    workspace: &ResolvedWorkspace,
    runtime_paths: &RuntimePaths,
    state_paths: &StatePaths,
    mux: MuxName,
    new_worktree: bool,
) -> (LaunchDataState, Option<Arc<PreviewEnv>>) {
    if let Err(error) = rimz::room::require_live_mux(Some(mux), workspace) {
        return (LaunchDataState::NoLiveRoom(error.to_string()), None);
    }
    match MachineConfig::load_with_agent_spec_sources() {
        Ok((machine, sources)) => {
            let machine = Arc::new(machine);
            let setup = launch_setup(
                &machine,
                &sources,
                &workspace.project_root,
                runtime_paths,
                &state_paths.workspace_record,
                new_worktree,
                Timestamp::now(),
            );
            let preview_env = Arc::new(PreviewEnv {
                machine,
                project_root: workspace.project_root.clone(),
                runtime_paths: runtime_paths.clone(),
                state_paths: state_paths.clone(),
            });
            (LaunchDataState::Ready(Box::new(setup)), Some(preview_env))
        }
        Err(error) => (
            LaunchDataState::ConfigError(format!("loading machine config: {error:#}")),
            None,
        ),
    }
}

/// The `+` mode's inputs: the profiles `rimz agents profiles` lists, the model catalog, the
/// folded launch history, and the managed trees when the room's root is a Git repository.
fn launch_setup(
    machine: &MachineConfig,
    sources: &rimz::config::AgentSpecSources,
    project_root: &Path,
    runtime_paths: &RuntimePaths,
    workspace_record: &Path,
    new_worktree: bool,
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
    let logins = RoomLoginSet::resolve(workspace_record, Some(project_root), machine);
    let catalog = ModelCatalog::build(machine, runtime_paths, |kind| logins.default_key(kind));
    let profile_exists = |name: &str| profiles.iter().any(|profile| profile.name == name);
    let history = match rimz::launch_history::view(now, profile_exists) {
        Ok(view) => FoldedHistory::from_view(view, &catalog),
        Err(_) => {
            FoldedHistory::from_unreadable_history(&machine.palette, profile_exists, &catalog)
        }
    };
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
    LaunchSetup {
        profiles,
        root: project_root.to_owned(),
        trees,
        new_worktree,
        catalog,
        history,
        now,
    }
}

fn child_command(program: &Path, workspace: &ResolvedWorkspace, args: &[String]) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&workspace.project_root)
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ));
    command
}

/// A launch runs in the palette's terminal so its prompts can be answered, and without the
/// palette's pane, which placement would otherwise replace.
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
        let mut command = match action.effect {
            Effect::Launch => launch_command(&program, &ctx.workspace, &action.args),
            Effect::Act | Effect::Show => child_command(&program, &ctx.workspace, &action.args),
        };
        let (status, stderr) = match action.effect {
            Effect::Show | Effect::Launch => (command.status()?, String::new()),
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
    let _guard = TerminalModeGuard::enable(MouseCapture::Off, Screen::Main)?;
    loop {
        if matches!(event::read()?, Event::Key(key) if key.kind != KeyEventKind::Release) {
            return Ok(());
        }
    }
}
