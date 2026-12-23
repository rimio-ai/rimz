//! Shared launch preparation, admission, pane execution, and session swaps.

pub mod agent_join;
pub mod agent_pane;
pub mod answer;
pub mod answer_channel;
pub mod checkout;
pub mod child_resume;
pub mod context;
mod execute;
mod explain;
pub use explain::{ExplainLaunch, ExplainLaunchError, ExplainLaunchRequest, explain_layout_launch};
mod fill;
pub use fill::{FillPromptDispatch, FillRosterSlot, OpenedFill};
mod history;
mod layout_launch;
pub mod lsp_admission;
pub mod message_recovery;
mod middleware;
pub use middleware::{MiddlewareError, is_launch_refusal_error};
pub mod molt;
pub mod placement;
mod reconcile;
mod refill;
pub use refill::{
    ForkEvalOutput, ResolvedRefillSeat, evaluate_fork_seat, resolve_lane_fresh_seats,
};
pub mod relaunch;
pub mod restart;
mod seat_resolver;
mod start_gate;
pub mod stop;
mod supervised;
pub mod swap;
pub mod task_fire;
pub mod team_join;
pub mod workflow_host;
pub mod workflow_start;
pub mod workflow_wait;
use execute::{FreshLaunch, PreparedState, SettledLayout};
pub use execute::{
    LeaderRun, OpenedRun, PreparedLaunch, RunCompletion, SupervisedContext, execute,
};
pub use layout_launch::{LayoutEntry, LayoutRoom, launch_layout, require_named_worktree};
pub use supervised::{
    BackgroundLaunch, BackgroundLaunchOutcome, launch_background, prepare_supervised,
};
pub mod resolve;
pub mod trust;
pub mod worktree_entry;
pub use worktree_entry::EntryRefusal;

#[cfg(test)]
use crate as rimz_api;
#[cfg(test)]
#[path = "placement/test_backend.rs"]
mod test_backend;

use anyhow::{Context, Result, bail};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::agents::PermissionMode;
use crate::harness::budget::BudgetSpec;
use crate::harness::seat::{LaunchKnobs, LaunchOverrides};
use crate::store::run::ReportTo;
use crate::store::writer::AgentLaunchIdentity;

#[derive(Clone)]
pub struct LaunchContext {
    pub workspace: crate::ResolvedWorkspace,
    pub store: crate::Store,
    pub machine: Arc<crate::config::MachineConfig>,
    pub mux: Option<crate::ids::MuxName>,
    pub root: Option<PathBuf>,
    pub channel: Option<LaneName>,
}

pub struct LayoutRequest {
    pub context: LaunchContext,
    pub launch: LayoutLaunch,
    pub cwd: Option<PathBuf>,
    pub allow_in_place: bool,
    pub entry: RoomEntry,
    pub starter: Starter,
    pub automation: Option<crate::agents::Automation>,
    pub leader_run: Option<LeaderRun>,
    pub(crate) workflow_scope: crate::harness::workflow_run::StepScope,
    skip_capacity: bool,
    workflow_base: Option<PathBuf>,
    prior_middleware_hold: Option<middleware::MiddlewareHoldKey>,
}

#[derive(Clone, Debug)]
pub enum LayoutAsk {
    Fresh {
        seat: crate::harness::seat::SeatRequest,
        knobs: LaunchKnobs,
    },
    Picker {
        spec: Option<String>,
        overrides: LaunchOverrides,
        max_turns: Option<u32>,
    },
    Continue {
        spec: Option<String>,
        overrides: LaunchOverrides,
        max_turns: Option<u32>,
    },
}

impl Default for LayoutAsk {
    fn default() -> Self {
        Self::Fresh {
            seat: crate::harness::seat::SeatRequest::default(),
            knobs: LaunchKnobs::default(),
        }
    }
}

impl LayoutAsk {
    pub fn fresh(seat: crate::harness::seat::SeatRequest, knobs: LaunchKnobs) -> Self {
        Self::Fresh { seat, knobs }
    }

    pub fn spec(&self) -> Option<&str> {
        match self {
            Self::Fresh { seat, .. } => seat.profile.as_deref(),
            Self::Picker { spec, .. } | Self::Continue { spec, .. } => spec.as_deref(),
        }
    }

    pub(super) fn set_spec(&mut self, value: String) {
        match self {
            Self::Fresh { seat, .. } => seat.profile = Some(value),
            Self::Picker { spec, .. } | Self::Continue { spec, .. } => *spec = Some(value),
        }
    }

    pub(super) fn max_turns(&self) -> Option<u32> {
        match self {
            Self::Fresh { seat, .. } => seat.max_turns,
            Self::Picker { max_turns, .. } | Self::Continue { max_turns, .. } => *max_turns,
        }
    }

    pub(super) fn selection(&self) -> Selection {
        match self {
            Self::Fresh { .. } => Selection::Fresh,
            Self::Picker { .. } => Selection::Picker,
            Self::Continue { .. } => Selection::Cohort,
        }
    }

    pub(super) fn resolve_overrides(&self) -> Cow<'_, LaunchOverrides> {
        match self {
            Self::Fresh { seat, knobs } => {
                Cow::Owned(seat.to_seat_inputs_with_knobs(Some(knobs)).overrides)
            }
            Self::Picker { overrides, .. } | Self::Continue { overrides, .. } => {
                Cow::Borrowed(overrides)
            }
        }
    }
}

#[derive(Default)]
pub struct LayoutLaunch {
    pub ask: LayoutAsk,
    pub prompt: Option<String>,
    pub name: Option<String>,
    pub cwd: Option<PathBuf>,
    pub cohort: CohortRequest,
    pub new_pane: bool,
    pub teams_scene: bool,
    /// Explicit `--report` / `report` flag from the caller, kept separate from resolved
    /// `report_to` for relaunch suggestions and shell-launch notes.
    pub report: Option<bool>,
    pub report_to: ReportTo,
    /// The loop task whose fire made this launch, by its name at the fire: its prompt leader
    /// carries it for display, and every cell carries the fire's booking chain and fire id.
    pub loop_task: Option<String>,
    pub loop_booked_by: Vec<crate::agents::LaunchedBy>,
    pub loop_on: Option<crate::config::CheckOn>,
    pub loop_fire: Option<crate::ids::FireId>,
    pub loop_booked_tier: Option<crate::agents::WorkflowTier>,
    /// `--subagent-profile`: resolve the spec, one `subagents/` profile name, from that table
    /// and record the scope on the launched agent, which stays top-level.
    pub subagent_profile: bool,
    /// `agent`'s launch: refuse a spec whose resolved layout is other than one agent seat.
    pub one_seat: bool,
    /// What an `agent` or `team` call asks of the launch beyond opening it.
    pub call: Option<crate::harness::call::CallSpec>,
    /// Opt-in launch-history origin stamped only by `agents launch` / `agents <spec>`.
    pub history_origin: Option<crate::launch_history::LaunchOrigin>,
}

impl LayoutLaunch {
    fn profile_scope(&self) -> crate::config::effective::ProfileScope {
        if self.subagent_profile {
            crate::config::effective::ProfileScope::Subagents
        } else {
            crate::config::effective::ProfileScope::Agents
        }
    }

    /// The lane whose team qualifies a bare role in the spec: none under
    /// `--subagent-profile`, which already names one profile.
    fn qualifying_lane<'a>(&self, lane: Option<&'a LaneName>) -> Option<&'a LaneName> {
        lane.filter(|_| !self.subagent_profile)
    }
}

