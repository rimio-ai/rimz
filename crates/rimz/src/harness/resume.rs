//! Launch and rebirth resume planning: turn the durable agent rollup into flat
//! or team tabs a session re-seeds.
//!
//! When the CLI admits agent recovery for a reborn room — a machine reboot or
//! mux crash — the agents' processes are gone, but the store remembers them.
//! The caller scopes the audit rollup to the producer's persisted live roster,
//! then this module plans one tab per named team cohort and one single-pane tab
//! per remaining root agent, so the next birth can recover where the user left
//! off instead of empty.
//!
//! Recovery planning stays pure over supplied rollups and filesystem predicates. One
//! ordered recovery plan and materializer serve room rebirth and explicit lane
//! resume; the mux still receives only compiled tabs. Explicit named-team resume
//! also reads pending boards when no prior member matches.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use crate::Store;
use crate::agents::PermissionMode;
use crate::agents::find_definition;
use crate::agents::{AgentState, LocalSessionObservation};
use crate::config::effective::ProfileScope;
use crate::config::{AccountsConfig, CommandsConfig, ProfilesConfig, TeamsConfig};
use crate::disk::paths::RuntimePaths;
use crate::harness::plan::{
    CarriedRun, CohortCell, CohortResumePlan, CohortSeed, LayoutPaneParams, LayoutRunParams,
    ResumeLaunchIdentity, ResumeLaunchPosture, cohort_cells, compile_layout_panes,
    launch_identity_requests,
};
use crate::harness::spec::{LayoutSpec, TuningSource};
use crate::ids::{
    AgentKind, AgentSessionId, LaneName, LoginName, PaneId, TeamInstanceId, WorkspaceId,
};
use crate::mux::ResumeTab;
use crate::store::runtime::AgentLiveness;
use crate::store::writer::AgentLaunchScope;

/// One local worktree available to lane resume resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneWorktree {
    pub name: String,
    pub path: PathBuf,
    pub branch: Option<String>,
}

/// User-facing way to select lane resume work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaneResumeSelector {
    List,
    Scope(String),
    Current,
}

/// Effective launch configuration a lane resume restores against: the team and
/// profile definitions its closed members relaunch from.
#[derive(Clone)]
pub struct LaneRestoreConfig {
    pub profiles: ProfilesConfig,
    pub subagent_profiles: ProfilesConfig,
    pub commands: CommandsConfig,
    /// A launch with no flags under tier availability keyed by login, which each member's cell is
    /// chosen under.
    pub selection: crate::config::Selection,
    effective: crate::config::effective::LaunchAgents,
    failed_definitions: BTreeMap<String, String>,
}

impl std::fmt::Debug for LaneRestoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaneRestoreConfig")
            .field("teams", &self.effective.teams)
            .field("profiles", &self.profiles)
            .field("subagent_profiles", &self.subagent_profiles)
            .field("commands", &self.commands)
            .field("selection", &self.selection)
            .field("failed_definitions", &self.failed_definitions)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl Default for LaneRestoreConfig {
    fn default() -> Self {
        Self::from_test_tables(
            TeamsConfig::default(),
            ProfilesConfig::default(),
            CommandsConfig::default(),
            crate::config::Selection::default(),
        )
    }
}

impl LaneRestoreConfig {
    #[cfg(test)]
    fn from_test_tables(
        teams: TeamsConfig,
        profiles: ProfilesConfig,
        commands: CommandsConfig,
        selection: crate::config::Selection,
    ) -> Self {
        Self {
            profiles,
            subagent_profiles: ProfilesConfig::default(),
            commands,
            selection,
            effective: crate::config::effective::LaunchAgents::from_test_teams(teams),
            failed_definitions: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    fn teams(&self) -> &TeamsConfig {
        &self.effective.teams
    }

    #[cfg(test)]
    fn clear_teams(&mut self) {
        self.effective.teams.0.clear();
        self.effective.machine_teams.0.clear();
    }

    /// The trust-filtered effective launch config for one workspace.
    pub fn load(
        machine: &crate::config::MachineConfig,
        project_root: &Path,
        unavailable: impl Fn(&str, Option<&LoginName>, &str) -> Option<crate::agents::TierSkipReason>
        + Send
        + Sync
        + 'static,
    ) -> anyhow::Result<Self> {
        Self::load_with_roots(
            machine,
            project_root,
            &crate::disk::paths::rimz_home(),
            unavailable,
        )
    }

    fn load_with_roots(
        machine: &crate::config::MachineConfig,
        project_root: &Path,
        config_root: &Path,
        unavailable: impl Fn(&str, Option<&LoginName>, &str) -> Option<crate::agents::TierSkipReason>
        + Send
        + Sync
        + 'static,
    ) -> anyhow::Result<Self> {
        let launch = crate::config::effective::load_with_roots(machine, project_root, config_root)?;
        let failed_definitions = launch.machine_failed_definitions();
        Ok(Self {
            profiles: launch.profiles.clone(),
            subagent_profiles: launch.subagent_profiles.clone(),
            commands: machine.agents.commands.clone(),
            selection: crate::config::Selection::new(&machine.tiers)
                .availability_by_login(unavailable),
            effective: launch,
            failed_definitions,
        })
    }
}

/// Pure facts needed to decide one lane resume request.
#[derive(Clone, Debug)]
pub struct LaneResumeRequest<'a> {
    pub selector: LaneResumeSelector,
    pub fresh: bool,
    pub agents: &'a [AgentState],
    pub worktrees: &'a [LaneWorktree],
    pub current_root: &'a Path,
    pub project_root: &'a Path,
    pub workspace_id: &'a WorkspaceId,
    pub max: usize,
    pub rimz_bin: &'a Path,
    pub runtime: &'a RuntimePaths,
    /// The machine's account declarations, used to resolve each recorded session's stamped
    /// account.
    pub accounts: &'a AccountsConfig,
}

impl<'a> LaneResumeRequest<'a> {
    /// The planning environment this lane request implies, against the profiles
    /// its members replay posture from.
    fn context(&self, restore: &'a LaneRestoreConfig) -> ResumeContext<'a> {
        ResumeContext {
            in_place: false,
            project_root: Some(self.project_root),
            workspace_id: self.workspace_id,
            rimz_bin: self.rimz_bin,
            runtime: self.runtime,
            profiles: &restore.profiles,
            subagent_profiles: &restore.subagent_profiles,
            selection: &restore.selection,
            max: self.max,
            accounts: self.accounts,
        }
    }
}

/// One row in the root-level lane resume listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneSummary {
    pub path: PathBuf,
    pub label: String,
    pub members: usize,
    pub live: usize,
    pub freshest: Timestamp,
}

/// Why lane qualification or planning cannot proceed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LaneResumeError {
    #[error("no lane '{scope}' in this workspace")]
    Unknown { scope: String },
    #[error(
        "worktree for '{scope}' was removed; recreate it with rimz agents <spec> -w {worktree}"
    )]
    Removed { scope: String, worktree: String },
    #[error("nothing to resume in '{scope}'")]
    Nothing { scope: String },
    #[error("cannot relaunch '{scope}' fresh with live members {labels}; stop them with rimz agents stop, or resume without --fresh", labels = .labels.join(", "))]
    FreshMembersLive { scope: String, labels: Vec<String> },
    #[error(
        "no saved team shape in '{scope}'; resume without --fresh, or launch with rimz agents <spec> -w {worktree}"
    )]
    FreshNoShape { scope: String, worktree: String },
    #[error(
        "no restorable team in '{scope}' to relaunch fresh{notices}\nlaunch with:\n{commands}",
        notices = .warnings.iter().map(|warning| format!("\n{warning}")).collect::<String>(),
        commands = .specs.join("\n")
    )]
    FreshNoTeam {
        scope: String,
        specs: Vec<String>,
        warnings: Vec<String>,
    },
    #[error("live lane has no focus candidate")]
    LiveNoFocus,
    #[error("live lane agent has no bound pane")]
    LiveNoPane,
    #[error("{message}")]
    RestoreConfig { message: String },
    #[error(transparent)]
    AccountUnavailable(#[from] RelaunchLoginErr),
}

/// All-closed lane plan awaiting durable identity allocation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FreshTeamTab<'a> {
    pub(crate) team: &'a str,
    pub(crate) is_machine_tier: bool,
    pub(crate) cwd: &'a Path,
    pub(crate) layout: &'a LayoutSpec,
    pub(crate) seeds: &'a [CohortSeed],
}

#[derive(Clone, Debug, PartialEq)]
pub struct LaneRestorePlan {
    recovery: RecoveryPlan,
    discovery_skipped: Vec<LocalSessionObservation>,
    discovered_logins: Vec<(AgentKind, Option<LoginName>)>,
    preflight_kinds: Vec<AgentKind>,
}

impl LaneRestorePlan {
    pub fn skipped(&self) -> &[ResumeSkip] {
        &self.recovery.skipped
    }

    /// Profile and team degradations reported before materialization.
    pub fn warnings(&self) -> &[String] {
        &self.recovery.warnings
    }

    pub fn discovery_skipped(&self) -> &[LocalSessionObservation] {
        &self.discovery_skipped
    }

    /// Locally discovered provider sessions this plan resumes, paired with each
    /// observation's stamped account.
    pub fn discovered_logins(&self) -> &[(AgentKind, Option<LoginName>)] {
        &self.discovered_logins
    }

    pub fn has_fresh_seats(&self) -> bool {
        self.recovery.entries.iter().any(|entry| {
            let RecoveryEntry::Team(planned) = entry else {
                return false;
            };
            planned
                .cohort
                .seeds
                .iter()
                .any(|seed| matches!(seed, CohortSeed::Fresh))
        })
    }

    pub(crate) fn fresh_team_tabs(&self) -> Vec<FreshTeamTab<'_>> {
        self.recovery
            .entries
            .iter()
            .filter_map(|entry| {
                let RecoveryEntry::Team(planned) = entry else {
                    return None;
                };
                planned
                    .cohort
                    .seeds
                    .iter()
                    .any(|seed| matches!(seed, CohortSeed::Fresh))
                    .then_some(FreshTeamTab {
                        team: &planned.team,
                        is_machine_tier: planned.is_machine_tier,
                        cwd: &planned.cwd,
                        layout: &planned.layout,
                        seeds: &planned.cohort.seeds,
                    })
            })
            .collect()
    }

    pub(crate) fn apply_fresh_team_seats(
        &mut self,
        tabs: impl IntoIterator<Item = Vec<(crate::harness::spec::AgentCell, LoginName)>>,
    ) -> anyhow::Result<()> {
        let mut updates = tabs.into_iter();
        for entry in &mut self.recovery.entries {
            let RecoveryEntry::Team(planned) = entry else {
                continue;
            };
            if !planned
                .cohort
                .seeds
                .iter()
                .any(|seed| matches!(seed, CohortSeed::Fresh))
            {
                continue;
            }
            let replacements = updates.next().ok_or_else(|| {
                anyhow::anyhow!("fresh team seat writeback returned fewer tabs than planned")
            })?;
            let mut replacement_iter = replacements.into_iter();
            let mut logins = Vec::new();
            for (cell, seed) in planned.layout.agent_cells_mut().zip(&planned.cohort.seeds) {
                if !matches!(seed, CohortSeed::Fresh) {
                    continue;
                }
                let (new_cell, login) = replacement_iter.next().ok_or_else(|| {
                    anyhow::anyhow!("fresh team seat writeback returned fewer seats than planned")
                })?;
                *cell = new_cell;
                logins.push(login);
            }
            planned.fresh_logins = logins;
        }
        self.refresh_preflight_kinds();
        Ok(())
    }

    fn refresh_preflight_kinds(&mut self) {
        let mut kinds = Vec::new();
        for entry in &self.recovery.entries {
            match entry {
                RecoveryEntry::Team(planned) => {
                    kinds.extend(planned.layout.agent_kinds().map(AgentKind::new_unchecked));
                }
                RecoveryEntry::Flat(planned) => {
                    kinds.extend(planned.resumed.iter().map(|(kind, _)| kind.clone()));
                }
            }
        }
        self.preflight_kinds = kinds;
    }

    /// Materialize team entries strictly, retaining each tab's replacement keys.
    pub fn materialize(
        self,
        store: &Store,
        session_name: &str,
    ) -> anyhow::Result<MaterializedRecovery> {
        self.recovery
            .materialize(session_name, RecoveryMaterializer::Strict(store))
    }
}

/// Boundary work chosen by lane resume policy.
#[derive(Clone, Debug, PartialEq)]
pub enum LaneResumeAction {
    List {
        lanes: Vec<LaneSummary>,
    },
    /// The lane is live: focus the agent `(kind, launch)`, whose pane the caller finds.
    Focus {
        lane_label: String,
        kind: AgentKind,
        launch: AgentSessionId,
    },
    SplitClosed {
        lane_label: String,
        cwd: PathBuf,
        /// The pin the split panes carry: the lane's [`crate::ids::Lane::pin_name`].
        channel: Option<LaneName>,
        target_pane_id: PaneId,
        commands: Vec<crate::mux::PaneCmd>,
        skipped: Vec<ResumeSkip>,
        warnings: Vec<String>,
        live_labels: Vec<String>,
        preflight_kinds: Vec<AgentKind>,
        resumed: BTreeSet<(AgentKind, AgentSessionId)>,
    },
    RestoreClosed {
        lane_label: String,
        cwd: PathBuf,
        plan: LaneRestorePlan,
    },
}

impl LaneResumeAction {
    /// Recorded sessions this action actually restores, excluding historical,
    /// discovered, and skipped rows.
    pub fn agents_needing_preflight<'a>(&self, agents: &'a [AgentState]) -> Vec<&'a AgentState> {
        let resumed = match self {
            Self::SplitClosed { resumed, .. } => resumed.clone(),
            Self::RestoreClosed { plan, .. } if plan.discovered_logins.is_empty() => {
                plan.recovery.resumed_keys()
            }
            Self::RestoreClosed { .. } | Self::List { .. } | Self::Focus { .. } => {
                return Vec::new();
            }
        };
        agents
            .iter()
            .filter(|agent| resumed.contains(&(agent.kind.clone(), agent.agent_id.clone())))
            .collect()
    }

    /// Provider kinds callers validate before any mux or durable allocation.
    pub fn agent_kinds_needing_preflight(&self) -> &[AgentKind] {
        match self {
            Self::SplitClosed {
                preflight_kinds, ..
            } => preflight_kinds,
            Self::RestoreClosed { plan, .. } => &plan.preflight_kinds,
            Self::List { .. } | Self::Focus { .. } => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedLane {
    display: String,
    path: PathBuf,
    channel: Option<LaneName>,
    worktree_name: String,
}

/// Why a candidate agent was not resumed — surfaced in the start report so a
/// skipped agent stays visible rather than silently lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResumeSkipReason {
    /// The checkout is absent; recovery keeps the agent until a drop decision.
    WorktreeGone,
    /// The kind resumes, but the session id is still the provisional launch placeholder
    /// ([`crate::ids::AgentSessionId::is_provisional`]): the provider has not reported a
    /// session yet, so there is none to resume.
    SessionNotRecorded,
    /// The agent's kind has no resume CLI
    /// (`crate::agents::capabilities::LaunchCapability::resume_command`).
    NoResumeSupport,
    /// The session id names a conversation the provider never persisted, so
    /// there is nothing to resume.
    NoConversation,
    /// Dropped to stay within the resume cap.
    OverCap,
    /// The profile now requires system-prompt replacement that the provider
    /// cannot express.
    PromptUnsupported,
    /// The session's or fresh seat's account refuses a launch.
    AccountUnavailable,
    /// The scoped view cannot run on this host.
    SandboxUnavailable,
    /// A launch precondition in machine configuration cannot be satisfied.
    ConfigurationUnavailable,
    /// A fresh lane restores team tabs, not standalone roots.
    FreshRelaunch(String),
    /// An explicit launch override cannot be applied to this session.
    OverrideRejected(String),
    /// The exec request artifact could not be prepared.
    ExecRequestUnavailable(String),
}

impl ResumeSkipReason {
    pub fn label(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::WorktreeGone => "worktree gone",
            Self::SessionNotRecorded => "no session recorded yet",
            Self::NoResumeSupport => "no resume CLI",
            Self::NoConversation => "no saved conversation",
            Self::OverCap => "over the resume cap",
            Self::PromptUnsupported => "no prompt replacement",
            Self::AccountUnavailable => "account unavailable",
            Self::SandboxUnavailable => "scoped view unavailable",
            Self::ConfigurationUnavailable => "configuration unavailable",
            Self::FreshRelaunch(spec) => {
                return format!("no saved team to restore; relaunch with {spec}").into();
            }
            Self::OverrideRejected(reason) => return reason.as_str().into(),
            Self::ExecRequestUnavailable(reason) => {
                return format!("exec request unavailable: {reason}").into();
            }
        }
        .into()
    }
}

/// A candidate that the planner deliberately did not resume, with the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeSkip {
    pub label: String,
    pub reason: ResumeSkipReason,
}

/// The planner's launch posture a relaunched session replays, with the reason it degraded when its
/// stored profile no longer applies.
///
/// A profile is durable, named configuration, so a session that launched as
/// `@planner` comes back as a planner. A launch with a durable record replays
/// the record's model and effort, and fast mode where supported; a record
/// with no model, no saved base, and no tier stamp relaunches with none, even
/// over a profile, a profile it builds on, or a team role that has since
/// gained a model.
/// A record without effort takes the profile's declared effort and saves it on
/// relaunch. A kind without an effort flag drops either effort on replay,
/// without a warning, and saves none. Without a record, one-off `--model` /
/// `--effort` flags typed at the original launch stay out. A resume may pass its own
/// `--model`, `--effort`, `--fast` / `--no-fast`, and `--ask` / `--auto-approve` / `--yolo`; the
/// exec wrapper records the model, effort, and fast mode it launched with, so a
/// later resume replays them, and `--isolation` is recorded the same way.
///
/// When resolution fails, the posture degrades to bare (no harness base), except that a
/// degradation discarding a legacy `LaunchRecord::agent` value replays the record's saved
/// model and effort whenever they settle on the session's kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResumePosture {
    pub launch: ResumeLaunchPosture,
    /// Set when the configured posture cannot apply and the result degrades to bare (retaining
    /// saved model and effort only when discarding a legacy `LaunchRecord::agent` value, where
    /// they settle on the session's kind).
    /// Unattended recovery prints it and continues; restart and fork escalate
    /// [`PostureDegrade::KindChanged`] because switching providers under a
    /// running agent is a decision the user makes, not a fallback.
    pub degraded: Option<PostureDegrade>,
}

/// Why the configured launch or requested override cannot produce a resume posture.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PostureDegrade {
    #[error("resume override refused: {reason}")]
    OverrideRejected { reason: String },
    #[error("profile `{profile}` no longer resolves ({reason})")]
    Unresolved { profile: String, reason: String },
    #[error("profile `{profile}` now resolves to {now}, but this session is {was}")]
    KindChanged {
        profile: String,
        was: AgentKind,
        now: AgentKind,
    },
    #[error("profile `{profile}` prompt file is missing ({reason})")]
    PromptFileMissing { profile: String, reason: String },
    #[error("profile `{profile}` prompt replacement is unsupported ({reason})")]
    PromptUnsupported { profile: String, reason: String },
    #[error("{reason}")]
    TeamPromptRejected { reason: String },
    #[error(transparent)]
    IncompatibleHarness(#[from] crate::config::HarnessRefusal),
}

impl ResumePosture {
    /// The resolved posture, or the bare posture carrying why resolution failed, along with any
    /// recorded `loop_section`, supported `code_mode` (plus its bare switch argv), and (when
    /// discarding a legacy `LaunchRecord::agent` value) the record's saved model and effort if
    /// they settle on the session's kind.
    fn degrade_to_bare(
        request: PostureRequest<'_>,
        resolved: Result<ResumeLaunchPosture, PostureDegrade>,
        harness: Option<crate::agents::Runtime>,
        models: &crate::config::models::ModelsConfig,
    ) -> Self {
        match resolved {
            Ok(launch) => Self {
                launch,
                degraded: None,
            },
            Err(reason) => {
                let replay = request
                    .record
                    .map(|record| record.replay_harness(request.kind.as_str()));
                let effective_harness = harness
                    .filter(|rt| rt.kind() == request.kind.as_str())
                    .or_else(|| replay.as_ref().and_then(|replay| replay.runtime));
                let discarded_legacy_agent =
                    replay.and_then(|replay| replay.discarded_legacy_agent);
                let mut launch = bare_posture(request.stamped_mode, request.kind);
                launch.middleware = request.stamped_middleware.cloned().map(Box::new);
                launch.labels = request.stamped_labels.cloned().unwrap_or_default();
                if let Some(harness) = effective_harness {
                    harness.apply_variant_args(&mut launch.args);
                }
                let code_mode = request
                    .record
                    .and_then(|record| record.code_mode)
                    .filter(|_| {
                        find_definition(request.kind.as_str()).is_some_and(|adapter| {
                            adapter.spec().launch.presets.code_mode
                                != crate::agents::definition::CodeModeSwitch::Unsupported
                        })
                    });
                if let Some(on) = code_mode {
                    launch.code_mode = Some(on);
                    launch.tuning.code_mode = Some(TuningSource::Recorded);
                    if let Ok((args, _)) = crate::agents::render_launch_tool_args(
                        request.kind.as_str(),
                        None,
                        Some(on),
                    ) {
                        launch.args.extend(args);
                    }
                }
                if discarded_legacy_agent.is_some()
                    && let Some(record) = request.record
                {
                    apply_degraded_legacy_tuning(&mut launch, request.kind, record, models);
                }
                let loop_section = request
                    .record
                    .and_then(|record| record.loop_section.clone());
                let harness_name = effective_harness.map(|rt| rt.name().to_owned());
                launch.record = if discarded_legacy_agent.is_some() {
                    request.record.map(|record| {
                        let mut converted = record.clone();
                        converted.harness = harness_name;
                        converted.agent = None;
                        converted.code_mode = code_mode;
                        converted.loop_section = loop_section;
                        Box::new(converted)
                    })
                } else {
                    (harness_name.is_some() || loop_section.is_some() || code_mode.is_some()).then(
                        || {
                            Box::new(crate::agents::LaunchRecord {
                                harness: harness_name,
                                code_mode,
                                loop_section,
                                ..Default::default()
                            })
                        },
                    )
                };
                launch.discarded_legacy_agent = discarded_legacy_agent;
                launch.degraded_to_bare = true;
                Self {
                    launch,
                    degraded: Some(reason),
                }
            }
        }
    }
}

