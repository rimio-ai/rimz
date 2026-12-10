use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use super::super::{Ctx, GlobalFlags, render, report_unknown_config_keys};
use rimz::agents::attribution::LaneLifetimes;
use rimz::agents::definition::LaunchPermissionArgs;
use rimz::agents::{AgentState, AgentStatus, TurnPhase};
use rimz::config::{
    AgentSpecSources, CommandsConfig, Isolation, MachineConfig, ProfilesConfig, PromptSource,
    TaskEntry, Team, TeamsConfig, ThemeConfig,
};
use rimz::harness::schedule::catalog::{LoadedTask, TaskCatalog, TaskSource};
use rimz::harness::schedule::run_log::{self, LoopRunResult, LoopRunStats};
use rimz::harness::spec::{AgentCell, LayoutSpec};
use rimz::harness::team_stage::StageSignal;
use rimz::store::snapshot::{
    SidebarSnapshot, SidebarUnitKey, UnitStatus, WorktreeCi, WorktreePrState, agent_idle_since,
};
use rimz::utils::path::normalize_path_lexical;
use rimz::workspace::WorkspaceResolver;

#[derive(Clone, Debug, Serialize)]
pub(super) struct TeamReport {
    pub name: String,
    pub defined: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leader: Option<String>,
    pub roles: Vec<RoleReport>,
    /// `builtin` or the replacement file; present only on a staged team.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consensus: Option<String>,
    /// The team layer's files, composed after the consensus.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub append_system_prompt_files: Vec<PathBuf>,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub instances: Vec<LiveInstance>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct RoleReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<rimz::config::KeepWarmFields>,
    #[serde(skip)]
    pub declared: bool,
    pub signals: Vec<DeclaredSignal>,
    pub role: String,
    pub profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<rimz::config::tiers::ModelTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier_fallback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub append_system_prompt_files: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct LiveInstance {
    #[serde(skip)]
    pub instance: rimz::ids::TeamInstanceId,
    pub channel: String,
    pub state: CohortState,
    pub status_counts: BTreeMap<String, usize>,
    pub last_activity_at: Option<jiff::Timestamp>,
    pub idle_since: Option<jiff::Timestamp>,
    pub members: Vec<LiveMember>,
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub isolation: Isolation,
    pub shared_dir: PathBuf,
    pub stages: Vec<String>,
    pub stage: Option<StageReport>,
    pub pr: Option<PrReport>,
    pub memory: Vec<MemoryReport>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct StageReport {
    pub name: String,
    pub owner: Option<String>,
    pub owner_live: Option<bool>,
    /// When the latest durable flip into this stage landed; `None` for a hand-edited board or a
    /// rotated event log.
    pub since: Option<jiff::Timestamp>,
}

/// The shared work-unit headline in the team report's vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CohortState {
    Blocked,
    Paused,
    Working,
    Sleeping,
    Idle,
    Done,
}

impl CohortState {
    pub(super) fn for_cohort(
        snapshot: &SidebarSnapshot,
        cohort: &rimz::address::TeamCohort<'_>,
        statuses: impl IntoIterator<Item = AgentStatus>,
    ) -> Self {
        let unit = snapshot
            .worktree_groups
            .iter()
            .filter(|group| {
                group.rows.iter().any(|row| {
                    cohort
                        .members
                        .iter()
                        .any(|member| row.id == member.agent_id.as_str())
                })
            })
            .find_map(|group| {
                group
                    .unit_statuses()
                    .remove(&SidebarUnitKey::Team(cohort.team()))
            })
            .unwrap_or_else(|| {
                UnitStatus::from_members(
                    statuses.into_iter().map(|status| (status, false, "")),
                    None,
                )
            });
        match unit.headline() {
            AgentStatus::Waiting | AgentStatus::Failed => Self::Blocked,
            AgentStatus::Paused => Self::Paused,
            AgentStatus::Running => Self::Working,
            AgentStatus::Sleeping => Self::Sleeping,
            AgentStatus::Success if unit.is_board_done() => Self::Done,
            AgentStatus::Idle | AgentStatus::Success => Self::Idle,
        }
    }

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Paused => "paused",
            Self::Working => "working",
            Self::Sleeping => "sleeping",
            Self::Idle => "idle",
            Self::Done => "done",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct PrReport {
    pub number: Option<u64>,
    pub state: Option<WorktreePrState>,
    pub ci: Option<WorktreeCi>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct MemoryReport {
    pub path: PathBuf,
    pub lines: usize,
    pub modified_at: Option<jiff::Timestamp>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct LiveMember {
    pub role: Option<String>,
    pub signals: Vec<LiveSignal>,
    pub handle: String,
    /// The agent's name, paired with `handle` where a line names the member in prose.
    #[serde(skip)]
    pub name: Option<String>,
    pub kind: String,
    pub status: AgentStatus,
    #[serde(skip)]
    pub needs_you: Option<rimz::store::snapshot::NeedsYou>,
    pub phase: TurnPhase,
    pub activity: Option<String>,
    pub last_activity_at: jiff::Timestamp,
    pub idle_since: jiff::Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_fill_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct DeclaredSignal {
    pub signal: String,
    #[serde(rename = "match")]
    pub matches: BTreeMap<String, String>,
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct LiveSignal {
    pub name: String,
    pub selector: String,
    pub matches: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fired: Option<SignalFire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heard: Option<run_log::HeardSignal>,
}

/// The loop run log's latest record for an armed subscription.
#[derive(Clone, Debug, Serialize)]
pub(super) struct SignalFire {
    pub at: jiff::Timestamp,
    pub result: LoopRunResult,
    pub runs: usize,
}

pub(super) fn run(json: bool, globals: &GlobalFlags) -> Result<()> {
    let machine = MachineConfig::load().context("loading machine config")?;
    let (reports, _) = load_catalog(globals, None, &machine)?;
    if json {
        return render::json_pretty(&reports);
    }
    write_catalog(
        &mut render::out(),
        &reports,
        &machine.theme,
        jiff::Timestamp::now(),
    )
}

pub(super) fn load_catalog(
    globals: &GlobalFlags,
    worktree: Option<&str>,
    machine: &MachineConfig,
) -> Result<(Vec<TeamReport>, rimz::config::effective::LaunchAgents)> {
    crate::cli::report_definition_errors(machine)?;
    let ctx = Ctx::open(globals)?;
    report_unknown_config_keys(machine)?;
    let effective = rimz::config::effective::load(machine, &ctx.workspace.project_root)?;
    crate::cli::report_project_definition_errors(&effective)?;
    let snapshot = ctx.published_snapshot()?;
    let demotion = rimz::harness::park_demotion(
        Some(&ctx.store),
        ctx.store.paths(),
        ctx.runtime(),
        machine,
        &snapshot.agents,
        snapshot.resume_outcomes.as_deref().unwrap_or_default(),
        snapshot.now,
    );
    let audit = ctx
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .context("reading audit agent rollup")?;
    let lifetimes = rimz::worktree::lane_lifetimes(audit.agents.iter());
    render::warn_unreadable_lanes(&lifetimes);
    let prices = rimz::agents::pricing::cached_book(&ctx.runtime().shared_pricing_table_path());
    let tasks = TaskCatalog::load(Some(&ctx.workspace.project_root))?;
    let flips =
        rimz::harness::team_stage::stage_flips(&ctx.store).context("reading team stage flips")?;
    let runs = run_log::stats(
        &rimz::disk::paths::logs_dir(),
        &jiff::Timestamp::now().to_zoned_datetime(machine.time_zone()),
        Some(&ctx.workspace.project_root),
    );
    let sources = rimz::config::definitions::load(
        &rimz::disk::paths::agents_home(),
        rimz::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &rimz::config::MachineConfig::config_path(),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    )
    .sources;
    let reports = build_catalog(
        &effective.teams,
        &effective.profiles,
        &machine.agents.commands,
        LiveCatalog {
            demotion: &demotion,
            snapshot: &snapshot,
            tasks: tasks.visible(),
            flips: &flips,
            runs: &runs,
            audit_agents: &audit.agents,
            lifetimes: &lifetimes,
            prices: &prices,
            worktree,
            isolation: machine.agents.isolation,
            shared_dir: &ctx.store.paths().room_shared_dir,
        },
        |name| {
            team_source(
                &ctx.workspace.project_root,
                name,
                effective.team_source(name),
                &sources,
            )
        },
    );
    Ok((reports, effective))
}

pub(super) fn effective_catalog(
    globals: &GlobalFlags,
) -> Result<rimz::config::effective::LaunchAgents> {
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())
        .context("resolving current workspace")?;
    let machine = rimz::config::MachineConfig::load().context("loading machine config")?;
    report_unknown_config_keys(&machine)?;
    Ok(rimz::config::effective::load(
        &machine,
        &workspace.project_root,
    )?)
}

fn build_catalog(
    teams: &TeamsConfig,
    profiles: &ProfilesConfig,
    commands: &CommandsConfig,
    live_catalog: LiveCatalog<'_>,
    source: impl Fn(&str) -> Option<String>,
) -> Vec<TeamReport> {
    let live = live_instances(teams, live_catalog);
    let mut reports = teams
        .0
        .iter()
        .map(|(name, team)| {
            definition_report(
                name,
                team,
                profiles,
                commands,
                source(name),
                live.get(name).cloned().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    for (name, instances) in live {
        if teams.0.contains_key(&name) {
            continue;
        }
        reports.push(TeamReport {
            name,
            defined: false,
            source: None,
            layout: None,
            leader: None,
            roles: Vec::new(),
            consensus: None,
            append_system_prompt_files: Vec::new(),
            valid: false,
            error: None,
            instances,
        });
    }
    reports.sort_by(|left, right| left.name.cmp(&right.name));
    reports
}

struct LiveCatalog<'a> {
    demotion: &'a rimz::agents::ParkDemotion,
    snapshot: &'a SidebarSnapshot,
    tasks: &'a BTreeMap<String, LoadedTask>,
    flips: &'a [StageSignal],
    runs: &'a BTreeMap<String, LoopRunStats>,
    audit_agents: &'a [AgentState],
    lifetimes: &'a LaneLifetimes,
    prices: &'a rimz::agents::PriceBook,
    worktree: Option<&'a str>,
    isolation: Isolation,
    shared_dir: &'a Path,
}

fn definition_report(
    name: &str,
    team: &Team,
    profiles: &ProfilesConfig,
    commands: &CommandsConfig,
    source: Option<String>,
    instances: Vec<LiveInstance>,
) -> TeamReport {
    let resolved = rimz::harness::spec::resolve_team(
        name,
        &TeamsConfig(BTreeMap::from([(name.to_owned(), team.clone())])),
        profiles,
        commands,
    );
    let (layout, validation) = match resolved {
        Ok(layout) => {
            let validation = rimz::harness::spec::prompt_leader(&layout).map(|_| ());
            (Some(layout), validation)
        }
        Err(error) => (None, Err(error)),
    };
    let mut roles = layout
        .as_ref()
        .map(|layout| resolved_roles(team, layout))
        .unwrap_or_else(|| unresolved_roles(team, profiles));
    for role in &mut roles {
        role.keep_warm = team.keep_warm(Some(&role.role));
        let binding = team.roles.iter().find(|binding| binding.role == role.role);
        let profile_key = binding.map_or(role.profile.as_str(), |binding| binding.profile.as_str());
        if binding.is_none_or(|binding| binding.model.is_none())
            && let Some(tier) = profiles
                .0
                .get(profile_key)
                .and_then(|profile| profile.model_tier.as_ref())
        {
            role.tier = Some(tier.tier);
            role.tier_fallback = Some(tier.fell_back);
        }
        role.signals = binding
            .into_iter()
            .flat_map(|binding| &binding.signals)
            .map(|binding| DeclaredSignal {
                signal: binding.signal.clone(),
                matches: binding.matches.clone(),
                prompt: binding.prompt.clone(),
            })
            .collect();
    }
    TeamReport {
        name: name.to_owned(),
        defined: true,
        source,
        layout: Some(team.layout.clone().unwrap_or_else(|| {
            team.roles
                .iter()
                .map(|role| role.role.as_str())
                .collect::<Vec<_>>()
                .join(",")
        })),
        leader: team.leader.clone(),
        roles,
        consensus: team.staged().then(|| {
            team.consensus_file
                .as_ref()
                .map_or_else(|| "builtin".to_owned(), |path| path.display().to_string())
        }),
        append_system_prompt_files: origins(&team.append_system_prompt_files),
        valid: validation.is_ok(),
        error: validation
            .err()
            .map(|error| render::one_line(&error.to_string())),
        instances,
    }
}

fn resolved_roles(team: &Team, layout: &LayoutSpec) -> Vec<RoleReport> {
    let cells = layout.agent_cells().collect::<Vec<_>>();
    if team.roles.is_empty() {
        return cells
            .into_iter()
            .map(|cell| role_report(cell_label(cell), cell))
            .collect();
    }
    team.roles
        .iter()
        .filter_map(|binding| {
            cells
                .iter()
                .copied()
                .find(|cell| cell.launch.role.as_deref() == Some(binding.role.as_str()))
                .map(|cell| role_report(binding.role.clone(), cell))
        })
        .collect()
}

/// Reports name each prompt piece by its source path; the text stays out of JSON.
fn origins(sources: &[PromptSource]) -> Vec<PathBuf> {
    sources
        .iter()
        .map(|source| source.origin().to_owned())
        .collect()
}

fn role_report(role: String, cell: &AgentCell) -> RoleReport {
    RoleReport {
        keep_warm: None,
        declared: cell.launch.role.is_some(),
        tier: None,
        tier_fallback: None,
        signals: Vec::new(),
        role,
        profile: cell
            .launch
            .profile
            .as_deref()
            .map(|name| rimz::config::display_profile_name(name).to_owned())
            .unwrap_or_else(|| cell.kind.to_string()),
        kind: Some(cell.kind.to_string()),
        model: cell.launch.model.clone(),
        effort: cell.launch.effort.clone(),
        fast: cell.launch.fast == Some(true),
        mode: {
            let permission = LaunchPermissionArgs::of_kind(&cell.kind);
            permission
                .resolve_mode(cell.launch.mode)
                .map(|mode| permission.transport_mode(mode).to_string())
        },
        system_prompt_file: cell
            .system_prompt_file
            .as_ref()
            .map(|source| source.origin().to_owned()),
        append_system_prompt_files: origins(&cell.append_system_prompt_files),
    }
}

fn unresolved_roles(team: &Team, profiles: &ProfilesConfig) -> Vec<RoleReport> {
    team.roles
        .iter()
        .map(|binding| {
            // An unresolvable profile leaves the binding's own values as the report.
            let resolved = rimz::harness::spec::resolve_role(binding, profiles).ok();
            RoleReport {
                keep_warm: None,
                declared: true,
                tier: None,
                tier_fallback: None,
                signals: Vec::new(),
                role: binding.role.clone(),
                profile: rimz::config::display_profile_name(&binding.profile).to_owned(),
                kind: resolved.as_ref().map(|profile| profile.kind.to_string()),
                model: resolved
                    .as_ref()
                    .and_then(|profile| profile.launch.model.clone())
                    .or_else(|| binding.model.clone()),
                effort: resolved
                    .as_ref()
                    .and_then(|profile| profile.launch.effort.clone())
                    .or_else(|| binding.effort.clone()),
                // `resolve_role` already folded the binding over the profile.
                fast: resolved
                    .as_ref()
                    .map_or(binding.fast, |profile| profile.fast)
                    == Some(rimz::agents::Toggle::On),
                mode: resolved
                    .as_ref()
                    .and_then(|profile| {
                        let permission = LaunchPermissionArgs::of_kind(&profile.kind);
                        permission
                            .resolve_mode(profile.launch.mode)
                            .map(|mode| permission.transport_mode(mode))
                    })
                    .or(binding.mode)
                    .map(|mode| mode.to_string()),
                system_prompt_file: resolved
                    .as_ref()
                    .and_then(|profile| profile.system_prompt_file.as_ref())
                    .or(binding.system_prompt_file.as_ref())
                    .map(|source| source.origin().to_owned()),
                append_system_prompt_files: origins(
                    resolved
                        .as_ref()
                        .map_or(&binding.append_system_prompt_files, |profile| {
                            &profile.append_system_prompt_files
                        }),
                ),
            }
        })
        .collect()
}

fn cell_label(cell: &AgentCell) -> String {
    cell.launch
        .role
        .as_deref()
        .or(cell.launch.profile.as_deref())
        .unwrap_or(cell.kind.as_str())
        .to_owned()
}

fn live_instances(
    teams: &TeamsConfig,
    catalog: LiveCatalog<'_>,
) -> BTreeMap<String, Vec<LiveInstance>> {
    let snapshot = catalog.snapshot;
    let peers = rimz::address::addressable_agents(snapshot);
    let cohorts = rimz::address::team_cohorts(snapshot.agents.iter())
        .into_iter()
        .filter(|cohort| {
            catalog
                .worktree
                .is_none_or(|worktree| super::cohort::matches_worktree(cohort, worktree))
        })
        .collect::<Vec<_>>();
    let live_ids = cohorts
        .iter()
        .flat_map(|cohort| cohort.members.iter().map(|agent| agent.agent_id.clone()))
        .collect::<BTreeSet<_>>();
    let audit_refs = catalog.audit_agents.iter().collect::<Vec<_>>();
    let mut effort_by_session = BTreeMap::new();
    let mut memo = rimz::agents::spending::EffortParseMemo::default();
    for records in rimz::agents::attribution::slot_groups(&audit_refs, catalog.lifetimes) {
        if !records
            .iter()
            .any(|agent| live_ids.contains(&agent.agent_id))
        {
            continue;
        }
        let effort = rimz::agents::spending::slot_effort_with_memo(
            &records
                .iter()
                .map(|agent| rimz::agents::spending::EffortSessionRef::from_state(agent))
                .collect::<Vec<_>>(),
            catalog.prices,
            &mut memo,
        );
        for record in records {
            effort_by_session.insert(record.agent_id.clone(), effort);
        }
    }
    let mut by_team: BTreeMap<String, Vec<LiveInstance>> = BTreeMap::new();
    for cohort in cohorts {
        let instance = cohort.instance.clone();
        let members = &cohort.members;
        let team = teams.0.get(instance.team());
        let worktree = unique_value(members.iter().map(|agent| {
            agent
                .worktree_path
                .as_deref()
                .map(|path| normalize_path_lexical(Path::new(path)))
        }));
        let branch = unique_value(members.iter().map(|agent| agent.worktree_branch.clone()));
        let stage = worktree
            .as_deref()
            .and_then(rimz::harness::scratch::board_stage)
            .map(|stage| StageReport {
                owner_live: stage.owner.as_deref().map(|owner| {
                    !rimz::address::role_holders(members.iter().copied(), owner).is_empty()
                }),
                since: catalog
                    .flips
                    .iter()
                    .rev()
                    .find(|flip| flip.instance == instance && flip.to == stage.name)
                    .map(|flip| flip.at),
                name: stage.name,
                owner: stage.owner,
            });
        let memory = worktree
            .as_deref()
            .zip(team)
            .map(|(root, team)| {
                rimz::harness::scratch::scan(root, &rimz::harness::scratch::memory_patterns(team))
                    .files
                    .into_iter()
                    .map(|file| MemoryReport {
                        path: file.path,
                        lines: file.lines,
                        modified_at: file
                            .modified
                            .and_then(|time| jiff::Timestamp::try_from(time).ok()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let pr = worktree.as_deref().and_then(|root| {
            snapshot
                .worktree_groups
                .iter()
                .filter(|group| {
                    group.rows.iter().any(|row| {
                        row.is_agent()
                            && row
                                .worktree_path
                                .as_deref()
                                .is_some_and(|path| normalize_path_lexical(Path::new(path)) == root)
                    })
                })
                .max_by_key(|group| {
                    group.rows.iter().any(|row| {
                        row.is_agent()
                            && members
                                .iter()
                                .any(|agent| row.id == agent.agent_id.as_str())
                    })
                })
                // Real PR identity only. A trunk lane carries a branch CI
                // verdict with no pull request behind it, and a cached verdict
                // on an open or merged PR always arrives with its state.
                .filter(|group| {
                    group.pr_number.is_some() || group.pr_state.is_some() || group.pr_url.is_some()
                })
                .map(|group| PrReport {
                    number: group.pr_number,
                    state: group.pr_state,
                    ci: group.ci,
                    url: group.pr_url.clone(),
                })
        });
        let isolation = unique_value(
            members
                .iter()
                .map(|agent| Some(agent.runs_in(catalog.isolation))),
        )
        .unwrap_or(catalog.isolation);
        let mut members = members
            .iter()
            .map(|agent| {
                let row = snapshot
                    .rows()
                    .find(|row| row.is_agent() && row.id == agent.agent_id.as_str());
                let card = row.and_then(|row| row.as_agent());
                let (status, phase) = card.map_or_else(
                    || agent.rowless_status(catalog.demotion, snapshot.now),
                    |card| (card.status, card.phase),
                );
                LiveMember {
                    needs_you: rimz::store::snapshot::needs_you(
                        agent,
                        row,
                        None,
                        catalog.demotion,
                        snapshot.now,
                    ),
                    role: agent.role.clone(),
                    signals: catalog
                        .tasks
                        .iter()
                        .filter_map(|(name, task)| {
                            live_signal(name, task.entry(), task.source(), &instance, agent)
                        })
                        .map(|signal| LiveSignal {
                            fired: catalog.runs.get(&signal.name).and_then(|stats| {
                                stats.last.as_ref().map(|last| SignalFire {
                                    at: last.at,
                                    result: last.result,
                                    runs: stats.runs,
                                })
                            }),
                            heard: catalog
                                .runs
                                .get(&signal.name)
                                .and_then(|stats| stats.heard.clone()),
                            ..signal
                        })
                        .collect(),
                    handle: rimz::address::agent_handle(agent, &peers, false),
                    name: agent.name.clone(),
                    kind: agent.kind.to_string(),
                    status,
                    phase,
                    context_fill_pct: agent.context_fill_pct(),
                    activity: render::agent_activity_line(agent, card),
                    last_activity_at: row.map_or(agent.last_activity, |row| row.last_activity),
                    idle_since: agent_idle_since(agent, row),
                    cost_usd: effort_by_session
                        .get(&agent.agent_id)
                        .and_then(|effort| effort.cost_usd),
                }
            })
            .collect::<Vec<_>>();
        let mut status_counts = BTreeMap::new();
        for member in &members {
            *status_counts
                .entry(member.status.as_str().to_owned())
                .or_default() += 1;
        }
        let state = CohortState::for_cohort(
            snapshot,
            &cohort,
            members.iter().map(|member| member.status),
        );
        let last_activity_at = members.iter().map(|member| member.last_activity_at).max();
        let idle_since = members.iter().map(|member| member.idle_since).max();
        let role_rank = |member: &LiveMember| {
            team.and_then(|team| {
                team.roles
                    .iter()
                    .position(|binding| Some(&binding.role) == member.role.as_ref())
            })
            .unwrap_or(usize::MAX)
        };
        members.sort_by(|left, right| {
            role_rank(left)
                .cmp(&role_rank(right))
                .then_with(|| left.handle.cmp(&right.handle))
        });
        by_team
            .entry(instance.team().to_owned())
            .or_default()
            .push(LiveInstance {
                channel: instance.lane_text().to_owned(),
                instance: instance.clone(),
                state,
                status_counts,
                last_activity_at,
                idle_since,
                members,
                worktree,
                branch,
                isolation,
                shared_dir: catalog.shared_dir.to_path_buf(),
                stages: team.map(Team::pipeline_stages).unwrap_or_default(),
                stage,
                pr,
                memory,
            });
    }
    by_team
}

fn unique_value<T: Eq>(mut values: impl Iterator<Item = Option<T>>) -> Option<T> {
    let first = values.next()??;
    values
        .all(|value| value.as_ref() == Some(&first))
        .then_some(first)
}

fn live_signal(
    name: &str,
    entry: &TaskEntry,
    source: TaskSource,
    instance: &rimz::ids::TeamInstanceId,
    agent: &AgentState,
) -> Option<LiveSignal> {
    let target = entry.wait.as_ref()?;
    if source != TaskSource::Instance
        || entry.team.as_ref().is_none_or(|team| team != instance)
        || !rimz::harness::schedule::pending::wait_for(&target.kind, &target.session, agent)
    {
        return None;
    }
    Some(LiveSignal {
        name: name.to_owned(),
        selector: entry.signal.clone()?,
        matches: entry.matches.clone().unwrap_or_default(),
        fired: None,
        heard: None,
    })
}

fn write_catalog(
    w: &mut impl Write,
    reports: &[TeamReport],
    theme: &ThemeConfig,
    now: jiff::Timestamp,
) -> Result<()> {
    if reports.is_empty() {
        writeln!(w, "No teams defined.")?;
        writeln!(w, "Install teams with: rimz packs install crew")?;
        writeln!(w, "Guide: docs/guide/teams.md")?;
        return Ok(());
    }
    let instances = reports
        .iter()
        .flat_map(|report| &report.instances)
        .collect::<Vec<_>>();
    let attention = instances
        .iter()
        .flat_map(|instance| instance_attention(instance, now))
        .collect::<Vec<_>>();
    let mut summary = vec![format!(
        "{} cohort{}",
        instances.len(),
        if instances.len() == 1 { "" } else { "s" }
    )];
    if !attention.is_empty() {
        summary.push(format!(
            "{} {} you",
            attention.len(),
            if attention.len() == 1 {
                "needs"
            } else {
                "need"
            }
        ));
    }
    for state in [
        CohortState::Working,
        CohortState::Sleeping,
        CohortState::Idle,
        CohortState::Done,
    ] {
        let count = instances
            .iter()
            .filter(|instance| instance.state == state)
            .count();
        if count > 0 {
            summary.push(format!("{count} {}", state.as_str()));
        }
    }
    summary.push("whole room".into());
    writeln!(w, "{}", summary.join(" · "))?;
    render::needs_you(w, &attention, now)?;
    if attention.is_empty() {
        writeln!(w)?;
    }

    let mut rows = reports
        .iter()
        .flat_map(|report| {
            report
                .instances
                .iter()
                .map(Some)
                .chain((report.instances.is_empty() && report.error.is_some()).then_some(None))
                .map(move |instance| (report, instance))
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(report, instance)| {
        let rank = if report.error.is_some() {
            0
        } else {
            instance.map_or(0, |instance| {
                if instance
                    .stage
                    .as_ref()
                    .is_some_and(|stage| stage.name == rimz::config::DONE_STAGE)
                {
                    return 7;
                }
                if missing_owner(instance).is_some()
                    || instance
                        .members
                        .iter()
                        .any(|member| member.needs_you.is_some())
                {
                    return 1;
                }
                match instance.state {
                    CohortState::Blocked => 2,
                    CohortState::Paused => 3,
                    CohortState::Idle => 4,
                    CohortState::Working => 5,
                    CohortState::Sleeping => 6,
                    CohortState::Done => 7,
                }
            })
        };
        (
            rank,
            instance
                .and_then(|instance| instance.last_activity_at)
                .unwrap_or(now),
            report.name.as_str(),
            instance.map(|instance| instance.channel.as_str()),
        )
    });
    let mut table = render::Table::new(["TEAM", "LANE", "STAGE", "STATUS", "PR"])
        .max_width(render::terminal_columns(120));
    let glyph = rimz::theme::theme_glyphs(theme);
    let has_rows = !rows.is_empty();
    for (report, instance) in rows {
        let state = instance.map_or_else(
            || "ready".to_owned(),
            |instance| super::show::state_with_age(instance.state, instance.idle_since, now),
        );
        let status = if let Some(error) = &report.error {
            format!("broken: {error}")
        } else if !report.defined {
            format!("{state} · not defined")
        } else {
            state
        };
        let pr = instance.and_then(|instance| instance.pr.as_ref());
        let mut pr_text = pr
            .and_then(|pr| pr.number)
            .map(|number| format!("#{number}"))
            .unwrap_or_default();
        let mut pr_style = render::palette::accent();
        if let Some(ci) = pr
            .filter(|pr| pr.state != Some(WorktreePrState::Closed))
            .and_then(|pr| pr.ci)
        {
            let role = match ci {
                WorktreeCi::Passing => rimz::config::GlyphRole::WorktreeCiPassing,
                WorktreeCi::Pending => rimz::config::GlyphRole::WorktreeCiPending,
                WorktreeCi::Failing => rimz::config::GlyphRole::WorktreeCiFailing,
            };
            if !pr_text.is_empty() {
                pr_text.push(' ');
            }
            pr_text.push_str(&glyph(role));
            pr_style = ci_style(ci);
        }
        table.row([
            render::cell(&report.name).fg(render::palette::accent()),
            render::cell(
                instance
                    .map(|instance| format!("#{}", instance.channel))
                    .unwrap_or_else(|| "-".to_owned()),
            )
            .dash(),
            render::cell(
                instance
                    .and_then(|instance| super::show::stage_with_age(instance, now))
                    .unwrap_or_else(|| "-".to_owned()),
            )
            .dash(),
            render::cell(status).fg(if report.error.is_some() {
                render::palette::alarm()
            } else {
                render::palette::muted()
            }),
            render::cell(if pr_text.is_empty() {
                "-".to_owned()
            } else {
                pr_text
            })
            .fg(pr_style)
            .dash(),
        ]);
    }
    if has_rows {
        table.render(w)?;
    }
    if reports
        .iter()
        .all(|report| report.source.as_deref() == Some("built-in"))
    {
        writeln!(w)?;
        writeln!(
            w,
            "No installed teams. Install teams with: rimz packs install crew"
        )?;
        writeln!(w, "Guide: docs/guide/teams.md")?;
    }
    let inactive = reports
        .iter()
        .filter(|report| report.instances.is_empty() && report.error.is_none())
        .map(|report| report.name.as_str())
        .collect::<Vec<_>>();
    if !inactive.is_empty() {
        writeln!(w, "no live cohort: {}", inactive.join(", "))?;
    }
    Ok(())
}

fn missing_owner(instance: &LiveInstance) -> Option<&StageReport> {
    instance
        .stage
        .as_ref()
        .filter(|stage| stage.name != rimz::config::DONE_STAGE && stage.owner_live == Some(false))
}

fn instance_attention(instance: &LiveInstance, now: jiff::Timestamp) -> Vec<render::NeedsYouRow> {
    let mut rows = instance
        .members
        .iter()
        .filter_map(|member| {
            let attention = member.needs_you.as_ref()?;
            Some(render::NeedsYouRow {
                handle: format!("{}#{}", member.handle, instance.channel),
                kind: Some(member.kind.clone()),
                status: Some(attention.status),
                since: attention.since,
                reason: attention.reason.clone(),
            })
        })
        .collect::<Vec<_>>();
    if let Some(stage) = missing_owner(instance)
        && let Some(owner) = &stage.owner
    {
        rows.push(render::NeedsYouRow {
            handle: format!("@{owner}#{}", instance.channel),
            kind: None,
            status: None,
            since: stage.since.or(instance.last_activity_at).unwrap_or(now),
            reason: Some(stage.since.map_or_else(
                || stage.name.clone(),
                |since| format!("{} for {}", stage.name, render::age_short(since, now)),
            )),
        });
    }
    rows
}

pub(super) fn stage_label(stage: &StageReport) -> String {
    stage.owner.as_ref().map_or_else(
        || stage.name.clone(),
        |owner| {
            format!(
                "{} (@{owner}{})",
                stage.name,
                if stage.owner_live == Some(false) {
                    ", not live"
                } else {
                    ""
                }
            )
        },
    )
}

pub(super) fn ci_style(ci: WorktreeCi) -> anstyle::Style {
    match ci {
        WorktreeCi::Passing => render::palette::good(),
        WorktreeCi::Pending => render::palette::warn(),
        WorktreeCi::Failing => render::palette::alarm(),
    }
}

fn team_source(
    project_root: &Path,
    name: &str,
    repo_source: Option<&Path>,
    sources: &AgentSpecSources,
) -> Option<String> {
    if let Some(path) = repo_source {
        return Some(path.display().to_string());
    }
    let config_root = rimz::disk::paths::rimz_home();
    let repo = project_root.join(".rimz/config.toml");
    if rimz::trust::status_with_roots(project_root, &config_root)
        .is_ok_and(|report| report.state == rimz::trust::TrustState::Trusted)
        && file_defines_team(&repo, name)
    {
        return Some(repo.display().to_string());
    }
    if let Some(path) = sources.team(name) {
        return Some(path.display().to_string());
    }
    (name == "peer").then(|| "built-in".to_owned())
}

fn file_defines_team(path: &Path, name: &str) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|value| value.get("agents")?.get("teams")?.get(name).cloned())
        .is_some()
}

#[cfg(test)]
mod tests;
