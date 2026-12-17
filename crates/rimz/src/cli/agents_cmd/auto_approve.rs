use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result};
use jiff::Timestamp;
use rimz::agents::{AnswerRequest, AskDelivery, AskKind, PermissionDecision};
use rimz::harness::assist_log::{Assist, AssistRecord, AutoApproveOutcome};
use rimz::harness::auto_approve::{AutoApproveRequest, due_permission_ask};
use rimz::ids::MuxClientId;
use rimz::launcher::answer::{
    DEFAULT_ANSWER_WAIT, NativeAnswerDelivery, NativeAnswerErr, NativeAnswerOutcome,
    PaneHoldReason, check_pane_hold, deliver_native_answer,
};
use rimz::store::auto_approve::{AutoApproveClaim, AutoApproveRestart};
use rimz::store::snapshot::find_agent;
use rimz::transcript::AskAnswer;

use super::Ctx;

const DEFAULT_DRAIN_WAIT: Duration = Duration::from_secs(5);
const MAX_DRAIN_ATTEMPTS: usize = 3;

#[derive(Debug, PartialEq, Eq)]
enum AutoApproveGate {
    NotDue,
    StoreUnreadable,
    Restart(AutoApproveRestart),
    Held(PaneHoldReason),
    MarkSentFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClaimAction {
    ReleaseAndRestart(AutoApproveRestart),
    Release,
}

fn gate_claim_action(gate: &AutoApproveGate) -> ClaimAction {
    match gate {
        AutoApproveGate::Restart(restart) => ClaimAction::ReleaseAndRestart(restart.clone()),
        AutoApproveGate::NotDue
        | AutoApproveGate::StoreUnreadable
        | AutoApproveGate::Held(_)
        | AutoApproveGate::MarkSentFailed => ClaimAction::Release,
    }
}

fn resolve_gate_decline(
    paths: &rimz::StatePaths,
    request: &AutoApproveRequest,
    gate: AutoApproveGate,
) -> AutoApproveGate {
    match gate_claim_action(&gate) {
        ClaimAction::ReleaseAndRestart(restart) => {
            let restarted_at = restart.at;
            let viewers = restart.viewers.clone();
            release_claim(paths, request, Some(restart));
            tracing::debug!(
                workspace = %request.workspace_id,
                ask_id = %request.ask_id,
                ?viewers,
                %restarted_at,
                "auto-approve: pane active; restarting delay clock",
            );
        }
        ClaimAction::Release => {
            release_claim(paths, request, None);
            if let AutoApproveGate::Held(reason) = &gate {
                tracing::debug!(
                    workspace = %request.workspace_id,
                    ask_id = %request.ask_id,
                    ?reason,
                    "auto-approve: held under pane lock",
                );
            }
        }
    }
    gate
}

fn confirm_wait() -> Duration {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(ms) = std::env::var("RIMZ_TEST_AUTO_APPROVE_CONFIRM_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        return Duration::from_millis(ms);
    }
    DEFAULT_ANSWER_WAIT
}

fn drain_wait() -> Duration {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(ms) = std::env::var("RIMZ_TEST_AUTO_APPROVE_DRAIN_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        return Duration::from_millis(ms);
    }
    DEFAULT_DRAIN_WAIT
}

fn release_claim(
    paths: &rimz::StatePaths,
    request: &AutoApproveRequest,
    restart: Option<AutoApproveRestart>,
) {
    let restart_at = restart.as_ref().map(|entry| entry.at);
    if let Err(error) = rimz::store::auto_approve::release(paths, &request.ask_id, restart) {
        tracing::warn!(
            workspace = %request.workspace_id,
            ask_id = %request.ask_id,
            ?restart_at,
            %error,
            "auto-approve: failed to release reservation claim",
        );
    }
}

fn settle_claim(paths: &rimz::StatePaths, request: &AutoApproveRequest, keys_sent: bool) {
    if let Err(error) = rimz::store::auto_approve::settle(paths, &request.ask_id, keys_sent) {
        tracing::warn!(
            workspace = %request.workspace_id,
            ask_id = %request.ask_id,
            keys_sent,
            %error,
            "auto-approve: failed to settle claim",
        );
    }
}

fn gate_for_hold(
    hold: std::result::Result<BTreeSet<MuxClientId>, PaneHoldReason>,
) -> std::result::Result<BTreeSet<MuxClientId>, AutoApproveGate> {
    hold.map_err(|reason| match reason {
        PaneHoldReason::Restart { at, viewers } => {
            AutoApproveGate::Restart(AutoApproveRestart { at, viewers })
        }
        PaneHoldReason::FocusUnreadable => AutoApproveGate::Held(reason),
    })
}

fn sample_pane_hold(
    ctx: &Ctx,
    pane: &rimz::launcher::agent_pane::AgentPane,
    delay: Duration,
    accounted_viewers: &[&BTreeSet<MuxClientId>],
) -> std::result::Result<BTreeSet<MuxClientId>, AutoApproveGate> {
    let backend = rimz::mux::backend_for(pane.pane_id.mux());
    let hold = check_pane_hold(
        backend.as_ref(),
        ctx.runtime(),
        &pane.session_name,
        &pane.pane_id,
        delay,
        accounted_viewers,
    );
    gate_for_hold(hold)
}

pub(super) fn run(request: AutoApproveRequest) -> Result<()> {
    let delay = rimz::config::MachineConfig::load_auto_approve_delay()?;
    let ctx = Ctx::for_workspace(request.workspace_id.clone(), Some(request.pane_id.mux()))
        .context("resolving auto-approve workspace")?;
    let snapshot = ctx
        .cached_snapshot()
        .context("reading auto-approve snapshot")?;
    let Some(agent) = find_agent(&snapshot.agents, request.kind.as_str(), &request.agent_id) else {
        return Ok(());
    };
    let initial_state = match rimz::store::auto_approve::read_strict(ctx.store.paths()) {
        Ok(state) => state,
        Err(error) => {
            tracing::warn!(
                workspace = %request.workspace_id,
                ask_id = %request.ask_id,
                %error,
                "auto-approve: claim store unreadable; holding",
            );
            return Ok(());
        }
    };
    let initial_floor = initial_state.restarts.get(&request.ask_id).copied();
    if !due_permission_ask(agent, initial_floor, Timestamp::now(), delay)
        .is_some_and(|ask| ask.id == request.ask_id)
    {
        return Ok(());
    }
    let Some(detail) = rimz::agents::read_open_ask(ctx.store.paths(), agent, Some(&request.ask_id))
        .context("reading open permission ask")?
    else {
        return Ok(());
    };
    if detail.delivery != AskDelivery::Blocking
        || detail.open.kind != AskKind::Permission
        || detail.open.id != request.ask_id
    {
        return Ok(());
    }
    let adapter = rimz::agents::definition_by_kind(agent.kind.as_str())
        .context("resolving adapter for auto-approve")?;
    if !adapter.spec().launch.permission.auto_approve_eligible() {
        return Ok(());
    }
    let steps = adapter
        .plan_answer(&AnswerRequest::Permission(PermissionDecision::Allow))
        .context("planning once-allow permission steps")?;
    let answers = detail
        .questions
        .first()
        .map(|question| {
            let label = question
                .options
                .first()
                .map(|option| option.label.clone())
                .unwrap_or_else(|| "allow".to_owned());
            vec![AskAnswer {
                question: Some(question.question.clone()),
                chosen: vec![label],
                note: None,
            }]
        })
        .unwrap_or_else(|| {
            vec![AskAnswer {
                question: detail.open.detail.clone(),
                chosen: vec!["allow".to_owned()],
                note: None,
            }]
        });

    // Reserve the once mark before draining ingress and sampling holds so no
    // hold sample or ask recheck can age across WorkspaceLock acquisition.
    let claimed_at = Timestamp::now();
    match rimz::store::auto_approve::claim(
        ctx.store.paths(),
        AutoApproveClaim {
            ask_id: request.ask_id.clone(),
            kind: request.kind.clone(),
            agent_id: request.agent_id.clone(),
            claimed_at,
            keys_sent: false,
            provisional: true,
        },
    ) {
        Ok(true) => {}
        Ok(false) => return Ok(()),
        Err(error) => {
            tracing::warn!(
                workspace = %request.workspace_id,
                ask_id = %request.ask_id,
                %error,
                "auto-approve: claim store unreadable; holding",
            );
            return Ok(());
        }
    }

    let mut notices = Vec::new();
    let mut committed_send = false;
    let mut pressed_at = claimed_at;
    let mut delivery_result = Err(NativeAnswerErr::PendingIngress);
    for _ in 0..MAX_DRAIN_ATTEMPTS {
        // Drain pending hook ingress outside the pane write lock: the hook
        // drainer holds `hook_drainer_lock` across team-stage reactions that
        // acquire `board_lock` -> `pane_write_lock`.
        if let Err(error) = rimz::hook_drain::drain_through(&ctx.store, 0, None, drain_wait()) {
            tracing::warn!(
                workspace = %request.workspace_id,
                ask_id = %request.ask_id,
                %error,
                "auto-approve: hook ingress drain failed; holding",
            );
            release_claim(ctx.store.paths(), &request, None);
            return Ok(());
        }

        let first_sample_viewers: OnceCell<BTreeSet<MuxClientId>> = OnceCell::new();
        delivery_result = deliver_native_answer(
            NativeAnswerDelivery {
                workspace: &ctx.workspace,
                store: &ctx.store,
                mux: ctx.mux(),
                agent,
                owner: agent,
                ask_id: &request.ask_id,
                steps: steps.clone(),
                answers: answers.clone(),
                from: rimz::transcript::HARNESS_FROM,
                confirm_wait: Some(confirm_wait()),
                check_pending_ingress: true,
            },
            &mut notices,
            |pane, fresh_agent| {
                let decline = |gate| Err(resolve_gate_decline(ctx.store.paths(), &request, gate));
                let check_now = Timestamp::now();
                let state = match rimz::store::auto_approve::read_strict(ctx.store.paths()) {
                    Ok(state) => state,
                    Err(error) => {
                        tracing::warn!(
                            workspace = %request.workspace_id,
                            ask_id = %request.ask_id,
                            %error,
                            "auto-approve: claim store unreadable under pane lock; holding",
                        );
                        return decline(AutoApproveGate::StoreUnreadable);
                    }
                };
                let restart_floor = state.restarts.get(&request.ask_id).copied();
                if !due_permission_ask(fresh_agent, restart_floor, check_now, delay)
                    .is_some_and(|ask| ask.id == request.ask_id)
                {
                    return decline(AutoApproveGate::NotDue);
                }
                let mut accounted = Vec::with_capacity(2);
                if let Some(viewers) = request.accounted_viewers.as_ref() {
                    accounted.push(viewers);
                }
                if let Some(viewers) = state.restart_viewers.get(&request.ask_id) {
                    accounted.push(viewers);
                }
                match sample_pane_hold(&ctx, pane, delay, &accounted) {
                    Ok(live_viewers) => {
                        let _ = first_sample_viewers.set(live_viewers);
                    }
                    Err(gate) => return decline(gate),
                }
                pressed_at = check_now;
                Ok(())
            },
            |pane| {
                let decline = |gate| Err(resolve_gate_decline(ctx.store.paths(), &request, gate));
                match rimz::store::auto_approve::mark_sent(ctx.store.paths(), &request.ask_id) {
                    Ok(true) => {}
                    Ok(false) => {
                        tracing::warn!(
                            workspace = %request.workspace_id,
                            ask_id = %request.ask_id,
                            "auto-approve: reservation claim vanished before send; holding",
                        );
                        return decline(AutoApproveGate::MarkSentFailed);
                    }
                    Err(error) => {
                        tracing::warn!(
                            workspace = %request.workspace_id,
                            ask_id = %request.ask_id,
                            %error,
                            "auto-approve: failed to persist keys_sent marker before send; holding",
                        );
                        return decline(AutoApproveGate::MarkSentFailed);
                    }
                }
                let accounted: Vec<&BTreeSet<MuxClientId>> =
                    first_sample_viewers.get().into_iter().collect();
                if let Err(gate) = sample_pane_hold(&ctx, pane, delay, &accounted) {
                    return decline(gate);
                }
                committed_send = true;
                Ok(())
            },
        );
        if !matches!(delivery_result, Err(NativeAnswerErr::PendingIngress)) {
            break;
        }
    }

    let send_attempted =
        committed_send || matches!(delivery_result, Ok(_) | Err(NativeAnswerErr::Send { .. }));
    if !send_attempted {
        if matches!(delivery_result, Err(NativeAnswerErr::BeforeSend(_))) {
            return Ok(());
        }
        if matches!(delivery_result, Err(NativeAnswerErr::PendingIngress)) {
            tracing::debug!(
                workspace = %request.workspace_id,
                ask_id = %request.ask_id,
                "auto-approve: pending hook ingress persisted across retries; holding",
            );
        }
        release_claim(ctx.store.paths(), &request, None);
        return Ok(());
    }

    let waited_secs = pressed_at
        .duration_since(request.ask_since)
        .as_secs()
        .max(0) as u64;
    let keys_sent = !matches!(
        delivery_result,
        Err(NativeAnswerErr::Send {
            sent_any: false,
            ..
        })
    );
    settle_claim(ctx.store.paths(), &request, keys_sent);
    let (outcome, return_err) = match delivery_result {
        Ok(NativeAnswerOutcome::Confirmed) => (AutoApproveOutcome::Confirmed, None),
        Ok(NativeAnswerOutcome::Unconfirmed | NativeAnswerOutcome::SentWithoutWait) => {
            (AutoApproveOutcome::Unconfirmed, None)
        }
        Err(NativeAnswerErr::Send { err, .. }) => (
            AutoApproveOutcome::Failed {
                reason: err.to_string(),
            },
            Some(anyhow::Error::from(err).context("sending auto-approve answer")),
        ),
        Err(NativeAnswerErr::Store(err)) => (
            AutoApproveOutcome::Failed {
                reason: err.to_string(),
            },
            Some(err.context("confirming auto-approve answer")),
        ),
        Err(other) => {
            let reason = format!("unexpected post-send error: {other:?}");
            (
                AutoApproveOutcome::Failed {
                    reason: reason.clone(),
                },
                Some(anyhow::anyhow!(reason)),
            )
        }
    };

    rimz::harness::assist_log::append(&AssistRecord {
        at: Timestamp::now(),
        assist: Assist::AutoApprove {
            kind: request.kind,
            agent_id: request.agent_id,
            label: Some(request.label),
            ask_id: request.ask_id,
            waited_secs,
            outcome,
        },
    });
    if let Some(err) = return_err {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rimz::ids::{AgentKind, AskId, MuxName, PaneId, WorkspaceId};
    use rimz::store::auto_approve::{claim, is_sent, mark_sent, read_strict};

    fn test_request(
        workspace_id: WorkspaceId,
        ask_id: AskId,
        since: Timestamp,
    ) -> AutoApproveRequest {
        AutoApproveRequest {
            workspace_id,
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-helper-test".into(),
            pane_id: PaneId::from_parts(MuxName::Tmux, "%3"),
            label: "@claude".to_owned(),
            ask_id,
            ask_since: since,
            accounted_viewers: None,
        }
    }

    fn seed_marked_claim(paths: &rimz::StatePaths, request: &AutoApproveRequest, at: Timestamp) {
        assert!(
            claim(
                paths,
                AutoApproveClaim {
                    ask_id: request.ask_id.clone(),
                    kind: request.kind.clone(),
                    agent_id: request.agent_id.clone(),
                    claimed_at: at,
                    keys_sent: false,
                    provisional: true,
                },
            )
            .expect("claim")
        );
        assert!(mark_sent(paths, &request.ask_id).expect("mark_sent"));
        assert!(is_sent(paths, &request.ask_id));
    }

    #[test]
    fn parse_helper_request_accepts_legacy_reason_and_reasonless_payloads_equally() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = WorkspaceId::from_project_root(dir.path());
        let ask_id = AskId::parse("ask_000000000000010f").expect("ask");
        let since = Timestamp::from_second(1_700_000_000).expect("ts");
        let pane_id = PaneId::from_parts(MuxName::Tmux, "%3");

        let make_json = |reason: Option<&str>| {
            let mut doc = serde_json::json!({
                "workspace_id": ws,
                "kind": "claude",
                "agent_id": "sess-helper-test",
                "pane_id": pane_id,
                "label": "@claude",
                "ask_id": ask_id,
                "ask_since": since,
            });
            if let Some(reason) = reason {
                doc["reason"] = serde_json::json!(reason);
            }
            doc.to_string()
        };

        let without_reason: AutoApproveRequest =
            super::super::parse_helper_request(&make_json(None)).expect("parse without reason");
        let with_due: AutoApproveRequest =
            super::super::parse_helper_request(&make_json(Some("due"))).expect("parse with due");
        let with_seen: AutoApproveRequest =
            super::super::parse_helper_request(&make_json(Some("seen"))).expect("parse with seen");
        assert_eq!(without_reason.accounted_viewers, None);
        assert_eq!(with_due, without_reason);
        assert_eq!(with_seen, without_reason);

        let with_empty = serde_json::json!({
            "workspace_id": ws,
            "kind": "claude",
            "agent_id": "sess-helper-test",
            "pane_id": pane_id,
            "label": "@claude",
            "ask_id": ask_id,
            "ask_since": since,
            "accounted_viewers": [],
        })
        .to_string();
        let parsed_empty: AutoApproveRequest =
            super::super::parse_helper_request(&with_empty).expect("parse empty accounted_viewers");
        assert_eq!(parsed_empty.accounted_viewers, Some(BTreeSet::new()));
    }

    #[test]
    fn live_focus_gate_restarts_clock_on_every_platform() {
        let since = Timestamp::from_second(1_700_000_000).expect("ts");
        let sighted_at = since + Duration::from_secs(320);
        let viewer_set: BTreeSet<_> = [MuxClientId::Tmux("c1".to_owned())].into_iter().collect();

        for (idx, restart) in [
            AutoApproveRestart {
                at: sighted_at,
                viewers: None,
            },
            AutoApproveRestart {
                at: sighted_at,
                viewers: Some(viewer_set.clone()),
            },
        ]
        .into_iter()
        .enumerate()
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let ws = WorkspaceId::from_project_root(dir.path());
            let paths =
                rimz::StatePaths::under(ws.clone(), &dir.path().join("state")).expect("state");
            let ask_id = AskId::parse(&format!("ask_000000000000010{idx}")).expect("ask");
            let request = test_request(ws, ask_id.clone(), since);

            seed_marked_claim(&paths, &request, sighted_at);
            let gate = AutoApproveGate::Restart(restart.clone());
            assert_eq!(
                gate_claim_action(&gate),
                ClaimAction::ReleaseAndRestart(restart.clone())
            );
            let _ = resolve_gate_decline(&paths, &request, gate);
            let state = read_strict(&paths).expect("read");
            assert!(state.claims.is_empty(), "{restart:?}: {state:?}");
            assert_eq!(
                state.restarts.get(&ask_id),
                Some(&sighted_at),
                "{restart:?}"
            );
            assert_eq!(
                state.restart_viewers.get(&ask_id).cloned(),
                restart.viewers,
                "{restart:?}"
            );
            assert!(!is_sent(&paths, &ask_id), "{restart:?}");
        }
    }

