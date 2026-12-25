use jiff::Timestamp;

use crate::agents::{
    AgentLifecycleObservation, AgentState, AgentStatus, SamePaneSessionPolicy, SessionOrigin,
};
use crate::ids::AgentKind;
use crate::pane::{PaneRef, RuntimeOwner, RuntimeOwnerKind};

pub(super) const GHOST_SESSION_TTL_SECS: i64 = 3 * 60 * 60;

pub(super) fn runtime_ghost(now: Timestamp, agent: &AgentState) -> bool {
    let pidless = match agent.runtime_owner.as_ref().map(|owner| owner.kind) {
        Some(RuntimeOwnerKind::Agent | RuntimeOwnerKind::Script) => false,
        Some(RuntimeOwnerKind::Daemon) | None => true,
    };
    !agent.is_provider_subagent()
        && pidless
        && now.duration_since(agent.last_activity).as_secs() > GHOST_SESSION_TTL_SECS
}

pub(super) fn runtime_superseded<'a>(
    older: &AgentState,
    peers: impl Iterator<Item = &'a AgentState>,
) -> bool {
    runtime_superseded_where(older, peers, |_| true)
}

pub(super) fn runtime_superseded_where<'a>(
    older: &AgentState,
    mut peers: impl Iterator<Item = &'a AgentState>,
    mut include_peer: impl FnMut(&'a AgentState) -> bool,
) -> bool {
    !older.is_provider_subagent()
        && peers.any(|newer| {
            !newer.is_provider_subagent() && supersedes(older, newer) && include_peer(newer)
        })
}

pub(super) fn reaped_end_rests_at_idle(
    event_name: Option<&str>,
    prior_status: Option<AgentStatus>,
) -> bool {
    matches!(
        event_name,
        Some("ReapedSuperseded" | "ReapedDead" | "ReapedStale" | "WorktreeRemoved")
    ) && matches!(
        prior_status,
        Some(AgentStatus::Running | AgentStatus::Waiting)
    )
}

pub(super) fn supersedes(older: &AgentState, newer: &AgentState) -> bool {
    if newer.kind != older.kind || newer.agent_id == older.agent_id {
        return false;
    }
    if older.ended_at.is_none() && newer.ended_at.is_some() {
        return false;
    }
    if older.is_focused_pair(newer) && same_agent_instance(older, newer) {
        return !older.is_asking() && newer.on_screen_at > older.on_screen_at;
    }
    newer.last_activity > older.last_activity
        && (older_yields_pane(older, newer)
            || cleared_conversation_supersedes(older, newer)
            || same_process_conversation_supersedes(older, newer)
            || forked_retry_supersedes(older, newer)
            || compaction_continuation_supersedes(older, newer))
}

pub(super) fn replaced_in_place(older: &AgentState, newer: &AgentState) -> bool {
    if older.ended_at.is_none() && newer.ended_at.is_some() {
        return false;
    }
    newer.launch_key() == older.launch_key()
        && newer.epoch > older.epoch
        && !newer.agent_id.is_provisional()
        && older.pane.as_ref().is_some_and(|older| {
            newer
                .pane
                .as_ref()
                .is_some_and(|newer| newer.pane_id == older.pane_id)
        })
}

fn compaction_continuation_supersedes(older: &AgentState, newer: &AgentState) -> bool {
    newer.compacted_from.as_ref() == Some(&older.agent_id) && same_agent_instance(older, newer)
}

fn same_process_conversation_supersedes(older: &AgentState, newer: &AgentState) -> bool {
    if older.holds_open_turn() {
        return false;
    }
    if crate::agents::spec_by_kind(older.kind.as_str()).is_none_or(|definition| {
        definition.capabilities.same_pane_session != SamePaneSessionPolicy::FollowLatest
    }) {
        return false;
    }
    same_agent_instance(older, newer)
}

fn forked_retry_supersedes(older: &AgentState, newer: &AgentState) -> bool {
    newer.origin == Some(SessionOrigin::Forked)
        && rested_by_error(older)
        && same_agent_instance(older, newer)
}

fn rested_by_error(agent: &AgentState) -> bool {
    !agent.holds_open_turn()
        && (agent.status == crate::agents::AgentStatus::Failed
            || crate::agents::is_turn_dead(
                agent.status,
                agent.context.as_ref(),
                agent.last_activity,
            ))
}

