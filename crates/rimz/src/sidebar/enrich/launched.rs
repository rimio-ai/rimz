//! The launched enrichment join: attaches the published launched cache to this fold's
//! rows. Each entry lands on the card of its launcher's living launch (following a swap,
//! as a booking's owner does) with what it has alive in this fold, its finish instant
//! (for a live solo at rest, its rest instant; for a live team at `Done` with no working
//! seat, the later of its live resting seats' latest rest and the lane's published finish
//! instant so ended seats stay included and never-started seats do not hold back `Done`;
//! for a closed entry, the lane's published close finish instant), its round flag against
//! the launcher's `user_turn_started_at` (a closed entry with no published finish instant
//! yet stays in the current round), and its closed verdict and reopen session id (gated to
//! closed entries from the lane's every-pass publication so closing a resting entry or team
//! holds them on the first fold, even while its `Ended` event has not drained yet, once any
//! row has begun). Reads only; a launched entry reaches no status, attention, count or sort.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use jiff::Timestamp;

use crate::agents::{AgentState, AgentStatus};
use crate::store::snapshot::{BookingStarts, SidebarLaunched, SidebarSnapshot};

use super::super::refresh::launched::{LaunchedCache, LaunchedFacts, row_active, row_rest_instant};
use super::bookings::{RowAt, agent_row, live, living_row, row_index, row_of};

#[cfg(test)]
mod tests;

/// Attach every launched entry of `cache` to its launcher's card, in launch order, and
/// clear the launched entries of every other card. A row is copied only when its list
/// changes.
pub(super) fn attach(snapshot: &mut SidebarSnapshot, cache: &LaunchedCache) {
    let rows = row_index(snapshot);
    let mut lists: BTreeMap<RowAt, Vec<SidebarLaunched>> = BTreeMap::new();
    for facts in &cache.launched {
        let Some(owner) = living_row(snapshot, &rows, &facts.launched_by) else {
            continue;
        };
        if is_own_launch(snapshot, owner, facts) {
            continue;
        }
        let launcher_turn_started_at = row_of(snapshot, owner)
            .as_agent()
            .and_then(|card| card.user_turn_started_at);
        let members: Vec<&AgentState> = snapshot
            .agents
            .iter()
            .filter(|agent| {
                agent.ended_at.is_none()
                    && agent_row(&rows, agent).is_some()
                    && facts
                        .launches
                        .iter()
                        .any(|id| id == agent.launch_key().as_str())
            })
            .collect();
        let live = live(
            snapshot,
            &rows,
            facts.leader.as_deref(),
            &facts.starts,
            &members,
        );
        let is_starting = members.is_empty() && starting(snapshot, facts);
        let closed = live.is_none() && !is_starting;
        let is_team = matches!(facts.starts, BookingStarts::Team(_)) || facts.team.is_some();
        let live_rest_instant = live.as_ref().and_then(|live_info| {
            let team_ready = !is_team || live_info.stage.as_ref().is_some_and(|stage| stage.done);
            if !team_ready || members.is_empty() {
                return None;
            }
            let mut latest: Option<Timestamp> = None;
            for member in &members {
                match member_rest(snapshot, &rows, member) {
                    MemberRest::Working => return None,
                    MemberRest::NeverStarted if !is_team => return None,
                    MemberRest::NeverStarted => {}
                    MemberRest::AtRest(instant) => {
                        latest = Some(latest.map_or(instant, |prev| prev.max(instant)));
                    }
                }
            }
            if is_team && facts.team_done == Some(true) {
                latest = latest.into_iter().chain(facts.finished_at).max();
            }
            latest
        });
        let finished_at = if closed {
            facts.finished_at
        } else {
            live_rest_instant
        };
        let prior_turn = launcher_turn_started_at
            .zip(finished_at)
            .is_some_and(|(started, finished)| started > finished);
        lists.entry(owner).or_default().push(SidebarLaunched {
            starts: facts.starts.clone(),
            kind: facts.kind.clone(),
            lane: facts.lane.clone(),
            description: facts.description.clone(),
            launches: facts.launches.clone(),
            at: facts.at,
            live,
            starting: is_starting,
            finished_at,
            prior_turn,
            verdict: closed.then_some(facts.verdict).flatten(),
            reopen_session: closed.then(|| facts.reopen_session.clone()).flatten(),
            pr: facts.pr,
            team: facts.team.clone(),
        });
    }
    let groups = Arc::make_mut(&mut snapshot.worktree_groups);
    for (group_at, group) in groups.iter_mut().enumerate() {
        let wanted: Vec<_> = (0..group.rows.len())
            .map(|row_at| lists.remove(&(group_at, row_at)).unwrap_or_default())
            .collect();
        let changed = group
            .rows
            .iter()
            .zip(&wanted)
            .any(|(row, wanted)| row.as_agent().is_some_and(|card| card.launched != *wanted));
        if !changed {
            continue;
        }
        for (row, wanted) in Arc::make_mut(&mut group.rows).iter_mut().zip(wanted) {
            if row.as_agent().is_some_and(|card| card.launched != wanted)
                && let Some(card) = row.as_agent_mut()
            {
                card.launched = wanted;
            }
        }
    }
}

