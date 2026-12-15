//! The normalized lifecycle observation and the scaffolding the adapters share.
//!
//! [`AgentLifecycleObservation`] is the single event shape every downstream
//! reducer reads (see [model.md](../../../../docs/internals/agents/model.md)); each
//! definition's hook capability may produce one. This module also owns the wiring
//! that is identical across adapters — worktree fields and the
//! payload-overrides-transcript pattern for the context gauge — so the
//! per-adapter code carries only its provider-specific mapping.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::debug;

use crate::agents::PermissionMode;
use crate::ids::{AgentSessionId, AskId, PaneId};
use crate::pane::{PaneRef, RuntimeOwner};

use super::background_script::BackgroundScriptReport;
use super::background_shell::BackgroundShellReport;
use super::context::reading::{
    CallSplit, ContextFill, ContextReading, DecodedReading, Occupancy, OccupancyMeasure,
    ReadingBasis, ReadingBody, ReadingShapeMarker, RetiredReading, decode_marked_reading,
    positive_window, round_percent,
};
use super::lifecycle::LifecycleSignal;
use super::optional_payload_string;

/// A provider session's origin, read from the session store head record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    /// A fresh `/clear` / `/new` conversation with no fork parent.
    Fresh,
    /// A persistent fork (`/fork`, `codex fork`) or a provider-death retry
    /// carrying a parent id.
    Forked,
    /// An ephemeral provider side conversation (`/btw`, `/side`) forked inside
    /// a live agent process. Never an agent: the store quarantines the id.
    SideConversation,
}

/// The agent that launched a top-level peer: its launch id, with session-id
/// fallback for launchless callers, and its provider kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchedBy {
    pub kind: crate::ids::AgentKind,
    pub agent_id: AgentSessionId,
}

/// Launch settings preserved verbatim, independent of provider observations.
/// A new field is set in `resume::resolve_posture_with_role` as well as in
/// `plan::finalize_agent_cell`: restart, fork, and resume reach the store through
/// the posture resolver, which writes this record without finalizing the cell.
/// The snapshot and the rollup cache carry this record, so a new field also
/// moves `SNAPSHOT_VERSION` and `ROLLUP_CACHE_VERSION`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRecord {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The canonical `Runtime::name()` of an explicitly chosen harness, omitted when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// The legacy `--agent <PROFILE|KIND>` override recorded by older binaries; read and carried
    /// through unconverted rows, omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Provider fast mode, replayed like `model`: `true` on, `false` forced off, omitted
    /// for auto. A record written before off was forced omits it for off too, and replays as
    /// auto, rendering nothing, as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    /// Provider code mode stamped when a conversation starts from a profile (fresh launch or
    /// molt): `true` on, `false` forced off, omitted for auto or records written before it was
    /// recorded. A recorded value wins on replay and survives bare fallback; an absent key
    /// follows the current profile on each relaunch without writing a value onto the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_mode: Option<bool>,
    /// Configured native compaction count in tokens, before the provider's runtime cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<u64>,
    /// The original loop launch section, replayed without rereading its task definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_section: Option<String>,
}

/// The replay-time harness recovered from a [`LaunchRecord`] on a session kind, plus any legacy
/// `LaunchRecord::agent` value discarded because it did not name a runtime of that kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayHarness {
    pub runtime: Option<super::Runtime>,
    pub discarded_legacy_agent: Option<String>,
}

impl LaunchRecord {
    pub fn replay_or_new(
        record: Option<&Self>,
        model: Option<&str>,
        effort: Option<&str>,
        fast: Option<bool>,
    ) -> Box<Self> {
        Box::new(record.cloned().unwrap_or_else(|| Self {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            harness: None,
            agent: None,
            fast,
            code_mode: None,
            auto_compact: None,
            loop_section: None,
        }))
    }

    /// Map a stored record and its session kind to the same-kind harness runtime to replay and
    /// any discarded legacy `agent` override value.
    pub fn replay_harness(&self, session_kind: &str) -> ReplayHarness {
        if let Some(harness) = self
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|raw| !raw.is_empty())
        {
            return ReplayHarness {
                runtime: super::find_runtime(harness).filter(|rt| rt.kind() == session_kind),
                discarded_legacy_agent: None,
            };
        }
        let Some(legacy) = self
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|raw| !raw.is_empty())
        else {
            return ReplayHarness::default();
        };
        match super::find_runtime(legacy) {
            Some(runtime) if runtime.kind() == session_kind => ReplayHarness {
                runtime: Some(runtime),
                discarded_legacy_agent: None,
            },
            _ => ReplayHarness {
                runtime: None,
                discarded_legacy_agent: Some(legacy.to_owned()),
            },
        }
    }
}

/// The model selected by the launch walk, independent of later hook observations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierStamp {
    pub tier: crate::config::tiers::ModelTier,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_tier: Option<crate::config::tiers::ModelTier>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<TierSkip>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbuildable: Vec<TierUnbuildable>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierUnbuildable {
    pub model: String,
    pub error: String,
}

pub struct TierPass<'a> {
    pub model: &'a str,
    pub reason: String,
    error: Option<&'a str>,
}

impl std::fmt::Display for TierPass<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.model, self.reason)?;
        if f.alternate()
            && let Some(error) = self.error
        {
            write!(f, ": {error}")?;
        }
        Ok(())
    }
}

impl TierStamp {
    /// Whether the walk passed any entry ahead of the chosen model.
    pub fn moved(&self) -> bool {
        !self.unbuildable.is_empty() || !self.skipped.is_empty()
    }

