//! Producer-published launched peers: each agent or team an agent in this room launched
//! directly (`AgentState::launched_by`), one entry per solo launch or team cohort, read on
//! the room's Audit rows while its launching agent has a living row there (following swaps
//! through `address::launch_row`) so a closed entry stays listed for as long as its
//! launching agent lives and the room's Audit rows still hold its row, and drops (with its
//! pull request branch demand) once its launcher ends. On every pass, an entry reads its
//! launch checkout (`AgentState::lane_checkout`, else `worktree_path`) for its branch and,
//! for a team while alive and on the first pass that sees it closed, its board (`Done`,
//! kept while closed so a later team in that checkout never rewrites it, and carrying the
//! last reading while the board is unreadable), and pre-publishes the finish instant (from
//! rows carrying a rest stamp of their own, else its end on close, never registration),
//! verdict, and reopen session id the entry would show if it closed now (from the launch's
//! holder row through `agents::state::launch_holder`, so a failed unbound swap reservation
//! never shadows the standing session), alongside whether this pass saw it closed
//! (`closed`) and whether any non-provisional row of it has begun a turn or come to rest
//! (`begun`, carried once true). That lets the first fold after a resting entry or team
//! closes, even while its `Ended` event has not drained yet, hold its mark, tone, runtime,
//! round, and place without flashing `starting` or waiting for the next lane pass; a
//! mid-turn close draws `–` without a runtime until the next pass publishes its recorded
//! verdict and end, without predicting a verdict. A subagent, a booked fire's launch, and a
//! workflow step carry no such link. Which card owns an entry, what it has alive, its live
//! rest instant, and its round are joined in enrichment (`crate::sidebar::enrich::launched`).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentState, AgentStatus, LaunchedBy, TurnPhase};
use crate::config::{MachineConfig, TeamsConfig};
use crate::harness::cache_keepalive::SeatPolicy;
use crate::harness::when::CiSource;
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::snapshot::{BookingPr, BookingStarts, LaunchedVerdict, SidebarSnapshot};
use crate::{RuntimePaths, Store};

use super::bookings::{agent_over, audit_rows, branch_pr, row_checkout, team_done};

#[cfg(test)]
mod tests;

const LAUNCHED_CACHE_VERSION: u32 = 3;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::sidebar) struct LaunchedCache {
    pub version: u32,
    pub launched: Vec<LaunchedFacts>,
}

/// One launch an agent made directly: a solo peer, or every seat of a team cohort.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::sidebar) struct LaunchedFacts {
    pub launched_by: LaunchedBy,
    /// A team by its name, else the peer's profile, else its kind.
    pub starts: BookingStarts,
    /// Provider kind of a solo launch; absent for a team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AgentKind>,
    /// A team cohort's lane other than trunk's, else the peer's named lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// A team cohort's instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::ids::TeamInstanceId>,
    /// A team's configured leader role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader: Option<String>,
    /// A solo peer's launch description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The launch ids of its rows, sorted, each once.
    pub launches: Vec<String>,
    /// Its first registration.
    pub at: Timestamp,
    /// Whether this pass saw none of the entry's rows alive. Kept apart from `finished_at`
    /// so a live resting entry can pre-publish its close state while `enrich::launched`
    /// requires `!closed && !begun` to read an entry as starting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    /// Whether any non-provisional row of the entry has begun a turn or come to rest
    /// (carried once true across passes so a live reset without turn stamps keeps its
    /// history). With `closed`, lets `enrich::launched` tell a launch whose card has not
    /// landed yet from a live entry whose card just left the fold before its end drains.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub begun: bool,
    /// The instant the entry finishes if closed: for a solo agent its launch holder's rest
    /// instant when that non-provisional row carries a rest stamp of its own (once not
    /// mid-turn, else its end once closed); for a team whose `team_done` is `true` the
    /// latest rest instant across its non-provisional holder rows that rested (while every
    /// live holder is not active, else on close); for any other closed entry (including one
    /// whose rows never rested) the newest end stamp of its rows (falling back to a failed
    /// provisional launch's failure stamp when no `Ended` event followed, else its first
    /// registration); never later than its end once closed. `None` while alive and mid-turn,
    /// short of `Done`, or with no non-provisional row carrying a rest stamp yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// Whether a team entry's board in its launch checkout (`AgentState::lane_checkout`,
    /// else `worktree_path`) reads `Done`: read while a row of the team is alive and on the
    /// first pass that sees it closed (no prior publication or prior `closed == false`),
    /// carrying the previous publication while unreadable; once seen closed, kept
    /// until a row of the team is alive again. `None` for a solo entry or a team whose board
    /// no eligible pass has read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_done: Option<bool>,
    /// The verdict the entry reads once closed, pre-published on every pass so closing a
    /// resting entry never flashes `–` before the next pass: for a solo agent its launch
    /// holder's Audit row status (or kept verdict at idle), or `Success` for a team whose
    /// `team_done` is `true`. Hidden by `enrich::launched` while the entry is live or
    /// starting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<LaunchedVerdict>,
    /// The session id to reopen once closed, pre-published on every pass for a solo agent
    /// whose launch holder's Audit row is resumable and whose recorded working directory
    /// existed when this lane last read it. Hidden by `enrich::launched` while the entry is
    /// live or starting; never carried across passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen_session: Option<AgentSessionId>,
    /// The branch in the RimZ marker of the entry's launch checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub pr: BookingPr,
}

