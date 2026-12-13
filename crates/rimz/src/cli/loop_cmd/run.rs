//! Execute loop tasks and record foreground or scheduled run outcomes.

use super::run_report::{RunSummary, write_manual_verdict, write_run_summary};
use super::*;
use rimz::harness::launch::AgentShellPersistence;

// ---- run --------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct FiredSignal {
    #[serde(flatten)]
    signal: rimz::harness::signal::Signal,
    #[serde(default)]
    arrived_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProjectTrustDecision {
    Proceed,
    Prompt,
    Refuse,
}

fn project_trust_decision(held: bool, mode: LoopRunMode, is_tty: bool) -> ProjectTrustDecision {
    if !held {
        ProjectTrustDecision::Proceed
    } else if mode == LoopRunMode::Manual && is_tty {
        ProjectTrustDecision::Prompt
    } else {
        ProjectTrustDecision::Refuse
    }
}

fn is_watch_delivery(
    name: &str,
    mode: LoopRunMode,
    signal: Option<&rimz::harness::signal::Signal>,
) -> bool {
    mode == LoopRunMode::Scheduled
        && signal.is_some_and(|signal| {
            signal.source == rimz::store::event::SignalSource::Watch
                && signal.watch.is_some()
                && (signal.name.as_str().strip_prefix("shell.") == Some(name)
                    || signal.name.as_str().strip_prefix("wait.") == Some(name))
        })
}

fn write_condition_notice(
    out: &mut impl Write,
    timing: &schedule::TaskTiming,
) -> std::io::Result<()> {
    let state = match timing.state() {
        schedule::TaskTimingState::Waiting { .. } => "not met",
        schedule::TaskTimingState::Unknown { .. } => "unknown",
        _ => return Ok(()),
    };
    let count = timing.condition_count().map_or_else(String::new, |count| {
        format!(" ({} of {})", count.met, count.total)
    });
    writeln!(
        out,
        "condition {state}{count}; running anyway, task stays armed"
    )
}

/// The notice for a manual fire's pretend signal that the task's own trigger would not deliver.
fn write_signal_notice(
    out: &mut impl Write,
    trigger: Option<&schedule::ParsedTrigger>,
    signal: &rimz::harness::signal::Signal,
) -> std::io::Result<()> {
    let reason = match trigger.and_then(|trigger| trigger.signal_miss(signal)) {
        None => return Ok(()),
        Some(schedule::SignalMiss::Outside(selector)) => format!(
            "signal `{}` is outside this task's trigger `{selector}`",
            signal.name
        ),
        Some(schedule::SignalMiss::Unmatched(fields)) => format!(
            "signal payload fails this task's --match {}",
            fields.join(", ")
        ),
    };
    writeln!(out, "{reason}; running anyway, task stays armed")
}

