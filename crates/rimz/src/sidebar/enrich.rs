//! Shared sidebar projection fold over a store rollup and optional pane frame.
//!
//! One ordered spine serves both producer and consumer reads. It projects lane
//! caches and sidecars; it forks no subprocess and writes no cache files.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::agents::AgentState;
use crate::agents::spending::SpendingCaches;
use crate::forge::pr_state::{PrLink, PrQueueFact, SettledMergeability, read_pr_state_cache};
use crate::ids::{AgentKind, AgentSessionId, PaneId, WorkspaceId};
use crate::mux::typing::{InputSource, TypingRecord};
use crate::store::Store;
use crate::store::snapshot::{
    HookDrainerOutage, HookDrainerOutageAgent, LazyAgentPairingDiagnostic, RemoteControlBadge,
    RuntimeReapInputs, SidebarLinkFreshness, SidebarLinkHealth, SidebarOwnView, SidebarPresence,
    SidebarProviderPanel, SidebarSnapshot, SidebarUpload, SidebarWorktreeGroup,
    SidebarWorktreeKind, ThrottleNotice, TruthNotice, WorktreeCi, WorktreePrQueue, WorktreePrState,
    WorktreeTrunkSync,
};
use crate::{RuntimePaths, StatePaths};
use jiff::Timestamp;
use serde::Serialize;

use super::frame::{PaneFrame, PaneMetrics};
use super::refresh::accounts::cached_accounts_for_snapshot;
use super::refresh::cohort_spend::{CohortSpendCache, read_cohort_spend_cache};
use super::refresh::credits::{apply_credits_cache, apply_credits_cache_at};
use super::refresh::daemon_reap::{DaemonReap, read_daemon_reap};
use super::refresh::git_stats::{
    DiffStatsCache, DiffStatsCacheEntry, is_trunk_branch, read_diff_stats_cache,
    read_group_roots_cache,
};
use super::refresh::live_spend::{apply_live_day_spend, apply_live_today_spend};
use super::refresh::rate_limits::apply_cached_rate_limits;
use super::timing::LINK_STATS_STALE;
use crate::remote::link::LINK_STATS_EXPIRE;

pub mod accounts;
pub mod agents;
mod awaited;
mod bookings;
mod launched;
mod workflows;

#[cfg(test)]
mod tests;

type AgentReadChecks = HashMap<(AgentKind, AgentSessionId), Instant>;

/// How old the oldest unapplied hook frame grows before the sidebar says the
/// drain is behind. A single apply slower than this shows the line too.
const HOOK_DRAIN_LAG_THRESHOLD: jiff::SignedDuration = jiff::SignedDuration::from_secs(30);

#[derive(Default)]
struct EnrichmentChecks {
    root: PathBuf,
    context: AgentReadChecks,
    subagent: AgentReadChecks,
    activity: AgentReadChecks,
    budget: AgentReadChecks,
    parks: AgentReadChecks,
}

thread_local! {
    static READ_CHECKS: RefCell<EnrichmentChecks> = RefCell::default();
}

pub(super) fn reset_read_checks() {
    READ_CHECKS.with_borrow_mut(|checks| *checks = EnrichmentChecks::default());
}

fn with_read_checks<T>(runtime: &RuntimePaths, read: impl FnOnce(&mut EnrichmentChecks) -> T) -> T {
    READ_CHECKS.with_borrow_mut(|checks| {
        if checks.root != runtime.root {
            *checks = EnrichmentChecks {
                root: runtime.root.clone(),
                ..Default::default()
            };
        }
        read(checks)
    })
}

fn defer_agent_read(checks: &mut AgentReadChecks, agent: &AgentState, now: Instant) -> bool {
    !super::cache::hibernated_check_due(
        checks,
        (agent.kind.clone(), agent.agent_id.clone()),
        agent.hibernation.is_some(),
        now,
    )
}

fn agent_read_keys<'a>(
    agents: &'a [AgentState],
    checks: &'a mut AgentReadChecks,
    clock: &'a dyn Fn() -> Instant,
) -> impl Iterator<Item = (&'a str, &'a str, bool)> + 'a {
    agents.iter().map(move |agent| {
        (
            agent.kind.as_str(),
            agent.agent_id.as_str(),
            defer_agent_read(checks, agent, clock()),
        )
    })
}

fn enrich_agent_sidecars(
    snapshot: SidebarSnapshot,
    runtime: &RuntimePaths,
    clock: &dyn Fn() -> Instant,
) -> SidebarSnapshot {
    with_read_checks(runtime, |checks| {
        let active: HashSet<_> = snapshot
            .agents
            .iter()
            .map(|agent| (&agent.kind, &agent.agent_id))
            .collect();
        for lane in [
            &mut checks.context,
            &mut checks.subagent,
            &mut checks.activity,
            &mut checks.budget,
            &mut checks.parks,
        ] {
            lane.retain(|(kind, id), _| active.contains(&(kind, id)));
        }
        let context = crate::store::agent_context::read_for_keys_with_holds(
            runtime,
            agent_read_keys(&snapshot.agents, &mut checks.context, clock),
        );
        let subagent_context = crate::store::subagent_context::read_for_keys(
            runtime,
            agent_read_keys(&snapshot.agents, &mut checks.subagent, clock),
        );
        let activity = crate::agent_activity::read_for_keys_with_holds(
            runtime,
            agent_read_keys(&snapshot.agents, &mut checks.activity, clock),
        );
        snapshot
            .with_agent_context(context)
            .with_subagent_context(subagent_context)
            .with_agent_activity(&activity)
    })
}

/// Fold the remote-link stats sidecar onto the snapshot. Local rooms never have
/// this file; corrupt, unknown-version, and expired files erase the badge.
fn fold_link_stats(snapshot: &mut SidebarSnapshot, runtime: &RuntimePaths, now_ms: u64) {
    let path = crate::remote::link::stats_path(runtime);
    let Ok(bytes) = std::fs::read(path) else {
        snapshot.link = None;
        return;
    };
    let Ok(file) = serde_json::from_slice::<crate::remote::link::LinkStatsFile>(&bytes) else {
        snapshot.link = None;
        return;
    };
    if !file.version_ok() {
        snapshot.link = None;
        return;
    }
    let age_ms = now_ms.saturating_sub(file.received_at_ms);
    if age_ms > LINK_STATS_EXPIRE.as_millis() as u64 {
        snapshot.link = None;
        return;
    }
    let freshness = if age_ms > LINK_STATS_STALE.as_millis() as u64 {
        SidebarLinkFreshness::Stale
    } else {
        SidebarLinkFreshness::Fresh
    };
    let stats = file.stats;
    snapshot.link = Some(SidebarLinkHealth {
        rtt_ms: stats.rtt_ms,
        miss_pct: stats.miss_pct,
        tier: crate::remote::link::link_tier(stats.rtt_ms, stats.miss_pct),
        freshness,
        sampled_at_ms: file.received_at_ms,
    });
}

