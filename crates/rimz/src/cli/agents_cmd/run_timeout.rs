//! Hidden helper that settles an overdue supervised run and reclaims its pane.

use anyhow::{Context, Result};
use jiff::Timestamp;

use rimz::harness::deadline::{Rung, interrupt_expired, kill_due, stop_due_by_pane};
use rimz::harness::run_timeout::RunTimeoutRequest;
use rimz::message::dispatch::{DispatchErr, DispatchMode, DispatchResult, DispatchStatus};
use rimz::store::run::RunRecord;

use super::Ctx;

pub fn run_timeout(request: RunTimeoutRequest, globals: &super::GlobalFlags) -> Result<()> {
    let paths = rimz::StatePaths::for_workspace(request.workspace_id.clone())
        .context("preparing store paths")?;
    let initial = rimz::harness::run::load(&paths, &request.run_id).context("loading timed run")?;
    let mux_hint = initial.pane_id.as_ref().map(|pane| pane.mux());
    let ctx = Ctx::for_workspace(request.workspace_id, mux_hint)?;
    let initial = match request.turn_started_at {
        Some(at) => rimz::harness::run::record_turn_start(ctx.store.paths(), &request.run_id, at)?,
        None => initial,
    };
    let now = Timestamp::now();
    // Stamp any newer recorded turn start first so it closes an older hold,
    // then one decision per pass: the kill, then an expired interrupt hold,
    // then a marker to open one, then the stop rung.
    if !kill_due(&initial, now) {
        if interrupt_expired(&initial, now) {
            let harvest = harvest_last_message(&initial);
            rimz::harness::run::expire_interrupt(&ctx.store, &request.run_id, harvest)?;
            return Ok(());
        }
        if let Some(at) = request.interrupted_at {
            rimz::harness::run::hold_interrupted_turn(ctx.store.paths(), &request.run_id, at)?;
            return Ok(());
        }
    }
    if stop_due_by_pane(&initial, now) {
        let mut previous = None;
        let mut text = String::new();
        let claim = rimz::harness::run::claim_rung(
            ctx.store.paths(),
            &request.run_id,
            now,
            |record| rimz::harness::run::result_file::seen(&ctx.store, record),
            |record, rung, result_file| {
                previous = record.deadline_notice_at;
                text = rung.text(result_file);
                claims_stop(record, rung, now)
            },
        )?;
        if let Some(Rung::Stop { at }) = claim {
            let Some(target) = deadline_stop_target(&initial) else {
                tracing::debug!(run_id = %request.run_id, "deadline stop has no agent session id");
                return Ok(());
            };
            let outcome = rimz::message::dispatch::dispatch(
                &ctx.workspace,
                &ctx.store,
                deadline_stop_request(
                    &request.run_id,
                    target,
                    text,
                    globals.mux,
                    DispatchMode::Interrupt,
                ),
            );
            // A child that raised a prompt since the host's read refuses an
            // unforced interrupt: the rung goes back, for the hook to carry
            // once the child is answered.
            if refused_waiting(&outcome) {
                rimz::harness::run::release_rung(ctx.store.paths(), &request.run_id, at, previous)?;
                return Ok(());
            }
            match outcome {
                Ok(outcome) => {
                    tracing::debug!(run_id = %request.run_id, outcomes = ?outcome.outcomes, "dispatched deadline stop")
                }
                Err(error) => {
                    tracing::warn!(run_id = %request.run_id, %error, "dispatching deadline stop failed")
                }
            }
        }
        return Ok(());
    }
    let harvest = kill_due(&initial, now)
        .then(|| harvest_last_message(&initial))
        .flatten();
    let (record, wrote) = rimz::harness::run::timeout_if_due(
        ctx.store.paths(),
        ctx.store.runtime_paths(),
        &request.run_id,
        now,
        harvest,
    )?;
    let deadline_due = rimz::harness::deadline::kill_at(&record).is_some_and(|at| at <= now);
    if !wrote && !(record.status == rimz::store::run::RunStatus::TimedOut && deadline_due) {
        return Ok(());
    }
    if !wrote {
        return reclaim_pane(&ctx, globals, &record).context("reclaiming timed-out run pane");
    }
    reclaim_settled_run(&ctx, globals, &initial, &record).context("reclaiming timed-out run pane")
}

/// The tail of a helper's own terminal write: wake the run's waiter, stop the
/// provider `initial` recorded, and reclaim the pane unless the run keeps it.
pub(super) fn reclaim_settled_run(
    ctx: &Ctx,
    globals: &super::GlobalFlags,
    initial: &RunRecord,
    record: &RunRecord,
) -> Result<()> {
    rimz::store::run::wake_run(ctx.store.runtime_paths(), record);
    if let Some((pid, process_start)) = initial
        .subagent
        .then(|| provider_process_for_run(initial))
        .flatten()
    {
        let _ = rimz::child_process::signal_process_term(pid, Some(&process_start));
    }
    reclaim_pane(ctx, globals, record)
}

