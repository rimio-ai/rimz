//! Agent-only fresh-session swap. The replaced session stays open until its turn ends and it has
//! rested its booked time; then the hidden `molt-close` helper its turn-end hook spawns closes it.

use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::{self, AgentState, IdleStop};
use crate::config::MachineConfig;
use crate::config::effective::ProfileScope;
use crate::harness::ancestry::{LaunchFocus, resolve_caller, resolve_launch_caller};
use crate::harness::launch::ExecAction;
use crate::harness::resume::ResumePosture;
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
use crate::sidebar::produce::hosting::Hosting;
use crate::store::idle_stop::{self, IdleStopRequest};
use crate::store::writer::{AgentLaunchRequest, AgentLaunchScope};
use crate::{ResolvedWorkspace, RuntimeScope, Store};

use super::{agent_pane, middleware, refill, seat_resolver, swap, trust};

/// Why a molt did not bind a replacement.
#[derive(Debug, thiserror::Error)]
pub enum MoltErr {
    #[error(
        "molt runs only inside an agent: only the session holding the context can write the note. Type /rimz-molt in the agent's pane, or send it with `rimz message @<agent> '/rimz-molt'`"
    )]
    OutsideAgent,
    #[error("molt requires non-empty NOTE or --stdin")]
    EmptyNote,
    #[error("subagents cannot molt; finish and report to your caller; do not retry this command")]
    Subagent,
    #[error("unknown agent kind `{0}`")]
    UnknownKind(AgentKind),
    #[error("molt needs the caller's own pane; nothing was changed")]
    NoPane,
    #[error("{0}; nothing was changed")]
    WrongHolder(String),
    #[error("{0}; nothing was changed")]
    Find(Box<agent_pane::FindErr>),
    #[error(transparent)]
    Output(#[from] std::io::Error),
    #[error(transparent)]
    Swap(Box<swap::SwapErr>),
    // Preserve upstream launch and preflight errors, including their source chains.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl MoltErr {
    fn other(error: impl Into<anyhow::Error>) -> Self {
        Self::Other(error.into())
    }
}

impl From<swap::SwapErr> for MoltErr {
    fn from(error: swap::SwapErr) -> Self {
        Self::Swap(Box::new(error))
    }
}

type Result<T> = std::result::Result<T, MoltErr>;

/// A failed molt and the notices accumulated before it refused.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct MoltFailure {
    #[source]
    pub error: MoltErr,
    pub notices: Vec<String>,
}

/// Optional engine and preset overrides on `molt`: any non-empty field resolves the replacement
/// fresh from the caller's seat rather than replaying its restart posture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MoltOverrides {
    pub harness: Option<agents::Runtime>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl MoltOverrides {
    fn is_empty(&self) -> bool {
        self.harness.is_none()
            && crate::harness::seat::normalized_preset_value(self.model.as_deref()).is_none()
            && crate::harness::seat::normalized_preset_value(self.effort.as_deref()).is_none()
    }
}

/// The caller and its retained runtime projection, resolved before CLI input is read.
pub struct MoltSource<'a> {
    store: &'a Store,
    agents: Vec<AgentState>,
    source: AgentState,
}

impl<'a> MoltSource<'a> {
    /// Resolve the calling launch and refuse launched children.
    pub fn resolve(store: &'a Store) -> Result<Self> {
        let snapshot = store
            .runtime_projection(RuntimeScope::Runtime)
            .map_err(MoltErr::other)?;
        let caller = resolve_caller(&snapshot.agents).ok_or(MoltErr::OutsideAgent)?;
        let source = resolve_launch_caller(&snapshot.agents, &caller).map_err(MoltErr::other)?;
        if source.is_launched_child() {
            return Err(MoltErr::Subagent);
        }
        Ok(Self {
            store,
            source: source.clone(),
            agents: snapshot.agents,
        })
    }

    fn cwd(&self, workspace: &ResolvedWorkspace) -> PathBuf {
        self.source
            .worktree_path
            .as_deref()
            .map_or_else(|| workspace.worktree_root.clone(), PathBuf::from)
    }