/// Run one task: a scheduled fire, or a manual one, which may carry a pretend `signal` that is
/// never emitted.
pub(super) fn run_one(
    args: RunArgs,
    mode: LoopRunMode,
    pretend: Option<rimz::harness::signal::Signal>,
    globals: &GlobalFlags,
) -> Result<()> {
    let name = args.name.as_str();
    let signal = args
        .signal_json
        .as_deref()
        .map(serde_json::from_str::<FiredSignal>)
        .transpose()
        .context("decoding loop trigger signal")?;
    let arrived_at = signal.as_ref().and_then(|signal| signal.arrived_at);
    let signal = signal.map(|signal| signal.signal).or(pretend);
    let condition = args
        .condition_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .context("decoding loop condition evidence")?;
    let mut catalog = task_catalog(globals)?;
    // The task's runs that ended uncollected are collected, and the room's dead fires settled,
    // before the fire decides, so it reads the strikes, the consumed `--until` row and the launch
    // memory they leave.
    let cwd = args.cwd.map(|path| rimz::sandbox::map_caller_path(&path));
    let mut settled = false;
    for task in catalog.named_rows(name) {
        settled |= rimz::launcher::task_fire::settle_for_run(task, name, cwd.as_deref());
    }
    if settled {
        catalog = task_catalog(globals)?;
    }
    let watch_delivery = is_watch_delivery(name, mode, signal.as_ref());
    let mut offered = std::collections::BTreeSet::new();
    let loaded = loop {
        let loaded = if watch_delivery {
            catalog
                .named_rows(name)
                .find(|task| task.held().is_none() && task.entry().watch.is_some())
                .cloned()
        } else {
            catalog.visible().get(name).cloned()
        };
        if args.drain
            && loaded.as_ref().is_none_or(|task| {
                task.action().is_err()
                    || task.entry().each_worktree
                    || !task.entry().overlap.unwrap_or_default().retains_triggers()
            })
        {
            if let Some(root) = project_root_for_globals(globals)
                .or_else(|| loaded.as_ref().map(|task| task.entry().resolved_root()))
            {
                rimz::harness::schedule::run_control::discard_backlog(name, &root)?;
            }
            return Ok(());
        }
        if loaded.is_none()
            && mode == LoopRunMode::Scheduled
            && signal
                .as_ref()
                .and_then(|signal| signal.watch.as_ref())
                .is_some_and(|watch| {
                    matches!(
                        watch.verdict,
                        rimz::harness::signal::WatchVerdict::Running { .. }
                    )
                })
        {
            return Ok(());
        }
        let loaded = loaded
            .ok_or_else(|| anyhow::anyhow!("no loop task named `{name}`; see `rimz loop list`"))?;
        if !args.drain
            && let Some(refusal) = loaded.held()
        {
            match project_trust_decision(true, mode, std::io::stdin().is_terminal()) {
                ProjectTrustDecision::Proceed => {}
                ProjectTrustDecision::Prompt => {
                    let project_root = refusal
                        .project_root()
                        .unwrap_or_else(|| loaded.entry().root.as_path());
                    if offered.insert(refusal.held().clone())
                        && let Some(offer) =
                            trust::item_offer(project_root, std::slice::from_ref(refusal.held()))?
                        && crate::cli::trust::offer_inline_grant(&offer, "grant trust and fire?")?
                    {
                        catalog = task_catalog(globals)?;
                        continue;
                    }
                    return Err(anyhow::Error::new(refusal.clone()));
                }
                ProjectTrustDecision::Refuse => {
                    return Err(anyhow::Error::new(refusal.clone()));
                }
            }
        }
        break loaded;
    };
    let entry = loaded.entry().clone();
    let checkout = resident_checkout(&entry, mode, cwd)?;
    let source = loaded.source();
    let key = loaded.key(name);
    let arm_state = ArmState::resolve(arming::load()?.get(&key), source, Timestamp::now());
    if !args.drain && mode == LoopRunMode::Scheduled && arm_state != ArmState::Live {
        return Ok(());
    }
    let action = loaded.action().cloned().map_err(Clone::clone)?;
    let started = Instant::now();
    if mode == LoopRunMode::Manual {
        write_manual_header(&mut ui::out(), name, &action)?;
    }
    if mode == LoopRunMode::Manual {
        let notice = match arm_state {
            ArmState::Disabled(_) => Some("  task is disabled; firing anyway"),
            ArmState::Paused(_) => Some("  task is paused; firing anyway"),
            ArmState::Live => None,
        };
        if let Some(notice) = notice {
            writeln!(ui::out(), "{}", ui::paint(ui::palette::muted(), notice))?;
        }
    }
    let config = MachineConfig::load_lenient();
    if mode == LoopRunMode::Manual {
        crate::cli::report_unknown_config_keys(&config)?;
    }
    if mode == LoopRunMode::Manual {
        let mut observed_entry = entry.clone();
        if let Some(checkout) = &checkout {
            observed_entry.dir = Some(checkout.clone());
        }
        let now = Timestamp::now();
        let timing = schedule::TaskTiming::evaluate(
            loaded.trigger(),
            TaskSource::Config,
            None,
            Some(now),
            None,
            &now.to_zoned_datetime(config.time_zone()),
        );
        let timing = condition::observe((&loaded.key(name), name), &observed_entry, timing, now);
        write_condition_notice(&mut ui::out(), &timing)?;
        if let Some(signal) = &signal {
            write_signal_notice(&mut ui::out(), loaded.trigger().as_ref().ok(), signal)?;
        }
    }
    let drain_refusal = loaded.held().cloned();
    let mut fire = rimz::harness::schedule::runner::TaskFire::new(
        name,
        loaded,
        &catalog,
        mode,
        Timestamp::now(),
        config.clone(),
        signal,
        started,
    )?
    .with_arrived_at(arrived_at)
    .with_condition(condition)
    .with_checkout(checkout);
    if args.drain {
        if !fire.take_backlog()? {
            return Ok(());
        }
        if ArmState::resolve(arming::load()?.get(&key), source, Timestamp::now()) != ArmState::Live
        {
            return Ok(());
        }
        if let Some(refusal) = drain_refusal {
            return record_task_error(&mut fire, name, &entry, anyhow::Error::new(refusal))
                .map(|_| ());
        }
    }
    let plan = rimz::launcher::task_fire::prepare(&mut fire, &mut |root| {
        // A command's room is born here, so its birth keeps the fire's shell persistence; a
        // launch in the command then finds it open.
        if matches!(action, TaskAction::Deliver(_)) {
            return Ok(());
        }
        if mode != LoopRunMode::Scheduled {
            let workspace = WorkspaceResolver::resolve_participant(root, Some(root.to_path_buf()))?;
            if crate::cli::open_existing_store(&workspace)?.is_some() {
                return Ok(());
            }
        }
        let state = StatePaths::for_project_root(root)?;
        let runtime = RuntimePaths::for_state(&state)?;
        if fresh_sidebar_present(&runtime)
            && rimz::Store::open_existing(state, runtime.clone()).is_some()
        {
            return Ok(());
        }
        let mut room_globals = globals.clone();
        room_globals.root = Some(root.to_path_buf());
        crate::cli::room::ensure_workspace_room_detached(
            root,
            &room_globals,
            true,
            false,
            match mode {
                LoopRunMode::Scheduled => AgentShellPersistence::PerLaunch,
                LoopRunMode::Manual => AgentShellPersistence::Room,
            },
        )?;
        Ok(())
    });
    let finished = match plan {
        Err(err) => record_task_error(&mut fire, name, &entry, err)?,
        Ok(
            rimz::harness::schedule::runner::TaskFirePlan::AlreadyLaunched
            | rimz::harness::schedule::runner::TaskFirePlan::Superseded
            | rimz::harness::schedule::runner::TaskFirePlan::Waiting,
        ) => return Ok(()),
        Ok(rimz::harness::schedule::runner::TaskFirePlan::Done(finished)) => {
            if !finished.supersedes.is_empty() {
                let workspace =
                    WorkspaceResolver::resolve_participant(".", Some(entry.resolved_root()))?;
                let store = crate::cli::require_existing_store(&workspace)?;
                cancel_superseded(&store, &workspace.session_name, &finished.supersedes)?;
            }
            finished
        }
        Ok(rimz::harness::schedule::runner::TaskFirePlan::Deliver(prepared)) => {
            let effect = execute_prepared_delivery(prepared, globals);
            finish_task_effect(&mut fire, effect, name, &entry)?
        }
    };
    fire.release_run_lock()?;
    present_finished(name, &entry, &action, mode, &finished)?;
    if mode == LoopRunMode::Manual {
        write_launched_run_command(&entry, &finished.record, globals)?;
    }
    if let Some(code) = finished.presentation.exit_code {
        std::process::exit(code);
    }
    Ok(())
}