/// Fold the room's paste upload lane onto the snapshot. A missing, corrupt,
/// unknown-version, or expired record (a dead receiver's) clears the row.
fn fold_upload(snapshot: &mut SidebarSnapshot, runtime: &RuntimePaths, now_ms: u64) {
    use crate::remote::upload::{UploadLane, UploadState};
    snapshot.upload = std::fs::read(crate::remote::upload::lane_path(runtime))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<UploadLane>(&bytes).ok())
        .filter(|lane| lane.live_at(now_ms))
        .map(|lane| match lane.state {
            UploadState::Running => SidebarUpload::Running {
                received: lane.received,
                total: lane.total,
            },
            UploadState::Failed => SidebarUpload::Failed {
                reason: lane.reason.unwrap_or_default(),
            },
        });
}

/// Project the cached git facts onto each worktree group: the diff stats shown
/// on the header and the live branch shown beside its lane label. Both are properties of the
/// worktree *path*, not of any one agent, so they belong to the group — which also
/// settles the shared-worktree "whose branch?" ambiguity. The producer
/// validates checkout paths before refreshing their entries and publishes
/// the group's resolved place; consumers project those caches without git
/// subprocesses or checkout metadata reads.
fn project_diff_stats(snapshot: &mut SidebarSnapshot, cache: &DiffStatsCache) {
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        let Some(path) = group.git_checkout() else {
            continue;
        };
        let Some(entry) = cache.entries.get(path.to_string_lossy().as_ref()) else {
            continue;
        };
        group.pr_number = entry.from_pr;
        if let Some(stats) = entry.stats() {
            group.diff_added = Some(stats.added);
            group.diff_removed = Some(stats.removed);
        }
        if let Some(commits) = entry.commits {
            group.commits_ahead = Some(commits);
        }
        if let Some(behind) = entry.behind {
            group.commits_behind = Some(behind);
        }
        // A remote-default trunk resolves as `origin/<name>`; the header's
        // `≡`/`✓` markers name the branch, so the remote prefix is display
        // noise.
        let display_trunk = entry
            .trunk
            .as_deref()
            .filter(|trunk| !trunk.is_empty())
            .map(|trunk| trunk.strip_prefix("origin/").unwrap_or(trunk).to_owned());
        if let Some(display) = display_trunk.as_ref() {
            group.trunk = Some(display.clone());
        }
        let branch_label = entry
            .branch
            .as_deref()
            .filter(|branch| !branch.is_empty())
            .unwrap_or(&group.label)
            .to_owned();
        if let Some(branch) = entry.branch.as_ref().filter(|branch| !branch.is_empty()) {
            group.branch = Some(branch.clone());
        }
        if let Some(clean) = entry.clean {
            group.clean = Some(clean);
        }
        group.landed = entry.landed;
        group.trunk_sync = display_trunk
            .as_deref()
            .and_then(|trunk| classify_trunk_sync(entry, &branch_label, trunk));
    }
}

/// Qualify foreign places by folder, deepening colliding labels to the shortest
/// distinguishing trailing checkout path. A qualifier that would repeat its
/// group's label is not set.
fn disambiguate_group_labels(snapshot: &mut SidebarSnapshot) {
    let mut by_label = BTreeMap::<String, Vec<(usize, Vec<String>, usize)>>::new();

    for (index, group) in Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .enumerate()
    {
        group.label_qualifier = None;
        if group.kind == SidebarWorktreeKind::Channel {
            continue;
        }
        let Some(place) = &group.place else {
            continue;
        };
        group.label_qualifier = place.foreign_qualifier(&group.label);
        let components = place
            .path
            .components()
            .filter(|component| !matches!(component, std::path::Component::RootDir))
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        if !components.is_empty() {
            by_label
                .entry(group.label.clone())
                .or_default()
                .push((index, components, 1));
        }
    }

    for (label, mut candidates) in by_label
        .into_iter()
        .filter(|(_, candidates)| candidates.len() > 1)
    {
        let mut path_counts = BTreeMap::<Vec<String>, usize>::new();
        for (_, components, _) in &candidates {
            *path_counts.entry(components.clone()).or_default() += 1;
        }
        loop {
            let mut by_suffix = BTreeMap::<String, Vec<usize>>::new();
            for (candidate, (_, components, depth)) in candidates.iter().enumerate() {
                by_suffix
                    .entry(trailing_path_suffix(components, *depth))
                    .or_default()
                    .push(candidate);
            }
            let mut deepened = false;
            for collisions in by_suffix.values().filter(|indices| indices.len() > 1) {
                for &candidate in collisions {
                    let (_, components, depth) = &mut candidates[candidate];
                    if *depth < components.len() {
                        *depth += 1;
                        deepened = true;
                    }
                }
            }
            if !deepened {
                break;
            }
        }

        for (index, components, depth) in candidates {
            if path_counts.get(&components).copied().unwrap_or_default() > 1 {
                continue;
            }
            let suffix = trailing_path_suffix(&components, depth);
            let group = &mut Arc::make_mut(&mut snapshot.worktree_groups)[index];
            if suffix != label {
                group.label_qualifier = Some(suffix);
            }
        }
    }
}

fn trailing_path_suffix(components: &[String], depth: usize) -> String {
    components[components.len().saturating_sub(depth)..].join("/")
}

fn project_cohort_effort(snapshot: &mut SidebarSnapshot, cache: &CohortSpendCache) {
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        group.cohort_effort = cache.groups.get(&group.key).cloned();
    }
}

fn project_pr_state_map(
    snapshot: &mut SidebarSnapshot,
    states: &BTreeMap<String, PrLink>,
    branch_ci: &BTreeMap<String, WorktreeCi>,
    diff_cache: &DiffStatsCache,
) {
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        group.pr_stack = Default::default();
        group.pr_conflicting = false;
        let Some(path) = group.git_checkout() else {
            continue;
        };
        let path = path.to_string_lossy();
        let link = states.get(path.as_ref());
        let ci = branch_ci.get(path.as_ref()).copied();
        if is_trunk_checkout(diff_cache, &path) {
            group.pr_state = None;
            group.pr_queue = None;
            group.ci = ci;
            group.pr_number = None;
            group.pr_url = None;
            continue;
        }
        group.pr_stack = link.map(|link| link.stack.clone()).unwrap_or_default();
        group.pr_state = link.map(|link| link.state);
        group.pr_queue = link.and_then(PrLink::queue).map(|queue| match queue {
            PrQueueFact::Queued { .. } => WorktreePrQueue::Queued,
            PrQueueFact::Dequeued { .. } => WorktreePrQueue::Dequeued,
        });
        group.pr_conflicting = matches!(
            link.and_then(PrLink::current_mergeability),
            Some(SettledMergeability::Conflicting(_))
        );
        group.ci = match link {
            Some(link) if matches!(link.state, WorktreePrState::Open | WorktreePrState::Merged) => {
                link.ci
            }
            _ => None,
        };
        group.pr_url = None;
        if let Some(link) = link
            && let Some(number) = link.number
        {
            group.pr_number = Some(number);
            group.pr_url = link.url.clone();
        }
    }
}

fn is_trunk_checkout(diff_cache: &DiffStatsCache, path: &str) -> bool {
    diff_cache.entries.get(path).is_some_and(|entry| {
        entry
            .branch
            .as_deref()
            .is_some_and(|branch| is_trunk_branch(branch, entry.trunk.as_deref()))
    })
}

