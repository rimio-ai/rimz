//! Durable workspace diagnostic record schema.
//!
//! Diagnostics are evidence, not correctness input. Anomalies, bounded traces,
//! and fetch-window totals are JSONL entries under the workspace state directory.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::{
    AgentKind, AgentSessionId, EventId, LinkTier, LoginKey, MessageId, PaneId, RunId,
    SidebarInstanceId, ViewId, WorkspaceId,
};

const DIAG_SCHEMA_VERSION: &str = "rimz.diag.v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagEnvelope {
    pub v: String,
    /// Build id of the writing process ([`crate::build_id`]), so overlapping
    /// old/new builds are distinguishable in the evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    pub workspace_id: WorkspaceId,
    pub session_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<SidebarInstanceId>,
    pub at_ms: u64,
    pub severity: DiagSeverity,
    pub event: DiagEvent,
    /// Suppressed same-identity records since the previous emitted record, plus
    /// per-kind ceiling drops flushed onto this passing record.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub suppressed_since_last: u32,
}

impl DiagEnvelope {
    pub fn new(
        workspace_id: WorkspaceId,
        session_name: String,
        instance_id: Option<SidebarInstanceId>,
        at_ms: u64,
        event: DiagEvent,
    ) -> Self {
        Self {
            v: DIAG_SCHEMA_VERSION.to_owned(),
            build: crate::build_id::current().map(str::to_owned),
            workspace_id,
            session_name,
            instance_id,
            at_ms,
            severity: event.severity(),
            event,
            suppressed_since_last: 0,
        }
    }

