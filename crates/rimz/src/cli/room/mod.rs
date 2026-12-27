//! Room entry: the start/attach pipeline from workspace resolution to the mux attach command.

mod attach_exec;
mod resume;
mod start_notice;
#[cfg(test)]
mod tests;

use std::io::{IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use rimz::blocker::{Blocker, Surface};
use rimz::ids::{MuxName, RoomLogins, WorkspaceId};
use rimz::room::session::{
    pick_mux_for_session, session_is_live, session_probe_retry_timeout, session_probe_timeout,
    workspace_record_for_session,
};
use rimz::room::{AttendedRecovery, Rebirth, RoomBirth, RoomBirthSource, RoomContext};
use rimz::utils::time::format_duration_bound;
use rimz::{RuntimePaths, workspace::record::WorkspaceRecord};

use crate::cli::hooks::{HookInstallMode, ensure_detected_agent_hooks};
use crate::cli::{
    AttachArgs, GlobalFlags, StartArgs, confirm_with_default, first_run, machine_config, render,
    setup,
};

use attach_exec::{
    inside_selected_mux, report_already_inside, run_attach_action, should_report_already_inside,
};
use resume::{report_previous_session_death, report_resume};
use rimz::harness::rebirth::RebirthDisposition;
use start_notice::{report_start_notices, report_version_mismatch_notices};

pub(crate) use attach_exec::{attach_action, launch_attach_command};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachMode {
    Auto,
    Attach,
    Print,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachAction {
    Launch,
    Print(PrintCause),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrintCause {
    Explicit,
    NoTerminal,
    InsideMux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResumePromptMode {
    Interactive,
    Silent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartPosture {
    Attended,
    NoTerminal,
    Reconnect,
}

impl StartPosture {
    fn detect() -> Self {
        if std::env::var_os(rimz::remote::REMOTE_RECONNECT_ENV)
            .is_some_and(|value| !value.is_empty())
        {
            return Self::Reconnect;
        }
        if std::io::stdin().is_terminal() {
            Self::Attended
        } else {
            Self::NoTerminal
        }
    }

    fn is_attended(self) -> bool {
        self == Self::Attended
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoomSituation {
    CurrentRoom,
    LiveElsewhere,
    NotRunning,
}

fn room_situation(pin_matches: bool, session_live: bool) -> RoomSituation {
    if pin_matches {
        return RoomSituation::CurrentRoom;
    }
    if session_live {
        return RoomSituation::LiveElsewhere;
    }
    RoomSituation::NotRunning
}

enum RoomEntry<'a> {
    Start {
        workspace: rimz::ResolvedWorkspace,
        args: &'a StartArgs,
        mux: MuxName,
        first_run: bool,
    },
    StartDetached {
        workspace: rimz::ResolvedWorkspace,
        mux: MuxName,
        no_resume: bool,
        confirm_resume: bool,
        agent_shell_persistence: rimz::harness::launch::AgentShellPersistence,
    },
    WebSession {
        record: &'a WorkspaceRecord,
        no_resume: bool,
        confirm_resume: bool,
    },
    AttachCwd {
        workspace: rimz::ResolvedWorkspace,
        mode: AttachMode,
        no_resume: bool,
        refresh_ms: Option<u16>,
    },
    AttachSession {
        session: String,
        mode: AttachMode,
        no_resume: bool,
        refresh_ms: Option<u16>,
        record: Result<Option<Box<WorkspaceRecord>>>,
    },
}

impl RoomEntry<'_> {
    fn mode(&self) -> AttachMode {
        match self {
            Self::Start { args, .. } => args.attach.mode(),
            Self::StartDetached { .. } | Self::WebSession { .. } => AttachMode::Print,
            Self::AttachCwd { mode, .. } | Self::AttachSession { mode, .. } => *mode,
        }
    }

    fn no_resume(&self) -> bool {
        match self {
            Self::Start { args, .. } => args.no_resume,
            Self::StartDetached { no_resume, .. } | Self::WebSession { no_resume, .. } => {
                *no_resume
            }
            Self::AttachCwd { no_resume, .. } | Self::AttachSession { no_resume, .. } => *no_resume,
        }
    }

    fn resume_prompt_mode(&self, posture: StartPosture) -> ResumePromptMode {
        let confirm_resume = match self {
            Self::StartDetached { confirm_resume, .. }
            | Self::WebSession { confirm_resume, .. } => *confirm_resume,
            Self::Start { .. } | Self::AttachCwd { .. } | Self::AttachSession { .. } => false,
        };
        resume_prompt_mode(confirm_resume, posture.is_attended())
    }

    fn refresh_ms(&self) -> Option<u16> {
        match self {
            Self::Start { args, .. } => args.refresh_ms,
            Self::StartDetached { .. } | Self::WebSession { .. } => None,
            Self::AttachCwd { refresh_ms, .. } | Self::AttachSession { refresh_ms, .. } => {
                *refresh_ms
            }
        }
    }

    fn session_name(&self) -> &str {
        match self {
            Self::Start { workspace, .. }
            | Self::StartDetached { workspace, .. }
            | Self::AttachCwd { workspace, .. } => &workspace.session_name,
            Self::WebSession { record, .. } => &record.session_name,
            Self::AttachSession { session, .. } => session,
        }
    }

    /// Keep a failed record lookup distinct from a known missing record because
    /// only the latter proves a named session is foreign.
    fn workspace_record_id(&self) -> std::result::Result<Option<&WorkspaceId>, ()> {
        match self {
            Self::Start { workspace, .. }
            | Self::StartDetached { workspace, .. }
            | Self::AttachCwd { workspace, .. } => Ok(Some(&workspace.workspace_id)),
            Self::WebSession { record, .. } => Ok(Some(&record.workspace_id)),
            Self::AttachSession { record, .. } => match record {
                Ok(record) => Ok(record.as_ref().map(|record| &record.workspace_id)),
                Err(_) => Err(()),
            },
        }
    }
}

fn resume_prompt_mode(confirm_resume: bool, stdin_is_terminal: bool) -> ResumePromptMode {
    if confirm_resume || stdin_is_terminal {
        ResumePromptMode::Interactive
    } else {
        ResumePromptMode::Silent
    }
}

pub(crate) fn start(args: StartArgs, globals: &GlobalFlags) -> Result<()> {
    let posture = StartPosture::detect();
    let workspace = match rimz::WorkspaceResolver::resolve(&args.path, globals.root.clone()) {
        Ok(workspace) => workspace,
        Err(err) => {
            return Err(anyhow::Error::new(err))
                .with_context(|| format!("resolving workspace at {}", args.path.display()));
        }
    };
    // The first plain start asks for the multiplexer ahead of room admission,
    // since the answer decides which backend admits the birth.
    let mux_answer = ask_first_start_mux(&workspace.session_name, globals, posture)?;
    // The answer is a default, not a `--mux`: a room another terminal birthed
    // on either backend while the question waited still takes this start.
    let answer_pick = mux_answer.filter(|_| !session_is_live_anywhere(&workspace.session_name));
    // A live room owns this path's session, so attach on its backend rather
    // than the auto-selected default. An explicit rival `--mux` still flows to
    // the birth guard below and refuses the cross-backend split.
    let mux = render::room::present_mux_pick(pick_mux_for_session(
        &workspace.session_name,
        answer_pick.or(globals.mux),
    ))?;
    // A same-mux room can't be nested: if we're already inside this backend's
    // session, report the directory's room and stop before any launch side
    // effect — hook install, session birth, sidebar, or the doomed nested
    // `attach`.
    if should_report_already_inside(args.attach.mode(), inside_selected_mux(mux)) {
        let in_room = crate::cli::pinned_room_root().is_some_and(|pin| {
            pin.canonicalize().ok() == workspace.project_root.canonicalize().ok()
        });
        let situation = room_situation(
            in_room,
            !in_room && session_is_live(mux, &workspace.session_name),
        );
        if !args.account.is_empty() && situation == RoomSituation::NotRunning {
            bail!(
                "--account applies when a room is born, and {mux} can't start one inside this session; detach and rerun the same command"
            );
        }
        if !args.account.is_empty() {
            bail!(
                "--account applies when a room is born, and this room is already running; run `rimz accounts use <KIND> <NAME>` to change its default for future launches"
            );
        }
        report_already_inside(mux, &workspace.session_name, situation)?;
        return Ok(());
    }
    if posture != StartPosture::Reconnect {
        report_start_notices(&workspace)?;
    }
    let first_run = ensure_default_config_for_start(posture)?;
    // No config read or write here may refuse the start: the answer already
    // picked this birth's backend.
    if let Some(answer) = mux_answer
        && first_run::mux_answer_differs(&rimz::config::MachineConfig::load_lenient(), answer)
        && let Err(error) =
            rimz::config::ConfigEditor::machine().set("mux.default", answer.as_str())
    {
        writeln!(
            render::err(),
            "rimz: warning: mux.default not saved: {error:#}"
        )?;
    }
    enter_room(
        RoomEntry::Start {
            workspace,
            args: &args,
            mux,
            first_run,
        },
        globals,
        posture,
    )
}

pub(crate) fn ensure_workspace_room_for_web(
    path: &Path,
    globals: &GlobalFlags,
    no_resume: bool,
    confirm_resume: bool,
) -> Result<RoomContext> {
    preflight_web_engine()?;
    ensure_workspace_room_detached(
        path,
        globals,
        no_resume,
        confirm_resume,
        rimz::harness::launch::AgentShellPersistence::Room,
    )
}

pub(crate) fn ensure_workspace_room_detached(
    path: &Path,
    globals: &GlobalFlags,
    no_resume: bool,
    confirm_resume: bool,
    agent_shell_persistence: rimz::harness::launch::AgentShellPersistence,
) -> Result<RoomContext> {
    let posture = StartPosture::detect();
    let workspace = rimz::WorkspaceResolver::resolve(path, globals.root.clone())
        .with_context(|| format!("resolving workspace at {}", path.display()))?;
    let mux =
        render::room::present_mux_pick(pick_mux_for_session(&workspace.session_name, globals.mux))?;
    ensure_default_config_for_start(posture)?;
    let ready = prepare_room(
        RoomEntry::StartDetached {
            workspace,
            mux,
            no_resume,
            confirm_resume,
            agent_shell_persistence,
        },
        globals,
        posture,
    )?;
    managed_context_from_ready(ready)
}

pub(crate) fn ensure_session_room_for_web(
    session: &str,
    globals: &GlobalFlags,
    no_resume: bool,
    confirm_resume: bool,
) -> Result<RoomContext> {
    let posture = StartPosture::detect();
    let record = workspace_record_for_web_session(session)?;
    preflight_web_engine()?;
    let ready = prepare_room(
        RoomEntry::WebSession {
            record: &record,
            no_resume,
            confirm_resume,
        },
        globals,
        posture,
    )?;
    managed_context_from_ready(ready)
}

pub(crate) fn web_room_for_session(session: &str, globals: &GlobalFlags) -> Result<RoomContext> {
    let mux = render::room::present_mux_pick(pick_mux_for_session(session, globals.mux))?;
    let record = workspace_record_for_web_session(session)?;
    RoomContext::from_record(&record, machine_config(), mux)
}

pub(crate) fn existing_web_room_for_path(
    path: &Path,
    globals: &GlobalFlags,
) -> Result<RoomContext> {
    let workspace = rimz::WorkspaceResolver::resolve(path, globals.root.clone())
        .with_context(|| format!("resolving workspace at {}", path.display()))?;
    let record = workspace_record_for_session(&workspace.session_name)
        .context("checking RimZ workspace record")?;
    let Some(record) = record else {
        bail!(
            "workspace session `{}` has not been born by RimZ; run `rimz web open {}` or `rimz start {}` first",
            workspace.session_name,
            path.display(),
            path.display(),
        );
    };
    let mux =
        render::room::present_mux_pick(pick_mux_for_session(&record.session_name, globals.mux))?;
    RoomContext::from_record(&record, machine_config(), mux)
}

fn managed_context_from_ready(ready: ReadyRoom) -> Result<RoomContext> {
    match ready {
        ReadyRoom::Managed(context) => Ok(*context),
        ReadyRoom::External { session_name, .. } => {
            bail!("session `{session_name}` is not a managed RimZ room")
        }
    }
}

fn workspace_record_for_web_session(session: &str) -> Result<WorkspaceRecord> {
    let record = workspace_record_for_session(session).context("checking RimZ workspace record")?;
    let Some(record) = record else {
        bail!(
            "session `{session}` is not a known RimZ workspace session; run `rimz list` or open the workspace with `rimz start` first"
        );
    };
    Ok(record)
}

fn preflight_web_engine() -> Result<()> {
    rimz::web::preflight()?;
    Ok(())
}

/// Ask for the multiplexer on a machine's first attended start, when both are
/// installed and nothing else decides it. `None` when the question is not asked.
fn ask_first_start_mux(
    session: &str,
    globals: &GlobalFlags,
    posture: StartPosture,
) -> Result<Option<MuxName>> {
    let config_missing =
        !rimz::disk::entry_exists(&rimz::config::MachineConfig::config_path()).unwrap_or(true);
    let gate = first_run::FirstStartMux {
        first_run: config_missing && rimz::disk::paths::legacy_config_roots().is_empty(),
        attended: posture.is_attended(),
        flag: globals.mux,
        enclosing: rimz::mux::enclosing_mux(),
    };
    let asks = gate.asks(rimz::mux::is_installed, || {
        session_is_live_anywhere(session)
    });
    if !asks {
        return Ok(None);
    }
    let config = rimz::config::MachineConfig::load().unwrap_or_default();
    let answer =
        first_run::ask_first_start_mux(&config, &mut std::io::stdin().lock(), &mut render::err())?;
    match answer {
        Some(mux) => Ok(Some(mux)),
        None => bail!("quit before the room opened; nothing changed"),
    }
}

fn session_is_live_anywhere(session: &str) -> bool {
    session_is_live(MuxName::Zellij, session) || session_is_live(MuxName::Tmux, session)
}

fn ensure_default_config_for_start(posture: StartPosture) -> Result<bool> {
    let config_path = rimz::config::MachineConfig::config_path();
    ensure_default_config_for_start_with(
        &config_path,
        || !rimz::disk::paths::legacy_config_roots().is_empty(),
        posture,
        setup::ensure_default_config,
        report_initialized_config,
    )
}

fn ensure_default_config_for_start_with(
    config_path: &Path,
    has_legacy_roots: impl FnOnce() -> bool,
    posture: StartPosture,
    ensure_defaults: impl FnOnce() -> Result<bool>,
    report: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let config_was_missing = !rimz::disk::entry_exists(config_path).unwrap_or(true);
    if config_was_missing && has_legacy_roots() {
        return Ok(false);
    }
    let wrote_defaults = ensure_defaults()?;
    let first_run = config_was_missing && config_path.exists();
    if first_run && wrote_defaults && !posture.is_attended() {
        report()?;
    }
    Ok(first_run)
}

fn report_initialized_config() -> Result<()> {
    let config_path = rimz::config::MachineConfig::config_path();
    let config_dir = config_path.parent().unwrap_or(config_path.as_path());
    let mut err = std::io::stderr().lock();
    writeln!(
        err,
        "rimz: initialized config under {} — customize files there (`rimz config path`).",
        render::home_relative(&config_dir.display().to_string())
    )?;
    Ok(())
}

pub(crate) fn attach(args: AttachArgs, globals: &GlobalFlags) -> Result<()> {
    let posture = StartPosture::detect();
    let mode = args.attach.mode();
    match args.workspace {
        Some(session) => enter_room(
            RoomEntry::AttachSession {
                record: workspace_record_for_session(&session).map(|record| record.map(Box::new)),
                session,
                mode,
                no_resume: args.no_resume,
                refresh_ms: args.refresh_ms,
            },
            globals,
            posture,
        ),
        None => {
            let workspace = rimz::WorkspaceResolver::resolve(".", globals.root.clone())?;
            enter_room(
                RoomEntry::AttachCwd {
                    workspace,
                    mode,
                    no_resume: args.no_resume,
                    refresh_ms: args.refresh_ms,
                },
                globals,
                posture,
            )
        }
    }
}

fn enter_room(entry: RoomEntry<'_>, globals: &GlobalFlags, posture: StartPosture) -> Result<()> {
    let mode = entry.mode();
    let ready = prepare_room(entry, globals, posture)?;
    finish_attach(ready, mode)
}

enum ReadyRoom {
    Managed(Box<RoomContext>),
    External {
        session_name: String,
        mux_config: Box<rimz::config::MultiplexerConfig>,
        mux: MuxName,
    },
}

fn prepare_room(
    entry: RoomEntry<'_>,
    globals: &GlobalFlags,
    posture: StartPosture,
) -> Result<ReadyRoom> {
    let mut machine_config = machine_config();

    let mux = match &entry {
        RoomEntry::Start { mux, .. } | RoomEntry::StartDetached { mux, .. } => *mux,
        _ => {
            render::room::present_mux_pick(pick_mux_for_session(entry.session_name(), globals.mux))?
        }
    };

    run_room_preflights(&entry, mux)?;

    let backend = rimz::mux::backend_for(mux);
    if let RoomEntry::Start { workspace, .. }
    | RoomEntry::StartDetached { workspace, .. }
    | RoomEntry::AttachCwd { workspace, .. } = &entry
        && let Some(room) = rimz::room::teardown::IncompatibleRoom::claim(workspace)?
    {
        render::room::print_replaced_room(&room.replace(backend.as_ref())?)?;
    }
    // Capture whether this is a plain reattach *before* `ensure_session`, which on
    // tmux would create the session and erase the distinction. A live room never
    // re-seeds prior agents, and its health verdict is reused by the attach gate.
    let workspace_record_id = entry.workspace_record_id();
    let preflight_health =
        RoomContext::preflight_live_session(mux, entry.session_name(), workspace_record_id)?;
    let was_live = preflight_health.is_some();
    report_version_mismatch_notices(
        workspace_record_id.ok().flatten(),
        mux,
        entry.session_name(),
        was_live,
        posture,
    )?;

    // Every entry that births a room resolves its accounts; only
    // `start` takes flags, and only `start` re-judges a room already live.
    let birth_root = match &entry {
        RoomEntry::Start { workspace, .. } | RoomEntry::StartDetached { workspace, .. } => {
            Some(workspace.project_root.as_path())
        }
        _ if was_live => None,
        RoomEntry::AttachCwd { workspace, .. } => Some(workspace.project_root.as_path()),
        RoomEntry::WebSession { record, .. } => Some(record.project_root.as_path()),
        RoomEntry::AttachSession {
            record: Ok(Some(record)),
            ..
        } => Some(record.project_root.as_path()),
        RoomEntry::AttachSession { .. } => None,
    };
    if let Some(project_root) = birth_root {
        birth_socket_preflight(mux, was_live, project_root)?;
    }

    let source = match &entry {
        RoomEntry::Start { workspace, .. }
        | RoomEntry::StartDetached { workspace, .. }
        | RoomEntry::AttachCwd { workspace, .. } => Some(RoomBirthSource::Resolved(workspace)),
        RoomEntry::WebSession { record, .. } => Some(RoomBirthSource::Recorded(record)),
        // Only a session RimZ owns (a matching record) is force-reset; a bare
        // external session by this name is never torn down.
        RoomEntry::AttachSession {
            record: Ok(Some(record)),
            ..
        } => Some(RoomBirthSource::Recorded(record)),
        RoomEntry::AttachSession {
            session, record, ..
        } => {
            if !was_live {
                let message = unknown_session_message(mux, session);
                if let RoomEntry::AttachSession {
                    record: Err(error), ..
                } = entry
                {
                    return Err(error).context(message);
                }
                bail!(message);
            }
            match record {
                Ok(_) => tracing::warn!(
                    session = %session,
                    "no workspace record matches session; emitting attach command only",
                ),
                Err(err) => tracing::warn!(
                    session = %session,
                    error = %err,
                    "workspace record lookup failed; emitting attach command only",
                ),
            }
            None
        }
    };
    let admitted = source
        .map(|source| rimz::room::admit_birth(source, mux).map(|admission| (source, admission)))
        .transpose()?;

    if matches!(entry, RoomEntry::Start { .. }) && !was_live {
        let hook_mode = match posture {
            StartPosture::Attended => HookInstallMode::Attended,
            StartPosture::NoTerminal => HookInstallMode::NoTerminal,
            StartPosture::Reconnect => HookInstallMode::Reconnect,
        };
        if let Err(error) = ensure_detected_agent_hooks(hook_mode, None) {
            writeln!(render::err(), "rimz: warning: {error:#}")?;
        }
    }
    if let RoomEntry::Start {
        first_run: true, ..
    } = &entry
        && posture.is_attended()
    {
        let mut out = render::err();
        first_run::write_first_start_defaults(&machine_config, mux, &mut out)?;
        writeln!(out, "Opening the room...")?;
        match rimz::config::MachineConfig::load() {
            Ok(config) => machine_config = std::sync::Arc::new(config),
            Err(err) => {
                let (config, detail) = err
                    .diagnosis()
                    .map(|diagnosis| (diagnosis.path().display().to_string(), diagnosis.summary()))
                    .unwrap_or_default();
                tracing::warn!(
                    error = %err,
                    config = %config,
                    detail = %detail,
                    "first-run config reload failed; using startup config for this room"
                );
            }
        }
    }

    if let RoomEntry::Start { workspace, .. } = &entry
        && !was_live
        && posture.is_attended()
    {
        prompt_project_trust(&workspace.project_root);
    }

    let requested = match &entry {
        RoomEntry::Start { args, .. } => crate::cli::accounts::requested_logins(&args.account)?,
        _ => RoomLogins::new(),
    };
    let logins = birth_root
        .map(|project_root| {
            rimz::room::resolve_birth_logins(project_root, &machine_config, &requested)
        })
        .transpose()?;
    let starting = matches!(
        entry,
        RoomEntry::Start { .. } | RoomEntry::StartDetached { .. }
    );
    if let RoomEntry::Start { workspace, .. } = &entry
        && let Some(logins) = &logins
    {
        let logins = start_folder_trust_logins(
            workspace,
            logins,
            &machine_config.accounts,
            was_live,
            !entry.no_resume() && machine_config.resume.on_rebirth,
        );
        if let Err(error) = prompt_folder_trust(workspace, &logins, posture) {
            writeln!(crate::cli::render::err(), "rimz: folder trust: {error}")?;
        }
    } else if let RoomEntry::Start { workspace, .. } | RoomEntry::StartDetached { workspace, .. } =
        &entry
        && posture != StartPosture::Reconnect
        && let Err(error) = crate::cli::folder_trust::collect(workspace)
            .and_then(|rows| warn_restricted_folder_trust(&rows))
    {
        writeln!(crate::cli::render::err(), "rimz: folder trust: {error}")?;
    }

    let background_view = starting;

    let ready = if let Some((source, admission)) = admitted {
        let mut context =
            RoomContext::prepare_birth(source, machine_config.clone(), mux, &requested, admission)?
                .with_agent_shell_persistence(match &entry {
                    RoomEntry::StartDetached {
                        agent_shell_persistence,
                        ..
                    } => *agent_shell_persistence,
                    _ => rimz::harness::launch::AgentShellPersistence::Room,
                })
                .saving_terminal_path(matches!(
                    entry,
                    RoomEntry::Start { .. }
                        | RoomEntry::AttachCwd { .. }
                        | RoomEntry::AttachSession { .. }
                ));
        let cwd = match source {
            RoomBirthSource::Resolved(workspace) => workspace.worktree_root.clone(),
            RoomBirthSource::Recorded(record) => record.project_root.clone(),
        };
        birth_managed_room(
            &mut context,
            preflight_health,
            entry.no_resume(),
            entry.resume_prompt_mode(posture),
            entry.refresh_ms(),
            background_view,
            cwd,
        )?;
        if was_live {
            recover_parked_agents(&context, entry.no_resume(), posture.is_attended())?;
        }
        ReadyRoom::Managed(Box::new(context))
    } else {
        ReadyRoom::External {
            session_name: entry.session_name().to_owned(),
            mux_config: Box::new(rimz::config::MultiplexerConfig::from(
                machine_config.as_ref(),
            )),
            mux,
        }
    };

    if matches!(&entry, RoomEntry::Start { .. }) && machine_config.web.enabled {
        match rimz::web::ensure_daemon(&machine_config) {
            Ok(outcome) => render::web_warnings(&outcome.warnings),
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "rimz: browser daemon was not started: {err}"
                );
            }
        }
    }

    Ok(ready)
}

fn unknown_session_message(mux: MuxName, session: &str) -> String {
    let known = rimz::workspace::known_workspaces().unwrap_or_default();
    let nearest = rimz::utils::suggest::nearest_name(
        session,
        known
            .iter()
            .map(|workspace| workspace.session_name.as_str()),
    );
    let hint = nearest
        .map(|name| format!("did you mean `{name}`?   "))
        .unwrap_or_default();
    format!("no room or {mux} session named `{session}`\n{hint}all rooms: rimz list --all")
}

fn birth_managed_room(
    context: &mut RoomContext,
    preflight_health: Option<rimz::mux::SessionHealth>,
    no_resume: bool,
    resume_prompt: ResumePromptMode,
    refresh_ms: Option<u16>,
    background_view: bool,
    cwd: std::path::PathBuf,
) -> Result<()> {
    let was_live = preflight_health.is_some();
    let rebirth = if was_live {
        let paths = rimz::StatePaths::for_workspace(context.workspace_id().clone())?;
        rimz::harness::hibernate::reconcile_at(&paths)?;
        tracing::debug!(workspace = %context.workspace_id(), "rebirth: session already live, inspection skipped");
        Rebirth::Live
    } else {
        match context.inspect_rebirth(no_resume) {
            Ok(plan) => {
                let preview = plan.preview();
                if preview.pane_count() > 0
                    && let Some(death) = preview.death()
                {
                    report_previous_session_death(death);
                }
                let disposition = prompt_disposition(&preview, resume_prompt)?;
                tracing::debug!(workspace = %context.workspace_id(), candidates = preview.candidate_count(), panes = preview.pane_count(), ?disposition, "rebirth: inspected");
                preflight_recovery(&plan, disposition)?;
                Rebirth::Selected {
                    plan: Box::new(plan),
                    disposition,
                }
            }
            Err(err) => {
                tracing::warn!(workspace = %context.workspace_id(), error = %err, "rebirth inspection skipped");
                Rebirth::Fresh
            }
        }
    };
    let outcome = render::room::present_birth_outcome(
        context.birth(RoomBirth {
            cwd,
            rebirth,
            preflight_health,
            background_view,
            refresh_ms,
            recovery: if std::io::stdin().is_terminal() {
                AttendedRecovery::Reset
            } else {
                AttendedRecovery::RequireExplicitReset
            },
        }),
        context.session_name(),
    )?;
    for warning in &outcome.skipped {
        writeln!(render::err(), "rimz: warning: {}", warning.message)?;
    }
    if let Some(warning) = &outcome.deferred_sidebar_warning {
        writeln!(render::err(), "rimz: warning: {warning}")?;
    }
    for launch in &outcome.resume.team_launches {
        rimz::harness::assist_log::record_tier_fallbacks(launch.batch.identities());
    }
    report_resume(&outcome.resume);
    Ok(())
}

/// Reconcile parked recovery without prompting or opening tabs in a live room.
fn recover_parked_agents(context: &RoomContext, no_resume: bool, attended: bool) -> Result<()> {
    let outcome = match context.reconcile_parked_recovery(no_resume, attended) {
        Ok(outcome) => outcome,
        Err(err) => {
            tracing::warn!(workspace = %context.workspace_id(), error = %err, "parked recovery reconciliation skipped");
            return Ok(());
        }
    };
    for warning in &outcome.warnings {
        writeln!(crate::cli::render::err(), "rimz: {warning}")?;
    }
    if outcome.parked > 0 {
        let labels = if outcome.labels.is_empty() {
            String::new()
        } else {
            format!(" ({})", outcome.labels.join(", "))
        };
        writeln!(
            crate::cli::render::err(),
            "rimz: {} agent{} from an earlier session {} parked{labels}; rimz agents resume <lane> brings a lane back, rimz start --no-resume ends them",
            outcome.parked,
            if outcome.parked == 1 { "" } else { "s" },
            if outcome.parked == 1 { "stays" } else { "stay" },
        )?;
    } else if outcome.ended > 0 {
        writeln!(
            crate::cli::render::err(),
            "rimz: ended {} parked agent{} (--no-resume)",
            outcome.ended,
            if outcome.ended == 1 { "" } else { "s" },
        )?;
    } else if no_resume {
        writeln!(
            crate::cli::render::err(),
            "rimz: --no-resume changed nothing: the room was already running with no parked agents"
        )?;
    }
    Ok(())
}

fn preflight_recovery(
    plan: &rimz::harness::rebirth::RebirthPlan,
    disposition: RebirthDisposition,
) -> Result<()> {
    if !disposition.recovers() {
        return Ok(());
    }
    for root in plan.checkout_roots() {
        if let Err(error) = crate::cli::launch_interaction::admit_lsp(root, &machine_config()) {
            tracing::warn!(%error, "language-server admission skipped; recovering without it");
        }
    }
    Ok(())
}

fn run_room_preflights(entry: &RoomEntry<'_>, mux: MuxName) -> Result<()> {
    match entry {
        RoomEntry::Start {
            workspace, args, ..
        } => {
            rimz_socket_environment_preflight(&workspace.project_root)?;
            let rerun = start_under(mux.other(), &workspace.worktree_root, &args.account);
            mux_environment_preflight(mux, &workspace.session_name, Some(rerun))
        }
        RoomEntry::StartDetached { workspace, .. } | RoomEntry::AttachCwd { workspace, .. } => {
            rimz_socket_environment_preflight(&workspace.project_root)?;
            mux_environment_preflight(mux, &workspace.session_name, None)
        }
        RoomEntry::WebSession { record, .. } => {
            rimz_socket_environment_preflight(&record.project_root)?;
            mux_environment_preflight(mux, &record.session_name, None)
        }
        RoomEntry::AttachSession {
            session, record, ..
        } => {
            mux_environment_preflight(mux, session, None)?;
            if let Ok(Some(record)) = record {
                rimz_socket_environment_preflight(&record.project_root)?;
            }
            Ok(())
        }
    }
}

/// The attended start's folder-trust offer: the rows it shows, and the kinds it
/// remembers as declined.
struct FolderTrustOffer<'a> {
    rows: Vec<&'a rimz::agents::FolderTrustRow>,
    decline: Vec<String>,
    /// Whether any shown row can be granted, so the start asks the question.
    /// With none, the start prints the fixes and records `decline` at once, so
    /// the same fixes print once until the gap set changes.
    asks: bool,
}

fn folder_trust_offer<'a>(
    rows: &'a [rimz::agents::FolderTrustRow],
    dismissed: &[String],
) -> FolderTrustOffer<'a> {
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| {
            matches!(row.trust, rimz::agents::FolderTrust::Undecided(_))
                && !dismissed.iter().any(|kind| kind == row.kind)
        })
        .collect();
    let mut decline = Vec::new();
    for row in &rows {
        if !decline.iter().any(|kind| kind == row.kind) {
            decline.push(row.kind.to_owned());
        }
    }
    let asks = rows.iter().any(
        |row| matches!(&row.trust, rimz::agents::FolderTrust::Undecided(gap) if gap.grant.is_ok()),
    );
    FolderTrustOffer {
        rows,
        decline,
        asks,
    }
}