#[derive(Default)]
pub struct CohortRequest {
    pub worktree: Option<String>,
    /// Cut a created worktree with `LaunchBase::Team` even when no team is named.
    pub from_trunk: bool,
    pub channel: Option<String>,
    pub description: Option<String>,
    pub budget: Option<BudgetSpec>,
    pub existing: bool,
    pub bg: bool,
    pub new_tab: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Selection {
    #[default]
    Fresh,
    Picker,
    Cohort,
}

#[derive(Clone, Copy, Debug)]
pub enum RoomEntry {
    Live,
    Birth,
}

#[derive(Clone, Copy, Debug)]
pub enum Starter {
    Human,
    Agent,
    Workflow,
}

pub enum Preparation {
    Prepared(Box<PreparedLaunch>),
    Handled(LaunchOutcome),
}

pub enum LaunchOutcome {
    Declined,
    /// The launch landed on a cohort that already exists and opened nothing;
    /// `prompt_delivered` when its prompt went to that cohort.
    Existing {
        prompt_delivered: bool,
    },
    BudgetExceeded {
        reason: String,
    },
    Opened(Box<OpenedLayout>),
}

impl LaunchOutcome {
    pub const DECLINED_EXIT_CODE: u8 = 4;
}

pub struct OpenedLayout {
    pub identities: Vec<AgentLaunchIdentity>,
    pub leader_index: Option<usize>,
    pub team: Option<(String, crate::config::Team)>,
    pub lane: crate::ids::Lane,
    pub cwd: PathBuf,
    pub in_place: bool,
    pub pick_session: bool,
    pub peer: Option<crate::store::run::RunRecord>,
    pub run: Option<OpenedRun>,
    /// True when the caller explicitly requested `--report` (`true`) but no agent or booked fire
    /// exists to receive a report.
    pub report_without_recipient: bool,
    pub fill: Option<OpenedFill>,
}

#[derive(Clone, Copy)]
pub enum Notice<'a> {
    Config(&'a crate::config::MachineConfig),
    LaunchWarning(&'a crate::harness::plan::LaunchFinalizeWarning),
    Warning(&'a str),
    Trust(&'a trust::TrustNotice),
    LspIgnored(&'a str),
    LspRefused(&'a str),
    LspWait(&'a crate::lsp::admission::Wait),
    Reconcile(&'a str),
    FillReconcile(&'a str),
    /// A backend notice from reading the room's multiplexer.
    Room(&'a str),
    Dispatch {
        target: &'a str,
        result: &'a crate::message::dispatch::DispatchResult,
    },
    PickerReceipt {
        kind: &'a str,
        lane: &'a crate::ids::Lane,
    },
    IsolationClamp {
        profile: &'a str,
        source: &'a crate::harness::plan::ClampSource,
    },
    PermissionClamp {
        profile: &'a str,
        clamp: &'a crate::harness::plan::PermissionClamp,
    },
    YoloSandbox(&'a str),
    UntrustedCwdFallback {
        provider: &'a str,
        profile: &'a str,
        harness: Option<&'a str>,
        model: Option<&'a str>,
        tier: Option<crate::config::tiers::ModelTier>,
        target: &'a Path,
        cwd: &'a Path,
    },
    RoomReset {
        session: &'a str,
        report: &'a crate::room::RoomResetReport,
    },
    ResumeAnnouncement(&'a crate::harness::plan::CohortResumePlan),
    ResumeReceipt {
        plan: &'a crate::harness::plan::CohortResumePlan,
        team: Option<&'a str>,
        lane: &'a crate::ids::Lane,
        identities: &'a [AgentLaunchIdentity],
        /// The agent-cell index of the team's leader seat, whose handle the receipt's `Reach:`
        /// line names.
        leader_index: Option<usize>,
        /// Explicit `--account` passed on `--continue`, confirmed on each reopened or refilled
        /// seat's receipt line.
        account: Option<&'a crate::ids::LoginName>,
    },
}

impl Notice<'_> {
    /// The line a person reads for this notice: what the CLI prints to stderr, and a warning
    /// the MCP subagent tool answers. `None` for a notice the CLI renders as a receipt or a
    /// report of its own.
    pub fn line(&self) -> Option<String> {
        Some(match self {
            Self::LaunchWarning(warning) => warning.to_string(),
            Self::Warning(line) | Self::Reconcile(line) | Self::FillReconcile(line) => {
                (*line).to_owned()
            }
            Self::Room(notice) => format!("note: {notice}"),
            Self::Trust(notice) => notice.to_string(),
            Self::LspIgnored(message) => format!("rimz: {message}"),
            Self::LspRefused(message) => format!("rimz: {message}; agents use grep"),
            Self::LspWait(wait) => format!(
                "rimz: waiting to start language server {}: needs {}, {}; position {} in the queue; giving up in {}",
                wait.shortfall.server,
                crate::utils::size::decimal_bytes(wait.shortfall.estimate_bytes),
                wait.shortfall.headroom(),
                wait.position,
                crate::utils::time::format_duration_compact(wait.remaining)
            ),
            Self::IsolationClamp { profile, source } => format!(
                "rimz: {profile} {source}, and a subagent of a sandbox parent stays in sandbox"
            ),
            Self::PermissionClamp { profile, clamp } => format!(
                "rimz: {profile} runs in {} mode: {} asks for {}, and a subagent never runs looser than its parent",
                clamp.mode, clamp.source, clamp.requested
            ),
            Self::YoloSandbox(profile) => format!(
                "rimz: {profile} runs yolo under scoped isolation; sudo and setuid binaries do not work there; use --isolation host"
            ),
            Self::UntrustedCwdFallback {
                provider,
                profile,
                harness,
                model,
                tier,
                target,
                cwd,
            } => {
                let home = crate::utils::env::var_os("HOME").map(PathBuf::from);
                let target = fallback_shell_path(target, home.as_deref());
                let cwd = fallback_shell_path(cwd, home.as_deref());
                let tier_arg = tier.map(|tier| tier.to_string());
                let command = shell_command(
                    ["rimz", "subagents", profile]
                        .into_iter()
                        .chain(harness.iter().flat_map(|harness| ["--harness", *harness]))
                        .chain(model.iter().flat_map(|model| ["--model", *model]))
                        .chain(tier_arg.iter().flat_map(|tier| ["--tier", tier.as_str()])),
                );
                format!(
                    "warning: {target} has no {provider} folder-trust decision; started as\n  \
                     {command} --cwd {target} --empty-dir --add-dir {target} \"<brief>\"\n  \
                     (in an empty directory, {cwd}, so nothing from the repo loads; \
                     the child can read the repo)"
                )
            }
            Self::Config(_)
            | Self::RoomReset { .. }
            | Self::Dispatch { .. }
            | Self::PickerReceipt { .. }
            | Self::ResumeAnnouncement(_)
            | Self::ResumeReceipt { .. } => return None,
        })
    }
}

/// `path` as a shell word, under `~/` when it lies in `home` and needs no quoting there.
fn fallback_shell_path(path: &Path, home: Option<&Path>) -> String {
    if let Some(relative) = home.and_then(|home| path.strip_prefix(home).ok()) {
        let relative = relative.to_string_lossy();
        if shell_command([relative.as_ref()]) == relative {
            return format!("~/{relative}");
        }
    }
    shell_command([path.to_string_lossy().as_ref()])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitClearance {
    Unhosted,
    Cleared,
    Refused,
}

pub trait Interaction {
    fn cross_repo(&mut self, workspace: &crate::ResolvedWorkspace) -> anyhow::Result<bool>;
    fn unmanaged_checkout(&mut self, name: &str, cwd: &std::path::Path) -> anyhow::Result<bool>;
    fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()>;
    fn clear_split(&mut self, pane: &crate::ids::PaneId) -> SplitClearance {
        let _ = pane;
        SplitClearance::Unhosted
    }
}

/// Unattended launch refusal that needs a person to confirm in a terminal.
#[derive(Debug, thiserror::Error)]
pub enum UnattendedRefusal {
    #[error(
        "room root {} differs from current Git root {}; pass --root {} (or run from the room's checkout) for a non-interactive launch",
        crate::theme::fmt::home_relative_path(room_root),
        crate::theme::fmt::home_relative_path(git_root),
        crate::utils::path::normalize_path_lexical(git_root).display()
    )]
    CrossRepo {
        room_root: PathBuf,
        git_root: PathBuf,
    },
    #[error("worktree `{name}` is not RimZ-managed; rerun in a terminal to confirm entering it")]
    UnmanagedCheckout { name: String },
}

impl UnattendedRefusal {
    /// Process exit code when an unattended launch refuses because a person must confirm.
    pub const EXIT_CODE: u8 = 3;
}

/// Answers launch decisions with no terminal to ask: a cross-repo launch and an unmanaged
/// checkout refuse, and every notice is dropped. A caller whose notices must reach someone
/// passes its own `Interaction`.
pub struct Unattended;

impl Interaction for Unattended {
    fn cross_repo(&mut self, workspace: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
        let Some(root) = workspace
            .cwd_project_root
            .as_deref()
            .filter(|root| *root != workspace.project_root)
        else {
            return Ok(true);
        };
        Err(UnattendedRefusal::CrossRepo {
            room_root: workspace.project_root.clone(),
            git_root: root.to_path_buf(),
        }
        .into())
    }
    fn unmanaged_checkout(&mut self, name: &str, _cwd: &std::path::Path) -> anyhow::Result<bool> {
        Err(UnattendedRefusal::UnmanagedCheckout {
            name: name.to_owned(),
        }
        .into())
    }
    fn notice(&mut self, _notice: Notice<'_>) -> anyhow::Result<()> {
        Ok(())
    }
}

use crate::agents::AgentState;
use crate::harness::ancestry::{self, LaunchAncestry, LaunchFocus};
use crate::harness::call::CallSpec;
use crate::harness::plan::{
    LayoutPaneParams, ResolvedLaunch, cohort_cells, compile_layout_panes, launch_identity_requests,
};
use crate::harness::spec::{Cell, LayoutSpec};
use crate::ids::{LaneName, LoginKey, LoginName, TeamInstanceId};
use crate::room::RoomContext;
use crate::store::writer::AgentLaunchScope;
use placement::{
    Placement, PlacementErrors, PlacementRequest, apply_in_place_downgrade, resolve_placement,
    resume_outside_launch_dir,
};
use resolve::FinalizedLaunch;

const LAUNCH_PLACEMENT_ERRORS: PlacementErrors = PlacementErrors {
    new_tab: "opening agent tab",
    new_pane: "splitting the agent into a new pane",
    same_pane: "running the agent in the current pane",
};

struct PreparedLayout {
    request: LayoutRequest,
    effective: crate::config::effective::LaunchAgents,
    projection: crate::store::runtime::RuntimeProjection,
    layout: LayoutSpec,
    teams: crate::config::TeamsConfig,
    team_name: Option<String>,
    inferred_lane: Option<LaneName>,
    caller_lane: Option<crate::harness::lanes::CallerLane>,
    explicit_worktree_name: Option<String>,
    ancestry: Option<LaunchAncestry>,
    focus: LaunchFocus,
    receipt_leader_index: Option<usize>,
    prompt_agent_index: Option<usize>,
    checked_folder_trust: HashSet<(LoginKey, PathBuf)>,
    noticed_hook_trust: HashSet<LoginKey>,
    preflighted_logins: Vec<LoginName>,
    empty_dir: Option<crate::agents::empty_dir::Prepared>,
    placement: Placement,
    resume_scope: Option<ResumeScope>,
    cohort_machine_embedded: bool,
    launch_caller: Option<AgentState>,
    reported_warnings: Vec<crate::harness::plan::LaunchFinalizeWarning>,
    history: Option<history::HistoryCandidate>,
    throttle_turn: Option<crate::harness::throttle::Turn>,
    launch_reservations: Option<crate::harness::throttle::LaunchReservationGuard>,
    reconciled_only: bool,
    planned_fill: Option<fill::PlannedFill>,
}

/// A call that needs one agent seat launches what the command resolves to one, a `team.role` and a
/// bare role of the caller's lane included; a team, a layout of several cells, and a command cell
/// are refused.
fn require_one_seat(spec: &str, layout: &LayoutSpec, team: Option<&str>) -> Result<()> {
    use crate::harness::call::SeatRefusal;
    if crate::harness::plan::names_team(spec, team) {
        return Err(SeatRefusal::Team {
            spec: spec.to_owned(),
        }
        .into());
    }
    let spec = spec.to_owned();
    let cells: usize = layout.columns.iter().map(|column| column.rows.len()).sum();
    if cells > 1 {
        return Err(SeatRefusal::Layout { spec }.into());
    }
    if layout.agent_cells().count() != 1 {
        return Err(SeatRefusal::NotAgentProfile { spec }.into());
    }
    Ok(())
}

/// A call option takes effect on a fresh seat only, so a launch that opens none, as `resumes`
/// says, refuses it rather than drop it.
fn refuse_call_without_fresh_seat(launch: &LayoutLaunch, resumes: &str) -> Result<()> {
    if launch.call.as_ref().is_some_and(CallSpec::asks) {
        bail!("{resumes}; {NO_FRESH_SEAT}");
    }
    Ok(())
}

/// Why a call option is refused on a launch that opens no fresh seat.
const NO_FRESH_SEAT: &str =
    "a launch that opens no fresh seat cannot carry a stay, schema, or timeout";

pub fn prepare_layout(
    request: LayoutRequest,
    interaction: &mut dyn Interaction,
) -> Result<Preparation> {
    prepare_layout_with_clock(request, interaction, &start_gate::SystemClock)
}

pub(super) fn layout_embedded<'a>(
    args: &'a LayoutRequest,
    effective: &crate::config::effective::LaunchAgents,
) -> Result<crate::harness::plan::EmbeddedAdmission<'a>> {
    if args
        .launch
        .loop_booked_tier
        .is_some_and(|tier| !tier.allows_repo())
    {
        return Ok(crate::harness::plan::EmbeddedAdmission::Machine);
    }
    Ok(workflow_host::step_admission(
        &args.workflow_scope,
        effective,
    )?)
}

fn prepare_layout_with_clock(
    mut request: LayoutRequest,
    interaction: &mut dyn Interaction,
    clock: &dyn start_gate::GateClock,
) -> Result<Preparation> {
    request.context.machine.require_readable_core_for_launch()?;
    // A team keeps its leader's run but launches as a staying loop task's team does.
    if !request.launch.teams_scene
        && !request
            .leader_run
            .as_ref()
            .is_some_and(|leader| resident_leader(&request, leader))
        && let Some(leader) = request.leader_run.take()
    {
        return supervised::prepare_run_layout(request, leader, interaction, clock);
    }
    let mut args = request;
    let ctx = &args.context;
    let machine_config = ctx.machine.clone();
    let cwd = args.cwd.clone();
    let allow_in_place = args.allow_in_place;
    // A loop task's agent launches unattended: it never adopts a cohort it would have to ask about.
    let loop_task = args
        .leader_run
        .as_ref()
        .and_then(|run| run.loop_task.clone());
    let selection = args.launch.ask.selection();
    let explicit_worktree_name = if selection == Selection::Cohort {
        None
    } else {
        args.launch
            .cohort
            .worktree
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| crate::worktree::parse_requested_name(name).map(|requested| requested.name))
            .transpose()?
    };
    let worktree_launch = args.launch.cohort.worktree.is_some();
    let workspace = &ctx.workspace;
    let store = &ctx.store;
    interaction.notice(Notice::Config(&machine_config))?;
    let effective = crate::config::effective::load(&machine_config, &workspace.project_root)?;
    // A bare `--resume` opens the provider's picker on the freshly routed layout;
    // `--continue` and an exact id replay recorded posture instead.
    let fresh_launch = selection != Selection::Cohort;
    if fresh_launch {
        machine_config.agents.startup_relaunch_wait()?;
    }
    // A launch under a loop fire resolves no caller: no launcher, no parent, lane from the
    // directory, as a task's own agent launch.
    let fire_stamped = args.launch.loop_fire.is_some();
    let default_lane = if loop_task.is_some() || fire_stamped {
        context::directory_channel(
            workspace,
            cwd.as_deref().unwrap_or(&workspace.worktree_root),
        )
    } else {
        ctx.channel.clone()
    };
    let lane = args
        .launch
        .cohort
        .channel
        .as_deref()
        .map(LaneName::dashed)
        .or_else(|| default_lane.clone());
    let embedded = layout_embedded(&args, &effective)?;
    if args.launch.subagent_profile {
        crate::harness::plan::check_subagent_profile_spec(
            &effective,
            &machine_config.agents.commands,
            args.launch.ask.spec(),
            embedded,
        )?;
    }
    let fire_env = crate::harness::loop_task::read_fire_env();
    let has_loop_fire = fire_stamped
        || args
            .leader_run
            .as_ref()
            .is_some_and(|run| run.loop_fire.is_some())
        || fire_env.is_some();
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    let caller = if matches!(args.starter, Starter::Workflow) || fire_stamped {
        None
    } else {
        ancestry::resolve_caller(&projection.agents)
    };
    let focus = LaunchFocus::resolve(args.launch.cohort.bg, caller.as_ref());
    let launch_caller = caller
        .as_ref()
        .map(|caller| ancestry::resolve_launch_caller(&projection.agents, caller))
        .transpose()?;
    let caller_lane = context::caller_lane(
        &workspace.project_root,
        launch_caller,
        loop_task.is_some() || fire_stamped,
    );
    let ancestry = ancestry::resolve_launch_ancestry(
        launch_caller,
        false,
        machine_config.agents.max_chain_length,
    )?;
    let automation = context::launch_automation(
        store.paths(),
        args.automation.clone(),
        launch_caller,
        fire_stamped,
    )?;
    let gate_task = start_gate::gate_task(
        loop_task.as_deref().or(args.launch.loop_task.as_deref()),
        launch_caller,
        fire_env
            .as_ref()
            .filter(|_| !matches!(args.starter, Starter::Workflow)),
    );
    let prepared_caller = launch_caller.cloned();
    let mut reported_warnings = Vec::new();
    let resume_scope = if selection == Selection::Cohort {
        let scope = if args.launch.teams_scene
            && let Some(lane) = args
                .launch
                .cohort
                .worktree
                .as_deref()
                .filter(|lane| !lane.trim().is_empty())
        {
            ResumeScope::Lane(lane.to_owned())
        } else {
            resume_worktree_scope(
                args.launch.cohort.worktree.as_deref(),
                workspace,
                &machine_config,
            )?
            .map_or(ResumeScope::Room, ResumeScope::Worktree)
        };
        Some(scope)
    } else {
        None
    };
    let embedded = match &resume_scope {
        Some(scope) => resume_cohort_embedded(
            scope,
            args.launch.ask.spec(),
            &projection.agents,
            &effective,
            workspace,
            embedded,
        ),
        None => embedded,
    };
    let cohort_machine_embedded =
        matches!(embedded, crate::harness::plan::EmbeddedAdmission::Machine);
    enum ResolutionAsk<'a> {
        Fresh {
            seat: &'a crate::harness::seat::SeatRequest,
            knobs: &'a LaunchKnobs,
        },
        Replay(LaunchOverrides),
    }
    let resolution_ask = match &args.launch.ask {
        LayoutAsk::Fresh { seat, knobs } => ResolutionAsk::Fresh { seat, knobs },
        LayoutAsk::Continue { overrides, .. } => ResolutionAsk::Replay(LaunchOverrides {
            harness: None,
            tier: None,
            ..overrides.clone()
        }),
        LayoutAsk::Picker { overrides, .. } => ResolutionAsk::Replay(LaunchOverrides {
            harness: None,
            ..overrides.clone()
        }),
    };
    let (
        mut layout,
        teams,
        team_name,
        typed_team_name,
        inferred_lane,
        qualified_spec,
        change_notices,
        warnings,
        resolved_seats,
        projection,
        throttle_turn,
        launch_reservations,
        reconciled_only,
        planned_fill,
    ) = match resolution_ask {
        ResolutionAsk::Fresh { seat, knobs } => {
            let start_class = start_gate::classify_start(
                args.starter,
                caller.is_some(),
                has_loop_fire,
                ancestry::workflow_run_env().is_some(),
            );
            let gate_ctx = start_gate::GateContext {
                throttle: &machine_config.throttle,
                root: &workspace.project_root,
                task: &gate_task,
                automation_stamped: automation.is_some(),
                skip_capacity: args.skip_capacity,
            };
            let origin = middleware::LaunchOriginContext::resolve(
                args.starter,
                args.leader_run
                    .as_ref()
                    .and_then(|run| run.workflow_step.as_ref()),
                loop_task.as_deref().or(args.launch.loop_task.as_deref()),
                fire_env.as_ref(),
                has_loop_fire,
                prepared_caller.is_some(),
            );
            let mut mw_logger = middleware::AttemptMiddlewareLogger::new(
                store.paths().workspace_id.clone(),
                workspace.project_root.clone(),
                origin.as_str(),
                args.prior_middleware_hold.clone(),
            );
            let mut initial_projection = Some(projection);
            let mut fill_target: Option<(String, String)> = None;
            let ((pass, projection, reconciled_only), admitted) = start_gate::run_attempts(
                start_class,
                &gate_ctx,
                interaction,
                clock,
                &mut mw_logger,
                |attempt_now, interaction| {
                    fill_target = None;
                    let projection = match initial_projection.take() {
                        Some(projection) => projection,
                        None => store.runtime_projection(crate::RuntimeScope::Audit)?,
                    };
                    let snapshot = if args.launch.ask.spec().is_some() && lane.is_some() {
                        Some(ctx.store.snapshot_cached()?)
                    } else {
                        None
                    };
                    let chain = middleware::load_launch_chain(&machine_config.middleware)
                        .map_err(start_gate::AttemptError::load)?;
                    let facts = seat_resolver::ResolveFacts::read(
                        store.runtime_paths(),
                        store.paths(),
                        &workspace.project_root,
                        &machine_config,
                        attempt_now,
                    );
                    let cohort_probe = reconcile::CohortPresenceProbe {
                        workspace,
                        worktree_config: &machine_config.agents.worktree,
                        explicit_worktree_name: explicit_worktree_name.as_deref(),
                        agents: &projection.agents,
                        launch: &args.launch,
                        leader_run: args.leader_run.as_ref(),
                        now: attempt_now,
                    };
                    let pass_request = seat_resolver::LayoutPassRequest {
                        seat,
                        knobs,
                        scope: args.launch.profile_scope(),
                        prompt: args.launch.prompt.as_deref(),
                        budget: args.launch.cohort.budget,
                        lane: args.launch.qualifying_lane(lane.as_ref()),
                        enforce_name_cardinality: args.launch.name.is_some(),
                        embedded,
                        teams_scene: args.launch.teams_scene,
                        one_seat: args.launch.one_seat,
                        single_agent_only: false,
                        call: args.launch.call.as_ref(),
                        leader_default_mode: None,
                        disallow_team: false,
                        cohort_probe: Some(&cohort_probe),
                    };
                    let ctx_input = middleware::build_launch_ctx_input(
                        &chain,
                        middleware::LaunchCtxParams {
                            origin: &origin,
                            caller: prepared_caller.as_ref(),
                            paths: middleware::LaunchCtxPaths::Pending {
                                cwd: cwd.as_deref().or(args.workflow_base.as_deref()),
                                workspace,
                                worktree_config: &machine_config.agents.worktree,
                                worktree_name: explicit_worktree_name.as_deref(),
                            },
                            facts: middleware::LaunchFactScope {
                                runtime: store.runtime_paths(),
                                state: store.paths(),
                                workspace,
                                machine: &machine_config,
                                room_accounts: &facts.room_accounts,
                            },
                            fact_memo: None,
                            now: attempt_now,
                            context_override: None,
                            exclude_launch: None,
                        },
                    )?;
                    let pass_outcome = seat_resolver::resolve_layout_pass_with_chain(
                        &pass_request,
                        snapshot.as_ref(),
                        &machine_config,
                        &effective,
                        &facts,
                        &chain,
                        ctx_input.as_ref(),
                    );
                    let census = ctx_input
                        .as_ref()
                        .and_then(|input| input.take_label_census());
                    let starts = ctx_input
                        .as_ref()
                        .and_then(|input| input.take_launch_starts());
                    drop(ctx_input);
                    let mut pass = match pass_outcome.map_err(|err| {
                        fill_target = err.fill_target;
                        for warning in &err.error.warnings {
                            let _ = emit_launch_warning(
                                fresh_launch,
                                warning,
                                interaction,
                                &mut reported_warnings,
                            );
                        }
                        start_gate::AttemptError::with_traces(err.error.source, err.traces)
                    })? {
                        seat_resolver::LayoutPassOutcome::Ready(pass) => {
                            fill_target = pass
                                .planned_fill
                                .as_ref()
                                .map(|fill| (fill.team.clone(), fill.worktree_name.clone()));
                            *pass
                        }
                        seat_resolver::LayoutPassOutcome::Hold {
                            reason,
                            key,
                            traces,
                            fill_target: hold_fill_target,
                        } => {
                            fill_target = hold_fill_target;
                            return Ok(start_gate::AttemptStep::Hold {
                                reason,
                                key,
                                traces,
                            });
                        }
                    };
                    let traces = std::mem::take(&mut pass.traces);
                    let post_pass = (|| -> anyhow::Result<_> {
                        let headroom_hold =
                            if matches!(args.starter, Starter::Workflow) && !args.skip_capacity {
                                let headroom_checkout = args
                                    .workflow_base
                                    .as_deref()
                                    .or(cwd.as_deref())
                                    .unwrap_or(&workspace.project_root);
                                workflow_host::check_accepted_headroom(
                                    &pass.seats,
                                    &effective,
                                    args.launch.profile_scope(),
                                    headroom_checkout,
                                    store.runtime_paths(),
                                    attempt_now,
                                )?
                            } else {
                                None
                            };
                        let gated = start_gate::should_gate(start_class);
                        let has_labels = pass
                            .layout
                            .agent_cells()
                            .any(|cell| !cell.launch.labels.is_empty());
                        if !gated && !has_labels {
                            return Ok((
                                None,
                                Vec::new(),
                                Vec::new(),
                                pass.probed_present,
                                headroom_hold,
                            ));
                        }
                        let reconciles_only = pass.planned_fill.is_none()
                            && cohort_probe.is_present(
                                &pass.layout,
                                pass.team_name.as_deref(),
                                pass.qualified_spec.as_deref(),
                            )?;
                        if reconciles_only {
                            return Ok((None, Vec::new(), Vec::new(), true, headroom_hold));
                        }
                        let reservations = start_gate::prepare_cell_reservations(
                            &workspace.workspace_id,
                            pass.layout.agent_cells_mut(),
                        );
                        let limits = std::mem::take(&mut pass.limits);
                        if headroom_hold.is_some() {
                            return Ok((None, reservations, limits, false, headroom_hold));
                        }
                        crate::harness::lanes::admit_launch_worktree_name(
                            workspace,
                            &machine_config.agents.worktree,
                            &projection.agents,
                            explicit_worktree_name.as_deref(),
                        )?;
                        let admission = if gated {
                            let groups = start_gate::group_seat_kinds(
                                pass.seats.iter().map(|seat| &seat.cell.kind),
                            );
                            if groups.is_empty() {
                                None
                            } else {
                                let checkout = start_gate::existing_checkout(
                                    cwd.as_deref().or(args.workflow_base.as_deref()),
                                    workspace,
                                    &machine_config.agents.worktree,
                                    explicit_worktree_name.as_deref(),
                                )?;
                                Some(start_gate::MachineAdmission { checkout, groups })
                            }
                        } else {
                            None
                        };
                        Ok((admission, reservations, limits, false, None))
                    })();
                    match post_pass {
                        Ok((admission, reservations, limits, reconciled_only, headroom_hold)) => {
                            Ok(start_gate::AttemptStep::Ready {
                                value: (pass, projection, reconciled_only),
                                admission,
                                reservations,
                                limits,
                                exclude_launch: None,
                                census,
                                starts,
                                headroom_hold,
                                traces,
                            })
                        }
                        Err(err) => Err(start_gate::AttemptError::with_traces(err, traces)),
                    }
                },
            )
            .map_err(|err| match &fill_target {
                Some((team, worktree_name))
                    if err.chain().any(|cause| {
                        cause.downcast_ref::<MiddlewareError>().is_some()
                            || cause
                                .downcast_ref::<crate::harness::throttle::ThrottleError>()
                                .is_some()
                    }) =>
                {
                    fill::attach_kept_live(err, team, worktree_name, carries_prompt(&args.launch))
                }
                _ => err,
            })?;
            (
                pass.layout,
                pass.teams,
                pass.team_name,
                pass.typed_team_name,
                pass.inferred_lane,
                pass.qualified_spec,
                pass.change_notices,
                pass.warnings,
                Some(pass.seats),
                projection,
                admitted.turn,
                admitted.reservations,
                reconciled_only,
                pass.planned_fill,
            )
        }
        ResolutionAsk::Replay(resolve_overrides) => {
            let snapshot = if args.launch.ask.spec().is_some() && lane.is_some() {
                Some(ctx.store.snapshot_cached()?)
            } else {
                None
            };
            let FinalizedLaunch {
                resolved,
                preset: _preset,
                warnings,
                inferred_lane,
                qualified_spec,
            } = resolve::resolve_finalized_launch(
                snapshot.as_ref(),
                &machine_config,
                &effective,
                args.launch.profile_scope(),
                args.launch.ask.spec(),
                args.launch
                    .prompt
                    .as_deref()
                    .filter(|_| selection != Selection::Cohort),
                &resolve_overrides,
                args.launch.cohort.budget,
                args.launch.ask.max_turns(),
                args.launch.qualifying_lane(lane.as_ref()),
                args.launch.name.is_some(),
                Some((store.runtime_paths(), store.paths())),
                embedded,
                args.launch.teams_scene,
                jiff::Timestamp::now(),
            )
            .inspect_err(|err| {
                if let Some(err) = err.downcast_ref::<crate::harness::plan::LaunchFinalizeError>() {
                    for warning in err.warnings() {
                        let _ = emit_launch_warning(
                            fresh_launch,
                            warning,
                            interaction,
                            &mut reported_warnings,
                        );
                    }
                }
            })?;
            let spec = args.launch.ask.spec().unwrap_or_default();
            if args.launch.teams_scene && resolved.team_name.is_none() {
                bail!("unknown team `{spec}`");
            }
            if args.launch.one_seat {
                require_one_seat(spec, &resolved.layout, resolved.team_name.as_deref())?;
            }
            if args.launch.call.as_ref().is_some_and(CallSpec::asks)
                && resolved.layout.agent_cells().next().is_none()
            {
                return Err(crate::harness::call::SeatRefusal::NoAgent {
                    spec: spec.to_owned(),
                }
                .into());
            }
            let ResolvedLaunch {
                teams,
                layout,
                team_name,
            } = resolved;
            let typed_team_name = team_name.clone();
            (
                layout,
                teams,
                team_name,
                typed_team_name,
                inferred_lane,
                qualified_spec,
                Vec::new(),
                warnings,
                None,
                projection,
                None,
                None,
                false,
                None,
            )
        }
    };
    let raw_spec = args.launch.ask.spec().map(str::to_owned);
    if let Some(spec) = qualified_spec {
        args.launch.ask.set_spec(spec);
    }
    for notice in &change_notices {
        interaction.notice(Notice::Warning(notice))?;
    }
    for warning in &warnings {
        emit_launch_warning(fresh_launch, warning, interaction, &mut reported_warnings)?;
    }
    let pick_session = selection == Selection::Picker;
    if let LayoutAsk::Picker { overrides, .. } = &args.launch.ask {
        validate_picker(&layout, team_name.as_deref())?;
        if let Some(harness) = overrides.harness {
            apply_picker_harness(&mut layout, harness)?;
        }
    }
    let team = team_name.as_deref().and_then(|name| teams.0.get(name));
    let mut preflight_workspace = match cwd.as_deref() {
        Some(cwd) => workspace.at_launch_dir(cwd)?,
        None => workspace.clone(),
    };
    if worktree_launch {
        preflight_workspace.cwd_project_root = Some(workspace.launch_repo_root().to_path_buf());
    }
    if selection != Selection::Cohort
        && let Some(name) = team_name.as_deref()
        && let Some(team) = team
    {
        crate::harness::schedule::team::validate_launch(
            name,
            team,
            if loop_task.is_some() {
                &preflight_workspace
            } else {
                workspace
            },
            explicit_worktree_name.as_deref(),
        )?;
    }
    let history_inputs = match &args.launch.ask {
        LayoutAsk::Fresh { seat, .. } => Some(seat.to_seat_inputs()),
        LayoutAsk::Picker { .. } | LayoutAsk::Continue { .. } => None,
    };
    let history_overrides = history_inputs.as_ref().map(|inputs| &inputs.overrides);
    let history = history::compute_candidate(history::CandidateInputs {
        origin: args.launch.history_origin,
        effective: &effective,
        machine_config: &machine_config,
        layout: &layout,
        raw_spec: raw_spec.as_deref(),
        team_name: typed_team_name.as_deref(),
        teams_scene: args.launch.teams_scene,
        subagent: false,
        subagent_profile: args.launch.subagent_profile,
        selection,
        starter: args.starter,
        ancestry: ancestry.as_ref(),
        automation: automation.as_ref(),
        loop_fire: args.launch.loop_fire.as_ref(),
        loop_task: loop_task.as_deref().or(args.launch.loop_task.as_deref()),
        typed_model: history_overrides.and_then(|ov| ov.preset.model.as_deref()),
        typed_tier: history_overrides.and_then(|ov| ov.tier),
        typed_harness: history_overrides.and_then(|ov| ov.harness),
        typed_effort: history_overrides.and_then(|ov| ov.preset.effort.as_deref()),
        typed_fast: history_overrides.and_then(|ov| ov.preset.fast),
        typed_mode: history_overrides.and_then(|ov| ov.mode),
    });
    for row in layout
        .columns
        .iter_mut()
        .flat_map(|column| &mut column.rows)
    {
        if let Cell::Agent(cell) = row {
            cell.launch.automation.clone_from(&automation);
        }
    }
    let prompt = args
        .launch
        .prompt
        .as_deref()
        .filter(|prompt| !prompt.trim().is_empty());
    let (prompt_agent_index, receipt_leader_index) = if let Some(fill) = planned_fill.as_ref() {
        let prompt_index = prompt.and_then(|_| {
            fill.full_prompt_seat_index
                .and_then(|index| fill.missing_indices.iter().position(|&seat| seat == index))
        });
        let leader_index = fill
            .full_leader_index
            .and_then(|index| fill.missing_indices.iter().position(|&seat| seat == index));
        (prompt_index, leader_index)
    } else {
        let prompt_seat_index =
            reconcile::reconcile_inputs(&args.launch, args.leader_run.as_ref(), &layout, None)?
                .prompt_seat_index;
        let receipt_leader_index = if team_name.is_some() {
            layout.agent_cells().position(|cell| cell.leads_team)
        } else {
            prompt_seat_index
        };
        (prompt.and(prompt_seat_index), receipt_leader_index)
    };
    let mut checked_folder_trust = HashSet::new();
    let mut noticed_hook_trust = HashSet::new();
    let mut preflighted_logins = Vec::new();
    let mut empty_dir = None;
    if selection != Selection::Cohort {
        crate::harness::lanes::admit_launch_worktree_name(
            workspace,
            &machine_config.agents.worktree,
            &projection.agents,
            explicit_worktree_name.as_deref(),
        )?;
    }
    // Resolve where the launch lands before any side effect — the live-session
    // probe, worktree creation, the store append, the sidebar build — so an
    // invalid `--new-pane` (a multi-cell layout, or run outside a room) refuses
    // cleanly and leaves no provisional rows or worktree behind. Feasibility
    // reads the ambient pane; the split target is re-derived for the resolved
    // backend below.
    let single_cell = planned_fill.is_none()
        && layout
            .columns
            .iter()
            .map(|column| column.rows.len())
            .sum::<usize>()
            == 1;
    let channel_launch = args.launch.cohort.channel.is_some();
    let placement = if resume_scope.is_some() {
        Placement::NewTab
    } else {
        apply_in_place_downgrade(
            resolve_placement(
                args.launch.cohort.new_tab,
                args.launch.new_pane,
                machine_config.agents.placement,
                worktree_launch || channel_launch,
                single_cell,
                crate::mux::ambient_pane_id().is_some(),
            )?,
            focus,
            allow_in_place,
        )
    };
    let unattended = match args.starter {
        Starter::Workflow => Some(trust::Unattended::Workflow),
        Starter::Agent => Some(trust::Unattended::Agent),
        Starter::Human => None,
    }
    .or_else(|| caller.as_ref().map(|_| trust::Unattended::Agent))
    .or_else(|| team_name.as_ref().map(|_| trust::Unattended::Team));
    let empty_dir_eligible = single_cell && !worktree_launch && args.launch.cwd.is_none();
    if resume_scope.is_none() {
        if !single_cell
            && !worktree_launch
            && args.launch.cwd.is_none()
            && layout
                .agent_cells()
                .any(|cell| cell.empty_dir == Some(true))
        {
            interaction.notice(Notice::Warning(
                "empty-dir ignored: applies only to single-agent launches",
            ))?;
        }
        let launch_worktree = existing_launch_worktree(
            workspace,
            &machine_config.agents.worktree,
            explicit_worktree_name.as_deref(),
        )?;
        let checkout = if worktree_launch && launch_worktree.is_none() {
            crate::harness::launch::PreflightCheckout::Pending
        } else {
            crate::harness::launch::PreflightCheckout::Cwd
        };
        let cell_workspace = launch_worktree.as_ref().unwrap_or(&preflight_workspace);
        for (index, cell) in layout.agent_cells().enumerate() {
            let (login, isolation) = match &resolved_seats {
                Some(seats) => (Cow::Borrowed(&seats[index].login), seats[index].isolation),
                None => (
                    Cow::Owned(seat_resolver::replay_cell_login(
                        &cell.kind,
                        cell.launch.login.as_ref(),
                        store.paths(),
                        &workspace.project_root,
                        &machine_config,
                    )?),
                    crate::config::Isolation::resolve(
                        cell.launch.isolation,
                        cell.isolation_default,
                        machine_config.agents.isolation,
                    ),
                ),
            };
            let prepared = check_cell(
                cell_workspace,
                store.runtime_paths(),
                cell,
                login.as_ref(),
                &machine_config.accounts,
                isolation,
                if pick_session {
                    CellStart::Pick
                } else {
                    CellStart::Launch(prompt.filter(|_| Some(index) == prompt_agent_index))
                },
                &mut checked_folder_trust,
                &mut noticed_hook_trust,
                |_| {
                    crate::config::definitions::hook_trust_fix(
                        &cell.kind,
                        cell.launch.profile.as_deref(),
                        Some(&effective.profiles),
                        cell.launch.login.as_ref(),
                        team_name.is_some(),
                        None,
                    )
                },
                unattended,
                None,
                empty_dir_eligible.then_some((&projection.agents, args.launch.name.as_deref())),
                checkout,
                interaction,
            )?;
            preflighted_logins.push(login.name().clone());
            empty_dir = prepared;
        }
    }
    let leader_run = args.leader_run.clone();
    Ok(Preparation::Prepared(Box::new(PreparedLaunch {
        state: PreparedState::Layout(Box::new(PreparedLayout {
            request: args,
            effective,
            projection,
            layout,
            teams,
            team_name,
            inferred_lane,
            caller_lane,
            explicit_worktree_name,
            ancestry,
            focus,
            receipt_leader_index,
            prompt_agent_index,
            checked_folder_trust,
            noticed_hook_trust,
            preflighted_logins,
            empty_dir,
            placement,
            resume_scope,
            cohort_machine_embedded,
            launch_caller: prepared_caller,
            reported_warnings,
            history,
            throttle_turn,
            launch_reservations,
            reconciled_only,
            planned_fill,
        })),
        leader_run,
    })))
}

fn emit_launch_warning(
    fresh_launch: bool,
    warning: &crate::harness::plan::LaunchFinalizeWarning,
    interaction: &mut dyn Interaction,
    reported_warnings: &mut Vec<crate::harness::plan::LaunchFinalizeWarning>,
) -> Result<()> {
    if !fresh_launch
        && matches!(
            warning,
            crate::harness::plan::LaunchFinalizeWarning::TierMoved { .. }
        )
    {
        return Ok(());
    }
    interaction.notice(Notice::LaunchWarning(warning))?;
    reported_warnings.push(warning.clone());
    Ok(())
}

/// A workflow step whose leader's run lasts the session launches through the layout path,
/// keeping its leader's run, when it names a team.
fn resident_leader(request: &LayoutRequest, leader: &LeaderRun) -> bool {
    if leader.lifecycle != crate::store::run::RunLifecycle::Session
        || leader.workflow_step.is_none()
    {
        return false;
    }
    let root = request
        .cwd
        .as_deref()
        .unwrap_or(&request.context.workspace.project_root);
    let Ok(effective) = crate::config::effective::load(&request.context.machine, root) else {
        return false;
    };
    let Ok(embedded) = layout_embedded(request, &effective) else {
        return false;
    };
    crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &request.context.machine.agents.commands,
        request.launch.ask.spec(),
        &crate::config::Selection::new(&request.context.machine.tiers),
        embedded,
    )
    .is_ok_and(|resolved| resolved.team_name.is_some())
}

fn carries_prompt(launch: &LayoutLaunch) -> bool {
    launch
        .prompt
        .as_deref()
        .is_some_and(|prompt| !prompt.trim().is_empty())
}

fn settle_layout(
    prepared: PreparedLayout,
    interaction: &mut dyn Interaction,
) -> Result<SettledLayout> {
    let PreparedLayout {
        request: args,
        effective,
        projection,
        layout,
        teams,
        team_name,
        inferred_lane,
        caller_lane,
        explicit_worktree_name,
        ancestry,
        focus,
        receipt_leader_index,
        prompt_agent_index,
        checked_folder_trust,
        noticed_hook_trust,
        preflighted_logins,
        empty_dir,
        placement,
        resume_scope,
        cohort_machine_embedded,
        launch_caller,
        reported_warnings,
        history,
        throttle_turn,
        launch_reservations,
        reconciled_only,
        planned_fill,
    } = prepared;
    let ctx = &args.context;
    let workspace = &ctx.workspace;
    let store = &ctx.store;
    let machine_config = ctx.machine.clone();
    let cwd = args.cwd.clone();
    let loop_task = args
        .leader_run
        .as_ref()
        .and_then(|run| run.loop_task.clone());
    let worktree_launch = args.launch.cohort.worktree.is_some();
    let single_cell = layout
        .columns
        .iter()
        .map(|column| column.rows.len())
        .sum::<usize>()
        == 1;
    let pick_session = args.launch.ask.selection() == Selection::Picker;
    if let Some(scope) = resume_scope {
        refuse_call_without_fresh_seat(&args.launch, "the launch resumes its cohort")?;
        launch_resume_layout(
            &args,
            &machine_config,
            &teams,
            &effective,
            layout,
            team_name,
            single_cell,
            scope,
            cohort_machine_embedded,
            launch_caller.as_ref(),
            ancestry.as_ref(),
            focus,
            checked_folder_trust,
            noticed_hook_trust,
            reported_warnings,
            interaction,
        )?;
        return Ok(SettledLayout::Handled(LaunchOutcome::Existing {
            prompt_delivered: carries_prompt(&args.launch),
        }));
    }
    let team = team_name.as_deref().and_then(|name| teams.0.get(name));
    let prompt = args
        .launch
        .prompt
        .as_deref()
        .filter(|prompt| !prompt.trim().is_empty());
    let (room, entry) = match args.entry {
        RoomEntry::Live => (
            RoomContext::live_tab(workspace, machine_config.clone(), ctx.mux)?,
            RoomEntry::Live,
        ),
        // A team's leader run opens its tab in the live room, or births the room first as a
        // supervised launch does.
        RoomEntry::Birth if args.leader_run.is_some() => {
            match leader_entry(RoomContext::live_tab(
                workspace,
                machine_config.clone(),
                ctx.mux,
            ))? {
                Some(room) => (room, RoomEntry::Live),
                None => (
                    RoomContext::from_resolved(
                        workspace,
                        machine_config.clone(),
                        crate::mux::auto_detect_backend(ctx.mux)?,
                        crate::room::RoomSizing::Birth,
                    )?,
                    RoomEntry::Birth,
                ),
            }
        }
        RoomEntry::Birth => bail!("room birth requires a leader run"),
    };
    let backend = room.backend();
    if worktree_launch && !checkout::confirm_cross_repo_worktree(workspace, interaction)? {
        return Ok(SettledLayout::Handled(LaunchOutcome::Declined));
    }

    let cells = planned_fill
        .as_ref()
        .map_or_else(|| cohort_cells(&layout), |fill| fill.full_cells.clone());
    let base = if team_name.is_some() || args.launch.cohort.from_trunk {
        crate::worktree::LaunchBase::Team
    } else {
        crate::worktree::LaunchBase::Configured
    };
    let cohort_target = reconcile::cohort_target(
        workspace,
        &machine_config.agents.worktree,
        explicit_worktree_name.as_deref(),
        team_name.as_deref(),
        cells.len(),
    )?;
    let lane_request = |target: &'_ Path, agents: &'_ [crate::agents::AgentState]| {
        crate::harness::lanes::decide(&crate::harness::lanes::LaneRequest {
            project_root: &workspace.project_root,
            target,
            typed: args.launch.cohort.channel.as_deref(),
            team: team_name.as_deref(),
            joins_cohort: inferred_lane.is_some(),
            caller: caller_lane.clone(),
            agents,
        })
    };
    if let Some(team) = team_name.as_deref() {
        let target = if let Some(path) = cwd.as_deref() {
            Some((None, path))
        } else if let Some((name, path)) = cohort_target.as_ref() {
            Some((Some(name.as_str()), path.as_path()))
        } else if args.launch.cohort.worktree.is_some() {
            // A generated worktree has no prior occupants.
            None
        } else {
            Some((None, workspace.worktree_root.as_path()))
        };
        if let Some((name, path)) = target
            && let Some(hold) = crate::harness::resume::inspect_team_hold(&projection.agents, path)
            && hold.instance.team() != team
        {
            let (reason, release, resume) = team_hold_guidance(&hold);
            let place = match name {
                Some(name) => format!("worktree `{name}`"),
                None => format!("checkout `{}`", path.display()),
            };
            bail!(
                "{place} already holds team `{}` ({reason}); one team per checkout: resume it with {resume}, or launch into another worktree{release}",
                hold.instance.team()
            );
        }
        // The team-hold guidance outranks the lane's own refusals, which the
        // launch's lane decision below raises once the checkout is settled; a
        // typed name the lane rules refuse is still checked for a hold, and a
        // role joining a lane's cohort is checked against that lane.
        let channel = inferred_lane.clone().or_else(|| {
            target.and_then(|(_, path)| match lane_request(path, &[]) {
                Ok(lane) => Some(lane.routing_name()),
                Err(_) => args.launch.cohort.channel.as_deref().map(LaneName::dashed),
            })
        });
        if let Some((_, path)) = target
            && let Some(channel) = channel.as_ref()
            && let Some(hold) =
                crate::harness::resume::inspect_channel_hold(&projection.agents, channel)
        {
            let comparable_path = |path: &Path| {
                std::fs::canonicalize(path)
                    .unwrap_or_else(|_| crate::utils::path::normalize_path_lexical(path))
            };
            if comparable_path(&hold.checkout) != comparable_path(path) {
                let (reason, release, resume) = team_hold_guidance(&hold);
                bail!(
                    "channel `#{channel}` already carries team `{}` at checkout `{}` ({reason}); one team per channel: resume it with {resume}, or launch on another channel{release}",
                    hold.instance.team(),
                    hold.checkout.display()
                );
            }
        }
    }
    let mut check_entry = cohort_target.is_none();
    let mut joining_live_cohort = false;
    let mut readd_cohort_lane: Option<crate::ids::Lane> = None;
    let mut fill_execution: Option<fill::FillExecution> = None;
    let mut fresh_focus = focus;
    let mut fresh_prompt = prompt.map(str::to_owned);
    if let Some(planned) = planned_fill {
        let (lane, execution) = fill::settle(
            planned,
            cohort_target,
            store,
            backend,
            &args.launch,
            args.leader_run.as_ref(),
            prompt,
            focus,
            interaction,
        )?;
        joining_live_cohort = true;
        readd_cohort_lane = lane;
        if execution.live_leader_prompt.is_some() {
            fresh_focus = LaunchFocus::Keep;
            fresh_prompt = None;
        }
        fill_execution = Some(execution);
    } else if let Some((name, path)) = cohort_target {
        let missing_reconciled_reservation = reconciled_only
            && layout
                .agent_cells()
                .any(|cell| !cell.launch.labels.is_empty());
        let inputs =
            reconcile::reconcile_inputs(&args.launch, args.leader_run.as_ref(), &layout, None)?;
        match reconcile::reconcile_cohort_launch(
            workspace,
            backend,
            store,
            &name,
            &path,
            &inputs,
            team_name.as_deref(),
            &cells,
            receipt_leader_index,
            prompt,
            focus,
            loop_task.is_some(),
            args.launch.call.as_ref().is_some_and(CallSpec::asks),
            interaction,
        )? {
            reconcile::Reconciled::Done => {
                return Ok(SettledLayout::Handled(LaunchOutcome::Existing {
                    prompt_delivered: false,
                }));
            }
            reconcile::Reconciled::PromptDispatched => {
                return Ok(SettledLayout::Handled(LaunchOutcome::Existing {
                    prompt_delivered: true,
                }));
            }
            reconcile::Reconciled::Fill => {
                if reconciled_only {
                    bail!("{}", fill::MEMBER_ENDED_WHILE_STARTING);
                }
                bail!("{}", fill::SEATS_ALREADY_STARTED);
            }
            reconcile::Reconciled::Absent
            | reconcile::Reconciled::Closed { .. }
            | reconcile::Reconciled::ReaddSeat { .. }
                if missing_reconciled_reservation =>
            {
                bail!("{}", fill::MEMBER_ENDED_WHILE_STARTING);
            }
            reconcile::Reconciled::Absent => check_entry = true,
            reconcile::Reconciled::Closed { channel } => {
                if let Some(marker) = crate::worktree::read_marker_for_worktree(&path)? {
                    worktree_entry::enter_marked(
                        store,
                        &path,
                        &marker,
                        &name,
                        inputs.spec_display,
                        team_name.as_deref(),
                        prompt,
                        args.launch.cohort.existing,
                        args.launch.subagent_profile,
                        args.launch.report,
                        worktree_entry::RefusalCommands::Cohort {
                            channel: channel.as_ref().map(crate::ids::LaneName::as_str),
                        },
                        interaction,
                    )?;
                }
            }
            reconcile::Reconciled::ReaddSeat { lane, notice } => {
                interaction.notice(Notice::Reconcile(&notice))?;
                joining_live_cohort = true;
                readd_cohort_lane = lane;
            }
        }
    }

    if check_entry
        && loop_task.is_none()
        && args.launch.loop_fire.is_none()
        && args.launch.ask.selection() == Selection::Fresh
        && let Some(name) = explicit_worktree_name.as_deref()
    {
        worktree_entry::check(
            workspace,
            &machine_config,
            store,
            name,
            args.launch.ask.spec().unwrap_or("<spec>"),
            team_name.as_deref(),
            prompt,
            args.launch.cohort.existing,
            None,
            args.launch.subagent_profile,
            args.launch.report,
            interaction,
        )?;
    }

    let Some(mut launch) = checkout::resolve_launch_checkout(
        workspace,
        &machine_config,
        args.launch.cohort.worktree.as_deref(),
        cwd.as_deref(),
        base,
        interaction,
    )?
    else {
        return Ok(SettledLayout::Handled(LaunchOutcome::Declined));
    };
    checkout::stamp_created_tree(&launch, args.launch.loop_fire.as_ref());
    let checkout = empty_dir.as_ref().map(|_| launch.cwd.display().to_string());
    if let Some(prepared) = &empty_dir {
        launch.cwd.clone_from(&prepared.cwd);
        launch.repo_root = None;
    }
    // The lane refuses before the team's notes are written. A seat re-added to a
    // live cohort joins the present members' lane instead of the caller's.
    let target_checkout = checkout.as_deref().map(Path::new).unwrap_or(&launch.cwd);
    let room_lane = match readd_cohort_lane {
        Some(lane) => lane,
        None => lane_request(target_checkout, &projection.agents)?,
    };
    if let (Some(name), Some(team)) = (team_name.as_deref(), team) {
        let notes_launch = if joining_live_cohort {
            crate::harness::team_notes::Launch::Resume
        } else {
            crate::harness::team_notes::Launch::Fresh
        };
        crate::harness::team_notes::register(store, &launch.cwd, name, team, notes_launch)?;
    }
    lsp_admission::admit(&launch.cwd, &machine_config, interaction)?;
    Ok(SettledLayout::Fresh(Box::new(FreshLaunch {
        context: ctx.clone(),
        layout,
        launch,
        checkout,
        name: args.launch.name.clone(),
        generated_name: empty_dir.map(|prepared| prepared.name),
        team: team_name
            .as_deref()
            .zip(team)
            .map(|(name, team)| (name.to_owned(), team.clone())),
        lane: room_lane,
        logins: preflighted_logins,
        ancestry,
        focus: fresh_focus,
        prompt: fresh_prompt,
        prompt_index: prompt_agent_index,
        leader_index: receipt_leader_index,
        placement,
        pick_session,
        reminder_section: args
            .leader_run
            .as_ref()
            .and_then(|leader| leader.reminder_section.clone()),
        description: args.launch.cohort.description.clone(),
        report: args.launch.report,
        report_to: args.launch.report_to,
        managed_launches: Vec::new(),
        loop_task: loop_task.clone().or_else(|| args.launch.loop_task.clone()),
        loop_booked_by: args.launch.loop_booked_by.clone(),
        loop_on: args.launch.loop_on,
        loop_fire: args.launch.loop_fire.clone(),
        cleanup_worktree: true,
        // A run-bearing leader opens its own tab, as a supervised launch does.
        force_new_tab: args.leader_run.is_some(),
        agent_shell_persistence: crate::harness::launch::AgentShellPersistence::Room,
        // A room still to be born is born by the launch, with the shell persistence it sets.
        room: matches!(entry, RoomEntry::Live).then(|| Arc::new(room)),
        recovery: crate::room::AttendedRecovery::RequireExplicitReset,
        entry,
        soft_name: false,
        throttle_turn,
        launch_reservations,
        fallback_assist: None,
        history: if joining_live_cohort && fill_execution.is_none() {
            None
        } else {
            history
        },
        call: args.launch.call.clone(),
        accepted_seat: None,
        named_worktree_lane: explicit_worktree_name.is_some(),
        fill: fill_execution,
    })))
}

enum ResumeScope {
    Room,
    Worktree(PathBuf),
    Lane(String),
}

pub fn validate_resume_inputs(overrides: &LaunchOverrides) -> Result<()> {
    if overrides.preset.system_prompt_file.is_some() {
        bail!(
            "resume takes system-prompt files from the current profile; update the profile or launch fresh instead of passing `--system-prompt-file`"
        );
    }
    if !overrides.preset.append_system_prompt_files.is_empty() {
        bail!(
            "resume takes system-prompt files from the current profile; update the profile or launch fresh instead of passing `--append-system-prompt-file`"
        );
    }
    if !overrides.passthrough.is_empty() {
        bail!(
            "resume does not accept passthrough arguments after `--`; put supported settings in the profile or launch fresh"
        );
    }
    Ok(())
}

fn team_hold_guidance(hold: &crate::harness::resume::TeamHold) -> (String, String, String) {
    let target = hold.instance.to_string();
    let (reason, release) = match &hold.reason {
        crate::harness::resume::TeamHoldReason::LiveMember => {
            ("a member is live".to_owned(), String::new())
        }
        crate::harness::resume::TeamHoldReason::BoardStage(stage) => (
            format!("its board is at `{stage}`"),
            format!(
                ", or release it with `{}`",
                shell_command(["rimz", "teams", "flip", &target, "Done", "<note>"])
            ),
        ),
    };
    let resume = format!("`{}`", shell_command(["rimz", "teams", "resume", &target]));
    (reason, release, resume)
}

/// Whether a launch stamped with `launch` has someone its settled work can report to: the agent
/// that launched it, or the booker of the fire it runs under. The row-side rule, once the
/// launch has a row, is [`crate::harness::fleet::report_recipient`].
fn has_report_recipient(launch: &crate::agents::LaunchParams) -> bool {
    launch.launched_by.is_some()
        || (launch.loop_fire.is_some() && !launch.loop_booked_by.is_empty())
}

fn prepare_peer_prompt(
    store: &crate::Store,
    identities: &[AgentLaunchIdentity],
    cwd: &Path,
    report_to: crate::store::run::ReportTo,
) -> Result<Option<(AgentState, crate::store::run::RunRecord)>> {
    let Some(identity) = identities.iter().find(|identity| {
        has_report_recipient(&identity.launch)
            && identity
                .prompt
                .as_deref()
                .is_some_and(|prompt| !prompt.trim().is_empty())
    }) else {
        return Ok(None);
    };
    let adapter = crate::agents::find_definition(identity.kind.as_str())
        .context("launched peer has no adapter")?;
    if !crate::harness::run::peer_can_report(adapter) {
        return Ok(None);
    }
    let agents = store.runtime_projection(crate::RuntimeScope::Audit)?.agents;
    let peer = agents
        .iter()
        .find(|peer| {
            peer.kind == identity.kind && peer.launch_id.as_ref() == Some(&identity.agent_id)
        })
        .context("launched peer has no provisional row")?;
    let launcher = crate::harness::fleet::report_recipient(peer)
        .and_then(|(kind, id)| crate::address::launch_row(&agents, kind, id));
    if launcher.is_none() {
        tracing::warn!(
            "agent launched, but its launcher could not be resolved; its response lands under its own name"
        );
    }
    let run = crate::harness::run::create_peer_prompt(
        store.paths(),
        peer,
        launcher.and_then(|launcher| launcher.name.as_deref()),
        adapter,
        identity.prompt.as_deref().unwrap_or_default(),
        cwd,
        report_to,
    )?;
    Ok(run.map(|run| (peer.clone(), run)))
}

/// Queue the resume's prompt to its leader. A team's prompt names every member the
/// return brings back, so that it stands in for their stage re-wake.
#[allow(clippy::too_many_arguments)]
fn queue_resume_prompt(
    store: &crate::Store,
    session_name: &str,
    seeds: &[crate::harness::plan::CohortSeed],
    identities: &[AgentLaunchIdentity],
    prompt: &str,
    leader: usize,
    sender: crate::store::message::MessageSender,
    team: bool,
) -> Result<()> {
    use crate::harness::plan::CohortSeed;
    use crate::store::message::{DeliveryGate, MessageRecord, ReturningMember};
    let (kind, agent_id, name, launch) = match &seeds[leader] {
        CohortSeed::Resume(agent) => (
            &agent.kind,
            &agent.agent_id,
            agent.name.clone(),
            agent.launch_id.clone(),
        ),
        CohortSeed::Fresh => {
            let index = seeds[..leader]
                .iter()
                .filter(|seed| matches!(seed, CohortSeed::Fresh))
                .count();
            let identity = &identities[index];
            (
                &identity.kind,
                &identity.agent_id,
                Some(identity.name.clone()),
                Some(identity.agent_id.clone()),
            )
        }
    };
    let mut message = MessageRecord::new_for_card(
        store.paths().workspace_id.clone(),
        kind.clone(),
        agent_id.clone(),
        name,
        prompt.to_owned(),
        DeliveryGate::Done,
    )
    .with_launch_id(launch)
    .with_sender(sender);
    let mut fresh = identities.iter();
    message.team_return = seeds
        .iter()
        .filter(|_| team)
        .filter_map(|seed| match seed {
            CohortSeed::Resume(agent) => Some(ReturningMember {
                launch_id: agent.launch_key().clone(),
                epoch: agent.epoch,
            }),
            CohortSeed::Fresh => fresh.next().map(|identity| ReturningMember {
                launch_id: identity.launch_id().clone(),
                epoch: identity.launch.epoch.unwrap_or(0),
            }),
        })
        .collect();
    store.queue_message(&message, session_name)?;
    Ok(())
}

/// What a preflighted cell starts: a launch with its optional prompt, or the
/// provider's session picker.
#[derive(Clone, Copy)]
enum CellStart<'a> {
    Launch(Option<&'a str>),
    Pick,
}

/// The workspace at the worktree a `-w` launch runs in when that tree exists already, so the
/// preflight reads folder trust and listed project skills where the agent runs;
/// `None` when the launch creates its worktree after the preflight, or when the directory at
/// that path is neither a RimZ tree nor a linked worktree, which the checkout then refuses.
fn existing_launch_worktree(
    workspace: &crate::ResolvedWorkspace,
    config: &crate::config::WorktreeConfig,
    name: Option<&str>,
) -> Result<Option<crate::ResolvedWorkspace>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let path = reconcile::cohort_worktree_path(workspace, config, name)?;
    if !path.is_dir() {
        return Ok(None);
    }
    let enterable = crate::worktree::read_marker_for_worktree(&path)?.is_some()
        || crate::worktree::resolve_unmanaged_launch_checkout(workspace, config, name).is_ok();
    if !enterable {
        return Ok(None);
    }
    Ok(Some(workspace.at_launch_dir(&path)?))
}

#[allow(clippy::too_many_arguments)]
fn check_cell(
    workspace: &crate::ResolvedWorkspace,
    runtime: &crate::RuntimePaths,
    cell: &crate::harness::spec::AgentCell,
    login: &crate::agents::ProviderLogin,
    accounts: &crate::config::AccountsConfig,
    isolation: crate::config::Isolation,
    start: CellStart<'_>,
    checked_folder_trust: &mut HashSet<(crate::ids::LoginKey, PathBuf)>,
    noticed_hook_trust: &mut HashSet<crate::ids::LoginKey>,
    hook_fix: impl FnOnce(&crate::agents::ProviderLogin) -> String,
    unattended: Option<trust::Unattended>,
    account_move_resumes: Option<bool>,
    empty_dir: Option<(&[AgentState], Option<&str>)>,
    checkout: crate::harness::launch::PreflightCheckout,
    interaction: &mut dyn Interaction,
) -> Result<Option<crate::agents::empty_dir::Prepared>> {
    let adapter = crate::agents::find_definition(cell.kind.as_str())
        .ok_or_else(|| anyhow::anyhow!("unknown agent kind `{}`", cell.kind))?;
    crate::sandbox::preflight_launch(
        isolation,
        &cell.kind,
        cell.skills.is_some(),
        adapter.manual_skill(),
    )?;
    let mut request =
        crate::harness::launch::ExecRequest::bare_launch(cell.kind.clone(), Vec::new());
    let prepared = match empty_dir {
        Some((agents, name)) => {
            let state = crate::StatePaths::for_workspace(runtime.workspace_id.clone())?;
            prepare_empty_dir(
                &state,
                agents,
                name,
                cell,
                login,
                EmptyDirRequest::Profile,
                interaction,
            )?
        }
        None => None,
    };
    let cwd = prepared
        .as_ref()
        .map_or(workspace.worktree_root.as_path(), |prepared| {
            prepared.cwd.as_path()
        });
    request.identity.params.login = login.stamp();
    // A refusal of a listed skill names the profile and role whose list holds it.
    request
        .identity
        .params
        .profile
        .clone_from(&cell.launch.profile);
    request.identity.params.profile_scope = cell.launch.profile_scope;
    request.identity.params.role.clone_from(&cell.launch.role);
    request.skills.clone_from(&cell.skills);
    request.seat_consensus_skill = cell.seat_consensus_skill;
    request.mcps.clone_from(&cell.mcps);
    request.no_skill_tool = cell.no_skill_tool;
    request
        .rimz_capabilities
        .clone_from(&cell.rimz_capabilities);
    request.isolation_default = cell.isolation_default;
    request.degraded_to_bare = cell.degraded_to_bare;
    request.machine_teams = cell.machine_teams;
    request.action = match start {
        CellStart::Pick => crate::harness::launch::ExecAction::Pick {
            extra_args: cell.args.clone(),
        },
        CellStart::Launch(prompt) => crate::harness::launch::ExecAction::Launch {
            prompt: prompt.map(str::to_owned),
            extra_args: cell.args.clone(),
        },
    };
    let process = crate::harness::launch::preflight_agent_process(
        &workspace.project_root,
        &request,
        cwd,
        (!isolation.is_scoped()).then_some(runtime),
        checkout,
    )?;
    let folder_hint = workspace
        .cwd_project_root
        .as_deref()
        .filter(|_| prepared.is_none() && cell.launch.checkout.is_none());
    if matches!(unattended, Some(trust::Unattended::Workflow)) {
        // A workflow judges hooks and a saved-untrusted folder by the read its start shares.
        let problems = trust::workflow_problems(
            trust::TrustRecipe::Layout,
            adapter,
            login,
            Some((cwd, folder_hint)),
            || hook_fix(login),
        );
        if !problems.is_empty() {
            return Err(trust::TrustRefusal(problems).into());
        }
    } else if let Some(notice) = trust::preflight_hooks(
        login.health(&crate::agents::ambient_env()),
        || unattended,
        || hook_fix(login),
        noticed_hook_trust,
    )
    .map_err(|err| {
        let hint = account_move_resumes.and_then(|resumes| {
            crate::harness::resume::account_move_hint(login, resumes, accounts)
        });
        crate::harness::resume::with_account_move_hint(err, hint)
    })? {
        interaction.notice(Notice::Trust(&notice))?;
    }
    if let Some(error) =
        adapter.launch_blocker(cwd, &process.effective_env(), &process.provider_argv)
    {
        return Err(error.into());
    }
    if checked_folder_trust.insert((login.key(), cwd.to_path_buf()))
        && let Some(notice) = trust::preflight(
            cell.kind.as_str(),
            cwd,
            adapter.folder_trust(cwd, folder_hint, &login.env(&crate::agents::ambient_env())),
            unattended,
        )?
    {
        interaction.notice(Notice::Trust(&notice))?;
    }
    Ok(prepared)
}

#[derive(Clone, Copy)]
enum EmptyDirRequest {
    Disabled,
    Profile,
    Required,
}

fn prepare_empty_dir(
    paths: &crate::StatePaths,
    agents: &[AgentState],
    requested: Option<&str>,
    cell: &crate::harness::spec::AgentCell,
    login: &crate::agents::ProviderLogin,
    request: EmptyDirRequest,
    interaction: &mut dyn Interaction,
) -> Result<Option<crate::agents::empty_dir::Prepared>> {
    if let Some(name) = requested {
        crate::harness::plan::validate_agent_name(name)?;
    }
    let decision = crate::agents::empty_dir::decide(
        paths,
        agents,
        requested,
        &cell.kind,
        login,
        match request {
            EmptyDirRequest::Disabled => false,
            EmptyDirRequest::Profile => cell.empty_dir == Some(true),
            EmptyDirRequest::Required => true,
        },
    );
    let decision = match request {
        EmptyDirRequest::Required => decision.context("empty-dir ignored")?,
        _ => decision?,
    };
    match decision {
        crate::agents::empty_dir::Decision::Applied(prepared) => Ok(Some(prepared)),
        crate::agents::empty_dir::Decision::Granted {
            key,
            path,
            prepared,
        } => {
            crate::harness::assist_log::append(&crate::harness::assist_log::AssistRecord {
                at: jiff::Timestamp::now(),
                assist: crate::harness::assist_log::Assist::EmptyDirGrant {
                    kind: cell.kind.clone(),
                    login: login.key(),
                    key: key.clone(),
                    path: path.clone(),
                    profile: cell.launch.profile.clone(),
                },
            });
            interaction.notice(Notice::Warning(&format!(
                "rimz: trusted the empty folder {} for {} ({}) in {}",
                key.display(),
                cell.kind,
                login.name(),
                path.display()
            )))?;
            Ok(Some(prepared?))
        }
        crate::agents::empty_dir::Decision::Fallback(notice) => {
            if matches!(request, EmptyDirRequest::Required) {
                bail!("{notice}");
            }
            interaction.notice(Notice::Warning(&notice))?;
            Ok(None)
        }
        crate::agents::empty_dir::Decision::Skip => Ok(None),
    }
}

fn resume_scope_agents<'a>(
    projection: &'a [AgentState],
    scope: &ResumeScope,
    workspace: &crate::ResolvedWorkspace,
) -> Vec<&'a AgentState> {
    match scope {
        ResumeScope::Worktree(target) => {
            let lane = crate::worktree::own_lane(&workspace.project_root, target);
            let target = PathBuf::from(lane.path());
            projection
                .iter()
                .filter(|agent| agent_matches_worktree_filter(agent, &target))
                .collect()
        }
        ResumeScope::Lane(lane) => {
            let lane = crate::address::LaneSelector::parse(Some(lane));
            projection
                .iter()
                .filter(|agent| crate::address::agent_in_lane(agent, &lane))
                .collect()
        }
        ResumeScope::Room => projection.iter().collect(),
    }
}

fn resume_cohort_embedded<'a>(
    scope: &ResumeScope,
    spec: Option<&str>,
    projection: &[AgentState],
    effective: &crate::config::effective::LaunchAgents,
    workspace: &crate::ResolvedWorkspace,
    embedded: crate::harness::plan::EmbeddedAdmission<'a>,
) -> crate::harness::plan::EmbeddedAdmission<'a> {
    if !matches!(embedded, crate::harness::plan::EmbeddedAdmission::None) {
        return embedded;
    }
    let Some(team_name) = spec.map(str::trim).filter(|spec| !spec.is_empty()) else {
        return embedded;
    };
    if !effective.machine_teams.0.contains_key(team_name) {
        return embedded;
    }
    let matching: Vec<&AgentState> = resume_scope_agents(projection, scope, workspace)
        .into_iter()
        .filter(|agent| {
            agent.parent_agent_id.is_none()
                && !agent.agent_id.is_empty()
                && agent.team.as_deref() == Some(team_name)
                && agent
                    .lane_path()
                    .is_some_and(|path| Path::new(path).is_dir())
        })
        .collect();
    let Some(newest) = matching.iter().copied().max_by(|left, right| {
        left.last_activity
            .cmp(&right.last_activity)
            .then_with(|| left.agent_id.cmp(&right.agent_id))
    }) else {
        return embedded;
    };
    let tier_teams = effective.teams_for_agent(newest, matching.iter().copied());
    if std::ptr::eq(tier_teams, &effective.machine_teams) {
        crate::harness::plan::EmbeddedAdmission::Machine
    } else {
        embedded
    }
}