/// Replay a degraded legacy record's saved model and effort through the same preset path a
/// resolved replay uses, committing only when the tuning settles on `kind`. Called before
/// `launch.record` is attached so `normalize_cell_preset` does not rewrite the converted record.
fn apply_degraded_legacy_tuning(
    launch: &mut ResumeLaunchPosture,
    kind: &AgentKind,
    record: &crate::agents::LaunchRecord,
    models: &crate::config::models::ModelsConfig,
) {
    if record.model.is_none() && record.effort.is_none() {
        return;
    }
    let Some(adapter) = find_definition(kind.as_str()) else {
        return;
    };
    let mut cell = launch.clone().into_cell(kind.clone(), None);
    cell.launch.model.clone_from(&record.model);
    cell.launch.effort.clone_from(&record.effort);
    if apply_record_preset_args(&mut cell.args, adapter, record, None, models).is_err()
        || settle_cell_preset(&mut cell, adapter, models).is_err()
    {
        return;
    }
    launch.args = cell.args;
    launch.model = cell.launch.model;
    launch.effort = cell.launch.effort;
    if launch.effort.is_some() {
        launch.tuning.effort = Some(TuningSource::Recorded);
    }
}

/// Render a saved record's model, effort, and optional fast toggle onto `args`, replacing any
/// prior model or effort flags the record overrides.
fn apply_record_preset_args(
    args: &mut Vec<String>,
    adapter: &crate::agents::AgentDefinition,
    record: &crate::agents::LaunchRecord,
    fast: Option<bool>,
    models: &crate::config::models::ModelsConfig,
) -> Result<(), crate::harness::plan::LaunchFinalizeError> {
    let preset = crate::agents::LaunchPreset {
        model: record.model.clone(),
        effort: record.effort.clone(),
        fast,
        ..Default::default()
    };
    let mut replaced = Vec::new();
    if record.model.is_some() {
        replaced.push(crate::agents::PresetField::Model);
    }
    if record.effort.is_some() {
        replaced.push(crate::agents::PresetField::Effort);
    }
    crate::harness::plan::apply_preset_args(args, adapter, &preset, &replaced, None, models)
}

/// Normalize a replay cell's preset against `adapter` and re-render any rendered effort arg that
/// settled for the final model.
fn settle_cell_preset(
    cell: &mut crate::harness::spec::AgentCell,
    adapter: &crate::agents::AgentDefinition,
    models: &crate::config::models::ModelsConfig,
) -> Result<(), crate::harness::plan::LaunchFinalizeError> {
    let model = cell.launch.model.clone();
    let rendered_effort = cell.launch.effort.is_some();
    crate::harness::plan::normalize_cell_preset(cell, adapter, model.as_deref(), models);
    if rendered_effort {
        crate::harness::plan::settle_effort_arg(cell, adapter, models)?;
    }
    Ok(())
}

/// Replay a bare row's requested mode, or settle its provider default.
fn bare_posture(stamped_mode: Option<PermissionMode>, kind: &AgentKind) -> ResumeLaunchPosture {
    let mut posture = ResumeLaunchPosture {
        args: stamped_mode
            .zip(find_definition(kind.as_str()))
            .map(|(mode, adapter)| adapter.spec().launch.permission_args(mode))
            .unwrap_or_default(),
        mode: stamped_mode,
        ..Default::default()
    };
    if let Some(adapter) = find_definition(kind.as_str()) {
        posture.mode =
            adapter
                .spec()
                .launch
                .settle_permission_mode(&mut posture.args, stamped_mode, None);
    }
    posture
}

/// The durable facts a resumed session offers when looking up its posture.
#[derive(Clone, Copy, Debug)]
pub struct PostureRequest<'a> {
    pub record: Option<&'a crate::agents::LaunchRecord>,
    pub profile: Option<&'a str>,
    pub kind: &'a AgentKind,
    /// The permission mode recorded on the original launch event.
    pub stamped_mode: Option<PermissionMode>,
    pub stamped_tier: Option<&'a crate::agents::TierStamp>,
    pub stamped_middleware: Option<&'a crate::agents::MiddlewareStamp>,
    pub stamped_labels: Option<&'a BTreeSet<String>>,
}

#[cfg(test)]
pub(crate) fn resolve_posture(
    request: PostureRequest<'_>,
    profiles: &ProfilesConfig,
    fallback: Option<&ProfilesConfig>,
) -> ResumePosture {
    resolve_posture_under(
        request,
        profiles,
        fallback,
        &crate::config::Selection::default(),
    )
}

/// Resolve a stored profile name back into the posture it launches with.
///
/// `profiles` is the effective, trust-filtered set from
/// [`crate::config::effective::load`], which has already rooted prompt paths at
/// their config source.
///
/// Recovery paths run unattended at room birth, so this never fails: a profile
/// that is gone, broken, or now resolves to a different provider degrades to a
/// bare resume carrying a warning.
pub fn resolve_posture_under(
    request: PostureRequest<'_>,
    profiles: &ProfilesConfig,
    fallback: Option<&ProfilesConfig>,
    selection: &crate::config::Selection,
) -> ResumePosture {
    ResumePosture::degrade_to_bare(
        request,
        resolve_posture_with_role(request, profiles, fallback, None, None, selection),
        selection.harness_flag(),
        selection.tiers().models(),
    )
}

/// [`resolve_posture_under`] for a member's restart, molt, or explain: its recorded
/// team's role layers its prompts and args, and the resolved cell receives the
/// same team prompt layer as a fresh seat before prompt validation. A declared
/// layer the seat cannot receive is reported for the caller to refuse. A team
/// or role no longer configured resolves as a solo agent.
pub fn resolve_member_posture(
    request: PostureRequest<'_>,
    profiles: &ProfilesConfig,
    fallback: Option<&ProfilesConfig>,
    teams: &TeamsConfig,
    team: Option<&str>,
    role: Option<&str>,
    selection: &crate::config::Selection,
) -> ResumePosture {
    let (team, binding) = team
        .zip(role)
        .and_then(|(name, role)| {
            member_binding(teams, name, role).map(|(team, binding)| ((name, team), binding))
        })
        .unzip();
    ResumePosture::degrade_to_bare(
        request,
        resolve_posture_with_role(request, profiles, fallback, binding, team, selection),
        None,
        selection.tiers().models(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoloFallbackReason {
    TeamNotDefined,
    RolelessTeam,
    RoleNotInTeam,
    TeamPostureRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordedSeatConfig {
    Ready,
    SoloFallback(SoloFallbackReason),
    ProfileUnresolved,
}

enum SeatTeamBinding<'a> {
    Bound(&'a crate::config::Team, &'a crate::config::RoleBinding),
    Fallback(&'a TeamsConfig, SoloFallbackReason),
}

fn resolve_seat_team_binding<'a>(
    effective: &'a crate::config::effective::LaunchAgents,
    agent: Option<&AgentState>,
    peers: &[&AgentState],
    team_name: &str,
    role_name: Option<&str>,
    recorded_profile: Option<&str>,
) -> SeatTeamBinding<'a> {
    let teams = match agent {
        Some(agent) => effective.teams_for_agent(agent, peers.iter().copied()),
        None => effective.teams_for_cohort(Some(team_name), [recorded_profile]),
    };
    let Some(team) = teams.0.get(team_name) else {
        return SeatTeamBinding::Fallback(teams, SoloFallbackReason::TeamNotDefined);
    };
    if team.roles.is_empty() {
        return SeatTeamBinding::Fallback(teams, SoloFallbackReason::RolelessTeam);
    }
    let Some(binding) = role_name.and_then(|role| team.roles.iter().find(|b| b.role == role))
    else {
        return SeatTeamBinding::Fallback(teams, SoloFallbackReason::RoleNotInTeam);
    };
    SeatTeamBinding::Bound(team, binding)
}

#[expect(
    clippy::too_many_arguments,
    reason = "checks recorded seat config against effective definitions and peer cohort"
)]
pub fn check_recorded_seat_config(
    effective: &crate::config::effective::LaunchAgents,
    selection: &crate::config::Selection,
    agent: Option<&AgentState>,
    peers: &[&AgentState],
    kind: &AgentKind,
    recorded_profile: Option<&str>,
    team: Option<&str>,
    role: Option<&str>,
    is_child: bool,
) -> RecordedSeatConfig {
    let recorded_profile = recorded_profile.filter(|s| !s.is_empty());
    let scope = ProfileScope::for_launch(agent.and_then(|row| row.profile_scope), is_child);
    let record = agent.and_then(|row| row.record.as_deref());
    let stamped_mode = agent.and_then(|row| row.mode);
    let stamped_tier = agent.and_then(|row| row.tier.as_deref());
    let stamped_middleware = agent.and_then(|row| row.middleware.as_deref());
    let stamped_labels = agent.map(|row| &row.labels);
    let solo_profile_ok = |profile: &str| {
        if effective.has_profile_failure(profile) {
            return false;
        }
        let (resolved_scope, own_profiles) = scope.resolve_launch(
            Some(profile),
            &effective.profiles,
            &effective.subagent_profiles,
        );
        let fallback = (resolved_scope == ProfileScope::Subagents).then_some(&effective.profiles);
        resolve_posture_under(
            PostureRequest {
                record,
                profile: Some(profile),
                kind,
                stamped_mode,
                stamped_tier,
                stamped_middleware,
                stamped_labels,
            },
            own_profiles,
            fallback,
            selection,
        )
        .degraded
        .is_none()
    };

    if let Some(team_name) = team.filter(|s| !s.is_empty()) {
        let role_name = role.filter(|s| !s.is_empty());
        return match resolve_seat_team_binding(
            effective,
            agent,
            peers,
            team_name,
            role_name,
            recorded_profile,
        ) {
            SeatTeamBinding::Bound(resolved_team, binding) => {
                let posture_profile = recorded_profile.unwrap_or(binding.profile.as_str());
                if effective.has_profile_failure(posture_profile) {
                    return RecordedSeatConfig::ProfileUnresolved;
                }
                let (resolved_scope, own_profiles) = scope.resolve_launch(
                    Some(posture_profile),
                    &effective.profiles,
                    &effective.subagent_profiles,
                );
                let fallback =
                    (resolved_scope == ProfileScope::Subagents).then_some(&effective.profiles);
                match resolve_bound_seat_posture(
                    PostureRequest {
                        record,
                        profile: Some(posture_profile),
                        kind,
                        stamped_mode,
                        stamped_tier,
                        stamped_middleware,
                        stamped_labels,
                    },
                    own_profiles,
                    fallback,
                    binding,
                    (team_name, resolved_team),
                    selection,
                ) {
                    BoundSeatPosture::Team(_) => RecordedSeatConfig::Ready,
                    BoundSeatPosture::SoloFallback { solo, .. } if solo.degraded.is_none() => {
                        RecordedSeatConfig::SoloFallback(SoloFallbackReason::TeamPostureRejected)
                    }
                    BoundSeatPosture::SoloFallback { .. } => RecordedSeatConfig::ProfileUnresolved,
                }
            }
            SeatTeamBinding::Fallback(_, reason) => {
                if let Some(profile) = recorded_profile
                    && !crate::config::effective::is_seat_key_of(profile, team_name)
                    && !solo_profile_ok(profile)
                {
                    RecordedSeatConfig::ProfileUnresolved
                } else {
                    RecordedSeatConfig::SoloFallback(reason)
                }
            }
        };
    }

    match recorded_profile {
        Some(profile) if !solo_profile_ok(profile) => RecordedSeatConfig::ProfileUnresolved,
        _ => RecordedSeatConfig::Ready,
    }
}

fn member_binding<'a>(
    teams: &'a TeamsConfig,
    name: &str,
    role: &str,
) -> Option<(&'a crate::config::Team, &'a crate::config::RoleBinding)> {
    let team = teams.0.get(name)?;
    let binding = team.roles.iter().find(|binding| binding.role == role)?;
    Some((team, binding))
}

enum BoundSeatPosture {
    Team(ResumePosture),
    SoloFallback {
        solo: ResumePosture,
        reason: PostureDegrade,
    },
}

fn resolve_bound_seat_posture(
    request: PostureRequest<'_>,
    profiles: &ProfilesConfig,
    fallback: Option<&ProfilesConfig>,
    binding: &crate::config::RoleBinding,
    team: (&str, &crate::config::Team),
    selection: &crate::config::Selection,
) -> BoundSeatPosture {
    match resolve_posture_with_role(
        request,
        profiles,
        fallback,
        Some(binding),
        Some(team),
        selection,
    ) {
        Ok(launch) => BoundSeatPosture::Team(ResumePosture {
            launch,
            degraded: None,
        }),
        Err(reason) => BoundSeatPosture::SoloFallback {
            solo: resolve_posture_under(request, profiles, fallback, selection),
            reason,
        },
    }
}

fn resolve_posture_with_role(
    request: PostureRequest<'_>,
    profiles: &ProfilesConfig,
    fallback: Option<&ProfilesConfig>,
    role: Option<&crate::config::RoleBinding>,
    team: Option<(&str, &crate::config::Team)>,
    selection: &crate::config::Selection,
) -> Result<ResumeLaunchPosture, PostureDegrade> {
    let replay = request
        .record
        .map(|record| record.replay_harness(request.kind.as_str()));
    let effective_harness = selection
        .harness_flag()
        .or_else(|| replay.as_ref().and_then(|replay| replay.runtime));
    let discarded_legacy_agent = replay.and_then(|replay| replay.discarded_legacy_agent);
    if request.profile.is_none() && request.record.is_none() {
        let mut posture = bare_posture(request.stamped_mode, request.kind);
        posture.middleware = request.stamped_middleware.cloned().map(Box::new);
        posture.labels = request.stamped_labels.cloned().unwrap_or_default();
        if let Some(harness) = effective_harness {
            if let Some(reason) =
                crate::config::engine::cross_kind_resume(request.kind.as_str(), harness)
            {
                return Err(PostureDegrade::OverrideRejected { reason });
            }
            harness.apply_variant_args(&mut posture.args);
            posture.record = Some(Box::new(crate::agents::LaunchRecord {
                harness: Some(harness.name().to_owned()),
                ..Default::default()
            }));
        }
        return Ok(posture);
    }
    let name = request.profile.unwrap_or(request.kind.as_str());
    let public_name = crate::config::public_profile_name(name);
    // A recorded launch replays its engine on the session's kind: the record's model when a
    // record exists, none included, else the stamp's, over whatever the role or a layer gained.
    // A recordless replay of a `model: inherit` profile also pins to the session's kind with
    // `Model::FromBase` so it never looks for a parent.
    let inherits_without_record = request.record.is_none()
        && request.stamped_tier.is_none()
        && profiles
            .0
            .get(profiles.key(name))
            .or_else(|| fallback.and_then(|fb| fb.0.get(fb.key(name))))
            .is_some_and(|profile| profile.inherit_model);
    let recorded =
        (request.record.is_some() || request.stamped_tier.is_some() || inherits_without_record)
            .then(|| {
                selection.clone().harness(effective_harness).resume(
                    request.kind.as_str(),
                    request.record.map(|record| record.model.as_deref()),
                    request.stamped_tier,
                )
            });
    if recorded.is_none()
        && let Some(reason) = effective_harness.and_then(|harness| {
            crate::config::engine::cross_kind_resume(request.kind.as_str(), harness)
        })
    {
        return Err(PostureDegrade::OverrideRejected { reason });
    }
    let plain = recorded.is_none().then(|| selection.clone().harness(None));
    let resolved = crate::harness::spec::profile_cell_for_replay(
        name,
        profiles,
        fallback,
        role,
        recorded.as_ref().or(plain.as_ref()).unwrap_or(selection),
        request.record.and_then(|record| record.code_mode),
    );
    let mut cell = match resolved {
        Ok(cell) => cell,
        Err(crate::harness::spec::LayoutErr::KindChanged { now, .. })
            if discarded_legacy_agent.is_none() =>
        {
            return Err(PostureDegrade::KindChanged {
                profile: public_name.to_owned(),
                was: request.kind.clone(),
                now: AgentKind::new_unchecked(now),
            });
        }
        Err(err) => {
            return Err(PostureDegrade::Unresolved {
                profile: public_name.to_owned(),
                reason: err.to_string(),
            });
        }
    };
    if &cell.kind != request.kind {
        return Err(PostureDegrade::KindChanged {
            profile: public_name.to_owned(),
            was: request.kind.clone(),
            now: cell.kind,
        });
    }
    if recorded.is_none()
        && let Some(harness) = effective_harness
    {
        harness.apply_variant_args(&mut cell.args);
    }
    if request.record.is_some() || request.stamped_tier.is_some() {
        cell.launch.tier = request.stamped_tier.cloned().map(Box::new);
        cell.tier_passes.clear();
    }
    cell.launch.middleware = request.stamped_middleware.cloned().map(Box::new);
    cell.launch.labels = request.stamped_labels.cloned().unwrap_or_default();
    if let Some(record) = request.record {
        let mut record = record.clone();
        record.harness = effective_harness.map(|rt| rt.name().to_owned());
        record.agent = None;
        if record.effort.is_some() {
            cell.tuning.effort = Some(TuningSource::Recorded);
        }
        cell.tuning.fast = record.fast.map(|_| TuningSource::Recorded);
        record.effort = record.effort.or_else(|| cell.launch.effort.clone());
        let fast = record.fast.filter(|_| record.fast != cell.launch.fast);
        if record.fast.is_none()
            && cell.launch.fast.is_some()
            && let Some(adapter) = find_definition(request.kind.as_str())
        {
            adapter.spec().launch.strip_fast_args(&mut cell.args);
        }
        cell.launch.model.clone_from(&record.model);
        cell.launch.effort.clone_from(&record.effort);
        cell.launch.fast = record.fast;
        cell.launch.record = Some(Box::new(record.clone()));
        if cell
            .launch
            .tier
            .as_ref()
            .is_some_and(|stamp| record.model.as_deref() != Some(stamp.model.as_str()))
        {
            cell.launch.tier = None;
            cell.tier_passes.clear();
        }
        if let Some(adapter) = find_definition(request.kind.as_str())
            && let Err(err) = apply_record_preset_args(
                &mut cell.args,
                adapter,
                &record,
                fast,
                selection.tiers().models(),
            )
        {
            return Err(PostureDegrade::Unresolved {
                profile: public_name.to_owned(),
                reason: err.to_string(),
            });
        }
    }
    if let Some(adapter) = find_definition(cell.kind.as_str())
        && let Err(err) = settle_cell_preset(&mut cell, adapter, selection.tiers().models())
    {
        return Err(PostureDegrade::Unresolved {
            profile: public_name.to_owned(),
            reason: err.to_string(),
        });
    }
    if let Some(((name, team), role)) = team.zip(role) {
        cell.team_prompt = crate::harness::spec::role_team_prompt(
            name,
            team,
            &role.role,
            &cell.kind,
            cell.system_prompt_file.is_some(),
        )
        .map_err(|err| PostureDegrade::TeamPromptRejected {
            reason: err.to_string(),
        })?;
    }
    crate::harness::plan::drop_lone_built_in_base(&mut cell);
    if let Err(err) =
        crate::harness::plan::validate_finalized_cell(&cell, find_definition(cell.kind.as_str()))
    {
        let reason = err.to_string();
        return Err(match err {
            crate::harness::plan::LaunchFinalizeError::PromptFile(_) => {
                PostureDegrade::PromptFileMissing {
                    profile: public_name.to_owned(),
                    reason,
                }
            }
            _ => PostureDegrade::PromptUnsupported {
                profile: public_name.to_owned(),
                reason,
            },
        });
    }
    let auto_compact = cell
        .auto_compact
        .as_deref()
        .and_then(|value| value.parse::<u64>().ok());
    if auto_compact.is_some() || cell.launch.record.is_some() || effective_harness.is_some() {
        let record = cell.launch.record.get_or_insert_with(|| {
            crate::agents::LaunchRecord::replay_or_new(
                None,
                cell.launch.model.as_deref(),
                cell.launch.effort.as_deref(),
                cell.launch.fast,
            )
        });
        record.auto_compact = auto_compact;
        record.harness = effective_harness.map(|rt| rt.name().to_owned());
        record.agent = None;
    }
    let mut posture = ResumeLaunchPosture::from(&cell);
    posture.discarded_legacy_agent = discarded_legacy_agent;
    // Recorded launches replay the last grant; legacy rows retain profile precedence.
    if (request.record.is_some() || posture.mode.is_none())
        && let Some(mode) = request.stamped_mode
        && let Some(adapter) = find_definition(request.kind.as_str())
    {
        adapter
            .spec()
            .launch
            .strip_permission_args(&mut posture.args);
        posture
            .args
            .extend(adapter.spec().launch.permission_args(mode));
        posture.mode = Some(mode);
    }
    if let Some(adapter) = find_definition(request.kind.as_str()) {
        posture.mode =
            adapter
                .spec()
                .launch
                .settle_permission_mode(&mut posture.args, posture.mode, None);
    }
    Ok(posture)
}