    pub(super) fn is_current_version(&self) -> bool {
        self.v == DIAG_SCHEMA_VERSION
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagSeverity {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewFitTrigger {
    Sweep,
    Jump,
}

/// The native operation a failed sidebar repair attempted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarRepairStep {
    Add,
    CleanupKill,
    Close,
}

impl SidebarRepairStep {
    fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::CleanupKill => "cleanup_kill",
            Self::Close => "close",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarHostUnavailableCause {
    StartFailed,
    NoAnswer,
    Rejected,
    ReplyUnreadable,
    Lost,
    /// The supervisor's terminal stopped delivering input while attached.
    InputLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentZoneLookup {
    Projection,
    Caller,
    PaneListing,
    CompanionStack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentPaneBindCaller {
    Launch,
    Resume,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SubagentPaneBindRead {
    Failed { error: String },
    Rows(Vec<SubagentPaneBindRow>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentPaneBindRow {
    pub kind: AgentKind,
    pub pane: Option<PaneId>,
    pub ended_at: Option<jiff::Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TickLoop {
    Fetch,
    CacheRefresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RendererExitCause {
    SelfCloseEmptyTab,
    /// Retained for historical records; degraded attachments no longer emit this cause.
    DegradedGaveUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SidebarWidthIntentTrigger {
    Narrower,
    Wider,
    MouseAdopt,
}

impl SidebarWidthIntentTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Narrower => "narrower",
            Self::Wider => "wider",
            Self::MouseAdopt => "mouse-adopt",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SidebarWidthIntentVerdict {
    Accepted,
    RejectedFloor,
    RejectedCeiling,
    RejectedStructural,
    RejectedUnproven,
    RejectedFullscreen,
    RejectedNoStep,
}

impl SidebarWidthIntentVerdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::RejectedFloor => "rejected-floor",
            Self::RejectedCeiling => "rejected-ceiling",
            Self::RejectedStructural => "rejected-structural",
            Self::RejectedUnproven => "rejected-unproven",
            Self::RejectedFullscreen => "rejected-fullscreen",
            Self::RejectedNoStep => "rejected-no-step",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SidebarWidthControlTrigger {
    Retarget,
    ResizeFeedback,
    Structural,
    Backstop,
    IdleRetry,
    Classification,
}

impl SidebarWidthControlTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Retarget => "retarget",
            Self::ResizeFeedback => "resize-feedback",
            Self::Structural => "structural",
            Self::Backstop => "backstop",
            Self::IdleRetry => "idle-retry",
            Self::Classification => "classification",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SidebarWidthSettleOutcome {
    FeedbackLearned,
    ReachedTolerance,
    ReverseParked,
    NoProgress,
    Unacknowledged,
    LateFeedback,
    StepBudget,
}

impl SidebarWidthSettleOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::FeedbackLearned => "feedback-learned",
            Self::ReachedTolerance => "reached-tolerance",
            Self::ReverseParked => "reverse-parked",
            Self::NoProgress => "no-progress",
            Self::Unacknowledged => "unacknowledged",
            Self::LateFeedback => "late-feedback",
            Self::StepBudget => "step-budget",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPaneBoundaryMove {
    pub pane: PaneId,
    pub from_x: u64,
    pub from_cols: u64,
    pub to_x: u64,
    pub to_cols: u64,
}

impl RendererExitCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::SelfCloseEmptyTab => "self_close_empty_tab",
            Self::DegradedGaveUp => "degraded_gave_up",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCatalogFallback {
    CachedCatalog,
    Baked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedCarryDropReason {
    ProbeReportsAbsent,
    StartRegressed,
    ForegroundKindMismatch,
    CarryExpired,
}

impl HostedCarryDropReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::ProbeReportsAbsent => "probe_reports_absent",
            Self::StartRegressed => "start_regressed",
            Self::ForegroundKindMismatch => "foreground_kind_mismatch",
            Self::CarryExpired => "carry_expired",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrandVerdictOutcome {
    Failed,
    Completed,
}

impl StrandVerdictOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Completed => "completed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrandOwnerLiveness {
    Live,
    Dead,
    ForeignNamespace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrandDropReason {
    Replaced,
    Superseded,
    GhostTtl,
    DeadOwner,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalSessionBindRejectReason {
    StaleLaunchClock,
    PaneReserved,
    NoEvidence,
}

impl LocalSessionBindRejectReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::StaleLaunchClock => "stale_launch_clock",
            Self::PaneReserved => "pane_reserved",
            Self::NoEvidence => "no_evidence",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiagEvent {
    WorkflowRetry {
        run: crate::ids::WorkflowRunId,
        node: String,
        seq: u64,
        outcome: String,
        reason: String,
    },
    WorkflowRerun {
        run: crate::ids::WorkflowRunId,
        node: String,
        seq: u64,
    },
    /// One workflow pass ended runs this RimZ cannot continue, or set aside records holding no
    /// JSON object, releasing their agents as ordinary sessions.
    WorkflowRunsEnded {
        runs: Vec<crate::ids::WorkflowRunId>,
        causes: Vec<String>,
        released: Vec<String>,
    },
    HookDrainLag {
        ingress: EventId,
        hook_event: Option<String>,
        lag_ms: u64,
        pending_bytes: u64,
    },
    HookApplyFailed {
        ingress: EventId,
        error: String,
    },
    HookIngressSkipped {
        start: u64,
        end: u64,
        error: String,
    },
    HookIngressTruncated {
        start: u64,
        end: u64,
    },
    HookIngressDropped {
        dropped: u64,
        first_ingress: EventId,
        last_ingress: EventId,
    },
    FrameRejected {
        reason: FrameRejectReason,
        prior_pane_count: usize,
        fresh_pane_count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frames_ref: Option<String>,
    },
    ResolutionFallback {
        reason: String,
    },
    FrameShrinkVerified {
        prior: usize,
        fresh: usize,
    },
    PaneCountDrop {
        prior: usize,
        new: usize,
        removed: Vec<PaneId>,
        added: Vec<PaneId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<PaneDropEvidence>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frames_ref: Option<String>,
    },
    PaneCarryForward {
        carried: Vec<PaneId>,
        pids: Vec<u32>,
        prior: usize,
        fresh: usize,
        cli_confirmed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frames_ref: Option<String>,
    },
    PaneCarryRefuted {
        carried: Vec<PaneId>,
        pids: Vec<u32>,
        prior: usize,
        fresh: usize,
        verified: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frames_ref: Option<String>,
    },
    CarryForwardExpired {
        pane_id: PaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        carried_ms: u64,
    },
    HostedCarryDropped {
        pane_id: PaneId,
        agent_kind: AgentKind,
        reason: HostedCarryDropReason,
    },
    GateHold {
        rule: GateRule,
        prev_produced_at_ms: Option<u64>,
        incoming_produced_at_ms: Option<u64>,
        reject_streak: u32,
    },
    GateRelease {
        rule: GateRule,
        held_ms: u64,
        via_escape_hatch: bool,
    },
    FetchFailure {
        reason: String,
        failure_streak: u32,
    },
    HealthAlert {
        reason: String,
        since_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovered_after_ms: Option<u64>,
    },
    LinkAlert {
        tier: LinkTier,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rtt_ms: Option<u32>,
        miss_pct: u16,
        since_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovered_after_ms: Option<u64>,
    },
    ClientReaped {
        killed_pids: Vec<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pre_clients: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_clients: Option<usize>,
        settled: bool,
        timed_out: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        errors: Vec<String>,
    },
    ClientReattached {
        attempt: u8,
        exit_code: i32,
        elapsed_ms: u64,
        zellij_version: String,
    },
    SidebarWidthIntent {
        trigger: SidebarWidthIntentTrigger,
        own_cols: u16,
        base_cols: u16,
        #[serde(default)]
        view_cols: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_cols: Option<u16>,
        step_exact: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_cols: Option<u16>,
        verdict: SidebarWidthIntentVerdict,
    },
    SidebarWidthNudge {
        trigger: SidebarWidthControlTrigger,
        #[serde(default)]
        view_cols: u16,
        from_cols: u16,
        target_cols: u16,
    },
    SidebarWidthSettle {
        settled_cols: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        learned_step: Option<u16>,
        outcome: SidebarWidthSettleOutcome,
    },
    WorkPaneBoundaryMoved {
        view_id: ViewId,
        view_cols: u64,
        moves: Vec<WorkPaneBoundaryMove>,
    },
    TickBudgetBreach {
        tick_loop: TickLoop,
        /// Consecutive over-budget ticks at emit time.
        over_ticks: u32,
        /// Values from the tick that emitted this record.
        #[serde(default)]
        last_wall_ms: u64,
        #[serde(default)]
        last_mux_wait_ms: u64,
        #[serde(default)]
        last_fold_bytes: u64,
        #[serde(default)]
        last_spawns: u64,
        /// Worst values observed in the streak.
        wall_ms: u64,
        #[serde(default)]
        mux_wait_ms: u64,
        fold_bytes: u64,
        spawns: u64,
        /// The declared bounds the sample was judged against.
        budget_wall_ms: u64,
        #[serde(default)]
        budget_mux_wait_ms: u64,
        budget_fold_bytes: u64,
        budget_spawns: u64,
        /// Unix ms of the streak's first over-budget tick.
        since_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovered_after_ms: Option<u64>,
        /// Spawns per refresh step for the streak's worst-spawn pass; sums to
        /// `spawns`. Only the cache-refresh loop reports it.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        spawns_by_step: BTreeMap<String, u64>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        wall_ms_by_step: BTreeMap<String, u64>,
    },
    FetchCycleStats {
        interval_ms: u64,
        cycles: u64,
        content_reductions: u64,
        unchanged_reductions: u64,
        fold_ms: u64,
        backstop_cycles: u64,
        deadline_cycles: u64,
        normal_request_cycles: u64,
        fresh_panes_request_cycles: u64,
        hard_refresh_request_cycles: u64,
        unwatched_cycles: u64,
    },
    FetchReductionStats {
        interval_ms: u64,
        cycles: u64,
        content_reductions: u64,
        unchanged_reductions: u64,
        fold_ms: u64,
    },
    ToolLoopEscalated {
        agent_kind: AgentKind,
        agent_id: AgentSessionId,
        tool: String,
        count: u32,
    },
    /// A live-roster publication that would have dropped `dropped` was not
    /// written, because the mux did not list this renderer's session.
    LiveRosterHeld {
        dropped: Vec<(AgentKind, AgentSessionId)>,
    },
    RowConflict {
        agent_kind: AgentKind,
        agent_session_id: AgentSessionId,
        bound_pane: PaneId,
        conflicting_pane: PaneId,
    },
    DuplicatePaneId {
        pane_id: PaneId,
    },
    ForeignSessionPane {
        pane_id: PaneId,
        session: String,
    },
    LocalSessionBindRejected {
        agent_kind: AgentKind,
        agent_session_id: AgentSessionId,
        pane_id: PaneId,
        reason: LocalSessionBindRejectReason,
    },
    GhostSessionBind {
        agent_kind: AgentKind,
        agent_session_id: AgentSessionId,
        pane_id: PaneId,
    },
    GroupMigration {
        pane_id: PaneId,
        from: GroupIdentity,
        to: GroupIdentity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd_before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd_after: Option<String>,
    },
    NewbornQuarantined {
        pane_id: PaneId,
    },
    MixedBuildWriters {
        prior_build: String,
        own_build: String,
    },
    TopologyWriterChanged {
        prior_plugin_id: u32,
        prior_loaded_at_ms: u64,
        plugin_id: u32,
        loaded_at_ms: u64,
    },
    TopologyWriteRejected {
        plugin_id: u32,
        loaded_at_ms: u64,
        accepted_plugin_id: u32,
        accepted_loaded_at_ms: u64,
        rejected_count: u64,
    },
    RendererPanic {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backtrace: Option<String>,
    },
    SidebarHostUnavailable {
        cause: SidebarHostUnavailableCause,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attached_ms: Option<u64>,
        retry_ms: u64,
    },
    SupervisorPaneGone {
        pane_id: String,
    },
    SidebarOrphanReaped {
        pane_id: String,
        pid: i32,
        first_confirmed_at_ms: u64,
        second_confirmed_at_ms: u64,
        sigkilled: bool,
    },
    SubagentOrphanReaped {
        agent_kind: AgentKind,
        agent_id: AgentSessionId,
        parent_agent_id: AgentSessionId,
        orphaned_at_ms: u64,
    },
    SubagentDigestBackstopped {
        parent_agent_id: AgentSessionId,
        message_id: MessageId,
    },
    SoftCompactReminderWithheld {
        agent_kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        compaction_count: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        low_water_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        low_water_pct: Option<u8>,
        threshold: String,
    },
    SubagentOrphanRepairFailed {
        agent_kind: AgentKind,
        agent_id: AgentSessionId,
        parent_agent_id: AgentSessionId,
        orphaned_at_ms: u64,
        error: String,
    },
    SubagentZoneLookupFailed {
        run_id: RunId,
        lookup: SubagentZoneLookup,
        error: String,
    },
    SubagentPaneBindTimeout {
        run_id: RunId,
        launch_id: AgentSessionId,
        agent_kind: AgentKind,
        caller: SubagentPaneBindCaller,
        open_ms: u64,
        waited_ms: u64,
        polls: u64,
        last_read: SubagentPaneBindRead,
    },
    StrandVerdict {
        run_id: RunId,
        agent_kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch_id: Option<AgentSessionId>,
        parked_at: jiff::Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parked_on: Option<String>,
        outcome: StrandVerdictOutcome,
        card_in_snapshot: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_process_start: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_liveness: Option<StrandOwnerLiveness>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dropped_by: Option<StrandDropReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_waits: Option<usize>,
    },
    SidebarViewRepaired {
        view: String,
        closed: Vec<PaneId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        added: Option<PaneId>,
    },
    SidebarViewRepairFailed {
        view: String,
        step: SidebarRepairStep,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane: Option<PaneId>,
        error: String,
    },
    PaneWinsizeRepaired {
        pane: PaneId,
        rows: u16,
        cols: u16,
    },
    HiddenViewsFitted {
        trigger: ViewFitTrigger,
        target_cols: u16,
        target_rows: u16,
        fitted: usize,
        failed: usize,
        #[serde(default)]
        skipped: usize,
        #[serde(default)]
        remaining: usize,
    },
    ModelCatalogRefreshFailed {
        agent_kind: AgentKind,
        login: LoginKey,
        alias: String,
        rung: ModelCatalogFallback,
        reason: String,
    },
    AccountLinksMaintained {
        login: LoginKey,
        account_home: PathBuf,
        removed: Vec<String>,
        aside_dir: Option<PathBuf>,
        set_aside: Vec<String>,
        repeated: Vec<String>,
    },
    ProviderStartupExit {
        agent_kind: String,
        agent_name: Option<String>,
        action: String,
        exit_code: Option<i32>,
        signal: Option<i32>,
        startup_ms: u64,
        relaunches: u8,
    },
    HookDrainerReconnected {
        agent_kind: AgentKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        since_ms: u64,
        gap_ms: u64,
        error: Option<String>,
    },
    HookDrainerUnreachable {
        agent_kind: AgentKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        since_ms: u64,
        error: Option<String>,
        recovered_after_ms: Option<u64>,
    },
    ScopedBindRestored {
        agent_kind: AgentKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        paths: Vec<PathBuf>,
    },
    ScopedBindRestoreFailed {
        agent_kind: AgentKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        paths: Vec<PathBuf>,
        error: String,
    },
    LegacyAgentOverrideDiscarded {
        agent_kind: AgentKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<AgentSessionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        discarded: String,
    },
    HostRelayRefused {
        command: String,
        reason: String,
    },
    RecoverySeatRefilled {
        agent_kind: AgentKind,
        agent_id: AgentSessionId,
    },
    RecoveryChildEnded {
        agent_kind: AgentKind,
        agent_id: AgentSessionId,
    },
    PaneCacheDivergence {
        pane_id: String,
        pid: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_observed_at_ms: Option<u64>,
        authoritative_observed_at_ms: u64,
    },
    PresenceRosterStale {
        session_name: String,
        ghost_panes: Vec<PaneId>,
        produced_at_ms: u64,
        observed_at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin_id: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        loaded_at_ms: Option<u64>,
    },
    SupervisorConvergence {
        target_build: String,
    },
    SupervisorPreflightRejected {
        target_build: String,
        reason: String,
    },
    SelfCloseRejected {
        siblings: usize,
        reason: String,
    },
    RendererExit {
        cause: RendererExitCause,
    },
    FrameAnomaly {
        anomaly: AnomalyKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_ms: Option<u64>,
        frame: FrameStamp,
        events_recent: EventsSig,
        gate_reject_streak: u32,
        health_failure_streak: u32,
        dropped_msgs: u32,
    },
    /// A sidebar key action (`dd` close, `:`, `o`/`O`, `.`, reopen, or focus)
    /// failed: the footer shows only `<action> failed`, while doctor surfaces
    /// the target and first error line from this record.
    SidebarKeyFailed {
        action: SidebarKeyAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        error: String,
    },
    /// A remote paste or file upload through `rimz remote upload` failed on the
    /// host: the sidebar shows `upload failed` for `UPLOAD_FAILED_HOLD`, while
    /// doctor surfaces the full reason from this record.
    UploadFailed {
        reason: String,
    },
    LoopProjectTasksFailed {
        project_root: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        load_error: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        refused_rows: BTreeMap<String, String>,
    },
}

/// The sidebar key action behind a [`DiagEvent::SidebarKeyFailed`] record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarKeyAction {
    Close,
    Commands,
    NewAgent,
    Repeat,
    Reopen,
    Focus,
}

impl SidebarKeyAction {
    /// Human action words shared by diagnostic summaries and footer chips.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::Commands => "commands",
            Self::NewAgent => "new agent",
            Self::Repeat => "repeat",
            Self::Reopen => "reopen",
            Self::Focus => "focus",
        }
    }
}

impl DiagEvent {
    pub fn scoped_bind_restore(
        agent_kind: AgentKind,
        agent_name: Option<String>,
        paths: Vec<PathBuf>,
        result: Result<(), String>,
    ) -> Self {
        match result {
            Ok(()) => Self::ScopedBindRestored {
                agent_kind,
                agent_name,
                paths,
            },
            Err(error) => Self::ScopedBindRestoreFailed {
                agent_kind,
                agent_name,
                paths,
                error,
            },
        }
    }

    pub fn severity(&self) -> DiagSeverity {
        match self {
            Self::AccountLinksMaintained { repeated, .. } => {
                if repeated.is_empty() {
                    DiagSeverity::Info
                } else {
                    DiagSeverity::Warn
                }
            }
            Self::ModelCatalogRefreshFailed { rung, .. } => match rung {
                ModelCatalogFallback::CachedCatalog => DiagSeverity::Info,
                ModelCatalogFallback::Baked => DiagSeverity::Warn,
            },
            Self::HookDrainerUnreachable { .. }
            | Self::HookDrainLag { .. }
            | Self::HookApplyFailed { .. }
            | Self::HookIngressSkipped { .. }
            | Self::HookIngressTruncated { .. }
            | Self::HookIngressDropped { .. }
            | Self::FrameRejected { .. }
            | Self::PaneCountDrop { .. }
            | Self::PaneCarryForward { .. }
            | Self::CarryForwardExpired { .. }
            | Self::GateHold { .. }
            | Self::FetchFailure { .. }
            | Self::HealthAlert {
                recovered_after_ms: None,
                ..
            }
            | Self::LinkAlert {
                recovered_after_ms: None,
                ..
            }
            | Self::ClientReaped { settled: false, .. }
            | Self::ClientReattached { .. }
            | Self::TickBudgetBreach {
                recovered_after_ms: None,
                ..
            }
            | Self::ToolLoopEscalated { .. }
            | Self::TopologyWriteRejected { .. }
            | Self::SidebarHostUnavailable { .. }
            | Self::SupervisorPaneGone { .. }
            | Self::SidebarOrphanReaped { .. }
            | Self::SubagentOrphanReaped { .. }
            | Self::SubagentOrphanRepairFailed { .. }
            | Self::SubagentZoneLookupFailed { .. }
            | Self::SubagentPaneBindTimeout { .. }
            | Self::StrandVerdict {
                outcome: StrandVerdictOutcome::Failed,
                ..
            }
            | Self::SidebarViewRepairFailed { .. }
            | Self::ProviderStartupExit { .. }
            | Self::PaneCacheDivergence { .. }
            | Self::PresenceRosterStale { .. }
            | Self::SupervisorPreflightRejected { .. }
            | Self::SelfCloseRejected { .. }
            | Self::RowConflict { .. }
            | Self::DuplicatePaneId { .. }
            | Self::ForeignSessionPane { .. }
            | Self::LiveRosterHeld { .. }
            | Self::SidebarKeyFailed { .. }
            | Self::UploadFailed { .. }
            | Self::LoopProjectTasksFailed { .. } => DiagSeverity::Warn,
            Self::HostedCarryDropped {
                reason:
                    HostedCarryDropReason::StartRegressed
                    | HostedCarryDropReason::ForegroundKindMismatch,
                ..
            } => DiagSeverity::Warn,
            Self::FrameAnomaly { .. } => DiagSeverity::Warn,
            Self::RendererPanic { .. }
            | Self::ScopedBindRestoreFailed { .. }
            | Self::HostRelayRefused { .. } => DiagSeverity::Error,
            Self::GhostSessionBind { .. } => DiagSeverity::Error,
            Self::RendererExit {
                cause: RendererExitCause::DegradedGaveUp,
            } => DiagSeverity::Warn,
            Self::HookDrainerReconnected { .. }
            | Self::FrameShrinkVerified { .. }
            | Self::WorkflowRetry { .. }
            | Self::WorkflowRerun { .. }
            | Self::WorkflowRunsEnded { .. }
            | Self::ResolutionFallback { .. }
            | Self::SidebarWidthIntent { .. }
            | Self::SidebarWidthNudge { .. }
            | Self::SidebarWidthSettle { .. }
            | Self::WorkPaneBoundaryMoved { .. }
            | Self::FetchCycleStats { .. }
            | Self::FetchReductionStats { .. }
            | Self::PaneCarryRefuted { .. }
            | Self::GateRelease { .. }
            | Self::HostedCarryDropped {
                reason:
                    HostedCarryDropReason::ProbeReportsAbsent | HostedCarryDropReason::CarryExpired,
                ..
            }
            | Self::LocalSessionBindRejected { .. }
            | Self::GroupMigration { .. }
            | Self::NewbornQuarantined { .. }
            | Self::MixedBuildWriters { .. }
            | Self::TopologyWriterChanged { .. }
            | Self::SubagentDigestBackstopped { .. }
            | Self::StrandVerdict {
                outcome: StrandVerdictOutcome::Completed,
                ..
            }
            | Self::SoftCompactReminderWithheld { .. }
            | Self::RecoverySeatRefilled { .. }
            | Self::RecoveryChildEnded { .. }
            | Self::PaneWinsizeRepaired { .. }
            | Self::SidebarViewRepaired { .. }
            | Self::ScopedBindRestored { .. }
            | Self::LegacyAgentOverrideDiscarded { .. }
            | Self::HiddenViewsFitted { .. }
            | Self::SupervisorConvergence { .. }
            | Self::RendererExit {
                cause: RendererExitCause::SelfCloseEmptyTab,
            }
            | Self::HealthAlert {
                recovered_after_ms: Some(_),
                ..
            } => DiagSeverity::Info,
            Self::LinkAlert {
                recovered_after_ms: Some(_),
                ..
            } => DiagSeverity::Info,
            Self::ClientReaped { settled: true, .. } => DiagSeverity::Info,
            Self::TickBudgetBreach {
                recovered_after_ms: Some(_),
                ..
            } => DiagSeverity::Info,
        }
    }

    pub(super) fn kind_name(&self) -> &'static str {
        match self {
            Self::HookDrainerReconnected { .. } => "hook_drainer_reconnected",
            Self::HookDrainerUnreachable { .. } => "hook_drainer_unreachable",
            Self::WorkflowRetry { .. } => "workflow_retry",
            Self::WorkflowRerun { .. } => "workflow_rerun",
            Self::WorkflowRunsEnded { .. } => "workflow_runs_ended",
            Self::HookDrainLag { .. } => "hook_drain_lag",
            Self::HookApplyFailed { .. } => "hook_apply_failed",
            Self::HookIngressSkipped { .. } => "hook_ingress_skipped",
            Self::HookIngressTruncated { .. } => "hook_ingress_truncated",
            Self::HookIngressDropped { .. } => "hook_ingress_dropped",
            Self::ModelCatalogRefreshFailed { .. } => "model_catalog_refresh_failed",
            Self::AccountLinksMaintained { .. } => "account_links_maintained",
            Self::FrameRejected { .. } => "frame_rejected",
            Self::ResolutionFallback { .. } => "resolution_fallback",
            Self::FrameShrinkVerified { .. } => "frame_shrink_verified",
            Self::PaneCountDrop { .. } => "pane_count_drop",
            Self::PaneCarryForward { .. } => "pane_carry_forward",
            Self::PaneCarryRefuted { .. } => "pane_carry_refuted",
            Self::CarryForwardExpired { .. } => "carry_forward_expired",
            Self::HostedCarryDropped { .. } => "hosted_carry_dropped",
            Self::GateHold { .. } => "gate_hold",
            Self::GateRelease { .. } => "gate_release",
            Self::FetchFailure { .. } => "fetch_failure",
            Self::HealthAlert { .. } => "health_alert",
            Self::LinkAlert { .. } => "link_alert",
            Self::ClientReaped { .. } => "client_reaped",
            Self::ClientReattached { .. } => "client_reattached",
            Self::SidebarWidthIntent { .. } => "sidebar_width_intent",
            Self::SidebarWidthNudge { .. } => "sidebar_width_nudge",
            Self::SidebarWidthSettle { .. } => "sidebar_width_settle",
            Self::WorkPaneBoundaryMoved { .. } => "work_pane_boundary_moved",
            Self::TickBudgetBreach { .. } => "tick_budget_breach",
            Self::FetchCycleStats { .. } => "fetch_cycle_stats",
            Self::FetchReductionStats { .. } => "fetch_reduction_stats",
            Self::ToolLoopEscalated { .. } => "tool_loop_escalated",
            Self::LiveRosterHeld { .. } => "live_roster_held",
            Self::RowConflict { .. } => "row_conflict",
            Self::DuplicatePaneId { .. } => "duplicate_pane_id",
            Self::ForeignSessionPane { .. } => "foreign_session_pane",
            Self::LocalSessionBindRejected { .. } => "local_session_bind_rejected",
            Self::GhostSessionBind { .. } => "ghost_session_bind",
            Self::GroupMigration { .. } => "group_migration",
            Self::NewbornQuarantined { .. } => "newborn_quarantined",
            Self::MixedBuildWriters { .. } => "mixed_build_writers",
            Self::TopologyWriterChanged { .. } => "topology_writer_changed",
            Self::TopologyWriteRejected { .. } => "topology_write_rejected",
            Self::RendererPanic { .. } => "renderer_panic",
            Self::SidebarHostUnavailable { .. } => "sidebar_host_unavailable",
            Self::SupervisorPaneGone { .. } => "supervisor_pane_gone",
            Self::SidebarOrphanReaped { .. } => "sidebar_orphan_reaped",
            Self::SubagentOrphanReaped { .. } => "subagent_orphan_reaped",
            Self::SubagentDigestBackstopped { .. } => "subagent_digest_backstopped",
            Self::SoftCompactReminderWithheld { .. } => "soft_compact_reminder_withheld",
            Self::SubagentOrphanRepairFailed { .. } => "subagent_orphan_repair_failed",
            Self::SubagentZoneLookupFailed { .. } => "subagent_zone_lookup_failed",
            Self::SubagentPaneBindTimeout { .. } => "subagent_pane_bind_timeout",
            Self::StrandVerdict { .. } => "strand_verdict",
            Self::ProviderStartupExit { .. } => "provider_startup_exit",
            Self::ScopedBindRestored { .. } => "scoped_bind_restored",
            Self::ScopedBindRestoreFailed { .. } => "scoped_bind_restore_failed",
            Self::LegacyAgentOverrideDiscarded { .. } => "legacy_agent_override_discarded",
            Self::HostRelayRefused { .. } => "host_relay_refused",
            Self::PaneWinsizeRepaired { .. } => "pane_winsize_repaired",
            Self::SidebarViewRepaired { .. } => "sidebar_view_repaired",
            Self::SidebarViewRepairFailed { .. } => "sidebar_view_repair_failed",
            Self::HiddenViewsFitted { .. } => "hidden_views_fitted",
            Self::RecoverySeatRefilled { .. } => "recovery_seat_refilled",
            Self::RecoveryChildEnded { .. } => "recovery_child_ended",
            Self::PaneCacheDivergence { .. } => "pane_cache_divergence",
            Self::PresenceRosterStale { .. } => "presence_roster_stale",
            Self::SupervisorConvergence { .. } => "supervisor_convergence",
            Self::SupervisorPreflightRejected { .. } => "supervisor_preflight_rejected",
            Self::SelfCloseRejected { .. } => "self_close_rejected",
            Self::RendererExit { .. } => "renderer_exit",
            Self::FrameAnomaly { .. } => "frame_anomaly",
            Self::SidebarKeyFailed { .. } => "sidebar_key_failed",
            Self::UploadFailed { .. } => "upload_failed",
            Self::LoopProjectTasksFailed { .. } => "loop_project_tasks_failed",
        }
    }

    pub fn identity_key(&self) -> String {
        match self {
            Self::WorkflowRetry { run, node, seq, .. } | Self::WorkflowRerun { run, node, seq } => {
                format!("{}:{run}:{node}:{seq}", self.kind_name())
            }
            Self::WorkflowRunsEnded { runs, .. } => match runs.first() {
                Some(run) => format!("{}:{run}", self.kind_name()),
                None => self.kind_name().to_owned(),
            },
            Self::HookDrainLag { .. } => self.kind_name().to_owned(),
            Self::HookApplyFailed { ingress, .. }
            | Self::HookIngressDropped {
                first_ingress: ingress,
                ..
            } => {
                format!("{}:{ingress}", self.kind_name())
            }
            Self::HookIngressSkipped { start, end, .. }
            | Self::HookIngressTruncated { start, end } => {
                format!("{}:{start}:{end}", self.kind_name())
            }
            Self::ModelCatalogRefreshFailed {
                agent_kind, login, ..
            } => format!("{}:{agent_kind}:{login}", self.kind_name()),
            Self::AccountLinksMaintained { login, .. } => {
                format!("{}:{login}", self.kind_name())
            }
            Self::FrameRejected { reason, .. } => format!("{}:{reason:?}", self.kind_name()),
            Self::PaneCountDrop { removed, added, .. } => {
                format!("{}:{removed:?}:{added:?}", self.kind_name())
            }
            Self::PaneCarryForward { carried, .. } => {
                format!("{}:{carried:?}", self.kind_name())
            }
            Self::PaneCarryRefuted { carried, .. } => {
                format!("{}:{carried:?}", self.kind_name())
            }
            Self::CarryForwardExpired { pane_id, .. } => {
                format!("{}:{pane_id}", self.kind_name())
            }
            Self::HostedCarryDropped {
                pane_id,
                agent_kind,
                reason,
            } => {
                format!(
                    "{}:{agent_kind}:{pane_id}:{}",
                    self.kind_name(),
                    reason.as_str()
                )
            }
            Self::GateHold { rule, .. } | Self::GateRelease { rule, .. } => {
                format!("{}:{rule:?}", self.kind_name())
            }
            Self::FetchFailure { reason, .. } => format!("{}:{reason}", self.kind_name()),
            Self::ResolutionFallback { reason } => format!("{}:{reason}", self.kind_name()),
            Self::HealthAlert {
                reason,
                since_ms,
                recovered_after_ms,
            } => {
                let phase = if recovered_after_ms.is_some() {
                    "recovered"
                } else {
                    "active"
                };
                format!("{}:{reason}:{phase}:{since_ms}", self.kind_name())
            }
            Self::LinkAlert {
                tier,
                since_ms,
                recovered_after_ms,
                ..
            } => {
                let phase = if recovered_after_ms.is_some() {
                    "recovered"
                } else {
                    "active"
                };
                format!("{}:{tier:?}:{phase}:{since_ms}", self.kind_name())
            }
            Self::ClientReaped {
                killed_pids,
                settled,
                ..
            } => format!("{}:{killed_pids:?}:{settled}", self.kind_name()),
            Self::ClientReattached { attempt, .. } => format!("{}:{attempt}", self.kind_name()),
            Self::SidebarWidthIntent {
                trigger,
                base_cols,
                target_cols,
                verdict,
                ..
            } => format!(
                "{}:{}:{base_cols}:{target_cols:?}:{}",
                self.kind_name(),
                trigger.as_str(),
                verdict.as_str()
            ),
            Self::SidebarWidthNudge {
                trigger,
                from_cols,
                target_cols,
                ..
            } => format!(
                "{}:{}:{from_cols}:{target_cols}",
                self.kind_name(),
                trigger.as_str()
            ),
            Self::SidebarWidthSettle {
                settled_cols,
                learned_step,
                outcome,
            } => format!(
                "{}:{settled_cols}:{learned_step:?}:{}",
                self.kind_name(),
                outcome.as_str()
            ),
            Self::WorkPaneBoundaryMoved { view_id, .. } => {
                format!("{}:{view_id}", self.kind_name())
            }
            Self::TickBudgetBreach {
                tick_loop,
                since_ms,
                recovered_after_ms,
                ..
            } => {
                let phase = if recovered_after_ms.is_some() {
                    "recovered"
                } else {
                    "active"
                };
                format!("{}:{tick_loop:?}:{phase}:{since_ms}", self.kind_name())
            }
            Self::FetchCycleStats { .. } | Self::FetchReductionStats { .. } => {
                self.kind_name().to_owned()
            }
            Self::ToolLoopEscalated {
                agent_kind,
                agent_id,
                tool,
                ..
            } => format!("{}:{agent_kind}:{agent_id}:{tool}", self.kind_name()),
            Self::RowConflict {
                agent_kind,
                agent_session_id,
                bound_pane,
                conflicting_pane,
            } => format!(
                "{}:{agent_kind}:{agent_session_id}:{bound_pane}:{conflicting_pane}",
                self.kind_name()
            ),
            Self::DuplicatePaneId { pane_id } | Self::NewbornQuarantined { pane_id } => {
                format!("{}:{pane_id}", self.kind_name())
            }
            Self::ForeignSessionPane { pane_id, session } => {
                format!("{}:{pane_id}:{session}", self.kind_name())
            }
            Self::LiveRosterHeld { dropped } => format!("{}:{dropped:?}", self.kind_name()),
            Self::LocalSessionBindRejected {
                agent_kind,
                agent_session_id,
                pane_id,
                reason,
            } => format!(
                "{}:{agent_kind}:{agent_session_id}:{pane_id}:{}",
                self.kind_name(),
                reason.as_str()
            ),
            Self::GhostSessionBind {
                agent_kind,
                agent_session_id,
                pane_id,
            } => format!(
                "{}:{agent_kind}:{agent_session_id}:{pane_id}",
                self.kind_name()
            ),
            Self::GroupMigration {
                pane_id, from, to, ..
            } => {
                format!(
                    "{}:{pane_id}:{}:{}:{}:{}",
                    self.kind_name(),
                    from.kind,
                    from.key,
                    to.kind,
                    to.key
                )
            }
            Self::FrameAnomaly { anomaly, .. } => format!(
                "{}:{}:{}",
                self.kind_name(),
                anomaly.key(),
                anomaly.subject().unwrap_or_default()
            ),
            Self::MixedBuildWriters {
                prior_build,
                own_build,
            } => format!("{}:{prior_build}:{own_build}", self.kind_name()),
            Self::TopologyWriterChanged {
                prior_plugin_id,
                prior_loaded_at_ms,
                plugin_id,
                loaded_at_ms,
            } => format!(
                "{}:{prior_loaded_at_ms}:{prior_plugin_id}->{loaded_at_ms}:{plugin_id}",
                self.kind_name()
            ),
            Self::TopologyWriteRejected {
                plugin_id,
                loaded_at_ms,
                accepted_plugin_id,
                accepted_loaded_at_ms,
                ..
            } => format!(
                "{}:{loaded_at_ms}:{plugin_id}->{accepted_loaded_at_ms}:{accepted_plugin_id}",
                self.kind_name()
            ),
            Self::FrameShrinkVerified { .. } | Self::RendererPanic { .. } => {
                self.kind_name().to_owned()
            }
            Self::SidebarHostUnavailable { cause, reason, .. } => {
                format!("{}:{cause:?}:{reason}", self.kind_name())
            }
            Self::SupervisorPaneGone { pane_id } => {
                format!("{}:{pane_id}", self.kind_name())
            }
            Self::PresenceRosterStale {
                session_name,
                plugin_id,
                loaded_at_ms,
                ..
            } => {
                let generation = match (plugin_id, loaded_at_ms) {
                    (Some(plugin_id), Some(loaded_at_ms)) => format!("{loaded_at_ms}:{plugin_id}"),
                    _ => "unknown".to_owned(),
                };
                format!("{}:{session_name}:{generation}", self.kind_name())
            }
            Self::SidebarOrphanReaped { pane_id, pid, .. }
            | Self::PaneCacheDivergence { pane_id, pid, .. } => {
                format!("{}:{pane_id}:{pid}", self.kind_name())
            }
            Self::SubagentOrphanReaped {
                agent_kind,
                agent_id,
                ..
            }
            | Self::SubagentOrphanRepairFailed {
                agent_kind,
                agent_id,
                ..
            }
            | Self::RecoverySeatRefilled {
                agent_kind,
                agent_id,
            }
            | Self::RecoveryChildEnded {
                agent_kind,
                agent_id,
            } => format!("{}:{agent_kind}:{agent_id}", self.kind_name()),
            Self::SubagentDigestBackstopped {
                parent_agent_id, ..
            } => format!("{}:{parent_agent_id}", self.kind_name()),
            Self::SoftCompactReminderWithheld {
                agent_kind,
                agent_id,
                compaction_count,
                ..
            } => format!(
                "{}:{agent_kind}:{agent_id}:{compaction_count}",
                self.kind_name()
            ),
            Self::SubagentZoneLookupFailed { run_id, lookup, .. } => {
                format!("{}:{run_id}:{lookup:?}", self.kind_name())
            }
            Self::SubagentPaneBindTimeout { run_id, .. } => {
                format!("{}:{run_id}", self.kind_name())
            }
            Self::StrandVerdict {
                run_id,
                parked_at,
                outcome,
                ..
            } => format!(
                "{}:{run_id}:{parked_at}:{}",
                self.kind_name(),
                outcome.as_str()
            ),
            Self::ProviderStartupExit {
                agent_kind,
                agent_name,
                ..
            } => format!("{}:{agent_kind}:{agent_name:?}", self.kind_name()),
            Self::HookDrainerReconnected {
                agent_kind,
                agent_name,
                since_ms,
                ..
            } => format!(
                "{}:{agent_kind}:{agent_name:?}:{since_ms}",
                self.kind_name()
            ),
            Self::HookDrainerUnreachable {
                agent_kind,
                agent_name,
                since_ms,
                recovered_after_ms,
                ..
            } => format!(
                "{}:{agent_kind}:{agent_name:?}:{since_ms}:{}",
                self.kind_name(),
                recovered_after_ms.is_some()
            ),
            Self::ScopedBindRestored {
                agent_kind,
                agent_name,
                paths,
            }
            | Self::ScopedBindRestoreFailed {
                agent_kind,
                agent_name,
                paths,
                ..
            } => format!("{}:{agent_kind}:{agent_name:?}:{paths:?}", self.kind_name()),
            Self::LegacyAgentOverrideDiscarded {
                agent_kind,
                agent_id,
                agent_name,
                discarded,
            } => format!(
                "{}:{agent_kind}:{agent_id:?}:{agent_name:?}:{discarded}",
                self.kind_name()
            ),
            Self::HostRelayRefused { command, .. } => format!("{}:{command}", self.kind_name()),
            Self::PaneWinsizeRepaired { pane, .. } => format!("{}:{pane}", self.kind_name()),
            Self::SidebarViewRepaired {
                view,
                closed,
                added,
            } => {
                format!("{}:{view}:{added:?}:{closed:?}", self.kind_name())
            }
            Self::SidebarViewRepairFailed {
                view, step, pane, ..
            } => format!("{}:{view}:{}:{pane:?}", self.kind_name(), step.as_str()),
            Self::HiddenViewsFitted { trigger, .. } => format!("{}:{trigger:?}", self.kind_name()),
            Self::SupervisorConvergence { target_build }
            | Self::SupervisorPreflightRejected { target_build, .. } => {
                format!("{}:{target_build}", self.kind_name())
            }
            Self::SelfCloseRejected { reason, .. } => {
                format!("{}:{reason}", self.kind_name())
            }
            Self::RendererExit { cause } => format!("{}:{}", self.kind_name(), cause.as_str()),
            Self::SidebarKeyFailed {
                action,
                target,
                error,
            } => format!(
                "{}:{}:{}:{error}",
                self.kind_name(),
                action.label(),
                target.as_deref().unwrap_or("")
            ),
            Self::UploadFailed { reason } => format!("{}:{reason}", self.kind_name()),
            Self::LoopProjectTasksFailed {
                project_root,
                load_error,
                refused_rows,
            } => {
                let mut parts = Vec::new();
                if let Some(load_error) = load_error {
                    parts.push(format!("load={load_error}"));
                }
                for (name, reason) in refused_rows {
                    parts.push(format!("row:{name}={reason}"));
                }
                format!(
                    "{}:{}:{}",
                    self.kind_name(),
                    project_root.display(),
                    parts.join(";")
                )
            }
        }
    }

    pub(super) fn skips_identity_limit(&self) -> bool {
        matches!(
            self,
            Self::HealthAlert { .. }
                | Self::RendererPanic { .. }
                | Self::RendererExit { .. }
                | Self::ClientReaped { .. }
                | Self::ClientReattached { .. }
                | Self::TopologyWriteRejected { .. }
                | Self::HiddenViewsFitted { .. }
                | Self::FetchCycleStats { .. }
                | Self::SidebarWidthIntent { .. }
                | Self::SidebarWidthNudge { .. }
                | Self::SidebarWidthSettle { .. }
        )
    }

    /// The incident family this event belongs to: sibling variants that
    /// describe one ongoing incident share a family so the doctor groups them.
    pub fn family(&self) -> &'static str {
        match self {
            Self::GateHold { .. } | Self::GateRelease { .. } => "gate",
            Self::PaneCarryForward { .. } | Self::PaneCarryRefuted { .. } => "pane_carry",
            Self::FrameRejected { .. } | Self::FrameShrinkVerified { .. } => "frame_shrink",
            _ => self.kind_name(),
        }
    }

    /// The identity of the incident this event belongs to. Sibling variants
    /// within a family collapse onto one key so repeats fold into one row.
    pub fn family_key(&self) -> String {
        match self {
            Self::HookDrainerReconnected { .. } | Self::HookDrainerUnreachable { .. } => {
                self.kind_name().to_owned()
            }
            Self::GateHold { rule, .. } | Self::GateRelease { rule, .. } => {
                format!("gate:{rule:?}")
            }
            Self::PaneCarryForward { carried, .. } | Self::PaneCarryRefuted { carried, .. } => {
                format!("pane_carry:{carried:?}")
            }
            Self::FrameRejected { .. } | Self::FrameShrinkVerified { .. } => {
                "frame_shrink".to_owned()
            }
            Self::HealthAlert {
                reason, since_ms, ..
            } => format!("health:{reason}:{since_ms}"),
            Self::LinkAlert { since_ms, .. } => format!("link:{since_ms}"),
            Self::TickBudgetBreach {
                tick_loop,
                since_ms,
                ..
            } => format!("tick:{tick_loop:?}:{since_ms}"),
            Self::TopologyWriteRejected {
                accepted_plugin_id,
                accepted_loaded_at_ms,
                ..
            }
            | Self::TopologyWriterChanged {
                plugin_id: accepted_plugin_id,
                loaded_at_ms: accepted_loaded_at_ms,
                ..
            } => format!("topology_writer:{accepted_loaded_at_ms}:{accepted_plugin_id}"),
            _ => self.identity_key(),
        }
    }

    /// Captured frame dumps this event points at, for follow-up inspection.
    pub fn evidence_refs(&self) -> Vec<String> {
        match self {
            Self::FrameRejected { frames_ref, .. }
            | Self::PaneCountDrop { frames_ref, .. }
            | Self::PaneCarryForward { frames_ref, .. }
            | Self::PaneCarryRefuted { frames_ref, .. } => frames_ref.iter().cloned().collect(),
            _ => Vec::new(),
        }
    }

    /// A one-line human description of what this event records.
    pub fn summary(&self) -> String {
        match self {
            Self::HookDrainerReconnected {
                agent_kind,
                agent_name,
                error,
                ..
            }
            | Self::HookDrainerUnreachable {
                agent_kind,
                agent_name,
                error,
                ..
            } => {
                let agent = agent_name
                    .as_ref()
                    .map(|name| format!("@{name}"))
                    .unwrap_or_else(|| agent_kind.to_string());
                let mut summary = match self {
                    Self::HookDrainerReconnected { gap_ms, .. } => {
                        format!("{agent}: hook drainer reconnected after {gap_ms}ms")
                    }
                    Self::HookDrainerUnreachable {
                        recovered_after_ms: Some(gap_ms),
                        ..
                    } => format!("{agent}: hook drainer unreachable, recovered after {gap_ms}ms"),
                    _ => format!("{agent}: hook drainer unreachable"),
                };
                if let Some(error) = error {
                    summary.push_str(&format!("; last error: {error}"));
                }
                summary
            }
            Self::ScopedBindRestored {
                agent_kind,
                agent_name,
                paths,
            }
            | Self::ScopedBindRestoreFailed {
                agent_kind,
                agent_name,
                paths,
                ..
            } => {
                let agent = agent_name.as_deref().unwrap_or(agent_kind.as_str());
                let paths = paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                match self {
                    Self::ScopedBindRestoreFailed { error, .. } => {
                        format!("{agent}: protected-bind repair failed for {paths}: {error}")
                    }
                    _ => format!("{agent}: protected binds restored for {paths}"),
                }
            }
            Self::LegacyAgentOverrideDiscarded {
                agent_kind,
                agent_name,
                discarded,
                ..
            } => {
                let agent = agent_name.as_deref().unwrap_or(agent_kind.as_str());
                format!("{agent}: discarded legacy launch-record agent override `{discarded}`")
            }
            Self::HostRelayRefused { command, reason } => {
                format!("host launch relay refused `{command}`: {reason}")
            }
            Self::WorkflowRetry {
                run,
                node,
                seq,
                outcome,
                reason,
            } => format!("workflow {run} {node} #{seq} retry after {outcome}: {reason}"),
            Self::WorkflowRerun { run, node, seq } => {
                format!("workflow {run} {node} #{seq} rerun after host death")
            }
            Self::WorkflowRunsEnded {
                runs,
                causes,
                released,
            } => format!(
                "workflow pass ended {} run(s) ({}); released {} agent(s)",
                runs.len(),
                causes.join(", "),
                released.len()
            ),
            Self::HookDrainLag {
                lag_ms,
                pending_bytes,
                ..
            } => {
                format!("hook drain lag {lag_ms}ms; {pending_bytes} bytes pending")
            }
            Self::HookApplyFailed { ingress, error } => {
                format!("hook ingress {ingress} apply failed: {error}")
            }
            Self::HookIngressSkipped { start, end, error } => {
                format!("skipped corrupt hook ingress bytes {start}..{end}: {error}")
            }
            Self::HookIngressTruncated { start, end } => {
                format!("truncated torn hook ingress tail at bytes {start}..{end}")
            }
            Self::HookIngressDropped {
                dropped,
                first_ingress,
                last_ingress,
            } => {
                format!(
                    "dropped {dropped} hook ingress frames from other boots ({first_ingress}..{last_ingress})"
                )
            }
            Self::ModelCatalogRefreshFailed {
                login,
                alias,
                rung,
                reason,
                ..
            } => {
                let fallback = match rung {
                    ModelCatalogFallback::CachedCatalog => "cached catalog",
                    ModelCatalogFallback::Baked => "baked fallback",
                };
                format!("{login} alias {alias} catalog refresh failed; using {fallback}: {reason}")
            }
            Self::AccountLinksMaintained {
                login,
                account_home,
                removed,
                aside_dir,
                set_aside,
                repeated,
            } => {
                let mut details = Vec::new();
                if !removed.is_empty() {
                    details.push(format!("removed links: {}", removed.join(", ")));
                }
                if let Some(dir) = aside_dir {
                    details.push(format!(
                        "set aside {} in {}",
                        set_aside.join(", "),
                        dir.display()
                    ));
                }
                if !repeated.is_empty() {
                    details.push(format!("repeated: {}", repeated.join(", ")));
                }
                format!(
                    "{login} account links maintained in {}: {}",
                    account_home.display(),
                    details.join("; ")
                )
            }
            Self::FrameRejected {
                reason,
                prior_pane_count,
                fresh_pane_count,
                frames_ref,
            } => format!(
                "rejected {reason:?}; panes {prior_pane_count}->{fresh_pane_count}{}",
                frames_ref
                    .as_ref()
                    .map(|name| format!("; frames {name}"))
                    .unwrap_or_default()
            ),
            Self::ResolutionFallback { reason } => {
                format!("resolution snapshot fell back to rollup: {reason}")
            }
            Self::FrameShrinkVerified { prior, fresh } => {
                format!("verified shrink {prior}->{fresh}")
            }
            Self::PaneCountDrop {
                prior,
                new,
                frames_ref,
                ..
            } => format!(
                "pane count {prior}->{new}{}",
                frames_ref
                    .as_ref()
                    .map(|name| format!("; frames {name}"))
                    .unwrap_or_default()
            ),
            Self::PaneCarryForward {
                carried,
                prior,
                fresh,
                cli_confirmed,
                frames_ref,
                ..
            } => format!(
                "carried {} panes over source shrink {prior}->{fresh}; cli_confirmed={cli_confirmed}{}",
                carried.len(),
                frames_ref
                    .as_ref()
                    .map(|name| format!("; frames {name}"))
                    .unwrap_or_default()
            ),
            Self::PaneCarryRefuted {
                carried,
                prior,
                fresh,
                verified,
                frames_ref,
                ..
            } => format!(
                "refuted {} carried panes after source re-pull {prior}->{fresh}->{verified}{}",
                carried.len(),
                frames_ref
                    .as_ref()
                    .map(|name| format!("; frames {name}"))
                    .unwrap_or_default()
            ),
            Self::CarryForwardExpired {
                pane_id,
                pid,
                carried_ms,
            } => match pid {
                Some(pid) => format!("expired carried {pane_id} pid {pid} after {carried_ms}ms"),
                None => format!("expired carried {pane_id} after {carried_ms}ms"),
            },
            Self::HostedCarryDropped {
                pane_id,
                agent_kind,
                reason,
            } => format!(
                "dropped hosted {agent_kind} carry for {pane_id}: {}",
                reason.as_str()
            ),
            Self::TopologyWriterChanged {
                prior_plugin_id,
                prior_loaded_at_ms,
                plugin_id,
                loaded_at_ms,
            } => format!(
                "topology writer changed {prior_loaded_at_ms}:{prior_plugin_id}->{loaded_at_ms}:{plugin_id}"
            ),
            Self::TopologyWriteRejected {
                plugin_id,
                loaded_at_ms,
                accepted_plugin_id,
                accepted_loaded_at_ms,
                rejected_count,
            } => format!(
                "rejected topology writer {loaded_at_ms}:{plugin_id}; accepted {accepted_loaded_at_ms}:{accepted_plugin_id}; count {rejected_count}"
            ),
            Self::GateHold {
                rule,
                reject_streak,
                ..
            } => format!("held {rule:?}; streak {reject_streak}"),
            Self::GateRelease {
                rule,
                held_ms,
                via_escape_hatch,
            } => format!("released {rule:?} after {held_ms}ms; escape={via_escape_hatch}"),
            Self::FetchFailure {
                reason,
                failure_streak,
            } => format!("{reason}; streak {failure_streak}"),
            Self::HealthAlert {
                reason,
                recovered_after_ms,
                ..
            } => match recovered_after_ms {
                Some(ms) => format!("recovered after {ms}ms: {reason}"),
                None => reason.clone(),
            },
            Self::LinkAlert {
                tier,
                rtt_ms,
                miss_pct,
                recovered_after_ms,
                ..
            } => {
                let rtt = rtt_ms
                    .map(|ms| format!("{ms}ms"))
                    .unwrap_or_else(|| "?".to_owned());
                match recovered_after_ms {
                    Some(ms) => format!("link recovered after {ms}ms; rtt {rtt}; loss {miss_pct}%"),
                    None => format!("link {tier:?}; rtt {rtt}; loss {miss_pct}%"),
                }
            }
            Self::ClientReaped {
                killed_pids,
                pre_clients,
                post_clients,
                settled,
                timed_out,
                errors,
            } => format!(
                "remote Zellij client reap pids {killed_pids:?}; clients {pre_clients:?}->{post_clients:?}; settled={settled}; timed_out={timed_out}{}",
                if errors.is_empty() {
                    String::new()
                } else {
                    format!("; {}", errors.join("; "))
                }
            ),
            Self::ClientReattached {
                attempt,
                exit_code,
                elapsed_ms,
                zellij_version,
            } => format!(
                "reattaching {zellij_version} client (attempt {attempt}); \
                 exit {exit_code} after {elapsed_ms}ms"
            ),
            Self::SidebarWidthIntent {
                trigger,
                own_cols,
                base_cols,
                view_cols,
                step_cols,
                step_exact,
                target_cols,
                verdict,
            } => format!(
                "sidebar width {}: own {own_cols}, base {base_cols}, view {view_cols}, step {step_cols:?} (exact={step_exact}), target {target_cols:?}; {}",
                trigger.as_str(),
                verdict.as_str(),
            ),
            Self::SidebarWidthNudge {
                trigger,
                view_cols,
                from_cols,
                target_cols,
            } => format!(
                "sidebar width nudge ({}) {from_cols}->{target_cols} in {view_cols} cols",
                trigger.as_str()
            ),
            Self::SidebarWidthSettle {
                settled_cols,
                learned_step,
                outcome,
            } => format!(
                "sidebar width settled at {settled_cols}; learned step {learned_step:?}; {}",
                outcome.as_str()
            ),
            Self::WorkPaneBoundaryMoved {
                view_id,
                view_cols,
                moves,
            } => {
                format!("work pane boundary moved in view {view_id} at {view_cols} cols: {moves:?}")
            }
            Self::TickBudgetBreach {
                tick_loop,
                over_ticks,
                last_wall_ms,
                last_mux_wait_ms,
                last_fold_bytes,
                last_spawns,
                wall_ms,
                mux_wait_ms,
                fold_bytes,
                spawns,
                budget_wall_ms,
                budget_mux_wait_ms,
                budget_fold_bytes,
                budget_spawns,
                recovered_after_ms,
                ..
            } => {
                let last = format!(
                    "last {last_wall_ms}ms ({last_mux_wait_ms}ms mux)/{last_fold_bytes}B/{last_spawns} spawns"
                );
                let worst = format!(
                    "worst {wall_ms}ms ({mux_wait_ms}ms mux)/{fold_bytes}B/{spawns} spawns"
                );
                let budget = format!(
                    "budget {budget_wall_ms}ms in-process/{budget_mux_wait_ms}ms mux/{budget_fold_bytes}B/{budget_spawns} spawns"
                );
                match recovered_after_ms {
                    Some(ms) => {
                        format!(
                            "{tick_loop:?} tick recovered after {ms}ms; {over_ticks} over ticks; {last}; {worst}; {budget}"
                        )
                    }
                    None => {
                        format!(
                            "{tick_loop:?} tick over budget for {over_ticks} ticks; {last}; {worst}; {budget}"
                        )
                    }
                }
            }
            Self::LiveRosterHeld { dropped } => {
                let dropped = dropped
                    .iter()
                    .map(|(kind, id)| format!("{kind}/{id}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("kept the recovery roster; session not listed, would drop {dropped}")
            }
            Self::RowConflict {
                agent_kind,
                agent_session_id,
                bound_pane,
                conflicting_pane,
            } => format!(
                "{agent_kind}/{agent_session_id} already on {bound_pane}; suppressed {conflicting_pane}"
            ),
            Self::DuplicatePaneId { pane_id } => format!("duplicate {pane_id} suppressed"),
            Self::ForeignSessionPane { pane_id, session } => {
                format!("dropped {pane_id} from session {session}")
            }
            Self::LocalSessionBindRejected {
                agent_kind,
                agent_session_id,
                pane_id,
                reason,
            } => format!(
                "rejected local {agent_kind}/{agent_session_id} bind to {pane_id}: {}",
                reason.as_str()
            ),
            Self::GhostSessionBind {
                agent_kind,
                agent_session_id,
                pane_id,
            } => {
                format!("local {agent_kind}/{agent_session_id} bound to re-launched pane {pane_id}")
            }
            Self::GroupMigration {
                pane_id, from, to, ..
            } => format!(
                "{pane_id} moved {}:{} -> {}:{}",
                from.kind, from.key, to.kind, to.key
            ),
            Self::NewbornQuarantined { pane_id } => {
                format!("held newborn {pane_id} until cwd resolves")
            }
            Self::MixedBuildWriters {
                prior_build,
                own_build,
            } => format!("prior frame from build {prior_build}; this producer is {own_build}"),
            Self::RendererPanic { message, .. } => message.clone(),
            Self::SidebarHostUnavailable {
                cause,
                reason,
                retry_ms,
                ..
            } => {
                format!("sidebar host unavailable ({cause:?}): {reason}; retrying in {retry_ms}ms")
            }
            Self::SupervisorPaneGone { pane_id } => {
                format!("sidebar supervisor stopped after pane {pane_id} disappeared")
            }
            Self::SidebarOrphanReaped {
                pane_id,
                pid,
                first_confirmed_at_ms,
                second_confirmed_at_ms,
                sigkilled,
            } => format!(
                "reaped orphaned sidebar {pid} after pane {pane_id} was absent at {first_confirmed_at_ms} and {second_confirmed_at_ms}; sigkill={sigkilled}"
            ),
            Self::SubagentOrphanReaped {
                agent_kind,
                agent_id,
                parent_agent_id,
                orphaned_at_ms,
            } => format!(
                "reaped orphaned subagent {agent_kind}/{agent_id} after parent {parent_agent_id} remained ended or absent past grace (evidence timestamp {orphaned_at_ms})"
            ),
            Self::SubagentDigestBackstopped {
                parent_agent_id,
                message_id,
            } => format!(
                "queued subagent fleet digest {message_id} for parent {parent_agent_id} from durable run records"
            ),
            Self::SoftCompactReminderWithheld {
                agent_kind,
                agent_id,
                agent_name,
                compaction_count,
                low_water_tokens,
                low_water_pct,
                threshold,
            } => {
                let agent = agent_name
                    .as_ref()
                    .map(|name| format!("@{name}"))
                    .unwrap_or_else(|| format!("{agent_kind}:{agent_id}"));
                let low_water = match (low_water_tokens, low_water_pct) {
                    (Some(tokens), Some(pct)) => format!("{tokens} tokens ({pct}%)"),
                    (Some(tokens), None) => format!("{tokens} tokens"),
                    (None, Some(pct)) => format!("{pct}%"),
                    (None, None) => "none".to_owned(),
                };
                format!(
                    "{agent}: smart-compaction reminder withheld at compaction #{compaction_count} (low-water {low_water}, line {threshold})"
                )
            }
            Self::SubagentOrphanRepairFailed {
                agent_kind,
                agent_id,
                parent_agent_id,
                orphaned_at_ms,
                error,
            } => format!(
                "failed to repair orphaned subagent {agent_kind}/{agent_id} after parent {parent_agent_id} remained ended or absent past grace (evidence timestamp {orphaned_at_ms}): {error}"
            ),
            Self::SubagentZoneLookupFailed {
                run_id,
                lookup,
                error,
            } => format!(
                "subagent run {run_id} opening a companion tab after {lookup:?} lookup failed: {error}"
            ),
            Self::SubagentPaneBindTimeout {
                run_id,
                caller,
                open_ms,
                waited_ms,
                polls,
                ..
            } => format!(
                "subagent run {run_id} {} pane bind unseen after {waited_ms}ms and {polls} polls (open took {open_ms}ms)",
                match caller {
                    SubagentPaneBindCaller::Launch => "launch",
                    SubagentPaneBindCaller::Resume => "resume",
                }
            ),
            Self::StrandVerdict {
                run_id,
                agent_kind,
                agent_id,
                outcome,
                ..
            } => format!(
                "strand verdict {} for run {run_id} ({agent_kind}/{agent_id})",
                outcome.as_str()
            ),
            Self::PaneCacheDivergence {
                pane_id,
                pid,
                cache_observed_at_ms,
                authoritative_observed_at_ms,
            } => format!(
                "pane cache at {cache_observed_at_ms:?} omitted live sidebar {pid} in {pane_id}; authoritative roster observed it at {authoritative_observed_at_ms}"
            ),
            Self::SupervisorConvergence { target_build } => {
                format!("supervisor converging onto build {target_build}")
            }
            Self::PresenceRosterStale { session_name, .. } => format!(
                "session `{session_name}` presence plugin roster is frozen; reattach or restart the session to reload it"
            ),
            Self::SupervisorPreflightRejected {
                target_build,
                reason,
            } => format!("supervisor rejected build {target_build}: {reason}"),
            Self::SelfCloseRejected { siblings, reason } => {
                format!("self-close rejected ({siblings} siblings): {reason}")
            }
            Self::RendererExit { cause } => format!("renderer exited: {}", cause.as_str()),
            Self::RecoverySeatRefilled {
                agent_kind,
                agent_id,
            } => {
                format!("{agent_kind}/{agent_id} ended: a live replacement holds its recovery seat")
            }
            Self::RecoveryChildEnded {
                agent_kind,
                agent_id,
            } => format!("{agent_kind}/{agent_id} ended: recovery never resumes a launched child"),
            Self::ProviderStartupExit {
                agent_kind,
                agent_name,
                action,
                exit_code,
                signal,
                startup_ms,
                relaunches,
            } => format!(
                "{agent_kind}/{} {action} exited after {startup_ms}ms; exit code {exit_code:?}, signal {signal:?}, relaunches {relaunches}",
                agent_name.as_deref().unwrap_or("unnamed")
            ),
            Self::PaneWinsizeRepaired { pane, rows, cols } => {
                format!("{pane} tty winsize repaired to {rows} rows, {cols} columns")
            }
            Self::SidebarViewRepaired {
                view,
                closed,
                added,
            } => {
                let closed = closed
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                let added = added
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "none".to_owned());
                format!("view {view} repaired: closed [{closed}]; added {added}")
            }
            Self::SidebarViewRepairFailed {
                view,
                step,
                pane,
                error,
            } => {
                let pane = pane
                    .as_ref()
                    .map(|pane| format!(" of {pane}"))
                    .unwrap_or_default();
                format!(
                    "view {view} sidebar {}{pane} failed: {error}",
                    step.as_str()
                )
            }
            Self::HiddenViewsFitted {
                trigger,
                target_cols,
                target_rows,
                fitted,
                failed,
                skipped,
                remaining,
            } => {
                let mut summary = format!(
                    "{trigger:?}: {fitted} hidden views fitted to {target_cols}x{target_rows}, \
                     {failed} failed, {skipped} skipped"
                );
                if *remaining != 0 {
                    use std::fmt::Write;
                    let _ = write!(summary, ", {remaining} remaining");
                }
                summary
            }
            Self::FetchCycleStats {
                interval_ms,
                cycles,
                content_reductions,
                unchanged_reductions,
                fold_ms,
                backstop_cycles,
                deadline_cycles,
                normal_request_cycles,
                fresh_panes_request_cycles,
                hard_refresh_request_cycles,
                unwatched_cycles,
            } => format!(
                "fetch over {interval_ms}ms: {cycles} cycles ({unwatched_cycles} unwatched), \
                 {backstop_cycles} backstop / {deadline_cycles} deadline / \
                 {normal_request_cycles} normal / {fresh_panes_request_cycles} fresh-panes / \
                 {hard_refresh_request_cycles} hard-refresh requests, \
                 {content_reductions} content / {unchanged_reductions} unchanged reductions, \
                 {fold_ms}ms folding"
            ),
            Self::FetchReductionStats {
                interval_ms,
                cycles,
                content_reductions,
                unchanged_reductions,
                fold_ms,
            } => format!(
                "fetch over {interval_ms}ms: {cycles} cycles, {content_reductions} content / {unchanged_reductions} unchanged reductions, {fold_ms}ms folding"
            ),
            Self::ToolLoopEscalated {
                agent_kind,
                agent_id,
                tool,
                count,
            } => format!("{agent_kind}/{agent_id} repeated {tool} {count} consecutive times"),
            Self::FrameAnomaly {
                anomaly:
                    AnomalyKind::RowPresenceFlap {
                        row_id,
                        gone_at_ms,
                        back_at_ms,
                        gap_evidence: Some(evidence),
                        ..
                    },
                ..
            } => {
                let pulled_pane = evidence
                    .pulled_pane_present
                    .map(|present| present.to_string())
                    .unwrap_or_else(|| "unknown".to_owned());
                format!(
                    "observed row_presence_flap on {row_id}; gap {}ms; pulled row present={}; pulled pane present={pulled_pane}",
                    back_at_ms.saturating_sub(*gone_at_ms),
                    evidence.pulled_row_present,
                )
            }
            Self::FrameAnomaly { anomaly, .. } => {
                let subject = anomaly
                    .subject()
                    .map(|subject| format!(" on {subject}"))
                    .unwrap_or_default();
                format!("observed {}{subject}", anomaly.key())
            }
            Self::SidebarKeyFailed {
                action,
                target,
                error,
            } => match target {
                Some(target) => {
                    format!("sidebar key failed: {} {target}: {error}", action.label())
                }
                None => format!("sidebar key failed: {}: {error}", action.label()),
            },
            Self::UploadFailed { reason } => format!("upload failed: {reason}"),
            Self::LoopProjectTasksFailed {
                project_root,
                load_error,
                refused_rows,
            } => {
                let mut parts = Vec::new();
                if let Some(load_error) = load_error {
                    parts.push(format!(
                        "load failed: {}",
                        crate::packs::one_line(load_error)
                    ));
                }
                for (name, reason) in refused_rows {
                    parts.push(format!(
                        "refused `{}`: {}",
                        crate::packs::one_line(name),
                        crate::packs::one_line(reason),
                    ));
                }
                format!(
                    "repo loop tasks in {} failed: {}",
                    crate::packs::one_line(&project_root.display().to_string()),
                    parts.join("; ")
                )
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum FrameRejectReason {
    Empty,
    MissingOwnPane,
    MuxError { stderr_excerpt: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateRule {
    FramelessOverFrame,
    AgentDemotedToProcess,
    EmptyStampedFrame,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupIdentity {
    pub kind: String,
    pub key: String,
}

/// Topology proof attached to a pane-count drop while both frames are present.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneDropEvidence {
    pub prior_panes: usize,
    pub fresh_panes: usize,
    #[serde(default)]
    pub mass_shrink: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_views: Vec<PaneDropViewEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneDropViewEvidence {
    pub view_id: String,
    pub prior_panes: usize,
    pub remaining_panes: usize,
    pub removed_pane_ids: Vec<PaneId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_panes: Vec<ManagedPaneEvidence>,
}

impl PaneDropViewEvidence {
    pub fn removed_completely(&self) -> bool {
        self.remaining_panes == 0 && self.removed_pane_ids.len() == self.prior_panes
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedPaneEvidence {
    pub pane_id: PaneId,
    pub agent_kind: AgentKind,
}

/// Per-row value the frame-stream observer watches for oscillation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchedField {
    Status,
    ContextPct,
    TotalTokens,
    GroupKey,
    Model,
}

/// One status histogram bucket as a group declares (or a re-tally finds) it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct StatusCountSig {
    pub status: String,
    pub count: usize,
}

/// Compact stamp of the committed frame a [`DiagEvent::FrameAnomaly`] was
/// judged on, plus the un-fused pulled-truth scalars so every record shows
/// whether the published frame already held the anomaly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameStamp {
    pub produced_at_ms: Option<u64>,
    pub rows: usize,
    pub agents: usize,
    pub processes: usize,
    pub pulled_rows: Option<usize>,
    pub pulled_panes_produced_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowPresenceGapEvidence {
    pub frame: FrameStamp,
    pub pulled_row_present: bool,
    pub pulled_pane_present: Option<bool>,
}

/// Active pane open/close events at record time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsSig {
    pub pane_closed: Vec<EventPaneSig>,
    pub pane_opened: Vec<EventPaneSig>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPaneSig {
    pub pane_id: String,
    pub sent_at_ms: u64,
}

/// One dashboard figure the frame observer keys. The wire shape and the
/// `identity` string are durable: records join on them across logs and Doctor
/// incidents. A key added later is its own `aggregate` tag and no existing
/// variant gains a field, because a build that predates the key skips a tag it
/// does not know but would read an unknown field as the older key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "aggregate", rename_all = "snake_case")]
pub enum AggregateKey {
    CockpitTally,
    WorkspaceTally,
    /// The trailing-year spend of one login.
    ProviderSpend {
        #[serde(alias = "kind", deserialize_with = "deserialize_aggregate_login")]
        login: crate::ids::LoginKey,
    },
    ProviderSpendPeriod {
        login: crate::ids::LoginKey,
        period: SpendPeriod,
    },
    /// The used % of one rate-limit window.
    ProviderMana {
        #[serde(alias = "kind", deserialize_with = "deserialize_aggregate_login")]
        login: crate::ids::LoginKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope_id: Option<String>,
        duration_mins: Option<u32>,
    },
    ProviderManaField {
        login: crate::ids::LoginKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope_id: Option<String>,
        duration_mins: Option<u32>,
        field: WindowField,
    },
    ProviderField {
        login: crate::ids::LoginKey,
        field: PanelField,
    },
}

/// A rendered spend window of a provider's tally other than the trailing
/// year, which [`AggregateKey::ProviderSpend`] keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendPeriod {
    Headline,
    Week,
    Month,
}

impl SpendPeriod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Headline => "headline",
            Self::Week => "week",
            Self::Month => "month",
        }
    }
}

/// A reading of one rate-limit window other than its used %, which
/// [`AggregateKey::ProviderMana`] keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowField {
    ResetsAt,
    Lifted,
}

impl WindowField {
    fn as_str(self) -> &'static str {
        match self {
            Self::ResetsAt => "resets_at",
            Self::Lifted => "lifted",
        }
    }
}

/// A provider panel value outside its spend tally and its windows. A
/// composite field's value is one string covering everything the panel
/// renders from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelField {
    Version,
    Plan,
    Metered,
    RemoteControl,
    DayBudget,
    MonthBudget,
    ExtraCredits,
    ResetCredits,
    Balance,
    RedeemForecast,
}

impl PanelField {
    fn as_str(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Plan => "plan",
            Self::Metered => "metered",
            Self::RemoteControl => "remote_control",
            Self::DayBudget => "day_budget",
            Self::MonthBudget => "month_budget",
            Self::ExtraCredits => "extra_credits",
            Self::ResetCredits => "reset_credits",
            Self::Balance => "balance",
            Self::RedeemForecast => "redeem_forecast",
        }
    }
}

fn deserialize_aggregate_login<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<crate::ids::LoginKey, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Login {
        Current(crate::ids::LoginKey),
        Legacy(AgentKind),
    }
    Ok(match Login::deserialize(deserializer)? {
        Login::Current(login) => login,
        Login::Legacy(kind) => crate::ids::LoginKey::default_for(kind),
    })
}

impl AggregateKey {
    pub(crate) fn identity(&self) -> String {
        match self {
            Self::CockpitTally => "cockpit_tally".to_owned(),
            Self::WorkspaceTally => "workspace_tally".to_owned(),
            Self::ProviderSpend { login } => format!("provider_spend:{login}"),
            Self::ProviderSpendPeriod { login, period } => {
                format!("provider_spend:{login}:{}", period.as_str())
            }
            Self::ProviderMana {
                login,
                scope_id,
                duration_mins,
            } => mana_identity(login, scope_id.as_deref(), *duration_mins),
            Self::ProviderManaField {
                login,
                scope_id,
                duration_mins,
                field,
            } => format!(
                "{}:{}",
                mana_identity(login, scope_id.as_deref(), *duration_mins),
                field.as_str()
            ),
            Self::ProviderField { login, field } => {
                format!("provider_field:{login}:{}", field.as_str())
            }
        }
    }

    /// True for monetary spend tallies, whose trailing-year figure never
    /// drops to zero in place. Provider mana windows roll to zero normally.
    pub(crate) fn is_spend_tally(&self) -> bool {
        matches!(
            self,
            Self::CockpitTally | Self::WorkspaceTally | Self::ProviderSpend { .. }
        )
    }
}

fn mana_identity(
    login: &crate::ids::LoginKey,
    scope_id: Option<&str>,
    duration_mins: Option<u32>,
) -> String {
    if let Some(scope_id) = scope_id {
        return format!("provider_mana:{login}:scope:{scope_id}");
    }
    let duration = duration_mins
        .map(|mins| mins.to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    format!("provider_mana:{login}:{duration}")
}

/// Why a clicked card moved between paints, in detector priority order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickedRowDisplacementCause {
    NoRoomClamp,
    HoldExpired,
    BannerToggled,
    SelectionChanged,
    HeightAboveChanged,
}

impl ClickedRowDisplacementCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoRoomClamp => "no_room_clamp",
            Self::HoldExpired => "hold_expired",
            Self::BannerToggled => "banner_toggled",
            Self::SelectionChanged => "selection_changed",
            Self::HeightAboveChanged => "height_above_changed",
        }
    }
}

/// What the stream or painted-geometry observer judged anomalous; stream
/// detectors live in [`crate::sidebar::observe`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "detector", rename_all = "snake_case")]
pub enum AnomalyKind {
    ClickedRowDisplaced {
        row_id: String,
        from_y: isize,
        to_y: Option<isize>,
        dt_ms: u64,
        cause: ClickedRowDisplacementCause,
    },
    RosterFlap {
        rows_before: usize,
        empty_at_ms: u64,
        restored_at_ms: u64,
        rows_after: usize,
    },
    RowPresenceFlap {
        row_id: String,
        pane_id: Option<String>,
        gone_at_ms: u64,
        back_at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_evidence: Option<RowPresenceGapEvidence>,
    },
    ShortLivedRow {
        row_id: String,
        pane_id: Option<String>,
        group_key: String,
        born_at_ms: u64,
        gone_at_ms: u64,
    },
    ValueOscillation {
        row_id: String,
        field: WatchedField,
        from: String,
        via: String,
        span_ms: u64,
    },
    AggregateOscillation {
        aggregate: AggregateKey,
        from: String,
        via: String,
        back: String,
        span_ms: u64,
        pulled_via: Option<String>,
    },
    AggregateReset {
        aggregate: AggregateKey,
        from: String,
        pulled: Option<String>,
    },
    /// A figure that only moves forward stepped back. `pulled` is the pulled
    /// figure at the step, absent when the pull had none.
    AggregateBackstep {
        aggregate: AggregateKey,
        from: String,
        to: String,
        pulled: Option<String>,
    },
    OrderFlap {
        group_key: String,
        order: Vec<String>,
        via_order: Vec<String>,
        span_ms: u64,
    },
    StatusChurn {
        row_id: String,
        transitions: usize,
        window_ms: u64,
    },
    DuplicateRowId {
        row_id: String,
        count: usize,
    },
    DuplicatePaneRows {
        pane_id: String,
        row_ids: Vec<String>,
    },
    StatusCountMismatch {
        group_key: String,
        declared: Vec<StatusCountSig>,
        tallied: Vec<StatusCountSig>,
    },
    SubagentTopLevelLeak {
        agent_id: String,
    },
    SubagentDoubleRender {
        id: String,
    },
    FramelessRows {
        rows: Vec<String>,
    },
    CardsExceedPanes {
        rows: usize,
        frame_panes: usize,
        frame_produced_at_ms: u64,
    },
    RowPaneMissingFromFrame {
        row_id: String,
        pane_id: String,
        frame_produced_at_ms: u64,
    },
    DeadPid {
        row_id: String,
        pid: u32,
        reason: String,
    },
    AgentCardWithoutProcess {
        row_id: String,
        pane_id: Option<String>,
        pid: u32,
        kind: String,
    },
}

impl AnomalyKind {
    pub(crate) fn key(&self) -> &'static str {
        match self {
            Self::ClickedRowDisplaced { .. } => "clicked_row_displaced",
            Self::RosterFlap { .. } => "roster_flap",
            Self::RowPresenceFlap { .. } => "row_presence_flap",
            Self::ShortLivedRow { .. } => "short_lived_row",
            Self::ValueOscillation { .. } => "value_oscillation",
            Self::AggregateOscillation { .. } => "aggregate_oscillation",
            Self::AggregateReset { .. } => "aggregate_reset",
            Self::AggregateBackstep { .. } => "aggregate_backstep",
            Self::OrderFlap { .. } => "order_flap",
            Self::StatusChurn { .. } => "status_churn",
            Self::DuplicateRowId { .. } => "duplicate_row_id",
            Self::DuplicatePaneRows { .. } => "duplicate_pane_rows",
            Self::StatusCountMismatch { .. } => "status_count_mismatch",
            Self::SubagentTopLevelLeak { .. } => "subagent_top_level_leak",
            Self::SubagentDoubleRender { .. } => "subagent_double_render",
            Self::FramelessRows { .. } => "frameless_rows",
            Self::CardsExceedPanes { .. } => "cards_exceed_panes",
            Self::RowPaneMissingFromFrame { .. } => "row_pane_missing_from_frame",
            Self::DeadPid { .. } => "dead_pid",
            Self::AgentCardWithoutProcess { .. } => "agent_card_without_process",
        }
    }

    /// The row/pane/group identity an anomaly is about. It composes
    /// [`DiagEvent::identity_key`], which the sink rate limit and Doctor's
    /// incident fold both key on; detectors with whole-frame scope have no
    /// subject.
    fn subject(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::ClickedRowDisplaced { row_id, cause, .. } => {
                Some(Cow::Owned(format!("{row_id}:{}", cause.as_str())))
            }
            Self::RowPresenceFlap { row_id, .. }
            | Self::ShortLivedRow { row_id, .. }
            | Self::ValueOscillation { row_id, .. }
            | Self::StatusChurn { row_id, .. }
            | Self::DuplicateRowId { row_id, .. }
            | Self::RowPaneMissingFromFrame { row_id, .. }
            | Self::DeadPid { row_id, .. }
            | Self::AgentCardWithoutProcess { row_id, .. } => Some(Cow::Borrowed(row_id)),
            Self::DuplicatePaneRows { pane_id, .. } => Some(Cow::Borrowed(pane_id)),
            Self::StatusCountMismatch { group_key, .. } | Self::OrderFlap { group_key, .. } => {
                Some(Cow::Borrowed(group_key))
            }
            Self::SubagentTopLevelLeak { agent_id } => Some(Cow::Borrowed(agent_id)),
            Self::SubagentDoubleRender { id } => Some(Cow::Borrowed(id)),
            Self::AggregateOscillation { aggregate, .. }
            | Self::AggregateReset { aggregate, .. }
            | Self::AggregateBackstep { aggregate, .. } => Some(Cow::Owned(aggregate.identity())),
            Self::RosterFlap { .. }
            | Self::FramelessRows { .. }
            | Self::CardsExceedPanes { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests;
