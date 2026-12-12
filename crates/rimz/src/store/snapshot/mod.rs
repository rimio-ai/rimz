//! Reduced workspace snapshot. The sidebar consumes this via
//! `rimz sidebar snapshot --json`; correctness lives in the event log this is
//! derived from.
//!
//! The pipeline reads bottom-up: `fold` resumes the event-log rollup,
//! `project` reduces lifecycle events into agent state, `panes` binds
//! agents to live panes, `process` classifies non-agent commands, `view`
//! assembles the renderer contract through its live/group/provider submodules,
//! and `assemble` owns the read entry points and the persisted-snapshot fast
//! path.

mod assemble;
mod fold;
mod panes;
mod process;
mod project;
mod row;
#[cfg(test)]
mod testkit;
mod view;

use std::io;
use std::path::PathBuf;

use crate::disk::atomic;
use crate::store::event_log::EventLogErr;

pub(crate) use assemble::{build_audit_with_cursor, build_from};
pub(super) use assemble::{build_from_rollup, rebuild};
pub use assemble::{build_with_cursor, read_fresh_latest};
pub(super) use fold::AgentRollup;
pub(super) use fold::PendingRollup;
pub(super) use fold::lifecycle_follow_seed;
pub use fold::lifecycle_log_generation;
#[cfg(feature = "testkit")]
pub(crate) use fold::testkit as fold_testkit;
pub(crate) use fold::testkit::count_rows_materialized;
pub use fold::{ResumeOutcome, RollupCursor};
pub(super) use fold::{
    advance_log_generation, catch_up_rollup, catch_up_with_pending, prune_carryover,
    stage_carryover_for_rotation,
};
pub use panes::SidebarOwnView;
pub use panes::{
    HookPaneRecoveryCandidate, HookPaneRecoveryContext, HookPaneRecoveryMethod,
    HookPaneRecoveryPhase, HookPaneRecoverySelection,
};
pub(crate) use panes::{
    LazyAgentPairingDiagnostic, LazyAgentPairingResult, compute_lazy_agent_pairings,
};
/// Pane binding calls this classifier directly; the re-export exists for the
/// sidebar's pane-field fixtures.
#[cfg(test)]
pub(crate) use process::pane_agent_kind;
pub(crate) use process::{pane_worktree_path, process_is_active};
pub(super) use project::{
    adopts_root, compaction_retires_usage, observation_stale_at, observation_stale_on, parent_after,
};
pub use row::{
    AgentCard, BookingBand, BookingBlocker, BookingFire, BookingLive, BookingPr, BookingSibling,
    BookingStage, BookingStarts, BookingState, BookingWait, CacheClock, CardDescription,
    CardScript, LaunchedVerdict, PaneAgent, ProcessCard, ProcessState, RowCallSplit, RowCard,
    SiblingState, SidebarAwaitedAgent, SidebarBooking, SidebarLaunched, SidebarRow,
    SidebarSubAgent, SubAgentTokens,
};
pub(crate) use view::sort_windows;
pub use view::{
    AgentWorktreeGroup, HookDrainLag, HookDrainerOutage, HookDrainerOutageAgent, InboxKey,
    InboxTier, NeedsYou, NeedsYouAsk, SkippedSettings, WaitClock, agent_idle_since, card_status,
    find_agent, group_live_agents_by_worktree, inbox_key, needs_you,
};
pub(crate) use view::{
    BalanceBar, BalanceBarKind, CreditDisplay, ProviderBar, ProviderBudget, WindowReading,
};
pub use view::{
    DailyBudgetView, PipelinePosition, PrStack, PresenceSample, ProviderPlan, RedeemForecast,
    RemoteControlBadge, RuntimeReapInputs, SNAPSHOT_VERSION, SidebarCohortEffort, SidebarInactive,
    SidebarLinkFreshness, SidebarLinkHealth, SidebarPipeline, SidebarPlace, SidebarPresence,
    SidebarProviderPanel, SidebarSeatEffort, SidebarSnapshot, SidebarStallItem, SidebarStallPhase,
    SidebarStallResource, SidebarStatusCount, SidebarUnitKey, SidebarUpload, SidebarWorkflow,
    SidebarWorkflowStep, SidebarWorktreeGroup, SidebarWorktreeKind, StackPr, ThrottleNotice,
    TruthNotice, UnitStatus, WorktreeCi, WorktreeMarker, WorktreePrQueue, WorktreePrState,
    WorktreeTrunkSync, lead_unread_row,
};
pub(crate) use view::{HeldRank, group_partition};
pub(crate) use view::{actionable_unread_count, triage_key};

#[derive(Debug, thiserror::Error)]
pub enum SnapshotErr {
    #[error(transparent)]
    EventLog(#[from] EventLogErr),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("json parse error on {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

pub type Result<T> = std::result::Result<T, SnapshotErr>;