/// Durable launch records begun for the fresh seats of one restored team tab,
/// awaiting that tab's open: the caller records their tier fallbacks once the
/// tab is open and fails the batch when it is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamTabLaunch {
    /// Index into `ResumePlan.tabs` of the tab this batch rides in (labels
    /// collide within one plan, so position is the key).
    pub tab: usize,
    pub batch: crate::store::writer::AgentLaunchBatch,
}

/// What a reborn session should re-seed, and what it deliberately left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResumePlan {
    /// The tabs to seed, ordered by their freshest pane activity (the lead is
    /// the focus target). Panes inside each tab are freshest-first.
    pub tabs: Vec<ResumeTab>,
    /// One entry per team tab in `tabs` whose restore began a launch batch
    /// (a tab with only resumed seats has none).
    pub team_launches: Vec<TeamTabLaunch>,
    /// Prior sessions whose resume commands were seeded into those tabs.
    pub resumed: BTreeSet<(AgentKind, AgentSessionId)>,
    /// Candidates not resumed, each with its reason — the start report names them.
    pub skipped: Vec<ResumeSkip>,
    /// Candidates whose worktree disappeared; the caller records these as
    /// durable end traces so they leave the next resume candidate set.
    pub agents_to_end: Vec<(AgentKind, AgentSessionId)>,
    /// Recovery degradations and failed team or tab restores for the caller to report.
    pub warnings: Vec<String>,
}

impl ResumePlan {
    /// Distinct tab labels in plan order, for user-facing summaries and assist logs.
    pub fn labels(&self) -> Vec<&str> {
        distinct_labels(self.tabs.iter().map(|tab| tab.label.as_str()))
    }
}

fn distinct_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    labels
        .into_iter()
        .filter(|label| seen.insert(*label))
        .collect()
}

/// Durable relaunch state for one worktree cohort.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CohortRelaunchState {
    Absent,
    Present {
        /// The member to focus, `(kind, launch)`, whose pane the caller finds.
        focus: Option<(AgentKind, AgentSessionId)>,
        leader: Option<AgentSessionId>,
        members: Vec<AgentSessionId>,
    },
    Closed {
        channel: Option<LaneName>,
    },
}

/// One named-team tab selected for restore and awaiting launch materialization.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PlannedTeamTab {
    pub warnings: Box<[String]>,
    pub label: String,
    pub cwd: PathBuf,
    pub lane: Option<crate::ids::Lane>,
    pub env: BTreeMap<String, String>,
    pub team: String,
    pub team_def: Option<crate::config::Team>,
    pub is_machine_tier: bool,
    pub layout: LayoutSpec,
    pub cohort: CohortResumePlan,
    /// Resolved accounts for each [`CohortSeed::Fresh`] seat in cell order, pinned at
    /// materialization.
    pub fresh_logins: Vec<LoginName>,
    pub freshest: Timestamp,
    /// The seed index of the leader that resumes with its held workflow step's run, and that run.
    pub leader_run: Option<(usize, CarriedRun)>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct TeamRestorePlan {
    pub(super) tabs: Vec<PlannedTeamTab>,
    pub(super) refilled: BTreeSet<(AgentKind, AgentSessionId)>,
    pub(super) warnings: Vec<String>,
}

/// Why explicit cohort resume cannot proceed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CohortResumeErr {
    NothingToResume {
        spec: String,
    },
    SessionNotResumable {
        label: String,
    },
    MembersStillLive {
        labels: Vec<String>,
        checkout: Option<PathBuf>,
    },
    MembersForeignNamespace {
        labels: Vec<String>,
    },
    MultipleAccountKinds {
        kinds: Vec<AgentKind>,
    },
    Login(RelaunchLoginErr),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlannedResumeTab {
    tab: ResumeTab,
    /// Session identity of each pane in `tab.layout.columns[0].panes`, in pane order.
    pane_keys: Vec<(AgentKind, AgentSessionId)>,
    freshest: Timestamp,
    resumed: BTreeSet<(AgentKind, AgentSessionId)>,
}