fn resident_checkout(
    entry: &TaskEntry,
    mode: LoopRunMode,
    requested: Option<PathBuf>,
) -> Result<Option<PathBuf>> {
    if !entry.each_worktree {
        if requested.is_some() {
            bail!("--cwd on loop run requires an --each-worktree task");
        }
        return Ok(None);
    }
    let owned: Vec<_> = rimz::worktree::discover_owned(&entry.resolved_root())?
        .into_iter()
        .map(|worktree| rimz::utils::path::normalize_path_lexical(&worktree.marker.worktree_path))
        .collect();
    if mode == LoopRunMode::Scheduled {
        let requested = requested.context("--each-worktree needs a checkout from the scheduler; use loop tick or loop fire from an owned worktree")?;
        let requested = rimz::utils::path::normalize_path_lexical(&requested);
        if let Some(checkout) = owned.into_iter().find(|checkout| *checkout == requested) {
            return Ok(Some(checkout));
        }
        bail!(
            "{} is not a RimZ-owned worktree of this task's project",
            requested.display()
        );
    }
    let cwd = std::env::current_dir()?.canonicalize()?;
    let checkout = owned.into_iter().filter_map(|checkout| {
        let canonical = checkout.canonicalize().ok()?;
        cwd.starts_with(&canonical).then_some((canonical.components().count(), checkout))
    }).max_by_key(|(depth, _)| *depth).map(|(_, path)| path)
        .context("fire this --each-worktree task from inside a RimZ-owned worktree, not the project root")?;
    Ok(Some(checkout))
}