fn warn_restricted_folder_trust(rows: &[rimz::agents::FolderTrustRow]) -> Result<()> {
    for row in rows {
        if let rimz::agents::FolderTrust::Restricted { key } = &row.trust {
            crate::cli::launch_interaction::preflight(
                row.kind,
                key,
                Some(rimz::agents::FolderTrust::Restricted { key: key.clone() }),
                None,
            )?;
        }
    }
    Ok(())
}

fn start_folder_trust_logins(
    workspace: &rimz::ResolvedWorkspace,
    logins: &rimz::agents::RoomAccounts,
    accounts: &rimz::config::AccountsConfig,
    was_live: bool,
    recovering: bool,
) -> rimz::agents::RoomLoginSet {
    let set = rimz::agents::RoomLoginSet::new(
        Some(logins.clone()),
        Some(rimz::agents::LoginCatalog::room_view(accounts).0),
        rimz::agents::ambient_env(),
    );
    if !was_live && !recovering {
        return set;
    }
    let agents: Vec<_> = crate::cli::open_existing_store(workspace)
        .ok()
        .flatten()
        .and_then(|store| store.runtime_projection(rimz::RuntimeScope::Audit).ok())
        .map(|projection| {
            projection
                .agents
                .into_iter()
                .filter(|agent| !agent.replaced && (was_live || agent.parent_agent_id.is_none()))
                .collect()
        })
        .unwrap_or_default();
    set.with_agents(&agents)
}

