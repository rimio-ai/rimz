//! Read-only dynamic shell-completion candidates.

use std::path::PathBuf;
use std::sync::Arc;

use clap::builder::StyledStr;
use clap_complete::CompletionCandidate;

use rimz::agents::AgentState;
use rimz::config::MachineConfig;
use rimz::workspace::{ResolvedWorkspace, WorkspaceResolver};
use rimz::{RuntimePaths, StatePaths, Store};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CompleterId {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "palette-commands consumes this")
    )]
    Handles,
    MessageTargets,
    QueuedMessageIds,
    AllMessageIds,
    LoopTasks,
    AgentSpecs,
    SubagentProfiles,
    TeamNames,
    AgentRefs,
    PaneTargets,
    Worktrees,
    Channels,
    ScopeNames,
    TranscriptTargets,
    RemoteAliases,
    Sessions,
    FilterTerms,
    ConfigKeys,
    MuxNames,
    Marks,
}

impl CompleterId {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Handles | Self::MessageTargets | Self::AgentRefs => "agents",
            Self::QueuedMessageIds | Self::AllMessageIds => "messages",
            Self::LoopTasks => "tasks",
            Self::AgentSpecs => "specs",
            Self::SubagentProfiles => "profiles",
            Self::TeamNames => "teams",
            Self::PaneTargets => "panes",
            Self::Worktrees => "worktrees",
            Self::Channels => "channels",
            Self::ScopeNames => "scopes",
            Self::TranscriptTargets => "targets",
            Self::RemoteAliases => "remotes",
            Self::Sessions => "sessions",
            Self::FilterTerms => "filters",
            Self::ConfigKeys => "config keys",
            Self::MuxNames => "backends",
            Self::Marks => "marks",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) value: String,
    pub(crate) help: Option<String>,
    pub(crate) hidden: bool,
}

impl Candidate {
    fn new(value: impl Into<String>, help: Option<String>) -> Self {
        Self {
            value: value.into(),
            help,
            hidden: false,
        }
    }

    fn with_help(value: impl Into<String>, help: impl Into<String>) -> Self {
        Self::new(value, Some(help.into()))
    }

    fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    fn into_clap(self) -> CompletionCandidate {
        let mut candidate = CompletionCandidate::new(self.value);
        if let Some(help) = self.help {
            candidate = candidate.help(Some(StyledStr::from(help)));
        }
        if self.hidden {
            candidate = candidate.hide(true);
        }
        candidate
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CompletionErr {
    #[error("no active room context")]
    NoRoom,
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

pub(crate) struct RoomContext {
    pub(crate) workspace: ResolvedWorkspace,
    pub(crate) store: Store,
    pub(crate) snapshot: rimz::store::snapshot::SidebarSnapshot,
}

#[derive(Default)]
pub(crate) struct CompletionCtx {
    pub(crate) room: Option<RoomContext>,
    pub(crate) project_root: Option<PathBuf>,
    pub(crate) machine: Option<Arc<MachineConfig>>,
    pub(crate) current: String,
}

impl CompletionCtx {
    pub(crate) fn for_room(
        workspace: ResolvedWorkspace,
        paths: StatePaths,
        runtime: RuntimePaths,
    ) -> Result<Self, CompletionErr> {
        let project_root = workspace.project_root.clone();
        let room = open_room_context(workspace, paths, runtime)?;
        Ok(Self {
            room: Some(room),
            project_root: Some(project_root),
            machine: None,
            current: String::new(),
        })
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "palette-commands consumes this")
    )]
    pub(crate) fn with_machine(mut self, machine: Arc<MachineConfig>) -> Self {
        self.machine = Some(machine);
        self
    }

    pub(crate) fn with_project_root(mut self, project_root: PathBuf) -> Self {
        self.project_root = Some(project_root);
        self
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "palette-commands consumes this")
    )]
    pub(crate) fn with_current(mut self, current: impl Into<String>) -> Self {
        self.current = current.into();
        self
    }
}