impl PlannedResumeTab {
    fn pane_count(&self) -> usize {
        self.tab.pane_count()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct DetailedResumePlan {
    tabs: Vec<PlannedResumeTab>,
    resumed: BTreeSet<(AgentKind, AgentSessionId)>,
    skipped: Vec<ResumeSkip>,
    /// The session each flat-planner skip belongs to, as an index into `skipped`.
    skipped_sessions: BTreeMap<(AgentKind, AgentSessionId), usize>,
    /// First account refusal seen on a resumable candidate, surfaced by explicit lane reopen.
    first_account_error: Option<RelaunchLoginErr>,
    agents_to_end: Vec<(AgentKind, AgentSessionId)>,
    warnings: Vec<String>,
}

impl DetailedResumePlan {
    fn skip(&mut self, candidate: &ResumeCandidate, label: String, reason: ResumeSkipReason) {
        self.skipped_sessions.insert(
            (
                candidate.identity.kind.clone(),
                candidate.identity.session_id.clone(),
            ),
            self.skipped.len(),
        );
        self.skipped.push(ResumeSkip { label, reason });
    }

    fn lower(self) -> ResumePlan {
        ResumePlan {
            tabs: self.tabs.into_iter().map(|planned| planned.tab).collect(),
            team_launches: Vec::new(),
            resumed: self.resumed,
            skipped: self.skipped,
            agents_to_end: self.agents_to_end,
            warnings: self.warnings,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum RecoveryEntry {
    Flat(PlannedResumeTab),
    Team(Box<PlannedTeamTab>),
}

impl RecoveryEntry {
    fn label(&self) -> &str {
        match self {
            Self::Flat(planned) => &planned.tab.label,
            Self::Team(planned) => &planned.label,
        }
    }

    fn freshest(&self) -> Timestamp {
        match self {
            Self::Flat(planned) => planned.freshest,
            Self::Team(planned) => planned.freshest,
        }
    }

    fn pane_count(&self) -> usize {
        match self {
            Self::Flat(planned) => planned.pane_count(),
            Self::Team(planned) => planned
                .layout
                .columns
                .iter()
                .map(|column| column.rows.len())
                .sum(),
        }
    }

    fn resumed_keys(&self) -> BTreeSet<(AgentKind, AgentSessionId)> {
        match self {
            Self::Flat(planned) => planned.resumed.clone(),
            Self::Team(planned) => planned
                .cohort
                .seeds
                .iter()
                .filter_map(|seed| match seed {
                    CohortSeed::Resume(agent) => Some((agent.kind.clone(), agent.agent_id.clone())),
                    CohortSeed::Fresh => None,
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RecoveryPlan {
    pub(super) entries: Vec<RecoveryEntry>,
    skipped: Vec<ResumeSkip>,
    skipped_sessions: BTreeMap<(AgentKind, AgentSessionId), usize>,
    pub(super) warnings: Vec<String>,
    agents_to_end: Vec<(AgentKind, AgentSessionId)>,
    base_resumed: BTreeSet<(AgentKind, AgentSessionId)>,
    refilled: BTreeSet<(AgentKind, AgentSessionId)>,
}

/// First `<base>-<n>` (from `2`) not present in `reserved`.
fn next_free_label(base: &str, reserved: &BTreeSet<String>) -> String {
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !reserved.contains(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

impl RecoveryPlan {
    pub(super) fn skip_agent(
        &mut self,
        agent: &AgentState,
        reason: ResumeSkipReason,
        message: String,
    ) {
        self.skipped_sessions.insert(
            (agent.kind.clone(), agent.agent_id.clone()),
            self.skipped.len(),
        );
        self.skipped.push(ResumeSkip {
            label: agent
                .name
                .as_ref()
                .map_or_else(|| agent.agent_id.to_string(), |name| format!("@{name}")),
            reason,
        });
        self.warnings.push(message);
    }

    pub(super) fn new(mut team: TeamRestorePlan, mut flat: DetailedResumePlan) -> Self {
        let mut warnings = flat.warnings;
        warnings.extend(team.warnings);
        warnings.extend(
            team.tabs
                .iter()
                .flat_map(|tab| tab.warnings.iter().cloned()),
        );
        // Every team tab carries a unique label so no other team or flat tab can
        // share its confirmation group and fail its launch batch on a flat miss.
        let mut reserved: BTreeSet<String> =
            team.tabs.iter().map(|tab| tab.label.clone()).collect();
        let mut seen_teams = BTreeSet::new();
        for tab in &mut team.tabs {
            if !seen_teams.insert(tab.label.clone()) {
                let unique = next_free_label(&tab.label, &reserved);
                reserved.insert(unique.clone());
                seen_teams.insert(unique.clone());
                tab.label = unique;
            }
        }
        for tab in &mut flat.tabs {
            if reserved.contains(&tab.tab.label) {
                tab.tab.label = next_free_label(&tab.tab.label, &reserved);
            }
        }
        let mut entries = team
            .tabs
            .into_iter()
            .map(|tab| RecoveryEntry::Team(Box::new(tab)))
            .collect::<Vec<_>>();
        entries.extend(flat.tabs.into_iter().map(RecoveryEntry::Flat));
        Self {
            entries,
            skipped: flat.skipped,
            skipped_sessions: flat.skipped_sessions,
            warnings,
            agents_to_end: flat.agents_to_end,
            base_resumed: flat.resumed,
            refilled: team.refilled,
        }
    }

    pub(super) fn sort_by_freshness(&mut self) {
        self.entries.sort_by(|left, right| {
            newest_cmp(
                left.freshest(),
                left.label(),
                right.freshest(),
                right.label(),
            )
        });
    }

    pub(super) fn refilled(&self) -> &BTreeSet<(AgentKind, AgentSessionId)> {
        &self.refilled
    }

    pub(super) fn pane_count(&self) -> usize {
        self.entries.iter().map(RecoveryEntry::pane_count).sum()
    }

    pub(super) fn labels(&self) -> Vec<String> {
        distinct_labels(self.entries.iter().map(RecoveryEntry::label))
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn checkout_roots(&self) -> BTreeSet<&Path> {
        self.entries
            .iter()
            .map(|entry| match entry {
                RecoveryEntry::Flat(planned) => planned.tab.cwd.as_path(),
                RecoveryEntry::Team(planned) => planned.cwd.as_path(),
            })
            .collect()
    }

    pub(super) fn resumed_keys(&self) -> BTreeSet<(AgentKind, AgentSessionId)> {
        let mut keys = self.base_resumed.clone();
        keys.extend(self.entries.iter().flat_map(RecoveryEntry::resumed_keys));
        keys
    }

    /// Why the planner left `session` out, where it gave a reason.
    pub(super) fn skip_for(&self, session: &(AgentKind, AgentSessionId)) -> Option<&ResumeSkip> {
        self.skipped.get(*self.skipped_sessions.get(session)?)
    }

    pub(super) fn worktree_gone(&self) -> &[(AgentKind, AgentSessionId)] {
        &self.agents_to_end
    }

    pub(super) fn materialize(
        self,
        session_name: &str,
        materializer: RecoveryMaterializer<'_>,
    ) -> anyhow::Result<MaterializedRecovery> {
        let mut tab_agents = Vec::with_capacity(self.entries.len());
        let mut resume = ResumePlan {
            tabs: Vec::with_capacity(self.entries.len()),
            team_launches: Vec::new(),
            resumed: self.base_resumed,
            skipped: self.skipped,
            agents_to_end: self.agents_to_end,
            warnings: self.warnings,
        };
        for entry in self.entries {
            match entry {
                RecoveryEntry::Flat(mut planned) => {
                    if let Some(hold) = materializer.hibernate_hold()
                        && let Some(column) = planned.tab.layout.columns.first_mut()
                    {
                        let panes = std::mem::take(&mut column.panes);
                        for (mut pane, key) in panes.into_iter().zip(planned.pane_keys) {
                            match hold(&key, &planned.tab.cwd) {
                                Some(Ok(argv)) => {
                                    pane.argv = argv;
                                    column.panes.push(pane);
                                }
                                Some(Err(err)) => {
                                    planned.resumed.remove(&key);
                                    resume.resumed.remove(&key);
                                    resume.warnings.push(format!(
                                        "could not prepare hibernation hold for {} {}: {err:#}",
                                        key.0, key.1
                                    ));
                                }
                                None => column.panes.push(pane),
                            }
                        }
                        if planned.tab.pane_count() == 0 {
                            continue;
                        }
                    }
                    tab_agents.push(RecoveryTabAgents {
                        resumed: planned.resumed,
                        refilled: BTreeSet::new(),
                    });
                    resume.tabs.push(planned.tab);
                }
                RecoveryEntry::Team(planned) => {
                    let Some(store) = materializer.store() else {
                        continue;
                    };
                    match materialize_team_restore_tab(
                        store,
                        session_name,
                        &planned,
                        materializer.hibernate_hold(),
                    ) {
                        Ok((tab, batch)) => {
                            tab_agents.push(RecoveryTabAgents {
                                refilled: planned.cohort.refilled.clone(),
                                resumed: RecoveryEntry::Team(planned).resumed_keys(),
                            });
                            if let Some(batch) = batch {
                                resume.team_launches.push(TeamTabLaunch {
                                    tab: resume.tabs.len(),
                                    batch,
                                });
                            }
                            resume.tabs.push(tab);
                        }
                        Err(err) => match materializer {
                            RecoveryMaterializer::Strict(_) => {
                                for launch in &resume.team_launches {
                                    let _ = store.fail_agent_launch_batch(&launch.batch);
                                }
                                return Err(err);
                            }
                            RecoveryMaterializer::BestEffort { workspace_id, .. } => {
                                tracing::debug!(
                                    workspace = %workspace_id,
                                    team = %planned.team,
                                    error = %err,
                                    "team resume materialization skipped"
                                );
                                resume.warnings.push(format!(
                                    "could not restore team `{}` in {}: {err:#}",
                                    planned.team, planned.label
                                ));
                            }
                        },
                    }
                }
            }
        }
        Ok(MaterializedRecovery { resume, tab_agents })
    }
}

type HibernateHoldHook<'a> =
    &'a dyn Fn(&(AgentKind, AgentSessionId), &Path) -> Option<anyhow::Result<Vec<String>>>;

pub(super) enum RecoveryMaterializer<'a> {
    Strict(&'a Store),
    BestEffort {
        store: Option<&'a Store>,
        workspace_id: &'a crate::ids::WorkspaceId,
        hibernate_hold: Option<HibernateHoldHook<'a>>,
    },
}

impl<'a> RecoveryMaterializer<'a> {
    fn store(&self) -> Option<&'a Store> {
        match self {
            Self::Strict(store) => Some(store),
            Self::BestEffort { store, .. } => *store,
        }
    }

    fn hibernate_hold(&self) -> Option<HibernateHoldHook<'a>> {
        match self {
            Self::Strict(_) => None,
            Self::BestEffort { hibernate_hold, .. } => *hibernate_hold,
        }
    }
}

pub struct MaterializedRecovery {
    pub resume: ResumePlan,
    /// The agents each of `resume.tabs` resumes or replaces, by position.
    pub tab_agents: Vec<RecoveryTabAgents>,
}

pub struct RecoveryTabAgents {
    pub resumed: BTreeSet<(AgentKind, AgentSessionId)>,
    pub refilled: BTreeSet<(AgentKind, AgentSessionId)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ResumeCandidateKey {
    Pane(PaneId),
    Session(AgentKind, AgentSessionId),
}

#[derive(Clone, Debug)]
struct ResumeCandidate {
    identity: ResumeLaunchIdentity,
    lane_label: Option<String>,
    /// The permission mode the original launch event recorded, replayed when
    /// the profile declares none of its own.
    stamped_mode: Option<PermissionMode>,
    effective_isolation: Option<crate::config::Isolation>,
    cwd: PathBuf,
    pane_id: Option<PaneId>,
    last_activity: Timestamp,
    conversation_present: bool,
    /// Set when the session's recorded account cannot resolve.
    login_error: Option<RelaunchLoginErr>,
}

impl ResumeCandidate {
    fn from_agent(
        agent: &AgentState,
        explicit_login: Option<&LoginName>,
        accounts: &AccountsConfig,
        conversation_present: impl FnOnce() -> bool,
    ) -> Option<Self> {
        if !root_session(agent) {
            return None;
        }
        let mut candidate = Self::from_agent_identity(agent, conversation_present());
        match relaunch_login(agent, explicit_login, true, accounts) {
            Ok(login) => {
                candidate.identity.login = login.stamp();
            }
            Err(error) => candidate.login_error = Some(error),
        }
        Some(candidate)
    }

    fn from_agent_identity(agent: &AgentState, conversation_present: bool) -> Self {
        Self {
            identity: ResumeLaunchIdentity::from(agent),
            lane_label: crate::address::lane_label(agent),
            stamped_mode: agent.mode,
            effective_isolation: agent.effective_isolation,
            cwd: agent_worktree(agent).unwrap_or_default(),
            pane_id: agent.pane.as_ref().map(|pane| pane.pane_id.clone()),
            last_activity: agent.last_activity,
            conversation_present,
            login_error: None,
        }
    }

    /// A provider-discovered session, in the own lane of its cwd under
    /// `project_root`: the lane registration would give it.
    fn from_observation(
        observation: &LocalSessionObservation,
        project_root: Option<&Path>,
    ) -> Option<Self> {
        if observation.session_id.is_empty() || observation.workspace.as_os_str().is_empty() {
            return None;
        }
        let lane = project_root.map(|root| crate::worktree::own_lane(root, &observation.workspace));
        Some(Self {
            identity: ResumeLaunchIdentity {
                record: None,
                kind: observation.kind.clone(),
                login: observation.login.clone(),
                session_id: observation.session_id.clone(),
                launch_id: None,
                epoch: 0,
                name: None,
                name_explicit: false,
                profile: None,
                profile_scope: None,
                role: None,
                team: None,
                automation: None,
                launch_group: None,
                launch_ordinal: None,
                channel: None,
                lane,
                launch_depth: None,
                launched_by: None,
                report_to: crate::agents::ReportTo::Launcher,
                isolation: None,
                checkout: None,
                add_dirs: Vec::new(),
                untrusted_checkout: false,
                tier: None,
                middleware: None,
                labels: BTreeSet::new(),
                loop_fire: None,
                loop_booked_by: Vec::new(),
                loop_on: None,
                run: None,
            },
            stamped_mode: None,
            effective_isolation: None,
            lane_label: None,
            cwd: observation.workspace.clone(),
            pane_id: None,
            last_activity: observation.last_activity,
            conversation_present: true,
            // Discovery reads the room's own provider home, so every observed
            // session belongs to the room's account.
            login_error: None,
        })
    }

    fn lane_path(&self) -> &Path {
        self.identity
            .checkout
            .as_deref()
            .map(Path::new)
            .unwrap_or(&self.cwd)
    }

    fn key(&self) -> ResumeCandidateKey {
        resume_candidate_key(
            &self.identity.kind,
            &self.identity.session_id,
            self.pane_id.as_ref(),
        )
    }
}

/// Select the transitive overlap cluster containing the newest native session.
///
/// Provider sessions are intervals from creation through last activity. The
/// newest merged cluster is the last concurrent working set; older disjoint
/// clusters are returned separately so callers can report what stayed closed.
fn concurrent_session_set(
    observations: Vec<LocalSessionObservation>,
) -> (Vec<LocalSessionObservation>, Vec<LocalSessionObservation>) {
    concurrent_session_set_by(observations, |observation| observation)
}

fn concurrent_session_set_by<T>(
    mut items: Vec<T>,
    observation: impl Fn(&T) -> &LocalSessionObservation,
) -> (Vec<T>, Vec<T>) {
    items.sort_by(|left, right| {
        let left = observation(left);
        let right = observation(right);
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.kind.cmp(&right.kind))
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
    let mut clusters: Vec<(Timestamp, Vec<T>)> = Vec::new();
    for item in items {
        let obs = observation(&item);
        let end = obs.last_activity.max(obs.created_at);
        if let Some((cluster_end, members)) = clusters.last_mut()
            && obs.created_at <= *cluster_end
        {
            *cluster_end = (*cluster_end).max(end);
            members.push(item);
        } else {
            clusters.push((end, vec![item]));
        }
    }
    let Some(selected) = clusters
        .iter()
        .enumerate()
        .max_by_key(|(_, (end, _))| *end)
        .map(|(index, _)| index)
    else {
        return (Vec::new(), Vec::new());
    };
    let mut resume = clusters.remove(selected).1;
    let mut skipped = clusters
        .into_iter()
        .flat_map(|(_, members)| members)
        .collect::<Vec<_>>();
    let newest_first = |left: &T, right: &T| {
        let left = observation(left);
        let right = observation(right);
        right
            .last_activity
            .cmp(&left.last_activity)
            .then_with(|| left.kind.cmp(&right.kind))
            .then_with(|| left.session_id.cmp(&right.session_id))
    };
    resume.sort_by(newest_first);
    skipped.sort_by(newest_first);
    (resume, skipped)
}

/// Resolve, qualify, and plan one place-first lane resume request.
pub fn plan_lane_resume(
    request: LaneResumeRequest<'_>,
    path_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
    liveness: impl Fn(&AgentState) -> AgentLiveness,
    mut discover_sessions: impl FnMut(&Path) -> Vec<LocalSessionObservation>,
    restore_config: impl FnOnce() -> Result<LaneRestoreConfig, LaneResumeError>,
) -> Result<LaneResumeAction, LaneResumeError> {
    if matches!(request.selector, LaneResumeSelector::List) {
        let mut lanes = lane_summaries(request.agents, &liveness);
        let durable_paths = lanes
            .iter()
            .map(|summary| summary.path.clone())
            .collect::<HashSet<_>>();
        for worktree in request
            .worktrees
            .iter()
            .filter(|worktree| !durable_paths.contains(&worktree.path))
        {
            let (resume, _) = concurrent_session_set(without_recorded_children(
                request.agents,
                discover_sessions(&worktree.path),
            ));
            let Some(freshest) = resume.iter().map(|session| session.last_activity).max() else {
                continue;
            };
            lanes.push(LaneSummary {
                path: worktree.path.clone(),
                label: format!("#{}", worktree.name),
                members: resume.len(),
                live: 0,
                freshest,
            });
        }
        sort_lane_summaries(&mut lanes);
        return Ok(LaneResumeAction::List { lanes });
    }

    let lane = resolve_lane(&request)?;
    if !path_exists(&lane.path) {
        return Err(LaneResumeError::Removed {
            scope: lane.display,
            worktree: lane.worktree_name,
        });
    }
    let candidates = current_lane_candidates(request.agents, &lane);
    let holders = crate::agents::state::LaunchHolders::new(request.agents);
    let (live, closed): (Vec<_>, Vec<_>) = candidates.iter().cloned().partition(|agent| {
        row_blocking_liveness(request.agents, &holders, agent, &liveness) != RowBlocking::None
    });
    if request.fresh {
        if !live.is_empty() {
            let peers = candidates.iter().collect::<Vec<_>>();
            return Err(LaneResumeError::FreshMembersLive {
                scope: lane.display,
                labels: live
                    .iter()
                    .map(|agent| crate::address::named_handle(agent, &peers, true))
                    .collect(),
            });
        }
        if candidates.is_empty() {
            return Err(LaneResumeError::FreshNoShape {
                scope: lane.display,
                worktree: lane.worktree_name,
            });
        }
        return plan_closed_lane(
            &request,
            lane,
            closed,
            path_exists,
            session_backed,
            restore_config()?,
            &liveness,
        );
    }

    // Only the branches that plan a relaunch read the effective config; a lane
    // that just needs focus stays independent of it.
    if candidates.is_empty() || (live.is_empty() && !closed.iter().any(&session_backed)) {
        let restore = restore_config()?;
        return plan_discovered_lane(
            &request,
            &lane,
            &closed,
            discover_sessions(&lane.path),
            path_exists,
            &restore,
        );
    }
    if closed.is_empty() {
        let agent = live
            .iter()
            .find(|agent| agent.ended_at.is_none() && agent.pane.is_some())
            .or_else(|| live.first())
            .ok_or(LaneResumeError::LiveNoFocus)?;
        if agent.pane.is_none() && agent.ended_at.is_none() {
            return Err(LaneResumeError::LiveNoPane);
        }
        return Ok(LaneResumeAction::Focus {
            lane_label: lane.display,
            kind: agent.kind.clone(),
            launch: agent.launch_key().clone(),
        });
    }
    if !closed.iter().any(&session_backed) {
        return Err(LaneResumeError::Nothing {
            scope: lane.display,
        });
    }
    if !live.is_empty() {
        let restore = restore_config()?;
        return plan_live_lane_split(
            &request,
            lane,
            live,
            closed,
            path_exists,
            session_backed,
            &restore,
        );
    }
    plan_closed_lane(
        &request,
        lane,
        closed,
        path_exists,
        session_backed,
        restore_config()?,
        &liveness,
    )
}

fn resolve_lane(request: &LaneResumeRequest<'_>) -> Result<ResolvedLane, LaneResumeError> {
    match &request.selector {
        LaneResumeSelector::List => unreachable!("list returns before lane resolution"),
        LaneResumeSelector::Scope(scope) => {
            resolve_scope_lane(scope, request.agents, request.worktrees)
        }
        LaneResumeSelector::Current => resolve_current_lane(
            request.current_root,
            request.project_root,
            request.agents,
            request.worktrees,
        ),
    }
}

/// Whether `scope` names a lane in this workspace, by the rule `resume`
/// resolves a lane scope with. A miss carries the known lane labels, freshest
/// first: the durable lanes, then local worktrees no durable member holds.
pub fn check_lane_scope(
    scope: &str,
    agents: &[AgentState],
    worktrees: &[LaneWorktree],
) -> Result<(), Vec<String>> {
    if resolve_scope_lane(scope, agents, worktrees).is_ok() {
        return Ok(());
    }
    let mut lanes = lane_summaries(agents, |_| AgentLiveness::Unknown);
    sort_lane_summaries(&mut lanes);
    let durable = lanes
        .iter()
        .map(|lane| lane.path.clone())
        .collect::<HashSet<_>>();
    Err(lanes
        .into_iter()
        .map(|lane| lane.label)
        .chain(
            worktrees
                .iter()
                .filter(|worktree| !durable.contains(&worktree.path))
                .map(|worktree| format!("#{}", worktree.name)),
        )
        .collect())
}

fn resolve_scope_lane(
    raw_scope: &str,
    agents: &[AgentState],
    worktrees: &[LaneWorktree],
) -> Result<ResolvedLane, LaneResumeError> {
    let scope = raw_scope.strip_prefix('#').unwrap_or(raw_scope);
    let selector = crate::address::LaneSelector::parse(Some(scope));
    if let Some(agent) = agents
        .iter()
        .filter(|agent| root_session(agent))
        .filter(|agent| crate::address::agent_in_lane(agent, &selector))
        .min_by(|left, right| {
            newest_cmp(
                left.last_activity,
                left.agent_id.as_str(),
                right.last_activity,
                right.agent_id.as_str(),
            )
        })
    {
        let path = normalized_agent_worktree(agent).ok_or_else(|| LaneResumeError::Unknown {
            scope: raw_scope.to_owned(),
        })?;
        let channel = agent.lane_name();
        let worktree_name = worktrees
            .iter()
            .find(|worktree| worktree.path == path)
            .map(|worktree| worktree.name.clone())
            .unwrap_or_else(|| path_label(&path));
        return Ok(ResolvedLane {
            display: if agent.in_trunk() {
                format!("#{}", LaneName::TRUNK)
            } else {
                raw_scope.to_owned()
            },
            path,
            channel,
            worktree_name,
        });
    }
    if let Some(worktree) = worktrees
        .iter()
        .find(|worktree| worktree_matches_scope(worktree, scope))
    {
        let mut lane = lane_from_worktree(worktree);
        lane.display = raw_scope.to_owned();
        return Ok(lane);
    }
    Err(LaneResumeError::Unknown {
        scope: raw_scope.to_owned(),
    })
}

fn resolve_current_lane(
    current_root: &Path,
    project_root: &Path,
    agents: &[AgentState],
    worktrees: &[LaneWorktree],
) -> Result<ResolvedLane, LaneResumeError> {
    let current = crate::utils::path::normalize_path_lexical(current_root);
    if current == crate::utils::path::normalize_path_lexical(project_root) {
        return Err(LaneResumeError::Unknown {
            scope: path_label(&current),
        });
    }
    if let Some(worktree) = worktrees.iter().find(|worktree| worktree.path == current) {
        return Ok(lane_from_worktree(worktree));
    }
    let agent = agents
        .iter()
        .filter(|agent| root_session(agent))
        .filter(|agent| normalized_agent_worktree(agent).as_deref() == Some(current.as_path()))
        .min_by(|left, right| {
            newest_cmp(
                left.last_activity,
                left.agent_id.as_str(),
                right.last_activity,
                right.agent_id.as_str(),
            )
        })
        .ok_or_else(|| LaneResumeError::Unknown {
            scope: path_label(&current),
        })?;
    let channel = agent.lane_name();
    Ok(ResolvedLane {
        display: crate::address::lane_label(agent)
            .as_deref()
            .map_or_else(|| path_label(&current), |channel| format!("#{channel}")),
        path: current.clone(),
        channel,
        worktree_name: path_label(&current),
    })
}

fn lane_from_worktree(worktree: &LaneWorktree) -> ResolvedLane {
    ResolvedLane {
        display: worktree.name.clone(),
        path: worktree.path.clone(),
        channel: None,
        worktree_name: worktree.name.clone(),
    }
}

fn worktree_matches_scope(worktree: &LaneWorktree, scope: &str) -> bool {
    worktree.name == scope
        || worktree.branch.as_deref() == Some(scope)
        || worktree.path.file_name().is_some_and(|name| name == scope)
}

fn current_lane_candidates(agents: &[AgentState], lane: &ResolvedLane) -> Vec<AgentState> {
    let holders = crate::agents::state::LaunchHolders::new(agents);
    let mut candidates = agents
        .iter()
        .filter(|agent| root_session(agent) && !holders.replaced(agent))
        .filter(|agent| normalized_agent_worktree(agent).as_deref() == Some(lane.path.as_path()))
        .filter(|agent| {
            lane.channel
                .as_ref()
                .is_none_or(|channel| agent.lane_name().as_ref() == Some(channel))
        })
        .cloned()
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        newest_cmp(
            left.last_activity,
            left.agent_id.as_str(),
            right.last_activity,
            right.agent_id.as_str(),
        )
    });
    let mut seen = HashSet::<ResumeCandidateKey>::new();
    candidates.retain(|agent| {
        let key = resume_candidate_key(
            &agent.kind,
            &agent.agent_id,
            agent.pane.as_ref().map(|pane| &pane.pane_id),
        );
        seen.insert(key)
    });
    candidates
}

/// Root-recovery planner predicate: excludes RimZ-launched children and
/// provider-native subagents from rebirth, cohort, lane, and recorded root
/// resume. Ended RimZ-launched children reopen only through explicit child
/// resume or a live parent message (`launcher::child_resume`).
fn root_session(agent: &AgentState) -> bool {
    agent.parent_agent_id.is_none()
        && !agent.agent_id.is_empty()
        && agent
            .worktree_path
            .as_deref()
            .is_some_and(|path| !path.is_empty())
}

fn resume_candidate_key(
    kind: &AgentKind,
    session_id: &AgentSessionId,
    pane_id: Option<&PaneId>,
) -> ResumeCandidateKey {
    pane_id.map_or_else(
        || ResumeCandidateKey::Session(kind.clone(), session_id.clone()),
        |pane_id| ResumeCandidateKey::Pane(pane_id.clone()),
    )
}

fn without_recorded_children(
    agents: &[AgentState],
    mut observations: Vec<LocalSessionObservation>,
) -> Vec<LocalSessionObservation> {
    let children = agents
        .iter()
        .filter(|agent| agent.parent_agent_id.is_some())
        .map(|agent| (&agent.kind, &agent.agent_id))
        .collect::<HashSet<_>>();
    observations.retain(|session| !children.contains(&(&session.kind, &session.session_id)));
    observations
}

/// Exclude observations whose `(kind, session_id)` matches one of this lane's
/// recorded closed roots under an undeclared or different account: an undeclared
/// recorded root refuses with [`LaneResumeError::AccountUnavailable`], and a
/// declared root on another account is dropped so discovery never launches it on
/// the room's account.
fn filter_discovered_recorded_roots<'a>(
    closed: &'a [AgentState],
    observations: Vec<LocalSessionObservation>,
    accounts: &AccountsConfig,
) -> Result<Vec<(LocalSessionObservation, Option<&'a AgentState>)>, LaneResumeError> {
    let mut kept = Vec::with_capacity(observations.len());
    for observation in observations {
        let Some(recorded) = closed.iter().find(|agent| {
            agent.kind == observation.kind && agent.agent_id == observation.session_id
        }) else {
            kept.push((observation, None));
            continue;
        };
        let login = relaunch_login(recorded, None, true, accounts)
            .map_err(LaneResumeError::AccountUnavailable)?;
        let observed = observation.login.clone().unwrap_or_default();
        if observed == *login.name() {
            kept.push((observation, Some(recorded)));
        }
    }
    Ok(kept)
}

fn plan_discovered_lane(
    request: &LaneResumeRequest<'_>,
    lane: &ResolvedLane,
    closed: &[AgentState],
    observations: Vec<LocalSessionObservation>,
    path_exists: impl Fn(&Path) -> bool,
    restore: &LaneRestoreConfig,
) -> Result<LaneResumeAction, LaneResumeError> {
    let observations = without_recorded_children(request.agents, observations);
    let observations = filter_discovered_recorded_roots(closed, observations, request.accounts)?;
    if observations.is_empty() {
        return Err(LaneResumeError::Nothing {
            scope: lane.display.clone(),
        });
    }
    let (resume, discovery_skipped) =
        concurrent_session_set_by(observations, |(observation, _)| observation);
    let discovery_skipped = discovery_skipped
        .into_iter()
        .map(|(observation, _)| observation)
        .collect();
    let project_root = Some(request.project_root);
    let candidates = resume
        .iter()
        .filter_map(|(observation, recorded)| {
            let mut candidate = ResumeCandidate::from_observation(observation, project_root)?;
            if let Some(recorded) = recorded {
                candidate.identity.labels.clone_from(&recorded.labels);
            }
            Some(candidate)
        })
        .collect::<Vec<_>>();
    let (flat, _, _) = plan_resume_candidates_detailed(
        candidates,
        request.context(restore),
        path_exists,
        None,
        None,
    );
    let preflight_kinds = flat.resumed.iter().map(|(kind, _)| kind.clone()).collect();
    if flat.tabs.is_empty() {
        return Err(LaneResumeError::Nothing {
            scope: lane.display.clone(),
        });
    }
    let discovered_logins = resume
        .iter()
        .filter(|(observation, _)| {
            flat.resumed
                .contains(&(observation.kind.clone(), observation.session_id.clone()))
        })
        .map(|(observation, _)| (observation.kind.clone(), observation.login.clone()))
        .collect();
    let mut recovery = RecoveryPlan::new(TeamRestorePlan::default(), flat);
    recovery.sort_by_freshness();
    Ok(LaneResumeAction::RestoreClosed {
        lane_label: lane.display.clone(),
        cwd: lane.path.clone(),
        plan: LaneRestorePlan {
            recovery,
            discovery_skipped,
            discovered_logins,
            preflight_kinds,
        },
    })
}

fn plan_live_lane_split(
    request: &LaneResumeRequest<'_>,
    lane: ResolvedLane,
    live: Vec<AgentState>,
    closed: Vec<AgentState>,
    path_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
    restore: &LaneRestoreConfig,
) -> Result<LaneResumeAction, LaneResumeError> {
    // Handles disambiguate against the whole lane, live and closed alike.
    let peers = live.iter().chain(closed.iter()).collect::<Vec<_>>();
    let routing = lane
        .channel
        .clone()
        .or_else(|| closed.first().and_then(AgentState::lane_name));
    let channel = closed
        .first()
        .and_then(|agent| agent.lane.as_ref())
        .and_then(crate::ids::Lane::pin_name);
    let candidates = closed
        .iter()
        .filter_map(|agent| {
            ResumeCandidate::from_agent(agent, None, request.accounts, || session_backed(agent))
        })
        .collect();
    let (flat, _, _) = plan_resume_candidates_detailed(
        candidates,
        request.context(restore),
        path_exists,
        None,
        Some(SplitMemberRestore {
            restore,
            peers: &peers,
            label: channel_label(routing.as_ref().map(LaneName::as_str), &lane.path),
        }),
    );
    if let Some(error) = flat.first_account_error {
        return Err(error.into());
    }
    let flat = flat.lower();
    let commands = flat
        .tabs
        .iter()
        .flat_map(|tab| &tab.layout.columns)
        .flat_map(|column| &column.panes)
        .cloned()
        .collect::<Vec<_>>();
    if commands.is_empty() {
        return Err(LaneResumeError::Nothing {
            scope: lane.display,
        });
    }
    let target_pane_id = live
        .iter()
        .find_map(|agent| agent.pane.as_ref())
        .ok_or(LaneResumeError::LiveNoPane)?
        .pane_id
        .clone();
    let live_labels = live
        .iter()
        .map(|agent| crate::address::named_handle(agent, &peers, true))
        .collect();
    let preflight_kinds = flat.resumed.iter().map(|(kind, _)| kind.clone()).collect();
    Ok(LaneResumeAction::SplitClosed {
        lane_label: lane.display,
        cwd: lane.path,
        channel,
        target_pane_id,
        commands,
        skipped: flat.skipped,
        warnings: flat.warnings,
        live_labels,
        preflight_kinds,
        resumed: flat.resumed,
    })
}

fn plan_closed_lane(
    request: &LaneResumeRequest<'_>,
    lane: ResolvedLane,
    closed: Vec<AgentState>,
    path_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
    restore: LaneRestoreConfig,
    liveness: impl Fn(&AgentState) -> AgentLiveness,
) -> Result<LaneResumeAction, LaneResumeError> {
    let (team, flat_agents) = split_team_and_flat(
        &closed,
        request.accounts,
        &restore.effective,
        &restore.profiles,
        &restore.commands,
        &restore.selection,
        Some(request.project_root),
        request.workspace_id,
        &path_exists,
        &session_backed,
        request.fresh,
        request.agents,
        liveness,
        |name| restore.failed_definitions.get(name).cloned(),
    );
    let team_panes = team
        .tabs
        .iter()
        .map(|planned| planned.cohort.seeds.len())
        .sum::<usize>();
    let flat = if request.fresh {
        let mut specs = HashSet::new();
        DetailedResumePlan {
            skipped: flat_agents
                .iter()
                .filter(|agent| !launches_only_from_its_workflow(agent))
                .filter_map(|agent| {
                    let place = if lane.path
                        != crate::utils::path::normalize_path_lexical(request.project_root)
                    {
                        format!(" -w {}", lane.worktree_name)
                    } else {
                        agent
                            .lane
                            .as_ref()
                            .and_then(crate::ids::Lane::pin_name)
                            .map(|name| format!(" --channel {name}"))
                            .unwrap_or_default()
                    };
                    let spec = format!(
                        "rimz agents {}{place}",
                        relaunch_spec(
                            agent.team.as_deref(),
                            agent.role.as_deref(),
                            agent.profile.as_deref(),
                            agent.kind.as_str()
                        )
                    );
                    specs.insert(spec.clone()).then(|| ResumeSkip {
                        label: build_label(
                            &agent.kind,
                            crate::address::lane_label(agent).as_deref(),
                            &lane.path,
                        ),
                        reason: ResumeSkipReason::FreshRelaunch(spec),
                    })
                })
                .collect(),
            ..Default::default()
        }
    } else {
        plan_resume_detailed(
            &flat_agents,
            &BTreeSet::new(),
            ResumeContext {
                max: request.max.saturating_sub(team_panes),
                ..request.context(&restore)
            },
            path_exists,
            &session_backed,
            |_| None,
        )
    };
    if !request.fresh
        && let Some(error) = flat.first_account_error
    {
        return Err(error.into());
    }
    if request.fresh && team.tabs.is_empty() {
        return Err(LaneResumeError::FreshNoTeam {
            scope: lane.display,
            warnings: team.warnings,
            specs: flat
                .skipped
                .iter()
                .filter_map(|skip| match &skip.reason {
                    ResumeSkipReason::FreshRelaunch(spec) => Some(spec.clone()),
                    _ => None,
                })
                .collect(),
        });
    }
    if team.tabs.is_empty() && flat.tabs.is_empty() {
        return Err(LaneResumeError::Nothing {
            scope: lane.display,
        });
    }
    let mut preflight_kinds = team
        .tabs
        .iter()
        .flat_map(|planned| planned.layout.agent_kinds())
        .map(AgentKind::new_unchecked)
        .collect::<Vec<_>>();
    preflight_kinds.extend(flat.resumed.iter().map(|(kind, _)| kind.clone()));
    let mut recovery = RecoveryPlan::new(team, flat);
    recovery.sort_by_freshness();
    Ok(LaneResumeAction::RestoreClosed {
        lane_label: lane.display,
        cwd: lane.path,
        plan: LaneRestorePlan {
            recovery,
            discovery_skipped: Vec::new(),
            discovered_logins: Vec::new(),
            preflight_kinds,
        },
    })
}

fn lane_summaries(
    agents: &[AgentState],
    liveness: impl Fn(&AgentState) -> AgentLiveness,
) -> Vec<LaneSummary> {
    let mut groups = BTreeMap::<(PathBuf, Option<LaneName>), Vec<AgentState>>::new();
    // A lane-less row is in no lane an address can select, so it lists none.
    for agent in agents
        .iter()
        .filter(|agent| root_session(agent) && agent.lane.is_some())
    {
        let Some(path) = normalized_agent_worktree(agent) else {
            continue;
        };
        let channel = agent.lane_name().filter(|_| !agent.in_trunk());
        groups
            .entry((path, channel))
            .or_default()
            .push(agent.clone());
    }
    let holders = crate::agents::state::LaunchHolders::new(agents);
    let mut summaries = groups
        .into_iter()
        .filter_map(|((path, channel), lane_agents)| {
            let lane = ResolvedLane {
                display: String::new(),
                worktree_name: path_label(&path),
                path,
                channel,
            };
            let candidates = current_lane_candidates(&lane_agents, &lane);
            let freshest = candidates.first()?.last_activity;
            let live = candidates
                .iter()
                .filter(|agent| {
                    row_blocking_liveness(agents, &holders, agent, &liveness) != RowBlocking::None
                })
                .count();
            Some(LaneSummary {
                path: lane.path.clone(),
                label: lane_label(
                    candidates.first(),
                    lane.channel.as_ref().map(LaneName::as_str),
                    &lane.path,
                ),
                members: candidates.len(),
                live,
                freshest,
            })
        })
        .collect::<Vec<_>>();
    sort_lane_summaries(&mut summaries);
    summaries
}

fn sort_lane_summaries(summaries: &mut [LaneSummary]) {
    summaries.sort_by(|left, right| {
        right
            .freshest
            .cmp(&left.freshest)
            .then_with(|| left.label.cmp(&right.label))
    });
}

fn lane_label(agent: Option<&AgentState>, channel: Option<&str>, path: &Path) -> String {
    agent
        .and_then(crate::address::lane_label)
        .or_else(|| channel.map(ToOwned::to_owned))
        .map_or_else(
            || format!("#{}", path_label(path)),
            |value| format!("#{value}"),
        )
}

fn path_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

/// Register team scratch exclusions, allocate fresh members, and compile one
/// planned team restore tab.
fn materialize_team_restore_tab(
    store: &Store,
    session_name: &str,
    planned: &PlannedTeamTab,
    hibernate_hold: Option<HibernateHoldHook<'_>>,
) -> anyhow::Result<(ResumeTab, Option<crate::store::writer::AgentLaunchBatch>)> {
    use anyhow::Context;

    if let Some(team) = &planned.team_def {
        super::team_notes::register(
            store,
            &planned.cwd,
            &planned.team,
            team,
            super::team_notes::Launch::Resume,
        )?;
    }
    let mut resume_ancestries = planned.cohort.seeds.iter().filter_map(|seed| {
        let CohortSeed::Resume(agent) = seed else {
            return None;
        };
        Some(agent.launch_depth.map(|launch_generation| {
            crate::harness::ancestry::LaunchAncestry::Peer {
                launch_generation,
                launched_by: agent.launched_by.clone(),
            }
        }))
    });
    let mut ancestry = resume_ancestries.next().flatten();
    if resume_ancestries.any(|candidate| candidate != ancestry) {
        ancestry = None;
    }
    let mut launch_requests = launch_identity_requests(
        &planned.layout,
        None,
        None,
        Some(&planned.team),
        planned.lane.as_ref(),
        None,
        Some(&planned.cohort),
        ancestry.as_ref(),
    )?;
    for (request, login) in launch_requests.iter_mut().zip(&planned.fresh_logins) {
        request.login = crate::store::writer::LaunchLogin::Pinned(login.clone());
    }
    let batch = if launch_requests.is_empty() {
        None
    } else {
        Some(store.begin_agent_launch_batch(
            &launch_requests,
            AgentLaunchScope {
                session_name: session_name.to_owned(),
                cwd: planned.cwd.clone(),
                branch: None,
                description: None,
            },
        )?)
    };
    let identities = batch
        .as_ref()
        .map_or(&[] as &[_], |batch| batch.identities());
    let mut layout = compile_layout_panes(
        &planned.layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: store.runtime_paths(),
            cwd: &planned.cwd,
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&planned.cohort.seeds),
            launch_identities: identities,
            agents: &[],
            reminder_section: None,
            leader_run: planned
                .leader_run
                .as_ref()
                .map(|(leader_index, run)| LayoutRunParams {
                    run_id: &run.run_id,
                    resume: None,
                    leader_index: *leader_index,
                    managed_launch: None,
                    cleanup: run.cleanup,
                    subagent: false,
                    result_file: run.result_file.as_deref(),
                }),
        },
    )
    .context("building team restore layout")
    .inspect_err(|_| {
        if let Some(batch) = &batch {
            let _ = store.fail_agent_launch_batch(batch);
        }
    })?;
    if let Some(hold) = hibernate_hold {
        let mut agent_index = 0usize;
        for (spec_col, out_col) in planned.layout.columns.iter().zip(&mut layout.columns) {
            for (cell, pane) in spec_col.rows.iter().zip(&mut out_col.panes) {
                if !matches!(cell, crate::harness::spec::Cell::Agent(_)) {
                    continue;
                }
                if let Some(CohortSeed::Resume(agent)) = planned.cohort.seeds.get(agent_index) {
                    let key = (agent.kind.clone(), agent.agent_id.clone());
                    if let Some(result) = hold(&key, &planned.cwd) {
                        match result {
                            Ok(argv) => pane.argv = argv,
                            Err(err) => {
                                if let Some(batch) = &batch {
                                    let _ = store.fail_agent_launch_batch(batch);
                                }
                                return Err(err);
                            }
                        }
                    }
                }
                agent_index = agent_index.saturating_add(1);
            }
        }
    }
    Ok((
        ResumeTab {
            label: planned.label.clone(),
            cwd: planned.cwd.clone(),
            env: planned.env.clone(),
            layout,
        },
        batch,
    ))
}

fn failure_warning(team: &str, label: &str, reason: &str, consequence: &str) -> String {
    if reason.contains('\n') {
        format!("cannot restore team `{team}` in {label}: {consequence}\n{reason}")
    } else {
        format!("cannot restore team `{team}` in {label}: {reason}; {consequence}")
    }
}

fn missing_team_cause(team: &str, failure: Option<String>) -> String {
    failure.unwrap_or_else(|| {
        format!("the config read for recovery has no definition for team `{team}`")
    })
}

/// Plan restorable named-team tabs from prior full agent sessions.
#[expect(
    clippy::too_many_arguments,
    reason = "the resume planners' shared inputs, borrowed from two different callers"
)]
fn plan_team_restore_tabs(
    agents: &[AgentState],
    accounts: &AccountsConfig,
    launch: &crate::config::effective::LaunchAgents,
    profiles: &ProfilesConfig,
    commands: &CommandsConfig,
    selection: &crate::config::Selection,
    project_root: Option<&Path>,
    workspace_id: &WorkspaceId,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
    fresh: bool,
    roster: &[AgentState],
    liveness: impl Fn(&AgentState) -> AgentLiveness,
    definition_failure_for: impl Fn(&str) -> Option<String>,
) -> TeamRestorePlan {
    let mut groups: BTreeMap<(String, PathBuf), Vec<&AgentState>> = BTreeMap::new();
    for agent in agents {
        if !root_session(agent) {
            continue;
        }
        let Some(team) = agent.team.as_deref().filter(|team| !team.is_empty()) else {
            continue;
        };
        let Some(worktree) = normalized_agent_worktree(agent) else {
            continue;
        };
        groups
            .entry((team.to_owned(), worktree))
            .or_default()
            .push(agent);
    }

    let mut plan = TeamRestorePlan::default();
    for ((team, cwd), group) in groups {
        let Some(newest) = newest_agent(&group) else {
            continue;
        };
        let tier_teams = launch.teams_for_cohort(
            Some(&team),
            group.iter().map(|agent| agent.profile.as_deref()),
        );
        let label = channel_label(newest.lane_name().as_ref().map(LaneName::as_str), &cwd);
        let consequence = if fresh {
            "members are not relaunched"
        } else {
            "members resume as individual sessions without the team's layout and prompt layers"
        };
        let layout = match launch.cohort_team(&team, tier_teams, commands) {
            Ok(Some(_)) => crate::harness::spec::resolve_team_under(
                &team, tier_teams, profiles, commands, selection,
            )
            .map_err(|error| error.to_string()),
            Ok(None) => Err(missing_team_cause(&team, definition_failure_for(&team))),
            Err(error) => Err(error.to_string()),
        };
        let mut layout = match layout {
            Ok(layout) => layout,
            Err(reason) => {
                plan.warnings
                    .push(failure_warning(&team, &label, &reason, consequence));
                continue;
            }
        };
        let cells = cohort_cells(&layout);
        let roster_holders = crate::agents::state::LaunchHolders::new(roster);
        let present = roster
            .iter()
            .filter(|agent| cohort_admits(roster, &roster_holders, agent, &liveness))
            .filter(|agent| agent.team.as_deref() == Some(team.as_str()))
            .filter(|agent| normalized_agent_worktree(agent).as_deref() == Some(cwd.as_path()))
            .filter(|agent| {
                row_blocking_liveness(roster, &roster_holders, agent, &liveness)
                    != RowBlocking::None
            })
            .collect::<Vec<_>>();
        if !present.is_empty() {
            let parked = group
                .iter()
                .copied()
                .filter(|agent| agent.ended_at.is_none())
                .collect::<Vec<_>>();
            for (live, parked) in match_team_cohort(&present, &cells, &team)
                .into_iter()
                .zip(match_team_cohort(&parked, &cells, &team))
            {
                if live.is_some()
                    && let Some(agent) = parked
                {
                    plan.refilled
                        .insert((agent.kind.clone(), agent.agent_id.clone()));
                }
            }
            continue;
        }
        let mut cohort = if fresh {
            fresh_cohort_plan(&cells, &team, newest, &cwd, newest.lane_name())
        } else {
            let group_agents = group.iter().copied().cloned().collect::<Vec<_>>();
            // A cohort with a resumable member whose account cannot resolve plans
            // no tab; its members fall through to the flat planner, which skips or
            // refuses the broken seat visibly.
            let Ok(cohort) = plan_cohort_members(
                &group_agents,
                accounts,
                None,
                &liveness,
                &cells,
                Some(&team),
                |path| worktree_exists(path),
                &session_backed,
            ) else {
                continue;
            };
            cohort
        };
        // Failed stamped renders leave the cohort to flat recovery with its stored providers.
        let warnings = match restore_routed_cells(
            &mut layout,
            &cohort.seeds,
            profiles,
            None,
            &ResumeOverrides {
                team: tier_teams.0.get(&team),
                selection: selection.clone(),
                ..Default::default()
            },
        ) {
            Ok(warnings) => warnings
                .into_iter()
                .map(|warning| warning.to_string())
                .collect(),
            Err(reason) => {
                plan.warnings.push(failure_warning(
                    &team,
                    &label,
                    &reason.to_string(),
                    consequence,
                ));
                continue;
            }
        };
        let channel = match &newest.lane {
            Some(lane) => lane.pin_name().map(Into::into),
            None => cohort.channel.clone(),
        };
        cohort.channel = channel.clone();
        let lane_name = newest.lane_name();
        let label = channel_label(
            lane_name
                .as_ref()
                .map(LaneName::as_str)
                .or(channel.as_deref()),
            &cwd,
        );
        let env = tab_pin_env(workspace_id, project_root, &cwd, channel.as_deref());
        let team_def = tier_teams.0.get(&team).cloned();
        let is_machine_tier = std::ptr::eq(tier_teams, &launch.machine_teams);
        plan.tabs.push(PlannedTeamTab {
            warnings,
            label,
            cwd,
            lane: newest.lane.clone(),
            env,
            team,
            team_def,
            is_machine_tier,
            layout,
            cohort,
            fresh_logins: Vec::new(),
            freshest: newest.last_activity,
            leader_run: None,
        });
    }
    plan.tabs
        .sort_by(|a, b| newest_cmp(a.freshest, &a.team, b.freshest, &b.team));
    plan
}

/// Partition agents into planned named-team tabs and flat resume candidates.
#[expect(
    clippy::too_many_arguments,
    reason = "the resume planners' shared inputs, borrowed from two different callers"
)]
pub(super) fn split_team_and_flat(
    agents: &[AgentState],
    accounts: &AccountsConfig,
    launch: &crate::config::effective::LaunchAgents,
    profiles: &ProfilesConfig,
    commands: &CommandsConfig,
    selection: &crate::config::Selection,
    project_root: Option<&Path>,
    workspace_id: &WorkspaceId,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
    fresh: bool,
    roster: &[AgentState],
    liveness: impl Fn(&AgentState) -> AgentLiveness,
    definition_failure_for: impl Fn(&str) -> Option<String>,
) -> (TeamRestorePlan, Vec<AgentState>) {
    let team = plan_team_restore_tabs(
        agents,
        accounts,
        launch,
        profiles,
        commands,
        selection,
        project_root,
        workspace_id,
        worktree_exists,
        session_backed,
        fresh,
        roster,
        liveness,
        definition_failure_for,
    );
    let flat = agents
        .iter()
        .filter(|agent| {
            !team
                .refilled
                .contains(&(agent.kind.clone(), agent.agent_id.clone()))
                && !team
                    .tabs
                    .iter()
                    .any(|planned| planned_team_matches_agent(planned, agent))
        })
        .cloned()
        .collect();
    (team, flat)
}

pub(super) fn planned_team_matches_agent(planned: &PlannedTeamTab, agent: &AgentState) -> bool {
    agent.team.as_deref() == Some(planned.team.as_str())
        && normalized_agent_worktree(agent).as_deref() == Some(planned.cwd.as_path())
}

fn normalized_agent_worktree(agent: &AgentState) -> Option<PathBuf> {
    agent
        .lane_path()
        .filter(|path| !path.is_empty())
        .map(Path::new)
        .map(crate::utils::path::normalize_path_lexical)
}

fn newest_agent<'a>(agents: &[&'a AgentState]) -> Option<&'a AgentState> {
    agents.iter().copied().min_by(|a, b| {
        b.last_activity
            .cmp(&a.last_activity)
            .then_with(|| a.agent_id.cmp(&b.agent_id))
    })
}

fn newest_cmp(
    left: Timestamp,
    left_tie: &str,
    right: Timestamp,
    right_tie: &str,
) -> std::cmp::Ordering {
    right.cmp(&left).then_with(|| left_tie.cmp(right_tie))
}

/// The environment one resume plan is built against: where the room lives, what
/// binary its panes re-enter through, how many panes it may seed, and the
/// profiles its members replay their posture from.
#[derive(Clone, Copy)]
pub struct ResumeContext<'a> {
    pub in_place: bool,
    pub project_root: Option<&'a Path>,
    pub workspace_id: &'a WorkspaceId,
    pub rimz_bin: &'a Path,
    pub runtime: &'a RuntimePaths,
    pub profiles: &'a ProfilesConfig,
    pub subagent_profiles: &'a ProfilesConfig,
    /// A launch with no flags under the room's tier availability.
    pub selection: &'a crate::config::Selection,
    pub max: usize,
    /// The machine's account declarations, used to resolve each recorded session's stamped
    /// account.
    pub accounts: &'a AccountsConfig,
}