    /// Launch from a resolved caller, retaining notices and also handing them to `present`
    /// when they arise, so a CLI can show them before waiting for the new pane to bind.
    pub fn launch(
        self,
        workspace: &ResolvedWorkspace,
        mux: Option<MuxName>,
        machine: &MachineConfig,
        note: String,
        overrides: MoltOverrides,
        mut present: impl FnMut(&str) -> std::io::Result<()>,
    ) -> std::result::Result<Molted, MoltFailure> {
        let mut notices = Vec::new();
        let result = launch_replacement(
            workspace,
            self,
            mux,
            machine,
            note,
            overrides,
            &mut |notice| {
                let result = present(&notice);
                notices.push(notice);
                result
            },
        );
        match result {
            Ok(mut receipt) => {
                receipt.notices = notices;
                Ok(receipt)
            }
            Err(error) => Err(MoltFailure { error, notices }),
        }
    }
}

/// The bound successor. The replaced session stays open until
/// [`close_when_rested`](Self::close_when_rested) books its close.
#[must_use = "the caller must book the replaced session's close"]
pub struct Molted {
    pub handle: String,
    pub successor_kind: AgentKind,
    /// The successor's launch reservation key, before the provider registers its session id.
    pub successor_id: AgentSessionId,
    pub notices: Vec<String>,
    workspace: ResolvedWorkspace,
    store: Store,
    source: AgentState,
    old_pane: PaneId,
}

impl Molted {
    /// The replaced agent's name, paired with [`handle`](Self::handle) where prose names it.
    pub fn name(&self) -> Option<&str> {
        self.source.name.as_deref()
    }

    /// After delivering the receipt, release the replaced session and book its close: once its
    /// turn has ended and it has rested `rest`, [`close_rested`] closes its pane. Returns the
    /// cleanup notices even if their optional presentation fails; the replacement has bound,
    /// so none of them fails the molt.
    pub fn close_when_rested(
        self,
        rest: Duration,
        mut present: impl FnMut(&str) -> std::io::Result<()>,
    ) -> Vec<String> {
        let mut messages = Vec::new();
        let mut report = |warning: String| {
            let _ = present(&warning);
            messages.push(warning);
        };
        swap::release_replaced(
            &self.workspace,
            &self.store,
            &self.source,
            &self.old_pane,
            true,
            &mut report,
        );
        let booking = IdleStopRequest {
            kind: self.source.kind.clone(),
            agent_id: self.source.agent_id.clone(),
            stop: IdleStop {
                after_secs: rest.as_secs(),
                requested_at: Timestamp::now(),
                requested_by: Some(self.handle.clone()),
            },
        };
        if let Err(err) = idle_stop::arm(self.store.paths(), booking) {
            report(format!(
                "warning: the replaced session's close was not booked, so its pane {} stays open: {err}",
                self.old_pane
            ));
        }
        messages
    }
}

/// Swap the calling agent into a fresh session. Does not present notices or close the old pane.
pub fn molt(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    machine: &MachineConfig,
    note: String,
    overrides: MoltOverrides,
) -> std::result::Result<Molted, MoltFailure> {
    MoltSource::resolve(store)
        .map_err(|error| MoltFailure {
            error,
            notices: Vec::new(),
        })?
        .launch(workspace, mux, machine, note, overrides, |_| Ok(()))
}

/// What the hidden `rimz agents molt-close` helper is asked to close: a session a molt replaced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoltCloseRequest {
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
}

/// How long the helper sleeps between reads while the rest runs, so a withdrawn booking or a
/// new turn stops it promptly.
const REST_RECHECK: Duration = Duration::from_secs(5);