const ARG_COMPLETERS: &[(&[&str], &str, CompleterId)] = &[
    (&[], "mux", CompleterId::MuxNames),
    (&["attach"], "workspace", CompleterId::Sessions),
    (&["agents"], "spec", CompleterId::AgentSpecs),
    (&["agents"], "worktree", CompleterId::Worktrees),
    (&["agents"], "channel", CompleterId::Channels),
    (&["agents", "launch"], "spec", CompleterId::AgentSpecs),
    (&["agents", "launch"], "worktree", CompleterId::Worktrees),
    (&["agents", "launch"], "channel", CompleterId::Channels),
    (&["agents", "list"], "scope", CompleterId::ScopeNames),
    (&["agents", "list"], "worktree", CompleterId::Worktrees),
    (&["agents", "list"], "filters", CompleterId::FilterTerms),
    (&["agents", "show"], "reference", CompleterId::AgentRefs),
    (&["agents", "logs"], "reference", CompleterId::AgentRefs),
    (&["agents", "attribution"], "scope", CompleterId::ScopeNames),
    (&["agents", "top"], "worktree", CompleterId::ScopeNames),
    (&["agents", "focus"], "reference", CompleterId::AgentRefs),
    (&["agents", "wait"], "references", CompleterId::AgentRefs),
    (&["agents", "wait"], "filters", CompleterId::FilterTerms),
    (&["agents", "stop"], "reference", CompleterId::AgentRefs),
    (&["agents", "stop"], "filters", CompleterId::FilterTerms),
    (&["agents", "restart"], "reference", CompleterId::AgentRefs),
    (&["agents", "restart"], "filters", CompleterId::FilterTerms),
    (&["agents", "compact"], "reference", CompleterId::AgentRefs),
    (&["agents", "resume"], "scope", CompleterId::ScopeNames),
    (&["agents", "resume"], "worktree", CompleterId::Worktrees),
    (&["agents", "fork"], "reference", CompleterId::AgentRefs),
    (
        &["agents", "hibernate"],
        "reference",
        CompleterId::AgentRefs,
    ),
    (&["agents", "refresh"], "filters", CompleterId::FilterTerms),
    (&["agents", "mark"], "mark", CompleterId::Marks),
    (&["agents", "mark"], "filters", CompleterId::FilterTerms),
    (&["subagents"], "profile", CompleterId::SubagentProfiles),
    (
        &["subagents", "launch"],
        "profile",
        CompleterId::SubagentProfiles,
    ),
    (&["subagents", "list"], "filters", CompleterId::FilterTerms),
    (&["teams"], "name", CompleterId::TeamNames),
    (&["teams"], "worktree", CompleterId::Worktrees),
    (&["teams"], "channel", CompleterId::Channels),
    (&["teams", "launch"], "name", CompleterId::TeamNames),
    (&["teams", "launch"], "worktree", CompleterId::Worktrees),
    (&["teams", "launch"], "channel", CompleterId::Channels),
    (&["teams", "show"], "name", CompleterId::TeamNames),
    (&["teams", "show"], "worktree", CompleterId::Worktrees),
    (&["teams", "resume"], "name", CompleterId::TeamNames),
    (&["teams", "resume"], "worktree", CompleterId::Worktrees),
    (&["teams", "stop"], "name", CompleterId::TeamNames),
    (&["teams", "stop"], "worktree", CompleterId::Worktrees),
    (&["teams", "focus"], "name", CompleterId::TeamNames),
    (&["teams", "focus"], "worktree", CompleterId::Worktrees),
    (&["teams", "restart"], "name", CompleterId::TeamNames),
    (&["teams", "restart"], "worktree", CompleterId::Worktrees),
    (&["teams", "flip"], "team", CompleterId::TeamNames),
    (&["teams", "wait"], "references", CompleterId::TeamNames),
    (&["teams", "wait"], "worktree", CompleterId::Worktrees),
    (&["message"], "target", CompleterId::MessageTargets),
    (&["message"], "filters", CompleterId::FilterTerms),
    (&["message", "list"], "channel", CompleterId::Channels),
    (&["message", "list"], "target", CompleterId::MessageTargets),
    (
        &["message", "show"],
        "message_id",
        CompleterId::AllMessageIds,
    ),
    (
        &["message", "edit"],
        "message_id",
        CompleterId::QueuedMessageIds,
    ),
    (
        &["message", "steer"],
        "message_id",
        CompleterId::QueuedMessageIds,
    ),
    (
        &["message", "interrupt"],
        "message_id",
        CompleterId::QueuedMessageIds,
    ),
    (
        &["message", "requeue"],
        "message_id",
        CompleterId::AllMessageIds,
    ),
    (
        &["message", "cancel"],
        "message_ids",
        CompleterId::QueuedMessageIds,
    ),
    (&["message", "clear"], "target", CompleterId::MessageTargets),
    (&["message", "clear"], "worktree", CompleterId::Worktrees),
    (&["message", "clear"], "channel", CompleterId::Channels),
    (&["transcript"], "target", CompleterId::TranscriptTargets),
    (&["transcript"], "worktree", CompleterId::Worktrees),
    (&["pane", "capture"], "target", CompleterId::PaneTargets),
    (&["pane", "send"], "target", CompleterId::PaneTargets),
    (&["pane", "focus"], "target", CompleterId::PaneTargets),
    (&["worktree", "cd"], "name", CompleterId::Worktrees),
    (&["worktree", "path"], "name", CompleterId::Worktrees),
    (&["worktree", "merge"], "name", CompleterId::Worktrees),
    (&["worktree", "remove"], "name", CompleterId::Worktrees),
    (
        &["remote", "connect"],
        "alias_or_target",
        CompleterId::RemoteAliases,
    ),
    (&["remote", "update"], "name", CompleterId::RemoteAliases),
    (
        &["remote", "setup"],
        "alias_or_host",
        CompleterId::RemoteAliases,
    ),
    (&["remote", "rm"], "name", CompleterId::RemoteAliases),
    (&["remote", "rename"], "old", CompleterId::RemoteAliases),
    (&["loop", "remove"], "names", CompleterId::LoopTasks),
    (&["loop", "rename"], "name", CompleterId::LoopTasks),
    (&["loop", "pause"], "name", CompleterId::LoopTasks),
    (&["loop", "enable"], "names", CompleterId::LoopTasks),
    (&["loop", "disable"], "names", CompleterId::LoopTasks),
    (&["loop", "stop"], "name", CompleterId::LoopTasks),
    (&["loop", "show"], "name", CompleterId::LoopTasks),
    (&["loop", "logs"], "name", CompleterId::LoopTasks),
    (&["loop", "fire"], "name", CompleterId::LoopTasks),
    (&["config", "get"], "key", CompleterId::ConfigKeys),
    (&["config", "set"], "key", CompleterId::ConfigKeys),
    (&["config", "unset"], "key", CompleterId::ConfigKeys),
];

