//! Read-only launch compilation and explicit runtime artifact materialization.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::agents::ProviderLogin;
use crate::agents::account_links::{ShareErr, ShareReport};
use crate::agents::capabilities::SystemTextChannel;
use crate::agents::context::SignIn;
use crate::agents::skill_links::{self, Desired, SkillLinkErr, SkillLinkOutcome, SkillLinkPlan};
use crate::config::effective::{LaunchAgents, ProfileScope};
use crate::config::{AccountsConfig, Isolation};
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::sandbox::{self, SandboxPlan};

use super::launch::{self, AgentProcessStage, CompiledAgentProcess, ExecRequest};
use super::launch_reminders::{LaunchReminders, TeamReminder, TempFiles};
use super::prompt_compose::{
    self, MaterializedSystemPrompt, SystemPromptPlan, SystemPromptSources,
};

/// The room's shared dir, at its host path in all isolation levels.
const ENV_SHARED: &str = "RIMZ_SHARED";
/// The host system SSH config mirrored into RimZ's launch bubblewrap views.
const SYSTEM_SSH_CONFIG: &str = "/etc/ssh/ssh_config";

pub struct LaunchPlanInputs<'a> {
    pub request: &'a ExecRequest,
    pub cwd: &'a Path,
    pub project_root: &'a Path,
    pub rimz_bin: &'a Path,
    pub runtime: &'a RuntimePaths,
    pub state: &'a StatePaths,
    pub machine: &'a crate::config::MachineConfig,
    pub effective: Option<&'a LaunchAgents>,
    pub accounts: &'a AccountsConfig,
    pub isolation: Isolation,
    pub bwrap: Option<&'a Path>,
    /// The room's durable agent rows, where a launched child finds its parent's
    /// handle, or why they could not be read.
    pub agents: Result<&'a crate::store::runtime::AuditRows, &'a str>,
    pub ambient_env: &'a BTreeMap<String, String>,
    /// The machine's `[agents] shell`, read from machine config directly since
    /// `effective` is absent when the effective config fails to load.
    pub agent_shell: Option<&'a Path>,
    pub hibernate: bool,
    pub recorded_system_prompt_digest: Option<&'a str>,
    /// The host wrapper's mount-namespace id (`RIMZ_HOST_MNT_NS`); absent for `explain`.
    pub host_mnt_ns: Option<&'a str>,
    /// The enclosing wrapper's per-launch host relay socket (`RIMZ_HOST_RELAY`); absent for
    /// `explain`.
    pub host_relay: Option<&'a Path>,
}

pub struct LaunchPlan {
    pub system_prompt_digest: String,
    pub request: ExecRequest,
    pub cwd: PathBuf,
    /// The provider account this launch runs under.
    pub login: ProviderLogin,
    pub prompt: SystemPromptPlan,
    pub reminder_channel: Option<SystemTextChannel>,
    /// The provider agent file a fresh launch carries its prompt in, published by `apply`.
    pub agent_file: Option<crate::agents::AgentFile>,
    agent_file_maintenance: Option<crate::agents::AgentFileMaintenance>,
    pub stage: AgentProcessStage,
    pub sandbox: Option<SandboxPlan>,
    account_view: Option<sandbox::AccountView>,
    pub skill_links: Option<SkillLinkPlan>,
    /// The RimZ capabilities whose tools the launch's MCP server serves;
    /// empty when the launch is handed no server or switches it off.
    pub mcp_capabilities: Vec<crate::mcp::catalog::Capability>,
    /// The launch argument, as `(flag, value)`, that switches the handed-over
    /// RimZ server off.
    pub mcp_switched_off: Option<(String, String)>,
    /// Why a launch that would serve RimZ's server from the launch env serves nothing: the
    /// agent's own entry for it cannot read the launch env (`launch_env_server_stale`).
    pub mcp_stale: Option<String>,
    /// The rimz skills hidden from the model because the launch serves the
    /// MCP tools of the same name.
    pub hidden_skills: Vec<&'static str>,
    /// Every skill withheld from the model: the hidden ones, and `rimz-subagents` on a
    /// launch that gets no subagent surface.
    pub withheld_skills: Vec<&'static str>,
    /// Each RimZ capability the launch has, by name, with its short reach
    /// (`resolve_reach`).
    pub rimz_reach: Vec<(String, String)>,
    pub warnings: Vec<LaunchPlanWarning>,
    temp_owner: Option<String>,
    runtime: RuntimePaths,
    state: StatePaths,
}

#[derive(Debug, thiserror::Error)]
pub enum LaunchPlanWarning {
    #[error("{0}")]
    LaunchEnv(String),
    #[error("sandbox isolation adds no sandbox flag for {kind}; launching as at host isolation")]
    NoSandboxFlag { kind: crate::ids::AgentKind },
    #[error(
        "{kind} has no per-launch skill switch; profile skills are not enforced under host isolation"
    )]
    HostSkillsUnenforced { kind: crate::ids::AgentKind },
    #[error(
        "{kind} has no per-launch permission rules; allowed-tools is not applied and the agent prompts as usual: remove allowed-tools from the definition or run it on claude"
    )]
    ToolRulesUnsupported { kind: crate::ids::AgentKind },
    #[error(
        "{kind} takes no per-launch MCP servers; the profile's mcps list is not applied and the agent loads its MCP servers as usual"
    )]
    McpsUnsupported { kind: crate::ids::AgentKind },
    #[error("allowed-tools rule `{rule}` has no {kind} permission rule; it is left out")]
    ToolRuleUntranslated {
        kind: crate::ids::AgentKind,
        rule: crate::config::ToolRule,
    },
    #[error("{0}")]
    McpWording(String),
    #[error(
        "{kind} reads the project skills {skills:?} from {} itself, so this launch's skill policy (a skills list, a RimZ capability grant, or withheld rimz-* skills) cannot make them user-only and they stay model-callable; move them out of that folder, or list them in the profile's skills to keep them callable",
        .folder.display()
    )]
    ProjectSkillsUngoverned {
        kind: crate::ids::AgentKind,
        folder: PathBuf,
        skills: Vec<String>,
    },
    #[error("{kind} has no added-directory permission channel; --add-dir is ignored")]
    AddedDirsUnsupported { kind: crate::ids::AgentKind },
    #[error(
        "{kind} opens each added directory as a workspace: it loads the directory's instructions, rules, and skills and runs its hooks"
    )]
    AddedDirsLoadConfiguration { kind: crate::ids::AgentKind },
    #[error(
        "the {kind} launch carries its skip-permissions flag, which overrides its sandbox; sandbox isolation is not in effect for this launch"
    )]
    SandboxOverridden { kind: crate::ids::AgentKind },
    #[error("launching with default RimZ launch reminders")]
    DefaultReminders,
    #[error(
        "the system prompt names rimz({0}), which this launch reaches neither as a tool of RimZ's MCP server nor as a callable skill; the agent starts without it"
    )]
    UnreachableCapability(String),
    #[error("team `{0}` is no longer configured; launching without the team context reminder")]
    MissingTeam(String),
    /// The launch's tools list names a capability's native tool, which outranks the blanket
    /// grant RimZ reaches the capability through.
    #[error("{0}")]
    NativeToolWins(String),
    #[error("parent {0} has no row in the room; this launch uses its own temp directory")]
    ParentUnitMissing(crate::ids::AgentSessionId),
    #[error(
        "could not read the room's agents to find parent {parent}'s temp directory ({error}); this launch uses its own"
    )]
    ParentUnitUnread {
        parent: crate::ids::AgentSessionId,
        error: String,
    },
}

impl LaunchPlanWarning {
    /// The warning a launch with added directories owes for how `kind` takes them.
    pub fn added_dirs(
        kind: &crate::ids::AgentKind,
        added: crate::agents::capabilities::AddedDirs,
    ) -> Option<Self> {
        use crate::agents::capabilities::AddedDirs;
        let kind = kind.clone();
        match added {
            AddedDirs::Unsupported => Some(Self::AddedDirsUnsupported { kind }),
            AddedDirs::Workspace => Some(Self::AddedDirsLoadConfiguration { kind }),
            AddedDirs::FileAccess { .. } => None,
        }
    }
}

/// The handle whose temp unit an agent uses: a launched child shares its
/// parent's, read from the parent launch's durable row (ended and dead-owner
/// rows included); anyone else owns its own. `Err` names a parent launch with
/// no durable row, and the agent falls back to its own unit.
fn temp_owner<'a>(
    own: Option<&'a str>,
    parent: Option<(&crate::ids::AgentKind, &crate::ids::AgentSessionId)>,
    parent_row: impl FnOnce(
        &crate::ids::AgentKind,
        &crate::ids::AgentSessionId,
    ) -> Option<&'a crate::agents::AgentState>,
) -> Result<(Option<&'a str>, bool), crate::ids::AgentSessionId> {
    let Some((kind, id)) = parent else {
        return Ok((own, false));
    };
    parent_row(kind, id)
        .map(|row| (row.name.as_deref(), true))
        .ok_or_else(|| id.clone())
}