fn finish_task_effect(
    fire: &mut rimz::harness::schedule::runner::TaskFire<'_>,
    effect: Result<rimz::harness::schedule::runner::TaskFireEffect>,
    name: &str,
    entry: &TaskEntry,
) -> Result<rimz::harness::schedule::runner::TaskFireFinished> {
    match effect {
        Ok(effect) => match fire.finish(effect) {
            Ok(finished) => Ok(finished),
            Err(err) => record_task_error(fire, name, entry, err),
        },
        Err(err) => record_task_error(fire, name, entry, err),
    }
}

fn record_task_error(
    fire: &mut rimz::harness::schedule::runner::TaskFire<'_>,
    name: &str,
    entry: &TaskEntry,
    err: anyhow::Error,
) -> Result<rimz::harness::schedule::runner::TaskFireFinished> {
    let finished = fire.finish_error(&err);
    let transition = finished.transition;
    skip_or_error(finished, err).inspect_err(|err| {
        handle_run_transition(name, &entry.resolved_root(), transition);
        tracing::warn!(task = name, error = %err, "loop task run failed");
    })
}

/// An error the runner recorded as a gate skip ends the fire like any other
/// skip: presented as one, with a zero exit. Every other error propagates.
fn skip_or_error(
    finished: rimz::harness::schedule::runner::TaskFireFinished,
    err: anyhow::Error,
) -> Result<rimz::harness::schedule::runner::TaskFireFinished> {
    match finished.notice {
        rimz::harness::schedule::runner::TaskFireNotice::Gate { .. } => Ok(finished),
        _ => Err(err),
    }
}

pub(super) fn handle_run_transition(name: &str, root: &Path, transition: RunTransition) {
    if let RunTransition::AutoDisabled { strikes } = transition {
        let _ = writeln!(
            ui::out(),
            "loop `{name}`: disabled after {strikes} consecutive failed fires; enable with `rimz loop enable {name}`"
        );
        rimz::launcher::task_fire::notify_loop_disabled(name, root, strikes);
    }
}

fn present_finished(
    name: &str,
    entry: &TaskEntry,
    action: &TaskAction,
    mode: LoopRunMode,
    finished: &rimz::harness::schedule::runner::TaskFireFinished,
) -> Result<()> {
    use rimz::harness::schedule::runner::TaskFireNotice;

    handle_run_transition(name, &entry.resolved_root(), finished.transition);
    match &finished.notice {
        TaskFireNotice::Gate { reason } => {
            if mode == LoopRunMode::Manual {
                write_manual_verdict(
                    &mut ui::out(),
                    finished.record.result,
                    &format!("{} — {reason}", finished.record.result.label()),
                )?;
            } else {
                writeln!(ui::out(), "loop `{name}`: {reason}; skipping")?;
            }
            return Ok(());
        }
        TaskFireNotice::Overlap { detail } => {
            let stop_hint = format!("stop it with `rimz loop stop {name}`");
            if mode == LoopRunMode::Manual {
                let detail = detail
                    .as_ref()
                    .map(|detail| format!("{detail}; {stop_hint}"))
                    .unwrap_or_else(|| format!("previous run still active — skipped; {stop_hint}"));
                write_manual_verdict(&mut ui::out(), LoopRunResult::Overlapped, &detail)?;
            } else if let Some(detail) = detail {
                writeln!(ui::out(), "loop `{name}`: {detail}; {stop_hint}")?;
            } else {
                writeln!(
                    ui::out(),
                    "loop `{name}`: previous run still active; skipping; {stop_hint}"
                )?;
            }
            return Ok(());
        }
        TaskFireNotice::TargetGone { handle } if mode == LoopRunMode::Scheduled => {
            writeln!(
                ui::out(),
                "loop `{name}`: target {handle} not alive; removing schedule"
            )?;
        }
        TaskFireNotice::None | TaskFireNotice::TargetGone { .. } => {}
    }
    let summary = RunSummary {
        record: &finished.record,
        presentation: &finished.presentation,
        prose: ui::prose::Prose::for_stdout(),
    };
    print_run_summary(name, entry, action, mode, &summary)
}