/// The listed worktree roots whose pull request reads open, trunk checkouts
/// excluded as `project_pr_state_map` clears them: each seeds a group that
/// stands without rows.
fn open_pr_roots(
    snapshot: &SidebarSnapshot,
    states: &BTreeMap<String, PrLink>,
    diff_cache: &DiffStatsCache,
) -> Vec<String> {
    snapshot
        .worktree_roots
        .iter()
        .map(|root| root.to_string_lossy().into_owned())
        .filter(|path| {
            states
                .get(path)
                .is_some_and(|link| link.state == WorktreePrState::Open)
                && !is_trunk_checkout(diff_cache, path)
        })
        .collect()
}

/// A group seeded without rows stays only while a live run or an open pull
/// request still holds it once PR facts are projected.
fn drop_unheld_rowless_groups(snapshot: &mut SidebarSnapshot) {
    let unheld =
        |group: &SidebarWorktreeGroup| group.rows.is_empty() && !group.stands_without_rows();
    if snapshot.worktree_groups.iter().any(unheld) {
        Arc::make_mut(&mut snapshot.worktree_groups).retain(|group| !unheld(group));
    }
}

fn classify_trunk_sync(
    entry: &DiffStatsCacheEntry,
    label: &str,
    trunk_display: &str,
) -> Option<WorktreeTrunkSync> {
    if label == trunk_display {
        return None;
    }
    if entry.merge_in_progress == Some(true) {
        return Some(WorktreeTrunkSync::Reconciling);
    }
    if entry.clean == Some(true) && entry.landed == Some(true) && entry.did_work == Some(true) {
        return Some(WorktreeTrunkSync::Merged);
    }
    if entry.clean == Some(true)
        && entry.did_work == Some(false)
        && entry.commits == Some(0)
        && entry.behind == Some(0)
    {
        return Some(WorktreeTrunkSync::Pristine);
    }
    Some(WorktreeTrunkSync::Diverged)
}

/// Producer-vs-consumer inputs for one fold. The spine stays single: producer
/// flags only gate producer-owned side effects, and heavy lanes are plain data
/// supplied by `sidebar::refresh` or read from published caches.
pub struct FoldOpts<'a> {
    pub producing: bool,
    pub fresh_roots: Option<(Vec<PathBuf>, BTreeMap<PathBuf, String>)>,
    pub config: Option<Arc<crate::config::MachineConfig>>,
    pub lanes: Option<&'a crate::sidebar::refresh::RefreshedLanes>,
    pub agent_projection: crate::sidebar::agent_projection::AgentProjection,
}

/// Probed managed-server liveness for the rc badge. `None` means no probe was available this tick
/// (no pane frame, or an absent or stale reap cache).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RemoteControlServerHealth {
    /// A managed host pane exists *and* the provider's record shows it still
    /// serving. Pane presence alone outlives the child that answers for it.
    pub claude_host_serving: Option<bool>,
    pub codex_daemon_alive: Option<bool>,
}

/// Whether the Claude host counts as serving. The managed pane must exist, and
/// an enabled host must not have left a record saying its server died — a pane
/// outlives the child that answers for it, so presence alone reads healthy long
/// after the host stopped working. No record keeps the answer positive.
fn claude_host_serving(
    pane_present: bool,
    enabled: bool,
    liveness: crate::agents::runtime_control::RuntimeControlLiveness,
) -> bool {
    pane_present
        && !(enabled && liveness == crate::agents::runtime_control::RuntimeControlLiveness::Down)
}

impl RemoteControlServerHealth {
    fn probe(
        frame_panes: Option<&[crate::pane::PaneRef]>,
        project_root: Option<&Path>,
        logins: &crate::agents::RoomLoginSet,
        room_remote_control: &crate::config::RemoteControlConfig,
        daemon_inputs: Option<&DaemonReap>,
    ) -> Self {
        // A managed pane keeps the joined argv as its title for its whole life, so
        // pane presence alone cannot see a host whose child stopped serving. The
        // provider's own record of the serving process settles it; a host with no
        // record stays healthy, because absence of evidence is not a failure.
        let claude_rc_enabled = room_remote_control.enabled_for("claude");
        Self {
            claude_host_serving: frame_panes.map(|panes| {
                let pane_present = crate::daemon_view::claude_host_present(panes);
                // Probe only behind a live pane on an enabled host: a disabled or
                // paneless host has nothing the record could contradict.
                let liveness = match (project_root, logins.default_login("claude")) {
                    (Some(root), Some(login)) if claude_rc_enabled && pane_present => {
                        crate::agents::runtime_control::host_liveness(
                            "claude",
                            root,
                            &logins.env(&login),
                        )
                    }
                    _ => crate::agents::runtime_control::RuntimeControlLiveness::Unknown,
                };
                claude_host_serving(pane_present, claude_rc_enabled, liveness)
            }),
            codex_daemon_alive: daemon_inputs.map(|inputs| !inputs.daemon_pids.is_empty()),
        }
    }

    fn for_kind(self, kind: &str) -> Option<bool> {
        match kind {
            "claude" => self.claude_host_serving,
            "codex" => self.codex_daemon_alive,
            _ => None,
        }
    }
}

#[derive(Debug, Serialize)]
struct ProducerBindingFallbackLog<'a> {
    event: &'static str,
    at: Timestamp,
    workspace_id: &'a WorkspaceId,
    #[serde(flatten)]
    pairing: &'a LazyAgentPairingDiagnostic,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LazyPairingLogKey {
    workspace_id: WorkspaceId,
    kind: AgentKind,
    agent_id: AgentSessionId,
}

static LOGGED_LAZY_PAIRINGS: OnceLock<Mutex<HashMap<LazyPairingLogKey, u64>>> = OnceLock::new();

/// Renderer-independent sidebar projection. Call `project_local` before a
/// snapshot reaches rendering or notification evaluation.
///
/// Clones share agent-scaled collections, the group vector, and group rows. Local projection owns
/// pane metadata and detaches only collections changed by an exclusion.
#[derive(Clone, Debug)]
pub struct WorkspaceSnapshot(pub(crate) SidebarSnapshot);

impl WorkspaceSnapshot {
    pub(crate) fn snapshot(&self) -> &SidebarSnapshot {
        &self.0
    }
}

/// Fold the enrichments onto a base snapshot — one ordered spine for the
/// producer and every consumer, so the two paths can never drift. `frame` is
/// the live pane frame (panes plus the observed-or-produced pane stamp): the
/// producer's freshly resolved list, or the published `snapshot.json` a
/// consumer read back. `None` skips the pane overlay — a cold consumer start
/// (no publish yet) or a producer call with no live session — and leaves
/// `worktree_groups` empty while the rollup metadata remains available.
///
/// The fold reads only runtime caches and sidecars unless `opts.lanes` supplies
/// freshly refreshed account, spending, and PR values for projection.
#[expect(
    clippy::too_many_arguments,
    reason = "room state is explicit alongside runtime paths; local projection also needs the excluded pane"
)]
pub fn enrich(
    snapshot: SidebarSnapshot,
    frame: Option<&PaneFrame>,
    state: &StatePaths,
    runtime: &RuntimePaths,
    store: Option<&Store>,
    exclude: Option<&PaneId>,
    opts: FoldOpts<'_>,
    diag: &crate::diag::DiagSink,
) -> SidebarSnapshot {
    project_local(
        enrich_workspace(snapshot, frame, state, runtime, store, opts, diag),
        frame,
        exclude,
    )
}

