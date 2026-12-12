//! Sidebar view-model assembly: the `Sidebar*` renderer contract and the
//! grouping, ranking, capping, and status projection that fills it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tracing::debug;

use super::fold::ResumeOutcome;
#[cfg(test)]
use super::fold::agent_rollup_with_carryover;
use super::panes::SidebarOwnView;
use super::row::{PaneAgent, SidebarRow};
use crate::agents::AgentState;
use crate::agents::SpendTally;
use crate::agents::context::record::AgentContextRecord;
use crate::ids::{AgentKind, AgentSessionId, PaneId, WorkspaceId};
#[cfg(test)]
use crate::store::event::EventEnvelope;
use crate::store::event_log::{self};
use crate::store::subagent_context::SubagentContextRecord;
use crate::workspace::RootClass;

mod aggregate;
mod budget;
mod layout;
mod live;
mod model;
mod providers;
mod reap;
mod rows;
mod score;

use providers::format_plan_label;
pub(crate) use providers::sort_windows;

pub(crate) use budget::{
    BalanceBar, BalanceBarKind, CreditDisplay, ProviderBar, ProviderBudget, WindowReading,
};
pub use layout::{AgentWorktreeGroup, group_live_agents_by_worktree};
pub(crate) use layout::{HeldRank, group_partition};
use model::cohort_team;
pub use model::{
    DailyBudgetView, InboxKey, InboxTier, NeedsYou, NeedsYouAsk, PipelinePosition, PrStack,
    PresenceSample, ProviderPlan, RedeemForecast, RemoteControlBadge, SidebarCohortEffort,
    SidebarInactive, SidebarLinkFreshness, SidebarLinkHealth, SidebarPipeline, SidebarPlace,
    SidebarPresence, SidebarProviderPanel, SidebarSeatEffort, SidebarStallItem, SidebarStallPhase,
    SidebarStallResource, SidebarStatusCount, SidebarUnitKey, SidebarUpload, SidebarWorkflow,
    SidebarWorkflowStep, SidebarWorktreeGroup, SidebarWorktreeKind, StackPr, ThrottleNotice,
    UnitStatus, WaitClock, WorktreeCi, WorktreeMarker, WorktreePrQueue, WorktreePrState,
    WorktreeTrunkSync, agent_idle_since, card_status, inbox_key, lead_unread_row, needs_you,
};
pub(crate) use model::{actionable_unread_count, triage_key};
pub use reap::RuntimeReapInputs;

#[cfg(test)]
pub(super) use aggregate::{attach_sub_agents, sub_agent_from_state};
#[cfg(test)]
pub(crate) use live::row_identity_violations;
#[cfg(test)]
pub(super) use rows::row_from_agent;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruthNotice {
    pub carried: usize,
    pub since_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_ids: Vec<PaneId>,
}

/// Active wrapper-reported hook-drainer outages, ordered by start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainerOutage {
    pub since: Timestamp,
    pub agents: Vec<HookDrainerOutageAgent>,
}

/// The oldest unapplied hook ingress frame, once it is old enough to show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainLag {
    /// When that frame was fed.
    pub since: Timestamp,
    /// The drain cursor's running frame count, absent when an older drainer
    /// wrote the cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_frames: Option<u64>,
}

/// One agent whose wrapper cannot reach the hook drainer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainerOutageAgent {
    pub agent_kind: AgentKind,
    pub agent_name: Option<String>,
}

/// The settings the room's last start or attach skipped, as the sidebar notice
/// shows them: how many, and an identity of the whole list that a dismissal is
/// remembered against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSettings {
    pub count: usize,
    pub digest: String,
}

impl SkippedSettings {
    /// `None` for an empty list. The digest ignores the list's order and frames each field by
    /// its length, so `("ab", "c")` and `("a", "bc")` differ.
    pub fn of(skipped: &[crate::workspace::record::SkippedSetting]) -> Option<Self> {
        use sha2::{Digest, Sha256};

        if skipped.is_empty() {
            return None;
        }
        let mut pairs = skipped
            .iter()
            .map(|entry| (entry.setting.as_str(), entry.message.as_str()))
            .collect::<Vec<_>>();
        pairs.sort_unstable();
        let mut hasher = Sha256::new();
        for field in pairs
            .iter()
            .flat_map(|&(setting, message)| [setting, message])
        {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field.as_bytes());
        }
        Some(Self {
            count: skipped.len(),
            digest: hex::encode(hasher.finalize()),
        })
    }
}