    /// Build passes, then usage passes; alternate display includes full build errors.
    pub fn passes(&self) -> impl Iterator<Item = TierPass<'_>> {
        self.unbuildable
            .iter()
            .map(|pass| TierPass {
                model: &pass.model,
                reason: "not buildable".to_owned(),
                error: Some(&pass.error),
            })
            .chain(self.skipped.iter().map(|pass| TierPass {
                model: &pass.model,
                reason: pass.reason.to_string(),
                error: None,
            }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierSkip {
    pub model: String,
    #[serde(flatten)]
    pub reason: TierSkipReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum TierSkipReason {
    LoggedOut,
    Exhausted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<jiff::Timestamp>,
    },
    DailyCap {
        spend_usd: serde_json::Number,
        cap_usd: serde_json::Number,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<super::BudgetWindow>,
    },
}

impl TierSkipReason {
    /// Window adjective (`"monthly"` or `"daily"`) for a [`Self::DailyCap`] entry.
    pub const fn cap_window_label(window: Option<super::BudgetWindow>) -> &'static str {
        if matches!(window, Some(super::BudgetWindow::Month)) {
            "monthly"
        } else {
            "daily"
        }
    }
}

impl std::fmt::Display for TierSkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LoggedOut => f.write_str("logged out"),
            Self::Exhausted { until: Some(until) } => write!(f, "exhausted until {until}"),
            Self::Exhausted { until: None } => f.write_str("exhausted"),
            Self::DailyCap {
                spend_usd,
                cap_usd,
                window,
            } => {
                let label = Self::cap_window_label(*window);
                write!(f, "{label} cap: ${spend_usd} of ${cap_usd}")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MiddlewareValue {
    String(String),
    Number(u64),
    Bool(bool),
}

impl std::fmt::Display for MiddlewareValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::String(value) => f.write_str(value),
            Self::Number(value) => write!(f, "{value}"),
            Self::Bool(value) => write!(f, "{value}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiddlewareFieldChange {
    pub field: String,
    #[serde(default)]
    pub before: Option<MiddlewareValue>,
    #[serde(default)]
    pub after: Option<MiddlewareValue>,
}

impl MiddlewareFieldChange {
    pub fn before_display(&self) -> String {
        self.before
            .as_ref()
            .map_or_else(|| "unset".to_owned(), ToString::to_string)
    }

    pub fn after_display(&self) -> String {
        self.after
            .as_ref()
            .map_or_else(|| "unset".to_owned(), ToString::to_string)
    }
}

#[derive(Clone, Debug, Default, Eq, Serialize, Deserialize)]
pub struct MiddlewareStamp {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<MiddlewareFieldChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(skip)]
    assist_pending: bool,
}

impl PartialEq for MiddlewareStamp {
    fn eq(&self, other: &Self) -> bool {
        self.changes == other.changes && self.notes == other.notes
    }
}

impl MiddlewareStamp {
    pub fn new(changes: Vec<MiddlewareFieldChange>, notes: Vec<String>) -> Self {
        Self {
            changes,
            notes,
            assist_pending: false,
        }
    }

    pub(crate) fn from_evaluation(changes: Vec<MiddlewareFieldChange>, notes: Vec<String>) -> Self {
        Self {
            changes,
            notes,
            assist_pending: true,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.notes.is_empty()
    }

    pub fn changed(&self) -> bool {
        !self.changes.is_empty()
    }

    pub fn records_assist(&self) -> bool {
        self.assist_pending && self.changed()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTier {
    Doorway,
    Repo,
    Machine,
}

impl WorkflowTier {
    pub fn allows_repo(self) -> bool {
        matches!(self, Self::Doorway | Self::Repo)
    }
}

/// The automation that started an agent, inherited by its launched children and peers.
///
/// Adding a variant makes an older binary drop the whole event that carries it, so the variants
/// grow only by optional, defaulted fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Automation {
    Loop,
    Workflow {
        workflow: String,
        step: String,
        /// The depth of the step's run ([`crate::store::workflow_run::Record::depth`]), which a
        /// run this agent or a peer or child it launched starts one deeper than; absent reads as
        /// 0, a run started before the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depth: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<WorkflowTier>,
    },
}

impl Automation {
    pub fn workflow_scope(&self) -> Option<(&str, &str)> {
        match self {
            Self::Loop => None,
            Self::Workflow { workflow, step, .. } => Some((workflow, step)),
        }
    }

    /// The depth a run this agent starts sits at: one past its step's run, 0 outside any
    /// workflow.
    pub fn workflow_depth(&self) -> u32 {
        match self {
            Self::Loop => 0,
            Self::Workflow { depth, .. } => depth.unwrap_or(0) + 1,
        }
    }
}

/// Who is told when a launched run settles, and the durable reporting choice of a peer launch.
/// `Launcher` is the serde default so stored rows and runs without `report_to` keep reporting.
/// `Nobody` is the default for persistent agent and team launches, and comes from `--report=false`
/// / `report: false` on a one-task run, workflow steps, or legacy subagent records: its answer is
/// never owed, so no digest lists it and no launcher waits on it.
///
/// Fleet report and hold predicates live in `harness::fleet` (`FleetRuns`, `owed_team_runs`,
/// `ended_team_runs`); run settlement, team settlement, receipts, and subagent notices read
/// `report_to` directly, so a change to it sweeps them:
///
/// ```text
/// rg -n 'report_to (==|!=)|\.report_to \{|match .*report_to' \
///   crates/rimz/src -g '!*tests*' -g '!**/tests/**'
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportTo {
    #[default]
    Launcher,
    Nobody,
}

impl ReportTo {
    pub(crate) const fn is_launcher(&self) -> bool {
        matches!(self, Self::Launcher)
    }

    /// Decide who a launch reports to: an explicit choice wins; else a launch under a loop fire
    /// reports; else a one-task run reports; else nobody.
    pub const fn resolve(explicit: Option<bool>, under_fire: bool, one_task: bool) -> Self {
        match explicit {
            Some(true) => Self::Launcher,
            Some(false) => Self::Nobody,
            None if under_fire || one_task => Self::Launcher,
            None => Self::Nobody,
        }
    }
}

/// Launcher-selected parameters shared by launch and lifecycle event payloads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<Automation>,
    /// Absolute host checkout displaced by empty-dir placement; absent when the key did not apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    /// Canonical host directories granted file access at launch and carried on every relaunch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_dirs: Vec<String>,
    /// The checkout had no folder-trust decision at launch, so empty-dir placement displaced it.
    /// Set at launch and carried on every relaunch without re-reading provider trust.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted_checkout: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub molted_from: Option<AgentSessionId>,
    /// The count of RimZ swaps of this agent the process runs under, passed
    /// through `RIMZ_AGENT_EPOCH`; absent is 0. A swap's reservation takes
    /// one past the highest epoch on its launch, and the fold reads it beside
    /// the observation's `launch_id` to fence a replaced process's late events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Box<LaunchRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<Box<TierStamp>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub middleware: Option<Box<MiddlewareStamp>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub labels: BTreeSet<String>,
    /// Parent launch id for a pane-backed `rimz subagents` child.
    ///
    /// Fall back to the parent session id when no launch id exists.
    ///
    /// Absent for peers and provider-native subagents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<AgentSessionId>,
    /// Provider kind of `parent_agent_id`. Launched children can cross
    /// provider kinds; provider-native children default to their own kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_kind: Option<crate::ids::AgentKind>,
    /// Launch generation from the human root. With a parent, `Some`
    /// distinguishes a pane-backed launched child from a provider-native,
    /// paneless subagent; without a parent, it tracks a top-level peer chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_depth: Option<u8>,
    /// The agent that launched this top-level peer. Absent for subagents,
    /// which name their launcher through `parent_agent_id`, and for launches
    /// from a human shell. It never nests, reaps, or cascades: it records
    /// launch lineage for the sidebar, `tasks`, and routing reports when
    /// `report_to` asks. Boxed to keep launch events compact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_by: Option<Box<LaunchedBy>>,
    /// Durable reporting choice stamped on a peer launch; absent means the launcher.
    #[serde(default, skip_serializing_if = "ReportTo::is_launcher")]
    pub report_to: ReportTo,
    /// The selected profile or fileless runtime variant, passed through
    /// `RIMZ_AGENT_PROFILE` and retained for posture replay. Used as the card
    /// handle when no role is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Profile lookup doorway when the launch's lineage does not identify it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_scope: Option<crate::config::effective::ProfileScope>,
    /// The provider account the process runs under. Store ignores this field on a launch request
    /// and stamps the allocated identity from its explicit login selection. `None` is the
    /// provider's own `default` home, including legacy rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<crate::ids::LoginName>,
    /// The requested permission mode after the kind's mapping, not the provider's granted mode.
    /// `None` means unknown: a legacy launch, a kind without a default, or raw permission flags.
    #[serde(flatten, with = "crate::agents::definition::durable_opt_mode")]
    pub mode: Option<PermissionMode>,
    /// A per-launch `--isolation` override of machine `agents.isolation`.
    /// Stored at launch and re-stamped by the resume wrapper's attach, so
    /// restart, fork, resume, and subagents reproduce it;
    /// `None` follows the profile default, then the machine setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::config::Isolation>,
    /// The team role the launcher selected, passed through
    /// `RIMZ_AGENT_ROLE`. The reducer projects it to the card handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The effective provider fast mode for this cell, stamped into `record`: `true` on,
    /// `false` forced off, omitted for auto, so auto launches keep their wire bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    /// The effective provider code mode for this cell, in the same three states as `fast`.
    /// Stamped into `record` only when a conversation starts from a profile (fresh launch or
    /// molt); relaunches carry the effective value without stamping a keyless record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_mode: Option<bool>,
    /// The launcher-selected dollar cap, passed through `RIMZ_AGENT_BUDGET`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<String>,
    /// The team name the launcher selected, passed through
    /// `RIMZ_TEAM`. It is role/cohort/resume identity; routing uses `channel`.
    /// Every agent cell of a team's layout carries it, a roleless profile cell
    /// included, so a rule for the team's seats also reads `role`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_task: Option<String>,
    /// The booking chain of the loop task whose fire launched this agent, nearest booker
    /// first, as the fire's run froze it. Every cell of the launch carries it, team members
    /// included, so a booking the agent makes later reads it here and never from the task's
    /// row, which the fire may have consumed or someone may have removed or replaced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loop_booked_by: Vec<LaunchedBy>,
    /// The `on` of the booking whose fire launched this agent, beside `loop_booked_by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_on: Option<crate::config::CheckOn>,
    /// The loop fire this agent was launched under (`harness::loop_task::read_fire_env`), on
    /// every cell of the launch. It is launch identity: restart and molt keep it, a resume
    /// keeps the row's, a fork drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_fire: Option<crate::ids::FireId>,
    /// The inline multi-agent launch cohort the launcher minted, passed through
    /// `RIMZ_LAUNCH_GROUP`. Team launches use `RIMZ_TEAM` as the cohort key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_group: Option<String>,
    /// The agent's order inside its launch cohort, passed through
    /// `RIMZ_LAUNCH_ORDINAL`. Team launches use role-list order; inline
    /// layouts use agent-cell order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_ordinal: Option<u32>,
    /// A lane name stamped by an older binary's launch or registration. A new
    /// event writes `lane` instead; this is read only for a lane-less row.
    #[serde(default, skip_serializing)]
    pub channel: Option<String>,
    /// The lane a fresh launch decided, copied by every relaunch. A row keeps
    /// the first lane an event brings it; one that does not decode reads as absent.
    #[serde(
        default,
        deserialize_with = "crate::ids::deserialize_lane_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub lane: Option<crate::ids::Lane>,
    /// Display ordinal within this kind for the current room incarnation.
    /// The reducer derives it when the event omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_ordinal: Option<u32>,
}

/// One provider-neutral parent candidate for a hook whose own session id may
/// belong to a subagent. The hook path supplies only already-observed durable
/// identity and pane-local paths; the adapter decides whether its native
/// transcript proves the child relation.
#[derive(Clone, Copy, Debug)]
pub struct SubagentCorrelationInput<'a> {
    pub child_agent_id: &'a AgentSessionId,
    pub child_workspace: Option<&'a Path>,
    pub parent_agent_id: &'a AgentSessionId,
    pub parent_workspace: Option<&'a Path>,
    pub parent_transcript_path: Option<&'a Path>,
    /// The login environment the hook frame ran under.
    pub login_env: &'a std::collections::BTreeMap<String, String>,
}

/// Display metadata recovered together with a provider-validated child
/// relation. Durable parent identity remains the hook path's responsibility.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentCorrelation {
    pub agent_name: Option<String>,
    pub role: Option<String>,
    pub task: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
}

/// One root turn whose durable provider transcript may name spawned children.
/// The hook path supplies the already-observed parent identity and paths; the
/// adapter validates its native transcript before returning any relation.
#[derive(Clone, Copy, Debug)]
pub struct SubagentSpawnInput<'a> {
    pub parent_agent_id: &'a AgentSessionId,
    pub parent_transcript_path: Option<&'a Path>,
    pub parent_workspace: Option<&'a Path>,
    /// The login environment the hook frame ran under.
    pub login_env: &'a std::collections::BTreeMap<String, String>,
}