pub fn enrich_workspace(
    snapshot: SidebarSnapshot,
    frame: Option<&PaneFrame>,
    state: &StatePaths,
    runtime: &RuntimePaths,
    store: Option<&Store>,
    opts: FoldOpts<'_>,
    diag: &crate::diag::DiagSink,
) -> WorkspaceSnapshot {
    WorkspaceSnapshot(enrich_core(
        snapshot, frame, state, runtime, store, opts, diag,
    ))
}

/// Apply the renderer-owned pane exclusion, own-view, and presence verdict.
pub fn project_local(
    workspace: WorkspaceSnapshot,
    frame: Option<&PaneFrame>,
    exclude: Option<&PaneId>,
) -> SidebarSnapshot {
    let mut snapshot = workspace.0;
    let Some(frame) = frame else {
        snapshot.presence = None;
        snapshot.own_view = None;
        return snapshot;
    };

    let idle_threshold_ms = snapshot.sidebar.afk_after_ms();
    let now_ms = snapshot.now.as_millisecond().max(0) as u64;
    snapshot.presence = frame
        .presence
        .clone()
        .map(|sample| SidebarPresence::classify(sample, now_ms, idle_threshold_ms));
    snapshot.own_view = exclude.and_then(|own| SidebarOwnView::from_frame(own, frame));
    if let Some(excluded) = exclude {
        if snapshot
            .agent_panes
            .iter()
            .any(|agent| agent.pane_id == *excluded)
        {
            Arc::make_mut(&mut snapshot.agent_panes).retain(|agent| agent.pane_id != *excluded);
        }
        // `remove_pane_rows` also clears the session focus register when the
        // excluded pane owns it. Exclusion has always hidden only the row, so
        // retain the pre-exclusion focus truth for fusion and watched-state.
        let focused_pane = snapshot.focused_pane.clone();
        let changed = snapshot.remove_pane_rows(excluded);
        snapshot.focused_pane = focused_pane;
        if changed {
            snapshot.sort_groups_for_presentation();
        }
    }
    snapshot
}

fn throttle_notices(workflows: &[crate::store::workflow_run::Record]) -> Vec<ThrottleNotice> {
    use crate::store::workflow_run::{Hold, Work};
    let workflow_waits = workflows
        .iter()
        .filter(|record| record.ended.is_none())
        .flat_map(|record| record.open.values())
        .filter_map(|step| match &step.work {
            Work::Held {
                since,
                hold: Hold::Room { reason, kind, .. },
            } => Some((*kind, *since, reason.as_str())),
            _ => None,
        });
    let mut notices: Vec<(Timestamp, ThrottleNotice)> = Vec::new();
    for (hold, since, reason) in workflow_waits {
        let Some(kind) = hold.filter(|kind| kind.needs_fix()) else {
            continue;
        };
        if let Some((oldest, notice)) = notices.iter_mut().find(|(_, notice)| notice.kind == kind) {
            notice.count += 1;
            if since < *oldest {
                *oldest = since;
                notice.reason = reason.to_owned();
            }
        } else {
            notices.push((
                since,
                ThrottleNotice {
                    kind,
                    reason: reason.to_owned(),
                    count: 1,
                },
            ));
        }
    }
    notices.sort_by_key(|(_, notice)| match notice.kind {
        crate::ids::HoldKind::CheckFailed => 0,
        crate::ids::HoldKind::Disk => 1,
        _ => 2,
    });
    notices.into_iter().map(|(_, notice)| notice).collect()
}

/// Read runs once for group seeds and starts needing a fix.
fn project_workflow_and_throttle_state(
    snapshot: &mut SidebarSnapshot,
    state: &StatePaths,
) -> Arc<[crate::store::workflow_run::Record]> {
    let records = crate::store::workflow_run::listing(state).unwrap_or_else(|err| {
        tracing::warn!(error = %err, "workflow runs unreadable for the sidebar");
        Arc::default()
    });
    snapshot.throttle_notices = throttle_notices(&records);
    records
}

fn project_due_messages(snapshot: &mut SidebarSnapshot, state: &StatePaths) {
    let messages = crate::store::message::cached_messages(state, false);
    for agent in Arc::make_mut(&mut snapshot.agents) {
        agent.due_messages = messages
            .iter()
            .filter(|message| {
                message.is_open_and_due(snapshot.now) && message.same_agent_card(agent)
            })
            .count();
    }
}

/// Fill the snapshot's own-lane table for the directories this pass folds:
/// each pane's and each provider-local session's, classified once apiece. A
/// snapshot with no project root leaves the table empty.
pub(super) fn fill_own_lanes(
    snapshot: &mut SidebarSnapshot,
    panes: &[crate::pane::PaneRef],
    sessions: &[crate::agents::LocalSessionObservation],
) {
    let Some(root) = snapshot.project_root.clone() else {
        return;
    };
    let mut lanes = BTreeMap::new();
    let dirs = panes
        .iter()
        .filter_map(crate::store::snapshot::pane_worktree_path)
        .map(str::to_owned)
        .chain(
            sessions
                .iter()
                .map(|session| session.workspace.to_string_lossy().into_owned()),
        );
    for dir in dirs {
        lanes
            .entry(dir)
            .or_insert_with_key(|dir| crate::worktree::own_lane(&root, Path::new(dir)));
    }
    snapshot.own_lanes = lanes;
}

