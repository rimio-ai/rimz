use super::*;
use crate::cli::{render, supervised};
use rimz::agents::transcript::TranscriptCursor;
use rimz::harness::check_run::CheckSignalGuard;
use rimz::harness::run::{SupervisedRunOutcome, SupervisedRunRequest, VerifyStep};
use rimz::harness::run_wake;
use rimz::store::run::{RunRecord, RunStatus};
use std::io::{IsTerminal as _, Write as _};
use std::sync::{Arc, Mutex};

const CHECK_DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Run a blocking or background print run and present it: the exit code of a blocking run, none
/// for a background one or a launch that did not happen.
pub(in crate::cli) fn run_print(
    request: SupervisedRunRequest,
    presentation: SupervisedPresentation,
    history_origin: Option<rimz::launch_history::LaunchOrigin>,
    globals: &GlobalFlags,
) -> Result<Option<i32>> {
    let output_format = presentation.output_format;
    let report_to = request.report_to;
    let Some(outcome) = run_supervised(request, presentation, history_origin, globals, &mut None)?
    else {
        return Ok(None);
    };
    let (record, out_of_time) = match outcome {
        SupervisedRunOutcome::Record(record) => (*record, false),
        SupervisedRunOutcome::DeadlinePassed(record) => (*record, true),
        SupervisedRunOutcome::Background {
            agent_name,
            response_path,
            report_without_recipient,
            ..
        } => {
            writeln!(render::out(), "{agent_name}")?;
            supervised::output::write_background_receipt(
                &mut render::err(),
                &[agent_name.as_str()],
                response_path.as_deref(),
                false,
                report_to,
            )?;
            if report_without_recipient {
                writeln!(
                    render::err(),
                    "{}",
                    crate::cli::launch_interaction::REPORT_WITHOUT_RECIPIENT
                )?;
            }
            return Ok(None);
        }
        SupervisedRunOutcome::BudgetExceeded { reason } => {
            render::report(&anyhow::anyhow!(reason));
            std::process::exit(RunStatus::BudgetExceeded.exit_code());
        }
    };
    let record_ref = &record;
    match output_format {
        OutputFormat::Text => {
            let mut stdout = render::out();
            let mut stderr = render::err();
            supervised::output::print_run_output(
                record_ref,
                &mut stdout,
                &mut stderr,
                render::prose::Prose::for_stdout(),
                render::prose::prose_width(0),
            )?
        }
        OutputFormat::Json => crate::cli::render::json_pretty(record_ref)?,
        // stream-json already emitted its events as the run progressed.
        OutputFormat::StreamJson => {}
    }
    if !out_of_time {
        return Ok(Some(record.status.exit_code()));
    }
    let exit_code = RunStatus::TimedOut.exit_code();
    writeln!(
        render::err(),
        "rimz: the launch's --timeout passed before a retry could start (exit {exit_code})"
    )?;
    Ok(Some(exit_code))
}

struct AttemptContext {
    workspace: rimz::ResolvedWorkspace,
    store: rimz::Store,
    adapter: &'static AgentDefinition,
    cwd: std::path::PathBuf,
    owns_checkout_lifecycle: bool,
    output_format: OutputFormat,
    stream_text: bool,
    accepted_seat: rimz::harness::seat::SeatRequest,
}

fn wait_timeout(prepared: &AttemptContext, run: &RunRecord) -> Result<Option<std::time::Duration>> {
    Ok(match launch_deadline(&prepared.store, run)? {
        Some(deadline) => Some(time_left(deadline)),
        None => prepared.accepted_seat.timeout,
    })
}

fn verify_timeout(
    deadline: Option<jiff::Timestamp>,
    prepared: &AttemptContext,
) -> std::time::Duration {
    match deadline {
        Some(deadline) => time_left(deadline),
        None => prepared
            .accepted_seat
            .timeout
            .unwrap_or(CHECK_DEFAULT_TIMEOUT),
    }
}

struct PresentationWaiter {
    waiter: run_wake::RunWaiter,
    stream_cursor: Option<TranscriptCursor>,
}

