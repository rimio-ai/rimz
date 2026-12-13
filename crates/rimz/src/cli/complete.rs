//! Read-only dynamic shell-completion candidates.

use std::path::PathBuf;
use std::sync::Arc;

use clap::builder::StyledStr;
use clap_complete::CompletionCandidate;

use rimz::agents::AgentState;
use rimz::config::MachineConfig;
use rimz::workspace::{ResolvedWorkspace, WorkspaceResolver};
use rimz::{RuntimePaths, StatePaths, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub(crate) enum CompleterId {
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

#[allow(dead_code)]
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
#[allow(dead_code)]
pub(crate) struct Candidate {
    pub(crate) value: String,
    pub(crate) help: Option<String>,
    pub(crate) hidden: bool,
}

#[derive(Debug, thiserror::Error)]
#[allow(dead_code)]
pub(crate) enum CompletionErr {
    #[error("no active room context")]
    NoRoom,
    #[error("{0}")]
    Failed(#[from] anyhow::Error),
}

pub(crate) struct RoomContext {
    pub(crate) workspace: ResolvedWorkspace,
    pub(crate) store: Store,
    pub(crate) snapshot: rimz::store::snapshot::SidebarSnapshot,
}

#[derive(Default)]
#[allow(dead_code)]
pub(crate) struct CompletionCtx {
    pub(crate) room: Option<RoomContext>,
    pub(crate) project_root: Option<PathBuf>,
    pub(crate) machine: Option<Arc<MachineConfig>>,
    pub(crate) current: String,
}

#[allow(dead_code)]
impl CompletionCtx {
    pub(crate) fn for_room(
        _workspace: ResolvedWorkspace,
        _paths: StatePaths,
        _runtime: RuntimePaths,
    ) -> Result<Self, CompletionErr> {
        todo!("cli::complete::CompletionCtx::for_room implemented in Step 3")
    }

    pub(crate) fn with_machine(mut self, machine: Arc<MachineConfig>) -> Self {
        self.machine = Some(machine);
        self
    }

    pub(crate) fn with_project_root(mut self, project_root: PathBuf) -> Self {
        self.project_root = Some(project_root);
        self
    }

    pub(crate) fn with_current(mut self, current: impl Into<String>) -> Self {
        self.current = current.into();
        self
    }
}

#[allow(dead_code)]
pub(crate) fn completer_for_arg(_command_path: &[&str], _arg_id: &str) -> Option<CompleterId> {
    todo!("cli::complete::completer_for_arg implemented in Step 3")
}

#[allow(dead_code)]
pub(crate) fn candidates(
    _id: CompleterId,
    _ctx: &CompletionCtx,
) -> Result<Vec<Candidate>, CompletionErr> {
    todo!("cli::complete::candidates implemented in Step 3")
}

fn candidate(value: impl Into<std::ffi::OsString>, help: impl Into<String>) -> CompletionCandidate {
    CompletionCandidate::new(value).help(Some(StyledStr::from(help.into())))
}

fn room_context() -> Option<RoomContext> {
    let workspace = WorkspaceResolver::resolve_participant(".", None).ok()?;
    let paths = StatePaths::for_project_root(&workspace.project_root).ok()?;
    rimz::workspace::record::read(&paths.workspace_record).ok()?;
    let runtime = RuntimePaths::for_project_root(&workspace.project_root).ok()?;
    room_context_from(workspace, paths, runtime)
}

fn room_context_from(
    workspace: ResolvedWorkspace,
    paths: StatePaths,
    runtime: RuntimePaths,
) -> Option<RoomContext> {
    let store = Store::open_existing(paths, runtime.clone())?;
    let snapshot = rimz::sidebar::consumer::reap_cached_daemon_sessions(
        store.snapshot_cached().ok()?,
        &runtime,
        &workspace.session_name,
    );
    Some(RoomContext {
        workspace,
        store,
        snapshot,
    })
}

pub(crate) fn handles() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    handles_from_agents(&context.snapshot.agents, context.snapshot.now)
}

fn handles_from_agents(agents: &[AgentState], now: jiff::Timestamp) -> Vec<CompletionCandidate> {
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
            candidate(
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
            candidates.push(candidate(
                "@leader",
                format!("team leader · {}", only.instance),
            ));
        }
        many => {
            candidates.push(candidate("@leader", "team leader in current lane"));
            for cohort in many {
                if let Some(handle) = cohort.unique_leader_address(many) {
                    candidates.push(candidate(
                        handle,
                        format!("team leader · {}", cohort.instance),
                    ));
                }
            }
        }
    }
    candidates.push(candidate("@all", "every live agent"));
    candidates
}

pub(crate) fn message_targets() -> Vec<CompletionCandidate> {
    handles()
}

pub(crate) fn queued_message_ids() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    context
        .store
        .list_pending_messages()
        .unwrap_or_default()
        .into_iter()
        .map(|message| {
            candidate(
                message.message_id.to_string(),
                format!(
                    "{} · {}",
                    message_target(&message),
                    text_snippet(&message.text)
                ),
            )
        })
        .collect()
}