pub(in crate::sidebar) fn read_launched_cache(path: &Path) -> LaunchedCache {
    let cache: LaunchedCache = crate::disk::atomic::read_json_cache(path);
    if cache.version == LAUNCHED_CACHE_VERSION {
        cache
    } else {
        LaunchedCache::default()
    }
}

pub(super) fn refresh_launched_for(
    snapshot: &SidebarSnapshot,
    store: Option<&Store>,
    runtime: &RuntimePaths,
    config: &MachineConfig,
    loaded_teams: Option<&TeamsConfig>,
) {
    let path = runtime.launched_path();
    let prior = read_launched_cache(&path);
    let launched = match snapshot.project_root.as_deref() {
        Some(root) if wanted(snapshot, &prior) => {
            let Some(rows) = audit_rows(store) else {
                return;
            };
            let room = Room {
                rows: &rows,
                source: &CiSource::read(runtime),
                root,
            };
            let mut launched = collect(&room, &prior);
            if launched
                .iter()
                .any(|facts| matches!(facts.starts, BookingStarts::Team(_)))
            {
                match loaded_teams {
                    Some(teams) => name_leaders(&mut launched, teams),
                    None => {
                        name_leaders(&mut launched, &SeatPolicy::load(config, Some(root)).teams)
                    }
                }
            }
            launched
        }
        _ => Vec::new(),
    };
    let refreshed = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched,
    };
    if refreshed == prior {
        return;
    }
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &refreshed) {
        tracing::debug!(path = %path.display(), %error, "sidebar launched cache write failed");
    }
}

/// Whether the pass reads the room's Audit rows: the room has an agent, or the last
/// publication holds an entry. A peer that launched and ended between two passes has no
/// row in the fold, so no row of the fold can gate the read.
fn wanted(snapshot: &SidebarSnapshot, prior: &LaunchedCache) -> bool {
    !prior.launched.is_empty() || !snapshot.agents.is_empty()
}

/// A row an agent launched directly: it carries the launcher's link, and is no
/// `rimz subagents` child and no booked fire's launch.
fn launched_peer(agent: &AgentState) -> bool {
    agent.launched_by.is_some() && !agent.is_launched_child() && agent.loop_fire.is_none()
}

/// The room one pass reads.
struct Room<'a> {
    /// The room's Audit rows, ended and replaced ones included.
    rows: &'a [AgentState],
    source: &'a CiSource,
    root: &'a Path,
}

/// Whether `launcher`'s launch has a living row in the room's Audit `rows`, following a
/// swap as `enrich::bookings::living_row` follows it in the fold.
fn launcher_alive(rows: &[AgentState], launcher: &LaunchedBy) -> bool {
    crate::address::launch_row(rows.iter(), &launcher.kind, &launcher.agent_id)
        .is_some_and(|agent| agent.ended_at.is_none())
}