impl PresentationWaiter {
    /// Block until the run reaches a terminal record, streaming transcript
    /// output when the run was started with a stream cursor.
    fn await_terminal(
        &mut self,
        prepared: &AttemptContext,
        backend: &dyn rimz::mux::MuxBackend,
        run: &RunRecord,
    ) -> Result<RunRecord> {
        let timeout = wait_timeout(prepared, run)?;
        let record = if prepared.output_format == OutputFormat::StreamJson {
            let mut stdout = std::io::stdout().lock();
            let mut sink = supervised::output::StreamSink::ndjson(&mut stdout);
            supervised::stream::stream_blocking_run(
                &self.waiter,
                &prepared.store,
                prepared.adapter,
                timeout,
                (
                    self.stream_cursor
                        .as_mut()
                        .context("stream run lost its transcript cursor")?,
                    &mut sink,
                ),
            )?
        } else if prepared.stream_text {
            let mut stdout = render::out();
            let mut gutter = render::GutterWriter::new(&mut stdout);
            let mut stderr = render::err();
            let mut sink = supervised::output::StreamSink::text(
                &mut gutter,
                &mut stderr,
                render::prose::Prose::for_stdout(),
                render::prose::prose_width(4),
            );
            supervised::stream::stream_blocking_run(
                &self.waiter,
                &prepared.store,
                prepared.adapter,
                timeout,
                (
                    self.stream_cursor
                        .as_mut()
                        .context("stream run lost its transcript cursor")?,
                    &mut sink,
                ),
            )?
        } else {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .enable_time()
                .build()
                .context("creating run wait runtime")?;
            runtime.block_on(self.waiter.wait_terminal(&prepared.store, timeout, None))?
        };
        Ok(record_failure_tail_before_cleanup(
            backend,
            &prepared.store,
            &prepared.workspace.session_name,
            record,
        ))
    }
}

/// The deadline of `run`'s launch: a print run's `--timeout` from its first launch, which no
/// retry, re-prompt, or hold moves. None for a subagent, whose deadline is its run's own.
fn launch_deadline(store: &rimz::Store, run: &RunRecord) -> Result<Option<jiff::Timestamp>> {
    let Some(launch_id) = run.launch_id.as_ref() else {
        return Ok(None);
    };
    Ok(rimz::store::call::load(store.paths(), launch_id)
        .context("reading the launch's deadline")?
        .and_then(|call| call.deadline))
}

fn time_left(deadline: jiff::Timestamp) -> std::time::Duration {
    std::time::Duration::try_from(jiff::Timestamp::now().duration_until(deadline))
        .unwrap_or_default()
}

fn deadline_passed(store: &rimz::Store, run: &RunRecord) -> Result<bool> {
    Ok(launch_deadline(store, run)?.is_some_and(|deadline| deadline <= jiff::Timestamp::now()))
}

struct BlockingAttempt {
    record: RunRecord,
    waiter: PresentationWaiter,
}