pub(crate) fn completer_for_arg(command_path: &[&str], arg_id: &str) -> Option<CompleterId> {
    ARG_COMPLETERS
        .iter()
        .find(|&&(path, id, _)| path == command_path && id == arg_id)
        .map(|&(_, _, completer)| completer)
}

pub(crate) fn candidates(
    id: CompleterId,
    ctx: &CompletionCtx,
) -> Result<Vec<Candidate>, CompletionErr> {
    match id {
        CompleterId::Handles | CompleterId::MessageTargets => {
            let room = require_room(ctx)?;
            Ok(handles_from_agents(
                &room.snapshot.agents,
                room.snapshot.now,
            ))
        }
        CompleterId::QueuedMessageIds => queued_message_ids_from(require_room(ctx)?),
        CompleterId::AllMessageIds => all_message_ids_from(require_room(ctx)?, false),
        CompleterId::LoopTasks => loop_tasks_from(ctx),
        CompleterId::AgentSpecs => Ok(agent_specs_from(resolve_machine_config(ctx)?.as_ref())),
        CompleterId::SubagentProfiles => Ok(subagent_profiles_from(
            resolve_machine_config(ctx)?.as_ref(),
        )),
        CompleterId::TeamNames => Ok(team_names_from(resolve_machine_config(ctx)?.as_ref())),
        CompleterId::AgentRefs => agent_refs_from(require_room(ctx)?, false),
        CompleterId::PaneTargets => Ok(pane_targets_from(require_room(ctx)?)),
        CompleterId::Worktrees => {
            let root = ctx
                .room
                .as_ref()
                .map(|room| room.workspace.project_root.as_path())
                .or(ctx.project_root.as_deref())
                .ok_or(CompletionErr::NoRoom)?;
            let worktrees = rimz::worktree::discover_owned(root).map_err(anyhow::Error::from)?;
            Ok(worktree_candidates(&worktrees))
        }
        CompleterId::Channels => {
            let room = require_room(ctx)?;
            let worktrees = discover_owned_lenient_not_repo(&room.workspace.project_root)?;
            Ok(launch_channels(&room.snapshot.agents, &worktrees))
        }
        CompleterId::ScopeNames => {
            let room = require_room(ctx)?;
            let worktrees = discover_owned_lenient_not_repo(&room.workspace.project_root)?;
            Ok(scope_candidates(&room.snapshot.agents, &worktrees))
        }
        CompleterId::TranscriptTargets => Ok(transcript_targets_from(require_room(ctx)?)),
        CompleterId::RemoteAliases => remote_aliases_result(),
        CompleterId::Sessions => sessions_result(),
        CompleterId::FilterTerms => Ok(filter_terms_candidates(&ctx.current)),
        CompleterId::ConfigKeys => config_keys_from(resolve_machine_config(ctx)?.as_ref()),
        CompleterId::MuxNames => Ok(mux_name_candidates()),
        CompleterId::Marks => Ok(mark_name_candidates()),
    }
}