/// Every launched entry whose rows remain in `room.rows` and whose launcher has a living
/// row there, in launch order. Entries whose rows have left the Audit rows or whose
/// launcher has ended drop on the pass that sees them gone.
fn collect(room: &Room<'_>, prior: &LaunchedCache) -> Vec<LaunchedFacts> {
    // A team groups by its cohort, a solo peer by its launch, so a molt's two rows on one
    // launch id are one entry; first-seen order breaks a tie on the launch time.
    let mut alive_launchers: HashMap<(&crate::ids::AgentKind, &AgentSessionId), bool> =
        HashMap::new();
    let mut groups: Vec<(&LaunchedBy, Vec<&AgentState>)> = Vec::new();
    let mut at: HashMap<(&str, &str, String), usize> = HashMap::new();
    for agent in room.rows.iter().filter(|agent| launched_peer(agent)) {
        let Some(launcher) = agent.launched_by.as_ref() else {
            continue;
        };
        let alive = *alive_launchers
            .entry((&launcher.kind, &launcher.agent_id))
            .or_insert_with(|| launcher_alive(room.rows, launcher));
        if !alive {
            continue;
        }
        let key = agent.team_instance().map_or_else(
            || agent.launch_key().to_string(),
            |instance| format!("team {instance}"),
        );
        let index = *at
            .entry((launcher.kind.as_str(), launcher.agent_id.as_str(), key))
            .or_insert_with(|| {
                groups.push((launcher, Vec::new()));
                groups.len() - 1
            });
        groups[index].1.push(agent);
    }
    let mut facts: Vec<LaunchedFacts> = Vec::new();
    for (launcher, rows) in groups {
        let launches: BTreeSet<String> = rows
            .iter()
            .map(|agent| agent.launch_key().to_string())
            .collect();
        let launches: Vec<String> = launches.into_iter().collect();
        let before = prior
            .launched
            .iter()
            .find(|before| before.launches.iter().any(|id| launches.contains(id)));
        let entry = read_entry(room, launcher, &rows, launches, before);
        facts.push(carry(room, entry, before));
    }
    facts.sort_by_key(|facts| facts.at);
    facts
}

#[cfg(test)]
pub(in crate::sidebar) fn collect_for_tests(
    rows: &[AgentState],
    root: &Path,
    runtime: &RuntimePaths,
    prior: &LaunchedCache,
) -> LaunchedCache {
    let room = Room {
        rows,
        source: &CiSource::read(runtime),
        root,
    };
    LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: collect(&room, prior),
    }
}

/// The rest instant of one `AgentState` row when it is a non-provisional session carrying a
/// rest stamp of its own (a kept verdict's finish clock when both recorded and displayed
/// status are `Idle`, or a recorded `finished_at`, `turn_ended_at`, or `last_prompt_at`),
/// through the shared launched-child rule (`AgentState::rest_instant`) without reaching its
/// registration fallback. Returns `None` for any provisional launch row (never registered a
/// provider session, even when `AgentLaunchState::Failed` stamps `finished_at` on close) and
/// for any row with no rest stamp of its own.
pub(in crate::sidebar) fn row_rest_instant(
    agent: &AgentState,
    displayed_status: AgentStatus,
) -> Option<Timestamp> {
    if agent.agent_id.is_provisional() {
        return None;
    }
    if let Some(finished) = agent
        .kept_verdict
        .filter(|_| agent.status == AgentStatus::Idle && displayed_status == AgentStatus::Idle)
        .and_then(|kept| kept.finished_at)
    {
        return Some(finished);
    }
    if agent.finished_at.is_none()
        && agent.turn_ended_at.is_none()
        && agent.last_prompt_at.is_none()
    {
        return None;
    }
    agent.rest_instant()
}

/// The instant `agent` ended: its recorded `ended_at`, else the failure stamp of a
/// provisional launch that failed without a subsequent `Ended` lifecycle event
/// (`AgentState::session_over`).
fn row_end_instant(agent: &AgentState) -> Option<Timestamp> {
    agent.ended_at.or_else(|| {
        (agent.agent_id.is_provisional() && agent.status == AgentStatus::Failed)
            .then(|| agent.finished_at.unwrap_or(agent.last_activity))
    })
}