/// Serde default for [`SidebarSnapshot::root_class`]: `Repo` keeps a pre-class
/// snapshot (and the pure reducer path) on repo-room grouping.
fn default_root_class() -> RootClass {
    RootClass::Repo
}

fn fenced_sessions_is_empty(sessions: &Arc<BTreeSet<(AgentKind, AgentSessionId)>>) -> bool {
    sessions.is_empty()
}

fn agent_panes_is_empty(panes: &Arc<Vec<PaneAgent>>) -> bool {
    panes.is_empty()
}

/// Bump when [`SidebarSnapshot`]'s persisted shape changes; old
/// `latest.json` files read as stale instead of accreting one-off guards. A
/// field added to any struct the snapshot carries is such a change.
///
/// Bump too, together with `ROLLUP_CACHE_VERSION`, when a reducer folds one
/// log to different row values: `latest.json` stays fresh until the log grows,
/// so a view published before the change would keep showing the old rows.
///
/// A bump renames the one `*_contract_is_version_<N>` test in
/// `assemble/tests.rs` rather than adding a second, and its reason goes in its
/// own `pre_<x>_..._is_not_a_fresh_view` test.
pub const SNAPSHOT_VERSION: u32 = 143;

/// The first rollup row matching an exact provider and session identity.
pub fn find_agent<'a>(
    agents: &'a [AgentState],
    kind: &str,
    agent_id: &AgentSessionId,
) -> Option<&'a AgentState> {
    agents
        .iter()
        .find(|state| state.kind == kind && state.agent_id == *agent_id)
}