fn require_room(ctx: &CompletionCtx) -> Result<&RoomContext, CompletionErr> {
    ctx.room.as_ref().ok_or(CompletionErr::NoRoom)
}

fn resolve_machine_config(ctx: &CompletionCtx) -> Result<Arc<MachineConfig>, CompletionErr> {
    if let Some(machine) = &ctx.machine {
        return Ok(Arc::clone(machine));
    }
    MachineConfig::load()
        .map(Arc::new)
        .map_err(|err| CompletionErr::Failed(err.into()))
}

fn to_clap(candidates: Vec<Candidate>) -> Vec<CompletionCandidate> {
    candidates.into_iter().map(Candidate::into_clap).collect()
}

fn room_context() -> Option<RoomContext> {
    let workspace = WorkspaceResolver::resolve_participant(".", None).ok()?;
    let paths = StatePaths::for_project_root(&workspace.project_root).ok()?;
    rimz::workspace::record::read(&paths.workspace_record).ok()?;
    let runtime = RuntimePaths::for_project_root(&workspace.project_root).ok()?;
    room_context_from(workspace, paths, runtime)
}

fn open_room_context(
    workspace: ResolvedWorkspace,
    paths: StatePaths,
    runtime: RuntimePaths,
) -> Result<RoomContext, CompletionErr> {
    if rimz::workspace::record::read_optional(&paths.workspace_record)
        .map_err(anyhow::Error::from)?
        .is_none()
    {
        return Err(CompletionErr::NoRoom);
    }
    let store = Store::open_existing(paths, runtime.clone()).ok_or(CompletionErr::NoRoom)?;
    let snapshot = rimz::sidebar::consumer::reap_cached_daemon_sessions(
        store.snapshot_cached().map_err(anyhow::Error::from)?,
        &runtime,
        &workspace.session_name,
    );
    Ok(RoomContext {
        workspace,
        store,
        snapshot,
    })
}

fn room_context_from(
    workspace: ResolvedWorkspace,
    paths: StatePaths,
    runtime: RuntimePaths,
) -> Option<RoomContext> {
    open_room_context(workspace, paths, runtime).ok()
}

pub(crate) fn handles() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(handles_from_agents(
        &context.snapshot.agents,
        context.snapshot.now,
    ))
}

fn handles_from_agents(agents: &[AgentState], now: jiff::Timestamp) -> Vec<Candidate> {
    let peers: Vec<_> = agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .collect();
    let unqualified: Vec<_> = peers
        .iter()
        .map(|agent| rimz::address::agent_handle(agent, &peers, false))
        .collect();
    let mut candidates: Vec<_> = peers
        .iter()
        .zip(&unqualified)
        .map(|(agent, base)| {
            let collides = unqualified.iter().filter(|handle| *handle == base).count() > 1;
            Candidate::with_help(
                if collides {
                    rimz::address::agent_handle(agent, &peers, true)
                } else {
                    base.clone()
                },
                format!("{} · {}", agent.kind, agent.effective_status(now).as_str()),
            )
        })
        .collect();
    let cohorts = rimz::address::team_cohorts(peers.iter().copied());
    match cohorts.as_slice() {
        [] => {}
        [only] => {
            candidates.push(Candidate::with_help(
                "@leader",
                format!("team leader · {}", only.instance),
            ));
        }
        many => {
            candidates.push(Candidate::with_help(
                "@leader",
                "team leader in current lane",
            ));
            for cohort in many {
                if let Some(handle) = cohort.unique_leader_address(many) {
                    candidates.push(Candidate::with_help(
                        handle,
                        format!("team leader · {}", cohort.instance),
                    ));
                }
            }
        }
    }
    candidates.push(Candidate::with_help("@all", "every live agent"));
    candidates
}

