use super::panel::{kv, two_column};
use super::*;
use std::collections::{BTreeMap, HashMap};

use rimz::agents::spending::quota::QuotaWindowReset;
use rimz::harness::assist_log::{
    self, Assist, AssistRecord, AutoApproveOutcome, StallInterruptOutcome,
};
use rimz::harness::auto_redeem::RedeemReason;
use rimz::ids::{AgentKind, AgentSessionId};
use rimz::store::event::SessionDeathCause;
use rimz::store::message::AutoCompact;
use rimz::theme::fmt::group_thousands;

#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct AssistStats {
    pub(super) window: String,
    pub(super) rollup: AssistRollup,
    pub(super) events: Vec<AssistEvent>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(super) struct AssistRollup {
    #[serde(skip_serializing_if = "is_zero")]
    pub(super) workflow_starts: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub(super) workflow_steps: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub(super) workflow_ends: usize,
    pub(super) port_forwards: usize,
    pub(super) link_opens: usize,
    pub(super) empty_dir_grants: usize,
    pub(super) untrusted_cwd_fallbacks: usize,
    pub(super) molts: usize,
    pub(super) stall_notices: usize,
    pub(super) stall_nudges: usize,
    pub(super) stall_interrupts: usize,
    pub(super) auto_approvals: usize,
    pub(super) resident_launches: usize,
    pub(super) judge_declines: usize,
    pub(super) model_aliases: usize,
    pub(super) tier_fallbacks: usize,
    pub(super) middleware_changes: usize,
    pub(super) redeems: usize,
    pub(super) resets: usize,
    pub(super) manual_redeems: usize,
    pub(super) manual_resets: usize,
    pub(super) resumes: usize,
    pub(super) recovered_secs: u64,
    pub(super) compacts: usize,
    pub(super) soft_compacts: usize,
    pub(super) keepalives: usize,
    pub(super) idle_stops: usize,
    pub(super) idle_stop_withdrawals: usize,
    pub(super) hibernations: usize,
    pub(super) hibernate_reclaimed_bytes: u64,
    pub(super) hibernate_holds: BTreeMap<String, String>,
    pub(super) wake_recoveries: usize,
    pub(super) launch_retries: usize,
    pub(super) restores: usize,
    pub(super) restored_sessions: usize,
    pub(super) sweeps: usize,
    pub(super) spend_rebuilds: usize,
    pub(super) tmp_evictions: usize,
    pub(super) reclaimed_bytes: u64,
    /// Attempts that were held or failed, keyed by the count they would have joined.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) held: BTreeMap<&'static str, usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case", tag = "assist")]
pub(super) enum AssistEvent {
    UntrustedCwdFallback {
        at: Timestamp,
        kind: AgentKind,
        login: rimz::ids::LoginKey,
        target: std::path::PathBuf,
        cwd: std::path::PathBuf,
        #[serde(skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    SpendRebuild {
        at: Timestamp,
        days: Vec<jiff::civil::Date>,
        files: usize,
        rebuilt: Vec<rimz::agents::spending::RebuiltDay>,
        kept: Vec<rimz::agents::spending::KeptDay>,
    },
    EmptyDirGrant {
        at: Timestamp,
        kind: AgentKind,
        login: rimz::ids::LoginKey,
        key: std::path::PathBuf,
        path: std::path::PathBuf,
        #[serde(skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    PortForward {
        at: Timestamp,
        host: String,
        remote: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        local: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    LinkOpen {
        at: Timestamp,
        host: String,
        scheme: String,
        url_host: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    WorkflowStart {
        at: Timestamp,
        run: rimz::ids::WorkflowRunId,
        workflow: String,
        task: Option<String>,
        checkout: std::path::PathBuf,
        prompt: bool,
    },
    WorkflowStep {
        at: Timestamp,
        run: rimz::ids::WorkflowRunId,
        workflow: String,
        step: String,
        visit: u64,
        seq: u64,
        handle: Option<String>,
        run_id: Option<rimz::ids::RunId>,
    },
    WorkflowEnd {
        at: Timestamp,
        run: rimz::ids::WorkflowRunId,
        workflow: String,
        state: String,
    },
    Molt {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        successor_kind: AgentKind,
        successor_id: AgentSessionId,
        successor_label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        generation: Option<u8>,
    },
    JudgeDecline {
        at: Timestamp,
        task: String,
        checkout: std::path::PathBuf,
        profile: String,
        kind: AgentKind,
        reason: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
    },
    StallNotice {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        parent: String,
        silent_secs: u64,
        message_id: String,
        delivered: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StallNudge {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        team: String,
        stage: String,
        quiet_secs: u64,
        message_id: String,
        delivered: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StallInterrupt {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        silent_secs: u64,
        message_id: String,
        outcome: StallInterruptOutcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    AutoApprove {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        ask_id: rimz::ids::AskId,
        waited_secs: u64,
        outcome: AutoApproveOutcome,
    },
    ResidentLaunch {
        at: Timestamp,
        task: String,
        checkout: std::path::PathBuf,
        #[serde(skip_serializing_if = "Option::is_none")]
        condition: Option<rimz::harness::when::ConditionEvidence>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        stopped: Vec<String>,
        handles: Vec<String>,
    },
    ModelAlias {
        at: Timestamp,
        kind: AgentKind,
        login: rimz::ids::LoginKey,
        alias: String,
        from: String,
        to: String,
    },
    TierFallback {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        profile: String,
        #[serde(flatten)]
        stamp: rimz::agents::TierStamp,
    },
    MiddlewareChange {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        profile: String,
        changes: Vec<rimz::agents::MiddlewareFieldChange>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
    },
    #[serde(rename = "auto_redeem")]
    Redeem {
        at: Timestamp,
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        login: Option<rimz::ids::LoginName>,
        reason: RedeemReason,
        request_id: String,
        credits: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        soonest_expiry: Option<Timestamp>,
        #[serde(skip_serializing_if = "Option::is_none")]
        natural_reset: Option<Timestamp>,
        #[serde(skip_serializing_if = "Option::is_none")]
        outcome: Option<String>,
        windows_reset: bool,
        window_resets: Vec<QuotaWindowReset>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    #[serde(rename = "auto_continue")]
    Continue {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        park: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        parked_since: Option<Timestamp>,
        delivered: bool,
        message_id: String,
    },
    #[serde(rename = "auto_compact")]
    Compact {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        threshold: AutoCompact,
        #[serde(skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        message_id: String,
    },
    SoftCompact {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        threshold: AutoCompact,
        #[serde(skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rung: Option<u8>,
        delivered: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    CeilingCompact {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        threshold: AutoCompact,
        #[serde(skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        message_id: String,
        delivered: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    CacheKeepalive {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        idle_secs: u64,
        waits: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        horizon_secs: Option<u64>,
        message_id: String,
        delivered: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        capped: bool,
        forced: bool,
    },
    #[serde(rename = "idle_compact")]
    IdleCompact {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        idle_secs: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        idle_after_secs: Option<u64>,
        occupied_tokens: u64,
        message_id: String,
        delivered: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    IdleStop {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        idle_secs: u64,
        idle_after_secs: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        requested_by: Option<String>,
        stopped: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    IdleStopWithdrawn {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        idle_after_secs: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        requested_by: Option<String>,
        requested_at: Timestamp,
    },
    Hibernate {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        idle_secs: u64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        legacy_stage: bool,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        hibernated: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reclaimed_bytes: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        hold: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    WakeRecovery {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        refusals: u32,
    },
    LaunchRetry {
        at: Timestamp,
        kind: AgentKind,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        run_id: Option<rimz::RunId>,
        attempt: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        startup_ms: u64,
        relaunched: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    FlipCompact {
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        role: String,
        threshold: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        to: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        delivered: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    #[serde(rename = "auto_resume")]
    Resume {
        at: Timestamp,
        workspace_id: rimz::ids::WorkspaceId,
        session_name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cause: Option<SessionDeathCause>,
        recovered: usize,
        labels: Vec<String>,
    },
    TmpEvict {
        at: Timestamp,
        workspace_id: rimz::ids::WorkspaceId,
        handle: String,
        reclaimed_bytes: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        ended_at: Option<Timestamp>,
        free_bytes_after: u64,
        floor_bytes: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    #[serde(rename = "auto_gc")]
    Gc {
        at: Timestamp,
        workspace_id: rimz::ids::WorkspaceId,
        scope: rimz::harness::auto_gc::GcScope,
        older_than_secs: u64,
        reclaimed_bytes: u64,
        worktrees_removed: usize,
        workspaces_pruned: usize,
        files_removed: usize,
        messages_archived: usize,
        problems: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

#[derive(PartialEq, Eq)]
enum AssistOutcome {
    TookEffect,
    Held,
    Unchanged,
}

impl AssistStats {
    pub(super) fn load(state_root: &Path, window: Window, now: Timestamp, timezone: &str) -> Self {
        let since = window.assist_since(now, timezone);
        Self::from_records(window.assist_label(), assist_log::recent(state_root, since))
    }

    pub(super) fn from_records(window: impl Into<String>, records: Vec<AssistRecord>) -> Self {
        let mut events = records
            .into_iter()
            .map(AssistEvent::from_record)
            .collect::<Vec<_>>();
        events.sort_by_key(AssistEvent::at);
        events.reverse();

        let rollup = AssistRollup::from_newest_first(&events);
        Self {
            window: window.into(),
            rollup,
            events,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub(super) fn timeline(&self, limit: usize, all: bool) -> (Vec<&AssistEvent>, usize) {
        let mut events: Vec<_> = self
            .events
            .iter()
            .filter(|event| all || event.outcome() == AssistOutcome::TookEffect)
            .collect();
        let shown = if limit == 0 {
            events.len()
        } else {
            limit.min(events.len())
        };
        let older = events.len() - shown;
        events.truncate(shown);
        (events, older)
    }
}

impl AssistRollup {
    pub(super) fn from_newest_first<'a>(events: impl IntoIterator<Item = &'a AssistEvent>) -> Self {
        let mut rollup = Self::default();
        for event in events {
            if let AssistEvent::Hibernate {
                kind,
                agent_id,
                hold: Some(hold),
                ..
            } = event
            {
                rollup
                    .hibernate_holds
                    .entry(format!("{kind}/{agent_id}"))
                    .or_insert_with(|| hold.clone());
            }
            match event.outcome() {
                AssistOutcome::TookEffect => {}
                AssistOutcome::Held => {
                    *rollup.held.entry(event.count_key()).or_default() += 1;
                    continue;
                }
                AssistOutcome::Unchanged => continue,
            }
            match event {
                AssistEvent::SpendRebuild { .. } => rollup.spend_rebuilds += 1,
                AssistEvent::EmptyDirGrant { .. } => rollup.empty_dir_grants += 1,
                AssistEvent::UntrustedCwdFallback { .. } => rollup.untrusted_cwd_fallbacks += 1,
                AssistEvent::PortForward { .. } => rollup.port_forwards += 1,
                AssistEvent::LinkOpen { .. } => rollup.link_opens += 1,
                AssistEvent::WorkflowStart { .. } => rollup.workflow_starts += 1,
                AssistEvent::WorkflowStep { .. } => rollup.workflow_steps += 1,
                AssistEvent::WorkflowEnd { .. } => rollup.workflow_ends += 1,
                AssistEvent::Molt { .. } => rollup.molts += 1,
                AssistEvent::ResidentLaunch { .. } => rollup.resident_launches += 1,
                AssistEvent::JudgeDecline { .. } => rollup.judge_declines += 1,
                AssistEvent::ModelAlias { .. } => rollup.model_aliases += 1,
                AssistEvent::TierFallback { .. } => rollup.tier_fallbacks += 1,
                AssistEvent::MiddlewareChange { .. } => rollup.middleware_changes += 1,
                AssistEvent::Redeem {
                    outcome, reason, ..
                } => {
                    rollup.redeems += 1;
                    rollup.resets += usize::from(outcome.as_deref() == Some("reset"));
                    if *reason == RedeemReason::Manual {
                        rollup.manual_redeems += 1;
                        rollup.manual_resets += usize::from(outcome.as_deref() == Some("reset"));
                    }
                }
                AssistEvent::Continue {
                    at, parked_since, ..
                } => {
                    rollup.resumes += 1;
                    rollup.recovered_secs += recovered_secs(*parked_since, *at);
                }
                AssistEvent::StallNotice { .. } => rollup.stall_notices += 1,
                AssistEvent::StallNudge { .. } => rollup.stall_nudges += 1,
                AssistEvent::StallInterrupt { .. } => rollup.stall_interrupts += 1,
                AssistEvent::AutoApprove { .. } => rollup.auto_approvals += 1,
                AssistEvent::Compact { .. } | AssistEvent::CeilingCompact { .. } => {
                    rollup.compacts += 1
                }
                AssistEvent::SoftCompact { .. } => rollup.soft_compacts += 1,
                AssistEvent::CacheKeepalive { .. } => rollup.keepalives += 1,
                AssistEvent::IdleStop { .. } => rollup.idle_stops += 1,
                AssistEvent::IdleStopWithdrawn { .. } => rollup.idle_stop_withdrawals += 1,
                AssistEvent::Hibernate {
                    reclaimed_bytes, ..
                } => {
                    rollup.hibernations += 1;
                    rollup.hibernate_reclaimed_bytes += reclaimed_bytes.unwrap_or(0);
                }
                AssistEvent::WakeRecovery { .. } => rollup.wake_recoveries += 1,
                AssistEvent::LaunchRetry { .. } => rollup.launch_retries += 1,
                AssistEvent::IdleCompact { .. } | AssistEvent::FlipCompact { .. } => {
                    rollup.compacts += 1
                }
                AssistEvent::Resume { recovered, .. } => {
                    rollup.restores += 1;
                    rollup.restored_sessions += recovered;
                }
                AssistEvent::TmpEvict {
                    reclaimed_bytes, ..
                } => {
                    rollup.tmp_evictions += 1;
                    rollup.reclaimed_bytes += reclaimed_bytes;
                }
                AssistEvent::Gc {
                    reclaimed_bytes, ..
                } => {
                    rollup.sweeps += 1;
                    rollup.reclaimed_bytes += reclaimed_bytes;
                }
            }
        }
        rollup
    }
}

impl AssistEvent {
    fn outcome(&self) -> AssistOutcome {
        let effective = match self {
            // A queued notice took effect; only an error means it failed.
            Self::StallNotice { error, .. } | Self::StallNudge { error, .. } => error.is_none(),
            Self::StallInterrupt { outcome, error, .. } => {
                !matches!(outcome, StallInterruptOutcome::NotSent { .. }) && error.is_none()
            }
            Self::AutoApprove { outcome, .. } => {
                !matches!(outcome, AutoApproveOutcome::Failed { .. })
            }
            Self::Continue { delivered, .. }
            | Self::CacheKeepalive { delivered, .. }
            | Self::IdleCompact { delivered, .. }
            | Self::SoftCompact { delivered, .. }
            | Self::CeilingCompact { delivered, .. }
            | Self::FlipCompact { delivered, .. } => *delivered,
            Self::IdleStop { stopped, .. } => *stopped,
            Self::Hibernate {
                legacy_stage,
                hibernated,
                reclaimed_bytes,
                ..
            } => {
                return match (legacy_stage, hibernated, reclaimed_bytes) {
                    (_, true, _) => AssistOutcome::TookEffect,
                    (false, false, None) => AssistOutcome::Held,
                    (true, false, _) | (false, false, Some(_)) => AssistOutcome::Unchanged,
                };
            }
            Self::LaunchRetry { relaunched, .. } => *relaunched,
            // A stamp write fails after the reset, so an error does not undo it.
            Self::Redeem { windows_reset, .. } => *windows_reset,
            Self::Gc { error, .. }
            | Self::TmpEvict { error, .. }
            | Self::PortForward { error, .. }
            | Self::LinkOpen { error, .. } => error.is_none(),
            Self::Molt { .. }
            | Self::WakeRecovery { .. }
            | Self::SpendRebuild { .. }
            | Self::IdleStopWithdrawn { .. }
            | Self::WorkflowStart { .. }
            | Self::WorkflowStep { .. }
            | Self::WorkflowEnd { .. }
            | Self::JudgeDecline { .. }
            | Self::ResidentLaunch { .. }
            | Self::ModelAlias { .. }
            | Self::EmptyDirGrant { .. }
            | Self::UntrustedCwdFallback { .. }
            | Self::TierFallback { .. }
            | Self::MiddlewareChange { .. }
            | Self::Compact { .. }
            | Self::Resume { .. } => true,
        };
        if effective {
            AssistOutcome::TookEffect
        } else {
            AssistOutcome::Held
        }
    }

    /// The `AssistRollup` field this event counts toward, named as it serializes.
    fn count_key(&self) -> &'static str {
        match self {
            Self::SpendRebuild { .. } => "spend_rebuilds",
            Self::PortForward { .. } => "port_forwards",
            Self::LinkOpen { .. } => "link_opens",
            Self::EmptyDirGrant { .. } => "empty_dir_grants",
            Self::UntrustedCwdFallback { .. } => "untrusted_cwd_fallbacks",
            Self::WorkflowStart { .. } => "workflow_starts",
            Self::WorkflowStep { .. } => "workflow_steps",
            Self::WorkflowEnd { .. } => "workflow_ends",
            Self::Molt { .. } => "molts",
            Self::JudgeDecline { .. } => "judge_declines",
            Self::StallNotice { .. } => "stall_notices",
            Self::StallNudge { .. } => "stall_nudges",
            Self::StallInterrupt { .. } => "stall_interrupts",
            Self::AutoApprove { .. } => "auto_approvals",
            Self::ResidentLaunch { .. } => "resident_launches",
            Self::ModelAlias { .. } => "model_aliases",
            Self::TierFallback { .. } => "tier_fallbacks",
            Self::MiddlewareChange { .. } => "middleware_changes",
            Self::Redeem {
                reason: RedeemReason::Manual,
                ..
            } => "manual_redeems",
            Self::Redeem { .. } => "redeems",
            Self::Continue { .. } => "resumes",
            Self::SoftCompact { .. } => "soft_compacts",
            Self::Compact { .. }
            | Self::CeilingCompact { .. }
            | Self::IdleCompact { .. }
            | Self::FlipCompact { .. } => "compacts",
            Self::CacheKeepalive { .. } => "keepalives",
            Self::IdleStop { .. } => "idle_stops",
            Self::IdleStopWithdrawn { .. } => "idle_stop_withdrawals",
            Self::Hibernate { .. } => "hibernations",
            Self::WakeRecovery { .. } => "wake_recoveries",
            Self::LaunchRetry { .. } => "launch_retries",
            Self::Resume { .. } => "restores",
            Self::Gc { .. } => "sweeps",
            Self::TmpEvict { .. } => "tmp_evictions",
        }
    }

    pub(super) fn from_record(record: AssistRecord) -> Self {
        match record.assist {
            Assist::UntrustedCwdFallback {
                kind,
                login,
                target,
                cwd,
                profile,
            } => Self::UntrustedCwdFallback {
                at: record.at,
                kind,
                login,
                target,
                cwd,
                profile,
            },
            Assist::SpendRebuild {
                days,
                files,
                rebuilt,
                kept,
            } => Self::SpendRebuild {
                at: record.at,
                days,
                files,
                rebuilt,
                kept,
            },
            Assist::EmptyDirGrant {
                kind,
                login,
                key,
                path,
                profile,
            } => Self::EmptyDirGrant {
                at: record.at,
                kind,
                login,
                key,
                path,
                profile,
            },
            Assist::PortForward {
                host,
                remote,
                local,
                error,
            } => Self::PortForward {
                at: record.at,
                host,
                remote,
                local,
                error,
            },
            Assist::LinkOpen {
                host,
                scheme,
                url_host,
                error,
            } => Self::LinkOpen {
                at: record.at,
                host,
                scheme,
                url_host,
                error,
            },
            Assist::WorkflowStart {
                run,
                workflow,
                task,
                checkout,
                prompt,
            } => Self::WorkflowStart {
                at: record.at,
                run,
                workflow,
                task,
                checkout,
                prompt,
            },
            Assist::WorkflowStep {
                run,
                workflow,
                step,
                visit,
                seq,
                handle,
                run_id,
            } => Self::WorkflowStep {
                at: record.at,
                run,
                workflow,
                step,
                visit,
                seq,
                handle,
                run_id,
            },
            Assist::WorkflowEnd {
                run,
                workflow,
                state,
            } => Self::WorkflowEnd {
                at: record.at,
                run,
                workflow,
                state,
            },
            Assist::Molt {
                kind,
                agent_id,
                label,
                successor_kind,
                successor_id,
                successor_label,
                generation,
            } => Self::Molt {
                at: record.at,
                kind,
                agent_id,
                label,
                successor_kind,
                successor_id,
                successor_label,
                generation,
            },
            Assist::JudgeDecline {
                task,
                checkout,
                profile,
                kind,
                reason,
                cost_usd,
            } => Self::JudgeDecline {
                at: record.at,
                task,
                checkout,
                profile,
                kind,
                reason,
                cost_usd,
            },
            Assist::StallNotice {
                kind,
                agent_id,
                label,
                parent,
                silent_secs,
                message_id,
                delivered,
                error,
            } => Self::StallNotice {
                at: record.at,
                kind,
                agent_id,
                label,
                parent,
                silent_secs,
                message_id,
                delivered,
                error,
            },
            Assist::StallNudge {
                kind,
                agent_id,
                label,
                team,
                stage,
                quiet_secs,
                message_id,
                delivered,
                error,
            } => Self::StallNudge {
                at: record.at,
                kind,
                agent_id,
                label,
                team,
                stage,
                quiet_secs,
                message_id,
                delivered,
                error,
            },
            Assist::StallInterrupt {
                kind,
                agent_id,
                label,
                silent_secs,
                message_id,
                outcome,
                error,
            } => Self::StallInterrupt {
                at: record.at,
                kind,
                agent_id,
                label,
                silent_secs,
                message_id,
                outcome,
                error,
            },
            Assist::AutoApprove {
                kind,
                agent_id,
                label,
                ask_id,
                waited_secs,
                outcome,
            } => Self::AutoApprove {
                at: record.at,
                kind,
                agent_id,
                label,
                ask_id,
                waited_secs,
                outcome,
            },
            Assist::ResidentLaunch {
                task,
                checkout,
                condition,
                stopped,
                handles,
            } => Self::ResidentLaunch {
                at: record.at,
                task,
                checkout,
                condition,
                stopped,
                handles,
            },
            Assist::ModelAlias {
                kind,
                login,
                alias,
                from,
                to,
            } => Self::ModelAlias {
                at: record.at,
                kind,
                login,
                alias,
                from,
                to,
            },
            Assist::TierFallback {
                kind,
                agent_id,
                label,
                profile,
                tier,
                model,
                skipped,
                unbuildable,
            } => Self::TierFallback {
                at: record.at,
                kind,
                agent_id,
                label,
                profile,
                stamp: rimz::agents::TierStamp {
                    tier,
                    model,
                    used_tier: None,
                    skipped,
                    unbuildable,
                },
            },
            Assist::MiddlewareChange {
                kind,
                agent_id,
                label,
                profile,
                changes,
                notes,
            } => Self::MiddlewareChange {
                at: record.at,
                kind,
                agent_id,
                label,
                profile,
                changes,
                notes,
            },
            Assist::AutoRedeem {
                kind,
                login,
                reason,
                request_id,
                credits,
                soonest_expiry,
                natural_reset,
                outcome,
                windows_reset,
                window_resets,
                error,
            } => Self::Redeem {
                at: record.at,
                kind,
                login,
                reason,
                request_id,
                credits,
                soonest_expiry,
                natural_reset,
                outcome,
                windows_reset,
                window_resets,
                error,
            },
            Assist::AutoContinue {
                kind,
                agent_id,
                label,
                park,
                parked_since,
                delivered,
                message_id,
            } => Self::Continue {
                at: record.at,
                kind,
                agent_id,
                label,
                park,
                parked_since,
                delivered,
                message_id,
            },
            Assist::AutoCompact {
                kind,
                agent_id,
                label,
                threshold,
                occupied_tokens,
                message_id,
            } => Self::Compact {
                at: record.at,
                kind,
                agent_id,
                label,
                threshold,
                occupied_tokens,
                message_id,
            },
            Assist::SoftCompact {
                kind,
                agent_id,
                label,
                threshold,
                occupied_tokens,
                message_id,
                rung,
                delivered,
                error,
            } => Self::SoftCompact {
                at: record.at,
                kind,
                agent_id,
                label,
                threshold,
                occupied_tokens,
                message_id,
                rung,
                delivered,
                error,
            },
            Assist::CeilingCompact {
                kind,
                agent_id,
                label,
                threshold,
                occupied_tokens,
                message_id,
                delivered,
                error,
            } => Self::CeilingCompact {
                at: record.at,
                kind,
                agent_id,
                label,
                threshold,
                occupied_tokens,
                message_id,
                delivered,
                error,
            },
            Assist::CacheKeepalive {
                kind,
                agent_id,
                label,
                idle_secs,
                waits,
                horizon_secs,
                message_id,
                delivered,
                error,
                capped,
                forced,
            } => Self::CacheKeepalive {
                at: record.at,
                kind,
                agent_id,
                label,
                idle_secs,
                waits,
                horizon_secs,
                message_id,
                delivered,
                error,
                capped,
                forced,
            },
            Assist::IdleStop {
                kind,
                agent_id,
                label,
                idle_secs,
                idle_after_secs,
                requested_by,
                stopped,
                error,
            } => Self::IdleStop {
                at: record.at,
                kind,
                agent_id,
                label,
                idle_secs,
                idle_after_secs,
                requested_by,
                stopped,
                error,
            },
            Assist::IdleStopWithdrawn {
                kind,
                agent_id,
                label,
                idle_after_secs,
                requested_by,
                requested_at,
            } => Self::IdleStopWithdrawn {
                at: record.at,
                kind,
                agent_id,
                label,
                idle_after_secs,
                requested_by,
                requested_at,
            },
            Assist::Hibernate {
                kind,
                agent_id,
                label,
                idle_secs,
                legacy_stage,
                hibernated,
                reclaimed_bytes,
                hold,
                error,
            } => Self::Hibernate {
                at: record.at,
                kind,
                agent_id,
                label,
                idle_secs,
                legacy_stage,
                hibernated,
                reclaimed_bytes,
                hold,
                error,
            },
            Assist::WakeRecovery {
                kind,
                agent_id,
                label,
                refusals,
            } => Self::WakeRecovery {
                at: record.at,
                kind,
                agent_id,
                label,
                refusals,
            },
            Assist::LaunchRetry {
                kind,
                label,
                run_id,
                attempt,
                exit_code,
                startup_ms,
                relaunched,
                error,
            } => Self::LaunchRetry {
                at: record.at,
                kind,
                label,
                run_id,
                attempt,
                exit_code,
                startup_ms,
                relaunched,
                error,
            },
            Assist::IdleCompact {
                kind,
                agent_id,
                label,
                idle_secs,
                idle_after_secs,
                occupied_tokens,
                message_id,
                delivered,
                error,
            } => Self::IdleCompact {
                at: record.at,
                kind,
                agent_id,
                label,
                idle_secs,
                idle_after_secs,
                occupied_tokens,
                message_id,
                delivered,
                error,
            },
            Assist::FlipCompact {
                kind,
                agent_id,
                role,
                threshold,
                from,
                to,
                occupied_tokens,
                message_id,
                delivered,
                error,
            } => Self::FlipCompact {
                at: record.at,
                kind,
                agent_id,
                role,
                threshold,
                from,
                to,
                occupied_tokens,
                message_id,
                delivered,
                error,
            },
            Assist::AutoResume {
                workspace_id,
                session_name,
                cause,
                recovered,
                labels,
            } => Self::Resume {
                at: record.at,
                workspace_id,
                session_name,
                cause,
                recovered,
                labels,
            },
            Assist::TmpEvict {
                workspace_id,
                handle,
                reclaimed_bytes,
                ended_at,
                free_bytes_after,
                floor_bytes,
                error,
            } => Self::TmpEvict {
                at: record.at,
                workspace_id,
                handle,
                reclaimed_bytes,
                ended_at,
                free_bytes_after,
                floor_bytes,
                error,
            },
            Assist::AutoGc {
                workspace_id,
                scope,
                older_than_secs,
                reclaimed_bytes,
                worktrees_removed,
                workspaces_pruned,
                files_removed,
                messages_archived,
                problems,
                error,
                ..
            } => Self::Gc {
                at: record.at,
                workspace_id,
                scope,
                older_than_secs,
                reclaimed_bytes,
                worktrees_removed,
                workspaces_pruned,
                files_removed,
                messages_archived,
                problems,
                error,
            },
        }
    }

    fn at(&self) -> Timestamp {
        match self {
            Self::PortForward { at, .. }
            | Self::LinkOpen { at, .. }
            | Self::SpendRebuild { at, .. }
            | Self::EmptyDirGrant { at, .. }
            | Self::UntrustedCwdFallback { at, .. }
            | Self::Molt { at, .. }
            | Self::WorkflowStart { at, .. }
            | Self::WorkflowStep { at, .. }
            | Self::WorkflowEnd { at, .. }
            | Self::StallNotice { at, .. }
            | Self::StallNudge { at, .. }
            | Self::StallInterrupt { at, .. }
            | Self::AutoApprove { at, .. }
            | Self::ResidentLaunch { at, .. }
            | Self::JudgeDecline { at, .. }
            | Self::ModelAlias { at, .. }
            | Self::Redeem { at, .. }
            | Self::Continue { at, .. }
            | Self::Compact { at, .. }
            | Self::SoftCompact { at, .. }
            | Self::CeilingCompact { at, .. }
            | Self::IdleCompact { at, .. }
            | Self::IdleStop { at, .. }
            | Self::IdleStopWithdrawn { at, .. }
            | Self::Hibernate { at, .. }
            | Self::WakeRecovery { at, .. }
            | Self::LaunchRetry { at, .. }
            | Self::CacheKeepalive { at, .. }
            | Self::FlipCompact { at, .. }
            | Self::Resume { at, .. }
            | Self::Gc { at, .. }
            | Self::TmpEvict { at, .. }
            | Self::TierFallback { at, .. }
            | Self::MiddlewareChange { at, .. } => *at,
        }
    }
}

impl Window {
    pub(super) fn assist_since(self, now: Timestamp, timezone: &str) -> Option<Timestamp> {
        let now_secs = u64::try_from(now.as_second()).ok()?;
        let starts = rimz::agents::spending::WindowStarts::new(now_secs, timezone);
        let cutoff = match self {
            Self::Today => rimz::agents::spending::local_day_start_secs(now_secs, Some(timezone))?,
            Self::Week => starts.week,
            Self::Month => starts.month,
            Self::Year => starts.year,
        };
        Timestamp::from_second(i64::try_from(cutoff).ok()?).ok()
    }

    fn assist_label(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Week => "7d",
            Self::Month => "30d",
            Self::Year => "1y",
        }
    }
}

pub(super) fn panel_lines(
    lines: &mut Vec<String>,
    rollup: &AssistRollup,
    panel_width: usize,
    title: &str,
    title_style: anstyle::Style,
) {
    let rows = category_rows(rollup, CategoryMode::Dashboard);
    if rows.is_empty() {
        return;
    }
    lines.push(render::paint(title_style, title));
    let split = rows.len().div_ceil(2);
    two_column(lines, &rows[..split], &rows[split..], panel_width);
}

pub(super) fn render_full(stats: &AssistStats, limit: usize, all: bool, json: bool) -> Result<()> {
    if json {
        let as_of = Timestamp::now().to_zoned_datetime(crate::cli::machine_config().time_zone());
        return render::json_pretty(&super::json::assists_value(stats, limit, all, &as_of));
    }
    let mut out = render::out();
    if stats.is_empty() {
        writeln!(out, "no assists recorded")?;
        return Ok(());
    }
    let categories = category_entries(&stats.rollup, CategoryMode::Timeline)
        .into_iter()
        .map(|(label, value)| format!("{label} {value}"))
        .collect::<Vec<_>>()
        .join(" · ");
    write!(out, "assists ({})", stats.window)?;
    if !categories.is_empty() {
        write!(out, " — {categories}")?;
    }
    writeln!(out)?;
    let zone = MachineConfig::load_lenient().time_zone();
    write_timeline(&mut out, stats, limit, all, &zone)
}

fn write_timeline(
    out: &mut impl Write,
    stats: &AssistStats,
    limit: usize,
    all: bool,
    zone: &jiff::tz::TimeZone,
) -> Result<()> {
    let (lines, older) = timeline_lines(stats, limit, all, zone);
    for line in lines {
        writeln!(out, "{line}")?;
    }
    if older > 0 {
        let unit = if older == 1 { "assist" } else { "assists" };
        writeln!(
            out,
            "… {older} older {unit}; rimz stats --assists -n 0 for all"
        )?;
    }
    Ok(())
}

fn timeline_lines(
    stats: &AssistStats,
    limit: usize,
    all: bool,
    zone: &jiff::tz::TimeZone,
) -> (Vec<String>, usize) {
    let mut rows = Vec::<AssistRow>::new();
    let mut by_stream = HashMap::<_, usize>::new();
    for event in stats.timeline(0, all).0 {
        let stream = (std::mem::discriminant(event), event.repeat_subject());
        let row = AssistRow::new(event);
        // Adjacency belongs to the subject's history of this kind, not the merged timeline.
        if let Some(&index) = by_stream.get(&stream)
            && let Some(key) = event.repeat_key()
            && rows[index].event.repeat_key() == Some(key)
        {
            rows[index].merge(row);
            continue;
        }
        by_stream.insert(stream, rows.len());
        rows.push(row);
    }
    let shown = if limit == 0 {
        rows.len()
    } else {
        limit.min(rows.len())
    };
    let older = rows.iter().skip(shown).map(|row| row.count).sum();
    (
        rows.into_iter()
            .take(shown)
            .map(|row| row.line(zone))
            .collect(),
        older,
    )
}

#[derive(PartialEq, Eq, Hash)]
enum RepeatSubject<'a> {
    Agent(&'a AgentKind, &'a AgentSessionId),
    Retry(&'a AgentKind, &'a str, Option<&'a rimz::RunId>),
    Loop(&'a str, &'a Path),
    Workflow(&'a rimz::ids::WorkflowRunId),
    Forward(&'a str, u16),
    Link(&'a str),
    Account(&'a AgentKind, &'a rimz::ids::LoginKey),
    Alias(&'a AgentKind, &'a rimz::ids::LoginKey, &'a str),
    Redeem(&'a str, Option<&'a rimz::ids::LoginName>),
    Workspace(&'a rimz::WorkspaceId, &'a str),
    Gc(
        &'a rimz::WorkspaceId,
        std::mem::Discriminant<rimz::harness::auto_gc::GcScope>,
    ),
    SpendHistory,
}

#[derive(PartialEq, Eq)]
enum RepeatKey<'a> {
    Plain,
    Hibernated,
    LegacyHibernate,
    LegacyReclaim,
    Held,
    /// Whether the run's last ping was capped, and whether the ping was forced.
    Keepalive(bool, bool),
    Continue(&'a str),
    Compact(AutoCompact),
    CeilingCompact(AutoCompact),
    IdleCompact(Option<u64>),
    IdleStop(u64, Option<&'a str>),
    Flip(Option<&'a str>, &'a str, u64),
    Tier(&'a str, &'a str),
    Middleware(&'a str, &'a [rimz::agents::MiddlewareFieldChange]),
    Molt(&'a AgentSessionId),
    Stall(&'a str, bool),
    TeamStall(&'a str, &'a str, bool),
    StallInterrupt(&'a StallInterruptOutcome),
    AutoApprove(&'a AutoApproveOutcome),
    WakeRecovery(u32),
    Retry(Option<i32>),
    Judge(&'a str),
    Resident(&'a [String]),
    Step(&'a str),
    End(&'a str),
    Forward(Option<u16>),
    Link(&'a str, &'a str),
    Redeem(RedeemReason, Option<&'a str>),
    Alias(&'a str, &'a str),
    Grant(&'a Path, Option<&'a str>),
    Resume(Option<SessionDeathCause>),
}

impl AssistEvent {
    fn repeat_subject(&self) -> RepeatSubject<'_> {
        match self {
            Self::Continue { kind, agent_id, .. }
            | Self::Compact { kind, agent_id, .. }
            | Self::SoftCompact { kind, agent_id, .. }
            | Self::CeilingCompact { kind, agent_id, .. }
            | Self::CacheKeepalive { kind, agent_id, .. }
            | Self::IdleCompact { kind, agent_id, .. }
            | Self::FlipCompact { kind, agent_id, .. }
            | Self::IdleStop { kind, agent_id, .. }
            | Self::IdleStopWithdrawn { kind, agent_id, .. }
            | Self::Hibernate { kind, agent_id, .. }
            | Self::WakeRecovery { kind, agent_id, .. }
            | Self::TierFallback { kind, agent_id, .. }
            | Self::MiddlewareChange { kind, agent_id, .. }
            | Self::Molt { kind, agent_id, .. }
            | Self::StallNotice { kind, agent_id, .. }
            | Self::StallNudge { kind, agent_id, .. }
            | Self::StallInterrupt { kind, agent_id, .. }
            | Self::AutoApprove { kind, agent_id, .. } => RepeatSubject::Agent(kind, agent_id),
            Self::LaunchRetry {
                kind,
                label,
                run_id,
                ..
            } => RepeatSubject::Retry(kind, label, run_id.as_ref()),
            Self::JudgeDecline { task, checkout, .. }
            | Self::ResidentLaunch { task, checkout, .. } => RepeatSubject::Loop(task, checkout),
            Self::WorkflowStart { run, .. }
            | Self::WorkflowStep { run, .. }
            | Self::WorkflowEnd { run, .. } => RepeatSubject::Workflow(run),
            Self::PortForward { host, remote, .. } => RepeatSubject::Forward(host, *remote),
            Self::LinkOpen { host, .. } => RepeatSubject::Link(host),
            Self::EmptyDirGrant { kind, login, .. }
            | Self::UntrustedCwdFallback { kind, login, .. } => RepeatSubject::Account(kind, login),
            Self::ModelAlias {
                kind, login, alias, ..
            } => RepeatSubject::Alias(kind, login, alias),
            Self::Redeem { kind, login, .. } => RepeatSubject::Redeem(kind, login.as_ref()),
            Self::Resume {
                workspace_id,
                session_name,
                ..
            } => RepeatSubject::Workspace(workspace_id, session_name),
            Self::TmpEvict {
                workspace_id,
                handle,
                ..
            } => RepeatSubject::Workspace(workspace_id, handle),
            Self::Gc {
                workspace_id,
                scope,
                ..
            } => RepeatSubject::Gc(workspace_id, std::mem::discriminant(scope)),
            Self::SpendRebuild { .. } => RepeatSubject::SpendHistory,
        }
    }

    fn repeat_key(&self) -> Option<(AssistOutcome, RepeatKey<'_>)> {
        let key = match self {
            Self::Hibernate {
                hibernated: true, ..
            } => RepeatKey::Hibernated,
            Self::Hibernate {
                legacy_stage: true, ..
            } => RepeatKey::LegacyHibernate,
            Self::Hibernate {
                reclaimed_bytes: Some(_),
                ..
            } => RepeatKey::LegacyReclaim,
            Self::Hibernate { .. } => RepeatKey::Held,
            Self::CacheKeepalive { capped, forced, .. } => RepeatKey::Keepalive(*capped, *forced),
            Self::Continue { park, .. } => RepeatKey::Continue(park),
            Self::Compact { threshold, .. } | Self::SoftCompact { threshold, .. } => {
                RepeatKey::Compact(*threshold)
            }
            Self::CeilingCompact { threshold, .. } => RepeatKey::CeilingCompact(*threshold),
            Self::IdleCompact {
                idle_after_secs, ..
            } => RepeatKey::IdleCompact(*idle_after_secs),
            Self::IdleStop {
                idle_after_secs,
                requested_by,
                ..
            }
            | Self::IdleStopWithdrawn {
                idle_after_secs,
                requested_by,
                ..
            } => RepeatKey::IdleStop(*idle_after_secs, requested_by.as_deref()),
            Self::FlipCompact {
                from,
                to,
                threshold,
                ..
            } => RepeatKey::Flip(from.as_deref(), to, *threshold),
            Self::TierFallback { profile, stamp, .. } => RepeatKey::Tier(profile, &stamp.model),
            Self::MiddlewareChange {
                profile, changes, ..
            } => RepeatKey::Middleware(profile, changes),
            Self::Molt { successor_id, .. } => RepeatKey::Molt(successor_id),
            Self::StallNotice {
                parent, delivered, ..
            } => RepeatKey::Stall(parent, *delivered),
            Self::StallNudge {
                team,
                stage,
                delivered,
                ..
            } => RepeatKey::TeamStall(team, stage, *delivered),
            Self::StallInterrupt { outcome, .. } => RepeatKey::StallInterrupt(outcome),
            Self::AutoApprove { outcome, .. } => RepeatKey::AutoApprove(outcome),
            Self::WakeRecovery { refusals, .. } => RepeatKey::WakeRecovery(*refusals),
            Self::LaunchRetry { exit_code, .. } => RepeatKey::Retry(*exit_code),
            Self::JudgeDecline { profile, .. } => RepeatKey::Judge(profile),
            Self::ResidentLaunch { stopped, .. } => RepeatKey::Resident(stopped),
            Self::WorkflowStep { step, .. } => RepeatKey::Step(step),
            // Each rebuild names its own days and dollars, so none repeats another.
            Self::SpendRebuild { .. } => return None,
            Self::WorkflowEnd { state, .. } => RepeatKey::End(state),
            Self::PortForward { local, .. } => RepeatKey::Forward(*local),
            Self::LinkOpen {
                scheme, url_host, ..
            } => RepeatKey::Link(scheme, url_host),
            Self::Redeem {
                reason, outcome, ..
            } => RepeatKey::Redeem(*reason, outcome.as_deref()),
            Self::ModelAlias { from, to, .. } => RepeatKey::Alias(from, to),
            Self::EmptyDirGrant { key, profile, .. } => RepeatKey::Grant(key, profile.as_deref()),
            Self::UntrustedCwdFallback {
                target, profile, ..
            } => RepeatKey::Grant(target, profile.as_deref()),
            Self::Resume { cause, .. } => RepeatKey::Resume(*cause),
            Self::WorkflowStart { .. } | Self::TmpEvict { .. } | Self::Gc { .. } => {
                RepeatKey::Plain
            }
        };
        Some((self.outcome(), key))
    }
}

struct AssistRow {
    event: AssistEvent,
    count: usize,
    oldest: Timestamp,
    duration: Option<(u64, u64)>,
    recovered_secs: Option<u64>,
}

impl AssistRow {
    fn new(event: &AssistEvent) -> Self {
        let duration = match event {
            AssistEvent::CacheKeepalive { idle_secs, .. }
            | AssistEvent::IdleCompact { idle_secs, .. }
            | AssistEvent::IdleStop { idle_secs, .. } => Some(*idle_secs),
            AssistEvent::StallNotice { silent_secs, .. }
            | AssistEvent::StallInterrupt { silent_secs, .. } => Some(*silent_secs),
            AssistEvent::AutoApprove { waited_secs, .. } => Some(*waited_secs),
            AssistEvent::StallNudge { quiet_secs, .. } => Some(*quiet_secs),
            AssistEvent::LaunchRetry { startup_ms, .. } => Some(*startup_ms),
            _ => None,
        };
        Self {
            event: event.clone(),
            count: 1,
            oldest: event.at(),
            duration: duration.map(|value| (value, value)),
            recovered_secs: match event {
                AssistEvent::Continue {
                    at, parked_since, ..
                } => parked_since.map(|parked| recovered_secs(Some(parked), *at)),
                _ => None,
            },
        }
    }

    fn merge(&mut self, previous: Self) {
        self.count += previous.count;
        self.oldest = self.oldest.min(previous.oldest);
        self.duration = match (self.duration, previous.duration) {
            (Some((min, max)), Some((older_min, older_max))) => {
                Some((min.min(older_min), max.max(older_max)))
            }
            (duration, None) | (None, duration) => duration,
        };
        self.recovered_secs = self
            .recovered_secs
            .into_iter()
            .chain(previous.recovered_secs)
            .reduce(u64::saturating_add);
        match (&mut self.event, previous.event) {
            (
                AssistEvent::Hibernate {
                    reclaimed_bytes, ..
                },
                AssistEvent::Hibernate {
                    reclaimed_bytes: older,
                    ..
                },
            ) => {
                *reclaimed_bytes = (*reclaimed_bytes)
                    .into_iter()
                    .chain(older)
                    .reduce(u64::saturating_add);
            }
            (
                AssistEvent::JudgeDecline { cost_usd, .. },
                AssistEvent::JudgeDecline {
                    cost_usd: older, ..
                },
            ) => {
                *cost_usd = (*cost_usd).into_iter().chain(older).reduce(|a, b| a + b);
            }
            (
                AssistEvent::TmpEvict {
                    reclaimed_bytes, ..
                },
                AssistEvent::TmpEvict {
                    reclaimed_bytes: older,
                    ..
                },
            ) => *reclaimed_bytes = reclaimed_bytes.saturating_add(older),
            (
                AssistEvent::Gc {
                    reclaimed_bytes,
                    worktrees_removed,
                    workspaces_pruned,
                    files_removed,
                    messages_archived,
                    problems,
                    ..
                },
                AssistEvent::Gc {
                    reclaimed_bytes: older_bytes,
                    worktrees_removed: older_worktrees,
                    workspaces_pruned: older_workspaces,
                    files_removed: older_files,
                    messages_archived: older_messages,
                    problems: older_problems,
                    ..
                },
            ) => {
                *problems = problems.saturating_add(older_problems);
                *reclaimed_bytes = reclaimed_bytes.saturating_add(older_bytes);
                *worktrees_removed = worktrees_removed.saturating_add(older_worktrees);
                *workspaces_pruned = workspaces_pruned.saturating_add(older_workspaces);
                *files_removed = files_removed.saturating_add(older_files);
                *messages_archived = messages_archived.saturating_add(older_messages);
            }
            _ => {}
        }
    }

    fn line(&self, zone: &jiff::tz::TimeZone) -> String {
        if self.count == 1 {
            return forensic_line(&self.event, zone);
        }
        let benefit = row_benefit_line(&self.event, zone, self.duration, self.recovered_secs);
        let mut benefit = format!("{benefit} · ×{}", self.count);
        if let Some(span) = render::folded_span(self.oldest, self.event.at()) {
            benefit.push(' ');
            benefit.push_str(&span);
        }
        forensic_row_line(&self.event, zone, &benefit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CategoryMode {
    Dashboard,
    Timeline,
}

pub(super) fn category_rows(rollup: &AssistRollup, mode: CategoryMode) -> Vec<String> {
    category_entries(rollup, mode)
        .into_iter()
        .map(|(label, value)| kv(label, &value))
        .collect()
}

pub(super) fn category_entries(
    rollup: &AssistRollup,
    mode: CategoryMode,
) -> Vec<(&'static str, String)> {
    let mut rows = Vec::with_capacity(5);
    let quantity = |value: String| {
        if mode == CategoryMode::Dashboard {
            super::fmt::muted_units(&value)
        } else {
            value
        }
    };
    let mut row = |label: &'static str, key: &str, count: usize, detail: Option<String>| {
        let held = if mode == CategoryMode::Timeline {
            rollup.held.get(key).copied().unwrap_or(0)
        } else {
            0
        };
        if count == 0 && held == 0 {
            return;
        }
        let notes = detail
            .into_iter()
            .chain((held > 0).then(|| format!("{} held", group_thousands(held as u64))))
            .collect::<Vec<_>>();
        let count = group_thousands(count as u64);
        let value = if notes.is_empty() {
            count
        } else {
            format!("{count} ({})", notes.join(", "))
        };
        rows.push((label, value));
    };
    row("Stall notice:", "stall_notices", rollup.stall_notices, None);
    row("Stall nudge:", "stall_nudges", rollup.stall_nudges, None);
    row(
        "Stall interrupt:",
        "stall_interrupts",
        rollup.stall_interrupts,
        None,
    );
    row(
        "Auto-approve:",
        "auto_approvals",
        rollup.auto_approvals,
        None,
    );
    row(
        "Untrusted cwd:",
        "untrusted_cwd_fallbacks",
        rollup.untrusted_cwd_fallbacks,
        None,
    );
    row(
        "Empty-dir trust:",
        "empty_dir_grants",
        rollup.empty_dir_grants,
        None,
    );
    let launches = rollup.resident_launches;
    row(
        "Workflow:",
        "workflow",
        rollup.workflow_starts + rollup.workflow_steps + rollup.workflow_ends,
        None,
    );
    row("Resident launches:", "resident_launches", launches, None);
    let declines = rollup.judge_declines;
    row("Judge declines:", "judge_declines", declines, None);
    row(
        "Model aliases:",
        "model_aliases",
        rollup.model_aliases,
        None,
    );
    row(
        "Tier fallback:",
        "tier_fallbacks",
        rollup.tier_fallbacks,
        None,
    );
    row(
        "Middleware change:",
        "middleware_changes",
        rollup.middleware_changes,
        None,
    );
    row(
        "Port forwards:",
        "port_forwards",
        rollup.port_forwards,
        None,
    );
    row("Laptop links:", "link_opens", rollup.link_opens, None);
    let recovered = (rollup.recovered_secs > 0).then(|| {
        format!(
            "after {} parked",
            quantity(format_hours(rollup.recovered_secs))
        )
    });
    row("Auto-continue:", "resumes", rollup.resumes, recovered);
    let compacts = rollup.compacts
        + if mode == CategoryMode::Dashboard {
            rollup.held.get("compacts").copied().unwrap_or(0)
        } else {
            0
        };
    row("Auto-compact:", "compacts", compacts, None);
    row(
        "Compact reminder:",
        "soft_compacts",
        rollup.soft_compacts,
        None,
    );
    row("Keepalive:", "keepalives", rollup.keepalives, None);
    row("Idle stop:", "idle_stops", rollup.idle_stops, None);
    row(
        "Idle stop withdrawn:",
        "idle_stop_withdrawals",
        rollup.idle_stop_withdrawals,
        None,
    );
    row("Molts:", "molts", rollup.molts, None);
    let reclaimed = (rollup.hibernations > 0).then(|| {
        let bytes = quantity(render::fmt_bytes(rollup.hibernate_reclaimed_bytes));
        format!("{bytes} reclaimed")
    });
    row("Hibernate:", "hibernations", rollup.hibernations, reclaimed);
    row(
        "Wake recovery:",
        "wake_recoveries",
        rollup.wake_recoveries,
        None,
    );
    row(
        "Launch retry:",
        "launch_retries",
        rollup.launch_retries,
        None,
    );
    let auto_redeems = rollup.redeems - rollup.manual_redeems;
    let auto_resets = rollup.resets - rollup.manual_resets;
    let resets = (auto_resets > 0).then(|| {
        format!(
            "{} reset{}",
            group_thousands(auto_resets as u64),
            plural(auto_resets)
        )
    });
    row("Auto-redeem:", "redeems", auto_redeems, resets);
    let agents = (rollup.restores > 0).then(|| {
        let restored = rollup.restored_sessions;
        format!(
            "{} agent{}",
            group_thousands(restored as u64),
            plural(restored)
        )
    });
    row("Auto-resume:", "restores", rollup.restores, agents);
    let freed =
        (rollup.reclaimed_bytes > 0).then(|| quantity(render::fmt_bytes(rollup.reclaimed_bytes)));
    row("Auto-gc:", "sweeps", rollup.sweeps, freed);
    row(
        "Spend rebuild:",
        "spend_rebuilds",
        rollup.spend_rebuilds,
        None,
    );
    row(
        "Temp evictions:",
        "tmp_evictions",
        rollup.tmp_evictions,
        None,
    );
    rows
}

pub(super) fn benefit_line(event: &AssistEvent, zone: &jiff::tz::TimeZone) -> String {
    row_benefit_line(event, zone, None, None)
}

fn row_benefit_line(
    event: &AssistEvent,
    zone: &jiff::tz::TimeZone,
    duration: Option<(u64, u64)>,
    recovered: Option<u64>,
) -> String {
    let at = event.at().to_zoned_datetime(zone.clone());
    let time = at.strftime("%H:%M");
    match event {
        AssistEvent::SpendRebuild { rebuilt, .. } => {
            let days = rebuilt
                .iter()
                .map(|day| day.day)
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            let before = rebuilt
                .iter()
                .filter_map(|day| day.before_usd)
                .fold(0.0, |total, usd| total + usd);
            let after = rebuilt.iter().fold(0.0, |total, day| total + day.after_usd);
            format!(
                "{time} ♻ spend rebuilt — {days} UTC day{}, ${before:.2} → ${after:.2}",
                plural(days)
            )
        }
        AssistEvent::PortForward {
            host,
            remote,
            local,
            error,
            ..
        } => match error {
            Some(error) => format!("{time} {host}:{remote} forward held: {}", first_line(error)),
            None => format!(
                "{time} {host}:{remote} forwarded{}",
                local.map_or_else(String::new, |local| format!(" to localhost:{local}"))
            ),
        },
        AssistEvent::LinkOpen {
            host,
            scheme,
            url_host,
            error,
            ..
        } => match error {
            Some(error) => format!(
                "{time} {host} link held: {scheme}://{url_host}, {}",
                first_line(error)
            ),
            None => format!("{time} {host} link opened on the laptop: {scheme}://{url_host}"),
        },
        AssistEvent::WorkflowStart { workflow, task, .. } => format!(
            "{time} workflow {workflow} started{}",
            task.as_ref()
                .map_or_else(String::new, |task| format!(" by loop {task}"))
        ),
        AssistEvent::WorkflowStep {
            workflow,
            step,
            visit,
            ..
        } => format!("{time} workflow {workflow} {step} ran (visit {visit})"),
        AssistEvent::WorkflowEnd {
            workflow, state, ..
        } => format!("{time} workflow {workflow} {state}"),
        AssistEvent::Molt {
            label,
            successor_label,
            ..
        } => {
            format!("{time} ⤳ {label} molted into {successor_label}")
        }
        AssistEvent::StallNotice {
            kind,
            label,
            parent,
            silent_secs,
            error,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let silence =
                repeat_duration_range(*silent_secs, duration, rimz::theme::fmt::active_duration);
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            format!("{time} {agent} silent {silence} — stall notice to {parent}{error}")
        }
        AssistEvent::StallNudge {
            kind,
            label,
            team,
            stage,
            quiet_secs,
            error,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let quiet =
                repeat_duration_range(*quiet_secs, duration, rimz::theme::fmt::active_duration);
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            format!("{time} {agent} quiet {quiet} — stall nudge for {team} / {stage}{error}")
        }
        AssistEvent::StallInterrupt {
            kind,
            label,
            silent_secs,
            outcome,
            error,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let silence =
                repeat_duration_range(*silent_secs, duration, rimz::theme::fmt::active_duration);
            let detail = match (outcome, error.as_deref()) {
                (StallInterruptOutcome::StopConfirmed, None) => "stall interrupt".to_owned(),
                (StallInterruptOutcome::StopNotConfirmed, None) => {
                    "stall interrupt (stop not confirmed)".to_owned()
                }
                (StallInterruptOutcome::StoppedNotTyped { reason }, None) => {
                    format!("stall interrupt (note not typed: {})", first_line(reason))
                }
                (StallInterruptOutcome::NotSent { reason }, None) => {
                    format!("stall interrupt not sent ({})", first_line(reason))
                }
                (_, Some(error)) => format!("stall interrupt failed ({})", first_line(error)),
            };
            format!("{time} {agent} silent {silence} — {detail}")
        }
        AssistEvent::AutoApprove {
            kind,
            label,
            waited_secs,
            outcome,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let waited =
                repeat_duration_range(*waited_secs, duration, rimz::theme::fmt::active_duration);
            let detail = match outcome {
                AutoApproveOutcome::Confirmed => "auto-approved permission".to_owned(),
                AutoApproveOutcome::Unconfirmed => {
                    "auto-approve pressed (not confirmed)".to_owned()
                }
                AutoApproveOutcome::Failed { reason } => {
                    format!("auto-approve failed ({})", first_line(reason))
                }
            };
            format!("{time} {agent} waited {waited} — {detail}")
        }
        AssistEvent::ResidentLaunch { task, handles, .. } => {
            format!("{time} ▶ loop {task} opened {}", handles.join(", "))
        }
        AssistEvent::JudgeDecline {
            task,
            profile,
            reason,
            ..
        } => {
            format!(
                "{time} loop {task} declined by {profile}: {}",
                first_line(reason)
            )
        }
        AssistEvent::ModelAlias {
            kind,
            alias,
            from,
            to,
            ..
        } => format!("{time} {kind} alias {alias} now resolves to {to} (was {from})"),
        AssistEvent::EmptyDirGrant {
            kind,
            login,
            key,
            profile,
            ..
        } => format!(
            "{time} {kind} ({}) trusted the empty folder {}{}",
            login.name,
            key.display(),
            profile
                .as_ref()
                .map_or_else(String::new, |profile| format!(" for {profile}"))
        ),
        AssistEvent::UntrustedCwdFallback {
            kind,
            login,
            target,
            profile,
            ..
        } => format!(
            "{time} {kind} ({}) started privately for {}{}",
            login.name,
            target.display(),
            profile
                .as_ref()
                .map_or_else(String::new, |profile| format!(" for {profile}"))
        ),
        AssistEvent::TierFallback { profile, stamp, .. } => {
            let first = stamp
                .passes()
                .next()
                .map(|pass| format!("{} → {} ({})", pass.model, stamp.model, pass.reason))
                .unwrap_or_else(|| stamp.model.clone());
            format!("{time} ↘ {profile}: {first}")
        }
        AssistEvent::MiddlewareChange {
            profile, changes, ..
        } => {
            let summary = changes
                .iter()
                .map(|change| {
                    format!(
                        "{} {} → {}",
                        change.field,
                        change.before_display(),
                        change.after_display()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("{time} {profile}: middleware changed {summary}")
        }
        AssistEvent::Redeem {
            kind,
            login,
            reason,
            outcome,
            error,
            ..
        } => {
            let named_login = login
                .as_ref()
                .filter(|login| !login.is_default())
                .map(|login| format!("@{login}"))
                .unwrap_or_default();
            let result = match (outcome.as_deref(), error.as_deref()) {
                (Some("reset"), _) => "budget reset ✓".to_owned(),
                (Some(outcome), _) => outcome.replace('_', " "),
                (None, Some(error)) => format!("failed: {}", first_line(error)),
                (None, None) => "request failed".to_owned(),
            };
            format!(
                "{time} ↻ {kind}{named_login} credit — {} → {result}",
                reason_label(*reason)
            )
        }
        AssistEvent::Continue {
            at,
            kind,
            label,
            park,
            parked_since,
            delivered,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let action = if *delivered { "resumed" } else { "resume held" };
            let span = if let Some(recovered) = recovered {
                Some(format!(", {} recovered", format_hours(recovered)))
            } else {
                parked_since.map(|parked| {
                    format!(
                        ", {}→{} ({} recovered)",
                        parked.to_zoned_datetime(zone.clone()).strftime("%H:%M"),
                        at.to_zoned_datetime(zone.clone()).strftime("%H:%M"),
                        format_hours(recovered_secs(Some(parked), *at))
                    )
                })
            };
            format!(
                "{time} ▶ {agent} {action} — {}{}",
                park_label(park),
                span.unwrap_or_default()
            )
        }
        AssistEvent::Compact {
            kind,
            label,
            occupied_tokens,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let detail = occupied_tokens
                .map(|tokens| {
                    format!(
                        " — {} ctx cleared before delivery",
                        compact_token_count(tokens)
                    )
                })
                .unwrap_or_default();
            format!("{time} ⌁ {agent} auto-compact{detail}")
        }
        AssistEvent::SoftCompact {
            kind,
            label,
            delivered,
            error,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let outcome = if *delivered {
                "compact reminder"
            } else {
                "compact reminder held"
            };
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            format!("{time} ⌁ {agent} {outcome}{error}")
        }
        AssistEvent::CeilingCompact {
            kind,
            label,
            occupied_tokens,
            delivered,
            error,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            if *delivered {
                let detail = occupied_tokens
                    .map(|tokens| format!(" — {} ctx at ceiling", compact_token_count(tokens)))
                    .unwrap_or_default();
                format!("{time} ⌁ {agent} auto-compact{detail}")
            } else {
                let error = error
                    .as_deref()
                    .map(|error| format!(" ({})", first_line(error)))
                    .unwrap_or_default();
                format!("{time} ⌁ {agent} auto-compact held{error}")
            }
        }
        AssistEvent::CacheKeepalive {
            kind,
            label,
            idle_secs,
            waits,
            horizon_secs,
            error,
            capped,
            forced,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let forced = if *forced { "forced " } else { "" };
            let idle =
                repeat_duration_range(*idle_secs, duration, rimz::theme::fmt::active_duration);
            let holding = horizon_secs
                .map(|horizon| {
                    let horizon =
                        rimz::utils::time::format_duration_compact(Duration::from_secs(horizon));
                    format!(", holding warm ({horizon})")
                })
                .unwrap_or_default();
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            let noun = if *waits == 1 { "wait" } else { "waits" };
            let waits = if *waits == 0 && horizon_secs.is_some() {
                String::new()
            } else {
                format!(" — {waits} {noun} pending")
            };
            let limit = if *capped { ", limit reached" } else { "" };
            format!(
                "{time} ◷ {agent} {forced}cache keepalive after {idle}{holding}{waits}{error}{limit}"
            )
        }
        AssistEvent::IdleStop {
            label,
            idle_secs,
            idle_after_secs,
            requested_by,
            stopped,
            error,
            ..
        } => {
            let outcome = if *stopped { "stopped" } else { "stop failed" };
            let requester = requested_by
                .as_deref()
                .map(|by| format!(" — requested by {by}"))
                .unwrap_or_default();
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            format!(
                "{time} ■ {label} idle {outcome} after {} (threshold {}){requester}{error}",
                repeat_duration_range(*idle_secs, duration, rimz::theme::fmt::active_duration),
                rimz::utils::time::format_duration_compact(Duration::from_secs(*idle_after_secs)),
            )
        }
        AssistEvent::IdleStopWithdrawn {
            kind,
            label,
            idle_after_secs,
            requested_by,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let threshold =
                rimz::utils::time::format_duration_compact(Duration::from_secs(*idle_after_secs));
            let requester = requested_by
                .as_deref()
                .map(|by| format!(" — requested by {by}"))
                .unwrap_or_default();
            format!("{time} ↶ {agent} idle stop withdrawn (threshold {threshold}){requester}")
        }
        AssistEvent::Hibernate {
            label,
            legacy_stage,
            hibernated,
            reclaimed_bytes,
            hold,
            error,
            ..
        } => {
            if *hibernated {
                format!(
                    "{time} {label} hibernated, {} reclaimed",
                    render::fmt_bytes(reclaimed_bytes.unwrap_or(0))
                )
            } else if *legacy_stage {
                format!(
                    "{time} {label} legacy hibernation, {} reclaimed",
                    render::fmt_bytes(reclaimed_bytes.unwrap_or(0))
                )
            } else if let Some(bytes) = reclaimed_bytes {
                format!(
                    "{time} {label} legacy hibernation reclaim, {} reclaimed",
                    render::fmt_bytes(*bytes)
                )
            } else {
                format!(
                    "{time} {label} hibernation held: {}",
                    hold.as_deref().or(error.as_deref()).unwrap_or("unknown")
                )
            }
        }
        AssistEvent::WakeRecovery {
            label, refusals, ..
        } => format!(
            "{time} {label} woke on its own after {refusals} refused wake{}",
            plural(*refusals as usize)
        ),
        AssistEvent::LaunchRetry {
            kind,
            label,
            attempt,
            exit_code,
            startup_ms,
            relaunched,
            error,
            ..
        } => {
            let exit = exit_code.map_or_else(
                || "on a signal".to_owned(),
                |code| format!("with code {code}"),
            );
            let startup = repeat_duration_range(*startup_ms, duration, |ms| {
                if ms < 1000 {
                    "<1s".to_owned()
                } else {
                    rimz::theme::fmt::active_duration(ms / 1000)
                }
            });
            let outcome = if *relaunched {
                format!("relaunched, attempt {attempt}")
            } else {
                format!("relaunch failed, attempt {attempt}")
            };
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            format!(
                "{time} ↺ {label} {kind} exited {exit} after {startup} before its session opened — {outcome}{error}"
            )
        }
        AssistEvent::IdleCompact {
            kind,
            label,
            idle_secs,
            idle_after_secs,
            occupied_tokens,
            delivered,
            error,
            ..
        } => {
            let agent = label.as_deref().unwrap_or(kind.as_str());
            let outcome = if *delivered {
                "compacted"
            } else {
                "compact held"
            };
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            let idle =
                repeat_duration_range(*idle_secs, duration, rimz::theme::fmt::active_duration);
            let threshold = idle_after_secs
                .map(|secs| {
                    let threshold =
                        rimz::utils::time::format_duration_compact(Duration::from_secs(secs));
                    format!(" (threshold {threshold})")
                })
                .unwrap_or_default();
            format!(
                "{time} ⌁ {agent} idle {outcome} after {idle}{threshold} — {} ctx{error}",
                compact_token_count(*occupied_tokens),
            )
        }
        AssistEvent::FlipCompact {
            role,
            threshold,
            from,
            to,
            occupied_tokens,
            delivered,
            error,
            ..
        } => {
            let agent = format!("@{role}");
            let outcome = if *delivered { "" } else { " held" };
            let from = from.as_deref().unwrap_or("(none)");
            let context = occupied_tokens
                .map(|tokens| format!(" — {} ctx", compact_token_count(tokens)))
                .unwrap_or_default();
            let error = error
                .as_deref()
                .map(|error| format!(" ({})", first_line(error)))
                .unwrap_or_default();
            let threshold = compact_token_count(*threshold);
            format!(
                "{time} ⌁ {agent} flip compaction{outcome} — {from} → {to}{context}, threshold {threshold}{error}"
            )
        }
        AssistEvent::Resume {
            cause,
            recovered,
            labels,
            ..
        } => {
            let cause = cause.map_or_else(String::new, |cause| format!(" after {cause}"));
            let labels = if labels.is_empty() {
                String::new()
            } else {
                format!(" ({})", labels.join(", "))
            };
            format!(
                "{time} ⟲ rebirth recovery — {recovered} agent{} restored{cause}{labels}",
                plural(*recovered)
            )
        }
        AssistEvent::TmpEvict {
            workspace_id,
            handle,
            reclaimed_bytes,
            error,
            ..
        } => {
            let result = error.as_ref().map_or_else(
                || format!("{} reclaimed", render::fmt_bytes(*reclaimed_bytes)),
                |error| format!("failed: {}", first_line(error)),
            );
            format!("{time} ♻ @{handle} temp eviction — {result} · workspace {workspace_id}")
        }
        AssistEvent::Gc {
            scope,
            reclaimed_bytes,
            worktrees_removed,
            workspaces_pruned,
            files_removed,
            messages_archived,
            problems,
            error: None,
            ..
        } => {
            let facts = [
                (*worktrees_removed, "worktree"),
                (*workspaces_pruned, "workspace"),
                (*files_removed, "file"),
                (*messages_archived, "message"),
                (*problems, "problem"),
            ]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, noun)| format!(", {count} {noun}{}", plural(count)))
            .collect::<String>();
            let scope = match scope {
                rimz::harness::auto_gc::GcScope::Room => "",
                rimz::harness::auto_gc::GcScope::Machine => "machine ",
            };
            format!(
                "{time} ♻ {scope}gc swept — {} reclaimed{facts}",
                render::fmt_bytes(*reclaimed_bytes)
            )
        }
        AssistEvent::Gc {
            error: Some(error), ..
        } => format!("{time} ♻ gc failed — {}", first_line(error)),
    }
}

pub(super) fn forensic_line(event: &AssistEvent, zone: &jiff::tz::TimeZone) -> String {
    forensic_row_line(event, zone, &benefit_line(event, zone))
}

fn forensic_row_line(event: &AssistEvent, zone: &jiff::tz::TimeZone, benefit: &str) -> String {
    let at = event
        .at()
        .to_zoned_datetime(zone.clone())
        .strftime("%Y-%m-%d %H:%M");
    let benefit = benefit.split_once(' ').map_or(benefit, |(_, rest)| rest);
    match event {
        AssistEvent::SpendRebuild {
            days, files, kept, ..
        } => {
            let days = days
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let kept = kept
                .iter()
                .map(|day| format!("{} {}", day.login, day.day))
                .collect::<Vec<_>>();
            let kept = if kept.is_empty() {
                String::new()
            } else {
                format!(" · kept {}", kept.join(", "))
            };
            format!("{at} {benefit} · {files} files · pending {days}{kept}")
        }
        AssistEvent::PortForward { .. } | AssistEvent::LinkOpen { .. } => {
            format!("{at} {benefit}")
        }
        AssistEvent::WorkflowStart { run, .. }
        | AssistEvent::WorkflowStep { run, .. }
        | AssistEvent::WorkflowEnd { run, .. } => format!("{at} {benefit} · run {run}"),
        AssistEvent::Molt {
            kind,
            agent_id,
            successor_kind,
            successor_id,
            generation,
            ..
        } => format!(
            "{at} {benefit} · {kind} agent {agent_id} → {successor_kind} launch {successor_id}{}",
            generation.map_or_else(String::new, |generation| format!(
                " · generation {generation}"
            )),
        ),
        AssistEvent::ResidentLaunch {
            checkout,
            condition,
            stopped,
            ..
        } => format!(
            "{at} {benefit} · checkout {}{}{}",
            checkout.display(),
            condition
                .as_ref()
                .map_or_else(String::new, |evidence| format!(" · when {}", evidence.when)),
            if stopped.is_empty() {
                String::new()
            } else {
                format!(" · took over from {}", stopped.join(", "))
            },
        ),
        AssistEvent::JudgeDecline {
            checkout, cost_usd, ..
        } => format!(
            "{at} {benefit} · checkout {}{}",
            checkout.display(),
            cost_usd.map_or_else(String::new, |cost| format!(
                " · {}",
                rimz::theme::fmt::dollars2(cost)
            )),
        ),
        AssistEvent::ModelAlias { login, .. } => format!("{at} {benefit} · login {login}"),
        AssistEvent::EmptyDirGrant { path, .. } => {
            format!("{at} {benefit} · provider file {}", path.display())
        }
        AssistEvent::UntrustedCwdFallback { cwd, .. } => {
            format!("{at} {benefit} · cwd {}", cwd.display())
        }
        AssistEvent::TierFallback { agent_id, .. } => format!("{at} {benefit} · agent {agent_id}"),
        AssistEvent::MiddlewareChange {
            agent_id,
            label,
            notes,
            ..
        } => {
            let name = label
                .as_deref()
                .filter(|label| !label.is_empty())
                .map(|label| {
                    if label.starts_with('@') {
                        format!(" · {label}")
                    } else {
                        format!(" · @{label}")
                    }
                })
                .unwrap_or_default();
            let note = if notes.is_empty() {
                String::new()
            } else {
                format!(
                    " · note {}",
                    notes
                        .iter()
                        .map(|line| first_line(line))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            };
            format!("{at} {benefit}{name} · agent {agent_id}{note}")
        }
        AssistEvent::Redeem {
            request_id,
            credits,
            soonest_expiry,
            natural_reset,
            window_resets,
            ..
        } => format!(
            "{at} {benefit} · request {request_id} · {credits} credit{}{}{}{}",
            plural(*credits as usize),
            timestamp_fact("expiry", *soonest_expiry, zone),
            timestamp_fact("natural reset", *natural_reset, zone),
            reset_facts(window_resets, zone),
        ),
        AssistEvent::StallNotice {
            agent_id,
            message_id,
            delivered,
            ..
        }
        | AssistEvent::StallNudge {
            agent_id,
            message_id,
            delivered,
            ..
        }
        | AssistEvent::CacheKeepalive {
            agent_id,
            message_id,
            delivered,
            ..
        } => format!(
            "{at} {benefit} · agent {agent_id} · message {message_id} · delivered {delivered}"
        ),
        AssistEvent::StallInterrupt {
            agent_id,
            message_id,
            outcome,
            ..
        } => {
            let outcome_label = match outcome {
                StallInterruptOutcome::StopConfirmed => "stop confirmed".to_owned(),
                StallInterruptOutcome::StopNotConfirmed => "stop not confirmed".to_owned(),
                StallInterruptOutcome::StoppedNotTyped { reason } => {
                    format!("stop pressed, note not typed ({})", first_line(reason))
                }
                StallInterruptOutcome::NotSent { reason } => {
                    format!("not sent ({})", first_line(reason))
                }
            };
            format!("{at} {benefit} · agent {agent_id} · message {message_id} · {outcome_label}")
        }
        AssistEvent::AutoApprove {
            agent_id,
            ask_id,
            outcome,
            ..
        } => {
            let outcome_label = match outcome {
                AutoApproveOutcome::Confirmed => "confirmed".to_owned(),
                AutoApproveOutcome::Unconfirmed => "unconfirmed".to_owned(),
                AutoApproveOutcome::Failed { reason } => {
                    format!("failed ({})", first_line(reason))
                }
            };
            format!("{at} {benefit} · agent {agent_id} · ask {ask_id} · {outcome_label}")
        }
        AssistEvent::SoftCompact {
            agent_id,
            message_id,
            rung,
            threshold,
            ..
        } => {
            let message = message_id
                .as_ref()
                .map(|id| format!(" · message {id}"))
                .unwrap_or_default();
            let rung = rung
                .map(|rung| format!(" · rung {rung}"))
                .unwrap_or_default();
            format!(
                "{at} {benefit} · agent {agent_id}{message}{rung} · threshold {}",
                compact_threshold(*threshold),
            )
        }
        AssistEvent::Compact {
            agent_id,
            message_id,
            threshold,
            ..
        }
        | AssistEvent::CeilingCompact {
            agent_id,
            message_id,
            threshold,
            ..
        } => format!(
            "{at} {benefit} · agent {agent_id} · message {message_id} · threshold {}",
            compact_threshold(*threshold),
        ),
        AssistEvent::IdleStop { agent_id, .. } => format!("{at} {benefit} · agent {agent_id}"),
        AssistEvent::IdleStopWithdrawn {
            agent_id,
            requested_at,
            ..
        } => {
            format!("{at} {benefit} · agent {agent_id} · requested at {requested_at}")
        }
        AssistEvent::Hibernate { agent_id, .. } | AssistEvent::WakeRecovery { agent_id, .. } => {
            format!("{at} {benefit} · agent {agent_id}")
        }
        AssistEvent::LaunchRetry { run_id, .. } => {
            let run = run_id
                .as_ref()
                .map(|run_id| format!(" · run {run_id}"))
                .unwrap_or_default();
            format!("{at} {benefit}{run}")
        }
        AssistEvent::Continue {
            agent_id,
            message_id,
            ..
        }
        | AssistEvent::IdleCompact {
            agent_id,
            message_id,
            ..
        } => {
            format!("{at} {benefit} · agent {agent_id} · message {message_id}")
        }
        AssistEvent::FlipCompact {
            agent_id,
            message_id,
            ..
        } => {
            let message = message_id
                .as_deref()
                .map(|id| format!(" · message {id}"))
                .unwrap_or_default();
            format!("{at} {benefit} · agent {agent_id}{message}")
        }
        AssistEvent::Resume {
            workspace_id,
            session_name,
            ..
        } => format!("{at} {benefit} · workspace {workspace_id} · session {session_name}"),
        AssistEvent::TmpEvict {
            free_bytes_after,
            floor_bytes,
            ended_at,
            ..
        } => {
            let ended = ended_at
                .map(|at| format!(" · ended {at}"))
                .unwrap_or_default();
            format!(
                "{at} {benefit} · free {} · floor {}{ended}",
                render::fmt_bytes(*free_bytes_after),
                render::fmt_bytes(*floor_bytes)
            )
        }
        AssistEvent::Gc {
            workspace_id,
            older_than_secs,
            ..
        } => format!(
            "{at} {benefit} · workspace {workspace_id} · cutoff {}",
            rimz::utils::time::format_duration_compact(Duration::from_secs(*older_than_secs))
        ),
    }
}

fn repeat_duration_range(
    value: u64,
    range: Option<(u64, u64)>,
    format: impl Fn(u64) -> String,
) -> String {
    let (min, max) = range.unwrap_or((value, value));
    if min == max {
        return format(min);
    }
    let min = format(min);
    let max = format(max);
    if min == max {
        min
    } else {
        format!("{min}–{max}")
    }
}

fn compact_token_count(tokens: u64) -> String {
    rimz::theme::fmt::compact_count(tokens)
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

fn compact_threshold(threshold: AutoCompact) -> String {
    match threshold {
        AutoCompact::Percent(percent) => format!("{percent}%"),
        AutoCompact::Tokens(tokens) => compact_token_count(tokens),
    }
}

fn reset_facts(windows: &[QuotaWindowReset], zone: &jiff::tz::TimeZone) -> String {
    let facts = windows
        .iter()
        .map(|window| {
            let duration = window
                .duration_mins
                .map(rimz::theme::fmt::duration_label)
                .unwrap_or_else(|| "window".to_owned());
            let reset = window
                .resets_at
                .map(|reset| {
                    reset
                        .to_zoned_datetime(zone.clone())
                        .strftime("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_else(|| "unknown".to_owned());
            format!("{duration}→{reset}")
        })
        .collect::<Vec<_>>();
    if facts.is_empty() {
        String::new()
    } else {
        format!(" · windows {}", facts.join(", "))
    }
}

fn timestamp_fact(label: &str, timestamp: Option<Timestamp>, zone: &jiff::tz::TimeZone) -> String {
    timestamp
        .map(|timestamp| {
            format!(
                " · {label} {}",
                timestamp
                    .to_zoned_datetime(zone.clone())
                    .strftime("%Y-%m-%d %H:%M")
            )
        })
        .unwrap_or_default()
}

fn recovered_secs(parked_since: Option<Timestamp>, at: Timestamp) -> u64 {
    parked_since
        .map(|parked| at.duration_since(parked).as_secs().max(0) as u64)
        .unwrap_or(0)
}

fn format_hours(seconds: u64) -> String {
    format!("{:.1}h", seconds as f64 / 3_600.0)
}

fn reason_label(reason: RedeemReason) -> &'static str {
    match reason {
        RedeemReason::Manual => "manual",
        RedeemReason::ExpiryRescue => "expiry rescue",
        RedeemReason::BlockedGain => "blocked gain",
        RedeemReason::DoomedCredit => "doomed credit",
        RedeemReason::ScheduledRedeem => "scheduled redeem",
    }
}

fn park_label(park: &str) -> &str {
    if park.contains("rate_limit") {
        "limit park"
    } else if park.contains("overload") {
        "overload park"
    } else if park.contains("budget") {
        "budget park"
    } else {
        "API error park"
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

#[cfg(test)]
mod tests;