/// A change here or in a step this calls times the `enrich_cached` bench, base against head,
/// before hand-off (Timing comparisons in `docs/contributing/running-gates.md`).
fn enrich_core(
    mut snapshot: SidebarSnapshot,
    frame: Option<&PaneFrame>,
    state: &StatePaths,
    runtime: &RuntimePaths,
    store: Option<&Store>,
    mut opts: FoldOpts<'_>,
    diag: &crate::diag::DiagSink,
) -> SidebarSnapshot {
    let producing = opts.producing;
    let machine_config = opts
        .config
        .take()
        .unwrap_or_else(crate::config::MachineConfig::load_lenient);
    // Attention timing is needed during pane projection, before the full config
    // fold builds provider panels and stamps context severity.
    snapshot.apply_machine_config(&machine_config);
    snapshot.typing_until = typing_deadlines(runtime, frame, machine_config.harness.typing_hold);
    let now_ms = crate::utils::time::unix_now_ms();
    fold_link_stats(&mut snapshot, runtime, now_ms);
    fold_upload(&mut snapshot, runtime, now_ms);
    let diff_cache = read_diff_stats_cache(&runtime.diff_stats_path());
    let cohort_spend_cache = read_cohort_spend_cache(&runtime.cohort_spend_path());
    let pipeline_cache = super::refresh::pipeline::read_pipeline_cache(&runtime.pipeline_path());
    let bookings_cache = super::refresh::bookings::read_bookings_cache(&runtime.bookings_path());
    let launched_cache = super::refresh::launched::read_launched_cache(&runtime.launched_path());
    let keep_warm_cache =
        super::refresh::keep_warm::read_keep_warm_cache(&runtime.keep_warm_path());

    // The room's enumerated group roots — a repo room's worktree checkouts, so
    // one parked outside the project root still earns its own pod instead of
    // folding into `external`. Directory rooms get git roots from each
    // git-backed row's resolved worktree during the row fold. The producer
    // passes its fresh enumeration in; a consumer reads the cached one back.
    if let Some((roots, channels)) = opts.fresh_roots.take() {
        snapshot = snapshot.with_worktree_roots(roots, channels);
    } else if snapshot.project_root.is_some() {
        let (roots, channels) = read_group_roots_cache(&runtime.group_roots_path())
            .as_ref()
            .as_ref()
            .map(|cache| (cache.roots.clone(), cache.marker_names.clone()))
            .unwrap_or_default();
        snapshot = snapshot.with_worktree_roots(roots, channels);
    }
    // The repo's durable worktree home, resolved purely from the project root
    // plus the `[agents.worktree] dir` template — independent of `git worktree list`,
    // so the cockpit spend scope still counts sessions from worktrees cleanup
    // has removed. Both modes derive it the same way, so producer and consumer
    // hash the same scope and read the same workspace-spending cache.
    if let Some(root) = snapshot.project_root.clone() {
        snapshot = snapshot.with_worktree_home(
            crate::worktree::worktree_parent(&root, &machine_config.agents.worktree).ok(),
        );
    }

    // Wiring state gates the live-pane fold (idle synthesis), so set it before
    // any pane-backed projection.
    snapshot.wired_kinds = opts.agent_projection.wiring.kinds;
    snapshot.untracked_kinds = opts.agent_projection.wiring.untracked;
    snapshot.wired_default_models = opts.agent_projection.wiring.default_models;

    // Bind caller-supplied provider-local observations before context/activity
    // enrichment. Discovery belongs to the room producer; every renderer keeps
    // the strict live-pane binding and discards paneless observations.
    let frame_panes = frame.map(PaneFrame::to_pane_refs);
    if let Some(panes) = frame_panes.as_deref() {
        fill_own_lanes(&mut snapshot, panes, &opts.agent_projection.local_sessions);
        let (next_snapshot, diagnostics) = snapshot
            .with_local_sessions_and_diagnostics(panes, opts.agent_projection.local_sessions);
        snapshot = next_snapshot;
        for event in diagnostics {
            diag.emit(event);
        }
    }

    // Fold each session's rich statusline context onto its agent state
    // (read-only; CLI producers write it). Both the context sidecar
    // and the per-tool activity heartbeats read only existing agent keys,
    // never enumerating historical sidecars. An empty room skips the reads.
    // Activity lands before the pane overlay so age, ranking, waiting guards,
    // and the stall window all see the truer per-tool value rather than
    // the turn-grained event timestamp.
    if !snapshot.agents.is_empty() {
        crate::harness::hibernate::project_hibernation(&mut snapshot, state, runtime);
    }
    snapshot = enrich_agent_sidecars(snapshot, runtime, &Instant::now);
    if !snapshot.agents.is_empty() {
        with_read_checks(runtime, |checks| {
            crate::harness::budget::project_parks(
                |agent| defer_agent_read(&mut checks.budget, agent, Instant::now()),
                &mut snapshot,
                runtime,
                store.map(Store::paths),
                &machine_config,
            );
        });
        // Catalog and launched-run waits are enrich-only; both producer and consumer attach them
        // here.
        let project_root = snapshot.project_root.clone();
        crate::harness::schedule::pending::project_pending_waits(
            &mut snapshot,
            state,
            project_root.as_deref(),
        );
        project_due_messages(&mut snapshot, state);
        crate::harness::idle_stop::project_requests(&mut snapshot, state);
        crate::store::raised::attach(&mut snapshot.agents, state);
    }
    let workflow_records = project_workflow_and_throttle_state(&mut snapshot, state);
    crate::harness::schedule::pending::project_workflow_waits(&mut snapshot, &workflow_records);
    // Only a run's open steps name supervised runs, so a room with none skips the listing.
    let supervised = if workflow_records.is_empty() {
        crate::store::run::RunListing::default()
    } else {
        crate::store::run::listing(&state.runs_dir).unwrap_or_default()
    };
    let workflow_seeds = workflows::seeds(
        &workflow_records,
        &crate::store::workflow_run::StepAgents::new(&supervised, &snapshot.agents),
    );
    // The pane fold seeds open-PR groups from the same reading the late PR
    // projection applies, so both see one map.
    let cached_pr_states;
    let (pr_states, branch_ci) = match opts.lanes {
        Some(lanes) => (&lanes.pr_states, &lanes.branch_ci),
        None => {
            cached_pr_states = read_pr_state_cache(&runtime.pr_state_path());
            (&cached_pr_states.states, &cached_pr_states.branch_ci)
        }
    };
    let pr_seeds = open_pr_roots(&snapshot, pr_states, &diff_cache);
    let outages = if producing {
        crate::harness::drainer_outage::read(runtime)
    } else {
        crate::harness::drainer_outage::read_passive(runtime)
    };
    snapshot.hook_drainer_outage = outages.first().map(|first| HookDrainerOutage {
        since: Timestamp::from_millisecond(first.since_ms.min(i64::MAX as u64) as i64)
            .unwrap_or(snapshot.now),
        agents: outages
            .iter()
            .map(|record| HookDrainerOutageAgent {
                agent_kind: record.agent_kind.clone(),
                agent_name: record.agent_name.clone(),
            })
            .collect(),
    });
    // An unreadable cursor or ingress tail reads as no lag rather than failing the fold.
    snapshot.hook_drain_lag = crate::store::ingress::drain_lag(state)
        .ok()
        .flatten()
        .filter(|lag| snapshot.now.duration_since(lag.since) > HOOK_DRAIN_LAG_THRESHOLD);
    snapshot.skipped_settings = crate::workspace::record::read_optional(&state.workspace_record)
        .ok()
        .flatten()
        .and_then(|record| crate::store::snapshot::SkippedSettings::of(&record.skipped));

    let episodes = super::unread::UnreadEpisodes::load(runtime);
    let read_marks = super::read_marks::ReadMarks::load(runtime);
    let alert_read = |agent: &AgentState| {
        agent.alert.as_ref().is_some_and(|alert| {
            super::unread::receipt_reaches(&read_marks, agent.agent_id.as_str(), alert.raised_at)
        })
    };
    if snapshot.agents.iter().any(alert_read) {
        for agent in Arc::make_mut(&mut snapshot.agents) {
            if alert_read(agent) {
                agent.alert = None;
            }
        }
    }
    let unread_row_ids = episodes.unread_row_ids(&read_marks);

    // Reap daemon-hooked session ghosts the app-server no longer holds. The cache
    // refresher publishes the live daemon pids plus loaded session IDs on the
    // reap TTL; the fetch and consumer lanes read that file, so they never scan
    // proc or contact the app-server. The probe runs for any root daemon-hooked
    // session or while the Codex rc toggle needs its health signal, so
    // pane-stamped daemon ghosts and a session-less rc host both refresh it.
    // Best-effort and fail-safe: no daemon process, an absent or stale cache, or an untrusted
    // loaded list keeps every session.
    let daemon_inputs = read_daemon_reap(runtime, crate::utils::time::unix_now_ms());
    let logins = crate::agents::RoomLoginSet::resolve(
        &state.workspace_record,
        snapshot.project_root.as_deref(),
        &machine_config,
    )
    .with_agents(&snapshot.agents);
    let room_remote_control = crate::remote_control::room_config_at(
        &machine_config.remote_control,
        &state.workspace_record,
    );
    let remote_control_health = RemoteControlServerHealth::probe(
        frame_panes.as_deref(),
        snapshot.project_root.as_deref(),
        &logins,
        &room_remote_control,
        daemon_inputs.as_ref(),
    );
    let daemon_inputs = daemon_inputs.unwrap_or_default();
    snapshot.reap_runtime(RuntimeReapInputs {
        daemon_pids: &daemon_inputs.daemon_pids,
        loaded: daemon_inputs.loaded.as_ref(),
        frame_panes: frame_panes.as_deref(),
        exclude_pane: None,
    });

    let demotion = with_read_checks(runtime, |checks| {
        let active: HashSet<_> = snapshot
            .agents
            .iter()
            .filter(|agent| !agent.is_provider_subagent() && !agent.agent_id.is_empty())
            .map(|agent| (&agent.kind, &agent.agent_id))
            .collect();
        checks.parks.retain(|(kind, id), _| {
            machine_config.resume.auto_continue && active.contains(&(kind, id))
        });
        crate::harness::auto_continue::park_demotion_for_logins(
            |agent| defer_agent_read(&mut checks.parks, agent, Instant::now()),
            store,
            runtime,
            &machine_config.resume,
            &logins,
            &snapshot.agents,
            snapshot.resume_outcomes.as_deref().unwrap_or_default(),
            snapshot.now,
        )
    });

    if let (Some(frame), Some(panes)) = (frame, frame_panes.as_deref()) {
        snapshot.panes_produced_at_ms = Some(frame.produced_at_ms);
        snapshot.panes_observed_at_ms = Some(frame.observed_at_ms);
        snapshot.viewed_panes = frame.viewed_panes.clone();
        snapshot.client_views = frame.client_views.clone();
        snapshot.client_modes = frame.client_modes.clone();
        snapshot.pane_session_name = Some(frame.session_name.clone());
        snapshot.focused_pane = frame.focused_pane.clone();
        snapshot.truth_degraded = truth_notice_for_frame(frame);
        let metrics = frame.pane_metrics().collect::<Vec<_>>();
        snapshot.only_daemon_view_remains = SidebarSnapshot::only_daemon_view(panes);
        let (next_snapshot, diagnostics, lazy_diagnostics) = snapshot
            .with_live_panes_and_diagnostics(
                panes,
                None,
                Some(&unread_row_ids),
                &demotion,
                Some(&workflow_seeds),
                &pr_seeds,
            );
        snapshot = next_snapshot;
        if producing && let Some(store) = store {
            log_lazy_pairing_ambiguities(&snapshot, store.paths(), &lazy_diagnostics);
        }
        for event in diagnostics {
            diag.emit(event);
        }
        apply_pane_metrics(&mut snapshot, metrics);
    }
    // Pane ownership excludes shadowed sessions before the shared attempt join.
    workflows::bind_agents(&mut snapshot, &workflow_records, &supervised);
    // Per-machine display preferences and the per-provider dashboard are
    // environment, not store, so the rollup base carries neither. The
    // producer probes accounts out of band and publishes them alongside its
    // walked spending; a consumer reads both published caches back — never a
    // per-tick fork or a store lock. Git rides the same split: the heavy-lane
    // refresher refreshes the per-worktree facts (single-flighted), while
    // consumers and the live fetch worker project the cached ones.
    let lanes = opts.lanes;
    let (mut folded, spending_caches) = fold_machine_config(
        snapshot,
        runtime,
        &machine_config,
        &room_remote_control,
        &logins,
        remote_control_health,
        lanes,
    );
    project_diff_stats(&mut folded, &diff_cache);
    disambiguate_group_labels(&mut folded);
    project_cohort_effort(&mut folded, &cohort_spend_cache);
    for group in Arc::make_mut(&mut folded.worktree_groups) {
        group.pipeline = group
            .team
            .as_ref()
            .and_then(|_| pipeline_cache.groups.get(&group.key).cloned());
    }
    folded.project_stuck_stages();
    super::refresh::keep_warm::project_cache_clocks(
        &mut folded,
        &keep_warm_cache,
        &machine_config.harness,
        runtime,
    );
    project_pr_state_map(&mut folded, pr_states, branch_ci, &diff_cache);
    drop_unheld_rowless_groups(&mut folded);
    snapshot = folded;
    // The fleet `value_tally` — the JSONL headline / month / trailing-year pile
    // read by the cockpit's headline figure and the bottom value corner — attaches
    // once, after every fold; `None` when nothing has ever been recorded.
    snapshot.value_tally = (!spending_caches.provider.spending.total.is_zero())
        .then(|| Arc::new(spending_caches.provider.spending.total.clone()));
    snapshot.workspace_value_tally = (!spending_caches.workspace.tally.is_zero())
        .then(|| Arc::new(spending_caches.workspace.tally.clone()));
    // The live overlay rides the same fold: a context sidecar push wakes the
    // consumer, the refold lands the session's fresh cost on its row, and the
    // cockpit's headline retargets in the same frame — no waiting out the
    // walk's TTL.
    apply_live_today_spend(&mut snapshot, &spending_caches.workspace);
    apply_live_day_spend(&mut snapshot, &spending_caches.workspace);
    crate::harness::budget::project_budget_views(
        &mut snapshot,
        runtime,
        store.map(Store::paths),
        &machine_config,
        &spending_caches.provider,
        &logins,
    );
    crate::harness::auto_redeem::project_redeem_forecasts(
        &mut snapshot,
        runtime,
        &machine_config.harness.auto_redeem,
        &logins,
    );
    super::unread::derive(&mut snapshot, &episodes, &read_marks);
    super::attention::AttentionStamps::load(runtime).derive(&mut snapshot);
    bookings::attach(&mut snapshot, &bookings_cache);
    launched::attach(&mut snapshot, &launched_cache);
    awaited::attach(&mut snapshot);
    // Late git, unread and attention facts land after the pane fold's initial
    // sort, so publish the spine once all presentation inputs are present.
    snapshot.sort_groups_for_presentation();
    snapshot
}