enum MemberRest {
    Working,
    NeverStarted,
    AtRest(Timestamp),
}

/// The rest state of one live launched `member`: `Working` while its recorded row is
/// active or parked (`row_active`, whatever attention rung its card displays);
/// `NeverStarted` when it is not working and has no rest stamp yet (holds back a live
/// solo, left out of a `Done` team, as the lane leaves it out); else `AtRest` with its
/// rest instant under the shared launched-child rule (`AgentState::is_at_rest`,
/// `row_rest_instant`), or `Working` while its card displays an active, parked or
/// compacting state.
fn member_rest(
    snapshot: &SidebarSnapshot,
    rows: &HashMap<(&str, &str), RowAt>,
    member: &AgentState,
) -> MemberRest {
    let Some(card) = agent_row(rows, member).and_then(|at| row_of(snapshot, at).as_agent()) else {
        return MemberRest::Working;
    };
    if row_active(member) {
        return MemberRest::Working;
    }
    let Some(instant) = row_rest_instant(member, card.status) else {
        return MemberRest::NeverStarted;
    };
    let kept_finished_at = member
        .kept_verdict
        .filter(|_| member.status == AgentStatus::Idle && card.status == AgentStatus::Idle)
        .and_then(|kept| kept.finished_at);
    let finished_at = kept_finished_at.or(member.finished_at);
    if member.is_at_rest(card.status, card.phase, card.compacting, false, finished_at) {
        MemberRest::AtRest(instant)
    } else {
        MemberRest::Working
    }
}

/// Whether an entry with no card alive is starting: the launch lane read a row of it alive
/// (`!facts.closed`) with no non-provisional row yet begun (`!facts.begun`), and an unended
/// row of it is still in this fold, its card not landed yet. Once any row has begun a turn
/// or come to rest, a card leaving the fold while its row is still alive reads closed at
/// once instead of flashing `starting`. A never-prompted agent closed before any turn still
/// flashes `starting` for the brief window before its `Ended` event drains.
fn starting(snapshot: &SidebarSnapshot, facts: &LaunchedFacts) -> bool {
    !facts.closed
        && !facts.begun
        && snapshot.agents.iter().any(|agent| {
            agent.ended_at.is_none()
                && facts
                    .launches
                    .iter()
                    .any(|id| id == agent.launch_key().as_str())
        })
}

/// Whether the card at `at` is a row of the entry's own launch: a successor carries its
/// predecessor's link, so its launch never lists on its own card.
fn is_own_launch(snapshot: &SidebarSnapshot, at: RowAt, facts: &LaunchedFacts) -> bool {
    let row = row_of(snapshot, at);
    snapshot
        .agents
        .iter()
        .find(|agent| agent.kind.as_str() == row.name && agent.agent_id.as_str() == row.id)
        .is_some_and(|agent| {
            facts
                .launches
                .iter()
                .any(|id| id == agent.launch_key().as_str())
        })
}