fn prompt_folder_trust(
    workspace: &rimz::ResolvedWorkspace,
    logins: &rimz::agents::RoomLoginSet,
    posture: StartPosture,
) -> Result<()> {
    use rimz::agents::FolderTrust;
    if posture == StartPosture::Reconnect {
        return Ok(());
    }
    let dismissed = rimz::trust::dismissed_folder_trust_kinds(&workspace.project_root);
    let rows = rimz::agents::folder_trust_rows(
        logins,
        &workspace.worktree_root,
        workspace.launch_repo_root(),
    );
    warn_restricted_folder_trust(&rows)?;
    let FolderTrustOffer {
        rows,
        decline: declined_kinds,
        asks,
    } = folder_trust_offer(&rows, &dismissed);
    if rows.is_empty() {
        return Ok(());
    }
    if !posture.is_attended() {
        for row in rows {
            if let FolderTrust::Undecided(gap) = &row.trust {
                writeln!(
                    crate::cli::render::err(),
                    "rimz: {} has no trust decision for `{}`; {}",
                    row.kind,
                    gap.key.display(),
                    gap.fix(row.kind)
                )?;
            }
        }
        return Ok(());
    }
    let kinds = crate::cli::folder_trust::preview(&rows)?;
    if !asks {
        rimz::trust::dismiss_folder_trust_prompt(&workspace.project_root, &declined_kinds)?;
        return Ok(());
    }
    let mut prompt_kinds = Vec::new();
    for kind in &kinds {
        if !prompt_kinds.contains(kind) {
            prompt_kinds.push(kind.clone());
        }
    }
    if crate::cli::confirm_with_default(
        &format!(
            "Trust this folder for {} (their folder-trust prompts stop appearing)?",
            prompt_kinds.join(", ")
        ),
        false,
    )? {
        let grantable: Vec<_> = rows
            .into_iter()
            .filter(|row| kinds.iter().any(|kind| kind == row.kind))
            .collect();
        rimz::trust::clear_folder_trust_dismissal(&workspace.project_root)?;
        crate::cli::folder_trust::grant(&grantable, "rimz", "rimz trust grant")?;
    } else {
        rimz::trust::dismiss_folder_trust_prompt(&workspace.project_root, &declined_kinds)?;
        writeln!(
            crate::cli::render::err(),
            "rimz: left undecided; run `rimz trust grant --harness` when ready."
        )?;
    }
    Ok(())
}