pub(crate) fn message_targets() -> Vec<CompletionCandidate> {
    handles()
}

fn queued_message_ids_from(context: &RoomContext) -> Result<Vec<Candidate>, CompletionErr> {
    let pending = context
        .store
        .list_pending_messages()
        .map_err(anyhow::Error::from)?;
    Ok(pending
        .into_iter()
        .map(|message| {
            Candidate::with_help(
                message.message_id.to_string(),
                format!(
                    "{} · {}",
                    message_target(&message),
                    text_snippet(&message.text)
                ),
            )
        })
        .collect())
}

pub(crate) fn queued_message_ids() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(queued_message_ids_from(&context).unwrap_or_default())
}

fn all_message_ids_from(
    context: &RoomContext,
    lenient: bool,
) -> Result<Vec<Candidate>, CompletionErr> {
    let mut messages = match context.store.list_messages() {
        Ok(messages) => messages,
        Err(_) if lenient => Vec::new(),
        Err(err) => return Err(anyhow::Error::from(err).into()),
    };
    let history = match context.store.list_message_history() {
        Ok(history) => history,
        Err(_) if lenient => Vec::new(),
        Err(err) => return Err(anyhow::Error::from(err).into()),
    };
    messages.extend(history);
    messages.sort_by_key(|message| message.message_id.to_string());
    messages.dedup_by(|left, right| left.message_id == right.message_id);
    Ok(messages
        .into_iter()
        .map(|message| {
            Candidate::with_help(
                message.message_id.to_string(),
                format!("{} · {}", message_target(&message), message.status),
            )
        })
        .collect())
}

pub(crate) fn all_message_ids() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(all_message_ids_from(&context, true).unwrap_or_default())
}

fn message_target(message: &rimz::store::message::MessageRecord) -> String {
    message
        .address
        .clone()
        .or_else(|| message.agent_name.as_ref().map(|name| format!("@{name}")))
        .unwrap_or_else(|| format!("@{}", message.kind))
}

fn text_snippet(text: &str) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let snippet: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() {
        format!("{snippet}...")
    } else {
        snippet
    }
}

fn loop_task_candidates(catalog: &rimz::harness::schedule::catalog::TaskCatalog) -> Vec<Candidate> {
    catalog
        .visible()
        .iter()
        .map(|(name, task)| {
            let help = task
                .trigger()
                .as_ref()
                .map(|schedule| schedule.describe())
                .unwrap_or_else(|error| format!("invalid: {error}"));
            Candidate::with_help(name, help)
        })
        .collect()
}

fn loop_tasks_from(ctx: &CompletionCtx) -> Result<Vec<Candidate>, CompletionErr> {
    let project_root = ctx.project_root.as_deref().or_else(|| {
        ctx.room
            .as_ref()
            .map(|room| room.workspace.project_root.as_path())
    });
    let catalog = rimz::harness::schedule::catalog::TaskCatalog::load(project_root)?;
    Ok(loop_task_candidates(&catalog))
}

pub(crate) fn loop_tasks() -> Vec<CompletionCandidate> {
    let project_root = WorkspaceResolver::resolve(".", None)
        .ok()
        .map(|workspace| workspace.project_root);
    let catalog =
        rimz::harness::schedule::catalog::TaskCatalog::load_lenient(project_root.as_deref());
    to_clap(loop_task_candidates(&catalog))
}

pub(crate) fn agent_specs() -> Vec<CompletionCandidate> {
    to_clap(agent_specs_from(&MachineConfig::load_lenient()))
}

pub(crate) fn subagent_profiles() -> Vec<CompletionCandidate> {
    to_clap(subagent_profiles_from(&MachineConfig::load_lenient()))
}

fn subagent_profiles_from(config: &MachineConfig) -> Vec<Candidate> {
    launch_specs_from(config, &config.subagents.profiles, false)
}