/// One child recovered from validated provider-owned evidence.
///
/// `finished` is `true` when the provider evidence proves the child has
/// finished (a completed subagent tool result, a completed/interrupted child
/// record), and `false` when the evidence records only a spawn
/// acknowledgement for a child that may still be running.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnedSubagent {
    pub child_agent_id: AgentSessionId,
    pub agent_name: Option<String>,
    pub role: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub usage: AgentUsageSummary,
    pub finished: bool,
    pub interrupted: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentUsageSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// The model's published total, read beside `context_window`.
    /// A display label only, never a threshold denominator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_capacity: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_tokens: Option<u64>,
    /// The child's whole-run total as reported by the provider, never a
    /// per-call or window figure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_write_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fresh_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reading_shape: Option<ReadingShapeMarker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_pct_exact: Option<f64>,
    #[serde(default, skip_serializing_if = "is_false")]
    reading_is_estimate: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    reading_cleared: bool,
}

impl AgentUsageSummary {
    pub(crate) fn from_reading(reading: ContextReading) -> Self {
        let mut usage = Self::default();
        usage.write_reading(reading);
        usage
    }

    pub(crate) fn cleared() -> Self {
        Self {
            reading_cleared: true,
            ..Self::default()
        }
    }

    pub(crate) const fn is_reading_cleared(&self) -> bool {
        self.reading_cleared
    }