pub(crate) fn same_agent_instance(older: &AgentState, newer: &AgentState) -> bool {
    same_instance_placement(
        (older.pane.as_ref(), older.runtime_owner.as_ref()),
        (newer.pane.as_ref(), newer.runtime_owner.as_ref()),
    )
}

pub(in crate::store) fn side_conversation_host<'a>(
    agents: &'a crate::store::snapshot::AgentRollup,
    kind: &AgentKind,
    observation: &AgentLifecycleObservation,
) -> Option<&'a AgentState> {
    let (pane, owner) = observed_placement(observation);
    let roots = || agents.iter().filter(|agent| !agent.is_provider_subagent());
    roots()
        .filter(|candidate| {
            &candidate.kind == kind
                && candidate.ended_at.is_none()
                && observation.agent_id.as_ref() != Some(&candidate.agent_id)
                && same_instance_placement(
                    (candidate.pane.as_ref(), candidate.runtime_owner.as_ref()),
                    (pane.as_ref(), owner.as_ref()),
                )
                && !roots().any(|sibling| supersedes(candidate, sibling))
        })
        .min_by(|left, right| left.compare_same_pane_owner(right))
}

pub(in crate::store) fn observed_placement(
    observation: &AgentLifecycleObservation,
) -> (Option<PaneRef>, Option<RuntimeOwner>) {
    let pane = observation
        .pane_stamp
        .clone()
        .or_else(|| observation.pane_id.clone().map(PaneRef::from_id));
    let owner = observation.runtime_owner.clone().or_else(|| {
        observation.agent_pid.map(|pid| {
            RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "",
                pid,
                observation.agent_process_start.clone(),
            )
        })
    });
    (pane, owner)
}

pub(in crate::store) fn same_instance_placement(
    older: (Option<&PaneRef>, Option<&RuntimeOwner>),
    newer: (Option<&PaneRef>, Option<&RuntimeOwner>),
) -> bool {
    let same_pane = matches!(
        (older.0, newer.0),
        (Some(older_pane), Some(newer_pane))
            if older_pane.pane_id == newer_pane.pane_id
                && compatible_tokens(
                    older_pane.pane_process_start.as_ref(),
                    newer_pane.pane_process_start.as_ref(),
                )
    );
    if !same_pane {
        return false;
    }
    matches!(
        (older.1, newer.1),
        (Some(older_owner), Some(newer_owner))
            if older_owner.kind == RuntimeOwnerKind::Agent
                && newer_owner.kind == RuntimeOwnerKind::Agent
                && same_owner_process(older_owner, newer_owner)
    )
}

pub(super) fn same_owner_process(left: &RuntimeOwner, right: &RuntimeOwner) -> bool {
    if left.pid != right.pid {
        return false;
    }
    match (
        left.process_start.as_deref(),
        right.process_start.as_deref(),
    ) {
        (Some(a), Some(b)) => crate::proc::start_tokens_compatible(a, b),
        _ => true,
    }
}

fn compatible_tokens<T: PartialEq>(older: Option<&T>, newer: Option<&T>) -> bool {
    match (older, newer) {
        (Some(older), Some(newer)) => older == newer,
        _ => true,
    }
}

fn older_yields_pane(older: &AgentState, newer: &AgentState) -> bool {
    match (older.pane.as_ref(), newer.pane.as_ref()) {
        (Some(older_pane), Some(newer_pane)) => {
            newer_pane.pane_id == older_pane.pane_id && relaunched_in_pane(older, newer)
        }
        (None, None) => {
            older.worktree_path == newer.worktree_path
                && older.worktree_branch == newer.worktree_branch
        }
        (None, Some(_)) | (Some(_), None) => false,
    }
}

fn cleared_conversation_supersedes(older: &AgentState, newer: &AgentState) -> bool {
    if older.holds_open_turn() {
        return false;
    }
    older.origin == Some(SessionOrigin::Fresh)
        && newer.origin == Some(SessionOrigin::Fresh)
        && matches!(
            (older.pane.as_ref(), newer.pane.as_ref()),
            (Some(older_pane), Some(newer_pane)) if older_pane.pane_id == newer_pane.pane_id
        )
}