/// At a turn end of the session `(kind, agent_id)` a molt replaced, hand its booked close to a
/// detached helper that waits out the rest. A session with no booked close is left alone.
pub fn close_after_turn(store: &Store, kind: &AgentKind, agent_id: &AgentSessionId) {
    if booked_close(store, kind, agent_id).is_none() {
        return;
    }
    let runtime = store.runtime_paths();
    let request = MoltCloseRequest {
        workspace_id: runtime.workspace_id.clone(),
        kind: kind.clone(),
        agent_id: agent_id.clone(),
    };
    let args = crate::child_process::agent_helper_argv("molt-close", &request);
    if let Err(err) = crate::child_process::spawn_detached_rimz(runtime, args, "agent-molt-close") {
        tracing::warn!(
            %kind,
            %agent_id,
            error = &err as &dyn std::error::Error,
            "molt: failed to spawn the replaced session's close",
        );
    }
}

/// Close the pane of the session a molt replaced once it has rested its booked time, and
/// withdraw the booking. Returns without closing while the session is not at rest (its next
/// turn end asks again), when a prompt typed into it withdrew the booking, or when the agent's
/// current session sits in that pane.
pub fn close_rested(
    workspace: &ResolvedWorkspace,
    store: &Store,
    request: &MoltCloseRequest,
) -> anyhow::Result<()> {
    let (kind, agent_id) = (&request.kind, &request.agent_id);
    let stop = loop {
        let Some(stop) = booked_close(store, kind, agent_id) else {
            return Ok(());
        };
        let rows = store.audit_rows()?;
        let Some(row) = rows
            .find(kind.as_str(), agent_id)
            .filter(|row| row.ended_at.is_none())
        else {
            idle_stop::withdraw(store.paths(), kind, agent_id)?;
            return Ok(());
        };
        let now = Timestamp::now();
        let Some(due) = crate::harness::idle_stop::due_at(row, &stop, now) else {
            return Ok(());
        };
        if now >= due {
            break stop;
        }
        std::thread::sleep(now.duration_until(due).unsigned_abs().min(REST_RECHECK));
    };
    let hosting = crate::sidebar::produce::hosting::read_hosting(workspace, store, None)?;
    let Hosting::Pane {
        pane_id,
        session_name,
    } = hosting.session_hosting(kind, agent_id)
    else {
        idle_stop::withdraw(store.paths(), kind, agent_id)?;
        return Ok(());
    };
    let launch = hosting
        .agent(kind, agent_id)
        .map(|row| row.launch_key().clone())
        .unwrap_or_else(|| agent_id.clone());
    if let Hosting::Pane { pane_id: held, .. } = hosting.agent_hosting(kind, &launch).hosting
        && held == pane_id
    {
        anyhow::bail!("the agent's current session is in pane {pane_id}, so it was not closed");
    }
    // The hosting read is a mux call: a prompt typed in the meantime withdrew the booking.
    if booked_close(store, kind, agent_id).as_ref() != Some(&stop) {
        return Ok(());
    }
    crate::mux::backend_for(pane_id.mux()).close_pane(&session_name, &pane_id)?;
    idle_stop::withdraw(store.paths(), kind, agent_id)?;
    Ok(())
}

fn booked_close(store: &Store, kind: &AgentKind, agent_id: &AgentSessionId) -> Option<IdleStop> {
    idle_stop::read(store.paths())
        .into_iter()
        .find(|request| request.kind == *kind && request.agent_id == *agent_id)
        .map(|request| request.stop)
}

/// Molt's notice channel as a launch interaction: each notice's line goes to the report, and
/// every decision answers as an unattended launch does.
struct Reported<'a, F>(&'a mut F);

impl<F: FnMut(String) -> std::io::Result<()>> super::Interaction for Reported<'_, F> {
    fn cross_repo(&mut self, workspace: &ResolvedWorkspace) -> anyhow::Result<bool> {
        super::Unattended.cross_repo(workspace)
    }
    fn unmanaged_checkout(&mut self, name: &str, cwd: &std::path::Path) -> anyhow::Result<bool> {
        super::Unattended.unmanaged_checkout(name, cwd)
    }
    fn notice(&mut self, notice: super::Notice<'_>) -> anyhow::Result<()> {
        if let Some(line) = notice.line() {
            (self.0)(line)?;
        }
        Ok(())
    }
}