/// Plan the resume seeds for one reborn session from the durable agent rollup.
///
/// `agents` is the audit rollup (including ended durable agents; the persisted
/// live roster protects crash candidates from the write-path reap until
/// planning completes); `ended` is the `(kind, agent_id)` set the user closed
/// cleanly from [`crate::RuntimeProjection::ended`]; `max` caps the auto-launched panes;
/// `worktree_exists` decides whether a candidate's worktree
/// is still on disk (production passes `|p| p.is_dir()`); `rimz_bin` is the
/// `rimz` executable each pane's wrapper argv names (production passes
/// `std::env::current_exe()`).
///
/// A candidate qualifies when it is in the caller-supplied roster scope, is a
/// full session (provider-native subagents ride their parent), still carries a
/// session id and worktree, and was not cleanly ended. A pane stamp identifies
/// the incarnation being replaced when present; a `session.rebirth` boundary
/// retires old stamps, so an unstamped durable candidate remains resumable and
/// dedupes by provider session identity. One pane hosts one agent: a relaunch
/// that re-used a pane id collapses to its newest stamp — the same rule the live
/// sidebar binds by (`PaneBindingIndex`, in `store::snapshot::panes`) —
/// while distinct sessions without stamps each remain candidates.
pub fn plan_resume(
    agents: &[AgentState],
    ended: &BTreeSet<(AgentKind, AgentSessionId)>,
    ctx: ResumeContext<'_>,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
) -> ResumePlan {
    plan_resume_detailed(agents, ended, ctx, worktree_exists, session_backed, |_| {
        None
    })
    .lower()
}

/// Overrides and machine policy for one explicitly selected session.
#[derive(Default)]
pub struct SingleResumeOptions<'a> {
    pub overrides: ResumeOverrides<'a>,
    pub login: Option<&'a LoginName>,
    pub isolation: Option<crate::config::Isolation>,
    pub machine_isolation: crate::config::Isolation,
}

/// Resolved launch facts for preflight and post-placement assistance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeLaunchFacts {
    pub isolation: crate::config::Isolation,
    pub skills: bool,
    pub tier_fallback: Option<crate::agents::LaunchParams>,
}

/// Plan one recorded session with explicit launch overrides.
pub fn plan_recorded_resume(
    agent: &AgentState,
    ctx: ResumeContext<'_>,
    options: &SingleResumeOptions<'_>,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
) -> (ResumePlan, Option<ResumeLaunchFacts>) {
    let candidates =
        ResumeCandidate::from_agent(agent, options.login, ctx.accounts, || session_backed(agent))
            .into_iter()
            .collect();
    let (plan, facts, _) =
        plan_resume_candidates_detailed(candidates, ctx, worktree_exists, Some(options), None);
    (plan.lower(), facts)
}

pub fn plan_recorded_seat_resume(
    agent: &AgentState,
    peers: &[AgentState],
    restore: &LaneRestoreConfig,
    ctx: ResumeContext<'_>,
    options: &SingleResumeOptions<'_>,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
) -> (
    ResumePlan,
    Option<ResumeLaunchFacts>,
    Option<crate::config::Team>,
) {
    let candidates =
        ResumeCandidate::from_agent(agent, options.login, ctx.accounts, || session_backed(agent))
            .into_iter()
            .collect();
    let mut peer_refs: Vec<&AgentState> = peers.iter().collect();
    if !peer_refs
        .iter()
        .any(|peer| peer.kind == agent.kind && peer.agent_id == agent.agent_id)
    {
        peer_refs.push(agent);
    }
    let lane_name = agent.lane_name();
    let worktree = agent
        .lane_path()
        .map(Path::new)
        .or(ctx.project_root)
        .unwrap_or_else(|| Path::new(""));
    let label = channel_label(lane_name.as_ref().map(LaneName::as_str), worktree);
    let (plan, facts, team) = plan_resume_candidates_detailed(
        candidates,
        ctx,
        worktree_exists,
        Some(options),
        Some(SplitMemberRestore {
            restore,
            peers: &peer_refs,
            label,
        }),
    );
    (plan.lower(), facts, team.cloned())
}

/// Adopt an exact provider session with a new handle and the selected solo profile.
pub fn plan_provider_resume(
    observation: &LocalSessionObservation,
    profile: Option<&str>,
    agents: &[AgentState],
    ctx: ResumeContext<'_>,
    options: &SingleResumeOptions<'_>,
) -> (String, ResumePlan, Option<ResumeLaunchFacts>) {
    let name = crate::agents::petname::mint(|name| {
        agents
            .iter()
            .any(|agent| agent.name.as_deref() == Some(name))
    });
    let candidates = ResumeCandidate::from_observation(observation, ctx.project_root)
        .map(|mut candidate| {
            candidate.identity.name = Some(name.clone());
            candidate.identity.profile = profile.map(str::to_owned);
            candidate
        })
        .into_iter()
        .collect();
    let (plan, facts, _) =
        plan_resume_candidates_detailed(candidates, ctx, Path::is_dir, Some(options), None);
    let mut plan = plan.lower();
    // An unrecorded session has no RimZ row to end when its cwd is gone.
    plan.agents_to_end.clear();
    (name, plan, facts)
}

/// `carried` names the open run each agent's resumed launch binds again.
pub(super) fn plan_resume_detailed(
    agents: &[AgentState],
    ended: &BTreeSet<(AgentKind, AgentSessionId)>,
    ctx: ResumeContext<'_>,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
    carried: impl Fn(&AgentState) -> Option<CarriedRun>,
) -> DetailedResumePlan {
    let candidates = agents
        .iter()
        .filter(|agent| !ended.contains(&(agent.kind.clone(), agent.agent_id.clone())))
        .filter_map(|agent| {
            let mut candidate =
                ResumeCandidate::from_agent(agent, None, ctx.accounts, || session_backed(agent))?;
            candidate.identity.run = carried(agent);
            Some(candidate)
        })
        .collect();
    plan_resume_candidates_detailed(candidates, ctx, worktree_exists, None, None).0
}

struct SplitMemberRestore<'a> {
    restore: &'a LaneRestoreConfig,
    peers: &'a [&'a AgentState],
    label: String,
}

struct SplitMemberWarning {
    team: String,
    cause: String,
    handles: Vec<String>,
}