pub(crate) fn team_names() -> Vec<CompletionCandidate> {
    to_clap(team_names_from(&MachineConfig::load_lenient()))
}

fn team_names_from(config: &MachineConfig) -> Vec<Candidate> {
    config
        .agents
        .teams
        .0
        .keys()
        .map(|name| Candidate::with_help(name, "team"))
        .collect()
}

fn agent_specs_from(config: &MachineConfig) -> Vec<Candidate> {
    launch_specs_from(config, &config.agents.profiles, true)
}

fn launch_specs_from(
    config: &MachineConfig,
    profiles: &rimz::config::ProfilesConfig,
    include_commands: bool,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let mut suffix_bases = Vec::new();
    for name in rimz::agents::runtime_names() {
        candidates.push(Candidate::with_help(name, "agent runtime"));
    }
    for kind in rimz::agents::known_kinds() {
        suffix_bases.push(kind.to_owned());
    }
    for (name, profile) in profiles.nameable() {
        let label = if !profile.agent.is_empty() {
            format!("profile · {}", profile.agent)
        } else if profile.inherit_model {
            format!("profile · {}", rimz::config::INHERIT_MODEL)
        } else {
            "profile".to_owned()
        };
        candidates.push(Candidate::with_help(name, label));
        suffix_bases.push(name.clone());
    }
    if include_commands {
        candidates.extend(
            config
                .agents
                .commands
                .0
                .keys()
                .map(|name| Candidate::with_help(name, "launch command")),
        );
    }
    for (team_name, team) in &config.agents.teams.0 {
        candidates.push(Candidate::with_help(team_name, "team"));
        candidates.extend(team.roles.iter().map(|role| {
            Candidate::with_help(
                format!("{team_name}.{}", role.role),
                format!("team role · {}", role.profile),
            )
        }));
    }
    for base in suffix_bases {
        for mode in ["auto", "auto-approve", "ask", "plan", "yolo"] {
            candidates
                .push(Candidate::with_help(format!("{base}-{mode}"), "permission mode").hidden());
        }
    }
    candidates
}

fn agent_refs_from(context: &RoomContext, lenient: bool) -> Result<Vec<Candidate>, CompletionErr> {
    let mut candidates = handles_from_agents(&context.snapshot.agents, context.snapshot.now);
    let runs = match rimz::harness::run::list(context.store.paths()) {
        Ok(runs) => runs,
        Err(_) if lenient => Vec::new(),
        Err(err) => return Err(anyhow::Error::from(err).into()),
    };
    candidates.extend(runs.into_iter().filter_map(|run| {
        let name = run.agent_name?;
        Some(Candidate::with_help(
            name,
            format!("run · {:?}", run.status).to_lowercase(),
        ))
    }));
    Ok(candidates)
}

pub(crate) fn agent_refs() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(agent_refs_from(&context, true).unwrap_or_default())
}

fn pane_targets_from(context: &RoomContext) -> Vec<Candidate> {
    let mut candidates = vec![Candidate::with_help("sidebar", "RimZ sidebar pane")];
    candidates.extend(handles_from_agents(
        &context.snapshot.agents,
        context.snapshot.now,
    ));
    if let Some(frame) = rimz::sidebar::cache::read_snapshot_cache(
        &context.store.runtime_paths().pane_frame_path(),
        &context.workspace.session_name,
    ) {
        candidates.extend(
            frame
                .to_pane_refs()
                .into_iter()
                .map(|pane| Candidate::new(pane.pane_id.to_string(), None)),
        );
    }
    candidates
}

pub(crate) fn pane_targets() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return to_clap(vec![Candidate::with_help("sidebar", "RimZ sidebar pane")]);
    };
    to_clap(pane_targets_from(&context))
}

pub(crate) fn worktrees() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(worktree_candidates(&owned_worktrees(&context)))
}

fn discover_owned_lenient_not_repo(
    root: &std::path::Path,
) -> Result<Vec<rimz::worktree::ManagedWorktree>, CompletionErr> {
    match rimz::worktree::discover_owned(root) {
        Ok(worktrees) => Ok(worktrees),
        Err(rimz::worktree::WorktreeErr::NotRepo) => Ok(Vec::new()),
        Err(err) => Err(anyhow::Error::from(err).into()),
    }
}