/// Sidebar view-model. The pane frame admits every rendered card; store,
/// sidecars, and realtime events only enrich rows admitted from live panes.
/// Worktree groups are the renderer contract: grouping, attention ranking,
/// caps, status tallies, and row metadata are resolved here so renderers only
/// paint semantics into glyphs.
///
/// Agent-scaled rosters, pane bindings, the group vector, group rows, and agent cards are shared by
/// reference across projections, seeds, and baselines. Pane-local writers check for changes before
/// detaching a shared collection through `Arc::make_mut`; local metadata and worktree roots remain
/// owned.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarSnapshot {
    #[serde(default)]
    pub snapshot_version: u32,
    pub workspace_id: WorkspaceId,
    pub display_name: String,
    pub generated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_settings: Option<SkippedSettings>,
    /// Producer timestamp of the pane frame folded into this snapshot. Realtime
    /// events older than this baseline are superseded by pulled truth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panes_produced_at_ms: Option<u64>,
    /// Pane-source observation timestamp folded into this snapshot. When a
    /// fold is frameless, fusion falls back to `panes_produced_at_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panes_observed_at_ms: Option<u64>,
    /// Panes attached clients are currently viewing (global focus, one per
    /// client), folded from the pane frame. Drives the focused-worktree fast
    /// tick; the pure reducer leaves it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub viewed_panes: Vec<PaneId>,
    /// Full native attached-client observations for focus action fencing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_views: Vec<crate::pane::ClientPaneView>,
    /// Per-pane input hold deadlines from the frame's attached-client sample.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub typing_until: HashMap<PaneId, Timestamp>,
    /// Non-normal room modes per attached client; absence means normal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_modes: Vec<crate::pane::ClientRoomMode>,
    /// Mux session that produced the pane/client frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_session_name: Option<String>,
    /// Session-global latest focused pane, folded from the pane frame and
    /// latency-updated by single-pane focus events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_pane: Option<PaneId>,
    /// Whether the user is currently present in this mux session. The producer
    /// fills it from the same per-client mux sample that populates
    /// `viewed_panes`; the pure reducer leaves it `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<SidebarPresence>,
    /// The pane frame is painting from carried prior-pane truth because the
    /// latest mux pane source omitted panes whose processes are still alive.
    /// Display-only and renderer-local: the store state stays unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth_degraded: Option<TruthNotice>,
    /// Active hook-drainer outage and the affected agents in start order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_drainer_outage: Option<HookDrainerOutage>,
    /// The hook drainer's lag behind ingress, past the sidebar's threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_drain_lag: Option<HookDrainLag>,
    /// The single instant every time-window verdict in this projection reads —
    /// the compaction head, the stall escalation, rate-limit resets, and
    /// subagent retention all agree on one clock, captured once at
    /// construction. Never serialized: a reader re-stamps it at its own read
    /// instant (`read_fresh_latest`), so a deserialized snapshot's enrichment
    /// rebuilds against the read, not the long-gone produce.
    #[serde(skip, default = "Timestamp::now")]
    pub now: Timestamp,
    pub worktree_groups: Arc<Vec<SidebarWorktreeGroup>>,
    pub agents: Arc<Vec<AgentState>>,
    /// The agent kinds with an active observation path: installed hooks or
    /// declared local-session discovery. Gates the idle synthesis in
    /// `rows_from_admitted_panes` when no reporting gap is known. A pane with a known gap
    /// or no active integration stays a process row; wiring still preserves its
    /// sessionless pane identity. Cwd binding for an existing paneless session is
    /// separate pairing logic and does not read this idle-synthesis set.
    /// Environment, not store — the pure reducer leaves it empty; the `rimz sidebar snapshot` CLI
    /// and consumer enrichment fill it before folding live panes. The placeholder/persisted
    /// snapshot keeps it empty (a process row).
    #[serde(default)]
    pub wired_kinds: Vec<String>,
    /// Kind-wide reporting gaps, filled beside wiring before the live-pane fold.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub untracked_kinds: BTreeMap<String, crate::agents::NotTracked>,
    /// Per-kind launch model defaults for idle synthesized agent rows, filled
    /// from adapter-owned config reads before the live-pane fold. The pure
    /// reducer leaves it empty and falls back to definition defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub wired_default_models: BTreeMap<String, String>,
    /// Each live directory's own checkout lane, keyed by the path text a row
    /// records as its `worktree_path`, filled by the producer before the
    /// live-pane and local-session folds. A sessionless wired pane and a new
    /// provider-local session take their lane from it; a directory absent from
    /// it leaves the row lane-less, as the pure reducer does. Environment, not
    /// store: never persisted, since every fold refills it.
    #[serde(skip)]
    pub(crate) own_lanes: BTreeMap<String, crate::ids::Lane>,
    /// Every live agent pane the producer bound during the pane fold, built at
    /// the binding site — the authoritative source for command resolution
    /// (`message --steer`), so a target reaches exactly the agent panes the
    /// producer saw. Holds bound sessions (with their pane, even when the session's own
    /// `agent_id` carries no stamped pane) and wired panes with no session yet.
    /// Frame-derived: the pure rollup leaves it empty.
    #[serde(default, skip_serializing_if = "agent_panes_is_empty")]
    pub agent_panes: Arc<Vec<PaneAgent>>,
    /// The calling sidebar's own-view summary: how many sibling panes share its
    /// tab/window and which non-sidebar siblings are working panes. The renderer's
    /// self-close, notification targeting, and stranded-focus repair read it
    /// instead of spawning a second `pane list` per tick. Computed by the `rimz sidebar
    /// snapshot` CLI from the live pane list when `--exclude-pane-id` names the
    /// caller's pane; the pure reducer and the placeholder/persisted snapshot
    /// leave it `None` (meaning "unknown" — the renderer never self-closes on a
    /// `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_view: Option<SidebarOwnView>,
    /// True iff every live, non-sidebar view in the session is a managed
    /// background view (`dashboard` or `rimzd`) — the user has closed every
    /// working tab and only managed background views remain. Like `own_view`,
    /// this is live-pane state the pure reducer can't read, so the reducer and
    /// the placeholder/persisted snapshot leave it `false`; the producer fills
    /// it from the live pane list.
    #[serde(default)]
    pub only_daemon_view_remains: bool,
    /// The project's canonical root, one of the known places containing rows.
    /// Subfolder panes join it unless a deeper known place or channel owns them.
    /// Like `display_name`, this is workspace identity the reducer can't read
    /// from the store, so the pure path leaves it `None` and enrichment fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<PathBuf>,
    /// The repo's enumerated worktree checkout roots, as `git worktree list`
    /// reports them. Panes beneath a listed root share that place, including
    /// worktrees outside `project_root`. Agents carrying a path and branch also
    /// contribute git roots during grouping, so directory rooms scan no children.
    /// The pure reducer leaves this empty; enrichment installs the enumeration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktree_roots: Vec<PathBuf>,
    /// Listed checkout roots whose RimZ markers name a channel. Installed with
    /// `worktree_roots` from the same enumeration; empty on the pure reducer path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub worktree_channels: BTreeMap<PathBuf, String>,
    /// The repo's durable worktree-home directory — the resolved `[agents.worktree]
    /// dir` template (default `…/<repo>-worktrees`). It widens the cockpit
    /// spend scope: a session recorded under a worktree that cleanup has since
    /// removed still counts toward the room's headline figure, because the home
    /// is a stable path prefix while `worktree_roots` tracks only the live `git
    /// worktree list`. Grouping does not read this prefix.
    /// Like `project_root`, the `rimz sidebar snapshot` enrichment fills it from
    /// `MachineConfig`; the pure path leaves it `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_home: Option<PathBuf>,
    /// The room root's class from the workspace record. Grouping reads it to
    /// give a non-repo room's root pod the name-only [`SidebarWorktreeKind::Root`]
    /// kind while a repo room's own checkout keeps its branch-labelled group. Like
    /// `project_root`, workspace identity the reducer can't read from the
    /// store: the pure path and any pre-class snapshot default to `Repo`
    /// (the prior behavior) and the producing reads fill it from the record.
    #[serde(default = "default_root_class")]
    pub root_class: RootClass,
    /// Per-machine sidebar behavior preferences. Like `project_root`, this is
    /// machine state the pure reducer can't read, so the reducer leaves it
    /// default and [`Self::apply_machine_config`] fills it.
    #[serde(default)]
    pub sidebar: crate::config::SidebarConfig,
    /// Per-machine appearance preferences: palette, glyphs, providers, and
    /// animations. Filled beside [`Self::sidebar`] by [`Self::apply_machine_config`].
    #[serde(default)]
    pub theme: crate::config::ThemeConfig,
    /// The resolved in-pane keymap: shipped defaults with `[keys.sidebar]`
    /// applied. Filled beside [`Self::sidebar`] by [`Self::apply_machine_config`].
    #[serde(default)]
    pub keys: crate::config::keys::sidebar::SidebarKeymap,
    /// Per-machine attention timing preferences, filled beside
    /// [`Self::sidebar`] by [`Self::apply_machine_config`].
    #[serde(default)]
    pub attention: crate::config::AttentionConfig,
    /// Per-provider dashboard blocks pinned to the bottom of the sidebar — the
    /// account-scoped budgets, aggregate spend/tokens, and brand emblem.
    /// One block folds every session of one login, with Pi backing credentials
    /// nested as alternates. The rendered snapshot carries only the room's
    /// current login per kind. Built by
    /// `Self::with_provider_aggregates` in the machine-config fold (it needs
    /// config and an account probe the pure reducer can't read), so the
    /// placeholder/persisted snapshot leaves it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<SidebarProviderPanel>,
    /// Account-global JSONL-computed spend and token tally — configured
    /// headline / week / month / trailing-year — summing every provider across
    /// every workspace.
    /// Attached by the sidebar enrichment spine
    /// (`sidebar::enrich::enrich`) from the producer's fleet spending walk
    /// (`sidebar::produce`, via [`crate::agents::spending::SpendingWalker`]);
    /// `None` until the cache is seeded (the first producer tick after startup)
    /// or when nothing has been recorded. The fleet store reads the trailing
    /// `week` and `month` rows; provider dashboard panels read the per-provider
    /// entries produced alongside this total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_tally: Option<Arc<SpendTally>>,
    /// Workspace-scoped spend and token tally for the cockpit, limited to the
    /// room's project root plus grouped worktree roots. Unknown-origin
    /// transcript entries are omitted. This is cached under the workspace
    /// runtime root and folded beside [`Self::value_tally`] so the provider
    /// dashboard and fleet store stay account-global.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_value_tally: Option<Arc<SpendTally>>,
    /// The cockpit's live headline spend: walked workspace headline USD with
    /// active live-card sessions excluded, plus those cards' current costs.
    /// This keeps the headline aligned with visible cards while the W/M store
    /// rows keep reading the exact walked record.
    /// Stamped where the spending cache folds onto the snapshot — the
    /// producing CLI and the consumer fold alike; `None` on the pure-reducer
    /// path and any pre-overlay snapshot, where the cockpit falls back to the
    /// tally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today_spend_live_usd: Option<f64>,
    /// Headline-window epoch for [`Self::today_spend_live_usd`]. The renderer's
    /// within-session ratchet resets when this cutoff changes. `None` on older
    /// producer frames leaves the ratchet inert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today_spend_epoch_secs: Option<u64>,
    /// Room-local calendar-day spend, independent of the configured headline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_day_spend_usd: Option<f64>,
    /// Local-day epoch for [`Self::fleet_day_spend_usd`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_day_spend_epoch_secs: Option<u64>,
    /// Effective room-fleet local-day cap and current enforcement state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_budget: Option<DailyBudgetView>,
    /// Remote SSH link health published by `rimz remote connect` through the
    /// remote-side `link-stats.json` sidecar. Local rooms and old remotes carry
    /// `None`, leaving the footer without an SSH anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<SidebarLinkHealth>,
    /// The room's paste upload while the host's `rimz remote upload` receiver
    /// keeps its lane live; `None` in local rooms and between uploads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<SidebarUpload>,
    /// Machine resources stalling on the room host, in footer order. Stamped by
    /// the room host's fetch cycle and the CLI producer; other folds leave it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stall: Vec<SidebarStallItem>,
    /// The active event-log extent this rollup reflects — the freshness stamp
    /// `read_fresh_latest` compares against the live log. Stamped by
    /// `build_from` under the producing fold; `None` on the pure-reducer
    /// path, the renderer placeholder, and any pre-stamp snapshot, all of
    /// which read as stale so a fresh fold replaces them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflects_log: Option<event_log::LogExtent>,
    /// Sessions fenced from local-session fresh-fallback binding: durably
    /// ended (`ended_at`, including every reap variant and graceful end) or
    /// expelled from the runtime projection for a known-dead owner process.
    /// Stamped by `assemble_snapshot`; the pure reducer path leaves it empty.
    #[serde(default, skip_serializing_if = "fenced_sessions_is_empty")]
    pub fenced_sessions: Arc<BTreeSet<(AgentKind, AgentSessionId)>>,
    /// Every terminal resume-gated prompt outcome within retention, one per message id.
    /// `None` means a pre-outcome snapshot and forces a fresh fold before the
    /// auto-continue producer reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_outcomes: Option<Arc<[ResumeOutcome]>>,
    /// Needs-a-fix causes among the room holds of live workflow runs' open steps.
    #[serde(default)]
    pub throttle_notices: Vec<ThrottleNotice>,
}