fn launch_replacement(
    workspace: &ResolvedWorkspace,
    caller: MoltSource<'_>,
    mux: Option<MuxName>,
    machine: &MachineConfig,
    note: String,
    overrides: MoltOverrides,
    report: &mut impl FnMut(String) -> std::io::Result<()>,
) -> Result<Molted> {
    if note.trim().is_empty() {
        return Err(MoltErr::EmptyNote);
    }
    let store = caller.store;
    let source = &caller.source;
    let cwd = caller.cwd(workspace);
    let fresh_overrides = !overrides.is_empty();
    let mut agent = source.clone();
    let (
        kind,
        posture,
        isolation,
        provider_login,
        loaded_effective,
        seat_id,
        mut launch_reservations,
    ) = if fresh_overrides {
        machine
            .require_readable_core_for_launch()
            .map_err(MoltErr::other)?;
        let effective = crate::config::effective::load(machine, &workspace.project_root)
            .map_err(MoltErr::other)?;
        effective.block_set_failure().map_err(MoltErr::other)?;
        let evaluated = evaluate_override_molt(
            workspace, &caller, &note, machine, &effective, &overrides, report,
        )?;
        agent.kind = evaluated.kind.clone();
        agent.isolation = evaluated.requested_isolation;
        if evaluated.profile_changed {
            agent.profile = evaluated.profile;
            agent.profile_scope = evaluated.profile_scope;
        }
        (
            evaluated.kind,
            evaluated.posture,
            evaluated.isolation,
            evaluated.login,
            Some(effective),
            evaluated.seat_id,
            evaluated.launch_reservations,
        )
    } else {
        let (posture, warning) = plain_molt_posture(source, &caller.agents, workspace, machine)?;
        if let Some(warning) = warning {
            report(warning)?;
        }
        let kind = source.kind.clone();
        let isolation = crate::config::Isolation::resolve(
            source.isolation,
            posture.launch.isolation_default,
            machine.agents.isolation,
        );
        let provider_login = molt_login(
            source,
            &kind,
            || {
                agents::room_accounts(
                    &store.paths().workspace_record,
                    Some(&workspace.project_root),
                    machine,
                )
            },
            &machine.accounts,
        )?;
        (kind, posture, isolation, provider_login, None, None, None)
    };
    let adapter =
        agents::find_definition(kind.as_str()).ok_or_else(|| MoltErr::UnknownKind(kind.clone()))?;
    crate::sandbox::preflight_launch(
        isolation,
        &kind,
        posture.launch.skills.is_some(),
        adapter.manual_skill(),
    )
    .map_err(MoltErr::other)?;
    posture
        .launch
        .validate_fresh_agent_file_lists(&kind)
        .map_err(MoltErr::other)?;
    crate::harness::launch::preflight_agent_kind(&workspace.project_root, kind.as_str(), &cwd)
        .map_err(MoltErr::other)?;
    let login = provider_login.stamp();
    if let Some(notice) = trust::preflight_hooks(
        provider_login.health(&agents::ambient_env()),
        || Some(trust::Unattended::Agent),
        || {
            let profile = agent.profile.as_deref();
            let fallback_effective = if loaded_effective.is_none() && profile.is_some() {
                crate::config::effective::load(machine, &workspace.project_root).ok()
            } else {
                None
            };
            let profiles = loaded_effective
                .as_ref()
                .or(fallback_effective.as_ref())
                .map(|effective| &effective.profiles);
            let account = trust::non_room_account(
                &store.paths().workspace_record,
                &workspace.project_root,
                machine,
                &provider_login,
            );
            crate::config::definitions::hook_trust_fix(
                &kind,
                profile,
                profiles,
                account,
                source.team.is_some(),
                None,
            )
        },
        &mut Default::default(),
    )? {
        report(notice.to_string())?;
    }
    let repo_root = if source.checkout.is_none() {
        workspace
            .at_launch_dir(&cwd)
            .map_err(MoltErr::other)?
            .cwd_project_root
    } else {
        None
    };
    if let Some(notice) = trust::preflight(
        kind.as_str(),
        &cwd,
        adapter.folder_trust(
            &cwd,
            repo_root.as_deref(),
            &provider_login.env(&agents::ambient_env()),
        ),
        None,
    )? {
        report(notice.to_string())?;
    }
    let action = ExecAction::Launch {
        prompt: Some(note.clone()),
        extra_args: Vec::new(),
    };
    crate::harness::launch::preflight_agent_process(
        &workspace.project_root,
        &swap::relaunch_request(&agent, &posture, action.clone(), login.clone(), None),
        &cwd,
        (!isolation.is_scoped()).then_some(store.runtime_paths()),
        crate::harness::launch::PreflightCheckout::Cwd,
    )
    .map_err(MoltErr::other)?;
    let mut notices = Vec::new();
    // An accepted window, as at restart's re-find: admission, the briefing, and the reservation
    // run after this read, while the close stays guarded by the post-bind hosting read.
    let found = agent_pane::find_for_close(
        workspace,
        store,
        mux,
        &source.kind,
        source.launch_key(),
        &mut notices,
    );
    for notice in notices {
        report(format!("note: {notice}"))?;
    }
    let (old_pane, withdrawal) = match found {
        Ok((pane, _)) if !swap::held_by(&pane, source) => {
            return Err(MoltErr::WrongHolder(swap::held_elsewhere(&pane)));
        }
        Ok((pane, withdrawal)) => (pane.pane_id, withdrawal),
        Err(agent_pane::FindErr::Nowhere) => return Err(MoltErr::NoPane),
        Err(err) => return Err(MoltErr::Find(Box::new(err))),
    };
    super::lsp_admission::admit(&cwd, machine, &mut Reported(report)).map_err(MoltErr::other)?;
    let mut request = molt_request(&agent, &posture, login.clone(), seat_id)?;
    request.prompt = swap::swap_briefing(
        store,
        source,
        &caller.agents,
        &workspace.project_root,
        Some(&note),
    )?;
    let action = ExecAction::Launch {
        prompt: request.prompt.clone(),
        extra_args: Vec::new(),
    };
    let runs = crate::harness::run::list(store.paths()).map_err(MoltErr::other)?;
    let handover =
        crate::harness::run::held_step_run(store.paths(), &runs, source).map_err(MoltErr::other)?;
    let batch = swap::reserve_swap(
        store,
        source,
        &request,
        AgentLaunchScope {
            session_name: workspace.session_name.clone(),
            cwd: cwd.clone(),
            branch: None,
            description: None,
        },
        "molt",
    )?;
    let launch = batch.single_identity().map_err(MoltErr::other)?;
    let mut invocation = swap::relaunch_request(&agent, &posture, action, login, Some(launch));
    if let Some(run) = handover {
        invocation = swap::with_run(invocation, run);
    }
    let backend = crate::mux::backend_for(old_pane.mux());
    let argv = crate::harness::launch::exec_argv(
        &crate::proc::rimz_exe(),
        store.runtime_paths(),
        &invocation,
    );
    let replaced = swap::replace(
        workspace,
        store,
        backend.as_ref(),
        source,
        &old_pane,
        &invocation,
        argv,
        &batch,
        launch,
        &caller.agents,
        &cwd,
        LaunchFocus::Keep,
        handover,
        "molt",
    );
    if let Some(warning) = replaced? {
        let _ = report(warning);
    }
    withdrawal.confirm();
    if let Some(reservations) = launch_reservations.take()
        && let Err(err) = reservations.commit()
    {
        let _ = report(format!(
            "warning: the replacement's start may be missing from the start record, so windowed limits may undercount it: {err}"
        ));
    }
    if fresh_overrides {
        crate::harness::assist_log::record_tier_fallbacks(batch.identities());
        crate::harness::assist_log::record_middleware_changes(batch.identities());
    }
    let peers = caller
        .agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .collect::<Vec<_>>();
    let handle = crate::address::agent_handle(source, &peers, true);
    crate::harness::assist_log::append(&crate::harness::assist_log::AssistRecord {
        at: jiff::Timestamp::now(),
        assist: crate::harness::assist_log::Assist::Molt {
            kind: source.kind.clone(),
            agent_id: source.agent_id.clone(),
            label: handle.clone(),
            successor_kind: kind.clone(),
            successor_id: launch.agent_id.clone(),
            successor_label: handle.clone(),
            generation: source.launch_depth,
        },
    });
    Ok(Molted {
        handle,
        successor_kind: kind,
        successor_id: launch.agent_id.clone(),
        notices: Vec::new(),
        workspace: workspace.clone(),
        store: store.clone(),
        source: caller.source,
        old_pane,
    })
}