impl<'a> SplitMemberRestore<'a> {
    fn posture(
        &self,
        candidate: &ResumeCandidate,
        request: PostureRequest<'_>,
        profiles: &ProfilesConfig,
        fallback: Option<&ProfilesConfig>,
        selection: &crate::config::Selection,
    ) -> (
        ResumePosture,
        Option<SplitMemberWarning>,
        Option<&'a crate::config::Team>,
    ) {
        let identity = &candidate.identity;
        let Some((name, role)) = identity.team.as_deref().zip(identity.role.as_deref()) else {
            return (
                resolve_posture_under(request, profiles, fallback, selection),
                None,
                None,
            );
        };
        let agent = self
            .peers
            .iter()
            .copied()
            .find(|peer| peer.kind == identity.kind && peer.agent_id == identity.session_id);
        let (team, binding) = match resolve_seat_team_binding(
            &self.restore.effective,
            agent,
            self.peers,
            name,
            Some(role),
            identity.profile.as_deref(),
        ) {
            SeatTeamBinding::Bound(team, binding) => (team, binding),
            SeatTeamBinding::Fallback(teams, _) => {
                let warning = self.warning(identity, name, self.unbound_cause(teams, name, role));
                let solo = resolve_posture_under(request, profiles, fallback, selection);
                return (solo, Some(warning), None);
            }
        };
        match resolve_bound_seat_posture(
            request,
            profiles,
            fallback,
            binding,
            (name, team),
            selection,
        ) {
            BoundSeatPosture::Team(posture) => (posture, None, Some(team)),
            BoundSeatPosture::SoloFallback { solo, reason } => {
                let warning = solo
                    .degraded
                    .is_none()
                    .then(|| self.warning(identity, name, reason.to_string()));
                (solo, warning, None)
            }
        }
    }

    fn unbound_cause(&self, teams: &TeamsConfig, name: &str, role: &str) -> String {
        match self
            .restore
            .effective
            .cohort_team(name, teams, &self.restore.commands)
        {
            Ok(Some(team)) => crate::harness::spec::LayoutErr::UnknownRoleInTeam {
                team: name.to_owned(),
                role: role.to_owned(),
                valid_roles: crate::harness::spec::valid_team_roles(team),
                suggestion: "".into(),
            }
            .to_string(),
            Ok(None) => {
                missing_team_cause(name, self.restore.failed_definitions.get(name).cloned())
            }
            Err(error) => error.to_string(),
        }
    }

    fn warning(
        &self,
        identity: &ResumeLaunchIdentity,
        team: &str,
        cause: String,
    ) -> SplitMemberWarning {
        let handles = self
            .peers
            .iter()
            .find(|agent| agent.kind == identity.kind && agent.agent_id == identity.session_id)
            .map(|agent| crate::address::named_handle(agent, self.peers, true))
            .into_iter()
            .collect();
        SplitMemberWarning {
            team: team.to_owned(),
            cause,
            handles,
        }
    }
}

fn plan_resume_candidates_detailed<'a>(
    mut candidates: Vec<ResumeCandidate>,
    ctx: ResumeContext<'_>,
    worktree_exists: impl Fn(&Path) -> bool,
    single: Option<&SingleResumeOptions<'_>>,
    split: Option<SplitMemberRestore<'a>>,
) -> (
    DetailedResumePlan,
    Option<ResumeLaunchFacts>,
    Option<&'a crate::config::Team>,
) {
    candidates.sort_by(|left, right| {
        newest_cmp(
            left.last_activity,
            left.identity.session_id.as_str(),
            right.last_activity,
            right.identity.session_id.as_str(),
        )
    });

    let mut seen: HashSet<ResumeCandidateKey> = HashSet::new();
    let mut plan = DetailedResumePlan::default();
    let mut tabs: Vec<PlannedResumeTab> = Vec::new();
    let mut member_warnings: Vec<SplitMemberWarning> = Vec::new();
    let mut facts = None;
    let mut resolved_team = None;
    for mut candidate in candidates {
        // An older relaunch that re-used a pane is superseded by the newest
        // stamp. Rebirth-retired stamps fall back to provider session identity.
        if !seen.insert(candidate.key()) {
            continue;
        }
        let channel = candidate_room_channel(candidate.identity.lane.as_ref());
        let lane_label = candidate.lane_label.clone().or_else(|| {
            candidate
                .identity
                .lane
                .as_ref()
                .map(|lane| lane.routing_name().into())
        });
        let label = build_label(
            &candidate.identity.kind,
            lane_label.as_deref(),
            &candidate.cwd,
        );
        if candidate.identity.checkout.is_none() && !worktree_exists(&candidate.cwd) {
            plan.agents_to_end.push((
                candidate.identity.kind.clone(),
                candidate.identity.session_id.clone(),
            ));
            continue;
        }
        if crate::agents::registry::session_not_recorded(
            candidate.identity.kind.as_str(),
            &candidate.identity.session_id,
        ) {
            plan.skip(&candidate, label, ResumeSkipReason::SessionNotRecorded);
            continue;
        }
        if !crate::agents::registry::session_resumable(
            candidate.identity.kind.as_str(),
            &candidate.identity.session_id,
        ) {
            plan.skip(&candidate, label, ResumeSkipReason::NoResumeSupport);
            continue;
        }
        if !candidate.conversation_present {
            plan.skip(&candidate, label, ResumeSkipReason::NoConversation);
            continue;
        }
        if let Some(error) = candidate.login_error.take() {
            plan.warnings.push(error.to_string());
            plan.first_account_error.get_or_insert(error);
            plan.skip(&candidate, label, ResumeSkipReason::AccountUnavailable);
            continue;
        }
        let seeded = tabs.iter().map(PlannedResumeTab::pane_count).sum::<usize>();
        if seeded >= ctx.max {
            plan.skip(&candidate, label, ResumeSkipReason::OverCap);
            continue;
        }
        // Resume plans root sessions only, so no candidate is a launched child.
        let (scope, profiles) = ProfileScope::for_launch(candidate.identity.profile_scope, false)
            .resolve_launch(
                candidate.identity.profile.as_deref(),
                ctx.profiles,
                ctx.subagent_profiles,
            );
        let fallback = (scope == ProfileScope::Subagents).then_some(ctx.profiles);
        // The pane runs the supervised exec wrapper, not the agent CLI
        // directly: every agent launch funnels through `rimz agents exec`,
        // which replays the durable launch identity, applies trusted
        // `[[agents]]` env, definition env, and the adapter's launch pins
        // before spawning the resume argv.
        let request = PostureRequest {
            record: candidate.identity.record.as_deref(),
            profile: candidate.identity.profile.as_deref(),
            kind: &candidate.identity.kind,
            stamped_mode: candidate.stamped_mode,
            stamped_tier: candidate.identity.tier.as_deref(),
            stamped_middleware: candidate.identity.middleware.as_deref(),
            stamped_labels: Some(&candidate.identity.labels),
        };
        let seat_login = candidate.identity.login.clone().unwrap_or_default();
        let single_harness = single
            .and_then(|options| options.overrides.selection.harness_flag())
            .filter(|rt| rt.kind() == candidate.identity.kind.as_str());
        let seat_selection = ctx
            .selection
            .for_login(candidate.identity.kind.as_str(), Some(&seat_login))
            .harness(single_harness.or_else(|| ctx.selection.harness_flag()));
        let (mut posture, member_warning, candidate_team) = if let Some(split) = &split {
            split.posture(&candidate, request, profiles, fallback, &seat_selection)
        } else {
            (
                resolve_posture_under(request, profiles, fallback, &seat_selection),
                None,
                None,
            )
        };
        let mut launch_warnings = Vec::new();
        if let Some(options) = single {
            let overrides = &options.overrides;
            if overrides.permission_mode.is_some()
                || !overrides.preset.is_empty()
                || overrides.selection.tier_flag().is_some()
                || overrides.selection.harness_flag().is_some()
            {
                let mut cell = posture.launch.clone().into_cell(
                    candidate.identity.kind.clone(),
                    candidate.identity.profile.clone(),
                );
                cell.launch.team = candidate.identity.team.clone();
                cell.launch.role = candidate.identity.role.clone();
                let effective_overrides = ResumeOverrides {
                    team: candidate_team.or(overrides.team),
                    permission_mode: overrides.permission_mode,
                    preset: overrides.preset.clone(),
                    selection: overrides.selection.clone(),
                };
                let override_selection = overrides
                    .selection
                    .for_login(candidate.identity.kind.as_str(), Some(&seat_login));
                match restore_resume_cell(
                    &mut cell,
                    request,
                    profiles,
                    fallback,
                    &effective_overrides,
                    &override_selection,
                    Some(&posture),
                    true,
                ) {
                    Ok(warnings) => launch_warnings = warnings,
                    Err(reason) => {
                        // The cell replays the record, so `Unresolved` here is
                        // finalize refusing an override, not the profile.
                        let reason = match reason {
                            PostureDegrade::OverrideRejected { reason }
                            | PostureDegrade::Unresolved { reason, .. } => reason,
                            reason => reason.to_string(),
                        };
                        plan.skip(
                            &candidate,
                            label,
                            ResumeSkipReason::OverrideRejected(reason),
                        );
                        continue;
                    }
                }
                posture.launch = ResumeLaunchPosture::from(&cell);
            }
            posture.launch.isolation = options.isolation.or(posture.launch.isolation);
        }
        if matches!(
            posture.degraded.as_ref(),
            Some(PostureDegrade::PromptUnsupported { .. })
        ) {
            plan.warnings.extend(
                posture
                    .degraded
                    .as_ref()
                    .map(|reason| format!("{reason}; not resuming")),
            );
            plan.skip(&candidate, label, ResumeSkipReason::PromptUnsupported);
            continue;
        }
        let command = match crate::harness::plan::resume_command(
            ctx.rimz_bin,
            ctx.runtime,
            &candidate.identity,
            &posture.launch,
            !ctx.in_place,
            candidate
                .identity
                .checkout
                .as_ref()
                .map(|_| candidate.cwd.as_path()),
        ) {
            Ok(command) => command,
            Err(error) => {
                plan.skip(
                    &candidate,
                    label,
                    ResumeSkipReason::ExecRequestUnavailable(error.to_string()),
                );
                continue;
            }
        };
        plan.warnings.extend(
            launch_warnings
                .into_iter()
                .map(|warning| warning.to_string()),
        );
        plan.warnings.extend(
            posture
                .degraded
                .as_ref()
                .map(|reason| format!("{reason}; resuming bare")),
        );
        if let Some(mut warning) = member_warning {
            if let Some(prior) = member_warnings
                .iter_mut()
                .find(|prior| prior.team == warning.team && prior.cause == warning.cause)
            {
                prior.handles.append(&mut warning.handles);
            } else {
                member_warnings.push(warning);
            }
        }
        if let Some(options) = single {
            let isolation = crate::config::Isolation::resolve(
                crate::harness::plan::effective_resume_isolation(
                    posture.launch.isolation,
                    candidate.identity.isolation,
                ),
                posture.launch.isolation_default,
                options.machine_isolation,
            );
            facts = Some(ResumeLaunchFacts {
                isolation,
                skills: posture.launch.skills.is_some(),
                tier_fallback: posture
                    .launch
                    .tier
                    .as_ref()
                    .filter(|stamp| {
                        options.overrides.selection.tier_flag().is_some() && stamp.moved()
                    })
                    .map(|stamp| crate::agents::LaunchParams {
                        profile: candidate.identity.profile.clone(),
                        tier: Some(stamp.clone()),
                        ..Default::default()
                    }),
            });
            if let Some(stamp) = candidate.effective_isolation
                && stamp != isolation
            {
                let name = candidate
                    .identity
                    .name
                    .as_deref()
                    .unwrap_or(candidate.identity.session_id.as_str());
                plan.warnings
                    .push(format!("@{name} ran {stamp}; resuming under {isolation}"));
            }
        }
        let tab_label = channel.as_deref().map_or_else(
            || {
                crate::agents::pane_title::short_label(
                    candidate.identity.profile.as_deref(),
                    &candidate.identity.kind,
                )
                .to_owned()
            },
            |channel| format!("#{channel}"),
        );
        let resumed_key = (
            candidate.identity.kind.clone(),
            candidate.identity.session_id.clone(),
        );
        let launch = crate::agents::LaunchParams {
            profile: candidate.identity.profile.clone(),
            team: candidate.identity.team.clone(),
            role: candidate.identity.role.clone(),
            automation: candidate.identity.automation.clone(),
            ..Default::default()
        };
        let pane_name = crate::agents::pane_title::title(
            crate::agents::pane_title::Seat::from_launch(
                &candidate.identity.kind,
                candidate.identity.name.as_deref(),
                &launch,
            ),
            &[],
        );
        let resumed = BTreeSet::from([resumed_key.clone()]);
        let env = tab_pin_env(
            ctx.workspace_id,
            ctx.project_root,
            candidate.lane_path(),
            channel.as_deref(),
        );
        tabs.push(PlannedResumeTab {
            tab: ResumeTab {
                label: tab_label,
                cwd: candidate.lane_path().to_path_buf(),
                env,
                layout: crate::mux::LayoutPanes {
                    columns: vec![crate::mux::LayoutColumn {
                        panes: vec![crate::mux::PaneCmd {
                            argv: command,
                            name: Some(pane_name),
                        }],
                        stacked: false,
                    }],
                    focused_pane: 0,
                },
            },
            pane_keys: vec![resumed_key.clone()],
            freshest: candidate.last_activity,
            resumed,
        });
        plan.resumed.insert(resumed_key);
        resolved_team = resolved_team.or(candidate_team);
    }
    if let Some(split) = split {
        plan.warnings
            .extend(member_warnings.into_iter().map(|warning| {
                let consequence = format!(
                    "members {} resume as individual sessions without the team's prompt layers",
                    warning.handles.join(", ")
                );
                failure_warning(&warning.team, &split.label, &warning.cause, &consequence)
            }));
    }
    plan.tabs = tabs;
    (plan, facts, resolved_team)
}

/// The pane identity pin a resume tab starts its panes with. Only planner
/// tests plan without a project root; they get no pin.
fn tab_pin_env(
    workspace_id: &WorkspaceId,
    project_root: Option<&Path>,
    cwd: &Path,
    channel: Option<&str>,
) -> BTreeMap<String, String> {
    project_root.map_or_else(BTreeMap::new, |project_root| {
        crate::workspace::pane_pin_env(workspace_id, project_root, cwd, channel)
    })
}

/// The lane name a candidate's tab and pane identity carry: its lane's pin
/// name, absent for a row with no lane.
fn candidate_room_channel(lane: Option<&crate::ids::Lane>) -> Option<String> {
    lane?.pin_name().map(Into::into)
}

/// Plan one explicit cohort relaunch from the durable agent rollup.
///
/// `cells` is the launch layout's agent cells in display order. `team` is the
/// named-team spec, when the launch resolved one. The caller supplies liveness
/// and worktree existence so the matching rules stay pure and testable.
/// A named team with no matching member reopens every seat fresh at its newest
/// checkout held by a pending board.
#[expect(
    clippy::too_many_arguments,
    reason = "pure cohort resume planner takes accounts, explicit login, liveness, and backing probes"
)]
pub fn plan_cohort_resume(
    agents: &[AgentState],
    accounts: &AccountsConfig,
    explicit_login: Option<&LoginName>,
    liveness: impl Fn(&AgentState) -> AgentLiveness,
    cells: &[CohortCell],
    team: Option<&str>,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
) -> Result<CohortResumePlan, CohortResumeErr> {
    let plan = plan_cohort_members(
        agents,
        accounts,
        explicit_login,
        liveness,
        cells,
        team,
        &worktree_exists,
        session_backed,
    );
    if !matches!(&plan, Err(CohortResumeErr::NothingToResume { .. })) {
        return plan;
    }
    let Some(team) = team else {
        return plan;
    };
    let held = crate::address::launch_occupants(agents.iter().filter(|agent| {
        agent.parent_agent_id.is_none()
            && !agent.agent_id.is_empty()
            && agent.team.as_deref() == Some(team)
    }))
    .into_iter()
    .filter_map(|agent| {
        let checkout = Path::new(agent.lane_path()?);
        if !worktree_exists(checkout) {
            return None;
        }
        let hold = inspect_team_hold(agents, checkout)?;
        (hold.instance.team() == team && matches!(&hold.reason, TeamHoldReason::BoardStage(_)))
            .then_some((agent, hold))
    })
    .min_by(|(left, _), (right, _)| {
        newest_cmp(
            left.last_activity,
            left.agent_id.as_str(),
            right.last_activity,
            right.agent_id.as_str(),
        )
    });
    let Some((newest, hold)) = held else {
        return plan;
    };
    Ok(fresh_cohort_plan(
        cells,
        team,
        newest,
        &hold.checkout,
        hold.instance.lane().cloned(),
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "cohort member planning takes accounts, explicit login, liveness, and backing probes"
)]
fn plan_cohort_members(
    agents: &[AgentState],
    accounts: &AccountsConfig,
    explicit_login: Option<&LoginName>,
    liveness: impl Fn(&AgentState) -> AgentLiveness,
    cells: &[CohortCell],
    team: Option<&str>,
    worktree_exists: impl Fn(&Path) -> bool,
    session_backed: impl Fn(&AgentState) -> bool,
) -> Result<CohortResumePlan, CohortResumeErr> {
    let spec = cohort_spec_label(cells, team);
    let holders = crate::agents::state::LaunchHolders::new(agents);
    let candidates = cohort_candidates(agents, &holders, &liveness, worktree_exists);
    let matches = match_cohort(&candidates, cells, team);

    let matched_any = matches.iter().any(Option::is_some);
    if !matched_any {
        return Err(CohortResumeErr::NothingToResume { spec });
    }

    let mut live = Vec::new();
    let mut foreign = Vec::new();
    for agent in matches.iter().flatten().copied() {
        match row_blocking_liveness(agents, &holders, agent, &liveness) {
            RowBlocking::Live => live.push(agent),
            RowBlocking::ForeignNamespace => foreign.push(cohort_agent_label(agent)),
            RowBlocking::None => {}
        }
    }
    if !live.is_empty() {
        let checkout = live
            .iter()
            .copied()
            .min_by(|left, right| {
                newest_cmp(
                    left.last_activity,
                    left.agent_id.as_str(),
                    right.last_activity,
                    right.agent_id.as_str(),
                )
            })
            .filter(|agent| {
                agent
                    .lane
                    .as_ref()
                    .is_some_and(|lane| lane.home() == crate::ids::LaneHome::Worktree)
            })
            .and_then(|agent| agent.lane_path().map(PathBuf::from));
        let labels = live.into_iter().map(cohort_agent_label).collect();
        return Err(CohortResumeErr::MembersStillLive { labels, checkout });
    }
    if !foreign.is_empty() {
        return Err(CohortResumeErr::MembersForeignNamespace { labels: foreign });
    }

    let newest = matches
        .iter()
        .flatten()
        .copied()
        .min_by(|left, right| {
            newest_cmp(
                left.last_activity,
                left.agent_id.as_str(),
                right.last_activity,
                right.agent_id.as_str(),
            )
        })
        .expect("matched_any guarantees one matched member");
    let cwd = agent_worktree(newest);
    let channel = newest
        .lane
        .as_ref()
        .and_then(crate::ids::Lane::pin_name)
        .map(Into::into);
    // cohort_candidates admits only agents with an existing working directory.
    let lane_label = lane_label(
        Some(newest),
        channel.as_deref(),
        cwd.as_deref()
            .expect("cohort candidate has a working directory"),
    );
    let mut lanes = BTreeMap::<_, Vec<_>>::new();
    for agent in &candidates {
        lanes
            .entry((normalized_agent_worktree(agent), agent.lane_name()))
            .or_default()
            .push(*agent);
    }
    // Team roles fill across lanes, so the chosen lane's own match can hold a
    // live member another lane's closed seat replaced; it still counts.
    let chosen_lane = (normalized_agent_worktree(newest), newest.lane_name());
    let matching_lanes = lanes
        .iter()
        .filter(|(lane, lane_agents)| {
            if **lane == chosen_lane {
                return true;
            }
            let matches = match_cohort(lane_agents, cells, team);
            matches.iter().any(Option::is_some)
                && matches.iter().flatten().all(|agent| {
                    row_blocking_liveness(agents, &holders, agent, &liveness) == RowBlocking::None
                })
        })
        .count();
    let launch_group = newest
        .launch_group
        .as_deref()
        .filter(|group| !group.is_empty())
        .map(ToOwned::to_owned);

    let mut seeds = Vec::with_capacity(cells.len());
    let mut fresh = Vec::new();
    let mut refilled = BTreeSet::new();
    let resumable: Vec<bool> = matches
        .iter()
        .map(|matched| matched.is_some_and(|agent| agent.resumable() && session_backed(agent)))
        .collect();
    if explicit_login.is_some() {
        let kinds = cells
            .iter()
            .zip(&matches)
            .zip(&resumable)
            .map(|((cell, matched), &can_resume)| {
                matched
                    .filter(|_| can_resume)
                    .map_or(&cell.kind, |agent| &agent.kind)
                    .clone()
            })
            .collect::<BTreeSet<_>>();
        if kinds.len() > 1 {
            return Err(CohortResumeErr::MultipleAccountKinds {
                kinds: kinds.into_iter().collect(),
            });
        }
    }
    for (index, cell) in cells.iter().enumerate() {
        let matched = matches[index];
        let seed = match matched {
            Some(agent) if resumable[index] => {
                let login = relaunch_login(agent, explicit_login, true, accounts)
                    .map_err(CohortResumeErr::Login)?;
                CohortSeed::Resume(Box::new(AgentState {
                    login: login.stamp(),
                    ..agent.clone()
                }))
            }
            Some(agent) => {
                if team.is_none() && cells.len() == 1 {
                    return Err(CohortResumeErr::SessionNotResumable {
                        label: cohort_agent_label(agent),
                    });
                }
                fresh.push(cohort_fresh_label_for_agent(agent));
                refilled.insert((agent.kind.clone(), agent.agent_id.clone()));
                CohortSeed::Fresh
            }
            None => {
                let label = cwd
                    .as_deref()
                    .map(|cwd| {
                        build_label(
                            cell.kind.as_str(),
                            crate::address::lane_label(newest).as_deref(),
                            cwd,
                        )
                    })
                    .unwrap_or_else(|| cell.kind.as_str().to_owned());
                fresh.push(label);
                CohortSeed::Fresh
            }
        };
        seeds.push(seed);
    }

    Ok(CohortResumePlan {
        spec,
        lane_label,
        matching_lanes,
        seeds,
        cwd,
        channel,
        fresh,
        launch_group,
        refilled,
    })
}

fn fresh_cohort_plan(
    cells: &[CohortCell],
    team: &str,
    newest: &AgentState,
    cwd: &Path,
    channel: Option<LaneName>,
) -> CohortResumePlan {
    let channel = channel.map(String::from);
    CohortResumePlan {
        spec: cohort_spec_label(cells, Some(team)),
        lane_label: lane_label(Some(newest), channel.as_deref(), cwd),
        matching_lanes: 1,
        seeds: vec![CohortSeed::Fresh; cells.len()],
        cwd: Some(cwd.to_owned()),
        channel,
        fresh: cells
            .iter()
            .map(|cell| {
                build_label(
                    cell.kind.as_str(),
                    crate::address::lane_label(newest).as_deref(),
                    cwd,
                )
            })
            .collect(),
        launch_group: None,
        refilled: BTreeSet::new(),
    }
}

/// Overrides applied to a resumed session (or a cohort refill seat), before
/// stamping the next launch record.
#[derive(Default)]
pub struct ResumeOverrides<'a> {
    pub team: Option<&'a crate::config::Team>,
    pub permission_mode: Option<PermissionMode>,
    pub preset: crate::agents::LaunchPreset,
    /// `--harness` and `--tier` with the tier table and availability they read: `--tier` takes
    /// only that row on the session's engine, never a higher tier.
    pub selection: crate::config::Selection,
}

