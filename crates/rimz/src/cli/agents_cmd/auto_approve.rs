//! Detached helper the room host spawns for an `auto-approve` agent's native
//! permission ask: settles a `seen` request unsent for good, confirms a due
//! unattended ask once after the fixed delay, restarts its clock on live focus
//! on Linux (or settles it unsent off Linux where pane input does not outlive
//! the viewer), and leaves an ask with pane input since open to the user for
//! good.

use std::time::Duration;

use anyhow::{Context, Result};
use jiff::Timestamp;
use rimz::agents::{AnswerRequest, AskDelivery, AskKind, PermissionDecision};
use rimz::harness::assist_log::{Assist, AssistRecord, AutoApproveOutcome};
use rimz::harness::auto_approve::{
    AutoApproveReason, AutoApproveRequest, due_permission_ask, eligible_permission_ask,
    focus_restarts_clock,
};
use rimz::launcher::answer::{
    DEFAULT_ANSWER_WAIT, NativeAnswerDelivery, NativeAnswerErr, NativeAnswerOutcome,
    PaneHoldReason, check_pane_hold, deliver_native_answer,
};
use rimz::store::auto_approve::AutoApproveClaim;
use rimz::store::snapshot::find_agent;
use rimz::transcript::AskAnswer;

use super::Ctx;

const DEFAULT_DRAIN_WAIT: Duration = Duration::from_secs(5);
const MAX_DRAIN_ATTEMPTS: usize = 3;