    pub(crate) const fn has_marked_reading(&self) -> bool {
        self.reading_shape.is_some()
    }

    #[cfg(test)]
    pub(crate) const fn reading_shape(&self) -> Option<ReadingShapeMarker> {
        self.reading_shape
    }

    pub(crate) fn with_context_window(mut self, window: Option<u64>) -> Self {
        self.context_window = window;
        self
    }

    pub(crate) fn with_run_total_tokens(mut self, total: Option<u64>) -> Self {
        self.run_total_tokens = total;
        self
    }

    #[cfg(test)]
    pub(crate) fn from_call_split(
        fresh: Option<u64>,
        cache_write: Option<u64>,
        cache_read: Option<u64>,
        output: Option<u64>,
    ) -> Self {
        let mut usage = Self::default();
        usage.set_call_split(fresh, cache_write, cache_read, output);
        usage
    }

    #[cfg(test)]
    pub(crate) fn from_tokens(tokens: u64) -> Self {
        let mut usage = Self::default();
        usage.set_tokens(tokens);
        usage
    }

    #[cfg(test)]
    pub(crate) fn from_percent(percent: u8) -> Self {
        let mut usage = Self::default();
        usage.set_percent(percent);
        usage
    }

    #[cfg(test)]
    pub(crate) fn set_call_split(
        &mut self,
        fresh: Option<u64>,
        cache_write: Option<u64>,
        cache_read: Option<u64>,
        output: Option<u64>,
    ) {
        let call = CallSplit::new(fresh, cache_write, cache_read, output)
            .expect("test call split must include an input bucket");
        self.write_reading(ContextReading::from_call(call, jiff::Timestamp::UNIX_EPOCH));
    }

    #[cfg(test)]
    pub(crate) fn set_tokens(&mut self, tokens: u64) {
        self.write_reading(ContextReading::occupancy_only(
            Occupancy::tokens(tokens),
            OccupancyMeasure::CallInput,
            jiff::Timestamp::UNIX_EPOCH,
        ));
    }

    #[cfg(test)]
    pub(crate) fn set_percent(&mut self, percent: u8) {
        self.write_reading(ContextReading::occupancy_only(
            Occupancy::percent_u8(percent),
            OccupancyMeasure::ProviderFigure,
            jiff::Timestamp::UNIX_EPOCH,
        ));
    }

    #[cfg(test)]
    pub(crate) fn reading_tokens(&self) -> Option<u64> {
        self.reading().and_then(ContextReading::occupancy_tokens)
    }

    #[cfg(test)]
    pub(crate) fn reading_percent(&self) -> Option<u8> {
        self.reading().and_then(|reading| {
            reading
                .occupancy_percent()
                .or_else(|| reading.companion_percent())
                .map(round_percent)
        })
    }

    #[cfg(test)]
    pub(crate) fn reading_call(&self) -> Option<CallSplit> {
        self.reading().and_then(ContextReading::call)
    }

    fn raw_call_split(&self) -> Option<CallSplit> {
        CallSplit::new(
            self.fresh_input_tokens,
            self.cache_write_input_tokens,
            self.cache_read_input_tokens,
            self.output_tokens,
        )
    }

    pub(in crate::agents) fn decode_reading(&self, observed_at: jiff::Timestamp) -> DecodedReading {
        if self.reading_cleared {
            return DecodedReading::default();
        }
        let raw_call = self.raw_call_split();
        let pct = self
            .context_pct_exact
            .and_then(Occupancy::percent)
            .or_else(|| self.context_pct.map(Occupancy::percent_u8));
        let occ = self.total_tokens.map(Occupancy::tokens).or(pct);
        if let Some(marker) = self.reading_shape {
            let basis = if self.reading_is_estimate {
                ReadingBasis::PostCompactionEstimate
            } else {
                ReadingBasis::Measured
            };
            return DecodedReading {
                reading: decode_marked_reading(
                    marker,
                    occ,
                    raw_call,
                    self.context_pct_exact,
                    basis,
                    observed_at,
                ),
                unpaired_call: None,
            };
        }
        let basis = if self.reading_is_estimate {
            ReadingBasis::PostCompactionEstimate
        } else {
            ReadingBasis::Measured
        };
        let companion_percent = positive_window(self.context_window)
            .is_none()
            .then(|| pct.and_then(Occupancy::as_percent))
            .flatten();
        match (raw_call, self.total_tokens, pct) {
            (Some(call), _, _) => DecodedReading {
                reading: Some(
                    ContextReading::from_call(call, observed_at)
                        .with_optional_companion_percent(companion_percent),
                ),
                unpaired_call: None,
            },
            (None, Some(total), _) => DecodedReading {
                reading: Some(
                    ContextReading::occupancy_only_with_basis(
                        Occupancy::tokens(total),
                        OccupancyMeasure::ProviderFigure,
                        observed_at,
                        basis,
                    )
                    .with_optional_companion_percent(companion_percent),
                ),
                unpaired_call: None,
            },
            (None, None, Some(pct)) => DecodedReading {
                reading: Some(ContextReading::occupancy_only_with_basis(
                    pct,
                    OccupancyMeasure::ProviderFigure,
                    observed_at,
                    basis,
                )),
                unpaired_call: None,
            },
            (None, None, None) => DecodedReading::default(),
        }
    }

    pub fn reading(&self) -> Option<ContextReading> {
        self.decode_reading(jiff::Timestamp::UNIX_EPOCH).reading
    }

    pub(crate) fn clear_reading(&mut self) {
        self.context_pct = None;
        self.total_tokens = None;
        self.cache_read_input_tokens = None;
        self.cache_write_input_tokens = None;
        self.fresh_input_tokens = None;
        self.output_tokens = None;
        self.reading_shape = None;
        self.context_pct_exact = None;
        self.reading_is_estimate = false;
        self.reading_cleared = false;
    }