/// A closed solo agent's recorded verdict: its status, or its kept verdict when resting at
/// `Idle`.
fn solo_verdict(agent: &AgentState) -> Option<LaunchedVerdict> {
    let status = match agent.status {
        AgentStatus::Idle => agent.kept_verdict.map_or(agent.status, |kept| kept.status),
        status => status,
    };
    match status {
        AgentStatus::Success => Some(LaunchedVerdict::Success),
        AgentStatus::Failed => Some(LaunchedVerdict::Failed),
        _ => None,
    }
}

/// Whether `agent` is working (recorded status active or phase parked), whatever attention
/// its card shows. Shared by this lane and `enrich::launched::member_rest`.
pub(in crate::sidebar) fn row_active(agent: &AgentState) -> bool {
    matches!(
        agent.status,
        AgentStatus::Running | AgentStatus::Waiting | AgentStatus::Paused | AgentStatus::Sleeping
    ) || agent.phase == TurnPhase::Parked
}

/// Whether `agent` has begun a turn or come to rest: a non-provisional row that is
/// mid-turn (`row_active`), holds a recorded verdict (`solo_verdict`), or carries a turn or
/// rest stamp (`last_prompt_at`, `turn_ended_at`, `finished_at`, `kept_verdict`).
/// Provisional launch placeholders (`AgentLaunchState::Starting` / `Bound`) are excluded
/// because a prompted launch seeds them with `AgentStatus::Running` before the provider
/// registers or its card lands.
fn row_begun(agent: &AgentState) -> bool {
    !agent.agent_id.is_provisional()
        && (row_active(agent)
            || solo_verdict(agent).is_some()
            || agent.last_prompt_at.is_some()
            || agent.turn_ended_at.is_some()
            || agent.finished_at.is_some()
            || agent.kept_verdict.is_some())
}