/// The owner handle of the temp unit `agent` uses, as its launch resolved it.
pub fn agent_temp_owner<'a>(
    agent: &'a crate::agents::AgentState,
    agents: &'a crate::store::runtime::AuditRows,
) -> Option<&'a str> {
    agent_temp_owner_with(agent, |kind, id| {
        crate::address::launch_row(agents.iter(), kind, id)
    })
}

fn agent_temp_owner_with<'a>(
    agent: &'a crate::agents::AgentState,
    parent_row: impl FnOnce(
        &crate::ids::AgentKind,
        &crate::ids::AgentSessionId,
    ) -> Option<&'a crate::agents::AgentState>,
) -> Option<&'a str> {
    let parent = agent
        .parent_agent_id
        .as_ref()
        .map(|id| (agent.parent_agent_kind.as_ref().unwrap_or(&agent.kind), id));
    let own = agent.name.as_deref();
    temp_owner(own, parent, parent_row).map_or(own, |(owner, _)| owner)
}

/// Per-room temp-unit owners, resolving each parent from indexed launch members.
pub struct AgentTempOwners {
    owners: HashMap<(crate::ids::AgentKind, crate::ids::AgentSessionId), Option<String>>,
}

impl AgentTempOwners {
    pub fn new<'a>(agents: impl IntoIterator<Item = &'a crate::agents::AgentState>) -> Self {
        let agents: Vec<_> = agents.into_iter().collect();
        let launch_rows = super::fleet::LaunchRows::new(agents.iter().copied());
        let mut parents = HashMap::new();
        let owners = agents
            .iter()
            .map(|agent| {
                let owner = agent_temp_owner_with(agent, |kind, id| {
                    *parents
                        .entry((kind.clone(), id.clone()))
                        .or_insert_with(|| {
                            let members = launch_rows.members(kind, id);
                            crate::address::launch_row(
                                members.iter().map(|&index| agents[index]),
                                kind,
                                id,
                            )
                        })
                });
                (
                    (agent.kind.clone(), agent.agent_id.clone()),
                    owner.map(str::to_owned),
                )
            })
            .collect();
        Self { owners }
    }

    pub fn owner(&self, agent: &crate::agents::AgentState) -> Option<&str> {
        self.owners
            .get(&(agent.kind.clone(), agent.agent_id.clone()))
            .and_then(|owner| owner.as_deref())
    }
}

/// The host temp unit `agent` uses, as its launch resolved it.
pub fn agent_temp_unit(
    agent: &crate::agents::AgentState,
    agents: &crate::store::runtime::AuditRows,
    state: &StatePaths,
) -> PathBuf {
    state.temp_unit_dir(agent_temp_owner(agent, agents))
}