fn verify_phase(
    prepared: &AttemptContext,
    backend: &dyn rimz::mux::MuxBackend,
    request: &SupervisedRunRequest,
    blocking: BlockingAttempt,
) -> Result<(RunRecord, Option<anyhow::Error>, PresentationWaiter)> {
    let BlockingAttempt {
        mut record,
        mut waiter,
    } = blocking;
    let Some(cmd) = request.verify.as_deref() else {
        return Ok((record, None, waiter));
    };
    if record.status != RunStatus::Completed {
        return Ok((record, None, waiter));
    }
    let max_attempts = request
        .max_attempts
        .unwrap_or(rimz::harness::run::VERIFY_MAX_ATTEMPTS_DEFAULT);
    let mut verify_attempt = 1;
    let mut verify_error = None;
    while record.status == RunStatus::Completed {
        let deadline = launch_deadline(&prepared.store, &record)?;
        // A deadline that passed before the check starts runs no check, so the launch reads
        // timed out however fast the check would have passed.
        if deadline.is_some_and(|deadline| deadline <= jiff::Timestamp::now()) {
            let cut = rimz::store::run::RunVerify {
                cmd: cmd.to_owned(),
                attempts: verify_attempt,
                passed: false,
                code: None,
                timed_out: true,
                output: String::new(),
            };
            if let VerifyStep::Settled(settled) = rimz::harness::run::settle_verify(
                prepared.store.paths(),
                &record.run_id,
                cut,
                false,
                true,
                max_attempts,
            )? {
                record = settled;
            }
            break;
        }
        let verify_timeout = verify_timeout(deadline, prepared);
        let outcome = match supervised::verify::run_verify(&prepared.cwd, cmd, verify_timeout) {
            Ok(outcome) => outcome,
            Err(err) => {
                verify_error = Some(err);
                break;
            }
        };
        let detail = rimz::harness::schedule::run_log::check_record(&outcome);
        let output = if outcome.passed() {
            record
                .verify
                .as_ref()
                .filter(|verify| !verify.passed)
                .map(|verify| verify.output.clone())
                .unwrap_or_default()
        } else {
            detail.output.clone()
        };
        let verify = rimz::store::run::RunVerify {
            cmd: cmd.to_owned(),
            attempts: verify_attempt,
            passed: outcome.passed(),
            code: detail.code,
            timed_out: detail.timed_out,
            output,
        };
        let status = supervised::output::verify_status_label(&verify);
        let reprompt = rimz::harness::prompt_compose::verify_reprompt(cmd, &status, &verify.output);
        record = match rimz::harness::run::settle_verify(
            prepared.store.paths(),
            &record.run_id,
            verify,
            outcome.terminated() || waiter.waiter.cancellation().is_requested(),
            detail.timed_out && deadline_passed(&prepared.store, &record)?,
            max_attempts,
        )? {
            VerifyStep::Settled(settled) => {
                record = settled;
                break;
            }
            VerifyStep::Reprompt(reopened) => reopened,
        };
        writeln!(
            render::err(),
            "rimz: verify `{cmd}` exited {status}; re-prompting (attempt {} of {max_attempts})",
            verify_attempt + 1,
        )?;
        if let Err(err) = supervised::verify::deliver_reprompt(
            &prepared.workspace,
            &prepared.store,
            &record,
            reprompt,
        ) {
            if let Some(failed) = rimz::harness::run::fail_if_nonterminal(
                prepared.store.paths(),
                prepared.store.runtime_paths(),
                &record.run_id,
                &render::error_line(&err),
            )? {
                record = failed;
            }
            verify_error = Some(err);
            break;
        }
        record = waiter.await_terminal(prepared, backend, &record)?;
        verify_attempt += 1;
    }
    Ok((record, verify_error, waiter))
}

fn close_attempt_pane(
    prepared: &AttemptContext,
    room: &rimz::room::RoomContext,
    record: &RunRecord,
) {
    let closed = if record.status == RunStatus::Canceled {
        supervised::pane::close_stopped_run_pane_after_grace(
            room.backend(),
            &prepared.store,
            &prepared.workspace.session_name,
            record,
            supervised::pane::STOP_BACKSTOP_GRACE,
        )
        .map_err(|open| open.to_string())
    } else {
        supervised::pane::close_run_pane(
            room.backend(),
            &prepared.store,
            &prepared.workspace.session_name,
            record,
        )
        .map_err(|err| err.to_string())
    };
    if let Err(error) = closed {
        tracing::debug!(run_id = %record.run_id, %error, "run cleanup left the pane open");
    }
}

fn handoff_termination(
    termination: &mut Option<CheckSignalGuard>,
    slot: &Mutex<Option<CheckSignalGuard>>,
) {
    if let Some(armed) = slot
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        *termination = Some(armed);
    }
}