    pub(crate) fn write_reading(&mut self, reading: ContextReading) {
        self.clear_reading();
        self.reading_shape = Some(reading.shape_marker());
        self.reading_is_estimate = reading.is_estimate();
        match reading.body() {
            ReadingBody::Call(call) => {
                self.write_call_fields(call);
                self.total_tokens = Some(call.input_tokens());
            }
            ReadingBody::ProviderAndCall { occupancy, call } => {
                self.write_call_fields(call);
                self.write_occupancy_fields(occupancy);
            }
            ReadingBody::OccupancyOnly { occupancy, .. } => {
                self.write_occupancy_fields(occupancy);
            }
        }
        if let Some(percent) = reading.companion_percent() {
            self.context_pct_exact = Some(percent);
            self.context_pct = Some(round_percent(percent));
        }
    }

    fn write_call_fields(&mut self, call: CallSplit) {
        self.fresh_input_tokens = call.raw_fresh_input();
        self.cache_write_input_tokens = call.raw_cache_write();
        self.cache_read_input_tokens = call.raw_cache_read();
        self.output_tokens = call.raw_output();
    }

    fn write_occupancy_fields(&mut self, occupancy: Occupancy) {
        if let Some(tokens) = occupancy.as_tokens() {
            self.total_tokens = Some(tokens);
        } else if let Some(percent) = occupancy.as_percent() {
            self.context_pct_exact = Some(percent);
            self.context_pct = occupancy.rounded_percent();
        }
    }

    pub(crate) fn same_provider_facts(&self, other: &Self) -> bool {
        self.reading() == other.reading()
            && self.reading_cleared == other.reading_cleared
            && self.context_window == other.context_window
            && self.context_capacity == other.context_capacity
            && self.run_total_tokens == other.run_total_tokens
    }

    pub(crate) fn merge(&self, prior: Option<&Self>, default_window: Option<u64>) -> Self {
        let prior = prior.cloned().unwrap_or_default();
        let (context_window, context_capacity) = if self.context_window.is_some() {
            (self.context_window, self.context_capacity)
        } else {
            (prior.context_window, prior.context_capacity)
        };
        let run_total_tokens = self.run_total_tokens.or(prior.run_total_tokens);
        let incoming_has_reading = self.reading().is_some();
        let mut merged = if self.reading_cleared {
            Self {
                context_window,
                context_capacity,
                run_total_tokens,
                ..Self::default()
            }
        } else if incoming_has_reading {
            Self {
                context_pct: self.context_pct,
                context_window,
                context_capacity,
                total_tokens: self.total_tokens,
                run_total_tokens,
                cache_read_input_tokens: self.cache_read_input_tokens,
                cache_write_input_tokens: self.cache_write_input_tokens,
                fresh_input_tokens: self.fresh_input_tokens,
                output_tokens: self.output_tokens,
                reading_shape: self.reading_shape,
                context_pct_exact: self.context_pct_exact,
                reading_is_estimate: self.reading_is_estimate,
                reading_cleared: false,
            }
        } else {
            Self {
                context_pct: None,
                context_window,
                context_capacity,
                total_tokens: prior.total_tokens,
                run_total_tokens,
                cache_read_input_tokens: prior.cache_read_input_tokens,
                cache_write_input_tokens: prior.cache_write_input_tokens,
                fresh_input_tokens: prior.fresh_input_tokens,
                output_tokens: prior.output_tokens,
                reading_shape: prior.reading_shape,
                context_pct_exact: prior.context_pct_exact,
                reading_is_estimate: prior.reading_is_estimate,
                reading_cleared: false,
            }
        };
        let derived_pct = |usage: &Self| {
            let reading = usage.reading()?;
            let window = if reading.occupancy_tokens().is_some() {
                usage.context_window.or(default_window)
            } else {
                usage.context_window
            };
            ContextFill::from_reading(reading, window).display_percent()
        };
        merged.context_pct = if self.reading_cleared {
            None
        } else if incoming_has_reading {
            self.context_pct.or_else(|| derived_pct(&merged))
        } else if self.context_window.is_some() {
            derived_pct(&merged).or(prior.context_pct)
        } else {
            prior.context_pct.or_else(|| derived_pct(&merged))
        };
        merged
    }
}

/// Non-blocking questions queued, answered, or cleared alongside a lifecycle signal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskQueueEdit {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_all: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<QueuedQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered: Vec<AnsweredQuestion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<AskId>,
    pub native_key: String,
    pub detail: String,
    pub question: crate::transcript::AskQuestion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnsweredQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<AskId>,
    pub native_key: String,
    pub answer: String,
}