fn typing_deadlines(
    runtime: &RuntimePaths,
    frame: Option<&PaneFrame>,
    hold: Option<std::time::Duration>,
) -> HashMap<PaneId, jiff::Timestamp> {
    let Some((frame, hold)) = frame.zip(hold) else {
        return HashMap::new();
    };
    let record = if InputSource::uses_tty() {
        TypingRecord::load(runtime)
    } else {
        TypingRecord::default()
    };
    let clients = frame
        .presence
        .as_ref()
        .map_or(&[][..], |sample| sample.client_views.as_slice());
    let empty_clocks = BTreeMap::new();
    let clocks = frame
        .presence
        .as_ref()
        .map_or(&empty_clocks, |sample| &sample.client_input_ms);
    let source = InputSource::for_platform(&record, clients, clocks);
    record
        .panes()
        .chain(clients.iter().map(|client| &client.pane_id))
        .filter_map(|pane| {
            let until = source.deadline(pane, Some(hold))?;
            let until = jiff::Timestamp::from_millisecond(i64::try_from(until).ok()?).ok()?;
            Some((pane.clone(), until))
        })
        .collect()
}

fn truth_notice_for_frame(frame: &crate::sidebar::frame::PaneFrame) -> Option<TruthNotice> {
    let since_ms = frame
        .carried_panes
        .iter()
        .map(|pane| pane.carried_since_ms)
        .min()?;
    Some(TruthNotice {
        carried: frame.carried_panes.len(),
        since_ms,
        pane_ids: frame
            .carried_panes
            .iter()
            .map(|pane| pane.pane_id.clone())
            .collect(),
    })
}