/// `→ <workflow show command>` under a hand fire's `launched <id>` receipt, or
/// `→ rimz loop show <task>` when the run has no home left.
fn write_launched_run_command(
    entry: &TaskEntry,
    record: &LoopRunRecord,
    globals: &GlobalFlags,
) -> Result<()> {
    if record.result != LoopRunResult::Launched {
        return Ok(());
    }
    let Some(id) = record
        .run_id
        .as_deref()
        .and_then(|id| id.parse::<rimz::ids::WorkflowRunId>().ok())
    else {
        return Ok(());
    };
    let root = entry.resolved_root();
    let paths = StatePaths::for_project_root(&root)?;
    // A run keeps its `workflow show` hint while its home holds it; one with no home left points
    // at the task.
    if rimz::store::workflow_run::load(&paths.workflow_run(&id))?.is_none() {
        writeln!(ui::out(), "  → rimz loop show {}", record.task)?;
        return Ok(());
    }
    let mut context = globals.clone();
    context.root = None;
    let home = crate::cli::workflow_view::resolve::caller(&context);
    let command = crate::cli::workflow_view::resolve::show_command(
        id.as_str(),
        (home.as_ref().map(|home| home.project_root.as_path()) != Some(root.as_path()))
            .then_some(root.as_path()),
    );
    writeln!(ui::out(), "  → {command}")?;
    Ok(())
}

/// Cancel the check-ins a wait's final outcome made stale.
fn cancel_superseded(
    store: &rimz::Store,
    session_name: &str,
    supersedes: &[rimz::ids::MessageId],
) -> Result<()> {
    for message_id in supersedes {
        store.cancel_message(
            message_id,
            session_name,
            "superseded by the wait's final outcome",
        )?;
    }
    Ok(())
}

fn execute_prepared_delivery(
    prepared: rimz::harness::schedule::runner::PreparedDelivery,
    globals: &GlobalFlags,
) -> Result<rimz::harness::schedule::runner::TaskFireEffect> {
    let workspace = WorkspaceResolver::resolve_participant(".", Some(prepared.root.clone()))?;
    let store = crate::cli::require_existing_store(&workspace)?;
    let channel = crate::cli::current_channel(&workspace, Some(&store));
    cancel_superseded(&store, &workspace.session_name, &prepared.supersedes)?;
    // A swap between the fire and this dispatch can move the agent to another
    // session, so the holder is read here, and read again once when its
    // session is gone by the time the dispatch resolves it.
    let mut gone_session = None;
    loop {
        let Some(holder) = prepared.holder()? else {
            return Ok(rimz::harness::schedule::runner::TaskFireEffect::TargetGone);
        };
        if gone_session.as_ref() == Some(&holder.session) {
            return Ok(rimz::harness::schedule::runner::TaskFireEffect::TargetGone);
        }
        match dispatch_wake(&workspace, &store, &channel, &prepared, &holder, globals) {
            Err(rimz::message::dispatch::DispatchErr::Recipient(
                rimz::address::TargetErr::NoMatch { .. }
                | rimz::address::TargetErr::NoMatchInChannel { .. },
            )) if gone_session.is_none() => gone_session = Some(holder.session),
            Err(rimz::message::dispatch::DispatchErr::Recipient(
                rimz::address::TargetErr::NoMatch { .. }
                | rimz::address::TargetErr::NoMatchInChannel { .. },
            )) => return Ok(rimz::harness::schedule::runner::TaskFireEffect::TargetGone),
            Err(err) => return Err(err.into()),
            Ok(result) => {
                let message_id = result
                    .outcomes
                    .first()
                    .map(|outcome| match outcome {
                        rimz::message::dispatch::DispatchOutcome::Sent { message_id, .. }
                        | rimz::message::dispatch::DispatchOutcome::Queued { message_id, .. }
                        | rimz::message::dispatch::DispatchOutcome::CompactionPending {
                            message_id,
                            ..
                        }
                        | rimz::message::dispatch::DispatchOutcome::SkippedWaiting {
                            message_id,
                            ..
                        } => message_id.clone(),
                    })
                    .context("loop wait dispatch returned no outcome")?;
                crate::cli::send::report_dispatch(
                    dispatch_kind(&prepared, &holder),
                    &prepared.target.handle,
                    &result.outcomes,
                    &result.compacted,
                )?;
                return Ok(rimz::harness::schedule::runner::TaskFireEffect::Delivered(
                    message_id,
                ));
            }
        }
    }
}