/// One lifecycle observation: the agent-agnostic [`LifecycleSignal`] a native
/// event carries plus the enrichment it reports. A definition's hook capability attaches it
/// to the decoded hook so the Store can record an `agent.lifecycle` event
/// without each adapter touching durable state. The status is *derived* from
/// the signal through `AgentState::transition`, never decided by the adapter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentLifecycleObservation {
    /// Only `Some(true)` claims this conversation is on screen in its client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_screen: Option<bool>,
    /// `Some(true)` reports current state through `Registered` or `TurnStarted`, not an edge.
    /// A snapshot `TurnStarted` with a prompt reports one the agent took in mid-turn: it
    /// confirms the matching sent messages without opening a turn. Prompts queued behind a
    /// standalone compaction instead leave this unset so they arrive as a real `TurnStarted`
    /// edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_snapshot: Option<bool>,
    /// Agent-supplied session/process identifier (e.g. Claude `session_id`,
    /// Codex root `session_id`, or Codex subagent `agent_id`). The CLI uses
    /// this as the `agent_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentSessionId>,
    /// RimZ-minted durable card name. Launchers pass this through
    /// `RIMZ_AGENT_NAME`; hand-launched agents get a deterministic fallback
    /// during reduction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// The RimZ launch the observing process ran under, from the hook's
    /// captured `RIMZ_AGENT_ID`; root sessions only. Read with `launch.epoch`
    /// as the event's stamp by the fold's fences alone: it never assigns a
    /// row's launch identity. Older events and hand-launched agents leave it
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    #[serde(flatten)]
    pub launch: LaunchParams,
    /// The agent-agnostic lifecycle intent this event carries. The reducer and
    /// the ingestion path share the `AgentState::transition` decision;
    /// the adapter no longer decides a final [`AgentStatus`](crate::agents::AgentStatus).
    pub signal: LifecycleSignal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_outcome: Option<super::SubagentOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<super::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_queue: Option<AskQueueEdit>,
    /// Process identity observed by the hook runner. The sidebar uses this
    /// best-effort liveness marker to suppress stale store overlays when the
    /// process disappears.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_pid: Option<u32>,
    /// Opaque provider account fingerprint observed at registration, using the
    /// same digest as the account-usage probe. Never contains the credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_process_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_owner: Option<RuntimeOwner>,
    /// Optional absolute worktree path observed from the agent payload or
    /// filled by the CLI from the current RimZ workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// Optional worktree branch label observed from the payload, surfaced in
    /// the sidebar's worktree grouping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    /// Display-only task definition. It never drives routing or decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The user's latest prompt for this session, carried only by the
    /// prompt-bearing event. The reducer persists it (unlike the activity-bound
    /// `task`), so the sidebar can label an unnamed session by its prompt once
    /// the turn ends, until a real session name exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<super::SanitizedPrompt>,
    /// Adapter-reported durable card label, such as a native session title or
    /// a subagent task description. The reducer carries the latest value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The transcript path the agent names for this session, when the adapter
    /// has one. Carry-forward enrichment; readers use it for traceability and
    /// sidecar refresh hints, never as routing truth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// Provider-reported session lineage from the Codex rollout head or Claude
    /// `SessionStart` source, carried forward so the rollup projection can
    /// collapse the superseded same-pane `/clear` conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    /// The predecessor root condensed into this session, set only from
    /// provider evidence that compaction created a successor session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_from: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_evidence: Option<RetiredReading>,
    /// Token and context enrichment, flattened to preserve lifecycle event
    /// compatibility.
    #[serde(default, flatten)]
    pub usage: AgentUsageSummary,
    /// Normalized multiplexer pane id the agent process is running inside,
    /// read from the per-pane env var the mux exports (`TMUX_PANE` or
    /// `ZELLIJ_PANE_ID`). Lets the sidebar bind each agent row to its actual
    /// pane when two agents of the same kind share one worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    /// Full pane identity observed from the live pane frame when the hook can
    /// resolve it. This durable stamp lets runtime liveness key daemon-routed
    /// sessions to the in-pane process rather than the shared daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_stamp: Option<PaneRef>,
    /// The root session id this observation's agent is a *child* of, set on
    /// every hook that carries a distinct child and parent identity. `None` for
    /// root agents. Identity lifetime in the reducer, so a child row links to
    /// its parent row by `(kind, parent_agent_id)` for the whole child's life.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<AgentSessionId>,
    /// What this hook proves about the session's background shells. Absent
    /// leaves the folded list unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_shells: Option<BackgroundShellReport>,
    /// What this hook proves about the session's background scripts. Absent
    /// leaves the folded list unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_scripts: Option<BackgroundScriptReport>,
    /// The ask this hook opens was raised by a call inside a running script, which
    /// waits on it: the fold marks each listed script held by the ask.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub script_ask: bool,
}

impl AgentLifecycleObservation {
    pub fn new(agent_id: Option<AgentSessionId>, signal: LifecycleSignal) -> Self {
        Self {
            agent_id,
            on_screen: None,
            state_snapshot: None,
            agent_name: None,
            launch_id: None,
            launch: LaunchParams::default(),
            signal,
            subagent_outcome: None,
            end_reason: None,
            ask_queue: None,
            agent_pid: None,
            account_key: None,
            agent_process_start: None,
            runtime_owner: None,
            worktree_path: None,
            worktree_branch: None,
            task: None,
            prompt: None,
            description: None,
            transcript_path: None,
            origin: None,
            compacted_from: None,
            retired_context_tokens: None,
            compaction_evidence: None,
            usage: AgentUsageSummary::default(),
            pane_id: None,
            pane_stamp: None,
            parent_agent_id: None,
            background_shells: None,
            background_scripts: None,
            script_ask: false,
        }
    }

    /// Whether this observation reports current state rather than an edge:
    /// the one reading of the raw `state_snapshot` bit.
    pub fn is_state_snapshot(&self) -> bool {
        self.state_snapshot == Some(true)
    }

    pub const ASK_CALL_RESOLVED_EVENT: &'static str = "AskCallResolved";

    pub fn assign_ask_ids<S: std::borrow::Borrow<super::AgentState>>(
        &mut self,
        prior_state: impl FnOnce(&AgentSessionId) -> Option<S>,
    ) {
        if let LifecycleSignal::AwaitingInput { ask_id, .. } = &mut self.signal {
            ask_id.get_or_insert_with(crate::ids::AskId::new);
        }
        if let Some(edit) = &mut self.ask_queue {
            let prior = self.agent_id.as_ref().and_then(prior_state);
            let find_id = |key: &str| {
                prior
                    .as_ref()?
                    .borrow()
                    .queued_asks
                    .iter()
                    .find(|ask| ask.native_key == key)
                    .map(|ask| ask.id.clone())
            };
            for question in &mut edit.queued {
                question.ask_id =
                    Some(find_id(&question.native_key).unwrap_or_else(crate::ids::AskId::new));
            }
            for answer in &mut edit.answered {
                answer.ask_id = find_id(&answer.native_key);
            }
        }
    }