fn log_lazy_pairing_ambiguities(
    snapshot: &SidebarSnapshot,
    state: &crate::StatePaths,
    diagnostics: &[LazyAgentPairingDiagnostic],
) {
    let mut active = HashSet::new();
    let mut append = Vec::new();
    if let Ok(mut logged) = LOGGED_LAZY_PAIRINGS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        for pairing in diagnostics {
            let key = lazy_pairing_log_key(snapshot, pairing);
            active.insert(key.clone());
            let Some(signature) = lazy_pairing_signature(pairing) else {
                append.push(pairing);
                continue;
            };
            if logged.get(&key).copied() != Some(signature) {
                logged.insert(key, signature);
                append.push(pairing);
            }
        }
        logged.retain(|key, _| key.workspace_id != snapshot.workspace_id || active.contains(key));
    } else {
        append.extend(diagnostics);
    }

    for pairing in append {
        crate::diag::binding::append(
            state,
            &ProducerBindingFallbackLog {
                event: "producer_lazy_agent_pairing",
                at: Timestamp::now(),
                workspace_id: &snapshot.workspace_id,
                pairing,
            },
        );
    }
}

fn lazy_pairing_log_key(
    snapshot: &SidebarSnapshot,
    pairing: &LazyAgentPairingDiagnostic,
) -> LazyPairingLogKey {
    LazyPairingLogKey {
        workspace_id: snapshot.workspace_id.clone(),
        kind: pairing.kind.clone(),
        agent_id: pairing.agent_id.clone(),
    }
}

fn lazy_pairing_signature(pairing: &LazyAgentPairingDiagnostic) -> Option<u64> {
    let signature = serde_json::json!({
        "kind": &pairing.kind,
        "agent_id": &pairing.agent_id,
        "worktree_path": &pairing.worktree_path,
        "selected_pane": &pairing.selected_pane,
        "selected_pane_process_start": &pairing.selected_pane_process_start,
        "method": &pairing.method,
        "candidates": &pairing.candidates,
    });
    let bytes = serde_json::to_vec(&signature).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(hasher.finish())
}

fn apply_pane_metrics(snapshot: &mut SidebarSnapshot, metrics: Vec<(PaneId, PaneMetrics)>) {
    if metrics.is_empty() {
        return;
    }
    let metrics: HashMap<PaneId, PaneMetrics> = metrics.into_iter().collect();
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        for row in Arc::make_mut(&mut group.rows) {
            let Some(pane) = row.pane.as_ref() else {
                continue;
            };
            let Some(metric) = metrics.get(&pane.pane_id) else {
                continue;
            };
            if let Some(process) = row.as_process_mut() {
                process.rss_kb = metric.rss_kb;
                process.cpu_pct = metric.cpu_pct;
                process.io_bps = metric.io_bps;
                if let Some(state) = metric.process_state {
                    process.state = state;
                }
            }
        }
    }
}

/// Fold the provider dashboard and caches onto a snapshot whose machine config
/// has already been applied (`apply_machine_config`). Without supplied lanes,
/// it reads the producer's published `accounts.json` and spending caches. With
/// supplied lanes, it projects the freshly refreshed values for the final
/// producer snapshot without re-reading those cache files.
fn fold_machine_config(
    snapshot: SidebarSnapshot,
    runtime: &RuntimePaths,
    config: &crate::config::MachineConfig,
    room_remote_control: &crate::config::RemoteControlConfig,
    logins: &crate::agents::RoomLoginSet,
    remote_control_health: RemoteControlServerHealth,
    lanes: Option<&crate::sidebar::refresh::RefreshedLanes>,
) -> (SidebarSnapshot, SpendingCaches) {
    let (accounts, spending) = if let Some(lanes) = lanes {
        (lanes.accounts.clone(), lanes.spending.clone())
    } else {
        let accounts = cached_accounts_for_snapshot(runtime, logins);
        // Consumers read producer publications only. A missing workspace
        // sidecar stays absent until the room host supplies it.
        let spending = super::refresh::consumer_spending_caches(runtime, &snapshot);
        (accounts, spending)
    };
    let mut snapshot = fold_machine_config_after_apply(
        snapshot,
        config,
        accounts,
        &spending.provider.spending.by_login,
        remote_control_health,
        room_remote_control,
        logins,
        PanelScope::Current,
    );
    // Every fold merges the producer-published account windows read-only. The
    // refresh lane owns writes.
    apply_cached_rate_limits(&mut snapshot, runtime, logins);
    apply_credits_cache(&mut snapshot, runtime, &config.accounts, logins);
    (snapshot, spending)
}

/// Build the provider-dashboard projection from user-scoped published caches
/// at `now`, without reading a room snapshot or starting a spending walk.
pub fn provider_panels_from_caches(
    runtime: &RuntimePaths,
    logins: &crate::agents::RoomLoginSet,
    config: &crate::config::MachineConfig,
    accounts: BTreeMap<crate::ids::LoginKey, crate::agents::AgentAccount>,
    provider_spending: &crate::agents::spending::ProviderSpendingCache,
    now: Timestamp,
) -> Vec<SidebarProviderPanel> {
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), Vec::new(), now);
    let mut config = config.clone();
    // The query surface needs every qualifying provider while retaining the
    // dashboard's usage ranking; local display caps and explicit tabs only
    // control the sidebar's screen layout.
    config.theme.display.provider_list = vec!["all".to_owned()];
    snapshot = fold_machine_config_with(
        snapshot,
        &config,
        accounts,
        &provider_spending.spending.by_login,
        RemoteControlServerHealth::default(),
        &config.remote_control,
        logins,
        PanelScope::Current,
    );
    apply_cached_rate_limits(&mut snapshot, runtime, logins);
    apply_credits_cache_at(
        &mut snapshot,
        runtime,
        &config.accounts,
        logins,
        now.as_millisecond().max(0) as u64,
    );
    crate::harness::budget::project_budget_views(
        &mut snapshot,
        runtime,
        None,
        &config,
        provider_spending,
        logins,
    );
    crate::harness::auto_redeem::project_redeem_forecasts(
        &mut snapshot,
        runtime,
        &config.harness.auto_redeem,
        logins,
    );
    snapshot.providers
}

/// One login's panel from the published caches at `now`: its kind's panel under
/// the native selection for `default`, under a selection naming it otherwise.
fn provider_panel_for_login(
    runtime: &RuntimePaths,
    login: &crate::agents::ProviderLogin,
    catalog: Option<&crate::agents::LoginCatalog>,
    config: &crate::config::MachineConfig,
    account: Option<crate::agents::AgentAccount>,
    provider_spending: &crate::agents::spending::ProviderSpendingCache,
    now: Timestamp,
) -> Option<SidebarProviderPanel> {
    let logins = if login.name().is_default() {
        crate::agents::RoomLoginSet::native()
    } else {
        let selection =
            crate::ids::RoomLogins::from([(login.kind().clone(), login.name().clone())]);
        crate::agents::RoomLoginSet::new(
            Some(selection.into()),
            catalog.cloned(),
            crate::agents::ambient_env(),
        )
    };
    let accounts = account
        .map(|account| (login.key(), account))
        .into_iter()
        .collect();
    provider_panels_from_caches(runtime, &logins, config, accounts, provider_spending, now)
        .into_iter()
        .find(|panel| panel.kind == login.kind().as_str())
}