fn owned_worktrees(context: &RoomContext) -> Vec<rimz::worktree::ManagedWorktree> {
    rimz::worktree::discover_owned(&context.workspace.project_root).unwrap_or_default()
}

fn worktree_candidates(worktrees: &[rimz::worktree::ManagedWorktree]) -> Vec<Candidate> {
    worktrees
        .iter()
        .map(|worktree| {
            Candidate::with_help(
                &worktree.marker.name,
                worktree.branch.as_deref().unwrap_or("detached"),
            )
        })
        .collect()
}

pub(crate) fn channels() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(launch_channels(
        &context.snapshot.agents,
        &owned_worktrees(&context),
    ))
}

/// The named lanes of agents that have not ended, read from their stored lane:
/// a checkout's own lane is no explicit lane.
fn explicit_lanes(agents: &[AgentState]) -> std::collections::BTreeSet<rimz::ids::LaneName> {
    agents
        .iter()
        .filter(|agent| agent.ended_at.is_none())
        .filter_map(|agent| agent.lane.as_ref()?.name().cloned())
        .collect()
}

/// The explicit lanes a typed `--channel` could name. A managed worktree's
/// directory name is the lane its own agents stamp, and its branch is not a
/// lane name, so neither is offered.
fn launch_channels(
    agents: &[AgentState],
    worktrees: &[rimz::worktree::ManagedWorktree],
) -> Vec<Candidate> {
    explicit_lanes(agents)
        .into_iter()
        .filter(|lane| rimz::ids::LaneName::is_flat(lane.as_str()))
        .filter(|lane| {
            !worktrees.iter().any(|worktree| {
                worktree.marker.name == lane.as_str()
                    || worktree.branch.as_deref() == Some(lane.as_str())
            })
        })
        .map(|lane| Candidate::new(lane.to_string(), None))
        .collect()
}

fn scope_candidates(
    agents: &[AgentState],
    worktrees: &[rimz::worktree::ManagedWorktree],
) -> Vec<Candidate> {
    let mut candidates = worktree_candidates(worktrees);
    for lane in explicit_lanes(agents) {
        if worktrees
            .iter()
            .any(|worktree| worktree.marker.name == lane.as_str())
        {
            continue;
        }
        candidates.push(Candidate::new(lane.to_string(), None));
        candidates.push(Candidate::new(format!("#{lane}"), None));
    }
    candidates
}

pub(crate) fn scope_names() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(scope_candidates(
        &context.snapshot.agents,
        &owned_worktrees(&context),
    ))
}

fn transcript_targets_from(context: &RoomContext) -> Vec<Candidate> {
    let mut candidates = handles_from_agents(&context.snapshot.agents, context.snapshot.now);
    candidates.extend(
        context
            .snapshot
            .agents
            .iter()
            .filter_map(rimz::address::lane_label)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|lane| Candidate::new(format!("#{lane}"), None)),
    );
    candidates
}

pub(crate) fn transcript_targets() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    to_clap(transcript_targets_from(&context))
}

fn remote_aliases_result() -> Result<Vec<Candidate>, CompletionErr> {
    let aliases = rimz::remote::aliases::RemoteAliases::load().map_err(anyhow::Error::from)?;
    Ok(aliases
        .entries()
        .iter()
        .map(|alias| Candidate::with_help(&alias.name, &alias.target))
        .collect())
}

pub(crate) fn remote_aliases() -> Vec<CompletionCandidate> {
    to_clap(remote_aliases_result().unwrap_or_default())
}

fn sessions_result() -> Result<Vec<Candidate>, CompletionErr> {
    let workspaces = rimz::workspace::known_workspaces_read_only().map_err(anyhow::Error::from)?;
    Ok(workspaces
        .into_iter()
        .map(|workspace| {
            Candidate::with_help(
                workspace.session_name,
                workspace.project_root.display().to_string(),
            )
        })
        .collect())
}

pub(crate) fn sessions() -> Vec<CompletionCandidate> {
    to_clap(sessions_result().unwrap_or_default())
}