    pub fn resolved_keyed_ask<S: std::borrow::Borrow<super::AgentState>>(
        &self,
        agent: &super::AgentDefinition,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
        prior_state: impl FnOnce(&AgentSessionId) -> Option<S>,
    ) -> Option<Self> {
        let incoming_key = match &self.signal {
            LifecycleSignal::ToolUsed {
                native_key: Some(key),
                ..
            } => Some(key),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: true,
                ..
            } => None,
            _ => return None,
        };
        // A child's tool never answers its parent's ask on this path: Store
        // derives that edge from the child observation itself.
        if self.parent_agent_id.is_some() {
            return None;
        }
        let agent_id = self.agent_id.as_ref()?;
        let open_key = prior_state(agent_id)
            .filter(|state| state.borrow().status == super::AgentStatus::Waiting)
            .and_then(|state| state.borrow().open_ask.as_ref()?.native_key.clone())?;
        if incoming_key == Some(&open_key)
            || !agent.tool_call_resolved(payload, &open_key, login_env)
        {
            return None;
        }
        Some(Self::new(
            Some(agent_id.clone()),
            LifecycleSignal::ToolUsed {
                effect: super::lifecycle::ToolEffect::Observed,
                name: None,
                native_key: Some(open_key),
                turn_id: None,
            },
        ))
    }

    pub fn ask_queue_transcript_entries(
        &self,
        include_queued: bool,
        mut make_entry: impl FnMut(
            crate::transcript::TranscriptKind,
            String,
        ) -> crate::transcript::TranscriptEntry,
        mut is_auto_approved: impl FnMut(&crate::ids::AskId) -> bool,
    ) -> (
        Vec<crate::transcript::TranscriptEntry>,
        Vec<crate::transcript::TranscriptEntry>,
    ) {
        let Some(edit) = &self.ask_queue else {
            return (Vec::new(), Vec::new());
        };
        let mut asks = Vec::new();
        if include_queued {
            for question in &edit.queued {
                let mut entry = make_entry(crate::transcript::TranscriptKind::Ask, String::new());
                entry.id = question.ask_id.clone();
                entry.questions = vec![question.question.clone()];
                asks.push(entry);
            }
        }
        let mut answers = Vec::new();
        for answer in &edit.answered {
            let Some(id) = &answer.ask_id else { continue };
            let mut entry = make_entry(
                crate::transcript::TranscriptKind::Answer,
                answer.answer.clone(),
            );
            entry.id = Some(id.clone());
            let from = if is_auto_approved(id) {
                crate::transcript::HARNESS_FROM
            } else {
                crate::transcript::HUMAN_FROM
            };
            entry.from = Some(from.to_owned());
            entry.answers = vec![crate::transcript::AskAnswer {
                question: None,
                chosen: vec![answer.answer.clone()],
                note: None,
            }];
            answers.push(entry);
        }
        (asks, answers)
    }

    pub fn blocking_ask_transcript_entry(
        &self,
        assistant_message: Option<&str>,
        questions: &[crate::transcript::AskQuestion],
        make_entry: impl FnOnce(
            crate::transcript::TranscriptKind,
            String,
        ) -> crate::transcript::TranscriptEntry,
    ) -> Option<crate::transcript::TranscriptEntry> {
        if self.parent_agent_id.is_some() || questions.is_empty() {
            return None;
        }
        let LifecycleSignal::AwaitingInput { ask_id, .. } = &self.signal else {
            return None;
        };
        let mut entry = make_entry(
            crate::transcript::TranscriptKind::Ask,
            assistant_message.unwrap_or_default().trim().to_owned(),
        );
        entry.id = ask_id.clone();
        entry.questions = questions.to_vec();
        Some(entry)
    }

    /// Fill the worktree fields every adapter reads identically from the payload
    /// (`worktree_path` falls back to `cwd`). Returns `self` for chaining off
    /// [`new`](Self::new).
    pub(crate) fn with_worktree_from_payload(mut self, payload: &Value) -> Self {
        self.worktree_path = optional_payload_string(payload, &["worktree_path", "cwd"]);
        self.worktree_branch = optional_payload_string(payload, &["worktree_branch"]);
        self
    }

    pub fn spawned_subagents<E: std::borrow::Borrow<BTreeMap<String, String>>>(
        &self,
        agent: &super::AgentDefinition,
        default_workspace: Option<&Path>,
        login_env: impl FnOnce() -> E,
    ) -> Vec<SpawnedSubagent> {
        if self.parent_agent_id.is_some()
            || !matches!(
                self.signal,
                LifecycleSignal::ToolUsed { .. } | LifecycleSignal::TurnEnded { .. }
            )
        {
            return Vec::new();
        }
        let Some(parent_id) = self.agent_id.as_ref() else {
            return Vec::new();
        };
        let login_env = login_env();
        agent.spawned_subagents(SubagentSpawnInput {
            parent_agent_id: parent_id,
            parent_transcript_path: self.transcript_path.as_deref().map(Path::new),
            parent_workspace: self
                .worktree_path
                .as_deref()
                .map(Path::new)
                .or(default_workspace),
            login_env: login_env.borrow(),
        })
    }

    /// Join a hook's session to its parent: a known provider-native child by its row, whatever the
    /// signal and state snapshots included, else a new one by its parent's transcript among the
    /// roots on its pane. A hook the adapter reports as a native subagent's opener
    /// (`HookOutput::opens_native_subagent`) that no transcript joins yet takes the one live root
    /// of its kind on its pane as parent when that root runs in the hook's workspace, and joins
    /// nothing when that root is absent, not unique, or elsewhere; the parent's reverse pass later
    /// fills its spawn metadata.
    pub fn correlate_subagent<'a, I, E>(
        &mut self,
        agent: &super::AgentDefinition,
        prior_agents: I,
        default_workspace: &Path,
        opens_native_subagent: bool,
        login_env: impl FnOnce() -> E,
    ) where
        I: IntoIterator<Item = &'a super::AgentState>,
        I::IntoIter: Clone,
        E: std::borrow::Borrow<BTreeMap<String, String>>,
    {
        self.correlate_subagent_inner(
            agent,
            prior_agents,
            default_workspace,
            opens_native_subagent,
            login_env,
        );
        if !matches!(self.signal, LifecycleSignal::SubagentStopped { .. }) {
            self.subagent_outcome = None;
        }
        if self.parent_agent_id.is_some() || !matches!(self.signal, LifecycleSignal::Ended) {
            self.end_reason = None;
        }
    }

    fn correlate_subagent_inner<'a, I, E>(
        &mut self,
        agent: &super::AgentDefinition,
        prior_agents: I,
        default_workspace: &Path,
        opens_native_subagent: bool,
        login_env: impl FnOnce() -> E,
    ) where
        I: IntoIterator<Item = &'a super::AgentState>,
        I::IntoIter: Clone,
        E: std::borrow::Borrow<BTreeMap<String, String>>,
    {
        if self.parent_agent_id.is_some() {
            return;
        }
        let Some(child_id) = self.agent_id.clone() else {
            return;
        };
        let prior_iter = prior_agents.into_iter();
        let prior_state = prior_iter
            .clone()
            .find(|state| state.kind == agent.spec().kind && state.agent_id == child_id);
        // Pane-backed launched children keep ordinary multi-turn lifecycle and run
        // completion semantics. Their durable parent stamp is carried by the
        // rollup; only provider-native children normalize root turn signals into
        // subagent signals here.
        if prior_state.is_some_and(|state| state.launch_depth.is_some()) {
            return;
        }
        if let Some(parent_id) = prior_state
            .and_then(|state| state.parent_agent_id.clone())
            .filter(|parent_id| *parent_id != child_id)
        {
            self.parent_agent_id = Some(parent_id);
            if !self.is_state_snapshot() {
                normalize_correlated_subagent_signal(self);
            }
            return;
        }
        if self.is_state_snapshot()
            || !matches!(
                self.signal,
                LifecycleSignal::TurnStarted { .. }
                    | LifecycleSignal::TurnEnded {
                        parked_on_background: false,
                        ..
                    }
            )
        {
            return;
        }
        let (Some(pane_id), Some(child_workspace)) = (
            self.pane_id.as_ref(),
            self.worktree_path.as_deref().map(Path::new),
        ) else {
            return;
        };
        let mut candidates = prior_iter
            .filter(|state| {
                state.kind.as_str() == agent.spec().kind
                    && state.agent_id != child_id
                    && state
                        .pane
                        .as_ref()
                        .is_some_and(|pane| pane.pane_id == *pane_id)
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|state| std::cmp::Reverse(state.last_activity));
        let parent_workspace = |candidate: &super::AgentState| {
            candidate
                .worktree_path
                .as_deref()
                .map_or_else(|| default_workspace.to_path_buf(), PathBuf::from)
        };
        let pane_root = {
            let mut live_roots = candidates.iter().filter(|state| {
                state.parent_agent_id.is_none()
                    && state.ended_at.is_none()
                    && !state.agent_id.is_provisional()
            });
            match (live_roots.next(), live_roots.next()) {
                (Some(root), None)
                    if opens_native_subagent
                        && same_canonical_path(child_workspace, &parent_workspace(root)) =>
                {
                    Some(root.agent_id.clone())
                }
                _ => None,
            }
        };
        if candidates.len() > MAX_SUBAGENT_PARENT_CANDIDATES {
            debug!(
                kind = agent.spec().kind,
                child_id = child_id.as_str(),
                candidates = candidates.len(),
                "lifecycle: skipped the subagent transcript scan because the pane-local parent set exceeded its bound",
            );
            candidates.clear();
        }

        let matched = if !candidates.is_empty() {
            let login_env = login_env();
            let login_env = login_env.borrow();
            let mut matched = candidates.into_iter().filter_map(|candidate| {
                let candidate_workspace = parent_workspace(candidate);
                let correlation = agent.correlate_subagent(SubagentCorrelationInput {
                    child_agent_id: &child_id,
                    child_workspace: Some(child_workspace),
                    parent_agent_id: &candidate.agent_id,
                    parent_workspace: Some(&candidate_workspace),
                    parent_transcript_path: candidate.transcript_path.as_deref().map(Path::new),
                    login_env,
                })?;
                let root_parent = candidate
                    .parent_agent_id
                    .as_ref()
                    .unwrap_or(&candidate.agent_id)
                    .clone();
                let root_parent_kind = candidate
                    .parent_agent_kind
                    .as_ref()
                    .unwrap_or(&candidate.kind)
                    .clone();
                (root_parent != child_id).then_some((root_parent, root_parent_kind, correlation))
            });
            match (matched.next(), matched.next()) {
                (Some(hit), None) => Some(hit),
                (Some(_), Some(_)) => {
                    debug!(
                        kind = agent.spec().kind,
                        child_id = child_id.as_str(),
                        "lifecycle: ambiguous pane-local subagent parents — correlation quarantined",
                    );
                    return;
                }
                (None, _) => None,
            }
        } else {
            None
        };
        let Some((parent_id, parent_kind, correlation)) = matched else {
            if let Some(parent_id) = pane_root {
                self.parent_agent_id = Some(parent_id);
                normalize_correlated_subagent_signal(self);
            }
            return;
        };
        self.parent_agent_id = Some(parent_id);
        if parent_kind.as_str() != agent.spec().kind {
            self.launch.parent_agent_kind = Some(parent_kind);
        }
        self.agent_name = correlation.agent_name;
        self.launch.role = correlation.role;
        self.task = correlation.task;
        self.prompt = super::SanitizedPrompt::new(correlation.prompt.as_deref());
        self.launch.model = correlation.model;
        normalize_correlated_subagent_signal(self);
    }
}