/// One entry from its `rows`: what it starts, its solo provider kind (absent for a team),
/// its lane, its text, its verdict, and its reopen session id from its launch holder
/// (`agents::state::launch_holder`, newest by swap epoch then registration; Audit rows
/// arrive by kind and agent id), its launch checkout's branch on every pass, a team's board
/// reading while alive and on the first pass that sees it closed (carrying `before`'s
/// `team_done` while unreadable and keeping that reading while closed), `begun` carried
/// once true, whether this pass saw it closed, and the finish instant it reads if closed
/// now.
fn read_entry(
    room: &Room<'_>,
    launcher: &LaunchedBy,
    rows: &[&AgentState],
    launches: Vec<String>,
    before: Option<&LaunchedFacts>,
) -> LaunchedFacts {
    let mut rows = rows.to_vec();
    rows.sort_by_key(|agent| std::cmp::Reverse((agent.epoch, agent.registered_at)));
    let holders = crate::agents::state::launch_holder(&rows);
    let holder = holders.first().copied().unwrap_or(rows[0]);
    let at = rows
        .iter()
        .map(|agent| agent.registered_at.unwrap_or(agent.last_activity))
        .min()
        .unwrap_or(holder.last_activity);
    let closed = holders.iter().all(|agent| agent_over(room.rows, agent));
    let ended_at = closed.then(|| {
        holders
            .iter()
            .filter_map(|agent| row_end_instant(agent))
            .max()
            .or_else(|| rows.iter().filter_map(|agent| row_end_instant(agent)).max())
            .unwrap_or(at)
    });
    let team = holder.team_instance();
    let (starts, kind, lane) = match &team {
        Some(instance) => (
            BookingStarts::Team(instance.team().to_owned()),
            None,
            instance
                .lane()
                .filter(|lane| **lane != crate::ids::LaneName::trunk())
                .map(ToString::to_string),
        ),
        None => (
            BookingStarts::Profile(
                holder
                    .profile
                    .clone()
                    .unwrap_or_else(|| holder.kind.to_string()),
            ),
            Some(holder.kind.clone()),
            holder
                .lane
                .as_ref()
                .and_then(crate::ids::Lane::name)
                .map(ToString::to_string),
        ),
    };
    let tree = row_checkout(&holders).or_else(|| row_checkout(&rows));
    let marked = tree.as_deref().and_then(|tree| {
        crate::worktree::read_marker_from_checkout_metadata(tree)
            .ok()
            .flatten()
    });
    let branch = marked.map(|marker| marker.branch);
    let team_done = team.as_ref().and_then(|_| {
        if !closed || before.is_none_or(|prior| !prior.closed) {
            team_done(tree.as_deref()).or_else(|| before.and_then(|prior| prior.team_done))
        } else {
            before.and_then(|prior| prior.team_done)
        }
    });
    let begun = before.is_some_and(|prior| prior.begun) || rows.iter().any(|row| row_begun(row));
    let rested_at = if team.is_none() {
        (closed || !row_active(holder))
            .then(|| row_rest_instant(holder, holder.status))
            .flatten()
    } else if team_done == Some(true)
        && holders
            .iter()
            .all(|row| agent_over(room.rows, row) || !row_active(row))
    {
        holders
            .iter()
            .filter_map(|row| row_rest_instant(row, row.status))
            .max()
    } else {
        None
    };
    let finished_at = match ended_at {
        Some(end) => Some(rested_at.map_or(end, |rested| rested.min(end))),
        None => rested_at,
    };
    let verdict = if team.is_some() {
        (team_done == Some(true)).then_some(LaunchedVerdict::Success)
    } else {
        solo_verdict(holder)
    };
    let reopen_session = (team.is_none()
        && holder.resumable()
        && holder
            .worktree_path
            .as_deref()
            .is_some_and(|path| Path::new(path).is_dir()))
    .then(|| holder.agent_id.clone());
    LaunchedFacts {
        launched_by: launcher.clone(),
        starts,
        kind,
        lane,
        description: team
            .is_none()
            .then(|| {
                holders
                    .iter()
                    .chain(rows.iter())
                    .find_map(|agent| agent.description.as_deref())
            })
            .flatten()
            .and_then(crate::agents::single_line_description),
        team,
        leader: None,
        launches,
        at,
        closed,
        begun,
        finished_at,
        team_done,
        verdict,
        reopen_session,
        pr: branch.as_deref().map_or(BookingPr::Unread, |branch| {
            branch_pr(room.source, branch, room.root)
        }),
        branch,
    }
}

/// Names each team entry's configured leader role, the seat `rimz teams focus` falls back
/// to.
fn name_leaders(launched: &mut [LaunchedFacts], teams: &TeamsConfig) {
    for facts in launched {
        if let BookingStarts::Team(name) = &facts.starts {
            facts.leader = teams.0.get(name).and_then(|team| team.leader.clone());
        }
    }
}

/// Carries what this pass no longer reads from the last publication of the entry: once its
/// checkout's marker is unreadable (the tree removed), the branch it read so pull request
/// readings stay attached; a merged reading once the pull request lane no longer reads its
/// branch. A team's last board reading and `begun` are carried where they are read
/// (`read_entry`), since the team's verdict and finish instant follow from `team_done` and
/// `begun` is monotonic across live resets. Never carries `reopen_session`, which tracks
/// whether the working directory still exists on disk.
fn carry(
    room: &Room<'_>,
    mut facts: LaunchedFacts,
    before: Option<&LaunchedFacts>,
) -> LaunchedFacts {
    if facts.branch.is_none()
        && let Some(before) = before
        && let Some(branch) = &before.branch
    {
        facts.pr = branch_pr(room.source, branch, room.root);
        facts.branch = Some(branch.clone());
    }
    if facts.branch.is_some()
        && facts.pr == BookingPr::Unread
        && let Some(before) = before
        && matches!(before.pr, BookingPr::Merged { .. })
    {
        facts.pr = before.pr;
    }
    facts
}

/// The pull request lane's demand: each launched entry's own branch until its pull request
/// merged.
pub(in crate::sidebar) fn branch_demand(cache: &LaunchedCache) -> BTreeSet<String> {
    cache
        .launched
        .iter()
        .filter(|facts| !matches!(facts.pr, BookingPr::Merged { .. }))
        .filter_map(|facts| facts.branch.clone())
        .collect()
}