/// Resolve a plain molt's posture: replay the recorded engine, effort, and fast settings,
/// while taking code mode from the current profile and stamping it onto the replacement's
/// record since molt starts a fresh conversation.
fn plain_molt_posture(
    source: &AgentState,
    peers: &[AgentState],
    workspace: &ResolvedWorkspace,
    machine: &MachineConfig,
) -> Result<(ResumePosture, Option<String>)> {
    let mut source = source.clone();
    if let Some(record) = source.record.as_deref_mut() {
        record.code_mode = None;
    }
    let (mut posture, warning) =
        swap::restart_posture(&source, peers, &workspace.project_root, machine)?;
    if let Some(record) = posture.launch.record.as_deref_mut() {
        record.code_mode = posture.launch.code_mode;
    } else if posture.launch.code_mode.is_some() {
        let mut record = crate::agents::LaunchRecord::replay_or_new(
            None,
            posture.launch.model.as_deref(),
            posture.launch.effort.as_deref(),
            posture.launch.fast,
        );
        record.code_mode = posture.launch.code_mode;
        posture.launch.record = Some(record);
    }
    Ok((posture, warning))
}

struct ReplacementSpec<'a> {
    scope: ProfileScope,
    spec: String,
    embedded: crate::harness::plan::EmbeddedAdmission<'a>,
    profile_fixed: bool,
}