const MAX_SUBAGENT_PARENT_CANDIDATES: usize = 64;

/// Whether `a` and `b` name one directory; a path that does not resolve matches nothing, as
/// the transcript join refuses it.
fn same_canonical_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn normalize_correlated_subagent_signal(observation: &mut AgentLifecycleObservation) {
    observation.signal = match observation.signal {
        LifecycleSignal::TurnStarted { .. } => LifecycleSignal::SubagentStarted,
        LifecycleSignal::TurnEnded {
            errored,
            parked_on_background: false,
            ..
        } => LifecycleSignal::SubagentStopped { errored },
        ref signal => signal.clone(),
    };
}

/// An authoritative context-window percentage stamped on the payload
/// (`context_pct` / `context_window_pct`, clamped to `0..=100`), else the
/// `fallback`. Pi's extension stamps its in-process gauge on every envelope and
/// is the one adapter that reports a percentage directly; Claude and Codex omit
/// it and let the snapshot fold derive the gauge from tokens over the resolved
/// window, so the bar can never disagree with the window it is drawn against.
pub(in crate::agents) fn payload_context_pct(payload: &Value, fallback: Option<u8>) -> Option<u8> {
    payload
        .get("context_pct")
        .or_else(|| payload.get("context_window_pct"))
        .and_then(Value::as_u64)
        .map(|pct| pct.min(100) as u8)
        .or(fallback)
}

/// Resolve cumulative token usage: an explicit payload field wins
/// (`total_tokens` / `token_count`), else the transcript-derived `fallback`.
pub(in crate::agents) fn payload_total_tokens(
    payload: &Value,
    fallback: Option<u64>,
) -> Option<u64> {
    payload
        .get("total_tokens")
        .or_else(|| payload.get("token_count"))
        .and_then(Value::as_u64)
        .or(fallback)
}

const NON_MODE_CONTEXT_OBSERVATION_KEYS: &[&str] = &[
    "model",
    "model_provider",
    "provider",
    "effort",
    "rate_limits",
    "total_cost_usd",
    "context_window",
    "total_tokens",
    "context_pct",
];

/// Whether a hook payload carries any canonical context observation field.
/// Presence is evidence even when the provider explicitly reports JSON null.
pub(in crate::agents) fn payload_has_context_observation(payload: &Value) -> bool {
    payload_has_non_mode_context_observation(payload) || payload.get("permission_mode").is_some()
}

pub(in crate::agents) fn payload_has_non_mode_context_observation(payload: &Value) -> bool {
    NON_MODE_CONTEXT_OBSERVATION_KEYS
        .iter()
        .any(|key| payload.get(key).is_some())
}

#[cfg(test)]
mod tests;