/// A self wait steers its registered holder; every other wake uses a
/// `Done`-gated boundary delivery, which reaches an idle agent at once and
/// waits for a working agent's turn end. A holder still starting cannot take a
/// steer and its provisional id is no address, so `dispatch_wake` sends that
/// boundary delivery under the name its row carries, and any queued record
/// follows the agent's launch.
fn wake_mode(
    prepared: &rimz::harness::schedule::runner::PreparedDelivery,
    holder: &rimz::config::TaskTarget,
) -> rimz::message::dispatch::DispatchMode {
    if prepared.intent == rimz::harness::schedule::runner::DeliveryIntent::SelfWait
        && !holder.session.is_provisional()
    {
        rimz::message::dispatch::DispatchMode::Steer
    } else {
        rimz::message::dispatch::DispatchMode::Boundary {
            gate: DeliveryGate::Done,
            not_before: None,
            after: Vec::new(),
            when: Vec::new(),
        }
    }
}

fn dispatch_kind(
    prepared: &rimz::harness::schedule::runner::PreparedDelivery,
    holder: &rimz::config::TaskTarget,
) -> rimz::message::DeliveryKind {
    wake_mode(prepared, holder).kind()
}

fn dispatch_wake(
    workspace: &rimz::ResolvedWorkspace,
    store: &rimz::Store,
    channel: &crate::cli::CurrentChannel,
    prepared: &rimz::harness::schedule::runner::PreparedDelivery,
    holder: &rimz::config::TaskTarget,
    globals: &GlobalFlags,
) -> std::result::Result<
    rimz::message::dispatch::DispatchResult,
    rimz::message::dispatch::DispatchErr,
> {
    tracing::debug!(
        kind = %holder.kind,
        session = %holder.session,
        "queueing loop wake-up"
    );
    let target = if holder.session.is_provisional() {
        holder.handle.clone()
    } else {
        format!("@{}", holder.session)
    };
    let sender = rimz::store::message::MessageSender::Harness {
        notice: match prepared.intent {
            rimz::harness::schedule::runner::DeliveryIntent::Signal => {
                rimz::store::message::HarnessNotice::Signal
            }
            _ => rimz::store::message::HarnessNotice::Wait,
        },
    };
    rimz::message::dispatch::dispatch(
        workspace,
        store,
        rimz::message::dispatch::DispatchRequest {
            about_run: None,
            selected: Vec::new(),
            reply_wanted: false,
            premises: rimz::store::message::Premise::NONE,
            resuming_recipient: None,
            target,
            text: prepared.prompt.clone(),
            target_scope: None,
            current_channel: channel.address_context(),
            caller: None,
            sender,
            automated: true,
            allow_fanout: false,
            mux: globals.mux,
            force: false,
            // Domain dispatch resolves the recipient's seat line, then the harness default.
            auto_compact: None,
            mode: wake_mode(prepared, holder),
        },
    )
}

fn write_manual_header(
    out: &mut impl Write,
    name: &str,
    action: &TaskAction,
) -> std::io::Result<()> {
    writeln!(
        out,
        "{}{}",
        ui::paint(ui::palette::header(), name),
        ui::paint(
            ui::palette::muted(),
            &format!(" — {}", render::task_run_rule(action))
        )
    )
}

fn print_run_summary(
    name: &str,
    entry: &TaskEntry,
    action: &TaskAction,
    mode: LoopRunMode,
    summary: &RunSummary<'_>,
) -> Result<()> {
    let mut out = ui::out();
    write_run_summary(&mut out, name, entry, action, mode, summary)?;
    // A launch logs no row, so a launch-memory write that failed is said here or nowhere.
    if let (LoopRunResult::Launched, Some(error)) = (summary.record.result, &summary.record.error) {
        writeln!(
            ui::err(),
            "{} {error}",
            ui::paint(ui::palette::warn().bold(), "warning:")
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "run/tests.rs"]
mod tests;