#[allow(clippy::too_many_arguments)]
fn launch_resume_layout(
    args: &LayoutRequest,
    machine_config: &crate::config::MachineConfig,
    teams: &crate::config::TeamsConfig,
    effective: &crate::config::effective::LaunchAgents,
    mut layout: LayoutSpec,
    team_name: Option<String>,
    single_cell: bool,
    scope: ResumeScope,
    cohort_machine_embedded: bool,
    launch_caller: Option<&AgentState>,
    ancestry: Option<&crate::harness::ancestry::LaunchAncestry>,
    focus: LaunchFocus,
    mut checked_folder_trust: HashSet<(crate::ids::LoginKey, PathBuf)>,
    mut noticed_hook_trust: HashSet<crate::ids::LoginKey>,
    mut reported_warnings: Vec<crate::harness::plan::LaunchFinalizeWarning>,
    interaction: &mut dyn Interaction,
) -> Result<()> {
    let ctx = &args.context;
    let allow_in_place = args.allow_in_place;
    let workspace = &ctx.workspace;
    let store = &ctx.store;
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    let agents: Vec<AgentState> = resume_scope_agents(&projection.agents, &scope, workspace)
        .into_iter()
        .cloned()
        .collect();
    let LayoutAsk::Continue {
        overrides: launch_overrides,
        ..
    } = &args.launch.ask
    else {
        bail!("cohort resume requires a continue launch");
    };
    let cells = cohort_cells(&layout);
    let spec = args.launch.ask.spec().unwrap_or("<spec>");
    let scope_label = match &scope {
        ResumeScope::Worktree(path) => worktree_scope_label(path),
        _ => None,
    };
    let team = team_name.as_deref().and_then(|name| teams.0.get(name));
    let plan_cohort = |agents: &[AgentState], all_agents: &[AgentState]| {
        let mut plan = crate::harness::resume::plan_cohort_resume(
            agents,
            &machine_config.accounts,
            launch_overrides.login.as_ref(),
            crate::store::runtime::agent_liveness,
            &cells,
            team_name.as_deref(),
            |path| path.is_dir(),
            crate::harness::resume::resume_session_present,
        )
        .map_err(|err| {
            if args.launch.teams_scene {
                team_resume_error(
                    err,
                    spec,
                    args.launch
                        .cohort
                        .worktree
                        .as_deref()
                        .filter(|lane| !lane.trim().is_empty()),
                    &cells,
                    agents,
                    all_agents,
                    teams,
                    |path| path.is_dir(),
                    crate::store::runtime::agent_liveness,
                )
            } else {
                cohort_resume_error(err, spec, scope_label.as_deref(), agents, teams)
            }
        })?;
        if args.launch.loop_fire.is_some() {
            for seed in &mut plan.seeds {
                if let crate::harness::plan::CohortSeed::Resume(agent) = seed {
                    agent.loop_fire.clone_from(&args.launch.loop_fire);
                    agent.loop_booked_by.clone_from(&args.launch.loop_booked_by);
                    agent.loop_on = args.launch.loop_on;
                }
            }
        }
        Ok::<_, anyhow::Error>(plan)
    };
    let mut plan = plan_cohort(&agents, &projection.agents)?;
    let base_layout = layout.clone();
    let restore_cells = |layout: &mut LayoutSpec,
                         seeds: &[crate::harness::plan::CohortSeed]|
     -> Result<(
        crate::harness::resume::ResumeOverrides<'_>,
        Vec<crate::harness::plan::LaunchFinalizeWarning>,
    )> {
        let seat_logins: Vec<crate::ids::LoginKey> = layout
            .agent_cells()
            .zip(seeds)
            .filter_map(|(cell, seed)| {
                let kind = match seed {
                    crate::harness::plan::CohortSeed::Resume(agent) => &agent.kind,
                    crate::harness::plan::CohortSeed::Fresh => &cell.kind,
                };
                crate::harness::resume::cohort_seat_login(cell, seed)
                    .map(|name| crate::ids::LoginKey::new(kind.clone(), name))
            })
            .collect();
        let availability = crate::harness::plan::LaunchAvailability::read_for(
            store.runtime_paths(),
            store.paths(),
            machine_config,
            jiff::Timestamp::now(),
            seat_logins,
        );
        let selection = crate::config::Selection::new(&machine_config.tiers).availability_by_login(
            move |kind, login, model| availability.unavailable_for(kind, login, model),
        );
        let mut overrides = resume_overrides(launch_overrides, selection)?;
        overrides.team = team;
        let warnings = crate::harness::resume::restore_routed_cells(
            layout,
            seeds,
            &effective.profiles,
            Some(&effective.subagent_profiles),
            &overrides,
        )?;
        Ok((overrides, warnings))
    };
    let (mut overrides, mut restore_warnings) = restore_cells(&mut layout, &plan.seeds)?;
    let mut cwd = plan
        .cwd
        .clone()
        .context("cohort resume matched no working directory")?;
    let mut fresh_seats = Vec::new();
    let mut winning_pass = None;
    let mut launch_reservations = None;
    if plan
        .seeds
        .iter()
        .any(|seed| matches!(seed, crate::harness::plan::CohortSeed::Fresh))
    {
        let embedded = if cohort_machine_embedded {
            crate::harness::plan::EmbeddedAdmission::Machine
        } else {
            layout_embedded(args, effective)?
        };
        let has_loop_fire = args.launch.loop_fire.is_some()
            || args
                .leader_run
                .as_ref()
                .is_some_and(|run| run.loop_fire.is_some());
        let loop_task = args
            .leader_run
            .as_ref()
            .and_then(|run| run.loop_task.as_deref())
            .or(args.launch.loop_task.as_deref());
        let eval_refill = |layout: &LayoutSpec,
                           seeds: &[crate::harness::plan::CohortSeed],
                           resume_overrides: &crate::harness::resume::ResumeOverrides<'_>,
                           cwd: &Path,
                           interaction: &mut dyn Interaction| {
            let start = refill::OffKernelStart {
                workspace,
                store,
                machine: machine_config,
                starter: args.starter,
                workflow_pin: args
                    .leader_run
                    .as_ref()
                    .and_then(|run| run.workflow_step.as_ref()),
                loop_task,
                has_loop_fire,
                caller: launch_caller,
                automation_stamped: layout
                    .agent_cells()
                    .any(|cell| cell.launch.automation.is_some()),
                skip_capacity: args.skip_capacity,
                exclude_launch: None,
            };
            let tab = refill::RefillTab {
                source: seat_resolver::LayoutSlotSource {
                    layout,
                    teams,
                    team_name: team_name.as_deref(),
                    effective_spec: args.launch.ask.spec(),
                    scope: args.launch.profile_scope(),
                    teams_scene: args.launch.teams_scene,
                },
                seeds,
                embedded,
                launch_overrides,
                resume_overrides,
                budget: args.launch.cohort.budget,
                max_turns: args.launch.ask.max_turns(),
                prompt: args.launch.prompt.as_deref(),
            };
            refill::resolve_refill_layout(&start, effective, cwd, &tab, interaction)
        };
        loop {
            let (pass, reservations, waited) =
                eval_refill(&layout, &plan.seeds, &overrides, &cwd, interaction)?;
            if !waited {
                winning_pass = Some(pass);
                launch_reservations = reservations;
                break;
            }
            let refreshed_projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
            let refreshed_agents: Vec<AgentState> =
                resume_scope_agents(&refreshed_projection.agents, &scope, workspace)
                    .into_iter()
                    .cloned()
                    .collect();
            let refreshed_plan = plan_cohort(&refreshed_agents, &refreshed_projection.agents)?;
            let refreshed_cwd = refreshed_plan
                .cwd
                .clone()
                .context("cohort resume matched no working directory")?;
            let mut refreshed_layout = base_layout.clone();
            let (refreshed_overrides, refreshed_warnings) =
                restore_cells(&mut refreshed_layout, &refreshed_plan.seeds)?;
            if refreshed_plan == plan && refreshed_layout == layout {
                winning_pass = Some(pass);
                launch_reservations = reservations;
                break;
            }
            drop(reservations);
            plan = refreshed_plan;
            cwd = refreshed_cwd;
            layout = refreshed_layout;
            overrides = refreshed_overrides;
            restore_warnings = refreshed_warnings;
            if !plan
                .seeds
                .iter()
                .any(|seed| matches!(seed, crate::harness::plan::CohortSeed::Fresh))
            {
                break;
            }
        }
    }
    for warning in &restore_warnings {
        if let Some(index) = reported_warnings
            .iter()
            .position(|reported| reported == warning)
        {
            reported_warnings.swap_remove(index);
            continue;
        }
        interaction.notice(Notice::LaunchWarning(warning))?;
    }
    if let Some(pass) = winning_pass {
        for notice in &pass.change_notices {
            interaction.notice(Notice::Warning(notice))?;
        }
        for warning in &pass.warnings {
            if let Some(index) = reported_warnings
                .iter()
                .position(|reported| reported == warning)
            {
                reported_warnings.swap_remove(index);
                continue;
            }
            interaction.notice(Notice::LaunchWarning(warning))?;
        }
        let mut seat_iter = pass.seats.into_iter();
        for (cell, seed) in layout.agent_cells_mut().zip(&plan.seeds) {
            if !matches!(seed, crate::harness::plan::CohortSeed::Fresh) {
                continue;
            }
            let seat = seat_iter
                .next()
                .context("refill pass returned fewer seats than fresh cohort seeds")?;
            *cell = seat.cell.clone();
            fresh_seats.push(seat);
        }
    }
    let seat_kinds: std::collections::BTreeSet<&crate::ids::AgentKind> = layout
        .agent_cells()
        .zip(&plan.seeds)
        .map(|(cell, seed)| match seed {
            crate::harness::plan::CohortSeed::Resume(agent) => &agent.kind,
            crate::harness::plan::CohortSeed::Fresh => &cell.kind,
        })
        .collect();
    let resumed_pools: std::collections::BTreeSet<crate::ids::LoginKey> = plan
        .seeds
        .iter()
        .filter_map(|seed| match seed {
            crate::harness::plan::CohortSeed::Resume(agent) => crate::agents::session_login(
                &agent.kind,
                agent.login.as_ref(),
                &machine_config.accounts,
            )
            .ok()
            .map(|login| login.pool()),
            crate::harness::plan::CohortSeed::Fresh => None,
        })
        .collect();
    let accepts_account = !args.launch.teams_scene
        && !matches!(args.starter, Starter::Workflow)
        && seat_kinds.len() == 1
        && resumed_pools.len() <= 1;
    let preflight_workspace = workspace.at_launch_dir(&cwd)?;
    let mut preflighted_logins = Vec::new();
    let mut fresh_seats = fresh_seats.into_iter();
    for (cell, seed) in layout.agent_cells().zip(&plan.seeds) {
        let mut cell = cell.clone();
        let mut preflight_workspace = preflight_workspace.clone();
        let (login, isolation) = match seed {
            crate::harness::plan::CohortSeed::Resume(agent) => {
                cell.launch.checkout.clone_from(&agent.checkout);
                cell.launch.add_dirs.clone_from(&agent.add_dirs);
                cell.launch.untrusted_checkout = agent.untrusted_checkout;
                cell.launch.login.clone_from(&agent.login);
                if agent.checkout.is_some() {
                    let cwd = agent
                        .worktree_path
                        .as_deref()
                        .context("empty-dir agent has no recorded working directory")?;
                    crate::agents::empty_dir::prepare_reentry(store.paths(), Path::new(cwd))?;
                    preflight_workspace.worktree_root = cwd.into();
                    lsp_admission::admit(Path::new(cwd), machine_config, interaction)?;
                }
                let pinned_login = Some(agent.login.clone().unwrap_or_default());
                let login = seat_resolver::replay_cell_login(
                    &cell.kind,
                    pinned_login.as_ref(),
                    store.paths(),
                    &workspace.project_root,
                    machine_config,
                )?;
                let isolation = crate::config::Isolation::resolve(
                    crate::harness::plan::effective_resume_isolation(
                        cell.launch.isolation,
                        agent.isolation,
                    ),
                    cell.isolation_default,
                    machine_config.agents.isolation,
                );
                (login, isolation)
            }
            crate::harness::plan::CohortSeed::Fresh => {
                let seat = fresh_seats
                    .next()
                    .context("refill pass returned fewer seats than fresh cohort seeds")?;
                (seat.login, seat.isolation)
            }
        };
        check_cell(
            &preflight_workspace,
            store.runtime_paths(),
            &cell,
            &login,
            &machine_config.accounts,
            isolation,
            CellStart::Launch(None),
            &mut checked_folder_trust,
            &mut noticed_hook_trust,
            |login| {
                let account = trust::non_room_account(
                    &store.paths().workspace_record,
                    &workspace.project_root,
                    machine_config,
                    login,
                );
                match seed {
                    crate::harness::plan::CohortSeed::Resume(agent) => {
                        crate::config::definitions::hook_trust_fix(
                            &agent.kind,
                            agent.profile.as_deref(),
                            None,
                            account,
                            team_name.is_some(),
                            Some((agent, "resume", launch_overrides.login.as_ref())),
                        )
                    }
                    crate::harness::plan::CohortSeed::Fresh => {
                        crate::config::definitions::hook_trust_fix(
                            &cell.kind,
                            cell.launch.profile.as_deref(),
                            Some(&effective.profiles),
                            account,
                            team_name.is_some(),
                            None,
                        )
                    }
                }
            },
            ancestry
                .map(|_| trust::Unattended::Agent)
                .or_else(|| team_name.as_ref().map(|_| trust::Unattended::Team)),
            accepts_account.then_some(!resumed_pools.is_empty()),
            None,
            crate::harness::launch::PreflightCheckout::Cwd,
            interaction,
        )?;
        if matches!(seed, crate::harness::plan::CohortSeed::Fresh) {
            preflighted_logins.push(login.name().clone());
        }
    }
    lsp_admission::admit(&cwd, machine_config, interaction)?;
    if let (Some(name), Some(team)) = (team_name.as_deref(), team) {
        crate::harness::team_notes::register(
            store,
            &cwd,
            name,
            team,
            crate::harness::team_notes::Launch::Resume,
        )?;
    }
    let lane_path = plan
        .seeds
        .iter()
        .find_map(|seed| match seed {
            crate::harness::plan::CohortSeed::Resume(agent) => {
                agent.checkout.as_deref().map(Path::new)
            }
            crate::harness::plan::CohortSeed::Fresh => None,
        })
        .unwrap_or(&cwd);
    // A resumed cohort keeps its members' lane; one with no member row left
    // reads the plan's lane name back at its checkout.
    let lane = plan
        .seeds
        .iter()
        .find_map(|seed| match seed {
            crate::harness::plan::CohortSeed::Resume(agent) => agent.lane.clone(),
            crate::harness::plan::CohortSeed::Fresh => None,
        })
        .unwrap_or_else(|| {
            crate::worktree::own_lane(&workspace.project_root, lane_path)
                .adopt(plan.channel.as_deref())
        });
    let channel: Option<String> = lane.pin_name().map(Into::into);
    plan.channel = channel.clone();
    let scoped_resume = resume_outside_launch_dir(
        channel.as_deref(),
        &cwd,
        lane_path,
        &workspace.project_root,
        &workspace.worktree_root,
        crate::utils::env::current_dir().ok().as_deref(),
    );
    let placement = if single_cell {
        apply_in_place_downgrade(
            resolve_placement(
                args.launch.cohort.new_tab,
                args.launch.new_pane,
                machine_config.agents.placement,
                scoped_resume,
                single_cell,
                crate::mux::ambient_pane_id().is_some(),
            )?,
            focus,
            allow_in_place,
        )
    } else {
        Placement::NewTab
    };
    let in_place = placement == Placement::SamePane;
    let room = RoomContext::live_tab(
        workspace,
        std::sync::Arc::new(machine_config.clone()),
        ctx.mux,
    )?;
    let mux = room.mux_name();
    let backend = room.backend();
    let mut launch_requests = launch_identity_requests(
        &layout,
        None,
        None,
        team_name.as_deref(),
        Some(&lane),
        None,
        Some(&plan),
        ancestry,
    )?;
    for (request, login) in launch_requests.iter_mut().zip(preflighted_logins) {
        request.login = crate::store::writer::LaunchLogin::Pinned(login);
    }
    if args.launch.loop_fire.is_some() {
        for request in &mut launch_requests {
            request.launch.loop_fire.clone_from(&args.launch.loop_fire);
            request
                .launch
                .loop_booked_by
                .clone_from(&args.launch.loop_booked_by);
            request.launch.loop_on = args.launch.loop_on;
            request.launch.report_to = crate::agents::ReportTo::resolve(None, true, false);
        }
    }
    let launch_batch = store.begin_agent_launch_batch(
        &launch_requests,
        AgentLaunchScope {
            session_name: workspace.session_name.clone(),
            cwd: cwd.clone(),
            branch: None,
            description: None,
        },
    )?;
    if let Some(reservations) = launch_reservations.take()
        && let Err(error) = reservations.commit()
    {
        let _ = store.fail_agent_launch_batch(&launch_batch);
        return Err(anyhow::Error::from(error));
    }

    let title = channel.as_deref().map_or_else(
        || crate::harness::spec::default_tab_title(&layout, None, team_name.as_deref()),
        |channel| format!("#{channel}"),
    );
    let sidebar = room.sidebar_options(&cwd);
    let mut panes = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            runtime: store.runtime_paths(),
            cwd: &cwd,
            cleanup_worktree: false,
            in_place,
            resume_seeds: Some(&plan.seeds),
            pick_session: false,
            launch_identities: launch_batch.identities(),
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )?;
    panes.focused_pane = team_leader_pane(&layout);
    let receipt = Notice::ResumeReceipt {
        plan: &plan,
        team: team_name.as_deref(),
        lane: &lane,
        identities: launch_batch.identities(),
        leader_index: team.and(crate::harness::spec::prompt_leader(&layout).ok()),
        account: launch_overrides.login.as_ref(),
    };
    if let Some(prompt) = args
        .launch
        .prompt
        .as_deref()
        .filter(|prompt| !prompt.trim().is_empty())
    {
        let caller = context::resolve_caller(store)?;
        let channel = context::current_channel(workspace, Some(store));
        queue_resume_prompt(
            store,
            &workspace.session_name,
            &plan.seeds,
            launch_batch.identities(),
            prompt,
            crate::harness::spec::prompt_leader(&layout)?,
            context::sender_for(caller.as_ref(), channel.as_deref(), false),
            team.is_some(),
        )?;
    }
    interaction.notice(Notice::ResumeAnnouncement(&plan))?;
    if in_place {
        interaction.notice(receipt)?;
    }
    placement::execute(
        backend,
        store,
        &launch_batch,
        PlacementRequest {
            placement,
            mux,
            tab_anchor: None,
            cwd: cwd.clone(),
            title,
            panes,
            sidebar,
            identity_env: crate::room::pane_identity_env(workspace, lane_path, channel.as_deref()),
            focus,
            errors: LAUNCH_PLACEMENT_ERRORS,
        },
        interaction,
        |interaction| {
            if let Err(err) = crate::harness::rebirth::settle_refilled_seats(
                store,
                &workspace.session_name,
                &plan.refilled,
            ) {
                let _ = interaction.notice(Notice::Warning(&format!(
                    "rimz: replaced agents stay pending: {err}"
                )));
            }
            crate::harness::assist_log::record_tier_fallbacks(launch_batch.identities());
            crate::harness::assist_log::record_middleware_changes(launch_batch.identities());
            if launch_overrides.tier.is_some() {
                for (cell, seed) in layout.agent_cells().zip(&plan.seeds) {
                    let crate::harness::plan::CohortSeed::Resume(agent) = seed else {
                        continue;
                    };
                    crate::harness::assist_log::record_tier_fallback(
                        &agent.kind,
                        &agent.agent_id,
                        agent.name.as_deref(),
                        &cell.launch,
                    );
                }
            }
        },
    )?;
    if !in_place {
        interaction.notice(receipt)?;
    }
    Ok(())
}