/// The account login `cell` launches on for `seed`: the resumed seat's own
/// login (`default` when unstamped), or the fresh cell's explicit `--account`
/// (`None` when the room's selection applies).
pub(crate) fn cohort_seat_login(
    cell: &crate::harness::spec::AgentCell,
    seed: &CohortSeed,
) -> Option<LoginName> {
    match seed {
        CohortSeed::Resume(agent) => Some(agent.login.clone().unwrap_or_default()),
        CohortSeed::Fresh => cell.launch.login.clone(),
    }
}

/// The `--account <other>` fix wording when the command accepts `--account`
/// and another declared account of `login`'s kind can run this launch:
/// any other declared account for a fresh start (`!resumes`), or another
/// account in the same history pool when resuming (`resumes`).
pub fn account_move_hint(
    login: &crate::agents::ProviderLogin,
    resumes: bool,
    accounts: &AccountsConfig,
) -> Option<&'static str> {
    if accounts.named(login.kind()).is_none_or(BTreeMap::is_empty) {
        return None;
    }
    let (catalog, _) = crate::agents::LoginCatalog::room_view(accounts);
    let movable = catalog.all().any(|other| {
        other.kind() == login.kind()
            && other.name() != login.name()
            && (!resumes || other.pool() == login.pool())
    });
    movable.then_some("pass `--account <other>` to run it on another account")
}

/// Attach an [`account_move_hint`] action to `err` when `hint` is `Some`.
pub fn with_account_move_hint(err: anyhow::Error, hint: Option<&'static str>) -> anyhow::Error {
    match hint {
        Some(action) => anyhow::anyhow!("{err:#}; or {action}"),
        None => err,
    }
}

pub(crate) fn refill_seat_request(
    cell: &crate::harness::spec::AgentCell,
    overrides: &ResumeOverrides<'_>,
) -> crate::harness::seat::SeatRequest {
    let model = crate::harness::seat::normalized_preset_value(overrides.preset.model.as_deref());
    let effort = crate::harness::seat::normalized_preset_value(overrides.preset.effort.as_deref());
    crate::harness::seat::SeatRequest {
        profile: Some(
            cell.launch
                .profile
                .as_deref()
                .map(crate::config::public_profile_name)
                .map(str::to_owned)
                .unwrap_or_else(|| cell.kind.to_string()),
        ),
        harness: overrides.selection.harness_flag(),
        model: overrides
            .selection
            .tier_flag()
            .map(|tier| tier.to_string())
            .or(model),
        effort,
        account: cell.launch.login.clone(),
        mode: overrides.permission_mode,
        isolation: cell.launch.isolation,
        budget: None,
        timeout: None,
        max_turns: None,
        fast: overrides.preset.fast,
    }
}

/// Rebuild cohort members before preflight and pane compilation.
pub fn restore_routed_cells(
    layout: &mut LayoutSpec,
    seeds: &[CohortSeed],
    profiles: &ProfilesConfig,
    subagent_profiles: Option<&ProfilesConfig>,
    overrides: &ResumeOverrides<'_>,
) -> Result<Vec<crate::harness::plan::LaunchFinalizeWarning>, PostureDegrade> {
    let mut warnings = Vec::new();
    for (cell, seed) in layout.agent_cells_mut().zip(seeds) {
        let (kind, profile) = match seed {
            CohortSeed::Resume(agent) => (agent.kind.clone(), agent.profile.clone()),
            CohortSeed::Fresh => (cell.kind.clone(), cell.launch.profile.clone()),
        };
        let (own_profiles, fallback) = match seed {
            CohortSeed::Resume(agent) => {
                let scope =
                    ProfileScope::for_launch(agent.profile_scope, agent.is_launched_child());
                let (resolved_scope, own) = match subagent_profiles {
                    Some(sub) => scope.resolve_launch(profile.as_deref(), profiles, sub),
                    None => (ProfileScope::Agents, profiles),
                };
                let fallback = (resolved_scope == ProfileScope::Subagents).then_some(profiles);
                (own, fallback)
            }
            CohortSeed::Fresh => (profiles, None),
        };
        let request = match seed {
            CohortSeed::Resume(agent) => PostureRequest {
                record: agent.record.as_deref(),
                profile: profile.as_deref(),
                kind: &kind,
                stamped_mode: agent.mode,
                stamped_tier: agent.tier.as_deref(),
                stamped_middleware: agent.middleware.as_deref(),
                stamped_labels: Some(&agent.labels),
            },
            CohortSeed::Fresh => PostureRequest {
                record: None,
                profile: profile.as_deref(),
                kind: &kind,
                stamped_mode: cell.launch.mode,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
        };
        match seed {
            CohortSeed::Resume(_) => {
                let seat_login = cohort_seat_login(cell, seed);
                let seat_selection = overrides
                    .selection
                    .for_login(kind.as_str(), seat_login.as_ref());
                warnings.extend(restore_resume_cell(
                    cell,
                    request,
                    own_profiles,
                    fallback,
                    overrides,
                    &seat_selection,
                    None,
                    true,
                )?);
            }
            CohortSeed::Fresh => {
                let seat_request = refill_seat_request(cell, overrides);
                let knobs = crate::harness::seat::LaunchKnobs {
                    auto_compact: overrides.preset.auto_compact.clone(),
                    system_prompt_file: overrides.preset.system_prompt_file.clone(),
                    append_system_prompt_files: overrides.preset.append_system_prompt_files.clone(),
                    passthrough: Vec::new(),
                };
                let inputs = seat_request.to_seat_inputs_with_knobs(Some(&knobs));
                let seat_selection = overrides
                    .selection
                    .without_flags()
                    .tier(inputs.overrides.tier)
                    .harness(inputs.overrides.harness)
                    .for_login(kind.as_str(), inputs.overrides.login.as_ref());
                let seat_overrides = ResumeOverrides {
                    team: overrides.team,
                    permission_mode: inputs.overrides.mode,
                    preset: inputs.overrides.preset,
                    selection: seat_selection.clone(),
                };
                warnings.extend(restore_resume_cell(
                    cell,
                    request,
                    own_profiles,
                    fallback,
                    &seat_overrides,
                    &seat_selection,
                    None,
                    false,
                )?);
            }
        }
    }
    Ok(warnings)
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared cell restoration carries seat-scoped selection alongside cohort overrides"
)]
fn restore_resume_cell(
    cell: &mut crate::harness::spec::AgentCell,
    request: PostureRequest<'_>,
    profiles: &ProfilesConfig,
    fallback: Option<&ProfilesConfig>,
    overrides: &ResumeOverrides<'_>,
    selection: &crate::config::Selection,
    replayed: Option<&ResumePosture>,
    is_resume: bool,
) -> Result<Vec<crate::harness::plan::LaunchFinalizeWarning>, PostureDegrade> {
    let preset = &overrides.preset;
    let kind = request.kind.clone();
    let profile = request.profile;
    let error = |reason: String| PostureDegrade::OverrideRejected { reason };
    let role = overrides.team.and_then(|team| {
        team.roles
            .iter()
            .find(|role| cell.launch.role.as_deref() == Some(role.role.as_str()))
    });
    let explicit_harness = selection.harness_flag();
    let flags = selection.clone().model(preset.model.as_deref());
    if let Some(reason) = explicit_harness
        .and_then(|harness| crate::config::engine::cross_kind_resume(kind.as_str(), harness))
    {
        return Err(error(reason));
    }
    // Legacy unstamped members retain the resolved layout, including role prompt layers.
    let mut posture = if let Some(replayed) = replayed {
        let mut posture = replayed.launch.clone();
        if replayed.degraded.is_some()
            && let Some(harness) = explicit_harness
        {
            harness.apply_variant_args(&mut posture.args);
        }
        posture
    } else if is_resume
        && (request.record.is_some()
            || request.stamped_tier.is_some()
            || (cell.launch.tier.is_some() && flags.has_availability()))
    {
        let replay_selection = if request.record.is_some() || request.stamped_tier.is_some() {
            crate::config::Selection::new(flags.tiers()).harness(explicit_harness)
        } else {
            flags
                .without_flags()
                .harness(explicit_harness)
                .resume(kind.as_str(), None, None)
        };
        resolve_posture_with_role(
            PostureRequest {
                profile: profile.or(cell.launch.profile.as_deref()),
                ..request
            },
            profiles,
            fallback,
            role,
            None,
            &replay_selection,
        )?
    } else {
        let mut posture = ResumeLaunchPosture::from(&*cell);
        if is_resume {
            posture.middleware = request.stamped_middleware.cloned().map(Box::new);
            posture.labels = request.stamped_labels.cloned().unwrap_or_default();
        }
        if let Some(harness) = explicit_harness {
            harness.apply_variant_args(&mut posture.args);
        }
        posture
    };
    if flags.tier_flag().is_some() || flags.model_flag().is_some() {
        // As a fresh `--tier` or `--model` launch: the build under that model on the session's
        // kind gives the effort, from the definition, then the harness base, then the built-in
        // default.
        if let Some(model) = flags.model_flag()
            && let Some(adapter) = find_definition(kind.as_str())
        {
            // A provider with no model flag refuses `--model` itself, ahead of any build under it.
            crate::harness::plan::apply_preset_args(
                &mut Vec::new(),
                adapter,
                &crate::agents::LaunchPreset {
                    model: Some(model.to_owned()),
                    ..Default::default()
                },
                &[],
                None,
                flags.tiers().models(),
            )
            .map_err(|err| error(err.to_string()))?;
        }
        // A replay that degraded to bare takes the flag as a bare launch of the session's kind,
        // as the resume without the flag runs.
        let degraded = replayed.is_some_and(|replayed| replayed.degraded.is_some());
        let effective_harness = if degraded {
            explicit_harness
        } else {
            explicit_harness.or_else(|| {
                request
                    .record
                    .and_then(|record| record.replay_harness(kind.as_str()).runtime)
            })
        };
        let selection = flags.harness(effective_harness).resume(
            kind.as_str(),
            request.record.map(|record| record.model.as_deref()),
            request.stamped_tier,
        );
        let tiered = crate::harness::spec::profile_cell_for_replay(
            profile.filter(|_| !degraded).unwrap_or(kind.as_str()),
            profiles,
            fallback,
            role,
            &selection,
            None,
        )
        .map_err(|err| error(err.to_string()))?;
        posture.model = tiered.launch.model;
        posture.effort = tiered.launch.effort;
        posture.tuning.model = tiered.tuning.model;
        posture.tuning.model_switched = tiered.tuning.model_switched;
        posture.tuning.effort = tiered.tuning.effort;
        posture.tier = tiered.launch.tier;
        if let Some(adapter) = find_definition(kind.as_str()) {
            crate::harness::plan::apply_preset_args(
                &mut posture.args,
                adapter,
                &crate::agents::LaunchPreset {
                    model: posture.model.clone(),
                    effort: posture.effort.clone(),
                    ..Default::default()
                },
                &[
                    crate::agents::PresetField::Model,
                    crate::agents::PresetField::Effort,
                ],
                None,
                selection.tiers().models(),
            )
            .map_err(|err| error(err.to_string()))?;
        }
    }
    let mode = overrides
        .permission_mode
        .or(if is_resume && request.record.is_some() {
            posture.mode
        } else {
            cell.launch.mode.or(posture.mode)
        });
    cell.kind = kind;
    cell.resume_model_override =
        preset.model.is_some() || overrides.selection.tier_flag().is_some();
    cell.args = posture.args;
    cell.notices = posture.notices;
    cell.auto_compact = posture.auto_compact;
    cell.tuning = posture.tuning;
    cell.system_prompt_file = posture.system_prompt_file;
    cell.append_system_prompt_files = posture.append_system_prompt_files;
    cell.skills = posture.skills;
    cell.seat_consensus_skill = posture.seat_consensus_skill;
    cell.mcps = posture.mcps;
    cell.no_skill_tool = posture.no_skill_tool;
    cell.rimz_capabilities = posture.rimz_capabilities;
    cell.allowed_tools = posture.allowed_tools;
    cell.tools = posture.tools;
    cell.isolation_default = posture.isolation_default;
    cell.discarded_legacy_agent = posture.discarded_legacy_agent;
    cell.degraded_to_bare = posture.degraded_to_bare;
    cell.machine_teams |= posture.machine_teams;
    cell.launch.model = posture.model;
    cell.launch.effort = posture.effort;
    cell.launch.fast = posture.fast;
    cell.launch.code_mode = posture.code_mode;
    cell.launch.mode = posture.mode;
    cell.launch.tier = posture.tier;
    cell.launch.middleware = posture.middleware;
    cell.launch.labels = posture.labels;
    cell.tier_passes.clear();
    cell.launch.record = posture.record;
    let mut warnings = Vec::new();
    let mut preset = preset.clone();
    if is_resume
        && !cell.resume_model_override
        && let Some(adapter) = find_definition(cell.kind.as_str())
        && adapter.spec().launch.model_session_step
        && let Some(effort) = preset.effort.take().filter(|effort| !effort.is_empty())
    {
        warnings.push(crate::harness::plan::LaunchFinalizeWarning::SkippedField {
            profile: profile
                .map(crate::config::public_profile_name)
                .unwrap_or(cell.kind.as_str())
                .to_owned(),
            agent: adapter.spec().kind,
            field: crate::agents::definition::SkippedPresetField::EffortNeedsModelSwitch(effort),
        });
    }
    crate::harness::plan::finalize_agent_cell(
        cell,
        crate::harness::plan::LaunchFinalizeOptions {
            smart_compact: None,
            harness: explicit_harness,
            permission_mode: mode.map(crate::harness::plan::PermissionModeChoice::Explicit),
            isolation: None,
            preset: &preset,
            passthrough: &[],
            budget: None,
            max_turns: None,
            models: selection.tiers().models(),
        },
        is_resume,
        &mut warnings,
    )
    .map_err(|error| match error {
        crate::harness::plan::LaunchFinalizeError::IncompatibleHarnessModel(refusal) => {
            PostureDegrade::IncompatibleHarness(refusal)
        }
        error => PostureDegrade::Unresolved {
            profile: profile
                .map(|value| crate::config::public_profile_name(value).to_owned())
                .unwrap_or_else(|| cell.kind.to_string()),
            reason: error.to_string(),
        },
    })?;
    Ok(warnings)
}

fn cohort_spec_label(cells: &[CohortCell], team: Option<&str>) -> String {
    if let Some(team) = team {
        return team.to_owned();
    }
    let specs = cells
        .iter()
        .map(|cell| {
            cell.profile
                .as_deref()
                .map(crate::config::public_profile_name)
                .unwrap_or(cell.kind.as_str())
        })
        .collect::<Vec<_>>()
        .join(",");
    if specs.is_empty() {
        "<empty>".to_owned()
    } else {
        specs
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowBlocking {
    None,
    Live,
    ForeignNamespace,
}

/// Whether a cohort or lane row blocks reopening: unended rows block on `Live` or
/// `ForeignNamespace`; ended unreplaced rows block only when the shared straggler
/// predicate reports `Live` or `ForeignNamespace`.
fn row_blocking_liveness(
    audit_rows: &[AgentState],
    holders: &crate::agents::state::LaunchHolders<'_>,
    agent: &AgentState,
    liveness: impl Fn(&AgentState) -> AgentLiveness,
) -> RowBlocking {
    if agent.ended_at.is_none() {
        return match liveness(agent) {
            AgentLiveness::Live { .. } => RowBlocking::Live,
            AgentLiveness::ForeignNamespace => RowBlocking::ForeignNamespace,
            AgentLiveness::Dead | AgentLiveness::Unknown => RowBlocking::None,
        };
    }
    match crate::store::runtime::straggler_liveness_with(audit_rows, holders, agent, liveness) {
        crate::store::runtime::StragglerLiveness::Live { .. } => RowBlocking::Live,
        crate::store::runtime::StragglerLiveness::ForeignNamespace => RowBlocking::ForeignNamespace,
        crate::store::runtime::StragglerLiveness::None => RowBlocking::None,
    }
}

fn cohort_candidates<'a>(
    agents: &'a [AgentState],
    holders: &crate::agents::state::LaunchHolders<'_>,
    liveness: &impl Fn(&AgentState) -> AgentLiveness,
    worktree_exists: impl Fn(&Path) -> bool,
) -> Vec<&'a AgentState> {
    // Holders are read over every row before narrowing: a failed bound
    // replacement that the liveness filter drops still replaces its session.
    agents
        .iter()
        .filter(|agent| !holders.replaced(agent) && cohort_admits(agents, holders, agent, liveness))
        .filter(|agent| {
            agent.checkout.is_some()
                || agent_worktree(agent).is_some_and(|path| worktree_exists(&path))
        })
        .collect()
}

// An unadopted placeholder has nothing to resume; only a live or straggler one needs protection.
fn cohort_admits(
    agents: &[AgentState],
    holders: &crate::agents::state::LaunchHolders<'_>,
    agent: &AgentState,
    liveness: impl Fn(&AgentState) -> AgentLiveness,
) -> bool {
    agent.parent_agent_id.is_none()
        && !agent.agent_id.is_empty()
        && (!agent.agent_id.is_provisional()
            || row_blocking_liveness(agents, holders, agent, liveness) != RowBlocking::None)
}

/// Match one launch layout to its newest prior cohort.
///
/// Named teams match by team and role, single-agent inline specs match by kind and by profile when
/// named, and multi-agent inline specs match by launch group and cell identity.
fn match_cohort<'a>(
    candidates: &[&'a AgentState],
    cells: &[CohortCell],
    team: Option<&str>,
) -> Vec<Option<&'a AgentState>> {
    let mut candidates = crate::address::launch_occupants(candidates.iter().copied());
    candidates.sort_by(|left, right| {
        newest_cmp(
            left.last_activity,
            left.agent_id.as_str(),
            right.last_activity,
            right.agent_id.as_str(),
        )
    });
    match (team, cells.len()) {
        (Some(team), _) => match_team_cohort(&candidates, cells, team),
        (None, 1) => match_single_cohort(&candidates, &cells[0]),
        (None, _) => match_inline_cohort(&candidates, cells),
    }
}

/// A holding member's cohort; a member without a lane name holds none.
fn held_instance(member: &AgentState) -> Option<TeamInstanceId> {
    TeamInstanceId::new(member.team.as_deref()?, Some(member.lane_name()?)).ok()
}

/// The team holding a checkout or channel before a fresh launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamHold {
    pub instance: TeamInstanceId,
    /// The holder's recorded checkout, where its board lives.
    pub checkout: PathBuf,
    pub reason: TeamHoldReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeamHoldReason {
    /// A member of the holding team is present.
    LiveMember,
    /// Nobody is present, but the checkout's board is not Done.
    BoardStage(String),
}

/// Inspect the team holding a checkout before a fresh launch.
pub fn inspect_team_hold(agents: &[AgentState], checkout: &Path) -> Option<TeamHold> {
    let target = crate::utils::path::normalize_path_lexical(checkout);
    inspect_hold(agents, Some(checkout), |agent| {
        agent.lane_path().is_some_and(|path| {
            crate::utils::path::normalize_path_lexical(Path::new(path)) == target
        })
    })
}

