//! Managed room context and lifecycle seam.

mod birth;
mod judgment;
mod recovery;
pub mod session;
mod standing;
pub mod teardown;
mod views;

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};

use crate::config::{MachineConfig, MultiplexerConfig};
use crate::harness::launch::AgentShellPersistence;
use crate::harness::rebirth::RebirthPlan;
use crate::ids::{MuxName, WorkspaceId};
use crate::mux::{
    CommandSpec, MuxBackend, MuxErr, PresencePluginOptions, SessionHealth, SessionOptions,
    SidebarPaneOptions, SidebarWidth,
};
use crate::remote_control::ReadinessSnapshot;
use crate::workspace::{ResolvedWorkspace, record};
use crate::{RuntimePaths, StatePaths, Store, workspace::record::WorkspaceRecord};

pub use birth::{
    AttendedRecovery, BirthAdmission, BirthOutcome, NormalRebirth, ResetRecoveryError, RoomBirth,
    RoomResetReport, admit_birth,
};
pub use recovery::ParkedRecoveryOutcome;
pub use standing::{
    AccountAgents, AccountSelection, AccountStanding, AgentStateCounts, AwakeAgent,
    AwakeAgentState, Deciding, LoginLiveAgents, Scope, Scopes, known_agents_by_login,
    live_agents_by_login, live_agents_on_machine_default, other_live_agents_on,
};
pub use views::FixedView;

#[derive(Debug, thiserror::Error)]
pub enum LiveRoomErr {
    #[error(
        "no live RimZ room `{session_name}`; run `rimz start` first or enter one with `rimz attach`"
    )]
    Unavailable { session_name: String },
    #[error("reading RimZ workspace records: {source}")]
    WorkspaceRecords {
        #[source]
        source: std::io::Error,
    },
    #[error("reading the agents of live room `{session_name}` at {}", project_root.display())]
    RoomAgents {
        session_name: String,
        project_root: PathBuf,
    },
    #[error("reading the agents of room `{session_name}` at {}: {source}", project_root.display())]
    KnownRoomAgents {
        session_name: String,
        project_root: PathBuf,
        #[source]
        source: Box<crate::store::StoreErr>,
    },
    #[error(transparent)]
    Mux(#[from] MuxErr),
}

pub type LiveRoomResult<T> = std::result::Result<T, LiveRoomErr>;

/// Select the configured multiplexer and require this workspace's room to be live.
pub fn require_live_mux(
    explicit: Option<MuxName>,
    workspace: &ResolvedWorkspace,
) -> LiveRoomResult<MuxName> {
    let mux = crate::mux::auto_detect_backend(explicit).map_err(|_| LiveRoomErr::Unavailable {
        session_name: workspace.session_name.clone(),
    })?;
    let backend = crate::mux::backend_for(mux);
    require_live_session(backend.as_ref(), &workspace.session_name)?;
    Ok(mux)
}

/// Require one managed room session on an already-selected backend.
fn require_live_session(backend: &dyn MuxBackend, session_name: &str) -> LiveRoomResult<()> {
    let sessions = backend.list_sessions()?;
    if sessions.iter().any(|session| session == session_name) {
        Ok(())
    } else {
        Err(LiveRoomErr::Unavailable {
            session_name: session_name.to_owned(),
        })
    }
}

/// Resolve room pins and preflight only the accounts explicitly requested at entry.
pub fn resolve_birth_logins(
    project_root: &Path,
    machine_config: &MachineConfig,
    requested: &crate::ids::RoomLogins,
) -> Result<crate::agents::RoomAccounts> {
    let state = StatePaths::for_project_root(project_root).context("preparing store paths")?;
    let mut pins =
        crate::agents::room_accounts(&state.workspace_record, Some(project_root), machine_config)?
            .pinned_names();
    for (kind, name) in requested {
        if let Some(current) = pins.get(kind)
            && current != name
        {
            return Err(crate::store::StoreErr::RoomLoginsFrozen {
                kind: kind.clone(),
                current: current.clone(),
                requested: name.clone(),
            }
            .into());
        }
        pins.insert(kind.clone(), name.clone());
    }
    let accounts = crate::agents::resolve_room_accounts(&pins, project_root, machine_config);
    let ambient = crate::agents::ambient_env();
    for kind in requested.keys() {
        accounts
            .login(kind, &machine_config.accounts)?
            .preflight(&ambient)?;
    }
    Ok(accounts)
}