/// A team tab opens focused on its leader's pane; any other layout keeps the
/// leading pane. Command cells before the leader still count toward its pane
/// position.
fn team_leader_pane(layout: &LayoutSpec) -> usize {
    layout
        .columns
        .iter()
        .flat_map(|column| column.rows.iter())
        .position(|cell| matches!(cell, Cell::Agent(cell) if cell.leads_team))
        .unwrap_or(0)
}

fn agent_matches_worktree_filter(agent: &AgentState, target: &Path) -> bool {
    agent.lane_path().is_some_and(|worktree| {
        crate::utils::path::normalize_path_lexical(Path::new(worktree)) == target
    })
}

fn resume_worktree_scope(
    worktree_arg: Option<&str>,
    workspace: &crate::ResolvedWorkspace,
    machine_config: &crate::config::MachineConfig,
) -> Result<Option<PathBuf>> {
    resume_worktree_scope_with(
        worktree_arg,
        &workspace.worktree_root,
        workspace.launch_repo_root(),
        |name| {
            if workspace.cwd_project_root.is_none()
                && workspace.root_class != crate::workspace::RootClass::Repo
            {
                bail!("--worktree requires a git repository-backed room");
            }
            crate::worktree::worktree_path(
                workspace.launch_repo_root(),
                &machine_config.agents.worktree,
                name,
            )
            .map_err(Into::into)
        },
    )
}