    #[test]
    fn gate_for_hold_restarts_with_viewers_and_holds_on_unreadable_focus() {
        let input_at = Timestamp::from_second(1_700_000_120).expect("ts");
        let now = Timestamp::from_second(1_700_000_320).expect("ts");
        let live: BTreeSet<_> = [MuxClientId::Zellij(1)].into_iter().collect();
        let actual = [
            gate_for_hold(Ok(live.clone())),
            gate_for_hold(Err(PaneHoldReason::Restart {
                at: input_at,
                viewers: None,
            })),
            gate_for_hold(Err(PaneHoldReason::Restart {
                at: now,
                viewers: Some(live.clone()),
            })),
            gate_for_hold(Err(PaneHoldReason::FocusUnreadable)),
        ];
        let expected = [
            Ok(live.clone()),
            Err(AutoApproveGate::Restart(AutoApproveRestart {
                at: input_at,
                viewers: None,
            })),
            Err(AutoApproveGate::Restart(AutoApproveRestart {
                at: now,
                viewers: Some(live),
            })),
            Err(AutoApproveGate::Held(PaneHoldReason::FocusUnreadable)),
        ];
        assert_eq!(actual, expected);
    }

    #[test]
    fn transient_holds_release_post_mark_sent_claim() {
        let since = Timestamp::from_second(1_700_000_000).expect("ts");
        let now = since + Duration::from_secs(320);

        for (idx, gate) in [
            AutoApproveGate::Held(PaneHoldReason::FocusUnreadable),
            AutoApproveGate::NotDue,
            AutoApproveGate::StoreUnreadable,
            AutoApproveGate::MarkSentFailed,
        ]
        .into_iter()
        .enumerate()
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let ws = WorkspaceId::from_project_root(dir.path());
            let paths =
                rimz::StatePaths::under(ws.clone(), &dir.path().join("state")).expect("state");
            let ask_id = AskId::parse(&format!("ask_000000000000012{idx}")).expect("ask");
            let request = test_request(ws, ask_id.clone(), since);
            seed_marked_claim(&paths, &request, now);
            assert_eq!(gate_claim_action(&gate), ClaimAction::Release);
            let _ = resolve_gate_decline(&paths, &request, gate);
            let state = read_strict(&paths).expect("read");
            assert!(state.claims.is_empty(), "{state:?}");
            assert!(state.restarts.is_empty(), "{state:?}");
            assert!(!is_sent(&paths, &ask_id));
        }
    }
}