impl SidebarSnapshot {
    #[cfg(feature = "testkit")]
    pub(crate) fn score_scenario_rows(&mut self) {
        let windows = aggregate::AttentionWindows::from_config(&self.attention);
        for group in Arc::make_mut(&mut self.worktree_groups) {
            aggregate::stamp_attention(
                Arc::make_mut(&mut group.rows).as_mut_slice(),
                self.now,
                windows,
            );
        }
    }

    /// The row whose own pane is `pane`, else the row listing it as a child's pane:
    /// a child promoted to its own card can still be listed under its parent.
    pub fn row_owning_pane(&self, pane: &PaneId) -> Option<&SidebarRow> {
        let own = |row: &&SidebarRow| row.pane.as_ref().is_some_and(|own| &own.pane_id == pane);
        self.rows()
            .find(own)
            .or_else(|| self.rows().find(|row| row.pane_ids().any(|id| id == pane)))
    }

    pub fn live_agent_pane(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> Option<PaneId> {
        self.agent_panes
            .iter()
            .find(|pane| &pane.kind == kind && pane.agent_id.as_ref() == Some(agent_id))
            .map(|pane| pane.pane_id.clone())
    }

    #[cfg(test)]
    pub fn build(workspace_id: WorkspaceId, events: Vec<EventEnvelope>, now: Timestamp) -> Self {
        Self::build_with_carryover(workspace_id, events, Vec::new(), now)
    }

    /// Build a snapshot, folding `carryover_agents` into the agent rollup so
    /// pre-rotation observations survive event-log archiving. Live events
    /// with a newer `last_seen` override the carryover.
    #[cfg(test)]
    pub fn build_with_carryover(
        workspace_id: WorkspaceId,
        events: Vec<EventEnvelope>,
        carryover_agents: Vec<AgentState>,
        now: Timestamp,
    ) -> Self {
        let agents = agent_rollup_with_carryover(&events, carryover_agents);
        Self::build_with_agents(workspace_id, agents, now)
    }

    pub fn build_with_agents(
        workspace_id: WorkspaceId,
        agents: Vec<AgentState>,
        now: Timestamp,
    ) -> Self {
        let display_name = workspace_id.as_str().to_owned();
        Self {
            snapshot_version: SNAPSHOT_VERSION,
            workspace_id,
            display_name,
            generated_at: now,
            skipped_settings: None,
            panes_produced_at_ms: None,
            panes_observed_at_ms: None,
            viewed_panes: Vec::new(),
            client_views: Vec::new(),
            typing_until: HashMap::new(),
            client_modes: Vec::new(),
            pane_session_name: None,
            focused_pane: None,
            presence: None,
            truth_degraded: None,
            hook_drainer_outage: None,
            hook_drain_lag: None,
            now,
            worktree_groups: Vec::new().into(),
            agents: Arc::new(agents),
            wired_kinds: Vec::new(),
            untracked_kinds: BTreeMap::new(),
            wired_default_models: BTreeMap::new(),
            own_lanes: BTreeMap::new(),
            agent_panes: Vec::new().into(),
            own_view: None,
            only_daemon_view_remains: false,
            project_root: None,
            worktree_roots: Vec::new(),
            worktree_channels: BTreeMap::new(),
            worktree_home: None,
            root_class: default_root_class(),
            sidebar: crate::config::SidebarConfig::default(),
            theme: crate::config::ThemeConfig::default(),
            keys: Default::default(),
            attention: crate::config::AttentionConfig::default(),
            providers: Vec::new(),
            value_tally: None,
            workspace_value_tally: None,
            today_spend_live_usd: None,
            today_spend_epoch_secs: None,
            fleet_day_spend_usd: None,
            fleet_day_spend_epoch_secs: None,
            fleet_budget: None,
            link: None,
            upload: None,
            stall: Vec::new(),
            reflects_log: None,
            fenced_sessions: Arc::default(),
            resume_outcomes: Some(Arc::default()),
            throttle_notices: Vec::new(),
        }
    }

    /// Top-level agent sessions in this snapshot; children stay attached to
    /// their parent card rather than producing their own row.
    pub fn root_agents(&self) -> impl Iterator<Item = &AgentState> {
        self.agents
            .iter()
            .filter(|agent| agent.parent_agent_id.is_none())
    }

    /// Top-level agent sessions bound to one of this frame's live agent panes.
    /// Only meaningful after [`Self::with_live_panes`] populates `agent_panes`.
    pub fn pane_bound_roots(&self) -> impl Iterator<Item = &AgentState> {
        self.root_agents().filter(|agent| {
            self.agent_panes
                .iter()
                .any(|pane| pane.agent_id.as_ref() == Some(&agent.agent_id))
        })
    }

    /// Every row across every worktree group, in group order.
    pub fn rows(&self) -> impl Iterator<Item = &SidebarRow> {
        self.worktree_groups
            .iter()
            .flat_map(|group| group.rows.iter())
    }

    /// Whether a pipeline clock needs a fresh frame as snapshot time advances.
    pub fn has_running_pipeline_clock(&self) -> bool {
        self.worktree_groups
            .iter()
            .filter_map(|group| group.pipeline.as_ref())
            .any(SidebarPipeline::clock_running)
    }

    /// Every mutable row across every worktree group, in group order.
    ///
    /// Detaches the shared group vector and each shared row collection; pane-local writers must
    /// check for a change before mutating individual groups instead.
    pub fn rows_mut(&mut self) -> impl Iterator<Item = &mut SidebarRow> {
        Arc::make_mut(&mut self.worktree_groups)
            .iter_mut()
            .flat_map(|group| Arc::make_mut(&mut group.rows).iter_mut())
    }

    /// Record the project's root place. Callers set this from the workspace
    /// record after construction, mirroring how `display_name` is filled.
    pub fn with_project_root(mut self, project_root: Option<PathBuf>) -> Self {
        self.project_root = project_root;
        self
    }

    /// Install the listed checkout places and their marker-named channels from
    /// one enumeration. Agents also add git roots during grouping; the pure
    /// reducer leaves both collections empty.
    pub fn with_worktree_roots(
        mut self,
        worktree_roots: Vec<PathBuf>,
        worktree_channels: BTreeMap<PathBuf, String>,
    ) -> Self {
        self.worktree_roots = worktree_roots;
        self.worktree_channels = worktree_channels;
        self
    }

    /// Record the repo's durable worktree-home directory so the cockpit spend
    /// scope counts sessions from worktrees cleanup has since removed.
    /// Filled from `MachineConfig`'s `[agents.worktree] dir` after construction,
    /// like `with_worktree_roots`; the pure path leaves it `None`.
    pub fn with_worktree_home(mut self, worktree_home: Option<PathBuf>) -> Self {
        self.worktree_home =
            worktree_home.map(|path| crate::utils::path::normalize_path_lexical(&path));
        self
    }

    /// Record the room root's class so a non-repo room's
    /// root pod takes the name-only [`SidebarWorktreeKind::Root`] kind. Like
    /// `with_project_root`, filled from the workspace record after
    /// construction (the reducer can't read it); the pure path keeps the
    /// `Repo` default.
    pub fn with_root_class(mut self, root_class: RootClass) -> Self {
        self.root_class = root_class;
        self
    }

    /// Stamp the per-machine `sidebar`, `theme`, in-pane `keys`, and
    /// `attention` settings from `config`: the one place machine config reaches
    /// a snapshot, so every path that builds one carries all four or none.
    pub fn apply_machine_config(&mut self, config: &crate::config::MachineConfig) {
        #[cfg(any(test, feature = "testkit"))]
        crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::ApplyMachineConfig);
        self.sidebar = config.sidebar.clone();
        self.theme = config.theme.clone();
        self.keys = config.sidebar_keymap();
        self.attention = config.agents.attention;
    }