fn resume_worktree_scope_with(
    worktree_arg: Option<&str>,
    worktree_root: &Path,
    project_root: &Path,
    resolve_named: impl FnOnce(&str) -> Result<PathBuf>,
) -> Result<Option<PathBuf>> {
    match worktree_arg.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => resolve_named(name).map(Some),
        None if worktree_root != project_root => Ok(Some(worktree_root.to_owned())),
        None => Ok(None),
    }
}

fn worktree_scope_label(path: &Path) -> Option<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn cohort_resume_error(
    err: crate::harness::resume::CohortResumeErr,
    spec: &str,
    scope: Option<&str>,
    agents: &[AgentState],
    teams: &crate::config::TeamsConfig,
) -> anyhow::Error {
    let subject = cohort_resume_subject(spec, scope);
    match err {
        crate::harness::resume::CohortResumeErr::NothingToResume { .. } => {
            let resumable = crate::harness::resume::closed_cohort_specs(
                agents,
                crate::store::runtime::agent_liveness,
            );
            match resumable.first() {
                Some(first) => {
                    let retry = if teams.0.contains_key(first) {
                        format!("rimz teams resume {first}")
                    } else {
                        format!("rimz agents {first} --continue")
                    };
                    anyhow::anyhow!(
                        "nothing to resume for {subject}; resumable here: {} — retry with `{retry}`",
                        resumable.join(", ")
                    )
                }
                None => {
                    anyhow::anyhow!("nothing to resume for {subject}; launch without `--continue`")
                }
            }
        }
        crate::harness::resume::CohortResumeErr::MembersStillLive { labels, .. } => {
            anyhow::anyhow!(
                "cannot resume {subject}; still live: {}; close them first or drop `--continue`",
                labels.join(", ")
            )
        }
        crate::harness::resume::CohortResumeErr::MembersForeignNamespace { labels } => {
            anyhow::anyhow!(
                "cannot verify whether {subject} members are stopped from a private PID namespace: {}; run from the host room or drop `--continue`",
                labels.join(", ")
            )
        }
        crate::harness::resume::CohortResumeErr::SessionNotResumable { label } => {
            anyhow::anyhow!(
                "cannot continue {subject}; {label} has no resumable session; use `rimz agents {spec} --resume` to choose a provider session, or `rimz agents {spec}` to launch fresh"
            )
        }
        crate::harness::resume::CohortResumeErr::MultipleAccountKinds { kinds } => {
            resolve::multi_provider_account_error(kinds.iter().map(crate::ids::AgentKind::as_str))
        }
        crate::harness::resume::CohortResumeErr::Login(error) => error.into(),
    }
}