fn filter_terms_candidates(current: &str) -> Vec<Candidate> {
    use rimz::address::selector::Field;
    let term_at = current
        .char_indices()
        .rfind(|(_, ch)| ch.is_whitespace())
        .map_or(0, |(at, ch)| at + ch.len_utf8());
    let (head, term) = current.split_at(term_at);
    let Some(op_at) = term.find(['=', '!', '<', '>']) else {
        return Field::ALL
            .into_iter()
            .filter(|field| field.name().starts_with(term))
            .map(|field| {
                Candidate::with_help(format!("{head}{}", field.name()), field.kind().label())
            })
            .collect();
    };
    let Some(field) = Field::from_name(&term[..op_at]) else {
        return Vec::new();
    };
    let values_at = term[op_at..]
        .find(|ch| !matches!(ch, '=' | '!' | '<' | '>'))
        .map_or(term.len(), |at| op_at + at);
    let typed_at = term[values_at..]
        .rfind(',')
        .map_or(values_at, |at| values_at + at + 1);
    let (prefix, typed) = term.split_at(typed_at);
    field
        .values()
        .into_iter()
        .filter(|value| value.starts_with(typed))
        .map(|value| Candidate::new(format!("{head}{prefix}{value}"), None))
        .collect()
}

/// `--filter` terms: field names, then an enum field's values after its operator.
pub(crate) fn filter_terms(current: &std::ffi::OsStr) -> Vec<CompletionCandidate> {
    to_clap(filter_terms_candidates(&current.to_string_lossy()))
}

fn config_keys_from(config: &MachineConfig) -> Result<Vec<Candidate>, CompletionErr> {
    let mut table = toml::Table::try_from(config).map_err(anyhow::Error::from)?;
    table.remove("models");
    let mut leaves = Vec::new();
    collect_config_leaves(&toml::Value::Table(table), "", &mut leaves);
    let mut candidates: Vec<Candidate> = leaves
        .into_iter()
        .map(|(key, value)| Candidate::with_help(key, value))
        .collect();
    push_model_config_candidates(config, &mut candidates);
    Ok(candidates)
}

fn push_model_config_candidates(config: &MachineConfig, candidates: &mut Vec<Candidate>) {
    candidates.push(Candidate::with_help(
        "models",
        "built-in and configured models",
    ));
    for (kind, models) in config.models().effective_models(&config.tiers) {
        let count_label = if models.len() == 1 {
            "1 model".to_owned()
        } else {
            format!("{} models", models.len())
        };
        candidates.push(Candidate::with_help(format!("models.{kind}"), count_label));
        for model in models {
            if model.name.contains('.') {
                continue;
            }
            let prefix = format!("models.{kind}.{}", model.name);
            candidates.push(Candidate::with_help(&prefix, model.inline_table()));
            for (field, help) in [
                (
                    "id",
                    model.id.clone().unwrap_or_else(|| {
                        if model.follows_family {
                            format!("follows the newest {}", model.name)
                        } else {
                            "unset".to_owned()
                        }
                    }),
                ),
                (
                    "tier",
                    model
                        .tier
                        .map_or_else(|| "unset".to_owned(), |tier| tier.to_string()),
                ),
                (
                    "effort",
                    model
                        .effort
                        .as_ref()
                        .map_or_else(|| "unset".to_owned(), ToString::to_string),
                ),
                (
                    "max-effort",
                    model
                        .max_effort
                        .clone()
                        .unwrap_or_else(|| "unset".to_owned()),
                ),
            ] {
                candidates.push(Candidate::with_help(format!("{prefix}.{field}"), help));
            }
        }
    }
}

pub(crate) fn config_keys() -> Vec<CompletionCandidate> {
    to_clap(config_keys_from(&MachineConfig::load_lenient()).unwrap_or_default())
}

fn collect_config_leaves(value: &toml::Value, prefix: &str, leaves: &mut Vec<(String, String)>) {
    if let toml::Value::Table(table) = value {
        for (key, value) in table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            collect_config_leaves(value, &path, leaves);
        }
    } else if !prefix.is_empty() {
        leaves.push((prefix.to_owned(), value.to_string()));
    }
}

fn mux_name_candidates() -> Vec<Candidate> {
    vec![
        Candidate::with_help("zellij", "Zellij backend"),
        Candidate::with_help("tmux", "tmux backend"),
    ]
}

pub(crate) fn mux_names() -> Vec<CompletionCandidate> {
    to_clap(mux_name_candidates())
}

fn mark_name_candidates() -> Vec<Candidate> {
    crate::cli::agents_cmd::mark_values()
        .into_iter()
        .map(|value| Candidate::new(value, None))
        .collect()
}