struct ProjectTrustCopy {
    header: &'static str,
    question: &'static str,
    granted_notice: &'static str,
    decline_line: &'static str,
}

fn project_trust_copy(offer: &rimz::trust::TrustOffer) -> ProjectTrustCopy {
    use rimz::trust::ItemKind;

    let has_config = offer.items.iter().any(|item| item.id.kind.is_config_item());
    let has_definitions = offer.items.iter().any(|item| {
        matches!(
            item.id.kind,
            ItemKind::Agent | ItemKind::Subagent | ItemKind::Team | ItemKind::Trait
        )
    });
    let has_workflows = offer
        .items
        .iter()
        .any(|item| item.id.kind == ItemKind::Workflow);
    match (has_config, has_definitions, has_workflows) {
        (false, true, false) => ProjectTrustCopy {
            header: "This project ships definitions in .rimz/ that stay inert",
            question: "Trust these project definitions on this machine?",
            granted_notice: "rimz: granted — shown repository definitions are now active.",
            decline_line: "RimZ won't ask again until pending items change.",
        },
        (false, true, true) => ProjectTrustCopy {
            header: "This project ships definitions and workflows in .rimz/ that stay inert",
            question: "Trust these project definitions and workflows on this machine?",
            granted_notice: "rimz: granted — shown repository definitions and workflows are now active.",
            decline_line: "RimZ won't ask again until pending items change.",
        },
        (false, false, _) => ProjectTrustCopy {
            header: "This project ships workflows in .rimz/workflows/ that stay inert",
            question: "Trust these project workflows on this machine?",
            granted_notice: "rimz: granted — shown repository workflows are now active.",
            decline_line: "RimZ won't ask again until pending items change.",
        },
        (true, true, true) => ProjectTrustCopy {
            header: "This project ships .rimz/config.toml, definitions, and workflows in .rimz/ that stay inert",
            question: "Trust these project config items, definitions, and workflows on this machine?",
            granted_notice: "rimz: granted — shown project items are now active.",
            decline_line: "RimZ won't ask again until pending items change.",
        },
        (true, true, false) => ProjectTrustCopy {
            header: "This project ships .rimz/config.toml and definitions in .rimz/ that stay inert",
            question: "Trust these project config items and definitions on this machine?",
            granted_notice: "rimz: granted — shown project items are now active.",
            decline_line: "RimZ won't ask again until pending items change.",
        },
        (true, false, true) => ProjectTrustCopy {
            header: "This project ships .rimz/config.toml and .rimz/workflows/ that stay inert",
            question: "Trust these project config items and workflows on this machine?",
            granted_notice: "rimz: granted — shown project items are now active.",
            decline_line: "RimZ won't ask again until pending items change.",
        },
        (true, false, false) => ProjectTrustCopy {
            header: "This project ships .rimz/config.toml with config that stays inert",
            question: "Trust these project config items on this machine?",
            granted_notice: "rimz: granted — shown project items are now active.",
            decline_line: "RimZ won't ask again until pending items change.",
        },
    }
}