fn cohort_resume_subject(spec: &str, scope: Option<&str>) -> String {
    match scope {
        Some(scope) => format!("`{spec}` in worktree `{scope}`"),
        None => format!("`{spec}`"),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the hints need both rosters and injected checkout and liveness probes"
)]
fn team_resume_error(
    err: crate::harness::resume::CohortResumeErr,
    spec: &str,
    lane: Option<&str>,
    cells: &[crate::harness::plan::CohortCell],
    agents: &[AgentState],
    room_agents: &[AgentState],
    teams: &crate::config::TeamsConfig,
    checkout_exists: impl Fn(&Path) -> bool,
    liveness: impl Fn(&AgentState) -> crate::store::runtime::AgentLiveness,
) -> anyhow::Error {
    use crate::harness::resume::{CohortResumeErr, TeamHoldReason};
    use crate::store::runtime::AgentLiveness;

    let address = lane.map_or_else(|| spec.to_owned(), |lane| format!("{spec}#{lane}"));
    match err {
        CohortResumeErr::NothingToResume { .. } => {
            let mut seen = HashSet::new();
            let resumable = crate::harness::resume::closed_cohort_specs(agents, &liveness)
                .into_iter()
                .filter_map(|candidate| {
                    if teams.0.contains_key(&candidate) {
                        Some(candidate)
                    } else {
                        teams.role_spec(&candidate).map(|(team, _)| team.to_owned())
                    }
                })
                .filter(|team| team != spec && seen.insert(team.clone()))
                .collect::<Vec<_>>();
            if let Some(first) = resumable.first() {
                let target = lane.map_or_else(|| first.clone(), |lane| format!("{first}#{lane}"));
                let retry = shell_command(["rimz", "teams", "resume", &target]);
                return anyhow::anyhow!(
                    "nothing to resume for `{address}`; resumable here: {} — retry with `{retry}`",
                    resumable.join(", ")
                );
            }
            let room_holders = crate::agents::state::LaunchHolders::new(room_agents);
            let excluded_lanes = agents
                .iter()
                .filter_map(AgentState::lane_name)
                .chain(
                    room_agents
                        .iter()
                        .filter(|agent| {
                            agent.parent_agent_id.is_none() && agent.team.as_deref() == Some(spec)
                        })
                        .filter(|agent| {
                            if agent.ended_at.is_none() {
                                matches!(
                                    liveness(agent),
                                    AgentLiveness::Live { .. } | AgentLiveness::ForeignNamespace
                                )
                            } else {
                                crate::store::runtime::straggler_liveness_with(
                                    room_agents,
                                    &room_holders,
                                    agent,
                                    &liveness,
                                ) != crate::store::runtime::StragglerLiveness::None
                            }
                        })
                        .filter_map(AgentState::lane_name),
                )
                .collect::<HashSet<_>>();
            let board_held = |agent: &AgentState| {
                let (Some(lane), Some(checkout)) = (agent.lane_name(), agent.lane_path()) else {
                    return false;
                };
                let lane = crate::address::LaneSelector::parse(Some(lane.as_str()));
                let lane_rows = room_agents
                    .iter()
                    .filter(|row| crate::address::agent_in_lane(row, &lane))
                    .cloned()
                    .collect::<Vec<_>>();
                crate::harness::resume::inspect_team_hold(&lane_rows, Path::new(checkout))
                    .is_some_and(|hold| {
                        hold.instance.team() == spec
                            && matches!(hold.reason, TeamHoldReason::BoardStage(_))
                    })
            };
            let lanes = room_agents
                .iter()
                .filter(|agent| {
                    agent.parent_agent_id.is_none()
                        && agent.team.as_deref() == Some(spec)
                        && !agent.agent_id.is_empty()
                        && (!agent.agent_id.is_provisional() || board_held(agent))
                })
                .filter(|agent| {
                    agent
                        .lane_path()
                        .is_some_and(|path| checkout_exists(Path::new(path)))
                })
                .filter_map(AgentState::lane_name)
                .filter(|lane| !excluded_lanes.contains(lane))
                .collect::<BTreeSet<_>>();
            if let Some(first) = lanes.first() {
                let target = TeamInstanceId::new(spec, Some(first.clone()))
                    .map_or_else(|_| spec.to_owned(), |instance| instance.to_string());
                let retry = shell_command(["rimz", "teams", "resume", &target]);
                let lanes = lanes
                    .iter()
                    .map(|lane| format!("#{lane}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return anyhow::anyhow!(
                    "nothing to resume for `{address}`; cohorts are in {lanes} — retry with `{retry}`"
                );
            }
            let launch = shell_command(["rimz", "teams", spec]);
            anyhow::anyhow!("nothing to resume for `{address}`; launch with `{launch}`")
        }
        CohortResumeErr::MembersStillLive { labels, checkout } => {
            let focus = shell_command(["rimz", "teams", "focus", &address]);
            let stop = shell_command(["rimz", "teams", "stop", &address]);
            let fill_worktree = (!cells.is_empty())
                .then(|| {
                    let checkout = checkout.as_deref()?;
                    let holders = crate::harness::resume::team_seat_holders(
                        agents,
                        checkout,
                        spec,
                        cells
                            .iter()
                            .enumerate()
                            .map(|(index, cell)| (cell.role.as_deref(), u32::try_from(index).ok())),
                        jiff::Timestamp::now(),
                        &liveness,
                    );
                    if !holders
                        .iter()
                        .any(crate::harness::resume::SeatHolder::is_held)
                        || !holders.iter().any(|holder| !holder.is_held())
                    {
                        return None;
                    }
                    checkout
                        .file_name()
                        .and_then(std::ffi::OsStr::to_str)
                        .map(str::to_owned)
                        .or_else(|| lane.map(str::to_owned))
                })
                .flatten();
            match fill_worktree {
                Some(worktree) => {
                    let fill = shell_command(["rimz", "teams", "launch", spec, "-w", &worktree]);
                    anyhow::anyhow!(
                        "cannot resume `{address}`; still live: {}; reach them with `{focus}`, stop them with `{stop}` before resuming, or start the missing seats fresh with `{fill}`",
                        labels.join(", ")
                    )
                }
                None => anyhow::anyhow!(
                    "cannot resume `{address}`; still live: {}; reach them with `{focus}` or stop them with `{stop}` before resuming",
                    labels.join(", ")
                ),
            }
        }
        CohortResumeErr::MembersForeignNamespace { labels } => {
            let resume = shell_command(["rimz", "teams", "resume", &address]);
            anyhow::anyhow!(
                "cannot verify whether `{address}` members are stopped from a private PID namespace: {}; run `{resume}` from the host room",
                labels.join(", ")
            )
        }
        CohortResumeErr::SessionNotResumable { label } => {
            let launch = shell_command(["rimz", "teams", spec]);
            anyhow::anyhow!(
                "cannot resume `{address}`; {label} has no resumable session; launch with `{launch}`"
            )
        }
        CohortResumeErr::MultipleAccountKinds { kinds } => {
            resolve::multi_provider_account_error(kinds.iter().map(crate::ids::AgentKind::as_str))
        }
        CohortResumeErr::Login(error) => error.into(),
    }
}

fn resume_overrides<'a>(
    overrides: &'a LaunchOverrides,
    selection: crate::config::Selection,
) -> Result<crate::harness::resume::ResumeOverrides<'a>> {
    Ok(crate::harness::resume::ResumeOverrides {
        team: None,
        permission_mode: overrides.mode,
        preset: resolve::launch_override_preset(overrides)?,
        selection: selection.tier(overrides.tier).harness(overrides.harness),
    })
}

