//! User-global history for system-initiated assistance.
//!
//! User-benefiting automation appends one best-effort JSONL record after its
//! intervention. Readers fold the current file and its single rotated
//! predecessor for the stats dashboard and forensic timeline.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::paths::logs_dir;
use crate::harness::auto_redeem::RedeemReason;
use crate::ids::{AgentKind, AgentSessionId};

const NAME: &str = "assists.log.jsonl";
const MAX_BYTES: u64 = 4 * 1_048_576;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssistRecord {
    pub at: Timestamp,
    #[serde(flatten)]
    pub assist: Assist,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "assist")]
pub enum Assist {
    UntrustedCwdFallback {
        kind: AgentKind,
        login: crate::ids::LoginKey,
        target: PathBuf,
        cwd: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    SpendRebuild {
        days: Vec<jiff::civil::Date>,
        files: usize,
        rebuilt: Vec<crate::agents::spending::RebuiltDay>,
        kept: Vec<crate::agents::spending::KeptDay>,
    },
    EmptyDirGrant {
        kind: AgentKind,
        login: crate::ids::LoginKey,
        key: PathBuf,
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    PortForward {
        host: String,
        remote: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A URL a remote room's `BROWSER` helper relayed, as the laptop opened it.
    /// Names the URL's scheme and host only: its path and query can carry secrets.
    LinkOpen {
        host: String,
        scheme: String,
        url_host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    WorkflowStart {
        run: crate::ids::WorkflowRunId,
        workflow: String,
        task: Option<String>,
        checkout: std::path::PathBuf,
        prompt: bool,
    },
    WorkflowStep {
        run: crate::ids::WorkflowRunId,
        workflow: String,
        step: String,
        visit: u64,
        seq: u64,
        handle: Option<String>,
        run_id: Option<crate::ids::RunId>,
    },
    WorkflowEnd {
        run: crate::ids::WorkflowRunId,
        workflow: String,
        /// `done`, `failed`, or `canceled`.
        state: String,
    },
    Molt {
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        successor_kind: AgentKind,
        successor_id: AgentSessionId,
        successor_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u8>,
    },
    #[serde(alias = "check_decline")]
    JudgeDecline {
        task: String,
        checkout: PathBuf,
        profile: String,
        kind: AgentKind,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
    },
    StallNotice {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        parent: String,
        silent_secs: u64,
        message_id: String,
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StallNudge {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        team: String,
        stage: String,
        quiet_secs: u64,
        message_id: String,
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StallInterrupt {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        silent_secs: u64,
        message_id: String,
        outcome: StallInterruptOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    AutoApprove {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        ask_id: crate::ids::AskId,
        waited_secs: u64,
        outcome: AutoApproveOutcome,
    },
    ResidentLaunch {
        task: String,
        checkout: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        condition: Option<super::when::ConditionEvidence>,
        /// Handles of the checkout occupants the launch took over from.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        stopped: Vec<String>,
        handles: Vec<String>,
    },
    ModelAlias {
        kind: AgentKind,
        login: crate::ids::LoginKey,
        alias: String,
        from: String,
        to: String,
    },
    TierFallback {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        profile: String,
        tier: crate::config::tiers::ModelTier,
        model: String,
        skipped: Vec<crate::agents::TierSkip>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unbuildable: Vec<crate::agents::TierUnbuildable>,
    },
    MiddlewareChange {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        profile: String,
        changes: Vec<crate::agents::MiddlewareFieldChange>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
    },
    AutoRedeem {
        kind: String,
        /// The account the credit was redeemed on; records older than the
        /// field carry none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<crate::ids::LoginName>,
        reason: RedeemReason,
        request_id: String,
        credits: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        soonest_expiry: Option<Timestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        natural_reset: Option<Timestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<String>,
        windows_reset: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        window_resets: Vec<AssistWindowReset>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    AutoContinue {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        park: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parked_since: Option<Timestamp>,
        delivered: bool,
        message_id: String,
    },
    AutoCompact {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        threshold: crate::store::message::AutoCompact,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        message_id: String,
    },
    SoftCompact {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        threshold: crate::store::message::AutoCompact,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        /// The wrap-up message an older binary steered; absent for a reminder a hook claimed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        /// The reminder rung a hook claimed; absent on a record an older binary wrote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rung: Option<u8>,
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    CeilingCompact {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        threshold: crate::store::message::AutoCompact,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        message_id: String,
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    CacheKeepalive {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        idle_secs: u64,
        waits: usize,
        /// The keep-warm horizon that held the agent for this ping; `None` when only a pending
        /// wait qualified it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        horizon_secs: Option<u64>,
        message_id: String,
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// This ping told the agent the keepalive maximum was reached.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        capped: bool,
        /// This ping was the fire before the cache's expiry, sent past the typing hold.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        forced: bool,
    },
    IdleCompact {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        idle_secs: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idle_after_secs: Option<u64>,
        occupied_tokens: u64,
        message_id: String,
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A `stop --when-idle` request the helper acted on, whether or not the
    /// stop went through.
    IdleStop {
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        idle_secs: u64,
        idle_after_secs: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_by: Option<String>,
        stopped: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    IdleStopWithdrawn {
        kind: AgentKind,
        agent_id: AgentSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        idle_after_secs: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_by: Option<String>,
        requested_at: Timestamp,
    },
    Hibernate {
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        idle_secs: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "frozen")]
        legacy_stage: bool,
        #[serde(
            default,
            skip_serializing_if = "std::ops::Not::not",
            alias = "unloaded"
        )]
        hibernated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reclaimed_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    WakeRecovery {
        kind: AgentKind,
        agent_id: AgentSessionId,
        label: String,
        refusals: u32,
    },
    /// A fresh launch whose provider exited before opening a session, and one
    /// relaunch the exec wrapper answered it with.
    LaunchRetry {
        kind: AgentKind,
        label: String,
        /// The run every attempt shares; absent for a launch without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<crate::ids::RunId>,
        /// Which relaunch of the launch this is, from 1; lines written before
        /// the cap carry none and were the only one.
        #[serde(default = "first_attempt")]
        attempt: u8,
        /// The exited process's exit code; absent when a signal killed it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Spawn to exit of the exited process.
        startup_ms: u64,
        relaunched: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    FlipCompact {
        kind: AgentKind,
        agent_id: AgentSessionId,
        role: String,
        threshold: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occupied_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    AutoResume {
        workspace_id: crate::ids::WorkspaceId,
        session_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<crate::store::event::SessionDeathCause>,
        recovered: usize,
        labels: Vec<String>,
    },
    TmpEvict {
        workspace_id: crate::ids::WorkspaceId,
        handle: String,
        reclaimed_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ended_at: Option<Timestamp>,
        free_bytes_after: u64,
        floor_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    AutoGc {
        workspace_id: crate::ids::WorkspaceId,
        #[serde(default)]
        scope: crate::harness::auto_gc::GcScope,
        older_than_secs: u64,
        reclaimed_bytes: u64,
        #[serde(default)]
        class_bytes: std::collections::BTreeMap<String, u64>,
        worktrees_removed: usize,
        #[serde(default)]
        worktree_paths: Vec<PathBuf>,
        workspaces_pruned: usize,
        files_removed: usize,
        messages_archived: usize,
        problems: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallInterruptOutcome {
    StopConfirmed,
    StopNotConfirmed,
    /// The interrupt key was pressed, then the follow-up note was withheld or stopped.
    StoppedNotTyped {
        reason: String,
    },
    NotSent {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoApproveOutcome {
    Confirmed,
    Unconfirmed,
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistWindowReset {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Timestamp>,
}

pub fn log_path(state_root: &Path) -> PathBuf {
    state_root.join(NAME)
}

pub fn append(record: &AssistRecord) {
    append_to(&logs_dir(), record, MAX_BYTES);
}

pub fn try_append(record: &AssistRecord) -> std::io::Result<()> {
    crate::disk::rotating::append_rotating_jsonl(&log_path(&logs_dir()), MAX_BYTES, record)
}

pub fn record_tier_fallbacks(identities: &[crate::store::writer::AgentLaunchIdentity]) {
    for identity in identities {
        record_tier_fallback(
            &identity.kind,
            &identity.agent_id,
            Some(&identity.name),
            &identity.launch,
        );
    }
}

pub fn record_middleware_changes(identities: &[crate::store::writer::AgentLaunchIdentity]) {
    let at = Timestamp::now();
    for identity in identities {
        if let Some(record) = middleware_change_record(
            &identity.kind,
            &identity.agent_id,
            Some(&identity.name),
            &identity.launch,
            at,
        ) {
            append(&record);
        }
    }
}

fn middleware_change_record(
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    label: Option<&str>,
    launch: &crate::agents::LaunchParams,
    at: Timestamp,
) -> Option<AssistRecord> {
    let stamp = launch
        .middleware
        .as_ref()
        .filter(|stamp| stamp.records_assist())?;
    let profile = launch
        .profile
        .as_deref()
        .map(crate::config::public_profile_name)
        .map(str::to_owned)
        .unwrap_or_else(|| kind.to_string());
    Some(AssistRecord {
        at,
        assist: Assist::MiddlewareChange {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            label: label.map(str::to_owned),
            profile,
            changes: stamp.changes.clone(),
            notes: stamp.notes.clone(),
        },
    })
}

pub fn record_tier_fallback(
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    label: Option<&str>,
    launch: &crate::agents::LaunchParams,
) {
    let Some(stamp) = launch.tier.as_ref().filter(|stamp| stamp.moved()) else {
        return;
    };
    append(&AssistRecord {
        at: Timestamp::now(),
        assist: Assist::TierFallback {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            label: label.map(str::to_owned),
            profile: launch.profile.clone().unwrap_or_else(|| kind.to_string()),
            tier: stamp.tier,
            model: stamp.model.clone(),
            skipped: stamp.skipped.clone(),
            unbuildable: stamp.unbuildable.clone(),
        },
    });
}

pub struct HeldAssistLog {
    reader: crate::disk::rotating::IncrementalFold<Vec<AssistRecord>>,
}

impl HeldAssistLog {
    pub fn new(state_root: &Path) -> Self {
        Self {
            reader: crate::disk::rotating::IncrementalFold::new(log_path(state_root)),
        }
    }

    pub fn refresh(&mut self) -> bool {
        let before = self.reader.state().len();
        let mut folded = false;
        let records = self.reader.refresh(|records, record: AssistRecord| {
            folded = true;
            let at = records.partition_point(|existing| existing.at <= record.at);
            records.insert(at, record);
        });
        folded || records.len() != before
    }

    pub fn records(&self) -> &[AssistRecord] {
        self.reader.state()
    }
}

pub fn recent(state_root: &Path, since: Option<Timestamp>) -> Vec<AssistRecord> {
    let mut records = Vec::new();
    crate::disk::rotating::visit_records(&log_path(state_root), |record: AssistRecord| {
        if since.is_none_or(|since| record.at >= since) {
            records.push(record);
        }
    });
    records.sort_by_key(|record| record.at);
    records
}

const fn first_attempt() -> u8 {
    1
}

fn append_to(state_root: &Path, record: &AssistRecord, max_bytes: u64) {
    crate::disk::rotating::append(&log_path(state_root), max_bytes, record);
}

#[cfg(test)]
mod tests;