/// Launch one supervised run and drive its attempts until it settles, or hand
/// it off when `request.background`. `Ok(None)` is a launch the launcher
/// declined or found already open. `Err` comes after the pane opened as well as
/// before: an `await_terminal` error, a verify command that could not run (a
/// spawn or cwd error; a non-zero exit settles as a failed record), or a failed
/// re-prompt. `BudgetExceeded` is checked before every attempt, so a retry can
/// return it after an earlier attempt ran and failed. A caller that must know
/// whether a launch happened decides at hand-off, not from this result.
pub(in crate::cli) fn run_supervised(
    request: SupervisedRunRequest,
    presentation: SupervisedPresentation,
    history_origin: Option<rimz::launch_history::LaunchOrigin>,
    globals: &GlobalFlags,
    termination: &mut Option<CheckSignalGuard>,
) -> Result<Option<SupervisedRunOutcome>> {
    let mut interaction = crate::cli::launch_interaction::LaunchInteraction::take();
    let termination_slot = Arc::new(Mutex::new(None));
    let completion = if request.background {
        rimz::launcher::RunCompletion::Detached
    } else {
        rimz::launcher::RunCompletion::Watched {
            cancellation: supervised::run_interrupt_flag(),
            install_interrupts: |cancellation| {
                cancellation.reset();
                supervised::install_run_interrupt_handlers(cancellation)
            },
            termination: request.loop_fire.as_ref().map(|_| termination_slot.clone()),
        }
    };
    let context = rimz::launcher::SupervisedContext {
        root: globals.root.clone(),
        worktree_existing_command: presentation.worktree_existing_command.clone(),
        machine: crate::cli::machine_config(),
        mux: globals.mux,
        recovery: if std::io::stdin().is_terminal() {
            rimz::room::AttendedRecovery::Reset
        } else {
            rimz::room::AttendedRecovery::RequireExplicitReset
        },
        completion,
    };
    if request.background {
        use rimz::launcher::BackgroundLaunchOutcome;
        let outcome =
            rimz::launcher::launch_background(&request, context, history_origin, &mut interaction)
                .inspect_err(|err| interaction.send_refusal_if_any(err))?;
        return match outcome {
            BackgroundLaunchOutcome::Launched(launch) => {
                Ok(Some(SupervisedRunOutcome::Background {
                    agent_name: launch.name,
                    run_id: launch.run_id,
                    response_path: launch.response_path,
                    report_without_recipient: launch.report_without_recipient,
                }))
            }
            BackgroundLaunchOutcome::BudgetExceeded { reason } => {
                Ok(Some(SupervisedRunOutcome::BudgetExceeded { reason }))
            }
            BackgroundLaunchOutcome::Declined => {
                Err(crate::cli::launch_interaction::declined_exit_error())
            }
            BackgroundLaunchOutcome::Aborted => Ok(None),
        };
    }
    let preparation =
        rimz::launcher::prepare_supervised(&request, context, history_origin, &mut interaction)
            .inspect_err(|err| interaction.send_refusal_if_any(err))?;
    let mut next = match preparation {
        rimz::launcher::Preparation::Prepared(prepared) => *prepared,
        rimz::launcher::Preparation::Handled(rimz::launcher::LaunchOutcome::Declined) => {
            return Err(crate::cli::launch_interaction::declined_exit_error());
        }
        rimz::launcher::Preparation::Handled(_) => return Ok(None),
    };
    let retries = request.retries;
    let mut base_prompt = None;
    let mut attempt = 0;
    loop {
        let accepted_seat = next
            .accepted_seat()
            .cloned()
            .unwrap_or_else(|| request.seat.clone());
        let opened = rimz::launcher::execute(next, &mut interaction)
            .inspect_err(|err| interaction.send_refusal_if_any(err));
        handoff_termination(termination, &termination_slot);
        let opened = match opened? {
            rimz::launcher::LaunchOutcome::Opened(opened) => opened,
            rimz::launcher::LaunchOutcome::BudgetExceeded { reason } => {
                return Ok(Some(SupervisedRunOutcome::BudgetExceeded { reason }));
            }
            rimz::launcher::LaunchOutcome::Declined => {
                return Err(crate::cli::launch_interaction::declined_exit_error());
            }
            rimz::launcher::LaunchOutcome::Existing { .. } => {
                return Ok(None);
            }
        };
        let mut run = opened
            .run
            .context("supervised launch returned no leader run")?;
        let prepared = AttemptContext {
            workspace: run.workspace.clone(),
            store: run.store.clone(),
            adapter: rimz::agents::find_definition(run.record.kind.as_str())
                .context("supervised run has no agent definition")?,
            cwd: opened.cwd,
            owns_checkout_lifecycle: run.owns_checkout_lifecycle,
            output_format: presentation.output_format,
            stream_text: presentation.stream_text,
            accepted_seat,
        };
        let room = run.room.clone();
        let base_prompt = base_prompt.get_or_insert_with(|| run.record.prompt.clone());
        let mut waiter = PresentationWaiter {
            waiter: run
                .waiter
                .take()
                .context("blocking run did not bind its completion waiter")?,
            stream_cursor: (presentation.output_format == OutputFormat::StreamJson
                || presentation.stream_text)
                .then(|| TranscriptCursor::new(true)),
        };
        let record = waiter.await_terminal(&prepared, room.backend(), &run.record)?;
        let blocking = BlockingAttempt { record, waiter };
        let (record, verify_error, waiter) =
            verify_phase(&prepared, room.backend(), &request, blocking)?;
        join_presented_attempt(&prepared.store, &prepared.workspace.session_name, &record);
        if !request.keep {
            close_attempt_pane(&prepared, &room, &record);
        }
        drop(waiter);
        if let Some(err) = verify_error {
            cleanup_owned_worktree(
                &prepared.cwd,
                prepared.owns_checkout_lifecycle,
                retries,
                globals,
            );
            return Err(err);
        }
        let retry = record.status.is_retryable() && attempt < retries;
        if retry {
            supervised::output::print_run_forensics(&record, &mut render::err())?;
        }
        // A deadline that passed between attempts starts no retry: the attempt keeps the end it
        // reached, and the deadline ends the launch. It is read after the forensics, right before
        // the retry opens.
        let out_of_time = retry && deadline_passed(&prepared.store, &record)?;
        if out_of_time || !retry {
            cleanup_owned_worktree(
                &prepared.cwd,
                prepared.owns_checkout_lifecycle,
                retries,
                globals,
            );
            if out_of_time {
                return Ok(Some(SupervisedRunOutcome::DeadlinePassed(Box::new(record))));
            }
            return Ok(Some(SupervisedRunOutcome::Record(Box::new(record))));
        }
        writeln!(
            render::err(),
            "rimz: retrying (attempt {} of {})",
            u64::from(attempt) + 2,
            u64::from(retries) + 1,
        )?;
        let prompt = rimz::harness::prompt_compose::retry_prompt(
            base_prompt,
            record.failure_tail.as_deref(),
        );
        next = run.retry(prompt, record.run_id.clone());
        attempt += 1;
    }
}