struct ResolvedMoltReplacement {
    kind: AgentKind,
    posture: ResumePosture,
    login: agents::ProviderLogin,
    isolation: crate::config::Isolation,
    requested_isolation: Option<crate::config::Isolation>,
    profile: Option<String>,
    profile_scope: Option<ProfileScope>,
    profile_changed: bool,
    warnings: Vec<crate::harness::plan::LaunchFinalizeWarning>,
    seat_id: Option<crate::ids::AgentSessionId>,
    launch_reservations: Option<crate::harness::throttle::LaunchReservationGuard>,
}

fn replacement_spec<'a>(
    agent: &'a AgentState,
    peers: &[AgentState],
    machine: &crate::config::MachineConfig,
    effective: &crate::config::effective::LaunchAgents,
) -> Result<ReplacementSpec<'a>> {
    let (scope, _) = ProfileScope::for_launch(agent.profile_scope, agent.is_launched_child())
        .resolve_launch(
            agent.profile.as_deref(),
            &effective.profiles,
            &effective.subagent_profiles,
        );
    let admission = seat_resolver::source_profile_admission(agent, peers, effective);
    let (spec, embedded, profile_fixed) = match (agent.team.as_deref(), agent.role.as_deref()) {
        (Some(team), Some(role)) => {
            if admission != crate::harness::plan::EmbeddedAdmission::Machine {
                let teams = effective.teams_for_agent(agent, peers);
                effective
                    .cohort_team(team, teams, &machine.agents.commands)
                    .map_err(MoltErr::other)?;
            }
            (format!("{team}.{role}"), admission, true)
        }
        _ => (
            agent
                .profile
                .as_deref()
                .map(crate::config::public_profile_name)
                .map(str::to_owned)
                .unwrap_or_else(|| agent.kind.to_string()),
            admission,
            false,
        ),
    };
    Ok(ReplacementSpec {
        scope,
        spec,
        embedded,
        profile_fixed,
    })
}