fn apply_picker_harness(layout: &mut LayoutSpec, harness: crate::agents::Runtime) -> Result<()> {
    let Some(cell) = layout.agent_cells_mut().next() else {
        return Ok(());
    };
    if harness.kind() != cell.kind.as_str() {
        bail!(
            "this picker is {}, but --harness {} is {}; resume with the same harness (or a launch \
             variant of it) or launch fresh",
            cell.kind,
            harness.name(),
            harness.kind()
        );
    }
    harness.apply_variant_args(&mut cell.args);
    cell.launch
        .record
        .get_or_insert_with(Default::default)
        .harness = Some(harness.name().to_owned());
    Ok(())
}

fn validate_picker(layout: &LayoutSpec, team: Option<&str>) -> Result<()> {
    let cell = layout.agent_cells().next().filter(|cell| {
        team.is_none() && cell.launch.team.is_none() && cell.launch.role.is_none()
            && layout.columns.iter().map(|column| column.rows.len()).sum::<usize>() == 1
    }).context("--resume takes a kind or solo profile, not a team, team role, or multi-cell spec; use --continue to reopen a cohort")?;
    let adapter = crate::agents::find_definition(&cell.kind)
        .with_context(|| format!("unknown provider {}", cell.kind))?;
    if adapter.spec().launch.picker.is_some() {
        return Ok(());
    }
    let alternative = if adapter.spec().launch.resume.is_some() {
        "use --resume=<id> for an exact session, or --continue for a cohort"
    } else {
        "use --continue for a cohort, or launch without --resume"
    };
    bail!("{} has no session picker; {alternative}", cell.kind)
}

fn shell_command<'a>(argv: impl IntoIterator<Item = &'a str>) -> String {
    // Process arguments cannot carry the NUL byte, the only input shlex refuses.
    shlex::try_join(argv).expect("argv words carry no NUL byte")
}

/// The live room a team leader's launch opens its tab in, or none when the room has no live
/// session and the launch births it; any other failure to reach the room fails the launch.
fn leader_entry<R>(live: Result<R>) -> Result<Option<R>> {
    match live {
        Ok(room) => Ok(Some(room)),
        Err(error)
            if matches!(
                error.downcast_ref(),
                Some(crate::room::LiveRoomErr::Unavailable { .. })
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