fn cleanup_owned_worktree(
    cwd: &std::path::Path,
    owns_checkout_lifecycle: bool,
    retries: u32,
    globals: &GlobalFlags,
) {
    if retries > 0
        && owns_checkout_lifecycle
        && let Err(err) = crate::cli::worktree::cleanup_worktree(cwd, globals, false)
    {
        let _ = writeln!(
            render::err(),
            "rimz: worktree cleanup did not complete: {err}"
        );
    }
}

/// A blocking attempt's result reaches its caller inline, so it must not also
/// wake a launching agent with a fleet report. Stamp it before the pane closes,
/// which is what lets the in-pane wrapper evaluate the report; a caller killed
/// before this point leaves the run to the report.
pub(super) fn join_presented_attempt(store: &rimz::Store, session_name: &str, record: &RunRecord) {
    if !record.status.is_terminal() {
        return;
    }
    if let Err(err) = rimz::harness::run::report::join_and_settle_digest(
        store,
        session_name,
        &record.run_id,
        Some(record.follow_ups + 1),
        "joined inline",
    ) {
        tracing::warn!(
            run_id = %record.run_id,
            error = %err,
            "could not mark the blocking run joined",
        );
    }
}

fn record_failure_tail_before_cleanup(
    backend: &dyn rimz::mux::MuxBackend,
    store: &rimz::Store,
    session_name: &str,
    record: RunRecord,
) -> RunRecord {
    if record.status == RunStatus::Completed || record.failure_tail.is_some() {
        return record;
    }
    let Some(pane) = supervised::pane::resolve_run_pane(store, session_name, &record) else {
        return record;
    };
    let Some(tail) =
        supervised::pane::capture_failure_tail(backend, &pane.pane_id, &pane.session_name)
    else {
        return record;
    };
    match rimz::harness::run::record_failure_tail(store.paths(), &record.run_id, None, &tail) {
        Ok(record) => record,
        Err(err) => {
            tracing::debug!(
                run_id = %record.run_id,
                pane = %pane.pane_id,
                error = %err,
                "could not record supervised run failure pane tail",
            );
            record
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unarmed_attempt_keeps_the_callers_termination_guard() {
        let mut termination =
            Some(rimz::harness::check_run::cancel_run_on_sigterm(RunCancellation::new()).unwrap());
        let slot = Mutex::new(None);

        handoff_termination(&mut termination, &slot);

        assert!(
            termination.is_some(),
            "an early launch failure must retain the caller's guard through terminal recording"
        );
    }

    #[test]
    fn presentation_waiter_and_verify_phase_use_accepted_seat_timeout() {
        let dir = tempfile::Builder::new()
            .prefix("r")
            .tempdir_in("/tmp")
            .unwrap();
        let project_root = dir.path().join("repo");
        std::fs::create_dir_all(&project_root).unwrap();
        let workspace_id = rimz::WorkspaceId::from_project_root(&project_root);
        let state = rimz::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let runtime = rimz::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let store = rimz::Store::open(state, runtime).unwrap();
        let mut record = RunRecord::new(
            workspace_id.clone(),
            rimz::ids::AgentKind::new_unchecked("codex"),
            rimz::agents::PermissionMode::Auto,
            "go".to_owned(),
            project_root.clone(),
        );
        record.status = RunStatus::Running;
        rimz::harness::run::create(store.paths(), &record).unwrap();

        let rewritten = std::time::Duration::from_millis(50);
        let mut accepted_seat = rimz::harness::seat::SeatRequest::for_profile("codex");
        accepted_seat.timeout = Some(rewritten);

        let mut prepared = AttemptContext {
            workspace: rimz::ResolvedWorkspace {
                workspace_id: workspace_id.clone(),
                session_name: "rimz-test".to_owned(),
                project_root: project_root.clone(),
                cwd_project_root: Some(project_root.clone()),
                root_class: rimz::workspace::RootClass::Directory,
                worktree_root: project_root.clone(),
                worktree_branch: None,
                mux_hint: None,
            },
            store: store.clone(),
            adapter: rimz::agents::find_definition("codex").unwrap(),
            cwd: project_root,
            owns_checkout_lifecycle: false,
            output_format: OutputFormat::Text,
            stream_text: false,
            accepted_seat,
        };

        assert_eq!(
            wait_timeout(&prepared, &record).unwrap(),
            Some(rewritten),
            "wait_timeout must use accepted_seat.timeout rather than request.seat.timeout"
        );
        assert_eq!(
            verify_timeout(None, &prepared),
            rewritten,
            "verify_timeout must use accepted_seat.timeout rather than request.seat.timeout"
        );

        let backend = rimz::mux::tmux::TmuxBackend::with_socket(dir.path().join("tmux.sock"));
        let mut waiter = PresentationWaiter {
            waiter: run_wake::RunWaiter::bind(
                store.runtime_paths(),
                run_wake::ExpectedRunFrame {
                    workspace_id,
                    run_id: record.run_id.clone(),
                },
                RunCancellation::new(),
            )
            .unwrap(),
            stream_cursor: None,
        };
        let timed_out = waiter.await_terminal(&prepared, &backend, &record).unwrap();
        assert_eq!(timed_out.status, RunStatus::TimedOut);

        let future_deadline = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60);
        let from_deadline = verify_timeout(Some(future_deadline), &prepared);
        assert!(
            from_deadline > std::time::Duration::from_secs(30),
            "verify_timeout must still honor an explicit launch deadline over accepted_seat.timeout: {from_deadline:?}"
        );

        prepared.accepted_seat.timeout = None;
        assert_eq!(wait_timeout(&prepared, &record).unwrap(), None);
        assert_eq!(verify_timeout(None, &prepared), CHECK_DEFAULT_TIMEOUT);
    }
}