fn reclaim_pane(ctx: &Ctx, globals: &super::GlobalFlags, record: &RunRecord) -> Result<()> {
    if retains_pane_after_timeout(record) {
        // The wrapper observes the terminal record and stops the provider, but
        // `--keep` retains the subagent pane until explicit stop or gc.
        return Ok(());
    }
    let stop = super::stop_run_agent(ctx, globals, record)?;
    match stop.error() {
        None => Ok(()),
        Some(error) => anyhow::bail!("{error}"),
    }
}

/// Whether the locked claim takes `rung`: the stop, still past the hook's lead
/// on the locked record at the helper's `now`.
fn claims_stop(record: &RunRecord, rung: &Rung, now: Timestamp) -> bool {
    matches!(rung, Rung::Stop { .. }) && stop_due_by_pane(record, now)
}

/// Whether the stop was refused for a child waiting on input, before the pane lock (an error)
/// or under it (a skipped outcome).
fn refused_waiting(outcome: &std::result::Result<DispatchResult, DispatchErr>) -> bool {
    match outcome {
        Err(DispatchErr::WaitingOnInput { .. }) => true,
        Ok(result) => result
            .outcomes
            .iter()
            .any(|outcome| matches!(outcome.status, DispatchStatus::SkippedWaiting { .. })),
        Err(_) => false,
    }
}

/// The stop's dispatch, linked to its run so that delivery withdraws a stop
/// left queued once the run ends or no longer holds the stop rung.
fn deadline_stop_request(
    run_id: &rimz::ids::RunId,
    target: String,
    text: String,
    mux: Option<rimz::ids::MuxName>,
    mode: DispatchMode,
) -> rimz::message::dispatch::DispatchRequest {
    rimz::message::dispatch::DispatchRequest {
        about_run: Some(run_id.clone()),
        selected: Vec::new(),
        reply_wanted: false,
        premises: rimz::store::message::Premise::NONE,
        resuming_recipient: None,
        target,
        text,
        target_scope: None,
        current_channel: rimz::address::AddressContext {
            channel: None,
            origin: rimz::address::ChannelOrigin::Stamped,
        },
        caller: None,
        sender: rimz::store::message::MessageSender::Harness {
            notice: rimz::store::message::HarnessNotice::Deadline,
        },
        automated: true,
        allow_fanout: false,
        mux,
        force: false,
        auto_compact: None,
        mode,
    }
}

fn deadline_stop_target(record: &RunRecord) -> Option<String> {
    record
        .agent_id
        .as_ref()
        .filter(|id| !id.as_str().is_empty())
        .map(|id| format!("@{id}"))
}

fn harvest_last_message(record: &RunRecord) -> Option<String> {
    // A result-file run's answer is taken from its file at the terminal write.
    if record.last_message.is_some() || record.result_file.is_some() {
        return None;
    }
    let path = record.transcript_path.as_deref()?;
    let adapter = rimz::agents::definition_by_kind(record.kind.as_str()).ok()?;
    match adapter.read_transcript_messages(std::path::Path::new(path), record.agent_id.as_ref()) {
        Ok(messages) => messages
            .into_iter()
            .rev()
            .find(|message| {
                message.role == rimz::agents::transcript::TranscriptRole::Assistant
                    && !message.text.trim().is_empty()
            })
            .map(|message| message.text),
        Err(error) => {
            tracing::warn!(run_id = %record.run_id, %error, "harvesting timed-out response failed");
            None
        }
    }
}

fn retains_pane_after_timeout(record: &rimz::store::run::RunRecord) -> bool {
    record.subagent && record.keep
}

fn provider_process_for_run(record: &rimz::store::run::RunRecord) -> Option<(u32, String)> {
    Some((record.provider_pid?, record.provider_process_start.clone()?))
}

#[cfg(test)]
mod tests {
    use rimz::message::dispatch::DispatchOutcome;

    use super::*;