pub(crate) fn all_message_ids() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    let mut messages = context.store.list_messages().unwrap_or_default();
    messages.extend(context.store.list_message_history().unwrap_or_default());
    messages.sort_by_key(|message| message.message_id.to_string());
    messages.dedup_by(|left, right| left.message_id == right.message_id);
    messages
        .into_iter()
        .map(|message| {
            candidate(
                message.message_id.to_string(),
                format!("{} · {}", message_target(&message), message.status),
            )
        })
        .collect()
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

pub(crate) fn loop_tasks() -> Vec<CompletionCandidate> {
    let project_root = WorkspaceResolver::resolve(".", None)
        .ok()
        .map(|workspace| workspace.project_root);
    rimz::harness::schedule::catalog::TaskCatalog::load_lenient(project_root.as_deref())
        .visible()
        .iter()
        .map(|(name, task)| {
            let help = task
                .trigger()
                .as_ref()
                .map(|schedule| schedule.describe())
                .unwrap_or_else(|error| format!("invalid: {error}"));
            candidate(name, help)
        })
        .collect()
}

pub(crate) fn agent_specs() -> Vec<CompletionCandidate> {
    agent_specs_from(&MachineConfig::load_lenient())
}

pub(crate) fn subagent_profiles() -> Vec<CompletionCandidate> {
    subagent_profiles_from(&MachineConfig::load_lenient())
}

fn subagent_profiles_from(config: &MachineConfig) -> Vec<CompletionCandidate> {
    launch_specs_from(config, &config.subagents.profiles, false)
}

pub(crate) fn team_names() -> Vec<CompletionCandidate> {
    team_names_from(&MachineConfig::load_lenient())
}

fn team_names_from(config: &MachineConfig) -> Vec<CompletionCandidate> {
    config
        .agents
        .teams
        .0
        .keys()
        .map(|name| candidate(name, "team"))
        .collect()
}

fn agent_specs_from(config: &MachineConfig) -> Vec<CompletionCandidate> {
    launch_specs_from(config, &config.agents.profiles, true)
}

fn launch_specs_from(
    config: &MachineConfig,
    profiles: &rimz::config::ProfilesConfig,
    include_commands: bool,
) -> Vec<CompletionCandidate> {
    let mut candidates = Vec::new();
    let mut suffix_bases = Vec::new();
    for name in rimz::agents::runtime_names() {
        candidates.push(candidate(name, "agent runtime"));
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
        candidates.push(candidate(name, label));
        suffix_bases.push(name.clone());
    }
    if include_commands {
        candidates.extend(
            config
                .agents
                .commands
                .0
                .keys()
                .map(|name| candidate(name, "launch command")),
        );
    }
    for (team_name, team) in &config.agents.teams.0 {
        candidates.push(candidate(team_name, "team"));
        candidates.extend(team.roles.iter().map(|role| {
            candidate(
                format!("{team_name}.{}", role.role),
                format!("team role · {}", role.profile),
            )
        }));
    }
    for base in suffix_bases {
        for mode in ["auto", "auto-approve", "ask", "plan", "yolo"] {
            candidates.push(candidate(format!("{base}-{mode}"), "permission mode").hide(true));
        }
    }
    candidates
}