/// Build the room identity pin carried by a pane opened in a managed session:
/// `channel` is the routing name of the pane's lane, stated empty for trunk's
/// own lane and for a pane with none.
pub fn pane_identity_env(
    workspace: &ResolvedWorkspace,
    cwd: &Path,
    channel: Option<&str>,
) -> BTreeMap<String, String> {
    crate::workspace::pane_pin_env(
        &workspace.workspace_id,
        &workspace.project_root,
        cwd,
        channel,
    )
}

/// Terminal sizing policy for room operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomSizing {
    /// Resolve one terminal-size seed for a room/session birth.
    Birth,
    /// Leave view sizing unknown for a tab opened inside a live room.
    OrdinaryTab,
}

/// Identity source for a managed room birth.
#[derive(Clone, Copy)]
pub enum RoomBirthSource<'a> {
    Resolved(&'a ResolvedWorkspace),
    Recorded(&'a WorkspaceRecord),
}

enum BirthOwner {
    Preserve,
    Claim,
}

/// Owned managed-room identity and runtime configuration.
pub struct RoomContext {
    workspace: ResolvedWorkspace,
    backend: Box<dyn MuxBackend>,
    machine_config: Arc<MachineConfig>,
    mux_config: MultiplexerConfig,
    extra_env: std::collections::BTreeMap<String, String>,
    width: SidebarWidth,
    detected_size: Option<(u16, u16)>,
    rimz_bin: PathBuf,
    runtime: RuntimePaths,
    birth_owner: BirthOwner,
    birth_logins: Option<crate::ids::RoomLogins>,
    birth_agent_shell: OnceLock<Option<crate::harness::launch::AgentShellResolution>>,
    agent_shell_persistence: AgentShellPersistence,
    saves_terminal_path: bool,
    birth_admission: Option<birth::BirthAdmission>,
}

impl RoomContext {
    /// Prepare birth intent with admission carried until birth records the owner and login pins.
    pub fn prepare_birth(
        source: RoomBirthSource<'_>,
        machine_config: Arc<MachineConfig>,
        mux: MuxName,
        logins: Option<&crate::ids::RoomLogins>,
        admission: BirthAdmission,
    ) -> Result<Self> {
        let mut context = match source {
            RoomBirthSource::Resolved(workspace) => {
                let mut context =
                    Self::from_resolved(workspace, machine_config, mux, RoomSizing::Birth)?;
                context.birth_owner = BirthOwner::Claim;
                context
            }
            RoomBirthSource::Recorded(record) => {
                Self::from_record(record, machine_config, mux, RoomSizing::Birth)?
            }
        };
        context.birth_logins = logins.cloned();
        context.birth_admission = Some(admission);
        Ok(context)
    }

    /// Open an ordinary tab context, requiring its room to be live.
    pub fn live_tab(
        workspace: &ResolvedWorkspace,
        machine_config: Arc<MachineConfig>,
        explicit: Option<MuxName>,
    ) -> Result<Self> {
        let mux = crate::mux::auto_detect_backend(explicit)?;
        let context = Self::from_resolved(workspace, machine_config, mux, RoomSizing::OrdinaryTab)?;
        require_live_session(context.backend(), &workspace.session_name)?;
        Ok(context)
    }

    /// Build context from freshly resolved workspace identity.
    pub fn from_resolved(
        workspace: &ResolvedWorkspace,
        machine_config: Arc<MachineConfig>,
        mux: MuxName,
        sizing: RoomSizing,
    ) -> Result<Self> {
        let mut workspace = workspace.clone();
        workspace.mux_hint = Some(mux);
        let rimz_bin = recorded_room_bin(&workspace.workspace_id);
        Self::new(workspace, machine_config, mux, sizing, rimz_bin)
    }

    /// Build context from durable workspace identity.
    pub fn from_record(
        record: &WorkspaceRecord,
        machine_config: Arc<MachineConfig>,
        mux: MuxName,
        sizing: RoomSizing,
    ) -> Result<Self> {
        let workspace = Self::workspace_from_record(record, mux);
        Self::new(
            workspace,
            machine_config,
            mux,
            sizing,
            crate::workspace::resolve_recorded_rimz_bin(
                &record.workspace_id,
                record.rimz_bin.as_deref(),
            ),
        )
    }

    fn workspace_from_record(record: &WorkspaceRecord, mux: MuxName) -> ResolvedWorkspace {
        ResolvedWorkspace {
            workspace_id: record.workspace_id.clone(),
            project_root: record.project_root.clone(),
            cwd_project_root: None,
            root_class: record.root_class,
            worktree_root: record
                .worktree_root
                .clone()
                .unwrap_or_else(|| record.project_root.clone()),
            worktree_branch: None,
            session_name: record.session_name.clone(),
            mux_hint: Some(mux),
        }
    }

    fn new(
        workspace: ResolvedWorkspace,
        machine_config: Arc<MachineConfig>,
        mux: MuxName,
        sizing: RoomSizing,
        rimz_bin: PathBuf,
    ) -> Result<Self> {
        let state = StatePaths::for_project_root(&workspace.project_root)
            .context("preparing adapter store paths")?;
        let runtime = RuntimePaths::for_state(&state).context("preparing adapter runtime paths")?;
        runtime
            .ensure_runtime_dirs()
            .context("preparing adapter runtime directories")?;
        let mux_config = MultiplexerConfig::from(machine_config.as_ref());
        let width = SidebarWidth::from_config(&machine_config.theme);
        let detected_size = match sizing {
            RoomSizing::Birth => {
                crate::mux::detect_terminal_size().or_else(crate::mux::client_size_from_env)
            }
            RoomSizing::OrdinaryTab => None,
        };
        let mut extra_env = crate::agents::registry::room_env(&runtime);
        for key in [
            crate::harness::loop_task::LOOP_TASK_ENV,
            crate::harness::loop_task::LOOP_FIRE_ENV,
            "RIMZ_WORKFLOW_RUN",
        ] {
            extra_env.insert(key.to_owned(), String::new());
        }
        extra_env.extend(browser_env(&state, &rimz_bin));
        Ok(Self {
            workspace,
            backend: crate::mux::backend_for(mux),
            machine_config,
            mux_config,
            extra_env,
            width,
            detected_size,
            rimz_bin,
            runtime,
            birth_owner: BirthOwner::Preserve,
            birth_logins: None,
            birth_agent_shell: OnceLock::new(),
            agent_shell_persistence: AgentShellPersistence::Room,
            saves_terminal_path: false,
            birth_admission: None,
        })
    }

    /// Claim this room for the running RimZ binary and durably record it.
    fn claim_owner(&mut self, pre_existed: bool) -> Result<()> {
        let staged = crate::reload::stage_current_build().context("staging room binary")?;
        let paths = StatePaths::for_project_root(&self.workspace.project_root)
            .context("preparing store paths")?;
        let room_bin = paths.room_bin.clone();
        let store = Store::open(paths, self.runtime.clone()).context("opening store")?;
        let stamp_host_ns = if pre_existed {
            crate::mux::live_session_shares_pid_namespace(
                self.backend.as_ref(),
                &self.workspace.session_name,
                &self.workspace.workspace_id,
            )
        } else {
            !crate::config::Isolation::process_in_mount_view()
        };
        store
            .record_room_bin_with_host_ns(
                &self.workspace,
                staged.path.clone(),
                staged.build.clone(),
                stamp_host_ns,
            )
            .context("recording room binary")?;
        self.rimz_bin = room_bin;
        Ok(())
    }

    fn birth_agent_shell(&self) -> Option<&crate::harness::launch::AgentShellResolution> {
        self.birth_agent_shell
            .get_or_init(|| {
                self.machine_config
                    .agents
                    .shell
                    .as_deref()
                    .map(|shell| crate::harness::launch::resolve_agent_shell(shell, None))
            })
            .as_ref()
    }

    /// Select whether this birth saves its lookup, without changing judgment or recovery.
    pub fn with_agent_shell_persistence(mut self, persistence: AgentShellPersistence) -> Self {
        self.agent_shell_persistence = persistence;
        self
    }

    /// Select whether this birth saves this process's `PATH` as the room's terminal PATH: only a
    /// user's terminal entry does, since a detached or supervised birth may run on a thinner one.
    pub fn saving_terminal_path(mut self, saves: bool) -> Self {
        self.saves_terminal_path = saves;
        self
    }

    fn record_terminal_path(&self) -> Result<()> {
        let paths = StatePaths::for_project_root(&self.workspace.project_root)
            .context("preparing store paths")?;
        let store = Store::open(paths, self.runtime.clone()).context("opening store")?;
        let terminal_path = crate::utils::env::var("PATH")
            .ok()
            .filter(|path| !path.is_empty());
        store
            .set_terminal_path(&self.workspace, terminal_path)
            .context("recording the terminal PATH")?;
        Ok(())
    }

    fn record_birth_settings(
        &self,
        off: std::collections::BTreeSet<crate::ids::AgentKind>,
    ) -> Result<()> {
        let paths = StatePaths::for_project_root(&self.workspace.project_root)
            .context("preparing store paths")?;
        let store = Store::open(paths, self.runtime.clone()).context("opening store")?;
        let agent_shell = self
            .birth_agent_shell()
            .filter(|_| self.agent_shell_persistence == AgentShellPersistence::Room)
            .filter(|shell| shell.is_bare_name())
            .and_then(|shell| {
                shell
                    .path
                    .as_ref()
                    .ok()
                    .filter(|path| path.to_str().is_some())
                    .map(|path| record::AgentShell {
                        name: shell.name.clone(),
                        path: path.clone(),
                    })
            });
        store
            .set_room_birth_settings(&self.workspace, off, agent_shell)
            .context("recording room birth settings")?;
        Ok(())
    }

    /// Pin explicitly requested accounts before any agent is seeded.
    pub fn pin_room_logins(&self, logins: &crate::ids::RoomLogins) -> Result<()> {
        let paths = StatePaths::for_project_root(&self.workspace.project_root)
            .context("preparing store paths")?;
        let store = Store::open(paths, self.runtime.clone()).context("opening store")?;
        store
            .pin_room_logins(&self.workspace, logins)
            .context("recording room accounts")?;
        Ok(())
    }

    pub fn workspace_id(&self) -> &WorkspaceId {
        &self.workspace.workspace_id
    }

    pub fn session_name(&self) -> &str {
        &self.workspace.session_name
    }

    pub fn mux_name(&self) -> MuxName {
        self.backend.name()
    }

    pub fn backend(&self) -> &dyn MuxBackend {
        self.backend.as_ref()
    }

    /// Probe a selected backend before first-run config can construct final context.
    /// Refuses an unresponsive live session immediately; other live verdicts
    /// are returned for reuse by the birth gate, while absent and exited
    /// sessions return `None`. The nested workspace-record result preserves
    /// managed, foreign, and unknown ownership for safe recovery guidance.
    pub fn preflight_live_session(
        mux: MuxName,
        session_name: &str,
        workspace_record_id: std::result::Result<Option<&WorkspaceId>, ()>,
    ) -> Result<Option<SessionHealth>> {
        let backend = crate::mux::backend_for(mux);
        if !backend
            .list_sessions()?
            .iter()
            .any(|candidate| candidate == session_name)
        {
            return Ok(None);
        }
        let health = backend.probe_session_health(session_name)?;
        let ownership = match workspace_record_id {
            Ok(Some(_)) => SessionOwnership::Managed,
            Ok(None) => SessionOwnership::External,
            Err(()) => SessionOwnership::Unknown,
        };
        classify_preflight_health(session_name, ownership, health)
    }

    /// Inspect previous incarnation state without mutating it.
    pub fn inspect_rebirth(
        &self,
        disabled: bool,
    ) -> std::result::Result<RebirthPlan, crate::harness::rebirth::RebirthErr> {
        if !crate::config::Isolation::process_in_mount_view()
            && self
                .birth_admission
                .as_ref()
                .is_none_or(|admission| !admission.pre_existed())
        {
            crate::proc::mark_current_ns_is_host();
        }
        let logins = self
            .birth_logins
            .as_ref()
            .map(|requested| {
                resolve_birth_logins(
                    &self.workspace.project_root,
                    &self.machine_config,
                    requested,
                )
            })
            .transpose()
            .map_err(crate::harness::rebirth::RebirthErr::Inspect)?;
        RebirthPlan::inspect(
            self.backend.as_ref(),
            &self.workspace.session_name,
            &self.workspace.project_root,
            &self.machine_config,
            logins.as_ref(),
            self.birth_agent_shell(),
            disabled,
        )
    }

    /// Open one resume tab in this room's live session.
    pub fn open_resume_tab(
        &self,
        tab: crate::mux::ResumeTab,
        focus: bool,
    ) -> crate::mux::Result<()> {
        let sidebar = self.sidebar_options(&tab.cwd);
        self.backend.open_tab(&crate::mux::TabOptions {
            env: tab.env,
            title: tab.label,
            panes: tab.layout,
            focus,
            after: None,
            sidebar,
        })
    }

    /// Build options for an ordinary tab inside this room.
    pub fn sidebar_options(&self, cwd: &Path) -> SidebarPaneOptions {
        self.sidebar_options_with_resume(cwd, Vec::new(), None)
    }

    fn sidebar_options_with_resume(
        &self,
        cwd: &Path,
        resume_tabs: Vec<crate::mux::ResumeTab>,
        refresh_ms: Option<u16>,
    ) -> SidebarPaneOptions {
        let target = match self
            .detected_size
            .and_then(|(cols, _)| NonZeroU16::new(cols))
        {
            Some(view_cols) => {
                crate::mux::width_target::adopt(&self.runtime, self.width, view_cols)
            }
            None => crate::mux::width_target::resolve(&self.runtime, self.width, None),
        };
        SidebarPaneOptions {
            runtime: self.runtime.clone(),
            session_name: self.workspace.session_name.clone(),
            workspace_id: self.workspace.workspace_id.clone(),
            project_root: self.workspace.project_root.clone(),
            extra_env: self.extra_env.clone(),
            cwd: cwd.to_path_buf(),
            target,
            max_percent: self.width.max_percent,
            detected_view_size: self.detected_size,
            rimz_bin: self.rimz_bin.clone(),
            pristine_birth: false,
            config: self.mux_config.clone(),
            resume_tabs,
            refresh_ms,
        }
    }

    fn session_options(&self, cwd: &Path) -> SessionOptions {
        SessionOptions {
            session_name: self.workspace.session_name.clone(),
            workspace_id: self.workspace.workspace_id.clone(),
            project_root: self.workspace.project_root.clone(),
            extra_env: self.extra_env.clone(),
            birth_env_keys: &[crate::remote::browser::USER_BROWSER_ENV],
            cwd: cwd.to_path_buf(),
            config: self.mux_config.clone(),
            detected_size: self.detected_size,
            truecolor: crate::tui::truecolor(),
        }
    }

    /// Build and return attach command after clearing stale resurrection state.
    pub fn prepare_attach(&self) -> CommandSpec {
        let cache_removed = self
            .backend
            .purge_resurrection_cache(&self.workspace.session_name);
        if !cache_removed.is_empty() {
            tracing::debug!(
                session = %self.workspace.session_name,
                paths = ?cache_removed,
                "purged stale resurrection cache before attach",
            );
        }
        self.backend
            .attach_command(&self.workspace.session_name, &self.mux_config)
    }

    /// Record the client settings immediately before launching a managed attach.
    pub fn record_attach(&self) {
        if self.backend.name() == MuxName::Zellij
            && let Err(err) =
                crate::mux::room_settings::record_attach(&self.runtime, &self.mux_config.zellij)
        {
            tracing::warn!(error = %err, "recording room attach settings failed");
        }
    }

    fn presence_options(&self) -> Option<PresencePluginOptions> {
        let wasm = crate::mux::zellij::presence_plugin_path()?;
        Some(PresencePluginOptions::from_config(
            &self.workspace.session_name,
            &self.workspace.workspace_id,
            wasm,
            StatePaths::for_project_root(&self.workspace.project_root)
                .ok()?
                .room_bin,
            &self.machine_config,
            &self.workspace.project_root,
        ))
    }

    fn load_presence(&self) {
        let Some(opts) = self.presence_options() else {
            tracing::debug!(
                session = %self.workspace.session_name,
                "presence plugin unavailable; the producer keeps its pane poll",
            );
            return;
        };
        if let Err(err) = self.backend.ensure_presence_plugin(&opts) {
            tracing::debug!(
                session = %self.workspace.session_name,
                error = %err,
                "presence plugin load failed; the producer keeps its pane poll",
            );
        }
    }

    fn register_room_keys(&self) {
        match crate::mux::register_room_keys(
            self.backend.as_ref(),
            &self.runtime,
            &self.machine_config,
            &crate::proc::rimz_exe(),
        ) {
            Ok(bind) if !bind.is_complete() => {
                tracing::debug!(failed = ?bind.failed, "room keymap bound incompletely");
            }
            Ok(_) => {}
            Err(err) => tracing::debug!(error = %err, "registering room keymap failed"),
        }
    }

    /// Assemble the room's managed background views (`dashboard`, plus `rimzd`
    /// when at least one room daemon is scheduled) for a normal start flow.
    fn background_views(
        &self,
        readiness: &ReadinessSnapshot,
        refresh_ms: Option<u16>,
    ) -> (Vec<crate::mux::DaemonView>, SidebarPaneOptions) {
        let rimz_bin = self.rimz_bin.clone();
        let mut views = vec![crate::daemon_view::dashboard_view_spec(
            &rimz_bin,
            &self.workspace.workspace_id,
            &self.workspace.worktree_root,
        )];
        if let Some(daemons) =
            crate::daemon_view::daemons_view_spec(crate::daemon_view::DaemonsViewSpecParams {
                claude_host_argv: readiness.claude_host_argv(),
                rimz_bin: &rimz_bin,
                workspace_id: &self.workspace.workspace_id,
                session_name: &self.workspace.session_name,
                project_root: &self.workspace.project_root,
                worktree_root: &self.workspace.worktree_root,
                codex_present: crate::agents::runtime_control::installed_broker_bin().is_some(),
            })
        {
            views.push(daemons);
        }
        let sidebar =
            self.sidebar_options_with_resume(&self.workspace.worktree_root, Vec::new(), refresh_ms);
        (views, sidebar)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionOwnership {
    Managed,
    External,
    Unknown,
}

fn classify_preflight_health(
    session_name: &str,
    ownership: SessionOwnership,
    health: SessionHealth,
) -> Result<Option<SessionHealth>> {
    match health {
        SessionHealth::Healthy => Ok(Some(health)),
        SessionHealth::Unresponsive => Err(unresponsive_error(session_name, ownership)),
        SessionHealth::Reborn | SessionHealth::Stuck => Ok(None),
    }
}

fn unresponsive_error(session_name: &str, ownership: SessionOwnership) -> anyhow::Error {
    let recovery = match ownership {
        SessionOwnership::Managed => "Run `rimz doctor` to inspect it or `rimz reset` to rebuild it (destructive; prompts first).".to_owned(),
        SessionOwnership::External => {
            let session_name = shell_quote(session_name);
            format!(
                "This session is not RimZ-managed. Run `zellij delete-session --force {session_name}` to destroy it without a confirmation prompt, or `zellij attach {session_name}` to bypass RimZ if you insist."
            )
        }
        SessionOwnership::Unknown => {
            let session_name = shell_quote(session_name);
            format!(
                "RimZ could not determine whether this session is managed. Run `rimz doctor` to inspect it, or `zellij attach {session_name}` to bypass RimZ if you choose to attach directly."
            )
        }
    };
    anyhow::anyhow!(
        "The '{session_name}' Zellij room is live but not responding to Zellij control commands.\n\
         Attaching could open a black screen, so RimZ left the room untouched.\n\
         {recovery}",
    )
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Write the room's `BROWSER` helper and return the env that points every pane at
/// it, the user's own value saved beside it. Empty when the helper cannot be
/// written or named as one plain path: the room then leaves `BROWSER` alone.
fn browser_env(state: &StatePaths, rimz_bin: &Path) -> BTreeMap<String, String> {
    use crate::remote::browser;

    let helper = &state.browser_helper;
    let target = if state.room_bin.is_file() {
        state.room_bin.as_path()
    } else {
        rimz_bin
    };
    let (Some(script), Some(value)) = (
        browser::helper_script(target),
        browser::browser_value(helper),
    ) else {
        return Default::default();
    };
    if std::fs::read_to_string(helper).ok().as_deref() != Some(script.as_str())
        && let Err(error) =
            crate::disk::atomic::write_executable_bytes_atomically(helper, script.as_bytes())
    {
        tracing::warn!(%error, helper = %helper.display(), "room browser helper unavailable");
        return Default::default();
    }
    browser::room_env(
        &value,
        crate::utils::env::var(browser::BROWSER_ENV).ok().as_deref(),
        crate::utils::env::var(browser::USER_BROWSER_ENV)
            .ok()
            .as_deref(),
    )
}

fn recorded_room_bin(workspace_id: &WorkspaceId) -> PathBuf {
    let recorded = StatePaths::for_workspace(workspace_id.clone())
        .ok()
        .and_then(|paths| record::read(&paths.workspace_record).ok())
        .and_then(|record| record.rimz_bin);
    crate::workspace::resolve_recorded_rimz_bin(workspace_id, recorded.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::RootClass;

    fn workspace() -> ResolvedWorkspace {
        let project_root = PathBuf::from("/code/rimz");
        ResolvedWorkspace {
            workspace_id: WorkspaceId::from_project_root(&project_root),
            project_root: project_root.clone(),
            cwd_project_root: Some(project_root.clone()),
            root_class: RootClass::Repo,
            worktree_root: project_root.join("../rimz-worktrees/demo"),
            worktree_branch: Some("demo".to_owned()),
            session_name: "rimz-rimz".to_owned(),
            mux_hint: None,
        }
    }

    #[test]
    fn pane_identity_env_pins_workspace_and_states_the_lane_name() {
        let workspace = workspace();
        let base = BTreeMap::from([
            ("RIMZ".to_owned(), "1".to_owned()),
            (
                "RIMZ_WORKSPACE_ID".into(),
                workspace.workspace_id.to_string(),
            ),
            ("RIMZ_PROJECT_ROOT".to_owned(), "/code/rimz".to_owned()),
            ("RIMZ_WORKTREE_PATH".into(), "/other/checkout".to_owned()),
        ]);
        for (channel, stated) in [(Some("design"), "design"), (Some(""), ""), (None, "")] {
            let mut expected = base.clone();
            expected.insert("RIMZ_CHANNEL".to_owned(), stated.to_owned());
            let actual = pane_identity_env(&workspace, Path::new("/other/checkout"), channel);
            assert_eq!(actual, expected, "{channel:?}");
        }
    }

    #[test]
    fn record_to_workspace_preserves_identity_and_normalizes_missing_fields() {
        let project_root = PathBuf::from("/code/rimz");
        let record = WorkspaceRecord {
            layout: 2,
            workspace_id: WorkspaceId::from_project_root(&project_root),
            project_root: project_root.clone(),
            worktree_root: None,
            session_name: "rimz-rimz".to_owned(),
            root_class: RootClass::Marker,
            rimz_bin: None,
            rimz_build: None,
            host_pid_ns: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: jiff::Timestamp::now(),
        };
        let workspace = RoomContext::workspace_from_record(&record, MuxName::Tmux);
        assert_eq!(workspace.workspace_id, record.workspace_id);
        assert_eq!(workspace.project_root, project_root);
        assert_eq!(workspace.worktree_root, project_root);
        assert_eq!(workspace.root_class, RootClass::Marker);
        assert_eq!(workspace.session_name, record.session_name);
        assert_eq!(workspace.worktree_branch, None);
        assert_eq!(workspace.mux_hint, Some(MuxName::Tmux));
    }

    #[test]
    fn live_room_errors_keep_command_guidance() {
        let unavailable = LiveRoomErr::Unavailable {
            session_name: "rimz-demo".to_owned(),
        };
        let mux = LiveRoomErr::from(MuxErr::NoMuxFound);
        let expected =
            "no live RimZ room `rimz-demo`; run `rimz start` first or enter one with `rimz attach`";

        assert_eq!(unavailable.to_string(), expected);
        assert!(std::error::Error::source(&unavailable).is_none());
        assert_eq!(mux.to_string(), MuxErr::NoMuxFound.to_string());
    }

    #[test]
    fn live_room_socket_denial_preserves_cause_and_remedy() {
        let error = LiveRoomErr::from(MuxErr::SocketConnectDenied {
            mux: MuxName::Tmux,
            socket: PathBuf::from("/test/socket"),
            reason: "Operation not permitted".to_owned(),
        })
        .to_string();
        for part in [
            "tmux",
            "/test/socket",
            "denied",
            "Operation not permitted",
            "sandbox",
            "permission profile",
            "room may be live",
            "outside the sandbox",
            "ask to escalate",
        ] {
            assert!(error.contains(part), "missing {part:?}: {error}");
        }
        assert!(!error.contains("no live RimZ room"), "{error}");
    }

    #[test]
    fn preflight_reuses_only_a_healthy_live_verdict() {
        assert_eq!(
            classify_preflight_health(
                "rimz-demo",
                SessionOwnership::Managed,
                SessionHealth::Healthy,
            )
            .expect("healthy verdict"),
            Some(SessionHealth::Healthy)
        );
        for health in [SessionHealth::Reborn, SessionHealth::Stuck] {
            assert_eq!(
                classify_preflight_health("rimz-demo", SessionOwnership::Managed, health)
                    .expect("non-live verdict"),
                None
            );
        }
        assert!(
            classify_preflight_health(
                "rimz-demo",
                SessionOwnership::Managed,
                SessionHealth::Unresponsive,
            )
            .is_err()
        );
    }

    #[test]
    fn unresponsive_recovery_matches_session_ownership() {
        let managed = unresponsive_error("rimz-demo", SessionOwnership::Managed).to_string();
        assert!(managed.contains("`rimz reset`"));
        assert!(managed.contains("prompts first"));

        let external =
            unresponsive_error("someone else's session", SessionOwnership::External).to_string();
        assert!(external.contains("not RimZ-managed"));
        assert!(external.contains("`zellij delete-session --force 'someone else'\\''s session'`"));
        assert!(external.contains("`zellij attach 'someone else'\\''s session'`"));
        assert!(external.contains("without a confirmation prompt"));
        assert!(!external.contains("rimz reset"));
        assert!(!external.contains("prompts first"));

        let unknown = unresponsive_error("rimz-demo", SessionOwnership::Unknown).to_string();
        assert!(unknown.contains("could not determine whether this session is managed"));
        assert!(unknown.contains("`rimz doctor`"));
        assert!(unknown.contains("`zellij attach 'rimz-demo'`"));
        assert!(!unknown.contains("delete-session"));
        assert!(!unknown.contains("rimz reset"));
    }

    #[test]
    fn room_birth_blanks_workflow_run_and_loop_identity_for_both_mux_backends() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = ResolvedWorkspace {
            workspace_id: WorkspaceId::from_project_root(dir.path()),
            project_root: dir.path().to_path_buf(),
            cwd_project_root: None,
            root_class: RootClass::Directory,
            worktree_root: dir.path().to_path_buf(),
            worktree_branch: None,
            session_name: "rimz-birth-blank".to_owned(),
            mux_hint: None,
        };
        for mux in [MuxName::Zellij, MuxName::Tmux] {
            let ctx = RoomContext::new(
                workspace.clone(),
                Arc::new(MachineConfig::default()),
                mux,
                RoomSizing::OrdinaryTab,
                PathBuf::from("rimz"),
            )
            .expect("room context");
            let zellij = ctx.sidebar_options(dir.path());
            let tmux = ctx.session_options(dir.path());
            for (label, env) in [("zellij", &zellij.extra_env), ("tmux", &tmux.extra_env)] {
                for key in [
                    crate::harness::loop_task::LOOP_TASK_ENV,
                    crate::harness::loop_task::LOOP_FIRE_ENV,
                    "RIMZ_WORKFLOW_RUN",
                ] {
                    assert_eq!(
                        env.get(key).map(String::as_str),
                        Some(""),
                        "{mux:?} {label} birth must blank {key}"
                    );
                }
            }
        }
    }
}