#[derive(Debug)]
enum AutoApproveGate {
    NotDue,
    StoreUnreadable,
    /// Non-excluded pane input landed at or after the ask opened: the claim
    /// stays settled unsent, so no later pass presses it.
    InputSinceAsk,
    /// Live focus, an unplaced viewer, or a fresh focus anchor was sampled at
    /// `at`: on Linux (`focus_restarts_clock()`), drop the reservation and
    /// restart the ask's 5-minute clock from `at`; off Linux, settle the claim
    /// unsent for good.
    Focused {
        reason: PaneHoldReason,
        at: Timestamp,
    },
    /// Focus/typing could not be read or pre-ask typing_hold is still active;
    /// the reservation is released so a later pass can retry.
    Held(PaneHoldReason),
    MarkSentFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClaimAction {
    /// Permanently settle the claim unsent (`keys_sent: false`, `provisional: false`).
    SettleUnsent,
    /// Drop the provisional reservation and record a monotonic focus restart floor.
    ReleaseAndRestart(Timestamp),
    /// Drop the provisional reservation so a later pass can retry.
    Release,
}

fn gate_claim_action(gate: &AutoApproveGate, focus_restarts_clock: bool) -> ClaimAction {
    match gate {
        AutoApproveGate::InputSinceAsk => ClaimAction::SettleUnsent,
        AutoApproveGate::Focused { at, .. } if focus_restarts_clock => {
            ClaimAction::ReleaseAndRestart(*at)
        }
        AutoApproveGate::Focused { .. } => ClaimAction::SettleUnsent,
        AutoApproveGate::NotDue
        | AutoApproveGate::StoreUnreadable
        | AutoApproveGate::Held(_)
        | AutoApproveGate::MarkSentFailed => ClaimAction::Release,
    }
}

/// Settles or releases the claim for a gate decline while
/// `deliver_native_answer` still holds the pane write lock, so a post-`mark_sent`
/// `keys_sent: true` marker never outlives the lock without a keystroke.
fn resolve_gate_decline(
    paths: &rimz::StatePaths,
    request: &AutoApproveRequest,
    gate: AutoApproveGate,
    focus_restarts_clock: bool,
) -> AutoApproveGate {
    match gate_claim_action(&gate, focus_restarts_clock) {
        ClaimAction::SettleUnsent => {
            settle_claim(paths, request, false);
            match &gate {
                AutoApproveGate::InputSinceAsk => tracing::debug!(
                    workspace = %request.workspace_id,
                    ask_id = %request.ask_id,
                    "auto-approve: pane input landed since ask opened; leaving it to the user",
                ),
                AutoApproveGate::Focused { reason, .. } => tracing::debug!(
                    workspace = %request.workspace_id,
                    ask_id = %request.ask_id,
                    ?reason,
                    "auto-approve: pane focused on non-tty platform; leaving it to the user",
                ),
                _ => {}
            }
        }
        ClaimAction::ReleaseAndRestart(at) => {
            release_claim(paths, request, Some(at));
            if let AutoApproveGate::Focused { reason, .. } = &gate {
                tracing::debug!(
                    workspace = %request.workspace_id,
                    ask_id = %request.ask_id,
                    ?reason,
                    restarted_at = %at,
                    "auto-approve: pane focused; restarting 5-minute clock",
                );
            }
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

/// Claims the ask settled with nothing sent, leaving it to the user for good.
fn hold_for_user(paths: &rimz::StatePaths, request: &AutoApproveRequest) {
    let claim = AutoApproveClaim {
        ask_id: request.ask_id.clone(),
        kind: request.kind.clone(),
        agent_id: request.agent_id.clone(),
        claimed_at: Timestamp::now(),
        keys_sent: false,
        provisional: false,
    };
    match rimz::store::auto_approve::claim(paths, claim) {
        Ok(_) => tracing::debug!(
            workspace = %request.workspace_id,
            ask_id = %request.ask_id,
            "auto-approve: the user had the ask in front of them; leaving it to them",
        ),
        Err(error) => tracing::warn!(
            workspace = %request.workspace_id,
            ask_id = %request.ask_id,
            %error,
            "auto-approve: claim store unreadable; the host retries the hold",
        ),
    }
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
    restart_at: Option<Timestamp>,
) {
    if let Err(error) = rimz::store::auto_approve::release(paths, &request.ask_id, restart_at) {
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

fn sample_pane_hold(
    ctx: &Ctx,
    pane: &rimz::launcher::agent_pane::AgentPane,
    ask_since: Timestamp,
    typing_hold: Option<Duration>,
) -> std::result::Result<(), AutoApproveGate> {
    let backend = rimz::mux::backend_for(pane.pane_id.mux());
    match check_pane_hold(
        backend.as_ref(),
        ctx.runtime(),
        &pane.session_name,
        &pane.pane_id,
        ask_since,
        typing_hold,
    ) {
        None => Ok(()),
        Some(PaneHoldReason::InputSinceAsk) => Err(AutoApproveGate::InputSinceAsk),
        Some(
            reason @ (PaneHoldReason::Focused
            | PaneHoldReason::UnplacedViewer
            | PaneHoldReason::FocusAnchor),
        ) => Err(AutoApproveGate::Focused {
            reason,
            at: Timestamp::now(),
        }),
        Some(
            reason @ (PaneHoldReason::FocusUnreadable
            | PaneHoldReason::TypingUnreadable
            | PaneHoldReason::RecentTyping),
        ) => Err(AutoApproveGate::Held(reason)),
    }
}

/// An [`AutoApproveReason::Seen`] request claims the still-open eligible ask
/// settled unsent (`keys_sent: false`, `provisional: false`) and stops on every
/// platform (honouring both off-Linux visit hand-overs and legacy requests from
/// an older sidebar host).
///
/// An [`AutoApproveReason::Due`] request checks `records/auto-approve.json`
/// strictly for an active helper-recorded focus restart floor, reserves a
/// provisional durable once mark, drains pending hook ingress outside the pane
/// write lock (preserving lock order `hook_drainer_lock -> board_lock ->
/// pane_write_lock -> workspace_lock`), then under the pane lock checks ingress
/// emptiness, rechecks eligibility, the delay (including any recorded restart
/// floor), and granted mode on a fresh snapshot, samples live fail-closed pane
/// input and focus holds strictly after the claim wait, persists
/// `keys_sent: true` while keeping `provisional: true`, and re-samples pane
/// input and focus immediately before the first keystroke.
///
/// Every gate decline settles or releases the claim inside the closure before
/// returning, while `deliver_native_answer` still holds the pane write lock, so
/// `keys_sent: true` never outlives the pane lock without a keystroke. Pane
/// input at or after `ask.since` (`InputSinceAsk`) wins over focus when both
/// hold and settles the claim unsent (`keys_sent: false`, `provisional: false`),
/// so that ask is never pressed: one keypress into Claude's safety dialog
/// switches its 2-minute auto-deny countdown off for good, and a later press
/// would approve what Claude would have refused. Live focus without input
/// (`Focused`, `UnplacedViewer`, `FocusAnchor`) at either sample drops the
/// reservation and records a monotonic focus restart floor in
/// `records/auto-approve.json` on Linux (`focus_restarts_clock()`), or settles
/// the claim unsent for good off Linux where pane input does not outlive the
/// viewer. Any other pre-send decline (unreadable focus or typing, pre-ask
/// `RecentTyping`, pending ingress, an ask no longer due, or a `mark_sent`
/// write failure) releases the unsent reservation so a later pass can retry.
/// Once keystrokes are sent, `deliver_native_answer` waits for confirmation and
/// records the transcript answer before `settle(..., true)` clears `provisional`
/// and any restart floor; if the first keystroke fails with nothing typed,
/// `settle(..., false)` clears `keys_sent` while keeping the settled claim so
/// the ask is left to the user and a later human answer keeps human origin.
pub(super) fn run(request: AutoApproveRequest) -> Result<()> {
    let config = rimz::config::MachineConfig::load_lenient();

    let ctx = Ctx::for_workspace(request.workspace_id.clone(), Some(request.pane_id.mux()))
        .context("resolving auto-approve workspace")?;
    let snapshot = ctx
        .cached_snapshot()
        .context("reading auto-approve snapshot")?;
    let Some(agent) = find_agent(&snapshot.agents, request.kind.as_str(), &request.agent_id) else {
        return Ok(());
    };
    if request.reason == AutoApproveReason::Seen {
        if eligible_permission_ask(agent).is_some_and(|ask| ask.id == request.ask_id) {
            hold_for_user(ctx.store.paths(), &request);
        }
        return Ok(());
    }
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
    if !due_permission_ask(agent, initial_floor, Timestamp::now())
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

    let restarts_on_focus = focus_restarts_clock();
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
                let decline = |gate| {
                    Err(resolve_gate_decline(
                        ctx.store.paths(),
                        &request,
                        gate,
                        restarts_on_focus,
                    ))
                };
                let check_now = Timestamp::now();
                let restart_floor = match rimz::store::auto_approve::read_strict(ctx.store.paths())
                {
                    Ok(state) => state.restarts.get(&request.ask_id).copied(),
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
                let Some(ask) = due_permission_ask(fresh_agent, restart_floor, check_now)
                    .filter(|ask| ask.id == request.ask_id)
                else {
                    return decline(AutoApproveGate::NotDue);
                };
                if let Err(gate) =
                    sample_pane_hold(&ctx, pane, ask.since, config.harness.typing_hold)
                {
                    return decline(gate);
                }
                pressed_at = check_now;
                Ok(())
            },
            |pane| {
                let decline = |gate| {
                    Err(resolve_gate_decline(
                        ctx.store.paths(),
                        &request,
                        gate,
                        restarts_on_focus,
                    ))
                };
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
                // Re-sample pane input and focus after `mark_sent` (which may
                // have waited on `WorkspaceLock`), immediately before the first
                // keystroke. Any decline settles or releases the claim while
                // `deliver_native_answer` still holds the pane write lock, so
                // `keys_sent: true` never outlives the lock without keys.
                if let Err(gate) =
                    sample_pane_hold(&ctx, pane, request.ask_since, config.harness.typing_hold)
                {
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
        // A gate decline was settled or released inside its closure, while
        // `deliver_native_answer` still held the pane write lock.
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
    use rimz::harness::auto_approve::AutoApproveReason;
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
            reason: AutoApproveReason::Due,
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
    fn live_focus_gate_settles_unsent_when_focus_does_not_restart_clock_and_restarts_when_it_does()
    {
        let since = Timestamp::from_second(1_700_000_000).expect("ts");
        let sighted_at = since + Duration::from_secs(320);

        for (idx, reason) in [
            PaneHoldReason::Focused,
            PaneHoldReason::UnplacedViewer,
            PaneHoldReason::FocusAnchor,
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

            // Off Linux (`focus_restarts_clock == false`): live focus settles unsent
            // and clears any post-mark_sent `keys_sent` marker.
            seed_marked_claim(&paths, &request, sighted_at);
            let gate = AutoApproveGate::Focused {
                reason,
                at: sighted_at,
            };
            assert_eq!(gate_claim_action(&gate, false), ClaimAction::SettleUnsent);
            let _ = resolve_gate_decline(&paths, &request, gate, false);
            let state = read_strict(&paths).expect("read");
            assert_eq!(state.claims.len(), 1, "{reason:?}: {state:?}");
            assert!(
                !state.claims[0].keys_sent && !state.claims[0].provisional,
                "{reason:?}"
            );
            assert!(state.restarts.is_empty(), "{reason:?}: {state:?}");
            assert!(!is_sent(&paths, &ask_id), "{reason:?}");

            // On Linux (`focus_restarts_clock == true`): live focus drops the
            // provisional claim (clearing `keys_sent`) and records a restart floor.
            let dir2 = tempfile::tempdir().expect("tempdir");
            let ws2 = WorkspaceId::from_project_root(dir2.path());
            let paths2 =
                rimz::StatePaths::under(ws2.clone(), &dir2.path().join("state")).expect("state");
            let request2 = test_request(ws2, ask_id.clone(), since);
            seed_marked_claim(&paths2, &request2, sighted_at);
            let gate2 = AutoApproveGate::Focused {
                reason,
                at: sighted_at,
            };
            assert_eq!(
                gate_claim_action(&gate2, true),
                ClaimAction::ReleaseAndRestart(sighted_at)
            );
            let _ = resolve_gate_decline(&paths2, &request2, gate2, true);
            let state2 = read_strict(&paths2).expect("read");
            assert!(state2.claims.is_empty(), "{reason:?}: {state2:?}");
            assert_eq!(
                state2.restarts.get(&ask_id),
                Some(&sighted_at),
                "{reason:?}"
            );
            assert!(!is_sent(&paths2, &ask_id), "{reason:?}");
        }
    }

    #[test]
    fn input_since_ask_and_transient_holds_resolve_post_mark_sent_claim() {
        let since = Timestamp::from_second(1_700_000_000).expect("ts");
        let now = since + Duration::from_secs(320);

        for focus_restarts in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let ws = WorkspaceId::from_project_root(dir.path());
            let paths =
                rimz::StatePaths::under(ws.clone(), &dir.path().join("state")).expect("state");
            let ask_id = AskId::parse("ask_0000000000000110").expect("ask");
            let request = test_request(ws, ask_id.clone(), since);
            seed_marked_claim(&paths, &request, now);
            assert_eq!(
                gate_claim_action(&AutoApproveGate::InputSinceAsk, focus_restarts),
                ClaimAction::SettleUnsent
            );
            let _ = resolve_gate_decline(
                &paths,
                &request,
                AutoApproveGate::InputSinceAsk,
                focus_restarts,
            );
            let state = read_strict(&paths).expect("read");
            assert_eq!(state.claims.len(), 1);
            assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
            assert!(state.restarts.is_empty());
            assert!(!is_sent(&paths, &ask_id));
        }

        for (idx, gate) in [
            AutoApproveGate::Held(PaneHoldReason::FocusUnreadable),
            AutoApproveGate::Held(PaneHoldReason::TypingUnreadable),
            AutoApproveGate::Held(PaneHoldReason::RecentTyping),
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
            assert_eq!(gate_claim_action(&gate, false), ClaimAction::Release);
            assert_eq!(gate_claim_action(&gate, true), ClaimAction::Release);
            let _ = resolve_gate_decline(&paths, &request, gate, false);
            let state = read_strict(&paths).expect("read");
            assert!(state.claims.is_empty(), "{state:?}");
            assert!(state.restarts.is_empty(), "{state:?}");
            assert!(!is_sent(&paths, &ask_id));
        }
    }
}
