//! Detached helper the room host spawns for an `auto-approve` agent's native
//! permission ask: it leaves an ask the user had in front of them to the user
//! for good, and confirms an unseen one once after the fixed delay.

use std::time::Duration;

use anyhow::{Context, Result};
use jiff::Timestamp;
use rimz::agents::{AnswerRequest, AskDelivery, AskKind, PermissionDecision};
use rimz::harness::assist_log::{Assist, AssistRecord, AutoApproveOutcome};
use rimz::harness::auto_approve::{
    AutoApproveReason, AutoApproveRequest, due_permission_ask, eligible_permission_ask,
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
    /// The user is viewing, jumping to, or sent input to the pane at or after
    /// the ask opened: the claim stays settled, so no later pass presses it.
    UserPresent(PaneHoldReason),
    /// Focus/typing could not be read or pre-ask typing_hold is still active;
    /// the reservation is released so a later pass can retry.
    Held(PaneHoldReason),
    MarkSentFailed,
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

/// Claims the ask with nothing sent, leaving it to the user for good.
fn hold_for_user(ctx: &Ctx, request: &AutoApproveRequest) {
    let claim = AutoApproveClaim {
        ask_id: request.ask_id.clone(),
        kind: request.kind.clone(),
        agent_id: request.agent_id.clone(),
        claimed_at: Timestamp::now(),
        keys_sent: false,
        provisional: false,
    };
    match rimz::store::auto_approve::claim(ctx.store.paths(), claim) {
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

fn release_unsent_claim(ctx: &Ctx, request: &AutoApproveRequest) {
    if let Err(error) = rimz::store::auto_approve::release(ctx.store.paths(), &request.ask_id) {
        tracing::warn!(
            workspace = %request.workspace_id,
            ask_id = %request.ask_id,
            %error,
            "auto-approve: failed to release unsent reservation claim",
        );
    }
}

fn release_aborted_sent_claim(ctx: &Ctx, request: &AutoApproveRequest) {
    if let Err(error) =
        rimz::store::auto_approve::release_before_send(ctx.store.paths(), &request.ask_id)
    {
        tracing::warn!(
            workspace = %request.workspace_id,
            ask_id = %request.ask_id,
            %error,
            "auto-approve: failed to drop pre-send marked claim after transient hold",
        );
    }
}

fn clear_unsent_marker(ctx: &Ctx, request: &AutoApproveRequest) {
    if let Err(error) = rimz::store::auto_approve::clear_sent(ctx.store.paths(), &request.ask_id) {
        tracing::warn!(
            workspace = %request.workspace_id,
            ask_id = %request.ask_id,
            %error,
            "auto-approve: failed to settle the claim unsent",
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
        Some(
            reason @ (PaneHoldReason::FocusUnreadable
            | PaneHoldReason::TypingUnreadable
            | PaneHoldReason::RecentTyping),
        ) => Err(AutoApproveGate::Held(reason)),
        Some(
            reason @ (PaneHoldReason::Focused
            | PaneHoldReason::UnplacedViewer
            | PaneHoldReason::FocusAnchor
            | PaneHoldReason::InputSinceAsk),
        ) => Err(AutoApproveGate::UserPresent(reason)),
    }
}

/// A [`AutoApproveReason::Seen`] request claims the still-open ask and stops:
/// the claim stands settled with nothing sent, so no later pass presses it.
///
/// A [`AutoApproveReason::Due`] request reserves a provisional durable once
/// mark first, drains pending hook ingress outside the pane write lock
/// (preserving lock order `hook_drainer_lock -> board_lock -> pane_write_lock
/// -> workspace_lock`), then under the pane lock checks ingress emptiness,
/// rechecks eligibility, the delay, and granted mode on a fresh snapshot,
/// samples live fail-closed focus and pane-input holds strictly after the
/// claim wait, persists `keys_sent: true`, and re-samples focus and pane input
/// again immediately before the first keystroke. A user viewing, jumping to,
/// or having sent input to the pane at or after `ask.since` settles the claim
/// with `keys_sent: false`, so that ask is never pressed: one keypress into
/// Claude's safety dialog switches its auto-deny countdown off, and a later
/// press would approve what Claude would have refused. Any other pre-send
/// decline (unreadable focus or typing, pre-ask `RecentTyping`, pending
/// ingress, an ask no longer due, or a `mark_sent` write failure) releases the
/// unsent reservation so a later pass can retry; if the first keystroke fails
/// with nothing typed, `keys_sent` is cleared while keeping the settled claim
/// so the ask is left to the user and a later human answer keeps human origin.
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
            hold_for_user(&ctx, &request);
        }
        return Ok(());
    }
    if !due_permission_ask(agent, Timestamp::now()).is_some_and(|ask| ask.id == request.ask_id) {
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
        if let Err(error) =
            rimz::harness::hook_drain::drain_through(&ctx.store, 0, None, drain_wait())
        {
            tracing::warn!(
                workspace = %request.workspace_id,
                ask_id = %request.ask_id,
                %error,
                "auto-approve: hook ingress drain failed; holding",
            );
            release_unsent_claim(&ctx, &request);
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
                let check_now = Timestamp::now();
                let Some(ask) = due_permission_ask(fresh_agent, check_now)
                    .filter(|ask| ask.id == request.ask_id)
                else {
                    return Err(AutoApproveGate::NotDue);
                };
                sample_pane_hold(&ctx, pane, ask.since, config.harness.typing_hold)?;
                pressed_at = check_now;
                Ok(())
            },
            |pane| {
                match rimz::store::auto_approve::mark_sent(ctx.store.paths(), &request.ask_id) {
                    Ok(true) => {}
                    Ok(false) => {
                        tracing::warn!(
                            workspace = %request.workspace_id,
                            ask_id = %request.ask_id,
                            "auto-approve: reservation claim vanished before send; holding",
                        );
                        return Err(AutoApproveGate::MarkSentFailed);
                    }
                    Err(error) => {
                        tracing::warn!(
                            workspace = %request.workspace_id,
                            ask_id = %request.ask_id,
                            %error,
                            "auto-approve: failed to persist keys_sent marker before send; holding",
                        );
                        return Err(AutoApproveGate::MarkSentFailed);
                    }
                }
                // Re-sample focus and pane input after `mark_sent` (which may
                // have waited on `WorkspaceLock`), immediately before the first
                // keystroke. A visit or hold found here aborts without sending
                // and never leaves `keys_sent: true` in the durable record.
                if let Err(gate) =
                    sample_pane_hold(&ctx, pane, request.ask_since, config.harness.typing_hold)
                {
                    match &gate {
                        AutoApproveGate::UserPresent(_) => clear_unsent_marker(&ctx, &request),
                        _ => release_aborted_sent_claim(&ctx, &request),
                    }
                    return Err(gate);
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
        if let Err(NativeAnswerErr::BeforeSend(AutoApproveGate::UserPresent(reason))) =
            &delivery_result
        {
            clear_unsent_marker(&ctx, &request);
            tracing::debug!(
                workspace = %request.workspace_id,
                ask_id = %request.ask_id,
                ?reason,
                "auto-approve: user present; leaving the ask to them",
            );
            return Ok(());
        }
        match &delivery_result {
            Err(NativeAnswerErr::BeforeSend(AutoApproveGate::Held(reason))) => {
                tracing::debug!(
                    workspace = %request.workspace_id,
                    ask_id = %request.ask_id,
                    ?reason,
                    "auto-approve: held under pane lock",
                );
            }
            Err(NativeAnswerErr::PendingIngress) => {
                tracing::debug!(
                    workspace = %request.workspace_id,
                    ask_id = %request.ask_id,
                    "auto-approve: pending hook ingress persisted across retries; holding",
                );
            }
            _ => {}
        }
        release_unsent_claim(&ctx, &request);
        return Ok(());
    }

    let waited_secs = pressed_at
        .duration_since(request.ask_since)
        .as_secs()
        .max(0) as u64;
    let (outcome, return_err) = match delivery_result {
        Ok(NativeAnswerOutcome::Confirmed) => (AutoApproveOutcome::Confirmed, None),
        Ok(NativeAnswerOutcome::Unconfirmed | NativeAnswerOutcome::SentWithoutWait) => {
            (AutoApproveOutcome::Unconfirmed, None)
        }
        Err(NativeAnswerErr::Send { err, sent_any }) => {
            if !sent_any {
                clear_unsent_marker(&ctx, &request);
            }
            (
                AutoApproveOutcome::Failed {
                    reason: err.to_string(),
                },
                Some(anyhow::Error::from(err).context("sending auto-approve answer")),
            )
        }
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