/// Inspect the team holding a channel before a fresh launch.
pub fn inspect_channel_hold(agents: &[AgentState], channel: &LaneName) -> Option<TeamHold> {
    lane_hold(agents, |agent| agent.lane_name().as_ref() == Some(channel))
}

/// Find the team holding a named lane, matched as the drive verbs match one
/// (lane, worktree name, or the root lane's `root`), by the channel hold rules.
pub fn inspect_cohort_hold(agents: &[AgentState], team: &str, lane: &str) -> Option<TeamHold> {
    let lane = crate::address::LaneSelector::parse(Some(lane));
    lane_hold(agents, |agent| crate::address::agent_in_lane(agent, &lane))
        .filter(|hold| hold.instance.team() == team)
}

fn lane_hold(agents: &[AgentState], in_lane: impl Fn(&AgentState) -> bool) -> Option<TeamHold> {
    let hold = inspect_hold(agents, None, in_lane)?;
    if hold.reason == TeamHoldReason::LiveMember {
        return Some(hold);
    }
    // A board names no team: it holds this channel only while the channel's
    // team is also the newest team at that checkout.
    inspect_team_hold(agents, &hold.checkout)
        .is_some_and(|checkout_hold| checkout_hold.instance.team() == hold.instance.team())
        .then_some(hold)
}

fn inspect_hold(
    agents: &[AgentState],
    board_checkout: Option<&Path>,
    matches: impl Fn(&AgentState) -> bool,
) -> Option<TeamHold> {
    let members = crate::address::launch_occupants(agents.iter().filter(|agent| {
        agent.parent_agent_id.is_none()
            && !agent.agent_id.is_empty()
            && agent.team.is_some()
            && agent.lane_path().is_some()
            && matches(agent)
    }));
    if let Some(member) = members
        .iter()
        .filter(|agent| cohort_member_is_present(agent, &crate::store::runtime::agent_liveness))
        .max_by_key(|agent| agent.last_activity)
    {
        return Some(TeamHold {
            instance: held_instance(member)?,
            checkout: member.lane_path()?.into(),
            reason: TeamHoldReason::LiveMember,
        });
    }
    let member = members.iter().max_by_key(|agent| agent.last_activity)?;
    let instance = held_instance(member)?;
    let checkout = PathBuf::from(member.lane_path()?);
    let stage = super::scratch::board_stage(board_checkout.unwrap_or(&checkout))?;
    super::fleet::team_stage_pending(Some(&stage.name)).then_some(TeamHold {
        instance,
        checkout,
        reason: TeamHoldReason::BoardStage(stage.name),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SeatHolder<'a> {
    Live(&'a AgentState),
    Starting(&'a AgentState),
    Missing,
}

impl SeatHolder<'_> {
    pub(crate) fn is_held(&self) -> bool {
        !matches!(self, Self::Missing)
    }

    pub(crate) fn is_starting(&self) -> bool {
        matches!(self, Self::Starting(_))
    }
}

fn is_active_starting<'a>(
    agents: impl IntoIterator<Item = &'a AgentState>,
    agent: &AgentState,
    now: Timestamp,
) -> bool {
    agent.parent_agent_id.is_none()
        && !agent.agent_id.is_empty()
        && agent.is_starting(now)
        && !agents.into_iter().any(|other| {
            other.launch_key() == agent.launch_key() && other.stands() && other.epoch >= agent.epoch
        })
}

fn cohort_member_is_present(
    agent: &AgentState,
    liveness: &impl Fn(&AgentState) -> AgentLiveness,
) -> bool {
    if agent.ended_at.is_some() {
        return false;
    }
    match liveness(agent) {
        AgentLiveness::Live { .. } | AgentLiveness::ForeignNamespace => true,
        AgentLiveness::Unknown => agent.pane.is_some(),
        AgentLiveness::Dead => false,
    }
}

fn is_live_seat_candidate(
    holders: &crate::agents::state::LaunchHolders<'_>,
    agent: &AgentState,
    liveness: &impl Fn(&AgentState) -> AgentLiveness,
) -> bool {
    agent.parent_agent_id.is_none()
        && !agent.agent_id.is_empty()
        && !agent.session_over()
        && !holders.replaced(agent)
        && cohort_member_is_present(agent, liveness)
        && (agent.stands()
            || matches!(
                liveness(agent),
                AgentLiveness::Live { .. } | AgentLiveness::ForeignNamespace
            ))
}

pub(crate) fn team_seat_holders<'a, 'k>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    worktree: &Path,
    team: &str,
    keys: impl IntoIterator<Item = (Option<&'k str>, Option<u32>)>,
    now: Timestamp,
    liveness: &impl Fn(&AgentState) -> AgentLiveness,
) -> Vec<SeatHolder<'a>> {
    let target = crate::utils::path::normalize_path_lexical(worktree);
    let holders = crate::agents::state::LaunchHolders::new(agents.clone());
    let in_team_lane = |agent: &AgentState| {
        agent.team.as_deref() == Some(team)
            && agent.lane_path().is_some_and(|path| {
                crate::utils::path::normalize_path_lexical(Path::new(path)) == target
            })
    };
    let live_candidates: Vec<&'a AgentState> = agents
        .clone()
        .into_iter()
        .filter(|agent| in_team_lane(agent) && is_live_seat_candidate(&holders, agent, liveness))
        .collect();
    let live: Vec<&'a AgentState> =
        crate::address::launch_occupants(live_candidates.iter().copied())
            .into_iter()
            .filter(|agent| cohort_member_is_present(agent, liveness))
            .collect();
    let live_ids: HashSet<&AgentSessionId> = live.iter().map(|agent| &agent.agent_id).collect();
    let mut starting: Vec<&'a AgentState> = agents
        .clone()
        .into_iter()
        .filter(|agent| {
            in_team_lane(agent)
                && !live_ids.contains(&agent.agent_id)
                && is_active_starting(agents.clone(), agent, now)
        })
        .collect();
    starting.sort_by(|left, right| {
        newest_cmp(
            left.last_activity,
            left.agent_id.as_str(),
            right.last_activity,
            right.agent_id.as_str(),
        )
    });
    fn newest_by_ordinal<'a>(
        pool: &[&'a AgentState],
        ordinal: Option<u32>,
    ) -> Option<&'a AgentState> {
        let ordinal = ordinal?;
        pool.iter()
            .copied()
            .filter(|agent| agent.role.is_none() && agent.launch_ordinal == Some(ordinal))
            .min_by(|left, right| {
                newest_cmp(
                    left.last_activity,
                    left.agent_id.as_str(),
                    right.last_activity,
                    right.agent_id.as_str(),
                )
            })
    }

    keys.into_iter()
        .map(|(role, ordinal)| match role {
            Some(role) => {
                if let Some(member) = crate::address::role_holders(live.iter().copied(), role)
                    .into_iter()
                    .next()
                {
                    SeatHolder::Live(member)
                } else if let Some(member) = starting
                    .iter()
                    .copied()
                    .find(|agent| agent.role.as_deref() == Some(role))
                {
                    SeatHolder::Starting(member)
                } else {
                    SeatHolder::Missing
                }
            }
            None => {
                if let Some(member) = newest_by_ordinal(&live, ordinal) {
                    SeatHolder::Live(member)
                } else if let Some(member) = newest_by_ordinal(&starting, ordinal) {
                    SeatHolder::Starting(member)
                } else {
                    SeatHolder::Missing
                }
            }
        })
        .collect()
}

pub(crate) fn inspect_cohort_relaunch_at(
    agents: &[AgentState],
    worktree: &Path,
    cells: &[CohortCell],
    team: Option<&str>,
    leader_index: Option<usize>,
    now: Timestamp,
) -> CohortRelaunchState {
    let target = crate::utils::path::normalize_path_lexical(worktree);
    let holders = crate::agents::state::LaunchHolders::new(agents);
    let liveness = &crate::store::runtime::agent_liveness;
    let in_lane = |agent: &AgentState| {
        agent.lane_path().is_some_and(|path| {
            crate::utils::path::normalize_path_lexical(Path::new(path)) == target
        })
    };
    let candidates = agents
        .iter()
        .filter(|agent| {
            in_lane(agent)
                && !holders.replaced(agent)
                && (cohort_admits(agents, &holders, agent, liveness)
                    || (team.is_some() && is_live_seat_candidate(&holders, agent, liveness)))
        })
        .collect::<Vec<_>>();
    let members = match team {
        Some(team) => crate::address::launch_occupants(candidates.iter().copied())
            .into_iter()
            .filter(|agent| agent.team.as_deref() == Some(team))
            .collect::<Vec<_>>(),
        None => match_cohort(&candidates, cells, None)
            .into_iter()
            .flatten()
            .collect(),
    };
    let mut present = members
        .iter()
        .copied()
        .filter(|agent| cohort_member_is_present(agent, liveness))
        .collect::<Vec<_>>();
    if let Some(team) = team {
        let live_ids: HashSet<&AgentSessionId> =
            present.iter().map(|agent| &agent.agent_id).collect();
        let mut starting_present = agents
            .iter()
            .filter(|agent| {
                in_lane(agent)
                    && agent.team.as_deref() == Some(team)
                    && !live_ids.contains(&agent.agent_id)
                    && is_active_starting(agents, agent, now)
            })
            .collect::<Vec<_>>();
        starting_present.sort_by(|left, right| {
            newest_cmp(
                left.last_activity,
                left.agent_id.as_str(),
                right.last_activity,
                right.agent_id.as_str(),
            )
        });
        present.extend(starting_present);
    }

    if present.is_empty() {
        if members.is_empty() {
            return CohortRelaunchState::Absent;
        }
        let channel = members
            .iter()
            .min_by(|left, right| {
                newest_cmp(
                    left.last_activity,
                    left.agent_id.as_str(),
                    right.last_activity,
                    right.agent_id.as_str(),
                )
            })
            .and_then(|agent| agent.lane_name());
        return CohortRelaunchState::Closed { channel };
    }
    let leader = leader_index.and_then(|index| {
        let member = match (team, cells.get(index).and_then(|cell| cell.role.as_deref())) {
            (Some(_), Some(role)) => crate::address::role_holders(
                present
                    .iter()
                    .copied()
                    .filter(|agent| cohort_member_is_present(agent, liveness)),
                role,
            )
            .into_iter()
            .next(),
            _ => match_cohort(&candidates, cells, team)
                .get(index)
                .copied()
                .flatten(),
        };
        member
            .filter(|agent| cohort_member_is_present(agent, liveness))
            .map(|agent| agent.agent_id.clone())
    });
    let focus = present
        .iter()
        .filter(|agent| cohort_member_is_present(agent, liveness) && agent.pane.is_some())
        .max_by(|left, right| left.last_activity.cmp(&right.last_activity))
        .map(|agent| (agent.kind.clone(), agent.launch_key().clone()));
    CohortRelaunchState::Present {
        focus,
        leader,
        members: present.iter().map(|agent| agent.agent_id.clone()).collect(),
    }
}

#[cfg(test)]
fn inspect_cohort_relaunch(
    agents: &[AgentState],
    worktree: &Path,
    cells: &[CohortCell],
    team: Option<&str>,
    leader_index: Option<usize>,
) -> CohortRelaunchState {
    inspect_cohort_relaunch_at(
        agents,
        worktree,
        cells,
        team,
        leader_index,
        Timestamp::now(),
    )
}

fn match_team_cohort<'a>(
    candidates: &[&'a AgentState],
    cells: &[CohortCell],
    team: &str,
) -> Vec<Option<&'a AgentState>> {
    let pool = candidates
        .iter()
        .copied()
        .filter(|agent| agent.team.as_deref() == Some(team))
        .collect::<Vec<_>>();
    let mut claimed = BTreeSet::new();
    let mut matches = Vec::with_capacity(cells.len());
    for cell in cells {
        let agent = if let Some(role) = cell.role.as_deref() {
            pool.iter().copied().find(|agent| {
                !claimed.contains(&agent.agent_id) && agent.role.as_deref() == Some(role)
            })
        } else {
            let mut available = pool
                .iter()
                .copied()
                .filter(|agent| !claimed.contains(&agent.agent_id));
            available
                .clone()
                .find(|agent| {
                    (agent.tier.is_some() || agent.record.is_some())
                        && cell
                            .profile
                            .as_deref()
                            .is_some_and(|profile| agent.profile.as_deref() == Some(profile))
                })
                .or_else(|| {
                    available.find(|agent| {
                        agent.kind == cell.kind
                            && (agent.tier.is_none()
                                || cell.profile.as_deref().is_none_or(|profile| {
                                    agent.profile.as_deref() == Some(profile)
                                }))
                    })
                })
        };
        if let Some(agent) = agent {
            claimed.insert(agent.agent_id.clone());
        }
        matches.push(agent);
    }
    matches
}

fn match_single_cohort<'a>(
    candidates: &[&'a AgentState],
    cell: &CohortCell,
) -> Vec<Option<&'a AgentState>> {
    vec![candidates.iter().copied().find(|agent| {
        cohort_kind_matches(agent, cell)
            && cell
                .profile
                .as_deref()
                .is_none_or(|profile| agent.profile.as_deref() == Some(profile))
    })]
}

fn match_inline_cohort<'a>(
    candidates: &[&'a AgentState],
    cells: &[CohortCell],
) -> Vec<Option<&'a AgentState>> {
    let mut groups: BTreeMap<&str, Vec<&'a AgentState>> = BTreeMap::new();
    for agent in candidates {
        if let Some(group) = agent
            .launch_group
            .as_deref()
            .filter(|group| !group.is_empty())
        {
            groups.entry(group).or_default().push(*agent);
        }
    }
    let mut groups = groups.into_values().collect::<Vec<_>>();
    groups.sort_by(|a, b| {
        let newest_a = a
            .iter()
            .copied()
            .min_by(|left, right| {
                newest_cmp(
                    left.last_activity,
                    left.agent_id.as_str(),
                    right.last_activity,
                    right.agent_id.as_str(),
                )
            })
            .expect("group is non-empty");
        let newest_b = b
            .iter()
            .copied()
            .min_by(|left, right| {
                newest_cmp(
                    left.last_activity,
                    left.agent_id.as_str(),
                    right.last_activity,
                    right.agent_id.as_str(),
                )
            })
            .expect("group is non-empty");
        newest_cmp(
            newest_a.last_activity,
            newest_a.agent_id.as_str(),
            newest_b.last_activity,
            newest_b.agent_id.as_str(),
        )
    });

    for group in groups {
        let matches = map_inline_group_to_cells(&group, cells);
        if matches.iter().any(Option::is_some) {
            return matches;
        }
    }
    vec![None; cells.len()]
}

fn map_inline_group_to_cells<'a>(
    group: &[&'a AgentState],
    cells: &[CohortCell],
) -> Vec<Option<&'a AgentState>> {
    let mut assignments = CohortAssignments::new(cells.len());

    for agent in group {
        let Some(ordinal) = agent
            .launch_ordinal
            .and_then(|ordinal| usize::try_from(ordinal).ok())
        else {
            continue;
        };
        if ordinal < cells.len() {
            assignments.claim(ordinal, agent);
        }
    }

    for agent in group {
        if assignments.is_claimed(agent) {
            continue;
        }
        let Some(role) = agent.role.as_deref() else {
            continue;
        };
        let Some(index) = cells
            .iter()
            .enumerate()
            .find(|(index, cell)| {
                assignments.is_open(*index)
                    && cohort_kind_matches(agent, cell)
                    && cell.role.as_deref() == Some(role)
            })
            .map(|(index, _)| index)
        else {
            continue;
        };
        assignments.claim(index, agent);
    }

    for agent in group {
        if assignments.is_claimed(agent) {
            continue;
        }
        let Some(index) = cells
            .iter()
            .enumerate()
            .find(|(index, cell)| assignments.is_open(*index) && cohort_kind_matches(agent, cell))
            .map(|(index, _)| index)
        else {
            continue;
        };
        assignments.claim(index, agent);
    }

    assignments.matches
}

fn cohort_kind_matches(agent: &AgentState, cell: &CohortCell) -> bool {
    agent.kind == cell.kind
        || ((agent.tier.is_some() || agent.record.is_some())
            && cell
                .profile
                .as_deref()
                .is_some_and(|profile| agent.profile.as_deref() == Some(profile)))
}

struct CohortAssignments<'a> {
    matches: Vec<Option<&'a AgentState>>,
    claimed: BTreeSet<AgentSessionId>,
}

impl<'a> CohortAssignments<'a> {
    fn new(cell_count: usize) -> Self {
        Self {
            matches: vec![None; cell_count],
            claimed: BTreeSet::new(),
        }
    }

    fn is_open(&self, index: usize) -> bool {
        self.matches[index].is_none()
    }

    fn is_claimed(&self, agent: &AgentState) -> bool {
        self.claimed.contains(&agent.agent_id)
    }

    fn claim(&mut self, index: usize, agent: &'a AgentState) {
        if self.is_open(index) && !self.is_claimed(agent) {
            self.matches[index] = Some(agent);
            self.claimed.insert(agent.agent_id.clone());
        }
    }
}

use crate::harness::resume_preflight::agent_worktree;
pub use crate::harness::resume_preflight::{
    LoginMismatch, RelaunchLoginErr, relaunch_login, resume_session_present,
};

fn cohort_agent_label(agent: &AgentState) -> String {
    match agent.name.as_deref().filter(|name| !name.is_empty()) {
        Some(name) => format!("{}:{} ({})", agent.kind.as_str(), name, agent.agent_id),
        None => format!("{}:{}", agent.kind.as_str(), agent.agent_id),
    }
}

fn cohort_fresh_label_for_agent(agent: &AgentState) -> String {
    let cwd = agent_worktree(agent).unwrap_or_default();
    build_label(
        agent.kind.as_str(),
        crate::address::lane_label(agent).as_deref(),
        &cwd,
    )
}

/// The launch spec that re-addresses one durable agent identity: a named team
/// role (`team.role`), then its profile, then its bare kind. The exit hint and
/// the cohort-resume suggestions teach the same spec the `--continue` matcher
/// keys on, so the command a user retypes finds the stamps that produced it.
pub fn relaunch_spec(
    team: Option<&str>,
    role: Option<&str>,
    profile: Option<&str>,
    kind: &str,
) -> String {
    fn field(value: Option<&str>) -> Option<&str> {
        value.filter(|value| !value.is_empty())
    }
    match (field(team), field(role), field(profile)) {
        (Some(team), Some(role), _) => format!("{team}.{role}"),
        (_, _, Some(profile)) => crate::config::public_profile_name(profile).to_owned(),
        _ => kind.to_owned(),
    }
}

/// Whether `agent` runs a workflow-embedded profile, which no typed launch spec reaches: a
/// suggestion to relaunch it by hand would be refused.
fn launches_only_from_its_workflow(agent: &AgentState) -> bool {
    agent
        .profile
        .as_deref()
        .and_then(crate::config::split_embedded_profile)
        .is_some()
}

/// Distinct relaunch specs for the closed, resume-capable full members of a
/// scoped roster, newest first, leaving out members on a workflow-embedded
/// profile. When an explicit `--continue` spec matches nothing, these name
/// what the same scope can actually resume.
pub fn closed_cohort_specs(
    agents: &[AgentState],
    liveness: impl Fn(&AgentState) -> AgentLiveness,
) -> Vec<String> {
    let holders = crate::agents::state::LaunchHolders::new(agents);
    let mut members = agents
        .iter()
        .filter(|agent| agent.parent_agent_id.is_none())
        .filter(|agent| !agent.agent_id.is_empty())
        .filter(|agent| {
            row_blocking_liveness(agents, &holders, agent, &liveness) == RowBlocking::None
        })
        .filter(|agent| agent.resumable())
        .filter(|agent| !launches_only_from_its_workflow(agent))
        .collect::<Vec<_>>();
    members.sort_by(|left, right| {
        newest_cmp(
            left.last_activity,
            left.agent_id.as_str(),
            right.last_activity,
            right.agent_id.as_str(),
        )
    });
    let mut seen = HashSet::new();
    members
        .into_iter()
        .map(|agent| {
            relaunch_spec(
                agent.team.as_deref(),
                agent.role.as_deref(),
                agent.profile.as_deref(),
                agent.kind.as_str(),
            )
        })
        .filter(|spec| seen.insert(spec.clone()))
        .collect()
}

/// A short, view-safe label for a resumed agent: `kind:<channel>`, falling back
/// to the worktree directory name, then `kind:agent`. Used in skip reports.
fn build_label(kind: &str, channel: Option<&str>, worktree: &Path) -> String {
    format!("{kind}:{}", channel_short(channel, worktree))
}

/// A short, view-safe channel name: explicit channel, then worktree directory,
/// then `agent`.
fn channel_short(channel: Option<&str>, worktree: &Path) -> String {
    channel
        .filter(|channel| !channel.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            worktree
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "agent".to_owned())
}

/// A team restore tab's or lane warning's label: `#<lane>` from the row's lane
/// name, so a trunk team tab reads `#root`. Only a row with no lane, which no
/// lane address selects, falls back to its checkout directory's name.
fn channel_label(channel: Option<&str>, worktree: &Path) -> String {
    format!("#{}", channel_short(channel, worktree))
}

#[cfg(test)]
mod tests;