    #[test]
    fn deadline_stop_resolves_only_its_child_across_channels() {
        let mut record = RunRecord::new(
            rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-run")),
            rimz::ids::AgentKind::new_unchecked("kimi"),
            rimz::agents::PermissionMode::Auto,
            "test".to_owned(),
            std::path::PathBuf::from("/tmp/rimz-run"),
        );
        let mut child = rimz::agents::AgentState::stub(
            "kimi",
            "session-child",
            rimz::agents::AgentStatus::Running,
        );
        child.name = Some("deadline-child".to_owned());
        child.channel = Some("child-lane".to_owned());
        let mut other = child.clone();
        other.agent_id = "session-other".into();
        other.channel = Some("producer-lane".to_owned());
        record.agent_id = Some(child.agent_id.clone());
        record.agent_name = child.name.clone();
        let target = deadline_stop_target(&record).unwrap();
        for channel in [Some("producer-lane"), Some("child-lane"), None] {
            let context = rimz::address::AddressContext {
                channel: channel.map(|channel| channel.parse().unwrap()),
                origin: rimz::address::ChannelOrigin::Stamped,
            };
            let resolved =
                rimz::address::resolve_agent(&target, None, &context, &[&child, &other]).unwrap();
            assert_eq!(resolved.agent_id, child.agent_id);
        }
        record.agent_name = None;
        assert_eq!(deadline_stop_target(&record), Some(target));
        record.agent_id = None;
        assert_eq!(deadline_stop_target(&record), None);
    }

    #[test]
    fn the_claim_rechecks_the_hook_lead_on_the_locked_record() {
        let now = Timestamp::now();
        let mut record = RunRecord::new(
            rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-run")),
            rimz::ids::AgentKind::new_unchecked("claude"),
            rimz::agents::PermissionMode::Auto,
            "test".to_owned(),
            std::path::PathBuf::from("/tmp/rimz-run"),
        );
        record.status = rimz::store::run::RunStatus::Running;
        record.grace = Some(std::time::Duration::from_secs(180));
        record.deadline_at = Some(now - std::time::Duration::from_secs(11));
        let stop = Rung::Stop {
            at: record.deadline_at.unwrap(),
        };
        assert!(claims_stop(&record, &stop, now));
        record.deadline_at = Some(now - std::time::Duration::from_secs(5));
        assert!(
            !claims_stop(&record, &stop, now),
            "a deadline moved inside the hook's lead is left to the hook"
        );
    }

    #[test]
    fn a_waiting_child_refuses_the_stop_before_or_under_the_pane_lock() {
        let result = |outcome| {
            Ok(DispatchResult {
                outcomes: vec![outcome],
                compacted: Vec::new(),
                missed: Vec::new(),
                wake_warnings: Vec::new(),
            })
        };
        let skipped = DispatchOutcome {
            label: "@child".to_owned(),
            name: None,
            message_id: rimz::ids::MessageId::new(),
            status: DispatchStatus::SkippedWaiting {
                reason: rimz::message::InputWait::PermissionReview,
            },
        };
        let sent = DispatchOutcome {
            label: "@child".to_owned(),
            name: None,
            message_id: rimz::ids::MessageId::new(),
            status: DispatchStatus::Sent {
                interrupt: rimz::message::InterruptConfirmation::Confirmed,
            },
        };
        assert!(refused_waiting(&result(skipped)));
        assert!(refused_waiting(&Err(DispatchErr::WaitingOnInput {
            label: "@child".to_owned(),
            reason: rimz::message::InputWait::Human,
        })));
        assert!(!refused_waiting(&result(sent)));
    }

    #[test]
    fn only_kept_subagent_timeouts_retain_the_pane() {
        let mut record = rimz::store::run::RunRecord::new(
            rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-run")),
            rimz::ids::AgentKind::new_unchecked("codex"),
            rimz::agents::PermissionMode::Auto,
            "test".to_owned(),
            std::path::PathBuf::from("/tmp/rimz-run"),
        );
        assert!(!retains_pane_after_timeout(&record));

        record.subagent = true;
        assert!(!retains_pane_after_timeout(&record));

        record.keep = true;
        assert!(retains_pane_after_timeout(&record));
    }

    #[test]
    fn timeout_backstop_uses_persisted_provider_not_wrapper_owner() {
        let mut record = rimz::store::run::RunRecord::new(
            rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-run")),
            rimz::ids::AgentKind::new_unchecked("codex"),
            rimz::agents::PermissionMode::Auto,
            "test".to_owned(),
            std::path::PathBuf::from("/tmp/rimz-run"),
        );
        record.provider_pid = Some(42);
        record.provider_process_start = Some("provider-start".to_owned());
        let mut provisional = rimz::agents::AgentState::stub(
            "codex",
            "launch-child",
            rimz::agents::AgentStatus::Running,
        );
        provisional.runtime_owner = Some(rimz::store::runtime::process_owner(
            rimz::RuntimeOwnerKind::Agent,
            provisional.agent_id.as_str(),
            84,
        ));

        assert_eq!(
            provider_process_for_run(&record),
            Some((42, "provider-start".to_owned()))
        );
        assert_ne!(
            provider_process_for_run(&record).map(|(pid, _)| pid),
            provisional.runtime_owner.map(|owner| owner.pid)
        );
    }
}