fn evaluate_override_molt(
    workspace: &ResolvedWorkspace,
    caller: &MoltSource<'_>,
    note: &str,
    machine: &MachineConfig,
    effective: &crate::config::effective::LaunchAgents,
    overrides: &MoltOverrides,
    report: &mut impl FnMut(String) -> std::io::Result<()>,
) -> Result<ResolvedMoltReplacement> {
    let source = &caller.source;
    let peers = &caller.agents;
    let cwd = caller.cwd(workspace);
    let spec = replacement_spec(source, peers, machine, effective)?;
    let base_request = replacement_seat_request(spec.spec.clone(), source, overrides)?;
    let source_ctx = middleware::seat_source_context(source, peers);
    let start = refill::OffKernelStart {
        automation_stamped: source.automation.is_some(),
        exclude_launch: Some(source.launch_key()),
        ..refill::OffKernelStart::human(workspace, caller.store, machine, Some(source))
    };
    let meta = refill::SingleSeatMeta {
        checkout: &cwd,
        team: source.team.as_deref(),
        role: source.role.as_deref(),
        prompt: Some(note),
        source: &source_ctx,
    };
    let (
        refill::SingleSeatAccepted {
            handle: mut replacement,
            change_notice,
            stamp,
            labels,
            seat_id,
        },
        launch_reservations,
        _waited,
    ) = refill::run_off_kernel_chain(&start, &mut Reported(report), |attempt| {
        attempt.evaluate_single_seat(&base_request, &meta, |request, facts| {
            resolve_molt_seat(
                request,
                &base_request,
                source,
                &spec,
                machine,
                effective,
                facts,
            )
        })
    })
    .map_err(MoltErr::other)?;
    replacement.posture.launch.middleware = stamp;
    replacement.posture.launch.labels = labels;
    replacement.seat_id = seat_id;
    replacement.launch_reservations = launch_reservations;
    if let Some(notice) = change_notice {
        report(notice)?;
    }
    for warning in &replacement.warnings {
        report(warning.to_string())?;
    }
    Ok(replacement)
}

fn resolve_molt_seat_cell(
    request: &crate::harness::seat::SeatRequest,
    base_request: &crate::harness::seat::SeatRequest,
    source: &AgentState,
    spec: &ReplacementSpec<'_>,
    machine: &MachineConfig,
    effective: &crate::config::effective::LaunchAgents,
    availability: Option<&std::sync::Arc<crate::harness::plan::LaunchAvailability>>,
) -> std::result::Result<seat_resolver::FinalizedSingleCell, seat_resolver::ResolveSeatError> {
    if let Some(harness) = request.harness {
        crate::config::HarnessRefusal::check_pin(harness)
            .map_err(|source| seat_resolver::ResolveSeatError::plain(source.into()))?;
    }
    seat_resolver::check_fixed_fields(
        base_request,
        request,
        spec.profile_fixed.then_some("a team role"),
        Some("a molt"),
    )?;
    let mut finalized = seat_resolver::resolve_single_cell(
        request,
        seat_resolver::SingleCellParams {
            scope: spec.scope,
            embedded: spec.embedded,
            selection_harness: request.harness,
            default_mode: None,
            check_subagent_spec: false,
            availability: request
                .account
                .is_none()
                .then_some(availability)
                .flatten()
                .map(|availability| seat_resolver::SingleCellAvailability {
                    availability,
                    source_kind: &source.kind,
                    source_login: source.login.clone().unwrap_or_default(),
                }),
            machine,
            effective,
        },
        |_| Ok(()),
    )?;
    finalized.cell.launch.isolation = request.isolation;
    let record = finalized
        .cell
        .launch
        .record
        .get_or_insert_with(Default::default);
    record.loop_section = source
        .record
        .as_ref()
        .and_then(|record| record.loop_section.clone());
    Ok(finalized)
}