#[derive(Debug, thiserror::Error)]
pub enum LaunchPlanErr {
    #[error(transparent)]
    Prompt(#[from] prompt_compose::PromptComposeErr),
    #[error(transparent)]
    Process(#[from] launch::AgentProcessStageErr),
    #[error(transparent)]
    Wire(#[from] launch::ExecWireErr),
    #[error(transparent)]
    Sandbox(#[from] sandbox::SandboxErr),
    #[error("account {login} runs in a mount view, which is unavailable here: {reason}")]
    AccountMount { login: String, reason: String },
    #[error("account {login} cannot launch: {reason}")]
    ForeignLogin { login: String, reason: String },
    #[error(transparent)]
    SkillLinks(#[from] SkillLinkErr),
    #[error(transparent)]
    Paths(#[from] crate::disk::paths::PathErr),
    #[error("unknown agent kind `{0}`")]
    UnknownAgent(crate::ids::AgentKind),
    #[error(transparent)]
    Login(#[from] crate::agents::RoomLoginErr),
    #[error(transparent)]
    Preset(#[from] crate::agents::PresetErr),
    /// A fresh launch whose selected profile or harness base failed to load.
    #[error("{0}")]
    DefinitionFailed(String),
    #[error(transparent)]
    AccountLinks(#[from] ShareErr),
    #[error("materializing launch prompt")]
    Materialize(#[source] launch::ExecWireErr),
    #[error("agent `{kind}` cannot launch: {refusal}")]
    AgentFile {
        kind: crate::ids::AgentKind,
        refusal: crate::agents::AgentFileRefusal,
    },
    #[error("writing the launch agent file")]
    AgentFileWrite(#[source] crate::disk::atomic::AtomicErr),
}

impl LaunchPlan {
    /// The handoff uses the same temp owner the provider's launch resolved.
    pub fn park_state_file(&self, wrapper_pid: u32) -> PathBuf {
        let launch_id = self
            .request
            .identity
            .launch_id
            .as_deref()
            .map(crate::ids::AgentSessionId::from);
        self.state
            .park_state_file(self.temp_owner.as_deref(), launch_id.as_ref(), wrapper_pid)
    }

    pub fn process(&self) -> &CompiledAgentProcess {
        match &self.stage {
            AgentProcessStage::Ready(process)
            | AgentProcessStage::LoginShellReentry { process, .. } => process,
        }
    }
}

/// What the exec wrapper's launch decisions produced. The account-link and
/// model warnings, quiet maintenance, the refresh failure, and the alias move
/// survive a later failure, since the wrapper reports them either way.
pub struct ExecPreparation {
    /// Declared-entry set-asides and cross-filesystem notices, ahead of model warnings.
    pub link_warnings: Vec<String>,
    /// Quiet account-link upkeep, emitted before reading the compilation outcome.
    pub link_maintenance: Option<crate::diag::record::DiagEvent>,
    pub model_warnings: Vec<String>,
    pub model_refresh_failure: Option<ModelRefreshFailure>,
    /// The alias move, with the login whose catalog moved.
    pub model_move: Option<(
        crate::agents::capabilities::ModelAliasMove,
        crate::ids::LoginKey,
    )>,
    /// The compiled plan and the isolation it resolved.
    pub outcome: Result<(LaunchPlan, Isolation), LaunchPlanErr>,
}

/// A failed model-catalog refresh, carried to the exec wrapper for its
/// diagnostic record.
#[derive(Debug)]
pub struct ModelRefreshFailure {
    pub login: crate::ids::LoginKey,
    pub alias: String,
    pub rung: crate::agents::capabilities::ModelAliasRung,
    pub reason: String,
}

type ModelResolution = (
    Vec<String>,
    Option<crate::agents::capabilities::ModelAliasMove>,
    Option<ModelRefreshFailure>,
);

/// Decide what the exec wrapper launches, from its decoded envelope to the
/// compiled plan. Writes and prints nothing itself; `room_agents` reads the
/// room's runtime agent rows and is called only for a resume or a fork, while
/// `audit_rows` reads the room's durable rows (`Store::audit_rows`) and is
/// called only for a child. `link_account` is the
/// wrapper's account-home reconcile, the one write on this path: it runs once
/// the login resolves and before the plan compiles, which resolves the skill
/// root through those links.
#[expect(
    clippy::too_many_arguments,
    reason = "the wrapper's launch inputs plus its room-side steps and host relay path"
)]
pub fn prepare_exec(
    envelope: launch::ExecEnvelope,
    cwd: &Path,
    project_root: &Path,
    rimz_bin: &Path,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
    room_agents: &dyn Fn() -> Result<Vec<crate::agents::AgentState>, String>,
    audit_rows: &dyn Fn() -> Result<crate::store::runtime::AuditRows, String>,
    link_account: impl Fn(&ExecRequest, &ProviderLogin) -> Result<Option<ShareReport>, ShareErr>,
    host_relay: Option<&Path>,
) -> ExecPreparation {
    let ambient_env = crate::agents::ambient_env();
    let host_mnt_ns = Isolation::current_mount_namespace();
    prepare_exec_in(
        envelope,
        cwd,
        project_root,
        rimz_bin,
        machine,
        effective,
        room_agents,
        audit_rows,
        link_account,
        &ambient_env,
        host_mnt_ns.as_deref(),
        host_relay,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the wrapper's launch inputs plus its room-side steps, ambient map, and host relay"
)]
fn prepare_exec_in(
    envelope: launch::ExecEnvelope,
    cwd: &Path,
    project_root: &Path,
    rimz_bin: &Path,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
    room_agents: &dyn Fn() -> Result<Vec<crate::agents::AgentState>, String>,
    audit_rows: &dyn Fn() -> Result<crate::store::runtime::AuditRows, String>,
    link_account: impl Fn(&ExecRequest, &ProviderLogin) -> Result<Option<ShareReport>, ShareErr>,
    ambient_env: &BTreeMap<String, String>,
    host_mnt_ns: Option<&str>,
    host_relay: Option<&Path>,
) -> ExecPreparation {
    let mut link_warnings = Vec::new();
    let mut link_maintenance = None;
    let mut model_warnings = Vec::new();
    let mut model_move = None;
    let mut model_refresh_failure = None;
    let prepare = || {
        let request = envelope.request();
        if let Some(detail) = definition_failure(request, machine, effective) {
            return Err(LaunchPlanErr::DefinitionFailed(detail));
        }
        let isolation = Isolation::resolve(
            request.identity.params.isolation,
            request.isolation_default,
            machine.agents.isolation,
        );
        let adapter = crate::agents::find_definition(request.kind.as_str());
        let bwrap = sandbox::preflight_launch(
            isolation,
            &request.kind,
            request.skills.is_some(),
            adapter.map_or(crate::agents::ManualSkill::Unsupported, |adapter| {
                adapter.manual_skill()
            }),
        )?;
        let mut request = envelope.materialize().map_err(LaunchPlanErr::Materialize)?;
        let state = StatePaths::for_project_root(project_root)?;
        let runtime = RuntimePaths::for_state(&state)?;
        let login = crate::agents::session_login(
            &request.kind,
            request.identity.params.login.as_ref(),
            &machine.accounts,
        )?;
        if let Some(report) = link_account(&request, &login)? {
            link_warnings = report.launch_warnings();
            link_maintenance = report.maintenance().map(|quiet| {
                crate::diag::record::DiagEvent::AccountLinksMaintained {
                    login: quiet.login,
                    account_home: quiet.account_home,
                    removed: quiet.removed,
                    aside_dir: quiet.aside_dir,
                    set_aside: quiet.set_aside,
                    repeated: quiet.repeated,
                }
            });
        }
        if !login.is_default()
            && let Some(adapter) = adapter
        {
            let clean_ambient =
                super::launch_reminders::strip_inherited_definition_env(ambient_env);
            let login_env = login.env(&clean_ambient);
            if adapter.mounts_login_files(login.shares_history())
                && let Some(target) = adapter.mounted_home_target(&login_env)
            {
                std::fs::create_dir_all(&target).map_err(|source| sandbox::SandboxErr::Io {
                    path: target.clone(),
                    source,
                })?;
                for file in adapter
                    .mounted_login_files()
                    .iter()
                    .filter(|file| file.required)
                {
                    let dest = target.join(file.name);
                    crate::agents::create_empty_provider_file(&dest)
                        .map_err(|source| sandbox::SandboxErr::Io { path: dest, source })?;
                }
            }
            if let Some(reason) = adapter.foreign_login(&login_env) {
                return Err(LaunchPlanErr::ForeignLogin {
                    login: login.key().to_string(),
                    reason,
                });
            }
        }
        let recorded_session = match &request.action {
            launch::ExecAction::Launch { .. } | launch::ExecAction::Pick { .. } => None,
            launch::ExecAction::Resume { session_id, .. }
            | launch::ExecAction::Fork { session_id, .. } => {
                let session = crate::ids::AgentSessionId::from(session_id.as_str());
                room_agents().ok().and_then(|agents| {
                    agents
                        .into_iter()
                        .find(|agent| agent.kind == request.kind && agent.agent_id == session)
                })
            }
        };
        let (warnings, movement, refresh_failure) = resolve_model(
            &mut request,
            machine,
            &runtime,
            &login,
            recorded_session.as_ref(),
            None,
            ambient_env,
        )?;
        model_warnings = warnings;
        model_move = movement.map(|movement| (movement, login.key()));
        model_refresh_failure = refresh_failure;
        // A child resolves its temp unit from its parent's durable row; a failed
        // read falls back to its own unit, and the plan's warning carries the error.
        let agents = if request.identity.params.parent_agent_id.is_some() {
            audit_rows()
        } else {
            Ok(crate::store::runtime::AuditRows::default())
        };
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: recorded_session
                .as_ref()
                .and_then(|agent| agent.system_prompt_digest.as_deref()),
            request: &request,
            cwd,
            project_root,
            rimz_bin,
            runtime: &runtime,
            state: &state,
            effective,
            machine,
            accounts: &machine.accounts,
            isolation,
            bwrap: bwrap.as_deref(),
            agents: agents.as_ref().map_err(String::as_str),
            ambient_env,
            agent_shell: machine.agents.shell.as_deref(),
            hibernate: machine.agents.hibernate.enabled()
                && super::hibernate::Admission::read(&runtime).available,
            host_mnt_ns,
            host_relay,
        })?;
        Ok((plan, isolation))
    };
    ExecPreparation {
        outcome: prepare(),
        link_warnings,
        link_maintenance,
        model_warnings,
        model_refresh_failure,
        model_move,
    }
}

/// The refusal for a fresh launch whose selected profile or harness base failed to load. Resume
/// and fork are left alone: lane resume degrades to a bare resume by design, and restart/fork
/// refuse at the CLI. A trusted project shadow passes when its chain avoids the failed entry.
/// A child with a role whose profile `agents/` also defines refuses only when that
/// table refuses too: a direct team-seat child records its role but no team, so it cannot be
/// told from an inline role, and its seat resolved in `agents/`.
///
/// This is the one refusal a team restore's fresh seats meet
/// (`resume::materialize_team_restore_tab` seeds them as `ExecAction::Launch` without the CLI
/// gate), and restart of an agent whose session is gone, and every molt, reach it as `Launch`
/// too. So the names judged here are the ones the relaunch posture consumes
/// (`resume::resolve_posture_with_role`), never the bare kind alone.
fn definition_failure(
    request: &ExecRequest,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
) -> Option<String> {
    if !matches!(
        request.action,
        launch::ExecAction::Launch { .. } | launch::ExecAction::Pick { .. }
    ) {
        return None;
    }
    let profile = request.identity.params.profile.as_deref();
    let Some(effective) = effective else {
        return machine.definition_failure_for(profile?);
    };
    let refusal = |scope| {
        effective
            .block_failed_launch(
                &request.kind,
                profile,
                request.identity.params.record.as_deref(),
                scope,
            )
            .err()
    };
    let scope = ProfileScope::for_launch(request.identity.params.profile_scope, request.subagent);
    let error = refusal(scope)?;
    let maybe_seat = request.subagent
        && request.identity.params.role.is_some()
        && profile.is_some_and(|name| effective.profiles.0.contains_key(name));
    if maybe_seat {
        refusal(ProfileScope::Agents)?;
    }
    Some(error.to_string())
}

pub(super) fn resolve_model(
    request: &mut ExecRequest,
    machine: &crate::config::MachineConfig,
    runtime: &RuntimePaths,
    login: &ProviderLogin,
    recorded_session: Option<&crate::agents::AgentState>,
    source: Option<&mut dyn crate::agents::capabilities::ModelCatalogSource>,
    ambient_env: &BTreeMap<String, String>,
) -> Result<ModelResolution, LaunchPlanErr> {
    use crate::agents::{LaunchPreset, PresetField, capabilities::ModelAliasRequest};
    let mut warnings = Vec::new();
    let mut movement = None;
    let mut refresh_failure = None;
    let recorded_model = recorded_session.and_then(|agent| agent.model.as_deref());
    request.identity.params.record = Some(crate::agents::LaunchRecord::replay_or_new(
        request.identity.params.record.as_deref(),
        request.identity.params.model.as_deref(),
        request.identity.params.effort.as_deref(),
        request.identity.params.fast,
    ));
    let adapter = crate::agents::find_definition(request.kind.as_str())
        .ok_or_else(|| LaunchPlanErr::UnknownAgent(request.kind.clone()))?;
    let launch = adapter.spec().launch;
    if launch.restores_session_model
        && matches!(
            request.action,
            launch::ExecAction::Resume { .. } | launch::ExecAction::Fork { .. }
        )
        && !request.identity.resume_model_override
    {
        if let Some(matcher) = launch.preset_arg_matcher(PresetField::Model) {
            matcher.remove_occurrences(request.action.extra_args_mut());
        }
        crate::agents::PresetArgMatcher::Flag(
            launch
                .model_dependent_flags
                .iter()
                .map(|flag| (*flag).to_owned())
                .collect(),
        )
        .remove_occurrences(request.action.extra_args_mut());
        request.identity.params.model = None;
        return Ok((warnings, movement, refresh_failure));
    }
    let Some(alias) = request.identity.params.model.as_deref() else {
        return Ok((warnings, movement, refresh_failure));
    };
    let pin = machine.models().resolve_id(request.kind.as_str(), alias);
    let is_alias = pin.is_some() || adapter.is_model_alias(alias);
    if !is_alias {
        return Ok((warnings, movement, refresh_failure));
    }
    let replay = if matches!(
        request.action,
        launch::ExecAction::Launch { .. } | launch::ExecAction::Pick { .. }
    ) || request.identity.resume_model_override
        || recorded_session.is_some_and(|agent| agent.record.is_some())
        || request
            .identity
            .params
            .tier
            .as_ref()
            .is_some_and(|stamp| stamp.model != alias)
    {
        None
    } else {
        let recorded_model = recorded_model.filter(|model| {
            machine
                .models()
                .resolve_id(request.kind.as_str(), model)
                .is_none_or(|resolved| resolved == *model)
                && !adapter.is_model_alias(model)
        });
        if recorded_model.is_none() {
            warnings.push(format!(
                "{} alias {alias} has no recorded session model; resolving afresh",
                request.kind
            ));
        }
        recorded_model
    };
    let id = if let Some(model) = replay {
        model.to_owned()
    } else if let Some(pin) = pin {
        if adapter.known_catalog_model(runtime, &login.key(), pin.as_ref()) == Some(false) {
            warnings.push(format!(
                "{kind} configured model {pin} is absent from the cached catalog; check `{alias}`'s `id` under `[models.{kind}]`",
                kind = request.kind,
            ));
        }
        pin.into_owned()
    } else if let Some(resolved) = adapter.resolve_model_alias(
        ModelAliasRequest {
            alias,
            effort: request.identity.params.effort.as_deref(),
            login,
            login_env: &login.env(ambient_env),
            paths: runtime,
        },
        source,
    ) {
        warnings.extend(resolved.warnings);
        movement = resolved.movement;
        refresh_failure = resolved.refresh_failure.map(|reason| ModelRefreshFailure {
            login: login.key(),
            alias: alias.into(),
            rung: resolved.rung,
            reason,
        });
        resolved.id
    } else {
        return Ok((warnings, movement, refresh_failure));
    };
    let args = adapter.spec().render_preset(&LaunchPreset {
        model: Some(id.clone()),
        ..LaunchPreset::default()
    })?;
    if let Some(matcher) = adapter.spec().launch.preset_arg_matcher(PresetField::Model) {
        matcher.remove_occurrences(request.action.extra_args_mut());
    }
    request.action.extra_args_mut().extend(args);
    if replay.is_some() {
        if let Some(record) = request.identity.params.record.as_mut() {
            record.model = Some(id.clone());
        }
        if request
            .identity
            .params
            .tier
            .as_ref()
            .is_some_and(|stamp| stamp.model != id)
        {
            request.identity.params.tier = None;
        }
    }
    request.identity.params.model = Some(id);
    Ok((warnings, movement, refresh_failure))
}

fn seat_teams<'a>(
    request: &ExecRequest,
    effective: &'a LaunchAgents,
    agents: Option<&crate::store::runtime::AuditRows>,
) -> &'a crate::config::TeamsConfig {
    let params = &request.identity.params;
    let machine_only = request.machine_teams
        || match &params.automation {
            Some(crate::agents::Automation::Workflow {
                tier: Some(tier), ..
            }) => !tier.allows_repo(),
            Some(crate::agents::Automation::Workflow {
                workflow,
                tier: None,
                ..
            }) => !effective.is_repo_workflow(workflow),
            _ => false,
        };
    if machine_only {
        &effective.machine_teams
    } else {
        let Some(team) = params.team.as_deref().filter(|team| !team.is_empty()) else {
            return &effective.teams;
        };
        let instance = crate::ids::TeamInstanceId::new(
            team,
            params.lane.as_ref().map(crate::ids::Lane::routing_name),
        )
        .ok();
        let peer_profiles = agents
            .into_iter()
            .flat_map(|rows| rows.iter())
            .filter(|peer| peer.ended_at.is_none() && peer.team_instance() == instance)
            .map(|peer| peer.profile.as_deref());
        effective.teams_for_cohort(
            Some(team),
            std::iter::once(params.profile.as_deref()).chain(peer_profiles),
        )
    }
}

fn long_cache_requested(
    request: &ExecRequest,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
    agents: Option<&crate::store::runtime::AuditRows>,
) -> bool {
    if !machine.harness.cache_keepalive {
        return false;
    }
    let (teams, profiles, subagent_profiles) = effective.map_or(
        (
            &machine.agents.teams,
            &machine.agents.profiles,
            &machine.subagents.profiles,
        ),
        |effective| {
            (
                seat_teams(request, effective, agents),
                &effective.profiles,
                &effective.subagent_profiles,
            )
        },
    );
    let params = &request.identity.params;
    let launched_child = params.parent_agent_id.is_some() && params.launch_depth.is_some();
    crate::config::effective::ConfiguredSeat {
        team: params.team.as_deref(),
        role: params.role.as_deref(),
        profile: params.profile.as_deref(),
        kind: Some(request.kind.as_str()),
        scope: ProfileScope::for_launch(params.profile_scope, request.subagent || launched_child),
        launched_child,
    }
    .declared_horizon(teams, profiles, subagent_profiles, &machine.harness)
    .is_some()
}

fn idle_compact_covered(
    request: &ExecRequest,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
    agents: Option<&crate::store::runtime::AuditRows>,
) -> bool {
    let (teams, profiles, subagent_profiles) = effective.map_or(
        (
            &machine.agents.teams,
            &machine.agents.profiles,
            &machine.subagents.profiles,
        ),
        |effective| {
            (
                seat_teams(request, effective, agents),
                &effective.profiles,
                &effective.subagent_profiles,
            )
        },
    );
    let params = &request.identity.params;
    let launched_child = params.parent_agent_id.is_some() && params.launch_depth.is_some();
    let floor = crate::config::effective::ConfiguredSeat {
        team: params.team.as_deref(),
        role: params.role.as_deref(),
        profile: params.profile.as_deref(),
        kind: Some(request.kind.as_str()),
        scope: ProfileScope::for_launch(params.profile_scope, request.subagent || launched_child),
        launched_child,
    }
    .idle_compact_floor(teams, profiles, subagent_profiles, &machine.harness);
    // Sign-in arrives after launch, so every possible reading must admit compaction.
    floor.is_some()
        && [None, Some(SignIn::Subscription), Some(SignIn::ApiKey)]
            .into_iter()
            .all(|sign_in| {
                machine
                    .harness
                    .configured_lifetime(&request.kind, sign_in)
                    .ttl
                    .span()
                    .is_some_and(|ttl| ttl > machine.harness.prompt_cache_margin)
            })
}

pub fn compile(inputs: LaunchPlanInputs<'_>) -> Result<LaunchPlan, LaunchPlanErr> {
    let mut request = inputs.request.clone();
    if matches!(request.action, launch::ExecAction::Fork { .. })
        && let Some(record) = &mut request.identity.params.record
    {
        record.loop_section = None;
    }
    let adapter = crate::agents::find_definition(request.kind.as_str())
        .ok_or_else(|| LaunchPlanErr::UnknownAgent(request.kind.clone()))?;
    let prompt_sources = SystemPromptSources {
        system_prompt_file: request.system_prompt_file.clone(),
        append_system_prompt_files: request.append_system_prompt_files.clone(),
        team_prompt: request.team_prompt.clone(),
    };
    let agent_file_flag = match adapter
        .spec()
        .launch
        .preset_arg_matcher(crate::agents::PresetField::SystemPromptFile)
    {
        Some(crate::agents::PresetArgMatcher::AgentFile(flag)) if !prompt_sources.is_empty() => {
            // The composed prompt replaces any agent the profile selected, on every action.
            crate::agents::PresetArgMatcher::AgentFile(flag.clone())
                .remove_occurrences(request.action.extra_args_mut());
            Some(flag)
        }
        _ => None,
    };
    let agents = inputs.agents.ok();
    let (mut reminders, mut warnings) = reminders(&request, inputs.effective, agents);
    reminders.definition_env =
        super::launch_reminders::definition_env(&request, inputs.machine, inputs.effective);
    reminders.long_cache = long_cache_requested(&request, inputs.machine, inputs.effective, agents);
    reminders.disable_native_idle_compaction =
        idle_compact_covered(&request, inputs.machine, inputs.effective, agents);
    reminders.enable_native_auto_continue = inputs.machine.resume.auto_continue;
    if request
        .allowed_tools
        .as_ref()
        .is_some_and(|rules| !rules.is_empty())
        && matches!(
            adapter.spec().tool_rules,
            crate::agents::skills::ToolRules::Unsupported
        )
    {
        warnings.push(LaunchPlanWarning::ToolRulesUnsupported {
            kind: request.kind.clone(),
        });
    }
    for rule in adapter
        .spec()
        .tool_rules
        .untranslated(request.allowed_tools.as_deref().unwrap_or_default())
    {
        warnings.push(LaunchPlanWarning::ToolRuleUntranslated {
            kind: request.kind.clone(),
            rule: rule.clone(),
        });
    }
    match crate::lsp::registry::live_server_names(inputs.cwd) {
        Ok(servers) => reminders.lsp_servers = servers,
        Err(error) => tracing::debug!(%error, "language-server launch reminder unavailable"),
    }
    if !request.identity.params.add_dirs.is_empty()
        && let Some(warning) = LaunchPlanWarning::added_dirs(&request.kind, adapter.added_dirs())
    {
        warnings.push(warning);
    }
    reminders.sandbox = inputs.isolation.is_scoped();
    reminders.env = inputs
        .effective
        .is_none_or(|effective| effective.env_reminder);
    reminders.worktree = crate::worktree::linked_worktree(inputs.cwd);
    reminders.agent_shell = inputs.agent_shell.map(Path::to_path_buf);
    let login = crate::agents::session_login(
        &request.kind,
        request.identity.params.login.as_ref(),
        inputs.accounts,
    )?;
    let clean_ambient = super::launch_reminders::strip_inherited_definition_env(inputs.ambient_env);
    let login_env = login.env(&clean_ambient);
    let skill_env = request.settle_seat_skills(
        inputs.project_root,
        adapter,
        &login,
        &clean_ambient,
        &login_env,
        &reminders.definition_env,
    );
    reminders.settings = Some((inputs.runtime.prompt_dir(), login_env.clone()));
    reminders.rimz_skills = crate::agents::skills::rimz_skills(
        adapter.skills_home(&skill_env).as_deref(),
        crate::agents::skills::SkillChain::from_env(&skill_env).as_ref(),
    );
    warnings.extend(native_tool_warnings(
        &request,
        inputs.effective,
        &reminders,
        inputs.machine.agents.rimz_mcp_server && adapter.takes_mcp_servers(),
    ));
    // The block rides the provider's prompt hook: without wired hooks the
    // launch keeps its listing, as a provider without the capability does.
    reminders.runtime_env = adapter.spec().capabilities.prompt_context
        && inputs
            .effective
            .is_none_or(|effective| effective.runtime_env)
        && crate::agents::preflight_hooks(
            adapter,
            &login_env,
            crate::agents::TurnLifecycleNeed::None,
        )
        .is_ok();
    let isolation = inputs.isolation;
    let params = &request.identity.params;
    let parent = params.parent_agent_id.as_ref().map(|id| {
        (
            params.parent_agent_kind.as_ref().unwrap_or(&request.kind),
            id,
        )
    });
    let own = request.identity.name.as_deref();
    let (owner, caller) = match inputs.agents {
        Ok(agents) => temp_owner(own, parent, |kind, id| {
            crate::address::launch_row(agents.iter(), kind, id)
        })
        .unwrap_or_else(|parent| {
            warnings.push(LaunchPlanWarning::ParentUnitMissing(parent));
            // Still a child: it has a caller and no subagents of its own.
            (own, true)
        }),
        Err(error) => {
            if let Some((_, parent)) = parent {
                warnings.push(LaunchPlanWarning::ParentUnitUnread {
                    parent: parent.clone(),
                    error: error.to_owned(),
                });
            }
            (own, parent.is_some())
        }
    };
    let temp_owner = owner.map(str::to_owned);
    let unit = inputs.state.temp_unit_dir(owner);
    let view = sandbox::TmpView::current(isolation, owner, inputs.state);
    let tmp = view.agent_path(&unit);
    reminders.result_file = request
        .result_file
        .as_deref()
        .map(|host| view.agent_path(host));
    let shared = inputs.state.room_shared_dir.clone();
    reminders.permission_roots = Some([
        inputs.state.root.clone(),
        inputs.runtime.root.clone(),
        inputs.runtime.shared_root.clone(),
    ]);
    reminders.team_notes_run = match crate::worktree::discover_checkout(inputs.cwd) {
        Ok(Some(checkout)) => inputs
            .cwd
            .ancestors()
            .take_while(|path| path.starts_with(&checkout))
            .find_map(|checkout| super::scratch::run_dir(inputs.state, checkout)),
        Ok(None) => inputs
            .cwd
            .ancestors()
            .find_map(|checkout| super::scratch::run_dir(inputs.state, checkout)),
        Err(_) => None,
    }
    .filter(|run| {
        inputs
            .request
            .identity
            .params
            .team
            .as_deref()
            .is_none_or(|team| super::scratch::run_team(run).as_deref() == Some(team))
    });
    reminders.notes_store = inputs.state.notes_store().canonicalize().ok();
    if inputs
        .effective
        .map_or(inputs.machine.agents.allow_routine_rimz, |effective| {
            effective.allow_routine_rimz
        })
    {
        reminders.routine_rimz = Some((inputs.runtime.prompt_dir(), [tmp.clone(), shared.clone()]));
    }
    reminders.schema_call = request
        .identity
        .launch_id
        .as_deref()
        .is_some_and(|launch_id| {
            let launch_id = crate::ids::AgentSessionId::from(launch_id);
            crate::store::call::load(inputs.state, &launch_id)
                .inspect_err(|error| {
                    tracing::warn!(%launch_id, %error, "could not read call record for launch");
                })
                .ok()
                .flatten()
                .is_some_and(|record| record.answer_type.is_some())
        });
    let capabilities = request.mcp_capabilities(
        &reminders.denied_capabilities(&request),
        &reminders.forced_capabilities(&request),
    );
    // A kind whose prompt rides an agent file takes a passed server only inside the file,
    // which only a fresh launch with a composed prompt writes; a kind that serves from the
    // launch env takes it on every launch.
    let rides_agent_file = adapter.rides_agent_file();
    let plans_agent_file =
        agent_file_flag.is_some() && matches!(request.action, launch::ExecAction::Launch { .. });
    let serves = inputs.machine.agents.rimz_mcp_server
        && adapter.takes_mcp_servers()
        && !capabilities.is_empty()
        && (plans_agent_file || !rides_agent_file || adapter.serves_mcp_from_launch_env());
    // An entry that cannot read the launch env would serve nothing behind hidden skills, so the
    // launch serves nothing and reaches RimZ through its skills.
    let mcp_stale = (serves && adapter.serves_mcp_from_launch_env())
        .then(|| adapter.launch_env_server_stale(&skill_env))
        .flatten();
    if let Some(warning) = &mcp_stale {
        warnings.push(LaunchPlanWarning::LaunchEnv(warning.clone()));
    } else if serves {
        let program = if inputs.state.room_bin.is_file() {
            inputs.state.room_bin.clone()
        } else {
            inputs.rimz_bin.to_path_buf()
        };
        let only = if capabilities.len() < crate::mcp::catalog::Capability::ALL.len() {
            capabilities.as_slice()
        } else {
            &[]
        };
        reminders.mcp_server = Some((program, crate::mcp::catalog::serve_args(only)));
        if adapter.serves_mcp_from_launch_env() {
            reminders.mcp_cwd = Some(view.agent_path(inputs.cwd));
        }
        reminders.mcp_switched_off = adapter
            .rimz_server_switched_off(request.action.extra_args())
            .map(|(flag, value)| (flag.to_owned(), value.to_owned()));
    }
    let mcp_capabilities = reminders.mcp_capabilities(&request);
    if !mcp_capabilities.is_empty() {
        let wording = crate::mcp::wording::Wording::read_home();
        warnings.extend(
            wording
                .warnings_for(&mcp_capabilities)
                .map(|warning| LaunchPlanWarning::McpWording(warning.to_string())),
        );
    }
    // The served set chooses the Board writes fragment, so the prompt composes only now.
    let board = if mcp_capabilities.contains(&crate::mcp::catalog::Capability::Blackboard) {
        super::team_prompt::BoardWrites::Tools
    } else {
        super::team_prompt::BoardWrites::Shell
    };
    let composed = prompt_compose::read_system_prompt(&request.kind, &prompt_sources, board)?;
    let (composed, rewritten) = match composed {
        Some(text) => {
            let has = reminders.rimz_capabilities(&request);
            let outcome = super::launch_reminders::rewrite_prompt(&text, &has);
            warnings.extend(
                outcome
                    .unreachable
                    .into_iter()
                    .map(LaunchPlanWarning::UnreachableCapability),
            );
            (Some(outcome.text), outcome.changed)
        }
        None => (None, false),
    };
    let prompt = prompt_compose::materialize_system_prompt(
        &request.kind,
        &prompt_sources,
        composed,
        rewritten,
        inputs.runtime,
    )?;
    let system_prompt_digest = configured_system_prompt_digest(
        adapter,
        request.action.extra_args(),
        prompt.composed.as_deref(),
        inputs.cwd,
    )?;
    apply_materialized_system_prompt(&mut request, &prompt.materialized);
    reminders.system_prompt_file = prompt.materialized.hook_path.clone();
    let mut extra_env = prompt.materialized.env.clone();
    extra_env.extend(login.overrides(&clean_ambient));
    if let Some(checkout) = &request.identity.params.checkout {
        extra_env.insert(
            crate::workspace::ENV_WORKTREE_PATH.to_owned(),
            checkout.clone(),
        );
    }
    extra_env.insert(Isolation::ENV.to_owned(), isolation.to_string());
    let hidden_skills = reminders.hidden_skills(&request);
    let withheld_skills = reminders.withheld_skills(&request);
    let only_all = request.mcps.as_deref().is_some_and(|entries| {
        !entries.is_empty() && entries.iter().all(crate::config::McpName::is_all)
    });
    if request.mcps.is_some() && !only_all && !adapter.takes_mcp_servers() {
        warnings.push(LaunchPlanWarning::McpsUnsupported {
            kind: request.kind.clone(),
        });
    }
    for key in ["TMPDIR"].iter().chain(adapter.temp_dir_env_keys()) {
        extra_env.insert((*key).to_owned(), tmp.display().to_string());
    }
    // Save the TMPDIR replaced here for the children of the agent's tree that
    // outlive its call (mux servers, detached helpers).
    // Inside an agent's tree the ambient TMPDIR is already a unit, so an
    // inherited save carries forward.
    let user_tmpdir = crate::child_process::USER_TMPDIR_ENV;
    let saved = inputs
        .ambient_env
        .get(user_tmpdir)
        .or_else(|| inputs.ambient_env.get("TMPDIR"))
        .cloned()
        .unwrap_or_default();
    extra_env.insert(user_tmpdir.to_owned(), saved);
    // List the temp-root keys this launch points at its unit, so a restore
    // drops them without knowing any provider. An inherited listed key names
    // the parent's unit; unless this adapter owns it, the launch unsets it.
    let keys_env = crate::child_process::TEMP_ROOT_KEYS_ENV;
    let own_keys: std::collections::BTreeSet<&str> =
        adapter.temp_dir_env_keys().iter().copied().collect();
    let inherited_keys: Vec<String> = inputs
        .ambient_env
        .get(keys_env)
        .into_iter()
        .flat_map(|list| list.split_whitespace())
        .filter(|key| !own_keys.contains(key))
        .map(str::to_owned)
        .collect();
    extra_env.insert(
        keys_env.to_owned(),
        own_keys.into_iter().collect::<Vec<_>>().join(" "),
    );
    extra_env.insert(ENV_SHARED.to_owned(), shared.display().to_string());
    // zellij derives its socket base from TMPDIR when nothing pins it; keep
    // the endpoint the wrapper's own environment resolves.
    extra_env.insert(
        "ZELLIJ_SOCKET_DIR".to_owned(),
        crate::mux::domain::ProcessDomain::zellij_socket_base(inputs.ambient_env)
            .display()
            .to_string(),
    );
    reminders.files = Some(TempFiles {
        tmp,
        shared,
        caller,
    });
    let mut stage = launch::compile_agent_process_stage_with_extra_env(
        inputs.project_root,
        &request,
        inputs.cwd,
        inputs.rimz_bin,
        inputs.runtime,
        &extra_env,
        &reminders,
    )?;
    let process = match &mut stage {
        AgentProcessStage::Ready(process)
        | AgentProcessStage::LoginShellReentry { process, .. } => process,
    };
    if inputs.isolation == Isolation::Sandbox && !adapter.has_native_sandbox() {
        warnings.push(LaunchPlanWarning::NoSandboxFlag {
            kind: request.kind.clone(),
        });
    } else if inputs.isolation == Isolation::Sandbox
        && adapter.native_sandbox_overridden(&process.provider_argv)
    {
        warnings.push(LaunchPlanWarning::SandboxOverridden {
            kind: request.kind.clone(),
        });
    }
    let mut unset: BTreeMap<String, sandbox::EnvPin> = inherited_keys
        .into_iter()
        .filter(|key| !process.env.contains_key(key))
        .map(|key| (key, sandbox::EnvPin::Unset))
        .collect();
    unset.extend(
        inputs
            .ambient_env
            .keys()
            .filter(|key| !login_env.contains_key(*key) && !process.env.contains_key(*key))
            .map(|key| (key.clone(), sandbox::EnvPin::Unset)),
    );
    if !login.is_default() {
        for key in adapter.named_login_unset_env_keys() {
            if !process.env.contains_key(*key) {
                unset.insert((*key).to_owned(), sandbox::EnvPin::Unset);
            }
        }
    }
    for key in [
        "RIMZ_WORKFLOW_RUN",
        "RIMZ_WORKFLOW_DIR",
        "RIMZ_WORKFLOW_FILES",
        "RIMZ_WORKFLOW_SHARED",
        "RIMZ_WORKFLOW_STEP",
    ] {
        unset.insert(key.to_owned(), sandbox::EnvPin::Unset);
    }
    // A launch made for a script's step carries its pin, read from its supervised run's record.
    if let Some(pin) = request
        .run_id
        .as_ref()
        .and_then(|run| crate::store::run::load(&inputs.state.runs_dir, run).ok())
        .and_then(|record| record.workflow_step)
    {
        unset.insert(
            "RIMZ_WORKFLOW_RUN".to_owned(),
            sandbox::EnvPin::Set(pin.run.to_string()),
        );
        unset.insert(
            "RIMZ_WORKFLOW_STEP".to_owned(),
            sandbox::EnvPin::Set(format!("{}.{}", pin.step, pin.attempt)),
        );
    }
    if !unset.is_empty() {
        process.pin_env(unset);
    }
    if matches!(
        request.action,
        launch::ExecAction::Resume { .. } | launch::ExecAction::Fork { .. }
    ) && inputs.recorded_system_prompt_digest != Some(system_prompt_digest.as_str())
    {
        process.flag_changed_system_prompt();
    }
    let process = &*process;
    let mut env = login_env;
    for warning in process.env_warnings.iter().chain(&process.mcp_warnings) {
        warnings.push(LaunchPlanWarning::LaunchEnv(warning.clone()));
    }
    if process.host_skills == Some(crate::agents::skills::HostSkillPlan::Unenforced) {
        warnings.push(LaunchPlanWarning::HostSkillsUnenforced {
            kind: request.kind.clone(),
        });
    }
    for key in &process.unset {
        env.remove(key);
    }
    env.extend(process.env.clone());
    let skill_links = if inputs.bwrap.is_none() {
        adapter
            .skills_home(&env)
            .zip(crate::agents::skills::SkillChain::from_env(&env))
            .map(|(root, chain)| skill_links::plan(&root, &chain, Desired::Library))
            .transpose()?
            .filter(|plan| !plan.is_empty())
    } else {
        None
    };
    // Only a fresh launch selects the file: a resumed conversation keeps the prompt it
    // started with, and RimZ's flag stays out of every argv a resume replays.
    let agent_file = match (&agent_file_flag, &prompt.composed, &request.action) {
        (Some(flag), Some(composed), launch::ExecAction::Launch { .. }) => {
            let process = match &mut stage {
                AgentProcessStage::Ready(process)
                | AgentProcessStage::LoginShellReentry { process, .. } => process,
            };
            let server = launch::mcp_server(&reminders, &env, &process.env);
            let mcps = request.mcp_list();
            // Impossible: `agents::conformance::agent_file_matcher_comes_with_an_agent_file`
            // pins that every adapter whose matcher is AgentFile renders an agent file.
            let up_front = reminders.up_front(&request);
            let file = adapter
                .agent_file(&crate::agents::AgentFileInput {
                    profile: request.identity.params.profile.as_deref(),
                    prompt: composed,
                    reminder: &process.reminder,
                    tools: request.tools.as_deref(),
                    native_subagents: !reminders.disable_native_subagents(&request),
                    native_ask: !reminders.disable_native_ask(&request),
                    env: &env,
                    mcp: crate::agents::capabilities::McpLaunch {
                        server,
                        mcps: mcps.as_deref(),
                        granted: request.rimz_capabilities.is_some(),
                        login_env: &env,
                        rendered_tools: request.tools.as_deref(),
                        code_mode: request.identity.params.code_mode,
                        served: &reminders.mcp_served(&request),
                        always: &up_front,
                    },
                })
                .expect("an agent-file prompt matcher comes with its adapter's agent file")
                .map_err(|refusal| LaunchPlanErr::AgentFile {
                    kind: request.kind.clone(),
                    refusal,
                })?;
            process
                .provider_argv
                .extend([flag.clone(), file.name.clone()]);
            process.rebuild_argv();
            process
                .unapplied_marks
                .extend(file.unapplied.iter().cloned());
            Some(file)
        }
        _ => None,
    };
    let agent_file_maintenance = if agent_file.is_none() && !mcp_capabilities.is_empty() {
        adapter.agent_file_maintenance(&env)
    } else {
        None
    };
    let mounted_home = adapter
        .mounted_home_target(&env)
        .filter(|_| !login.is_default());
    let mounted_login_files: Vec<(PathBuf, PathBuf)> = mounted_home
        .as_deref()
        .zip(login.home())
        .filter(|_| adapter.mounts_login_files(login.shares_history()))
        .map(|(target, account)| adapter.mounted_login_binds(account, target))
        .unwrap_or_default();
    let system_ssh_config = Path::new(SYSTEM_SSH_CONFIG);
    let sandbox =
        if let (Some(bwrap), AgentProcessStage::Ready(process)) = (inputs.bwrap, &mut stage) {
            let empty_root = inputs.state.empty_dir_root();
            let in_empty_root = crate::disk::paths::is_under_root(inputs.cwd, &empty_root);
            let checkout = if in_empty_root {
                None
            } else {
                crate::worktree::discover_checkout(inputs.cwd).map_err(|error| {
                    sandbox::SandboxErr::Io {
                        path: error.path,
                        source: error.source,
                    }
                })?
            };
            let provider_home = adapter.config_home(&env).map(|path| sandbox::ProviderHome {
                target: mounted_home.clone().unwrap_or_else(|| path.clone()),
                source: path,
                file_binds: mounted_login_files.clone(),
            });
            let mut provider_home_env_keys: Vec<&str> = adapter.config_home_env_keys().to_vec();
            provider_home_env_keys.extend(adapter.shared_login_home_env_key());
            let listed = request.launch_skills(&withheld_skills);
            let plan = sandbox::plan(&sandbox::SandboxInputs {
                env: &env,
                cwd: inputs.cwd,
                project_root: inputs.project_root,
                worktree: request.worktree_path.as_deref(),
                checkout: checkout.as_deref(),
                add_dirs: &request.identity.params.add_dirs,
                tmp_dir: &unit,
                skills_dir: &inputs.state.skills_dir,
                ssh_config_file: system_ssh_config,
                ssh_config_copies_dir: &inputs.state.ssh_config_copies_dir,
                provider_home,
                provider_home_env_keys: &provider_home_env_keys,
                default_home: (!login.is_default())
                    .then(|| login.default_home(&clean_ambient))
                    .flatten(),
                skills: sandbox::SkillInputs {
                    kind: request.kind.as_str(),
                    home: adapter.skills_home(&env),
                    manual: adapter.manual_skill(),
                    withheld: &withheld_skills,
                    callable: listed.as_deref(),
                    grant: request.skill_grant(),
                },
                host_mnt_ns: inputs.host_mnt_ns,
                host_relay: inputs.host_relay,
            })?;
            if let Some((folder, skills)) = &plan.ungoverned {
                warnings.push(LaunchPlanWarning::ProjectSkillsUngoverned {
                    kind: request.kind.clone(),
                    folder: folder.clone(),
                    skills: skills.clone(),
                });
            }
            process.pin_env(plan.pins.clone());
            let cwd = view.agent_path(inputs.cwd);
            process.argv = sandbox::bwrap_argv(bwrap, &plan.plan, &cwd, &process.argv);
            Some(plan)
        } else {
            None
        };
    let account_view = if inputs.bwrap.is_none()
        && let (Some(target), Some(source), AgentProcessStage::Ready(process)) =
            (mounted_home, login.home(), &mut stage)
    {
        let bwrap = sandbox::preflight(Isolation::Scoped)
            .map_err(|error| LaunchPlanErr::AccountMount {
                login: login.key().to_string(),
                reason: error.required_mount_reason(),
            })?
            .expect("a scoped preflight answers with bwrap or an error");
        let view = sandbox::plan_account_view(&sandbox::AccountViewInputs {
            account_dir: source,
            target: &target,
            file_binds: &mounted_login_files,
            ssh_config_file: system_ssh_config,
            ssh_config_copies_dir: &inputs.state.ssh_config_copies_dir,
        })?;
        process.argv = sandbox::bwrap_argv(&bwrap, &view.plan, inputs.cwd, &process.argv);
        Some(view)
    } else {
        None
    };
    if cfg!(target_os = "linux")
        && inputs.hibernate
        && let AgentProcessStage::Ready(process) = &mut stage
    {
        process.argv = super::hibernate::scope_argv(
            &inputs.state.workspace_id,
            request.kind.as_str(),
            &process.argv,
        );
    }
    let rimz_reach = reminders.capability_lines(&request);
    Ok(LaunchPlan {
        system_prompt_digest,
        request,
        cwd: inputs.cwd.to_path_buf(),
        login,
        prompt,
        reminder_channel: adapter
            .append_system_text_channel()
            .filter(|channel| *channel != SystemTextChannel::AgentFile || agent_file.is_some()),
        agent_file,
        agent_file_maintenance,
        stage,
        sandbox,
        account_view,
        skill_links,
        mcp_capabilities,
        mcp_switched_off: reminders.mcp_switched_off.clone(),
        mcp_stale,
        withheld_skills,
        hidden_skills,
        rimz_reach,
        warnings,
        temp_owner,
        runtime: inputs.runtime.clone(),
        state: inputs.state.clone(),
    })
}

pub fn apply(plan: &LaunchPlan) -> Result<Option<SkillLinkOutcome>, LaunchPlanErr> {
    plan.runtime.ensure_runtime_dirs()?;
    if let Some((path, settings, _)) = &plan.process().settings_artifact {
        crate::disk::paths::ensure_private_runtime_dir(&plan.runtime.prompt_dir())?;
        crate::disk::atomic::write_private_temp_then_rename(path, settings)
            .map_err(launch::ExecWireErr::PromptWrite)?;
    }
    prompt_compose::apply_system_prompt(&plan.prompt)?;
    if let Some(file) = &plan.agent_file {
        crate::agents::publish_agent_file(file).map_err(LaunchPlanErr::AgentFileWrite)?;
    } else if let Some(maintenance) = &plan.agent_file_maintenance {
        maintenance.apply();
    }
    refresh_consensus_copy(plan);
    if let AgentProcessStage::LoginShellReentry {
        prompt_artifacts, ..
    } = &plan.stage
    {
        for artifact in prompt_artifacts {
            launch::write_prompt_artifact(artifact)?;
        }
    }
    plan.state.ensure_temp_unit(plan.temp_owner.as_deref())?;
    if let Some(sandbox) = &plan.sandbox {
        sandbox::apply(sandbox)?;
    } else if let Some(view) = &plan.account_view {
        sandbox::apply_account_view(view)?;
    }
    plan.skill_links
        .as_ref()
        .map(skill_links::apply)
        .transpose()
        .map_err(Into::into)
}

/// Keep the inspection copies current across upgrades without waiting for the
/// next `rimz setup`. The launch composes from the embedded text and never
/// reads a copy, so a failed refresh is enrichment lost, never a refusal.
fn refresh_consensus_copy(plan: &LaunchPlan) {
    if plan.prompt.sources.team_prompt.is_none() {
        return;
    }
    if let Err(error) =
        super::team_prompt::publish_consensus_copy(&crate::disk::paths::agents_home())
    {
        tracing::debug!(%error, "team consensus copy refresh skipped");
    }
}

fn reminders(
    request: &ExecRequest,
    effective: Option<&LaunchAgents>,
    agents: Option<&crate::store::runtime::AuditRows>,
) -> (LaunchReminders, Vec<LaunchPlanWarning>) {
    let Some(effective) = effective else {
        return (
            LaunchReminders::default(),
            vec![LaunchPlanWarning::DefaultReminders],
        );
    };
    let params = &request.identity.params;
    let scope = ProfileScope::for_launch(params.profile_scope, request.subagent);
    let lsp_configured = !effective.lsp_servers.is_empty();
    let model = crate::config::effective::resolve_seat_setting(
        params.profile.as_deref(),
        Some(request.kind.as_str()),
        scope,
        &effective.profiles,
        &effective.subagent_profiles,
        |profile| profile.model_reminder,
    )
    .unwrap_or(true);
    let first_in_chain = |pick: fn(&crate::config::Profile) -> Option<bool>| {
        crate::config::effective::resolve_seat_setting(
            params.profile.as_deref(),
            Some(request.kind.as_str()),
            scope,
            &effective.profiles,
            &effective.subagent_profiles,
            pick,
        )
    };
    // The launch's harness base decides; a launch with no row in its chain has none.
    let built_in_base =
        first_in_chain(|profile| profile.kind_base.then_some(profile.built_in_base))
            .unwrap_or_else(|| first_in_chain(|_| Some(false)).is_none());
    if request.subagent {
        return (
            LaunchReminders {
                model,
                lsp_configured,
                built_in_base,
                ..LaunchReminders::default()
            },
            Vec::new(),
        );
    }
    let subagent_catalog = Some(super::subagent_policy::catalog(
        params.profile.as_deref(),
        Some(request.kind.as_str()),
        scope,
        &effective.profiles,
        &effective.subagent_profiles,
        |key| effective.has_profile_failure(key),
        |workflow| effective.is_repo_workflow(workflow),
    ));
    let mut warnings = Vec::new();
    let teams = seat_teams(request, effective, agents);
    let team = request.identity.params.team.as_deref().and_then(|name| {
        let team = teams.0.get(name).cloned();
        if team.is_none() {
            warnings.push(LaunchPlanWarning::MissingTeam(name.to_owned()));
        }
        team.map(TeamReminder::new)
    });
    let reminders = LaunchReminders {
        model,
        lsp_configured,
        subagent_catalog,
        built_in_base,
        team,
        ..LaunchReminders::default()
    };
    (reminders, warnings)
}

/// One warning per RimZ capability the launch leaves to the provider's own tool
/// (`ExecRequest::yields_to_native`) where its blanket grant would otherwise reach it
/// (`LaunchReminders::reached_past_native`, with `serves` saying RimZ's server is on for the
/// kind): in the words of the definition, or the bare launch's harness base, whose own lists
/// settled it, else in the shape the request carries. A launched subagent keeps no native
/// delegation, so none warns.
fn native_tool_warnings(
    request: &ExecRequest,
    effective: Option<&LaunchAgents>,
    reminders: &LaunchReminders,
    serves: bool,
) -> Vec<LaunchPlanWarning> {
    let Some(effective) = effective.filter(|_| !request.subagent) else {
        return Vec::new();
    };
    let params = &request.identity.params;
    // The first row of the chain with a definition, or else its harness base.
    let (source, base_wins) = crate::config::effective::resolve_seat_setting(
        params.profile.as_deref(),
        Some(request.kind.as_str()),
        ProfileScope::for_launch(params.profile_scope, request.subagent),
        &effective.profiles,
        &effective.subagent_profiles,
        |profile| match &profile.definition {
            Some(source) => Some((Some(source.clone()), Vec::new())),
            None => profile
                .kind_base
                .then(|| (None, profile.base_native_wins.clone())),
        },
    )
    .unwrap_or_default();
    let wins = source.as_ref().map_or(
        base_wins,
        crate::config::definitions::DefinitionSource::native_wins,
    );
    let source = source.as_ref();
    let denied = reminders.denied_capabilities(request);
    crate::mcp::catalog::Capability::ALL
        .into_iter()
        .filter(|capability| {
            !denied.contains(capability)
                && request.yields_to_native(*capability)
                && reminders.reached_past_native(request, *capability, serves)
        })
        .map(|capability| {
            let written = wins.iter().find(|win| win.capability == capability);
            let message = written.map_or_else(
                || {
                    crate::config::definitions::launch_warning(
                        request.kind.as_str(),
                        capability,
                        &blanket_source(request),
                        source.map(|source| (source.path(), source.chain())),
                        source.and_then(|source| source.base_path(request.kind.as_str())),
                    )
                },
                |win| win.message.clone(),
            );
            LaunchPlanWarning::NativeToolWins(message)
        })
        .collect()
}

/// The blanket grant a launch reaches its RimZ capabilities through, as a warning names it: the
/// `*` or `rimz` entry of its `mcps`, or RimZ's default with no `mcps`.
fn blanket_source(request: &ExecRequest) -> String {
    request
        .mcps
        .iter()
        .flatten()
        .find(|entry| entry.serves_every_capability())
        .map_or_else(
            || "RimZ's default (no `mcps`)".to_owned(),
            |entry| format!("`{entry}` in `mcps:`"),
        )
}

/// Lowercase hex SHA-256 of the configured system-prompt inputs: the composed
/// replacement prompt and the adapter's native prompt text or file contents in
/// the launch's extra args. RimZ's per-launch reminder is merged later and so
/// never reaches it.
fn configured_system_prompt_digest(
    adapter: &crate::agents::AgentDefinition,
    extra_args: &[String],
    composed: Option<&str>,
    cwd: &Path,
) -> Result<String, prompt_compose::PromptComposeErr> {
    let mut configured_args = extra_args.to_vec();
    if composed.is_some()
        && let Some(matcher) = adapter
            .spec()
            .launch
            .preset_arg_matcher(crate::agents::PresetField::SystemPromptFile)
    {
        matcher.remove_occurrences(&mut configured_args);
    }
    let mut native_prompts = Vec::new();
    for matcher in adapter.system_prompt_arg_matchers() {
        let mut values = Vec::new();
        for occurrence in matcher.occurrences(&configured_args) {
            let value = if matches!(matcher, crate::agents::PresetArgMatcher::Flag(_)) {
                let path = cwd.join(&occurrence.value);
                std::fs::read_to_string(&path)
                    .map_err(|source| prompt_compose::PromptComposeErr::Read { path, source })?
            } else {
                occurrence.value
            };
            values.push(value);
        }
        native_prompts.push(values);
    }
    // Options, strings, and vectors serialize without fallible map keys or custom serializers.
    let configured_prompt = serde_json::to_vec(&(composed, native_prompts))
        .expect("configured prompt inputs are JSON-serializable");
    Ok(hex::encode(Sha256::digest(configured_prompt)))
}

fn apply_materialized_system_prompt(
    request: &mut ExecRequest,
    materialized: &MaterializedSystemPrompt,
) {
    if !materialized.args.is_empty() {
        let matcher = crate::agents::find_definition(request.kind.as_str())
            .and_then(|adapter| {
                adapter
                    .spec()
                    .launch
                    .preset_arg_matcher(crate::agents::PresetField::SystemPromptFile)
            })
            .expect("materialized prompt args require a validated prompt matcher");
        matcher.remove_occurrences(request.action.extra_args_mut());
    }
    request
        .action
        .extra_args_mut()
        .extend(materialized.args.iter().cloned());
}

#[cfg(test)]
mod tests;

#[cfg(feature = "testkit")]
pub mod testkit {
    /// Assert the consumer's compiled home with a different room default.
    pub fn assert_claude_stamped_home(
        request: &super::ExecRequest,
        root: &std::path::Path,
        expected: Option<&str>,
    ) {
        use super::*;
        let mut machine = crate::config::MachineConfig::default();
        for name in ["work", "personal", "spare"] {
            machine
                .accounts
                .named_mut(&crate::ids::AgentKind::new_unchecked("claude"))
                .unwrap()
                .insert(
                    name.parse().unwrap(),
                    crate::config::NamedAccount {
                        home: Some(root.join(name)),
                        ..Default::default()
                    },
                );
        }
        let workspace = crate::WorkspaceResolver::resolve_under(root, None, root).unwrap();
        let state = StatePaths::under(workspace.workspace_id.clone(), root).unwrap();
        state.ensure_dirs().unwrap();
        let runtime = RuntimePaths::under(workspace.workspace_id.clone(), root).unwrap();
        let record = crate::workspace::record::WorkspaceRecord {
            pins: [(
                crate::ids::AgentKind::new_unchecked("claude"),
                "spare".parse().unwrap(),
            )]
            .into(),
            ..crate::workspace::record::WorkspaceRecord::from_resolved(&workspace)
        };
        crate::workspace::record::write(&state, &record).unwrap();
        let effective = crate::config::effective::load_with_roots(&machine, root, root).unwrap();
        let mut request = request.clone();
        request.identity.params.isolation = Some(crate::config::Isolation::Host);
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: root,
            project_root: root,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        assert_eq!(plan.login.name().as_str(), expected.unwrap_or("default"));
        assert_eq!(
            plan.process()
                .env
                .get("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from),
            expected.map(|name| root.join(name))
        );
    }
}