pub(crate) fn agent_refs() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    let mut candidates = handles_from_agents(&context.snapshot.agents, context.snapshot.now);
    candidates.extend(
        rimz::harness::run::list(context.store.paths())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|run| {
                let name = run.agent_name?;
                Some(candidate(
                    name,
                    format!("run · {:?}", run.status).to_lowercase(),
                ))
            }),
    );
    candidates
}

pub(crate) fn pane_targets() -> Vec<CompletionCandidate> {
    let mut candidates = vec![candidate("sidebar", "RimZ sidebar pane")];
    let Some(context) = room_context() else {
        return candidates;
    };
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
                .map(|pane| CompletionCandidate::new(pane.pane_id.to_string())),
        );
    }
    candidates
}

pub(crate) fn worktrees() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    worktree_candidates(&owned_worktrees(&context))
}

fn owned_worktrees(context: &RoomContext) -> Vec<rimz::worktree::ManagedWorktree> {
    rimz::worktree::discover_owned(&context.workspace.project_root).unwrap_or_default()
}

fn worktree_candidates(worktrees: &[rimz::worktree::ManagedWorktree]) -> Vec<CompletionCandidate> {
    worktrees
        .iter()
        .map(|worktree| {
            candidate(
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
    launch_channels(&context.snapshot.agents, &owned_worktrees(&context))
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
) -> Vec<CompletionCandidate> {
    explicit_lanes(agents)
        .into_iter()
        .filter(|lane| rimz::ids::LaneName::is_flat(lane.as_str()))
        .filter(|lane| {
            !worktrees.iter().any(|worktree| {
                worktree.marker.name == lane.as_str()
                    || worktree.branch.as_deref() == Some(lane.as_str())
            })
        })
        .map(|lane| CompletionCandidate::new(lane.to_string()))
        .collect()
}

fn scope_candidates(
    agents: &[AgentState],
    worktrees: &[rimz::worktree::ManagedWorktree],
) -> Vec<CompletionCandidate> {
    let mut candidates = worktree_candidates(worktrees);
    for lane in explicit_lanes(agents) {
        if worktrees
            .iter()
            .any(|worktree| worktree.marker.name == lane.as_str())
        {
            continue;
        }
        candidates.push(CompletionCandidate::new(lane.to_string()));
        candidates.push(CompletionCandidate::new(format!("#{lane}")));
    }
    candidates
}

pub(crate) fn scope_names() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    scope_candidates(&context.snapshot.agents, &owned_worktrees(&context))
}

pub(crate) fn transcript_targets() -> Vec<CompletionCandidate> {
    let Some(context) = room_context() else {
        return Vec::new();
    };
    let mut candidates = handles_from_agents(&context.snapshot.agents, context.snapshot.now);
    candidates.extend(
        context
            .snapshot
            .agents
            .iter()
            .filter_map(rimz::address::lane_label)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|lane| CompletionCandidate::new(format!("#{lane}"))),
    );
    candidates
}

pub(crate) fn remote_aliases() -> Vec<CompletionCandidate> {
    rimz::remote::aliases::RemoteAliases::load()
        .map(|aliases| {
            aliases
                .entries()
                .iter()
                .map(|alias| candidate(&alias.name, &alias.target))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn sessions() -> Vec<CompletionCandidate> {
    rimz::workspace::known_workspaces()
        .unwrap_or_default()
        .into_iter()
        .map(|workspace| {
            candidate(
                workspace.session_name,
                workspace.project_root.display().to_string(),
            )
        })
        .collect()
}

/// `--filter` terms: field names, then an enum field's values after its operator.
pub(crate) fn filter_terms(current: &std::ffi::OsStr) -> Vec<CompletionCandidate> {
    use rimz::address::selector::Field;
    let current = current.to_string_lossy();
    let term_at = current
        .char_indices()
        .rfind(|(_, ch)| ch.is_whitespace())
        .map_or(0, |(at, ch)| at + ch.len_utf8());
    let (head, term) = current.split_at(term_at);
    let Some(op_at) = term.find(['=', '!', '<', '>']) else {
        return Field::ALL
            .into_iter()
            .filter(|field| field.name().starts_with(term))
            .map(|field| candidate(format!("{head}{}", field.name()), field.kind().label()))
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
        .map(|value| CompletionCandidate::new(format!("{head}{prefix}{value}")))
        .collect()
}

pub(crate) fn config_keys() -> Vec<CompletionCandidate> {
    let Ok(value) = toml::Value::try_from(&*MachineConfig::load_lenient()) else {
        return Vec::new();
    };
    let mut leaves = Vec::new();
    collect_config_leaves(&value, "", &mut leaves);
    leaves
        .into_iter()
        .map(|(key, value)| candidate(key, value))
        .collect()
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

pub(crate) fn mux_names() -> Vec<CompletionCandidate> {
    vec![
        candidate("zellij", "Zellij backend"),
        candidate("tmux", "tmux backend"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_include_live_agents_and_broadcast() {
        let mut coder =
            rimz::testkit::agent_state("codex", "sess-coder", jiff::Timestamp::UNIX_EPOCH);
        coder.role = Some("coder".to_owned());
        let candidates = handles_from_agents(&[coder], jiff::Timestamp::UNIX_EPOCH);
        let values: Vec<_> = candidates
            .iter()
            .map(|candidate| candidate.get_value().to_string_lossy().into_owned())
            .collect();
        assert_eq!(values, ["@coder", "@all"]);
    }

    #[test]
    fn handles_include_leader_for_live_team_cohorts() {
        let mut forge = lane_agent(Some("feat-a"), "/repo/.worktrees/feat-a");
        forge.agent_id = "sess-a".into();
        forge.team = Some("forge".to_owned());
        forge.role = Some("planner".to_owned());
        let one = values(&handles_from_agents(
            std::slice::from_ref(&forge),
            jiff::Timestamp::UNIX_EPOCH,
        ));
        assert!(one.contains(&"@leader".to_owned()), "{one:?}");

        let mut recon = lane_agent(Some("feat-b"), "/repo/.worktrees/feat-b");
        recon.agent_id = "sess-b".into();
        recon.team = Some("recon".to_owned());
        recon.role = Some("scout".to_owned());
        let two = values(&handles_from_agents(
            &[forge, recon],
            jiff::Timestamp::UNIX_EPOCH,
        ));
        assert!(
            two.contains(&"@leader".to_owned())
                && two.contains(&"@leader#feat-a".to_owned())
                && two.contains(&"@leader#feat-b".to_owned()),
            "{two:?}"
        );
    }

    fn lane_agent(channel: Option<&str>, worktree_path: &str) -> AgentState {
        let mut agent = AgentState {
            worktree_path: Some(worktree_path.to_owned()),
            ..rimz::testkit::agent_state("claude", "sess", jiff::Timestamp::UNIX_EPOCH)
        };
        if let Some(name) = channel {
            rimz::testkit::set_lane(&mut agent, name);
        }
        agent
    }

    fn managed_worktree(name: &str, branch: &str) -> rimz::worktree::ManagedWorktree {
        let path = std::path::PathBuf::from(format!("/repo/.worktrees/{name}"));
        rimz::worktree::ManagedWorktree {
            marker: rimz::worktree::WorktreeMarker {
                loop_fire: None,
                external: None,
                version: 1,
                name: name.to_owned(),
                branch: branch.to_owned(),
                base_branch: None,
                from_pr: None,
                base_ref: "main".to_owned(),
                repo_root: "/repo".into(),
                worktree_path: path.clone(),
                created_at: jiff::Timestamp::UNIX_EPOCH,
                pr_head: None,
            },
            path,
            branch: Some(branch.to_owned()),
        }
    }

    fn lane_fixture() -> (Vec<AgentState>, Vec<rimz::worktree::ManagedWorktree>) {
        let ended = AgentState {
            ended_at: Some(jiff::Timestamp::UNIX_EPOCH),
            ..lane_agent(Some("old"), "/repo")
        };
        let agents = vec![
            lane_agent(Some("design"), "/repo"),
            lane_agent(Some("design"), "/repo"),
            ended,
            lane_agent(Some("feat"), "/repo/.worktrees/feat"),
            lane_agent(None, "/repo"),
            lane_agent(Some("forge/cell"), "/repo"),
            lane_agent(Some("owned"), "/repo"),
            lane_agent(Some("topic/owned"), "/repo"),
        ];
        let worktrees = vec![
            managed_worktree("feat", "feat"),
            managed_worktree("owned", "topic/owned"),
        ];
        (agents, worktrees)
    }

    fn values(candidates: &[CompletionCandidate]) -> Vec<String> {
        candidates
            .iter()
            .map(|candidate| candidate.get_value().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn channel_completion_offers_only_lanes_a_launch_accepts() {
        let (agents, worktrees) = lane_fixture();

        assert_eq!(values(&launch_channels(&agents, &worktrees)), ["design"]);
    }

    #[test]
    fn scope_completion_names_each_lane_once_and_keeps_worktree_branches() {
        let (agents, worktrees) = lane_fixture();

        let candidates = scope_candidates(&agents, &worktrees);

        assert_eq!(
            values(&candidates),
            [
                "feat",
                "owned",
                "design",
                "#design",
                "forge/cell",
                "#forge/cell",
                "topic/owned",
                "#topic/owned",
            ]
        );
        assert_eq!(
            candidates[1].get_help().map(ToString::to_string).as_deref(),
            Some("topic/owned")
        );
    }

    #[test]
    fn mini_completion_does_not_synthesize_suffixes() {
        let config = MachineConfig::default();
        let names: Vec<_> = agent_specs_from(&config)
            .into_iter()
            .map(|candidate| candidate.get_value().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().any(|name| name == "opencode-mini"));
        assert!(!names.iter().any(|name| name.starts_with("opencode-mini-")));
    }

    #[test]
    fn agent_specs_include_configured_names_and_hide_permission_variants() {
        let mut config = MachineConfig::default();
        config.agents.profiles.0.insert(
            "writer".to_owned(),
            toml::from_str(r#"agent = "claude""#).expect("profile fixture"),
        );
        config.agents.teams.0.insert(
            "forge".to_owned(),
            toml::from_str(r#"roles = [{ role = "planner", profile = "writer" }]"#)
                .expect("team fixture"),
        );
        let candidates = agent_specs_from(&config);
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.get_value() == "writer")
        );
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.get_value() == "forge.planner")
        );
        assert!(candidates.iter().any(|candidate| {
            candidate.get_value() == "writer-yolo" && candidate.is_hide_set()
        }));
        assert!(candidates.iter().any(|candidate| {
            candidate.get_value() == "writer-auto-approve" && candidate.is_hide_set()
        }));
        assert!(candidates.iter().any(|candidate| {
            candidate.get_value() == "claude-auto-approve" && candidate.is_hide_set()
        }));
        assert_eq!(
            team_names_from(&config)[0].get_value().to_string_lossy(),
            "forge"
        );
    }

    #[test]
    fn subagent_profiles_resolve_in_the_subagent_namespace() {
        let mut config = MachineConfig::default();
        config.agents.profiles.0.insert(
            "writer".to_owned(),
            toml::from_str(r#"agent = "claude""#).expect("profile fixture"),
        );
        config.subagents.profiles.0.insert(
            "reviewer".to_owned(),
            toml::from_str(r#"agent = "codex""#).expect("profile fixture"),
        );
        config.subagents.profiles.0.insert(
            "land~helper".to_owned(),
            toml::from_str(r#"agent = "codex""#).expect("profile fixture"),
        );
        let candidates = subagent_profiles_from(&config);
        assert!(
            !candidates
                .iter()
                .any(|candidate| candidate.get_value().to_string_lossy().contains('~'))
        );

        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.get_value() == "reviewer")
        );
        assert!(
            !candidates
                .iter()
                .any(|candidate| candidate.get_value() == "writer")
        );
    }

    #[test]
    fn subagent_profiles_exclude_commands_while_agent_specs_include_them() {
        let mut config = MachineConfig::default();
        config
            .agents
            .commands
            .0
            .insert("reflect-notes".to_owned(), "rimz notes".to_owned());
        config.subagents.profiles.0.insert(
            "reviewer".to_owned(),
            toml::from_str(r#"agent = "codex""#).expect("profile fixture"),
        );

        let agent_values = values(&agent_specs_from(&config));
        assert!(
            agent_values.iter().any(|name| name == "reflect-notes"),
            "agent specs must include configured commands: {agent_values:?}"
        );

        let subagent_values = values(&subagent_profiles_from(&config));
        assert!(
            subagent_values.iter().any(|name| name == "reviewer"),
            "subagent profiles must include configured subagents: {subagent_values:?}"
        );
        assert!(
            !subagent_values.iter().any(|name| name == "reflect-notes"),
            "subagent profiles must omit [agents.commands]: {subagent_values:?}"
        );
    }

    #[test]
    fn missing_store_has_no_room_candidates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = ResolvedWorkspace {
            workspace_id: rimz::WorkspaceId::from_project_root(dir.path()),
            project_root: dir.path().to_path_buf(),
            cwd_project_root: None,
            root_class: rimz::workspace::RootClass::Directory,
            worktree_root: dir.path().to_path_buf(),
            worktree_branch: None,
            session_name: "rimz-test".to_owned(),
            mux_hint: None,
        };
        let paths =
            StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state paths");
        let runtime =
            RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime paths");
        assert!(room_context_from(workspace, paths, runtime).is_none());
    }

    #[test]
    fn config_leaf_walk_emits_dotted_keys() {
        let value: toml::Value =
            toml::from_str("[theme.display]\nmax_cols = 3\n").expect("config fixture");
        let mut leaves = Vec::new();
        collect_config_leaves(&value, "", &mut leaves);
        assert_eq!(
            leaves,
            [("theme.display.max_cols".to_owned(), "3".to_owned())]
        );

        let default_value =
            toml::Value::try_from(MachineConfig::default()).expect("serialize default config");
        let mut default_leaves = Vec::new();
        collect_config_leaves(&default_value, "", &mut default_leaves);
        assert!(
            default_leaves
                .iter()
                .any(|(key, val)| key == "palette.prompt_history" && val == "true"),
            "{default_leaves:?}"
        );
    }

    #[test]
    fn filter_terms_offer_fields_then_enum_values() {
        let values = |current: &str| {
            filter_terms(std::ffi::OsStr::new(current))
                .iter()
                .map(|candidate| candidate.get_value().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let fields = values("");
        for field in rimz::address::selector::Field::ALL {
            assert!(fields.contains(&field.name().to_owned()), "{fields:?}");
        }
        assert_eq!(values("st"), ["status"]);
        assert_eq!(values("kind=codex er"), ["kind=codex error"]);
        assert_eq!(values("status=idle,ru"), ["status=idle,running"]);
        assert_eq!(values("live!="), ["live!=yes", "live!=no"]);
        assert_eq!(values("error=rate"), ["error=rate-limit"]);
        assert_eq!(values("status=idle\u{a0}st"), ["status=idle\u{a0}status"]);
        assert!(values("ctx>").is_empty());
        assert!(values("bogus=").is_empty());
    }
}