fn prompt_project_trust(project_root: &Path) {
    let offer = match rimz::trust::birth_prompt(project_root) {
        Ok(Some(offer)) => offer,
        Ok(None) => return,
        Err(err) => {
            let (config, detail) = err
                .diagnosis()
                .map(|diagnosis| (diagnosis.path().display().to_string(), diagnosis.summary()))
                .unwrap_or_default();
            tracing::warn!(
                error = %err,
                config = %config,
                detail = %detail,
                "trust birth prompt skipped"
            );
            return;
        }
    };
    if offer.legacy_notice_due
        && matches!(rimz::trust::consume_legacy_notice(project_root), Ok(true))
        && let Err(err) = write_project_trust_notice(&[rimz::trust::LEGACY_TRUST_NOTICE])
    {
        tracing::warn!(error = %err, "legacy trust notice failed");
    }
    if let Err(err) = write_project_trust_offer(&offer) {
        tracing::warn!(error = %err, "trust birth prompt render failed");
        return;
    }
    let copy = project_trust_copy(&offer);
    match confirm_with_default(copy.question, false) {
        Ok(true) => match rimz::trust::grant_offer(&offer) {
            Ok(outcome) => {
                let notices = project_trust_grant_notices(&copy, &outcome);
                let refs: Vec<&str> = notices.iter().map(String::as_str).collect();
                if let Err(err) = write_project_trust_notice(&refs) {
                    tracing::warn!(error = %err, "trust grant notice failed");
                }
            }
            Err(err) => {
                let (config, detail) = err
                    .diagnosis()
                    .map(|diagnosis| (diagnosis.path().display().to_string(), diagnosis.summary()))
                    .unwrap_or_default();
                tracing::warn!(
                    error = %err,
                    config = %config,
                    detail = %detail,
                    "trust grant from birth prompt failed"
                );
            }
        },
        Ok(false) => {
            if let Err(err) = rimz::trust::dismiss_birth_prompt_offer(project_root, &offer) {
                tracing::warn!(error = %err, "recording trust decline failed");
            }
            if let Err(err) = write_project_trust_notice(&[
                "rimz: left held; run `rimz trust grant` when ready.",
                copy.decline_line,
            ]) {
                tracing::warn!(error = %err, "trust decline notice failed");
            }
        }
        Err(err) => tracing::warn!(error = %err, "trust prompt read failed"),
    }
}