fn relaunched_in_pane(older: &AgentState, newer: &AgentState) -> bool {
    matches!(
        (&older.runtime_owner, &newer.runtime_owner),
        (Some(older), Some(newer)) if older.pid != newer.pid
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{
        AgentContext, AgentStatus, AgentTurnError, TurnErrorClass, TurnSettle, TurnSettleOutcome,
    };
    use crate::ids::{MuxName, PaneId};
    use crate::pane::{PaneRef, RuntimeOwner};

    fn conversation_pair(
        kind: &str,
        status: AgentStatus,
        newer_origin: Option<SessionOrigin>,
    ) -> (AgentState, AgentState) {
        let older_at = Timestamp::UNIX_EPOCH;
        let newer_at = older_at + std::time::Duration::from_secs(1);
        let pane = PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, "%1"));
        let owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, "agy", 42, Some("start".to_owned()));
        let mut older = crate::testkit::agent_state(kind, "older", older_at);
        older.status = status;
        older.pane = Some(pane.clone());
        older.runtime_owner = Some(owner.clone());
        older.origin = Some(SessionOrigin::Fresh);
        let mut newer = crate::testkit::agent_state(kind, "newer", newer_at);
        newer.pane = Some(pane);
        newer.runtime_owner = Some(owner);
        newer.origin = newer_origin;
        (older, newer)
    }

    #[test]
    fn focus_supersession_uses_stamps_only_within_one_instance() {
        let mut actual = Vec::new();
        for mismatch in ["none", "pid", "process-start", "pane", "pane-start", "kind"] {
            let (mut older, mut newer) =
                conversation_pair("opencode", AgentStatus::Running, Some(SessionOrigin::Fresh));
            older.on_screen_at = Some(Timestamp::UNIX_EPOCH);
            newer.on_screen_at = Some(newer.last_activity);
            older.last_activity = newer.last_activity + std::time::Duration::from_secs(1);
            match mismatch {
                "pid" => newer.runtime_owner.as_mut().unwrap().pid += 1,
                "process-start" => {
                    newer.runtime_owner.as_mut().unwrap().process_start = Some("other".into())
                }
                "pane" => newer.pane.as_mut().unwrap().pane_id = PaneId::parse("tmux:%2").unwrap(),
                "pane-start" => {
                    older.pane.as_mut().unwrap().pane_process_start = Some(Timestamp::UNIX_EPOCH);
                    newer.pane.as_mut().unwrap().pane_process_start = Some(newer.last_activity);
                }
                "kind" => newer.kind = AgentKind::new_unchecked("codex"),
                _ => {}
            }
            actual.push(supersedes(&older, &newer));
        }
        assert_eq!(actual, vec![true, false, false, false, false, false]);
    }

    #[test]
    fn a_closed_record_never_displaces_an_open_one() {
        let (older, mut focused) = conversation_pair(
            "antigravity",
            AgentStatus::Success,
            Some(SessionOrigin::Fresh),
        );
        focused.on_screen_at = Some(focused.last_activity);
        let mut relaunched = focused.clone();
        relaunched.on_screen_at = None;
        relaunched.runtime_owner.as_mut().unwrap().pid += 1;
        for (label, newer) in [("focused", &mut focused), ("relaunched", &mut relaunched)] {
            assert!(supersedes(&older, newer), "{label}");
            newer.ended_at = Some(newer.last_activity);
            assert!(
                !supersedes(&older, newer),
                "an ended {label} row hid an open one"
            );
        }

        let mut ended = older;
        ended.ended_at = Some(ended.last_activity);
        assert!(
            supersedes(&ended, &relaunched),
            "an ended row still displaces an ended one"
        );
    }

    #[test]
    fn side_conversation_host_is_the_unsuperseded_card_owner() {
        let (predecessor, mut newer) =
            conversation_pair("codex", AgentStatus::Running, Some(SessionOrigin::Fresh));
        let mut side = AgentLifecycleObservation::new(
            Some(crate::ids::AgentSessionId::from("side")),
            crate::agents::lifecycle::LifecycleSignal::Registered,
        );
        side.pane_id = newer.pane.as_ref().map(|pane| pane.pane_id.clone());
        side.agent_pid = Some(42);
        let kind = AgentKind::new_unchecked("codex");
        let host = |agents: &[AgentState]| {
            side_conversation_host(&agents.to_vec().into(), &kind, &side)
                .map(|host| host.agent_id.to_string())
        };

        newer.compacted_from = Some(predecessor.agent_id.clone());
        assert!(predecessor.holds_open_turn() && !newer.holds_open_turn());
        assert_eq!(
            host(&[predecessor.clone(), newer.clone()]).as_deref(),
            Some("newer")
        );

        let mut child = newer;
        child.parent_agent_id = Some(crate::ids::AgentSessionId::from("lead"));
        child.launch_depth = Some(1);
        assert_eq!(host(std::slice::from_ref(&child)).as_deref(), Some("newer"));
        child.launch_depth = None;
        assert_eq!(host(&[child]), None, "a provider subagent never hosts");
    }

    #[test]
    fn mid_turn_session_death_keeps_same_process_owner_authoritative() {
        for status in [AgentStatus::Running, AgentStatus::Waiting] {
            let (older, newer) =
                conversation_pair("antigravity", status, Some(SessionOrigin::Fresh));
            assert!(!same_process_conversation_supersedes(&older, &newer));
            assert!(!cleared_conversation_supersedes(&older, &newer));
            assert!(!supersedes(&older, &newer));
        }

        let (mut native_wait, newer) = conversation_pair(
            "antigravity",
            AgentStatus::Running,
            Some(SessionOrigin::Fresh),
        );
        native_wait.context = Some(AgentContext {
            settle: Some(TurnSettle::new(
                native_wait.last_activity + std::time::Duration::from_secs(1),
                TurnSettleOutcome::NativeWait,
            )),
            ..AgentContext::new("antigravity", native_wait.last_activity)
        });
        assert!(native_wait.holds_open_turn());
        assert!(!supersedes(&native_wait, &newer));
    }

    #[test]
    fn resting_session_death_still_follows_latest_conversation() {
        let (older, newer) = conversation_pair(
            "antigravity",
            AgentStatus::Success,
            Some(SessionOrigin::Fresh),
        );
        assert!(same_process_conversation_supersedes(&older, &newer));
        assert!(cleared_conversation_supersedes(&older, &newer));
        assert!(supersedes(&older, &newer));
    }

    #[test]
    fn follow_latest_clear_without_session_start_follows_latest_conversation() {
        let (older, newer) = conversation_pair("opencode", AgentStatus::Success, None);
        assert!(same_process_conversation_supersedes(&older, &newer));
        assert!(supersedes(&older, &newer));
        assert!(!cleared_conversation_supersedes(&older, &newer));
    }

    #[test]
    fn mid_turn_session_death_still_yields_to_a_relaunched_process() {
        let (older, mut newer) = conversation_pair(
            "antigravity",
            AgentStatus::Running,
            Some(SessionOrigin::Fresh),
        );
        newer.runtime_owner = Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "agy",
            43,
            Some("replacement".to_owned()),
        ));
        assert!(older_yields_pane(&older, &newer));
        assert!(supersedes(&older, &newer));
    }

    #[test]
    fn compacted_continuation_supersedes_resting_or_running_predecessor() {
        for status in [AgentStatus::Success, AgentStatus::Running] {
            let (older, mut newer) =
                conversation_pair("codex", status, Some(SessionOrigin::Forked));
            newer.compacted_from = Some(older.agent_id.clone());

            assert!(compaction_continuation_supersedes(&older, &newer));
            assert!(supersedes(&older, &newer));
        }
    }

    #[test]
    fn compacted_continuation_requires_the_same_agent_instance() {
        let (mut older, mut newer) =
            conversation_pair("codex", AgentStatus::Success, Some(SessionOrigin::Forked));
        assert!(
            !compaction_continuation_supersedes(&older, &newer),
            "a plain fork does not supersede its source"
        );

        newer.compacted_from = Some(older.agent_id.clone());
        newer.runtime_owner.as_mut().unwrap().pid += 1;
        assert!(!compaction_continuation_supersedes(&older, &newer));

        newer.runtime_owner = older.runtime_owner.clone();
        older.pane.as_mut().unwrap().pane_process_start = Some(older.last_activity);
        newer.pane.as_mut().unwrap().pane_process_start = Some(newer.last_activity);
        assert!(!compaction_continuation_supersedes(&older, &newer));
    }

    #[test]
    fn certificate_dead_owner_yields_to_fresh_replacement() {
        for class in [
            TurnErrorClass::PausedOverloaded,
            TurnErrorClass::PausedRateLimit,
            TurnErrorClass::Failed,
        ] {
            let (mut older, newer) =
                conversation_pair("codex", AgentStatus::Running, Some(SessionOrigin::Fresh));
            let at = older.last_activity + std::time::Duration::from_secs(1);
            older.context = Some(AgentContext {
                turn_error: Some(AgentTurnError {
                    model: None,
                    ended_turn: false,
                    class,
                    at,
                    label: None,
                    refill_at: None,
                }),
                ..AgentContext::new("codex", at)
            });
            assert!(supersedes(&older, &newer), "{class:?}");
        }

        for outcome in [TurnSettleOutcome::Interrupted, TurnSettleOutcome::Complete] {
            let (mut older, newer) =
                conversation_pair("codex", AgentStatus::Running, Some(SessionOrigin::Fresh));
            let at = older.last_activity + std::time::Duration::from_secs(1);
            older.context = Some(AgentContext {
                settle: Some(TurnSettle::new(at, outcome)),
                ..AgentContext::new("codex", at)
            });
            assert!(supersedes(&older, &newer), "{outcome:?}");
        }

        let (mut parked, newer) =
            conversation_pair("codex", AgentStatus::Running, Some(SessionOrigin::Fresh));
        parked.phase = crate::agents::TurnPhase::Parked;
        assert!(supersedes(&parked, &newer));
    }

    #[test]
    fn stale_certificate_keeps_owner() {
        let (mut older, newer) =
            conversation_pair("codex", AgentStatus::Running, Some(SessionOrigin::Fresh));
        older.context = Some(AgentContext {
            turn_error: Some(AgentTurnError {
                model: None,
                ended_turn: false,
                class: TurnErrorClass::PausedOverloaded,
                at: older.last_activity,
                label: None,
                refill_at: None,
            }),
            ..AgentContext::new("codex", older.last_activity)
        });
        assert!(!supersedes(&older, &newer));
    }

    #[test]
    fn rested_follow_latest_owner_requires_the_same_process_incarnation() {
        let (mut older, mut newer) = conversation_pair("antigravity", AgentStatus::Success, None);
        newer.runtime_owner.as_mut().unwrap().process_start = Some("replacement".to_owned());
        assert!(!supersedes(&older, &newer));

        newer.runtime_owner = older.runtime_owner.clone();
        newer.pane.as_mut().unwrap().pane_process_start = Some(newer.last_activity);
        older.pane.as_mut().unwrap().pane_process_start = Some(older.last_activity);
        assert!(!supersedes(&older, &newer));

        newer.pane = older.pane.clone();
        older.runtime_owner.as_mut().unwrap().kind = RuntimeOwnerKind::Daemon;
        newer.runtime_owner.as_mut().unwrap().kind = RuntimeOwnerKind::Daemon;
        assert!(!supersedes(&older, &newer));
    }

    #[test]
    fn rested_fresh_owner_does_not_yield_to_a_fork() {
        let (mut older, newer) =
            conversation_pair("codex", AgentStatus::Running, Some(SessionOrigin::Forked));
        let at = older.last_activity + std::time::Duration::from_secs(1);
        older.context = Some(AgentContext {
            settle: Some(TurnSettle::new(at, TurnSettleOutcome::Interrupted)),
            ..AgentContext::new("codex", at)
        });
        assert!(!supersedes(&older, &newer));
    }

    #[test]
    fn rested_follow_latest_owner_matches_bare_vs_tagged_and_rejects_cross_ns() {
        let (mut older, mut newer) = conversation_pair("antigravity", AgentStatus::Success, None);
        older.runtime_owner.as_mut().unwrap().process_start = Some("12345".to_owned());
        newer.runtime_owner.as_mut().unwrap().process_start =
            Some("ns:4026531836:12345".to_owned());
        assert!(supersedes(&older, &newer));

        older.runtime_owner.as_mut().unwrap().process_start =
            Some("ns:4026531836:12345".to_owned());
        newer.runtime_owner.as_mut().unwrap().process_start =
            Some("ns:4026539999:12345".to_owned());
        assert!(!supersedes(&older, &newer));
    }

    #[test]
    fn replaced_in_place_never_lets_an_ended_row_displace_an_open_one() {
        let (mut older, mut newer) =
            conversation_pair("claude", AgentStatus::Running, Some(SessionOrigin::Fresh));
        older.launch_id = Some("launch_a".into());
        older.epoch = 0;
        newer.launch_id = Some("launch_a".into());
        newer.epoch = 1;

        assert!(replaced_in_place(&older, &newer));

        newer.ended_at = Some(newer.last_activity);
        assert!(
            !replaced_in_place(&older, &newer),
            "an ended higher-epoch row must not displace an open older row"
        );

        older.ended_at = Some(older.last_activity);
        assert!(
            replaced_in_place(&older, &newer),
            "an ended higher-epoch row still replaces an ended older row"
        );
    }
}