/// Which of the room's logins earn a provider block in one fold.
#[derive(Clone, Copy, Debug)]
pub(super) enum PanelScope {
    /// The account each kind launches under: what the dashboard shows.
    Current,
    /// Every login a live agent or the room default uses: what the producer
    /// fuses rate limits, usage, and credits for.
    InUse,
}

#[expect(
    clippy::too_many_arguments,
    reason = "machine and room remote-control policy stay separate inputs to the badge"
)]
pub(super) fn build_provider_panels_with(
    snapshot: &SidebarSnapshot,
    config: &crate::config::MachineConfig,
    accounts: &BTreeMap<crate::ids::LoginKey, crate::agents::AgentAccount>,
    provider_spending: &BTreeMap<crate::ids::LoginKey, crate::agents::SpendTally>,
    remote_control_health: RemoteControlServerHealth,
    room_remote_control: &crate::config::RemoteControlConfig,
    logins: &crate::agents::RoomLoginSet,
    scope: PanelScope,
) -> Vec<SidebarProviderPanel> {
    let mut remote_control_flags: BTreeMap<String, RemoteControlBadge> = BTreeMap::new();
    for adapter in crate::agents::all_definitions() {
        let definition = adapter.spec();
        let machine_toggle = config.remote_control.enabled_for(definition.kind);
        let config_toggle = room_remote_control.enabled_for(definition.kind);
        let pane_auto = definition.capabilities.remote_control.pane_sessions
            && logins.default_login(definition.kind).is_some_and(|login| {
                adapter
                    .remote_control_status(accounts.get(&login.key()), &logins.env(&login))
                    .pane_auto
            });
        remote_control_flags.insert(
            definition.kind.to_owned(),
            remote_control_badge(
                machine_toggle && !config_toggle,
                config_toggle,
                pane_auto,
                remote_control_health.for_kind(definition.kind),
            ),
        );
    }

    let shown = match scope {
        PanelScope::Current => logins.current_keys(),
        PanelScope::InUse => logins.keys_in_use(),
    };
    let spending = shown
        .iter()
        .filter_map(|key| {
            Some((
                key.clone(),
                provider_spending.get(&logins.pool(key))?.clone(),
            ))
        })
        .collect();
    snapshot.build_provider_panels(
        &config.theme,
        matches!(scope, PanelScope::InUse),
        &config.accounts,
        accounts,
        &remote_control_flags,
        &spending,
        &shown,
    )
}

/// Apply the resolved config and already-resolved accounts onto the snapshot:
/// the per-provider `⇅ rc` flags, the dashboard aggregates for `scope`'s
/// logins, and each agent row's context-severity verdict.
#[expect(
    clippy::too_many_arguments,
    reason = "machine and room remote-control policy stay separate inputs to the badge"
)]
pub(super) fn fold_machine_config_with(
    mut snapshot: SidebarSnapshot,
    config: &crate::config::MachineConfig,
    accounts: BTreeMap<crate::ids::LoginKey, crate::agents::AgentAccount>,
    provider_spending: &BTreeMap<crate::ids::LoginKey, crate::agents::SpendTally>,
    remote_control_health: RemoteControlServerHealth,
    room_remote_control: &crate::config::RemoteControlConfig,
    logins: &crate::agents::RoomLoginSet,
    scope: PanelScope,
) -> SidebarSnapshot {
    snapshot.apply_machine_config(config);
    fold_machine_config_after_apply(
        snapshot,
        config,
        accounts,
        provider_spending,
        remote_control_health,
        room_remote_control,
        logins,
        scope,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "machine and room remote-control policy stay separate inputs to the badge"
)]
fn fold_machine_config_after_apply(
    mut snapshot: SidebarSnapshot,
    config: &crate::config::MachineConfig,
    accounts: BTreeMap<crate::ids::LoginKey, crate::agents::AgentAccount>,
    provider_spending: &BTreeMap<crate::ids::LoginKey, crate::agents::SpendTally>,
    remote_control_health: RemoteControlServerHealth,
    room_remote_control: &crate::config::RemoteControlConfig,
    logins: &crate::agents::RoomLoginSet,
    scope: PanelScope,
) -> SidebarSnapshot {
    let sign_in = |agent: &crate::agents::AgentState| {
        accounts
            .get(&agent.login_key())
            .and_then(crate::agents::AgentAccount::sign_in)
    };
    if snapshot
        .agents
        .iter()
        .any(|agent| agent.sign_in != sign_in(agent))
    {
        for agent in Arc::make_mut(&mut snapshot.agents) {
            agent.sign_in = sign_in(agent);
        }
    }

    // Stamp each agent row's context-severity verdict now that the
    // `[theme.display.context_meter]` bands are known — classified once here, on both the
    // producer and consumer fold, so the renderer's color ramp and any future
    // signal emitter read one authority instead of re-deriving the tier.
    stamp_context_severity(
        Arc::make_mut(&mut snapshot.worktree_groups).as_mut_slice(),
        &config.theme.display.context_meter,
    );

    snapshot.providers = build_provider_panels_with(
        &snapshot,
        config,
        &accounts,
        provider_spending,
        remote_control_health,
        room_remote_control,
        logins,
        scope,
    );
    snapshot
}

/// Derive the rc badge from enablement and the managed-server probe. An absent
/// probe stays healthy to avoid a false red flash before the first pane frame or
/// reap-cache publish; only a configured server positively observed down is red.
/// A host the user waived for this room's run is muted, never alarming.
fn remote_control_badge(
    waived: bool,
    config_toggle: bool,
    pane_auto: bool,
    server_alive: Option<bool>,
) -> RemoteControlBadge {
    if waived && !pane_auto {
        RemoteControlBadge::OffForRun
    } else if !config_toggle && !pane_auto {
        RemoteControlBadge::Hidden
    } else if config_toggle && server_alive == Some(false) {
        RemoteControlBadge::Down
    } else {
        RemoteControlBadge::Healthy
    }
}

/// Stamp [`SidebarRow::context_severity`] on every agent row from the
/// `[theme.display.context_meter]` bands: [`crate::agents::ContextSeverity::classify`] over
/// the row's gauge inputs, the one verdict the renderer's color ramp and any
/// future signal emitter read. Process rows carry no context and stay `None`.
fn stamp_context_severity(
    groups: &mut [SidebarWorktreeGroup],
    bands: &crate::config::ContextMeterConfig,
) {
    for group in groups {
        for row in Arc::make_mut(&mut group.rows) {
            if row.is_agent() {
                let severity = crate::agents::ContextSeverity::classify(
                    row.context_meter(bands.scale).percent.unwrap_or(0),
                    row.context_fill()
                        .and_then(crate::agents::context::reading::ContextFill::tokens),
                    bands,
                );
                if let Some(agent) = row.as_agent_mut() {
                    agent.context_severity = Some(severity);
                }
            }
        }
    }
}