    /// Re-sort built groups after late attention stamps or group-inactivity
    /// inputs land. Unread affects group inactivity, not row rank. This preserves
    /// the producer's row cap and status counts.
    pub fn sort_groups_for_presentation(&mut self) {
        self.sort_groups_with_holds(&HashMap::new());
    }

    pub(crate) fn capture_held_rank(
        &self,
        pane: &PaneId,
        held: &HashMap<PaneId, HeldRank>,
    ) -> Option<HeldRank> {
        layout::capture_held_rank(self, pane, held)
    }

    pub(crate) fn sort_groups_with_holds(&mut self, held: &HashMap<PaneId, HeldRank>) {
        let held = layout::held_rows(self, held);
        layout::sort_groups_for_presentation(
            &mut self.worktree_groups,
            self.now,
            aggregate::AttentionWindows::from_config(&self.attention),
            &held,
        );
    }

    /// Order renderer-adjusted fold membership without recomputing it.
    pub(crate) fn sort_presented_groups(&mut self, held: &HashMap<PaneId, HeldRank>) {
        let held = layout::held_rows(self, held);
        layout::sort_presented_groups(&mut self.worktree_groups, &held);
    }

    pub(crate) fn sort_rows_in_order<'a>(&mut self, order: impl Iterator<Item = &'a str>) {
        layout::sort_rows_in_order(&mut self.worktree_groups, order);
    }

    /// Age a process row from its pane slot without changing group activity.
    pub(crate) fn process_attention_facts(&self, active_ms: i64) -> (bool, bool, u32) {
        let active_at = Timestamp::from_millisecond(active_ms).unwrap_or(self.now);
        score::attention_facts(
            None,
            score::age_secs(self.now, active_at),
            aggregate::AttentionWindows::from_config(&self.attention),
        )
    }

    pub(crate) fn project_stuck_stages(&mut self) {
        use crate::agents::AgentStatus;

        let windows = aggregate::AttentionWindows::from_config(&self.attention);
        for group in Arc::make_mut(&mut self.worktree_groups) {
            group.stalled_since = None;
            let Some(pipeline) = group
                .pipeline
                .as_ref()
                .filter(|pipeline| pipeline.position() != PipelinePosition::Done)
            else {
                continue;
            };
            let Some(owner) = group.pipeline_owner() else {
                continue;
            };
            let unit = group.unit_key(owner);
            let members = group.rows.iter().filter(|row| group.unit_key(row) == unit);
            if members.clone().any(|row| {
                !matches!(
                    row.attention_status(),
                    Some(AgentStatus::Idle | AgentStatus::Success)
                )
            }) {
                continue;
            }
            let latest = members
                .map(|row| row.last_activity)
                .chain(pipeline.stage_started_at)
                .fold(owner.last_activity, std::cmp::max);
            let age = self.now.duration_since(latest).as_secs();
            if age < i64::from(windows.stage_stalled_after_secs) {
                continue;
            }
            let owner_id = owner.id.clone();
            let label = format!(
                "stage {}: nothing running {}",
                pipeline.stage,
                crate::utils::time::format_duration_coarse(age)
            );
            let rows = Arc::make_mut(&mut group.rows);
            let Some(card) = rows
                .iter_mut()
                .find(|row| row.id == owner_id)
                .and_then(SidebarRow::as_agent_mut)
            else {
                continue;
            };
            card.status = AgentStatus::Failed;
            card.turn_error_label = Some(label);
            group.stalled_since = Some(latest);
            aggregate::stamp_attention(rows, self.now, windows);
            layout::refresh_overlay_group(group, self.now, windows);
        }
    }

    /// Attach each session's rich context sidecar to its `AgentState` by
    /// `(kind, agent_id)`. Context is display-only and never changes durable
    /// lifecycle truth or `last_activity`; explicit context markers may refine
    /// a displayed status and its attention rank. Shared cached-snapshot and
    /// live-pane folds both use this join. A context whose session is absent
    /// from the (already reaped) rollup is dropped — the session is gone, so
    /// its context is just history. Records carry no identity of their own;
    /// the key they're filed under is authority.
    pub fn with_agent_context(mut self, records: Vec<AgentContextRecord>) -> Self {
        if records.is_empty() {
            return self;
        }
        let mut by_key: BTreeMap<(AgentKind, AgentSessionId), _> = records
            .into_iter()
            .map(|record| ((record.kind, record.agent_id), record.context))
            .collect();
        if Arc::strong_count(&self.agents) > 1 {
            super::count_rows_materialized(self.agents.len() as u64);
        }
        for agent in Arc::make_mut(&mut self.agents) {
            if let Some(context) = by_key.remove(&(agent.kind.clone(), agent.agent_id.clone())) {
                agent.attach_context(Some(context));
            }
        }
        self
    }

    /// Attach each child's enrichment (description, latest request's token
    /// split, exact cost, start time) to its `AgentState` by `(kind,
    /// agent_id)`. It must land on the `AgentState`, not the already-projected
    /// `SidebarSubAgent`: the live-pane fold re-runs `attach_sub_agents` →
    /// `sub_agent_from_state`. Lifecycle usage wins per field, with the
    /// sidecar's running split filling gaps: once `SubagentStop` records the
    /// child's own split, an older sidecar reading never masks it.
    /// Display-only, like [`with_agent_context`](Self::with_agent_context) — it
    /// never touches `last_activity`, so ranking is untouched. A record whose
    /// child is absent from the rollup is dropped; the key it is filed under is
    /// authority.
    pub fn with_subagent_context(mut self, records: Vec<SubagentContextRecord>) -> Self {
        if records.is_empty() {
            return self;
        }
        let mut by_key: BTreeMap<(AgentKind, AgentSessionId), _> = records
            .into_iter()
            .map(|record| ((record.kind, record.agent_id), record.context))
            .collect();
        for agent in Arc::make_mut(&mut self.agents) {
            if let Some(context) = by_key.remove(&(agent.kind.clone(), agent.agent_id.clone())) {
                // Back-fill the type label when the lifecycle hook never provided one.
                // Fork agents carry no `agent_type` in `SubagentStart`, so `task`
                // stays `None` until the first mod report. Never
                // overwrite a type the lifecycle already established.
                if agent.task.is_none() {
                    agent.task = context.agent_type;
                }
                // Lifecycle learns Claude's child model only at SubagentStop;
                // until then, paint the transcript-harvested model without
                // replacing lifecycle-established truth.
                if agent.model.is_none() {
                    agent.model = context.model;
                }
                if agent.effort.is_none() {
                    agent.effort = context.effort;
                }
                agent.subagent_description = context.description;
                agent.subagent_cost_usd = context.cost_usd;
                agent.subagent_started_at = context.started_at;
                if let Some(mut usage) = context.usage {
                    if usage.reading_shape.is_none() {
                        crate::agents::context::reading::normalize_usage_with_shim(
                            agent.kind.as_str(),
                            crate::agents::context::reading::ReadingChannel::Mod,
                            &mut usage,
                            context.observed_at,
                        );
                    }
                    agent.usage = agent.usage.merge(Some(&usage), None);
                }
            }
        }
        // Unmatched sidecars mean the reported child `id` doesn't match the
        // lifecycle `agent_id`. Log at debug so the mismatch is visible
        // without polluting production output.
        for key in by_key.keys() {
            debug!(
                target: "rimz::sidebar::subagent",
                kind = %key.0,
                agent_id = %key.1,
                "subagent context sidecar has no matching agent row — possible id mismatch",
            );
        }
        self
    }
}

#[cfg(test)]
mod tests;