fn write_project_trust_offer(offer: &rimz::trust::TrustOffer) -> std::io::Result<()> {
    let mut out = render::err();
    write_project_trust_offer_to(&mut out, offer)
}

fn write_project_trust_offer_to(
    out: &mut impl Write,
    offer: &rimz::trust::TrustOffer,
) -> std::io::Result<()> {
    writeln!(out, "{}", project_trust_copy(offer).header)?;
    writeln!(out, "until you trust them on this machine:")?;
    crate::cli::trust::render_items(out, "items", &offer.items, render::terminal_columns(100))
}

fn project_trust_grant_notices(
    copy: &ProjectTrustCopy,
    outcome: &rimz::trust::OfferGrant,
) -> Vec<String> {
    if outcome.stale.is_empty() {
        return vec![copy.granted_notice.to_owned()];
    }
    let mut lines = Vec::new();
    if !outcome.granted.is_empty() {
        lines.push(format!(
            "rimz: trusted {}.",
            crate::cli::trust::format_item_list(&outcome.granted)
        ));
    }
    lines.push(format!(
        "rimz: changed since the review, left held: {}; run `rimz trust` to review.",
        crate::cli::trust::format_item_list(&outcome.stale)
    ));
    lines
}

fn write_project_trust_notice(lines: &[&str]) -> std::io::Result<()> {
    let mut out = render::err();
    for line in lines {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

/// The session name a Zellij birth will take and must fit the socket budget:
/// a dead room is born under its state dir name, which can differ from the
/// recorded name the entry preflight judged. A live room keeps its name.
fn birth_socket_name(mux: MuxName, was_live: bool, dir_name: &str) -> Option<&str> {
    (mux == MuxName::Zellij && !was_live).then_some(dir_name)
}

/// Refuse, before the room is touched, a birth whose session name would
/// overflow Zellij's socket path.
pub(in crate::cli) fn birth_socket_preflight(
    mux: MuxName,
    was_live: bool,
    project_root: &Path,
) -> Result<()> {
    let paths = rimz::StatePaths::for_project_root(project_root)?;
    if let Some(name) = birth_socket_name(mux, was_live, paths.dir_name.as_str()) {
        rimz::mux::zellij::socket_preflight(name)?;
    }
    Ok(())
}

/// The `rimz start` that births the same room, under the same accounts, on
/// `mux`; it names the room by the absolute worktree root it was started
/// from, so it holds from any cwd and a linked worktree stays the cwd.
fn start_under(
    mux: MuxName,
    worktree_root: &Path,
    accounts: &[crate::cli::accounts::AccountFlag],
) -> String {
    let mux = mux.to_string();
    let root = worktree_root.to_string_lossy();
    let accounts: Vec<String> = accounts.iter().map(ToString::to_string).collect();
    crate::cli::usage::shell_command(
        ["rimz", "start", "--mux", mux.as_str(), &root]
            .into_iter()
            .chain(
                accounts
                    .iter()
                    .flat_map(|flag| ["--account", flag.as_str()]),
            ),
    )
}

/// The fix that runs this room under the other multiplexer. `rerun` is the
/// whole command when the user typed a `rimz start`; any other entry names
/// the flag to add.
fn other_mux_fix(blocker: Blocker, other: MuxName, rerun: Option<String>) -> Blocker {
    blocker.with_fix(
        format!("Run this room under {other} (`--mux {other}`)"),
        rerun,
        Surface::Plain,
    )
}

fn mux_environment_preflight(
    mux: MuxName,
    session_name: &str,
    rerun: Option<String>,
) -> Result<()> {
    match mux {
        MuxName::Zellij => {
            rimz::mux::zellij::socket_preflight(session_name)?;
            mux_responsive_preflight(mux, rerun.clone())?;
            zellij_version_preflight(rerun)?;
        }
        // tmux sockets live under its own short per-user socket directory; the
        // RimZ session name does not participate in an AF_UNIX path budget.
        MuxName::Tmux => {
            mux_responsive_preflight(mux, rerun.clone())?;
            let caps = rimz::mux::tmux::capabilities().context("checking tmux version")?;
            tmux_version_preflight(&caps, rerun)?;
        }
    }
    Ok(())
}

fn mux_responsive_preflight(mux: MuxName, rerun: Option<String>) -> Result<()> {
    let backend = rimz::mux::backend_for(mux);
    if let Err(err @ rimz::mux::MuxErr::Timeout { .. }) =
        backend.list_sessions_within(session_probe_timeout())
    {
        let retry = session_probe_retry_timeout();
        {
            let mut out = render::err();
            writeln!(
                out,
                "note: {err}; retrying once ({}).",
                format_duration_bound(retry)
            )?;
        }
        if let Err(err @ rimz::mux::MuxErr::Timeout { .. }) = backend.list_sessions_within(retry) {
            return Err(mux_not_responding_message(mux, retry, &err, rerun).into());
        }
    }
    Ok(())
}

fn mux_not_responding_message(
    mux: MuxName,
    timeout: std::time::Duration,
    err: &rimz::mux::MuxErr,
    rerun: Option<String>,
) -> Blocker {
    let (summary, reset) = match mux {
        MuxName::Zellij => (
            "End every Zellij session",
            "zellij kill-all-sessions".into(),
        ),
        MuxName::Tmux => (
            "End every RimZ tmux room on that server",
            crate::cli::usage::shell_command([
                "tmux",
                "-S",
                &rimz::mux::tmux::managed_server_socket_path().to_string_lossy(),
                "kill-server",
            ]),
        ),
    };
    let blocker = Blocker::new(format!(
        "{mux} is not responding after {}: {err}",
        format_duration_bound(timeout),
    ))
    .with_fix(summary, Some(reset), Surface::Plain);
    other_mux_fix(blocker, mux.other(), rerun)
}

fn zellij_version_preflight(rerun: Option<String>) -> Result<()> {
    let caps = rimz::mux::zellij::capabilities().context("checking Zellij version")?;
    if caps.meets_min_version {
        return Ok(());
    }
    let (maj, min, patch) = rimz::mux::zellij::MIN_ZELLIJ_VERSION;
    let raw = caps.binary_version.trim();
    let found = raw.strip_prefix("zellij ").unwrap_or(raw);
    let blocker = Blocker::new(format!("Zellij {found} is below RimZ's floor")).with_fix(
        format!("Upgrade Zellij to >= {maj}.{min}.{patch}"),
        None,
        Surface::Plain,
    );
    Err(other_mux_fix(blocker, MuxName::Tmux, rerun).into())
}

fn tmux_version_preflight(
    caps: &rimz::mux::tmux::TmuxCapabilities,
    rerun: Option<String>,
) -> Result<()> {
    if caps.meets_min_version {
        return Ok(());
    }
    let (maj, min, patch) = rimz::mux::tmux::MIN_TMUX_VERSION;
    let raw = caps.binary_version.trim();
    let problem = if caps.parsed_version.is_none() {
        format!("`tmux -V` output {raw:?} was not recognised")
    } else {
        let found = raw.strip_prefix("tmux ").unwrap_or(raw);
        format!("tmux {found} is below RimZ's floor")
    };
    let blocker = Blocker::new(problem).with_fix(
        format!("Install a tmux release build >= {maj}.{min}.{patch}"),
        None,
        Surface::Plain,
    );
    Err(other_mux_fix(blocker, MuxName::Zellij, rerun).into())
}

fn rimz_socket_environment_preflight(project_root: &Path) -> Result<()> {
    match RuntimePaths::for_project_root(project_root) {
        Ok(_) => Ok(()),
        Err(rimz::disk::paths::PathErr::SocketBudgetExceeded(error)) => {
            Err(Blocker::from(error).into())
        }
        Err(other) => Err(anyhow::Error::new(other).context("checking RimZ runtime socket budget")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryQuestion {
    /// Resume what the plan can resume; default yes.
    Recover,
    /// End the candidates the plan cannot resume; default no.
    DropRest,
}

/// Who decides what happens to root recovery candidates at birth. Only an
/// attended decision declines or drops them; automatic child ends and seat
/// refills are separate.
fn choose_disposition(
    mode: ResumePromptMode,
    recovery_off: bool,
    resumable: usize,
    unresumable: usize,
    mut ask: impl FnMut(RecoveryQuestion) -> Result<bool>,
) -> Result<RebirthDisposition> {
    match (mode, recovery_off) {
        (ResumePromptMode::Silent, true) => return Ok(RebirthDisposition::Defer),
        (ResumePromptMode::Silent, false) => return Ok(RebirthDisposition::RecoverKeep),
        (ResumePromptMode::Interactive, true) => return Ok(RebirthDisposition::Decline),
        (ResumePromptMode::Interactive, false) => {}
    }
    if resumable > 0 && !ask(RecoveryQuestion::Recover)? {
        return Ok(RebirthDisposition::Decline);
    }
    if unresumable > 0 && ask(RecoveryQuestion::DropRest)? {
        return Ok(RebirthDisposition::RecoverDrop);
    }
    Ok(RebirthDisposition::RecoverKeep)
}

fn prompt_disposition(
    plan: &rimz::harness::rebirth::RebirthPreview,
    mode: ResumePromptMode,
) -> Result<RebirthDisposition> {
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    let resumable = plan.pane_count();
    let unresumable = plan.unresumable();
    choose_disposition(
        mode,
        plan.recovery_off(),
        resumable,
        unresumable.len(),
        |question| match question {
            RecoveryQuestion::Recover => confirm_with_default(
                &format!(
                    "Recover {resumable} agent{} ({})?",
                    plural(resumable),
                    plan.labels().join(", "),
                ),
                true,
            ),
            RecoveryQuestion::DropRest => {
                let mut err = std::io::stderr().lock();
                writeln!(err, "rimz: cannot be resumed:")?;
                for agent in unresumable {
                    let reason = agent
                        .reason
                        .as_ref()
                        .map_or_else(|| "cannot be resumed".into(), |reason| reason.label());
                    writeln!(err, "  {} ({reason})", agent.label)?;
                }
                drop(err);
                confirm_with_default(
                    &format!(
                        "Drop {} agent{} (No keeps them parked)?",
                        unresumable.len(),
                        plural(unresumable.len()),
                    ),
                    false,
                )
            }
        },
    )
}

fn finish_attach(ready: ReadyRoom, mode: AttachMode) -> Result<()> {
    match ready {
        ReadyRoom::Managed(context) => {
            let spec = context.prepare_attach();
            tracing::info!(
                workspace = %context.workspace_id(),
                session = %context.session_name(),
                mux = %context.mux_name(),
                "workspace ready",
            );
            run_attach_action(
                &spec,
                mode,
                context.mux_name(),
                context.session_name(),
                Some(&context),
            )
        }
        ReadyRoom::External {
            session_name,
            mux_config,
            mux,
        } => {
            let backend = rimz::mux::backend_for(mux);
            let spec = backend.attach_command(&session_name, &mux_config);
            tracing::info!(session = %session_name, mux = %mux, "workspace ready");
            run_attach_action(&spec, mode, mux, &session_name, None)
        }
    }
}