fn resolve_molt_seat(
    request: &crate::harness::seat::SeatRequest,
    base_request: &crate::harness::seat::SeatRequest,
    source: &AgentState,
    spec: &ReplacementSpec<'_>,
    machine: &MachineConfig,
    effective: &crate::config::effective::LaunchAgents,
    facts: &seat_resolver::ResolveFacts,
) -> std::result::Result<
    (
        ResolvedMoltReplacement,
        crate::harness::middleware::PlanFields,
    ),
    seat_resolver::ResolveSeatError,
> {
    let finalized = resolve_molt_seat_cell(
        request,
        base_request,
        source,
        spec,
        machine,
        effective,
        Some(&facts.availability),
    )?;
    let login = if let Some(account) = request.account.as_ref() {
        agents::session_login(&finalized.cell.kind, Some(account), &machine.accounts)
            .map_err(anyhow::Error::from)
    } else if finalized.cell.kind == source.kind {
        crate::harness::resume::relaunch_login(source, None, false, &machine.accounts)
            .map_err(anyhow::Error::from)
    } else {
        facts.resolve_account(&finalized.cell.kind, None, None, &machine.accounts)
    }
    .map_err(|source| seat_resolver::ResolveSeatError {
        source,
        warnings: finalized.warnings.clone(),
    })?;
    let posture = ResumePosture {
        launch: crate::harness::plan::ResumeLaunchPosture::from(&finalized.cell),
        degraded: None,
    };
    let seat = seat_resolver::ResolvedSeat::plain(
        finalized.cell,
        login,
        finalized.team_name,
        finalized.warnings,
        machine,
        facts,
    );
    let fields = middleware::build_plan_fields(&seat);
    Ok((
        ResolvedMoltReplacement {
            kind: seat.cell.kind,
            posture,
            login: seat.login,
            isolation: seat.isolation,
            requested_isolation: seat.cell.launch.isolation,
            profile: seat.cell.launch.profile,
            profile_scope: seat.cell.launch.profile_scope,
            profile_changed: request.profile != base_request.profile,
            warnings: seat.warnings,
            seat_id: None,
            launch_reservations: None,
        },
        fields,
    ))
}

fn replacement_seat_request(
    spec: String,
    agent: &AgentState,
    overrides: &MoltOverrides,
) -> Result<crate::harness::seat::SeatRequest> {
    crate::harness::seat::SeatRequest::from_choices(crate::harness::seat::SeatChoices {
        profile: Some(spec),
        harness: overrides.harness,
        model: overrides.model.clone(),
        effort: overrides.effort.clone(),
        mode: agent.mode,
        isolation: agent.isolation,
        ..Default::default()
    })
    .map_err(MoltErr::other)
}

/// The account a molt launches its replacement under: cross-kind swaps take the
/// room's account for the replacement kind; same-kind swaps stay on the source
/// agent's recorded account, whether or not `--harness` was passed.
fn molt_login(
    source: &AgentState,
    replacement_kind: &AgentKind,
    room: impl FnOnce() -> std::result::Result<agents::RoomAccounts, agents::RoomLoginErr>,
    accounts: &crate::config::AccountsConfig,
) -> Result<agents::ProviderLogin> {
    if replacement_kind != &source.kind {
        return room()
            .and_then(|logins| logins.login(replacement_kind, accounts))
            .map_err(MoltErr::other);
    }
    crate::harness::resume::relaunch_login(source, None, false, accounts).map_err(MoltErr::other)
}

fn molt_request(
    agent: &AgentState,
    posture: &ResumePosture,
    login: Option<crate::ids::LoginName>,
    seat_id: Option<crate::ids::AgentSessionId>,
) -> Result<AgentLaunchRequest> {
    let mut cell = swap::restart_cell(agent, posture);
    if let crate::harness::spec::Cell::Agent(agent_cell) = &mut cell {
        agent_cell.seat_id = seat_id;
    }
    let mut request = swap::fresh_launch_request(agent, cell, posture.launch.mode)?;
    request.login = crate::store::writer::LaunchLogin::Pinned(login.unwrap_or_default());
    Ok(request)
}

#[cfg(test)]
mod tests;
