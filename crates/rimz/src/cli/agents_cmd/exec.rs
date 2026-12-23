use super::*;
mod duty;
#[cfg(unix)]
mod hold_input;
#[cfg(unix)]
mod hold_screen;
#[cfg(unix)]
mod refusal;
mod supervisor;
use crate::cli::{require_existing_store, worktree};
use duty::Duty;
pub(super) use duty::{SuperviseDutyRequest, run as run_supervise_duty};
use rimz::mux::winsize::WinsizeRepair;
use rimz::store::snapshot::find_agent;
use std::cell::RefCell;
use std::io::IsTerminal;
use std::os::fd::AsFd;
use supervisor::ExecOutcome;

const PARK_STRAND_POLL: Duration = Duration::from_secs(5);
const PARENT_RECEIPT_POLL: Duration = Duration::from_secs(1);
const HOOK_DRAIN_WAIT: Duration = Duration::from_secs(30);
const REFUSAL_DRAW_WAIT: Duration = Duration::from_secs(1);
const AGENT_ENDED_EVENT: &str = "rimz.agent-ended";
const AGENT_RESUMED_EVENT: &str = "rimz.agent-resumed";

pub(super) fn run_exec(args: ExecArgs, globals: &GlobalFlags) -> Result<()> {
    #[cfg(unix)]
    let handoff = args.supervise.clone();
    let result = run_exec_inner(args, globals);
    #[cfg(unix)]
    if let Err(error) = &result
        && let Some(path) = handoff
    {
        supervisor::fail_handoff(&path, error);
    }
    result
}

fn decode_exec_envelope(args: &ExecArgs) -> Result<rimz::harness::launch::ExecEnvelope> {
    let payload = if let Some(path) = &args.request_file {
        std::fs::read_to_string(path)
            .with_context(|| format!("reading exec request {}", path.display()))
            .context("decoding hidden agent exec request")?
    } else {
        args.request
            .clone()
            .context("missing hidden agent exec request")?
    };
    rimz::harness::launch::decode_exec_envelope(&args.kind, args.worktree_path.as_deref(), &payload)
        .context("decoding hidden agent exec request")
}

fn run_exec_inner(args: ExecArgs, globals: &GlobalFlags) -> Result<()> {
    #[cfg(unix)]
    if let Some(path) = args.hibernate_hold.as_deref() {
        let bytes = std::fs::read(path)
            .with_context(|| format!("reading hibernation hold request {}", path.display()))?;
        let request = serde_json::from_slice(&bytes)
            .with_context(|| format!("decoding hibernation hold request {}", path.display()))?;
        return rest_in_hold(request, args.control_sock_fd, args.wake, globals);
    }
    #[cfg(not(unix))]
    if args.hibernate_hold.is_some() {
        bail!("hibernation hold mode is unavailable on this platform");
    }
    #[cfg(unix)]
    if let Some(path) = args.supervise.as_deref() {
        let (exit, workspace) = match supervisor::run(path) {
            Ok(exit) => exit,
            Err(error) => {
                let _ = writeln!(crate::cli::render::err(), "rimz: {error:#}");
                install_cleanup_signal_handlers()?;
                install_interrupt_signal_handler()?;
                rimz::child_process::CleanupSignalMask::unblock()?;
                let status = supervisor::terminate_retained();
                let request = decode_exec_envelope(&args)?.request().clone();
                let cwd = request
                    .worktree_path
                    .as_deref()
                    .map(absolute_lexical_path)
                    .unwrap_or_else(|| {
                        std::env::current_dir().context("reading the agent pane cwd")
                    })?;
                let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())
                    .context("resolving the agent launch workspace")?;
                let isolation = request
                    .isolation_default
                    .unwrap_or(crate::cli::machine_config().agents.isolation);
                let keep = request
                    .run_id
                    .as_ref()
                    .and_then(|id| {
                        let paths =
                            rimz::StatePaths::for_project_root(&workspace.project_root).ok()?;
                        rimz::harness::run::load(&paths, id)
                            .ok()
                            .map(|record| record.keep)
                    })
                    .unwrap_or(false);
                let exit = ParkExit {
                    identity: exec_launch_identity(&request)?,
                    entered_worktree: request
                        .worktree_path
                        .as_ref()
                        .filter(|_| request.identity.params.checkout.is_none())
                        .map(|_| cwd.clone()),
                    request,
                    cwd,
                    isolation,
                    keep,
                    terminal: ProviderTerminal { saved: None },
                    outcome: ExecOutcome {
                        status,
                        abrupt: true,
                        parent_ended: false,
                        parent_watchdog: None,
                        hibernating: None,
                    },
                    terminal_grace: RUN_EXIT_TERMINAL_GRACE,
                    startup_deaths: None,
                    hold: None,
                };
                (exit, workspace)
            }
        };
        return settle_park_exit(exit, &workspace, globals);
    }
    #[cfg(not(unix))]
    if args.supervise.is_some() {
        bail!("park image handoff is unavailable on this platform");
    }
    let envelope = decode_exec_envelope(&args)?;
    let cwd = envelope
        .request()
        .worktree_path
        .as_deref()
        .map(absolute_lexical_path)
        .unwrap_or_else(|| std::env::current_dir().context("reading the agent pane cwd"))?;
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())
        .context("resolving the agent launch workspace")?;
    let mut invocation = ExecInvocationContext::new(&workspace, cwd);
    #[cfg(unix)]
    let mut woken_hold = woken_hold_request(envelope.request(), &invocation);
    #[cfg(unix)]
    if let Some(pane) = rimz::mux::ambient_pane_id()
        && let Ok(store) = invocation.store()
        && let (_, standing) =
            rimz::harness::hibernate::requested_wake(store.runtime_paths(), &pane)
        && carries_an_older_order(envelope.request(), standing.as_ref())
        && let Some(hold) = woken_hold.take()
    {
        return rest_in_hold(hold, args.control_sock_fd, true, globals);
    }
    let mut run_context = None;
    let mut provisional_identity = None;
    let mut attached_swap = None;
    let launched = (|| {
        let store = invocation.store()?;
        if envelope.request().identity.params.checkout.is_some() {
            rimz::agents::empty_dir::prepare_reentry(store.paths(), &invocation.cwd)?;
            std::env::set_current_dir(&invocation.cwd)
                .context("entering the recorded empty directory")?;
        }
        run_context = run_exec_context(envelope.request(), &invocation)?;
        provisional_identity = exec_launch_identity(envelope.request())?;
        launch_and_supervise(
            envelope,
            globals,
            &mut invocation,
            run_context.as_ref(),
            provisional_identity.as_ref(),
            &mut attached_swap,
        )
    })();
    // The one place a wrapper error settles its launch and its run: every exit
    // below the run context returns here, so none can forget either.
    if let Err(err) = &launched {
        #[cfg(unix)]
        if let Some(mut hold) = woken_hold {
            if let Err(error) = rimz::lsp::registry::release_lease(
                &invocation.cwd,
                hold.launch_id.as_ref().map(AgentSessionId::as_str),
                std::process::id(),
            ) {
                tracing::debug!(%error, "language-server lease release failed");
            }
            rimz::harness::hibernate::refuse_wake(
                &mut hold,
                refusal::bounded(&format!("{err:#}")),
                jiff::Timestamp::now(),
            );
            return return_to_hold(hold, globals);
        }
        // A bound replacement that fails can end an agent whose old session
        // ended first, so the failure settles the agent here, as an exit does.
        // A resumed swap's attach absorbed its reservation into the resumed
        // session, which now holds the agent at the new epoch and ends here.
        if let Some((identity, (kind, session))) =
            provisional_identity.as_ref().zip(attached_swap.as_ref())
        {
            end_attached_swap_session(&invocation, identity, kind, session);
            settle_ended_agent(&invocation, kind, session, Some(&identity.name));
        } else if mark_launch_failed_if_provisional(&invocation, provisional_identity.as_ref())
            && let Some(identity) = provisional_identity.as_ref()
        {
            settle_ended_agent(
                &invocation,
                &identity.kind,
                &identity.agent_id,
                Some(&identity.name),
            );
        }
        // A run a restart or molt handed to this wrapper fails here only once the wrapper
        // has taken it; before then it stays with the session that holds the agent.
        if let Some(context) = run_context.as_ref() {
            fail_run_if_owned(
                context,
                rimz::mux::ambient_pane_id().as_ref(),
                &crate::cli::render::error_line(err),
            );
        }
    }
    launched
}

fn launch_and_supervise(
    envelope: rimz::harness::launch::ExecEnvelope,
    globals: &GlobalFlags,
    invocation: &mut ExecInvocationContext<'_>,
    run_context: Option<&RunExecContext>,
    provisional_identity: Option<&LaunchIdentity>,
    attached_swap: &mut Option<(AgentKind, AgentSessionId)>,
) -> Result<()> {
    let workspace = invocation.workspace;
    let mut launch_warnings = Vec::new();
    let mut warn = |warning: String| {
        let _ = writeln!(crate::cli::render::err(), "rimz: {warning}");
        launch_warnings.push(warning);
    };
    let machine_config = crate::cli::machine_config();
    let effective = rimz::config::effective::load_with_roots(
        &machine_config,
        &workspace.project_root,
        &rimz::disk::paths::rimz_home(),
    );
    if let Err(err) = &effective {
        warn(err.to_string());
    }
    let kind = envelope.request().kind.clone();
    let fresh_launch = envelope.request().hibernate_wake.is_none()
        && matches!(
            envelope.request().action,
            rimz::harness::launch::ExecAction::Launch { .. }
        );
    let relaunch_cap = machine_config.agents.startup_relaunches;
    let relaunch_wait = if fresh_launch {
        machine_config.agents.startup_relaunch_wait()?
    } else {
        Duration::ZERO
    };
    let room_agents = || {
        invocation
            .store()
            .and_then(|store| Ok(store.snapshot_cached()?))
            .map(|snapshot| std::sync::Arc::unwrap_or_clone(snapshot.agents))
            .map_err(|err| format!("{err:#}"))
    };
    let audit_rows = || {
        invocation
            .store()
            .and_then(|store| Ok(store.audit_rows()?))
            .map_err(|err| format!("{err:#}"))
    };
    #[cfg(unix)]
    let host_relay_path = rimz::StatePaths::for_project_root(&workspace.project_root)
        .and_then(|state| rimz::RuntimePaths::for_state(&state))
        .ok()
        .map(|runtime| {
            let _ = rimz::disk::paths::ensure_private_runtime_dir(&runtime.sock_dir);
            runtime.host_relay_socket_path(&rimz::sandbox::relay::mint_relay_id())
        });
    #[cfg(not(unix))]
    let host_relay_path: Option<PathBuf> = None;
    let prepared = rimz::harness::launch_plan::prepare_exec(
        envelope,
        &invocation.cwd,
        &workspace.project_root,
        &rimz::proc::rimz_exe(),
        &machine_config,
        effective.as_ref().ok(),
        &room_agents,
        &audit_rows,
        // Before the plan compiles: it resolves the skill root through these links.
        |request, login| {
            let launching: Vec<AgentSessionId> = request
                .identity
                .launch_id
                .as_deref()
                .map(AgentSessionId::from)
                .into_iter()
                .chain(exec_attach_target(request).into_iter().map(|(_, id)| id))
                .collect();
            rimz::agents::account_links::reconcile(login, &rimz::agents::ambient_env(), &|| {
                rimz::room::other_live_agents_on(&login.key(), &launching).ok()
            })
        },
        host_relay_path.as_deref(),
    );
    let diag = match rimz::StatePaths::for_project_root(&workspace.project_root) {
        Ok(state) => rimz::diag::DiagSink::under(
            state.root,
            workspace.workspace_id.clone(),
            workspace.session_name.clone(),
            None,
        ),
        Err(error) => {
            tracing::debug!(%error, "diagnostic sink unavailable");
            rimz::diag::DiagSink::disabled()
        }
    };
    if let Some(maintenance) = prepared.link_maintenance {
        diag.emit(maintenance);
    }
    if let Some(failure) = prepared.model_refresh_failure {
        diag.emit(rimz::diag::record::DiagEvent::ModelCatalogRefreshFailed {
            agent_kind: kind.clone(),
            login: failure.login,
            alias: failure.alias,
            rung: match failure.rung {
                rimz::agents::capabilities::ModelAliasRung::Baked => {
                    rimz::diag::record::ModelCatalogFallback::Baked
                }
                // A fresh rung carries no refresh failure, so every other
                // failed refresh resolved on the cached catalog.
                _ => rimz::diag::record::ModelCatalogFallback::CachedCatalog,
            },
            reason: failure.reason,
        });
    }
    for warning in prepared.link_warnings {
        warn(warning);
    }
    for warning in prepared.model_warnings {
        warn(warning);
    }
    if let Some((movement, login)) = prepared.model_move {
        let _ = writeln!(
            crate::cli::render::err(),
            "rimz: {kind} alias {} now resolves to {} (was {})",
            movement.alias,
            movement.to,
            movement.from
        );
        if let Err(error) =
            rimz::harness::assist_log::try_append(&rimz::harness::assist_log::AssistRecord {
                at: jiff::Timestamp::now(),
                assist: rimz::harness::assist_log::Assist::ModelAlias {
                    kind,
                    login,
                    alias: movement.alias,
                    from: movement.from,
                    to: movement.to,
                },
            })
        {
            warn(format!("could not record model alias move: {error}"));
        }
    }
    let (plan, isolation) = prepared.outcome?;
    invocation.effective_isolation = Some(isolation);
    let request = &plan.request;
    let attach_target = exec_attach_target(request);
    let mut launch_identity = provisional_identity.cloned();
    if let Some(identity) = &mut launch_identity {
        identity
            .launch
            .record
            .clone_from(&request.identity.params.record);
        identity
            .launch
            .model
            .clone_from(&request.identity.params.model);
    }
    for warning in &plan.warnings {
        warn(warning.to_string());
    }
    if let Some(links) = &plan.skill_links
        && let Some(report) = links.shadowed_report(links.shadowed())
    {
        let _ = writeln!(crate::cli::render::err(), "rimz: {report}");
    }
    if let Some(sandbox) = &plan.sandbox {
        for skipped in &sandbox.skipped {
            warn(skipped.to_string());
        }
    }
    let skill_links = rimz::harness::launch_plan::apply(&plan)?;
    if let Some((links, outcome)) = plan.skill_links.as_ref().zip(skill_links) {
        let root = links.root().display();
        if outcome.linked > 0 {
            let _ = writeln!(
                crate::cli::render::err(),
                "rimz: linked {} skill(s) into {root}",
                outcome.linked
            );
        }
        if !outcome.unlinked_names.is_empty() {
            let _ = writeln!(
                crate::cli::render::err(),
                "rimz: unlinked {} stale skill link(s) from {root}",
                outcome.unlinked_names.len()
            );
        }
        if let Some(report) = links.shadowed_report(&outcome.shadowed) {
            warn(report);
        }
    }
    let entered_worktree = request
        .worktree_path
        .as_deref()
        .filter(|_| request.identity.params.checkout.is_none())
        .map(enter_worktree)
        .transpose()?;
    let process = plan.process();
    if let Some(adapter) = rimz::agents::find_definition(request.kind.as_str())
        && let Some(error) = adapter.launch_blocker(
            entered_worktree.as_deref().unwrap_or(&invocation.cwd),
            &process.effective_env(),
            &process.provider_argv,
        )
    {
        return Err(error.into());
    }
    if let Err(error) = rimz::lsp::registry::register_lease(
        &invocation.cwd,
        request.identity.launch_id.as_deref(),
        std::process::id(),
    ) {
        tracing::debug!(%error, "language-server lease registration failed");
    }
    if let Some(pane) =
        rimz::mux::ambient_pane_id().filter(|pane| pane.mux() == rimz::MuxName::Tmux)
        && let Err(error) = rimz::mux::TmuxBackend::default().set_pane_kind(&pane, &request.kind)
    {
        tracing::debug!(%pane, %error, "provider kind publication failed");
    }
    repair_own_launch_winsize(workspace, &diag);
    if let rimz::harness::launch::AgentProcessStage::LoginShellReentry { argv, .. } = &plan.stage {
        let (program, rest) = argv
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("finalized Qwen launch produced an empty command"))?;
        exec_agent_command(program, rest, &process.env, &process.unset)?;
        return Ok(());
    }
    // A supervising wrapper owes the store an end from its first binding on,
    // so a hangup after that binding must reach the settle path.
    reset_cleanup_signal_flag();
    install_cleanup_signal_handlers().context("installing cleanup signal handlers")?;
    install_interrupt_signal_handler().context("installing interrupt signal handler")?;
    if let Some(identity) = launch_identity.as_ref() {
        record_own_launch_pane(
            invocation,
            identity,
            matches!(
                request.action,
                rimz::harness::launch::ExecAction::Launch { .. }
            )
            .then_some(plan.system_prompt_digest.as_str()),
        )?;
    }
    // A swap's replacement takes the run handed to it only once its bind stands, so a refused
    // bind leaves the run with the session that still holds the agent.
    if let Some(context) = run_context {
        record_own_run_pane(context, launch_identity.as_ref());
    }
    if let Some(identity) = launch_identity.as_ref()
        && attach_target.is_none()
    {
        attach_own_launch_pane(invocation, identity);
    }
    if let Some(target) = attach_target.as_ref() {
        let attached = record_own_resume_pane(
            invocation,
            target,
            request
                .identity
                .launch_id
                .as_deref()
                .map(AgentSessionId::from),
            rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                target.1.as_str(),
            ),
            &request.identity.params,
        );
        // From here a swap's resumed session holds the agent, so a later
        // error ends it rather than the reservation its attach absorbed.
        if attached
            && launch_identity
                .as_ref()
                .is_some_and(|identity| identity.launch.epoch.is_some_and(|epoch| epoch > 0))
        {
            attached_swap.clone_from(&attach_target);
        }
        if let Err(error) = invocation.store().and_then(|store| {
            Ok(rimz::harness::hibernate::withdraw_dead_entries_at(
                store.paths(),
                &std::collections::BTreeSet::from([target.clone()]),
            )?)
        }) {
            tracing::warn!(%error, "could not withdraw a resumed agent's old hibernation entry");
        }
    }
    let warning_target = attach_target
        .as_ref()
        .map(|(kind, id)| (kind, id))
        .or_else(|| {
            launch_identity
                .as_ref()
                .map(|identity| (&identity.kind, &identity.agent_id))
        });
    if let Some((kind, agent_id)) = warning_target
        && let Err(error) = invocation.store().and_then(|store| {
            Ok(store.record_launch_warnings(
                kind,
                agent_id,
                request
                    .identity
                    .launch_id
                    .as_deref()
                    .map(AgentSessionId::from)
                    .as_ref(),
                &workspace.session_name,
                launch_warnings,
            )?)
        })
    {
        tracing::debug!(%error, "could not record agent launch warnings");
    }
    let program = process.argv.first().ok_or_else(|| {
        anyhow::anyhow!("agent `{}` produced an empty launch command", request.kind)
    })?;
    let resume_since = jiff::Timestamp::now();
    // Read before the provider can start, so a prompt typed during startup counts as after it.
    let resume_prompt = attach_target
        .as_ref()
        .and_then(|target| card_last_prompt_at(invocation, target));
    // Stamp the resumed card started, reviving an ended one so delivery reaches it, before its
    // provider starts: a provider that forks on resume then registers its new session after the
    // stamp, and that registration on the card's pane and process ends the stamped card.
    if let Some(target) = attach_target.as_ref() {
        append_agent_lifecycle_trace(
            invocation,
            &request.identity,
            target.0.clone(),
            target.1.clone(),
            rimz::agents::LifecycleSignal::Registered,
            AGENT_RESUMED_EVENT,
            "agent resume start stamp",
        );
    }
    if let Some((kind, session)) = woken_session(request)
        && let Some(pane) = rimz::mux::ambient_pane_id()
        && let Ok(store) = invocation.store()
    {
        rimz::harness::hibernate::stamp_wake_resumed(
            store.runtime_paths(),
            &pane,
            &kind,
            &session,
            request
                .identity
                .launch_id
                .as_deref()
                .map(AgentSessionId::from)
                .as_ref(),
            jiff::Timestamp::now(),
        );
    }
    // Settled before the provider starts, after the stamp revived the card: a continue handed to
    // the provider on its command line is in flight before the provider can submit it.
    let continue_args = attach_target.as_ref().map_or_else(Vec::new, |target| {
        let wake = rewake_resumed(invocation, target, globals.mux, resume_since, resume_prompt);
        let args = resume_continue_args(invocation, request, target, &wake, resume_prompt);
        tracing::debug!("resume: wake settled");
        args
    });
    let argv = process.argv_with_provider_args(&continue_args);
    let mut command = Command::new(program);
    command.args(&argv[1..]);
    command.envs(&process.env);
    for key in &process.unset {
        command.env_remove(key);
    }
    if let Some(path) = entered_worktree.as_deref() {
        command.current_dir(path);
    }
    let awaiting_reopen = run_context
        .as_ref()
        .filter(|_| request.subagent && attach_target.is_some())
        .map(|context| rimz::harness::run::load(context.store.paths(), &context.run_id))
        .transpose()
        .context("reading resumed run before spawning provider")?
        .and_then(|record| resumed_run_follow_ups(request, &record));
    let drainer_lease = supervisor::drainer_lease(workspace, isolation)?;
    let guarded_entries = plan
        .sandbox
        .as_ref()
        .map_or(&[][..], |plan| plan.guarded_entries());
    let bind_guard = rimz::sandbox::BindGuard::arm(
        guarded_entries,
        &rimz::proc::rimz_exe(),
        bind_restore_sink(&diag, request),
    )?;
    #[cfg(unix)]
    let host_relay =
        if let (Some(sandbox_plan), Some(relay_path)) = (plan.sandbox.as_ref(), host_relay_path) {
            let caller_view = rimz::sandbox::CallerView {
                temp_unit_dir: Some(sandbox_plan.tmp_dir().to_path_buf()),
                host_bound_paths: sandbox_plan.plan.host_bound_paths(),
            };
            let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
                v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
                caller_view,
                wrapper_temp_env: rimz::sandbox::relay::capture_wrapper_temp_env(),
                wrapper_identity_env: rimz::harness::launch::exec_identity_env(request),
                agent_handle: launch_identity
                    .as_ref()
                    .map(|identity| identity.name.clone())
                    .or_else(|| request.identity.name.clone()),
            };
            let context_json = serde_json::to_string(&wrapper_ctx)
                .context("encoding host launch relay context")?;
            let listener = rimz::sandbox::relay::HostRelayListener::bind(relay_path)
                .context("binding host launch relay socket")?;
            Some((listener, context_json))
        } else {
            None
        };
    #[cfg(unix)]
    let control_sock = rimz::mux::ambient_pane_id().and_then(|pane| {
        let paths = rimz::StatePaths::for_project_root(&workspace.project_root).ok()?;
        let runtime = rimz::RuntimePaths::for_state(&paths).ok()?;
        supervisor::ControlSocket::bind(&runtime, &pane)
            .inspect_err(|error| {
                tracing::debug!(%pane, %error, "wrapper control socket bind failed");
            })
            .ok()
    });
    let provider_terminal = ProviderTerminal::capture();
    let spawned_at = jiff::Timestamp::now();
    let child = command
        .spawn()
        .with_context(|| format!("running {program}"))?;
    if let Some(discarded) = &request.discarded_legacy_agent {
        let agent_id = attach_target
            .as_ref()
            .map(|target| target.1.clone())
            .or_else(|| {
                launch_identity
                    .as_ref()
                    .map(|identity| identity.agent_id.clone())
            })
            .or_else(|| {
                request
                    .identity
                    .launch_id
                    .as_deref()
                    .map(AgentSessionId::from)
            });
        let agent_name = launch_identity
            .as_ref()
            .map(|identity| identity.name.clone())
            .or_else(|| request.identity.name.clone());
        diag.emit(
            rimz::diag::record::DiagEvent::LegacyAgentOverrideDiscarded {
                agent_kind: request.kind.clone(),
                agent_id,
                agent_name,
                discarded: discarded.clone(),
            },
        );
    }
    if let Some(guard) = &bind_guard {
        guard.point(child.id());
    }
    if let Some(target) = attach_target.as_ref() {
        record_own_resume_pane(
            invocation,
            target,
            request
                .identity
                .launch_id
                .as_deref()
                .map(AgentSessionId::from),
            rimz::store::runtime::process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                target.1.as_str(),
                child.id(),
            ),
            &request.identity.params,
        );
        let defer_hibernate_wake_delivery = request.hibernate_wake.is_some()
            && rimz::agents::spec_by_kind(request.kind.as_str())
                .is_some_and(|spec| spec.capabilities.reports_start_on_resume);
        if !defer_hibernate_wake_delivery {
            let resume_launch = request
                .identity
                .launch_id
                .as_deref()
                .map(AgentSessionId::from);
            match invocation
                .store()
                .and_then(|store| Ok(store.list_pending_messages()?))
            {
                Ok(pending) => rimz::message::spawn_queued_head(
                    workspace,
                    &pending,
                    resume_queue_card(
                        target,
                        request.identity.name.as_deref(),
                        resume_launch.as_ref(),
                    ),
                    |spawn| {
                        if let Err(error) =
                            rimz::hook_drain::spawn_refresh_detached(spawn, "resume-delivery")
                        {
                            tracing::debug!(
                                %error,
                                "could not spawn resumed card's queued delivery"
                            );
                        }
                    },
                ),
                Err(error) => {
                    tracing::debug!(%error, "could not read resumed card's queued messages")
                }
            }
        }
    }
    if let Some(context) = run_context {
        record_provider_process(context, child.id());
    }
    let keep = run_context
        .as_ref()
        .and_then(|context| {
            rimz::harness::run::load(context.store.paths(), &context.run_id)
                .inspect_err(|err| {
                    tracing::debug!(
                        run_id = %context.run_id,
                        error = %err,
                        "could not load supervised run policy",
                    );
                })
                .ok()
        })
        .map(|record| record.keep)
        .unwrap_or_default();
    let watchdog = subagent_parent_watchdog(request, run_context, launch_identity.as_ref());
    let exit = supervisor::park(
        ParkStartup {
            request,
            identity: launch_identity.as_ref(),
            command: &command,
            provider_pid: child.id(),
            spawned_at,
            relaunch_cap,
            relaunch_wait,
            fresh_launch,
            terminal: &provider_terminal,
            keep,
            awaiting_reopen,
            watchdog,
            entered_worktree: entered_worktree.as_deref(),
            cwd: &invocation.cwd,
            isolation,
            guarded_entries,
        },
        &plan.park_state_file(std::process::id()),
        child,
        drainer_lease,
        bind_guard,
        #[cfg(unix)]
        host_relay,
        #[cfg(unix)]
        control_sock,
        workspace,
    )?;
    #[cfg(unix)]
    if let Some(hold) = exit.hold {
        return return_to_hold(hold, globals);
    }
    settle_after_exit(
        &exit.request,
        globals,
        invocation,
        RunExitContext {
            run: run_context,
            keep: exit.keep,
            terminal: &exit.terminal,
            checkout: &invocation.cwd,
            terminal_grace: exit.terminal_grace,
            startup_deaths: exit.startup_deaths,
        },
        exit.identity.as_ref(),
        exit.entered_worktree.as_deref(),
        exit.outcome,
    )
}

struct ParkStartup<'a> {
    request: &'a rimz::harness::launch::ExecRequest,
    identity: Option<&'a LaunchIdentity>,
    command: &'a Command,
    provider_pid: u32,
    spawned_at: jiff::Timestamp,
    relaunch_cap: u8,
    relaunch_wait: Duration,
    fresh_launch: bool,
    terminal: &'a ProviderTerminal,
    keep: bool,
    awaiting_reopen: Option<u32>,
    watchdog: Option<rimz::harness::parent_watch::WatchdogSeed>,
    entered_worktree: Option<&'a Path>,
    cwd: &'a Path,
    isolation: rimz::config::Isolation,
    guarded_entries: &'a [PathBuf],
}

fn bind_restore_sink(
    diag: &rimz::diag::DiagSink,
    request: &rimz::harness::launch::ExecRequest,
) -> impl Fn(rimz::sandbox::BindRestore) + Send + 'static {
    let diag = diag.clone();
    let kind = request.kind.clone();
    let name = request.identity.name.clone();
    move |outcome| {
        diag.emit(rimz::diag::record::DiagEvent::scoped_bind_restore(
            kind.clone(),
            name.clone(),
            outcome.paths,
            outcome.result,
        ));
    }
}

struct ParkExit {
    request: rimz::harness::launch::ExecRequest,
    identity: Option<LaunchIdentity>,
    cwd: PathBuf,
    isolation: rimz::config::Isolation,
    entered_worktree: Option<PathBuf>,
    keep: bool,
    terminal: ProviderTerminal,
    outcome: ExecOutcome,
    terminal_grace: Duration,
    startup_deaths: Option<u32>,
    hold: Option<rimz::harness::launch::HibernateHoldRequest>,
}

#[cfg(unix)]
fn settle_park_exit(
    exit: ParkExit,
    workspace: &rimz::ResolvedWorkspace,
    globals: &GlobalFlags,
) -> Result<()> {
    #[cfg(unix)]
    if let Some(hold) = exit.hold {
        return return_to_hold(hold, globals);
    }
    let mut invocation = ExecInvocationContext::new(workspace, exit.cwd);
    invocation.effective_isolation = Some(exit.isolation);
    let run_context = match run_exec_context(&exit.request, &invocation) {
        Ok(context) => context,
        Err(error) => {
            supervisor::fail_run(&exit.request, &workspace.project_root, &error);
            supervisor::terminate_retained();
            return Err(error);
        }
    };
    settle_after_exit(
        &exit.request,
        globals,
        &invocation,
        RunExitContext {
            run: run_context.as_ref(),
            keep: exit.keep,
            terminal: &exit.terminal,
            checkout: &invocation.cwd,
            terminal_grace: exit.terminal_grace,
            startup_deaths: exit.startup_deaths,
        },
        exit.identity.as_ref(),
        exit.entered_worktree.as_deref(),
        exit.outcome,
    )
}

struct RunExitContext<'a> {
    run: Option<&'a RunExecContext>,
    keep: bool,
    terminal: &'a ProviderTerminal,
    checkout: &'a Path,
    /// What is left of `RUN_EXIT_TERMINAL_GRACE` for a late terminal hook.
    terminal_grace: Duration,
    /// How many provider processes died at startup, once every relaunch is spent.
    startup_deaths: Option<u32>,
}

fn settle_after_exit(
    request: &rimz::harness::launch::ExecRequest,
    globals: &GlobalFlags,
    invocation: &ExecInvocationContext<'_>,
    run_exit: RunExitContext<'_>,
    launch_identity: Option<&LaunchIdentity>,
    entered_worktree: Option<&Path>,
    outcome: ExecOutcome,
) -> ! {
    let RunExitContext {
        run,
        keep,
        terminal,
        checkout,
        terminal_grace,
        startup_deaths,
    } = run_exit;
    if let Err(error) = rimz::lsp::registry::release_lease(
        checkout,
        request.identity.launch_id.as_deref(),
        std::process::id(),
    ) {
        tracing::debug!(%error, "language-server lease release failed");
    }
    let ExecOutcome {
        status,
        abrupt: child_exit_abrupt,
        parent_ended: observed_parent_end,
        parent_watchdog,
        hibernating: _,
    } = outcome;
    #[cfg(unix)]
    if !child_exit_abrupt
        && !cleanup_signal_received()
        && !status.success()
        && let Some(hold) =
            hold_after_refused_resume(request, invocation, terminal, &status, globals)
    {
        match return_to_hold(hold, globals) {
            Ok(()) => std::process::exit(0),
            Err(error) => {
                let _ = writeln!(
                    crate::cli::render::err(),
                    "rimz: could not return to hibernation hold: {error:#}"
                );
            }
        }
    }
    let parent_ended = || {
        observed_parent_end
            || parent_watchdog
                .as_ref()
                .is_some_and(|watchdog| watchdog.parent_ended())
    };
    if let Some(context) = run {
        settle_exited_run(
            context,
            globals,
            terminal_grace,
            rimz::mux::ambient_pane_id().as_ref(),
            status.code(),
            || !parent_ended(),
        );
    }
    // After the failed run's pane tail is captured: the parent's reason stays
    // the provider's own last line.
    if let Some(deaths) = startup_deaths {
        let _ = writeln!(
            crate::cli::render::err(),
            "rimz: {} died at startup {deaths} times; not relaunching it again",
            request.kind
        );
    }
    if matches!(
        request.action,
        rimz::harness::launch::ExecAction::Pick { .. }
    ) {
        // Picks skip startup retry evidence; consume any queued registration
        // before deciding whether the picker ever bound a provider session.
        if let Ok(store) = invocation.store()
            && let Err(error) = rimz::hook_drain::drain_through(&store, 0, None, HOOK_DRAIN_WAIT)
        {
            tracing::debug!(%error, "could not drain hooks before picker exit");
        }
    }
    let startup_failure = !matches!(
        request.action,
        rimz::harness::launch::ExecAction::Pick { .. }
    ) && !status.success()
        && mark_launch_failed_if_provisional(invocation, launch_identity);

    let session_name = run
        .map(|context| context.session_name.as_str())
        .unwrap_or(&invocation.workspace.session_name);
    let run_record = run
        .and_then(|context| rimz::harness::run::load(context.store.paths(), &context.run_id).ok());
    let held = should_hold_kept_pane(
        request.subagent,
        keep,
        parent_watchdog.is_some(),
        parent_ended(),
        run_record
            .as_ref()
            .is_some_and(supervisor::kept_run_stopped),
        cleanup_signal_received(),
        interrupt_signal_flag().load(Ordering::SeqCst),
    );
    if held {
        if let Some(identity) = launch_identity {
            // Provider hooks temporarily own the runtime row while the turn
            // runs. The wrapper becomes the long-lived owner once the
            // provider exits, so dead-provider reaping must not end the pane.
            attach_own_launch_pane(invocation, identity);
        }
        terminal.restore();
        hold_kept_pane(
            request.subagent,
            run_record.as_ref(),
            status,
            parent_watchdog.as_ref(),
        );
    }
    let abrupt = child_exit_abrupt || cleanup_signal_received();
    // A failed resume's follow-up is archived before the end stamp, so no sweep can read the
    // receiver ended while the follow-up is still open and archive it to be resumed again.
    let (deliberate, ended_session) = resolve_deliberate_end(
        invocation,
        request,
        abrupt,
        || session_accepts_agent_close(globals, session_name),
        |ended| {
            if let Some(follow_up) = &request.follow_up_message {
                archive_failed_resume(invocation, ended, follow_up, &status);
            }
        },
    );
    // The end stamp below is a durable end no hook will ever report, and a
    // failed replacement can end an agent whose old session ended first: either
    // settles what the agent was owed here rather than waiting for gc. A
    // wrapper whose session has moved to another pane stamps nothing and so
    // reaches none of this (`resolve_own_agent_end_trace`).
    let stamp_target = ended_session
        .as_ref()
        .map(|ended| (&ended.kind, &ended.agent_id, "agent exit end stamp"));
    let settle_target = ended_session
        .as_ref()
        .map(|ended| (&ended.kind, &ended.agent_id, ended.name.as_deref()))
        .or_else(|| {
            (startup_failure)
                .then_some(launch_identity)
                .flatten()
                .map(|identity| {
                    (
                        &identity.kind,
                        &identity.agent_id,
                        Some(identity.name.as_str()),
                    )
                })
        });
    finish_session_end(
        invocation,
        globals,
        SessionEndTail {
            identity: &request.identity,
            stamp_target,
            settle_target,
            worktree: deliberate.then_some(entered_worktree).flatten(),
            keep_dirty: !abrupt,
            force_remove: abrupt,
        },
        || {
            let unbound_pick = matches!(
                request.action,
                rimz::harness::launch::ExecAction::Pick { .. }
            ) && launch_identity.is_some_and(|identity| {
                !picker_session_bound(invocation, identity).unwrap_or(false)
            });
            if !unbound_pick && should_print_exit_hint(request, abrupt) {
                // An unreadable cwd means the directory went away under the agent: hint a relaunch.
                let resumable = std::env::current_dir().is_ok()
                    && exited_session_resumable(ended_session.as_ref());
                let worktree = exit_hint_worktree_name(
                    invocation.workspace,
                    &crate::cli::machine_config().agents.worktree,
                    request,
                );
                let hint = exit_hint(
                    request,
                    worktree,
                    &status,
                    startup_failure,
                    resumable,
                    ended_session
                        .as_ref()
                        .and_then(|ended| ended.name.as_deref()),
                    ended_session.as_ref().map(|ended| &ended.agent_id),
                );
                let _ = write!(std::io::stderr().lock(), "{hint}");
            }
            if should_drop_to_shell(request, abrupt) {
                // The trace above stamps the agent ended; gc reclaims any worktree later.
                drop_to_shell_after_agent_exit();
            }
        },
    );
    let close_pane = if request.subagent {
        !(keep && cleanup_signal_received())
    } else {
        held || parent_ended() || request.close_pane_on_exit
    };
    if close_pane {
        close_own_pane(globals, session_name);
    }
    std::process::exit(status.code().unwrap_or(1));
}

/// Settle the run this wrapper's provider exited from and report it to the
/// parent when `report` says so. A run `rimz agents restart` took from
/// `own_pane` belongs to its replacement, so this exit leaves it alone, also
/// when the restart stamps it while this wrapper drains hooks.
fn settle_exited_run(
    context: &RunExecContext,
    globals: &GlobalFlags,
    terminal_grace: Duration,
    own_pane: Option<&rimz::ids::PaneId>,
    child_exit_code: Option<i32>,
    report: impl FnOnce() -> bool,
) {
    if superseded(context, own_pane) {
        return;
    }
    fail_run_if_child_exited_first(context, globals, terminal_grace, own_pane, child_exit_code);
    if superseded(context, own_pane) {
        return;
    }
    if report() {
        report_settled_child_or_log(context);
    }
}

/// Whether the run no longer belongs to the wrapper in `own_pane`
/// ([`rimz::store::run::RunRecord::superseded_in`]).
fn superseded(context: &RunExecContext, own_pane: Option<&rimz::ids::PaneId>) -> bool {
    own_pane.is_some_and(|pane| {
        context
            .load_record()
            .is_some_and(|record| record.superseded_in(pane))
    })
}

fn report_settled_child_or_log(context: &RunExecContext) {
    let run = match rimz::harness::run::load(context.store.paths(), &context.run_id) {
        Ok(run) => run,
        Err(err) => {
            tracing::warn!(
                run_id = %context.run_id,
                error = %err,
                "could not load settled subagent run for parent report",
            );
            return;
        }
    };
    match super::subagent_report::report_settled_child(&context.workspace, &context.store, &run) {
        Ok(outcome) => tracing::debug!(
            run_id = %context.run_id,
            ?outcome,
            "evaluated settled subagent parent report",
        ),
        Err(err) => tracing::warn!(
            run_id = %context.run_id,
            error = %err,
            "could not queue settled subagent parent report",
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct EndedSession {
    kind: AgentKind,
    agent_id: AgentSessionId,
    name: Option<String>,
    is_child_session: bool,
}

struct SessionEndTail<'a> {
    identity: &'a rimz::harness::launch::ExecIdentity,
    stamp_target: Option<(&'a AgentKind, &'a AgentSessionId, &'static str)>,
    settle_target: Option<(&'a AgentKind, &'a AgentSessionId, Option<&'a str>)>,
    worktree: Option<&'a Path>,
    keep_dirty: bool,
    force_remove: bool,
}

fn finish_session_end(
    invocation: &ExecInvocationContext<'_>,
    globals: &GlobalFlags,
    tail: SessionEndTail<'_>,
    after_settle: impl FnOnce(),
) {
    if let Some((kind, agent_id, context)) = tail.stamp_target {
        append_agent_lifecycle_trace(
            invocation,
            tail.identity,
            kind.clone(),
            agent_id.clone(),
            rimz::agents::LifecycleSignal::Ended,
            AGENT_ENDED_EVENT,
            context,
        );
    }
    if let Some((kind, agent_id, name)) = tail.settle_target {
        settle_ended_agent(invocation, kind, agent_id, name);
    }
    after_settle();
    if let Some(path) = tail.worktree
        && let Err(err) =
            cleanup_worktree_via_ondisk(path, globals, tail.keep_dirty, tail.force_remove)
    {
        let _ = writeln!(
            std::io::stderr().lock(),
            "rimz: worktree cleanup did not complete: {err}"
        );
    }
}

/// Whether this exit closes the agent deliberately, and the session to stamp
/// ended, after running `before_end` on that session. A request that records
/// no end resolves nothing and runs nothing.
fn resolve_deliberate_end(
    invocation: &ExecInvocationContext<'_>,
    request: &rimz::harness::launch::ExecRequest,
    abrupt: bool,
    session_accepts_close: impl FnOnce() -> bool,
    before_end: impl FnOnce(&EndedSession),
) -> (bool, Option<EndedSession>) {
    let deliberate = close_is_deliberate(abrupt, session_accepts_close, || {
        own_agent_pending_recovery(invocation, request)
    });
    let ended_session = (deliberate && should_record_end_trace(request))
        .then(|| match resolve_own_agent_end_trace(invocation, request) {
            Ok(Some(ended)) => {
                before_end(&ended);
                Some(ended)
            }
            Ok(None) => {
                tracing::debug!("agent exit produced no pane binding to stamp ended");
                None
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "could not resolve agent exit end stamp",
                );
                None
            }
        })
        .flatten();
    (deliberate, ended_session)
}

/// Whether this exit closes the agent deliberately, and the session it then
/// stamped ended, after running `before_end` on that session. A request that
/// records no end stamps nothing and runs nothing.
#[cfg(test)]
fn stamp_own_end_if_deliberate(
    invocation: &ExecInvocationContext<'_>,
    request: &rimz::harness::launch::ExecRequest,
    abrupt: bool,
    session_accepts_close: impl FnOnce() -> bool,
    before_end: impl FnOnce(&EndedSession),
) -> (bool, Option<EndedSession>) {
    let (deliberate, ended_session) = resolve_deliberate_end(
        invocation,
        request,
        abrupt,
        session_accepts_close,
        before_end,
    );
    if let Some(ended) = &ended_session {
        append_agent_lifecycle_trace(
            invocation,
            &request.identity,
            ended.kind.clone(),
            ended.agent_id.clone(),
            rimz::agents::LifecycleSignal::Ended,
            AGENT_ENDED_EVENT,
            "agent exit end stamp",
        );
    }
    (deliberate, ended_session)
}

/// Whether the wrapper holds a `--keep` pane once its provider has exited: a
/// subagent's until its parent ends, and another run's when it was stopped
/// (`supervisor::kept_run_stopped`), since `--keep` holds the pane and not the
/// turn. A stopped subagent's stop closes its pane itself. A closed pane, an
/// ended parent, or a Ctrl-C holds nothing.
fn should_hold_kept_pane(
    subagent: bool,
    keep: bool,
    live_watch: bool,
    parent_ended: bool,
    run_stopped: bool,
    cleanup: bool,
    interrupted: bool,
) -> bool {
    keep && !parent_ended
        && !cleanup
        && !interrupted
        && if subagent { live_watch } else { run_stopped }
}

fn hold_kept_pane(
    subagent: bool,
    run_record: Option<&rimz::store::run::RunRecord>,
    status: ExitStatus,
    parent_watchdog: Option<&rimz::harness::parent_watch::ParentWatch>,
) {
    let notice = if subagent {
        let run_status = run_record.map_or("done", |record| record.status.as_str());
        format!("subagent {run_status}; --keep holds this pane until its parent ends")
    } else {
        "run canceled; --keep holds this pane".to_owned()
    };
    let _ = writeln!(
        std::io::stderr().lock(),
        "rimz: {notice}; press Ctrl-C to close it"
    );
    loop {
        if cleanup_signal_received() {
            std::process::exit(status.code().unwrap_or(1));
        }
        if interrupt_signal_flag().load(Ordering::SeqCst)
            || parent_watchdog.is_some_and(|watchdog| watchdog.parent_ended())
        {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn announce_startup_relaunch(
    request: &rimz::harness::launch::ExecRequest,
    exit_code: Option<i32>,
    wait: Duration,
    relaunches: u8,
    cap: u8,
) {
    let _ = writeln!(
        crate::cli::render::err(),
        "rimz: {} exited {} before its session opened; relaunching in {} ({} of {cap}, Ctrl-C cancels)",
        request.kind,
        exit_code.map_or_else(
            || "on a signal".to_owned(),
            |code| format!("with code {code}")
        ),
        rimz::utils::time::format_duration_compact(wait),
        relaunches + 1,
    );
}

/// The terminal modes the provider started from, when stdin is a terminal.
#[derive(Clone)]
struct ProviderTerminal {
    #[cfg(unix)]
    saved: Option<nix::sys::termios::Termios>,
}

impl ProviderTerminal {
    #[cfg(unix)]
    fn capture() -> Self {
        use std::io::IsTerminal as _;

        let stdin = std::io::stdin();
        let saved = stdin
            .is_terminal()
            .then(|| nix::sys::termios::tcgetattr(&stdin))
            .transpose()
            .inspect_err(|err| tracing::debug!(error = %err, "provider terminal snapshot failed"))
            .ok()
            .flatten();
        Self { saved }
    }

    #[cfg(not(unix))]
    fn capture() -> Self {
        Self {}
    }

    #[cfg(unix)]
    fn restore(&self) {
        let Some(saved) = &self.saved else {
            return;
        };
        if let Err(err) = nix::sys::termios::tcsetattr(
            std::io::stdin(),
            nix::sys::termios::SetArg::TCSANOW,
            saved,
        ) {
            tracing::debug!(error = %err, "provider terminal restore failed");
        }
    }

    #[cfg(not(unix))]
    fn restore(&self) {}
}

fn should_print_exit_hint(request: &rimz::harness::launch::ExecRequest, abrupt: bool) -> bool {
    request.run_id.is_none() && !abrupt
}

fn should_record_end_trace(request: &rimz::harness::launch::ExecRequest) -> bool {
    !request.exit_on_run_completion || request.subagent
}

fn should_drop_to_shell(request: &rimz::harness::launch::ExecRequest, abrupt: bool) -> bool {
    (request.close_pane_on_exit
        || (request.worktree_path.is_some() && request.identity.params.checkout.is_none()))
        && request.run_id.is_none()
        && !request.subagent
        && !abrupt
}

fn relaunch_command(request: &rimz::harness::launch::ExecRequest) -> String {
    format!(
        "rimz agents {}",
        rimz::harness::resume::relaunch_spec(
            request.identity.params.team.as_deref(),
            request.identity.params.role.as_deref(),
            request.identity.params.profile.as_deref(),
            request.kind.as_str(),
        )
    )
}

/// Whether the pane's ended session can resume outside the subagent lifecycle:
/// a parentless session that can resume ([`rimz::agents::registry::session_resumable`]).
/// The hint then teaches resume; anything else relaunches fresh.
fn exited_session_resumable(ended: Option<&EndedSession>) -> bool {
    ended.is_some_and(|ended| {
        !ended.is_child_session
            && rimz::agents::registry::session_resumable(ended.kind.as_str(), &ended.agent_id)
    })
}

fn exit_hint_worktree_name<'a>(
    workspace: &rimz::ResolvedWorkspace,
    worktree: &rimz::config::WorktreeConfig,
    request: &'a rimz::harness::launch::ExecRequest,
) -> Option<&'a str> {
    let fallback = request
        .identity
        .params
        .checkout
        .as_deref()
        .or(request.worktree_path.as_deref().and_then(Path::to_str));
    super::stop::worktree_name_for_lane(
        workspace,
        worktree,
        request.identity.params.lane.as_ref(),
        fallback,
    )
}

fn exit_hint(
    request: &rimz::harness::launch::ExecRequest,
    worktree: Option<&str>,
    status: &ExitStatus,
    startup_failure: bool,
    resumable: bool,
    ended_name: Option<&str>,
    session_id: Option<&AgentSessionId>,
) -> String {
    let kind = request.kind.as_str();
    let team_role = request
        .identity
        .params
        .team
        .as_deref()
        .filter(|value| !value.is_empty())
        .zip(
            request
                .identity
                .params
                .role
                .as_deref()
                .filter(|value| !value.is_empty()),
        );
    let fresh = match team_role {
        Some((team, role)) => {
            let args = super::stop::team_seat_command(team, role, worktree);
            crate::cli::usage::shell_command(
                std::iter::once("rimz").chain(args.iter().map(String::as_str)),
            )
        }
        None => relaunch_command(request),
    };
    let relaunch_advice = match request
        .identity
        .params
        .profile
        .as_deref()
        .and_then(rimz::config::split_embedded_profile)
    {
        Some((workflow, profile)) => {
            format!("profile `{profile}` launches only from workflow `{workflow}`")
        }
        None => format!("relaunch with `{fresh}`"),
    };
    let resume_advice = || {
        // Resumability requires an ended provider session id.
        let name = ended_name
            .or(request.identity.name.as_deref())
            .or(session_id.map(AgentSessionId::as_str))
            .expect("a resumable session has a provider session id");
        let args =
            rimz::address::closed::Reopen::for_row(&format!("@{name}"), team_role, worktree).argv();
        let resume = crate::cli::usage::shell_command(
            std::iter::once("rimz").chain(args.iter().map(String::as_str)),
        );
        if team_role.is_some() {
            format!("resume with `{resume}`, or start fresh with `{fresh}`")
        } else {
            format!("resume with `{resume}`")
        }
    };
    if status.code() == Some(rimz::agents::capabilities::SESSION_STEP_REFUSED) {
        // A refused resume leaves its conversation intact.
        let rerun = if resumable {
            format!("fix it, then {}", resume_advice())
        } else {
            relaunch_advice
        };
        format!("rimz: agent `{kind}` launch was refused; see the reason above; {rerun}\r\n")
    } else if startup_failure {
        format!("rimz: agent `{kind}` failed to start ({status}); {relaunch_advice}\r\n")
    } else if resumable {
        format!(
            "rimz: agent `{kind}` exited ({status}); {}\r\n",
            resume_advice()
        )
    } else {
        format!("rimz: agent `{kind}` exited ({status}); {relaunch_advice}\r\n")
    }
}

#[cfg(unix)]
fn drop_to_shell_after_agent_exit() {
    use std::os::unix::process::CommandExt;

    let shell = rimz::proc::user_shell_program();
    let err = Command::new(&shell).exec();
    tracing::debug!(shell = %shell, error = %err, "could not exec idle shell after agent exit");
}

#[cfg(not(unix))]
fn drop_to_shell_after_agent_exit() {}

/// Non-abrupt exits are deliberate. Abrupt exits are deliberate only while the
/// mux session still accepts live pane closes; if the mux is gone or wedged,
/// skip cleanup so the prior live-roster snapshot can recover the agent.
/// An agent a rebirth parked for recovery is not deliberately closed either:
/// the listed session is then the reborn room. The park precedes the reborn
/// session, so the record is read only after the listing.
fn close_is_deliberate(
    abrupt: bool,
    session_accepts_close: impl FnOnce() -> bool,
    agent_pending_recovery: impl FnOnce() -> bool,
) -> bool {
    !abrupt || (session_accepts_close() && !agent_pending_recovery())
}

fn enter_worktree(path: &Path) -> Result<PathBuf> {
    let path = absolute_lexical_path(path).context("resolving worktree checkout path")?;
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .with_context(|| format!("reading worktree marker for {}", path.display()))?;
    if marker.is_none() {
        bail!(
            "worktree checkout {} is gone or no longer a RimZ worktree (removed by a concurrent cleanup?); refusing to launch the agent in the project root",
            path.display()
        );
    }
    std::env::set_current_dir(&path).with_context(|| {
        format!(
            "worktree checkout {} is gone (removed by a concurrent cleanup?); refusing to launch the agent in the project root",
            path.display()
        )
    })?;
    Ok(path)
}

fn absolute_lexical_path(path: &Path) -> Result<PathBuf> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("reading current directory")?
            .join(path)
    };
    Ok(rimz::utils::path::normalize_path_lexical(&path))
}

#[cfg(unix)]
fn exec_agent_command(
    program: &str,
    rest: &[String],
    env: &std::collections::BTreeMap<String, String>,
    unset: &std::collections::BTreeSet<String>,
) -> Result<()> {
    use std::os::unix::process::CommandExt;

    let mut command = Command::new(program);
    command.args(rest);
    command.envs(env);
    for key in unset {
        command.env_remove(key);
    }
    let err = command.exec();
    Err(err).with_context(|| format!("running {program}"))
}

#[cfg(not(unix))]
fn exec_agent_command(
    _program: &str,
    _rest: &[String],
    _env: &std::collections::BTreeMap<String, String>,
    _unset: &std::collections::BTreeSet<String>,
) -> Result<()> {
    anyhow::bail!("direct agent exec is disabled on non-Unix platforms")
}

fn cleanup_worktree_via_ondisk(
    path: &Path,
    globals: &GlobalFlags,
    interactive: bool,
    detached: bool,
) -> Result<()> {
    let cleanup_path = cleanup_target_path(path);
    let path = cleanup_path.as_path();
    leave_worktree_before_cleanup(path);
    let Some(bin) = rimz::reload::current_reexec_target() else {
        return worktree::cleanup_worktree(path, globals, interactive);
    };

    let mut command = Command::new(&bin);
    command.args(["worktree", "cleanup"]).arg(path);
    if !interactive {
        command.arg("--non-interactive");
    }
    if let Some(mux) = globals.mux {
        command.args(["--mux", mux.as_str()]);
    }

    if detached {
        let args: Vec<_> = command
            .get_args()
            .map(std::ffi::OsStr::to_os_string)
            .collect();
        return spawn_detached_worktree_cleanup(&bin, &args);
    }

    match command.status() {
        Ok(status) => {
            if !status.success() {
                tracing::debug!(
                    status = %status,
                    "on-disk worktree cleanup exited non-zero",
                );
            }
            Ok(())
        }
        Err(err) => {
            tracing::debug!(
                binary = %bin.display(),
                error = %err,
                "could not spawn on-disk worktree cleanup; falling back in-process",
            );
            worktree::cleanup_worktree(path, globals, interactive)
        }
    }
}

#[cfg(unix)]
fn spawn_detached_worktree_cleanup(program: &Path, args: &[std::ffi::OsString]) -> Result<()> {
    use std::os::unix::process::CommandExt;

    rimz::child_process::spawn_detached_reaped(
        program,
        |command| {
            command.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Keep cleanup outside the pane's foreground process group; null stdio
        // removes the remaining terminal dependency.
        .process_group(0);
            Ok(())
        },
        "worktree-cleanup-detached",
    )
    .map(|_| ())
    .context("spawning detached worktree cleanup")
}

#[cfg(not(unix))]
fn spawn_detached_worktree_cleanup(program: &Path, args: &[std::ffi::OsString]) -> Result<()> {
    let mut command = Command::new(program);
    command.args(args);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("spawning detached worktree cleanup")?;
    Ok(())
}

fn cleanup_target_path(path: &Path) -> std::path::PathBuf {
    path.canonicalize().unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

fn leave_worktree_before_cleanup(path: &Path) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(err) = std::env::set_current_dir(parent) {
        tracing::debug!(
            path = %parent.display(),
            error = %err,
            "could not leave worktree before delegated cleanup",
        );
    }
}

struct ExecInvocationContext<'a> {
    workspace: &'a rimz::ResolvedWorkspace,
    cwd: PathBuf,
    store: RefCell<Option<rimz::Store>>,
    effective_isolation: Option<rimz::config::Isolation>,
}

impl<'a> ExecInvocationContext<'a> {
    fn new(workspace: &'a rimz::ResolvedWorkspace, cwd: PathBuf) -> Self {
        Self {
            workspace,
            cwd,
            store: RefCell::new(None),
            effective_isolation: None,
        }
    }

    fn store(&self) -> Result<rimz::Store> {
        if let Some(store) = self.store.borrow().as_ref() {
            return Ok(store.clone());
        }
        let store = require_existing_store(self.workspace)?;
        *self.store.borrow_mut() = Some(store.clone());
        Ok(store)
    }
}

#[derive(Clone, Debug)]
struct RunExecContext {
    run_id: rimz::RunId,
    store: rimz::Store,
    session_name: String,
    /// What the fleet digest reporter needs when a parked run repairs its own
    /// lost digest.
    workspace: rimz::ResolvedWorkspace,
}

impl RunExecContext {
    fn is_terminal(&self) -> bool {
        self.load_record()
            .is_some_and(|record| record.status.is_terminal())
    }

    fn idle_close_ready_with_clock(
        &self,
        record: &rimz::store::run::RunRecord,
        bound_at: jiff::Timestamp,
        linger: Option<Duration>,
        now: impl FnOnce() -> jiff::Timestamp,
    ) -> std::result::Result<bool, rimz::store::StoreErr> {
        if !record.status.is_terminal() || record.owes_report() {
            return Ok(false);
        }
        // Pane send leaves a prompt Sent. The lifecycle hook records TurnStarted
        // before confirming Delivered; queue-before-snapshot preserves that order.
        let messages = self.store.list_messages()?;
        // A run settled before this wrapper bound left its stamp-before-queue window
        // with an earlier wrapper, however long history keeps the report's row.
        if record.joined_at.is_none() && record.completed_at.is_none_or(|at| at >= bound_at) {
            let Some(report) = record.report_message_id.as_ref() else {
                return Ok(false);
            };
            if rimz::store::message::read_status(self.store.paths(), report)?.is_none() {
                return Ok(false);
            }
        }
        let snapshot = self.store.snapshot_cached()?;
        let Some(child) = record
            .agent_id
            .as_ref()
            .and_then(|id| find_agent(&snapshot.agents, &record.kind, id))
        else {
            return Ok(false);
        };
        // An open raised ask waits for the user's answer in the child's pane.
        if child.holds_open_turn()
            || child.raised_ask.is_some()
            || messages
                .iter()
                .any(|message| !message.status.is_terminal() && message.same_agent_card(child))
        {
            return Ok(false);
        }
        let now = now();
        let now_ms = u64::try_from(now.as_millisecond()).unwrap_or(0);
        if let Some(pane) = child
            .pane
            .as_ref()
            .map(|pane| &pane.pane_id)
            .or(record.pane_id.as_ref())
            && rimz::sidebar::cache::fresh_pane_focused(
                self.store.runtime_paths(),
                &self.session_name,
                pane,
                now_ms,
            )
        {
            return Ok(false);
        }
        let Some(linger) = linger else {
            return Ok(true);
        };
        let rest_since = rimz::harness::idle_stop::rested_since(child, bound_at);
        Ok(now > rest_since
            && Duration::try_from(now.duration_since(rest_since))
                .is_ok_and(|elapsed| elapsed >= linger))
    }

    fn load_record(&self) -> Option<rimz::store::run::RunRecord> {
        match rimz::harness::run::load(self.store.paths(), &self.run_id) {
            Ok(record) => Some(record),
            Err(err) => {
                tracing::debug!(
                    run_id = %self.run_id,
                    error = %err,
                    "could not read supervised run record while monitoring pane",
                );
                None
            }
        }
    }
}

fn resumed_run_follow_ups(
    request: &rimz::harness::launch::ExecRequest,
    record: &rimz::store::run::RunRecord,
) -> Option<u32> {
    (request.subagent
        && request.follow_up_message.is_some()
        && exec_attach_target(request).is_some()
        && record.status.is_terminal())
    .then_some(record.follow_ups)
}

fn run_exec_context(
    request: &rimz::harness::launch::ExecRequest,
    invocation: &ExecInvocationContext<'_>,
) -> Result<Option<RunExecContext>> {
    let Some(run_id) = request.run_id.clone() else {
        return Ok(None);
    };
    let store = invocation.store().context("opening supervised run store")?;
    Ok(Some(RunExecContext {
        run_id,
        store,
        session_name: invocation.workspace.session_name.clone(),
        workspace: invocation.workspace.clone(),
    }))
}

fn exec_launch_identity(
    request: &rimz::harness::launch::ExecRequest,
) -> Result<Option<LaunchIdentity>> {
    match (
        request.identity.launch_id.as_deref(),
        request.identity.name.as_deref(),
    ) {
        (None, None) => Ok(None),
        (Some(_), None)
            if matches!(
                request.action,
                rimz::harness::launch::ExecAction::Resume { .. }
            ) =>
        {
            Ok(None)
        }
        (Some(_), None) => bail!("--launch-id requires --agent-name"),
        (None, Some(_)) => Ok(None),
        (Some(launch_id), Some(name)) => {
            let stored_replay = matches!(
                request.action,
                rimz::harness::launch::ExecAction::Resume { .. }
            ) || request.identity.params.epoch.is_some();
            if stored_replay {
                rimz::harness::plan::validate_stored_agent_name(name)?;
            } else {
                validate_agent_name(name)?;
            }
            // Key a reservationless resume by the resumed session's own row
            // while carrying the launch id, so binding seeds an unseen session
            // with its minted handle, the fold ignores `Bound` once that row
            // already folded a bind for the same launch at this epoch or later,
            // and wrapper readers never mistake it for a provisional launch row
            // or an earlier session's row.
            let row_key = request
                .identity
                .row_key
                .as_deref()
                .unwrap_or(match &request.action {
                    rimz::harness::launch::ExecAction::Resume { session_id, .. } => {
                        session_id.as_str()
                    }
                    _ => launch_id,
                });
            Ok(Some(LaunchIdentity {
                kind: request.kind.clone(),
                agent_id: AgentSessionId::from(row_key),
                launch_id: (row_key != launch_id).then(|| AgentSessionId::from(launch_id)),
                name: name.to_owned(),
                name_explicit: request.identity.name_explicit,
                launch: request.identity.params.clone(),
                run_id: request.run_id.clone(),
                prompt: match &request.action {
                    rimz::harness::launch::ExecAction::Launch { prompt, .. } => prompt.clone(),
                    rimz::harness::launch::ExecAction::Resume { .. }
                    | rimz::harness::launch::ExecAction::Pick { .. }
                    | rimz::harness::launch::ExecAction::Fork { .. } => None,
                },
            }))
        }
    }
}

/// The exact durable card an exec wrapper can attach before provider startup.
/// A fork abstains because its provider-assigned session id is not known yet.
fn exec_attach_target(
    request: &rimz::harness::launch::ExecRequest,
) -> Option<(AgentKind, AgentSessionId)> {
    match &request.action {
        rimz::harness::launch::ExecAction::Resume { session_id, .. } => Some((
            request.kind.clone(),
            AgentSessionId::from(session_id.as_str()),
        )),
        rimz::harness::launch::ExecAction::Launch { .. }
        | rimz::harness::launch::ExecAction::Pick { .. }
        | rimz::harness::launch::ExecAction::Fork { .. } => None,
    }
}

fn woken_session(
    request: &rimz::harness::launch::ExecRequest,
) -> Option<(AgentKind, AgentSessionId)> {
    let wake = request.hibernate_wake.as_ref()?;
    exec_attach_target(request).or_else(|| Some((request.kind.clone(), wake.session.clone()?)))
}

/// Whether a later swap of `launch` stood past `epoch`: the wrapper at
/// `epoch` no longer holds its agent, so a delayed write of its own must
/// leave the newer session's state alone.
fn later_swap_stood<'a>(
    agents: impl IntoIterator<Item = &'a rimz::agents::AgentState>,
    launch: &AgentSessionId,
    epoch: Option<u32>,
) -> bool {
    let epoch = epoch.unwrap_or(0);
    agents.into_iter().any(|agent| {
        agent.launch_id.as_ref() == Some(launch) && agent.epoch > epoch && agent.stands()
    })
}

/// The card a resumed wrapper wakes its queued head for, keyed by the
/// agent's launch so a record queued for the agent before a cross-kind molt
/// still matches.
fn resume_queue_card<'a>(
    target: &'a (AgentKind, AgentSessionId),
    name: Option<&'a str>,
    launch: Option<&'a AgentSessionId>,
) -> rimz::agents::AgentCardRef<'a> {
    rimz::agents::AgentCardRef::new(&target.0, &target.1, name).with_launch(launch)
}

fn record_own_run_pane(context: &RunExecContext, identity: Option<&LaunchIdentity>) {
    let Some(pane_id) = rimz::mux::ambient_pane_id() else {
        return;
    };
    // A delayed write after a newer swap stood would clear its hand-over and
    // take the run back from the session that now holds the agent.
    if let Some(identity) = identity
        && let Ok(agents) = context.store.audit_rows()
        && later_swap_stood(agents.iter(), identity.launch_id(), identity.launch.epoch)
    {
        return;
    }
    if let Err(err) =
        rimz::harness::run::record_pane(context.store.paths(), &context.run_id, pane_id.clone())
    {
        tracing::debug!(
            run_id = %context.run_id,
            pane = %pane_id,
            error = %err,
            "could not persist supervised run pane id",
        );
    }
}

fn record_provider_process(context: &RunExecContext, pid: u32) {
    let process_start = rimz::proc::process_start_token(pid);
    if let Err(err) = rimz::harness::run::record_provider_process(
        context.store.paths(),
        &context.run_id,
        pid,
        process_start,
    ) {
        tracing::debug!(
            run_id = %context.run_id,
            pid,
            error = %err,
            "could not persist supervised provider process identity",
        );
    }
}

fn repair_own_launch_winsize(workspace: &rimz::ResolvedWorkspace, diag: &rimz::diag::DiagSink) {
    let stdin = std::io::stdin();
    let Some(pane) = rimz::mux::ambient_pane_id() else {
        return;
    };
    if !stdin.is_terminal() {
        return;
    }
    let backend = rimz::mux::backend_for(pane.mux());
    match rimz::mux::winsize::repair_zero_winsize(
        backend.as_ref(),
        &pane,
        &workspace.session_name,
        stdin.as_fd(),
        Duration::from_secs(2),
    ) {
        WinsizeRepair::Sized => {}
        WinsizeRepair::Repaired { rows, cols } => {
            tracing::debug!(%pane, rows, cols, "repaired unsized provider tty");
            diag.emit(rimz::diag::record::DiagEvent::PaneWinsizeRepaired { pane, rows, cols });
        }
        WinsizeRepair::Unavailable(reason) => {
            tracing::debug!(%pane, %reason, "provider tty size repair unavailable");
        }
    }
}

fn record_own_launch_pane(
    invocation: &ExecInvocationContext<'_>,
    identity: &LaunchIdentity,
    system_prompt_digest: Option<&str>,
) -> Result<()> {
    let Some(pane_id) = rimz::mux::ambient_pane_id() else {
        return Ok(());
    };
    let workspace = invocation.workspace;
    match invocation.store().and_then(|store| {
        store.bind_agent_launch(
            identity,
            &workspace.session_name,
            &invocation.cwd,
            &pane_id,
            system_prompt_digest,
        )?;
        Ok(())
    }) {
        Ok(()) => {}
        // A swap's replacement whose bind was refused is not the agent; it
        // must not start beside the session that still holds it.
        Err(err) if identity.launch.epoch.is_some_and(|epoch| epoch > 0) => return Err(err),
        Err(err) => tracing::debug!(
            agent_name = %identity.name,
            pane = %pane_id,
            error = %err,
            "could not persist provisional agent pane id",
        ),
    }
    Ok(())
}

fn attach_own_launch_pane(invocation: &ExecInvocationContext<'_>, identity: &LaunchIdentity) {
    let Some(pane_id) = rimz::mux::ambient_pane_id() else {
        return;
    };
    let workspace = invocation.workspace;
    let attached = invocation.store().and_then(|store| {
        let projection = store.runtime_projection(rimz::RuntimeScope::Audit)?;
        let current = own_epoch_launch_row(
            projection.agents.iter(),
            &identity.kind,
            identity.launch_id(),
            identity.launch.epoch,
        )
        .context("resolving current agent row by launch id")?;
        store.attach_agent_pane(
            &current.kind,
            &current.agent_id,
            Some(identity.launch_id()),
            &current.login.clone().unwrap_or_default(),
            &workspace.session_name,
            &pane_id,
            rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                current.agent_id.as_str(),
            ),
            None,
            invocation.effective_isolation,
            Some(&rimz::agents::LaunchParams {
                epoch: identity.launch.epoch,
                ..rimz::agents::LaunchParams::default()
            }),
        )?;
        Ok(())
    });
    if let Err(err) = attached {
        tracing::debug!(
            agent_name = %identity.name,
            launch_id = %identity.launch_id(),
            pane = %pane_id,
            error = %err,
            "could not attach launch pane ownership to its wrapper",
        );
    }
}

fn record_own_resume_pane(
    invocation: &ExecInvocationContext<'_>,
    target: &(AgentKind, AgentSessionId),
    launch_id: Option<AgentSessionId>,
    runtime_owner: rimz::pane::RuntimeOwner,
    params: &rimz::agents::LaunchParams,
) -> bool {
    let isolation = params.isolation;
    let Some(pane_id) = rimz::mux::ambient_pane_id() else {
        return false;
    };
    let workspace = invocation.workspace;
    let Err(err) = invocation.store().and_then(|store| {
        store.attach_agent_pane(
            &target.0,
            &target.1,
            launch_id.as_ref(),
            &params.login.clone().unwrap_or_default(),
            &workspace.session_name,
            &pane_id,
            runtime_owner,
            isolation,
            invocation.effective_isolation,
            Some(params),
        )?;
        Ok(())
    }) else {
        return true;
    };
    if let Some(isolation) = isolation {
        let _ = writeln!(
            crate::cli::render::err(),
            "rimz: could not record isolation {isolation} for resumed {} {}: {err}",
            target.0,
            target.1,
        );
        return false;
    }
    tracing::debug!(
        kind = %target.0,
        agent_id = %target.1,
        pane = %pane_id,
        error = %err,
        "could not persist resumed agent pane attach",
    );
    false
}

fn record_launch_failed(invocation: &ExecInvocationContext<'_>, identity: &LaunchIdentity) {
    let workspace = invocation.workspace;
    if let Err(err) = invocation.store().and_then(|store| {
        store.fail_agent_launch(identity, &workspace.session_name, &invocation.cwd)?;
        Ok(())
    }) {
        tracing::debug!(
            agent_name = %identity.name,
            error = %err,
            "could not mark provisional agent launch failed",
        );
    }
}

/// End a resumed swap's session at the swap's epoch when its wrapper fails
/// after the attach that made the session the agent's holder.
fn end_attached_swap_session(
    invocation: &ExecInvocationContext<'_>,
    identity: &LaunchIdentity,
    kind: &AgentKind,
    session: &AgentSessionId,
) {
    let stamp = rimz::harness::launch::ExecIdentity {
        launch_id: Some(identity.launch_id().to_string()),
        params: rimz::agents::LaunchParams {
            epoch: identity.launch.epoch,
            ..rimz::agents::LaunchParams::default()
        },
        ..rimz::harness::launch::ExecIdentity::default()
    };
    append_agent_lifecycle_trace(
        invocation,
        &stamp,
        kind.clone(),
        session.clone(),
        rimz::agents::LifecycleSignal::Ended,
        AGENT_ENDED_EVENT,
        "failed swap end stamp",
    );
}

fn mark_launch_failed_if_provisional(
    invocation: &ExecInvocationContext<'_>,
    identity: Option<&LaunchIdentity>,
) -> bool {
    let Some(identity) = identity else {
        return false;
    };
    // A card the store cannot show is treated as still provisional.
    if !launch_card_provisional(invocation, identity).unwrap_or(true) {
        return false;
    }
    record_launch_failed(invocation, identity);
    true
}

/// Archive what a resume opened for `follow_up` was owed when its provider exits with
/// `status` before taking it, ahead of the end stamp, so no sweep reads the receiver ended
/// first and archives it with the ended-receiver reason, which tells the sender to resume the
/// same child again.
fn archive_failed_resume(
    invocation: &ExecInvocationContext<'_>,
    ended: &EndedSession,
    follow_up: &rimz::ids::MessageId,
    status: &std::process::ExitStatus,
) {
    let Ok(store) = invocation.store() else {
        return;
    };
    let what = status.code().map_or_else(
        || "was killed before it took the follow-up".to_owned(),
        |code| format!("exited with code {code} before it took the follow-up"),
    );
    if let Err(err) = rimz::message::deliver::archive_failed_resume(
        &store,
        &invocation.workspace.session_name,
        &ended.kind,
        &ended.agent_id,
        ended.name.as_deref(),
        follow_up,
        &what,
    ) {
        tracing::warn!(error = %err, "could not archive the failed resume's messages");
    }
}

/// Retire the deliveries of every ended session whose agent ended, and archive
/// the queue's debt to the agent `(kind, agent_id)` belongs to once it has
/// ended. A session its agent outlives keeps the agent's waits and messages.
fn settle_ended_agent(
    invocation: &ExecInvocationContext<'_>,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    name: Option<&str>,
) {
    let Ok(store) = invocation.store() else {
        return;
    };
    if let Err(err) = rimz::harness::schedule::arm::retire_ended_sessions(
        &invocation.workspace.project_root,
        || store.audit_rows().unwrap_or_default(),
    ) {
        tracing::warn!(error = %err, "could not retire the ended agent's deliveries");
    }
    if let Err(err) = rimz::message::deliver::archive_for_ended_agent(
        &store,
        &invocation.workspace.session_name,
        kind,
        agent_id,
        name,
    ) {
        tracing::warn!(error = %err, "could not archive the ended agent's messages");
    }
}

fn own_agent_pending_recovery(
    invocation: &ExecInvocationContext<'_>,
    request: &rimz::harness::launch::ExecRequest,
) -> bool {
    let Ok(Some(ended)) = resolve_own_agent_end_trace(invocation, request) else {
        return false;
    };
    invocation
        .store()
        .is_ok_and(|store| store.is_pending_recovery(&ended.kind, &ended.agent_id))
}

fn resolve_own_agent_end_trace(
    invocation: &ExecInvocationContext<'_>,
    request: &rimz::harness::launch::ExecRequest,
) -> Result<Option<EndedSession>> {
    let own_pane = rimz::mux::ambient_pane_id();
    let attach_target = exec_attach_target(request);
    if own_pane.is_none() && attach_target.is_none() {
        return Ok(None);
    }
    let store = invocation
        .store()
        .context("opening store for agent exit end stamp")?;
    let mut projection = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .context("reading audit projection for agent exit end stamp")?;
    if request.identity.launch_id.is_some() {
        rimz::store::agent_context::attach_rest_certificates(
            store.runtime_paths(),
            &mut projection.agents,
        );
    }
    Ok(exit_end_target(
        &projection.agents,
        own_pane.as_ref(),
        request,
    ))
}

/// The row the exiting wrapper ends: its launch's current row, ended or not,
/// else its resume target. A pane outlives its occupants, so the pane's own
/// ranking never names the row. A row bound to another pane means a
/// replacement already took over, and the superseded wrapper ends nothing.
fn exit_end_target(
    agents: &[rimz::agents::AgentState],
    own_pane: Option<&rimz::ids::PaneId>,
    request: &rimz::harness::launch::ExecRequest,
) -> Option<EndedSession> {
    // One launch can hold two live rows in two panes (an exact-id resume of a
    // cleared conversation), so the launch's live row on this pane wins first.
    let epoch = request.identity.params.epoch;
    let launch_row = request.identity.launch_id.as_deref().and_then(|launch_id| {
        let launch_id = AgentSessionId::from(launch_id);
        let live_here = agents.iter().filter(|agent| {
            agent.ended_at.is_none()
                && agent
                    .pane
                    .as_ref()
                    .is_some_and(|bound| Some(&bound.pane_id) == own_pane)
        });
        own_epoch_launch_row(live_here, &request.kind, &launch_id, epoch)
            .or_else(|| own_epoch_launch_row(agents.iter(), &request.kind, &launch_id, epoch))
    });
    if let Some(row) = launch_row {
        let bound_elsewhere = row
            .pane
            .as_ref()
            .is_some_and(|bound| Some(&bound.pane_id) != own_pane);
        if bound_elsewhere {
            return None;
        }
        if !row.agent_id.is_empty() {
            return Some(EndedSession {
                kind: row.kind.clone(),
                agent_id: row.agent_id.clone(),
                name: row.name.clone(),
                is_child_session: row.is_child_session(),
            });
        }
    }
    let attach_target = exec_attach_target(request);
    // A resumed pane owns the resumed session and can safely fall back to the
    // same argv identity used by its pre-start attach — unless the store now
    // binds that session to a different pane. A same-session `agents restart`
    // is a continuation: the replacement stamps its own pane binding
    // (`record_own_resume_pane`) before it spawns its provider, so a wrapper
    // that sees the session bound elsewhere has been superseded, and ending it
    // would mark a live agent dead and retire the rows it is still listening on.
    let (kind, session) = attach_target?;
    if session_bound_to_another_pane(agents, &kind, &session, own_pane) {
        return None;
    }
    let row = find_agent(agents, kind.as_str(), &session);
    Some(EndedSession {
        kind,
        agent_id: session,
        name: row.and_then(|agent| agent.name.clone()),
        is_child_session: row.is_some_and(rimz::agents::AgentState::is_child_session),
    })
}

/// The current row of `launch` among its rows at the wrapper's own epoch: a
/// wrapper ends, attaches and reads only the sessions of its own swap, never
/// the agent's session at another epoch (R-wrap-1).
fn own_epoch_launch_row<'a>(
    agents: impl Iterator<Item = &'a rimz::agents::AgentState> + Clone,
    kind: &AgentKind,
    launch: &AgentSessionId,
    epoch: Option<u32>,
) -> Option<&'a rimz::agents::AgentState> {
    let epoch = epoch.unwrap_or(0);
    rimz::address::launch_row(
        agents.filter(move |agent| agent.epoch == epoch),
        kind,
        launch,
    )
}

/// Whether `agents` binds `(kind, session)` to a pane that is not `own_pane`.
/// A wrapper with no ambient pane of its own cannot claim any binding as its
/// own, so any binding at all supersedes it.
fn session_bound_to_another_pane(
    agents: &[rimz::agents::AgentState],
    kind: &AgentKind,
    session: &AgentSessionId,
    own_pane: Option<&rimz::ids::PaneId>,
) -> bool {
    agents.iter().any(|agent| {
        &agent.kind == kind
            && &agent.agent_id == session
            && agent
                .pane
                .as_ref()
                .is_some_and(|bound| Some(&bound.pane_id) != own_pane)
    })
}

/// The continue a resumed session takes: one when the restart asked for it or the
/// session is its team's leader standing in for a board with no open stage; none when a stage
/// re-wake already stands in for it, under `--no-continue`, or for blank text.
fn resume_continue_text<'a>(
    request: &rimz::harness::launch::ExecRequest,
    wake: &rimz::harness::team_stage::ResumeWake,
    text: &'a str,
) -> Option<&'a str> {
    use rimz::harness::team_stage::ResumeWake;
    let owed = match wake {
        ResumeWake::Stage(_) => false,
        ResumeWake::Leader => true,
        ResumeWake::Nobody => request.continue_session,
    };
    continue_text(text).filter(|_| owed && !request.no_continue)
}

/// The configured continue text, trimmed; blank text sends no continue, so a restart reads it
/// as `--no-continue`.
pub(super) fn continue_text(text: &str) -> Option<&str> {
    Some(text.trim()).filter(|text| !text.is_empty())
}

/// The card's `last_prompt_at` as the store holds it now; `None` when the card cannot be read.
fn card_last_prompt_at(
    invocation: &ExecInvocationContext<'_>,
    target: &(AgentKind, AgentSessionId),
) -> Option<Option<jiff::Timestamp>> {
    let store = invocation.store().ok()?;
    let projection = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .inspect_err(|error| tracing::debug!(%error, "resume: cannot read the card's prompt stamp"))
        .ok()?;
    find_agent(&projection.agents, target.0.as_str(), &target.1).map(|agent| agent.last_prompt_at)
}

/// Settle the continue the resumed card is owed, before its provider spawns, and return the
/// arguments that hand it to the provider on its resume command line: empty when none is owed,
/// and when the continue is queued instead (`record_resume_continue`). A failed record warns
/// and hands the provider nothing, since text no record matches would read as the user's.
fn resume_continue_args(
    invocation: &ExecInvocationContext<'_>,
    request: &rimz::harness::launch::ExecRequest,
    target: &(AgentKind, AgentSessionId),
    wake: &rimz::harness::team_stage::ResumeWake,
    last_prompt_at: Option<Option<jiff::Timestamp>>,
) -> Vec<String> {
    let machine_config = crate::cli::machine_config();
    let Some(text) = resume_continue_text(request, wake, &machine_config.resume.auto_continue_text)
    else {
        return Vec::new();
    };
    let args = rimz::agents::find_definition(request.kind.as_str())
        .and_then(|definition| definition.spec().launch.resume_prompt_args(text));
    let leader = matches!(wake, rimz::harness::team_stage::ResumeWake::Leader);
    match record_resume_continue(
        invocation,
        target,
        text,
        last_prompt_at,
        leader,
        args.is_some(),
    ) {
        Ok(true) => args.unwrap_or_default(),
        Ok(false) => Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "could not record the resumed session's continue");
            Vec::new()
        }
    }
}

/// Record one system continue for the resumed card, and say whether it goes on the provider's
/// resume command line. It does when the kind's resume takes a prompt (`argv_slot`), the text
/// opens no slash command, and no model hold stands on the card (`CardStatus::held`, the hold
/// the ordered check reads): it is then recorded in flight with no pane write
/// (`Store::record_argv_prompt`). Otherwise it is queued for the card's next turn boundary,
/// where the queued-head delivery spawned after the provider sends it, typed with the command
/// keys a slash-led text needs and held while the model hold stands. `last_prompt_at` is the
/// card's prompt stamp read before the stamp: a card prompted since takes no continue, and a
/// queued continue is withdrawn once it is. A leader's continue
/// (`leader`) also yields to a `rimz teams resume` PROMPT queued for the card (a record with a
/// `team_return`), which a queued continue would otherwise join in one batch; other mail, due
/// now or held, leaves a queued continue beside that mail and lets one on the command line go
/// ahead of it.
fn record_resume_continue(
    invocation: &ExecInvocationContext<'_>,
    target: &(AgentKind, AgentSessionId),
    text: &str,
    last_prompt_at: Option<Option<jiff::Timestamp>>,
    leader: bool,
    argv_slot: bool,
) -> Result<bool> {
    let workspace = invocation.workspace;
    let store = invocation.store()?;
    let projection = store.runtime_projection(rimz::RuntimeScope::Audit)?;
    let agent = find_agent(&projection.agents, target.0.as_str(), &target.1)
        .context("resumed card is not in the store")?;
    if last_prompt_at.is_some_and(|copy| agent.last_prompt_at > copy) {
        tracing::debug!("resume: the card was prompted since its resume; no continue");
        return Ok(false);
    }
    if store.list_pending_messages()?.iter().any(|message| {
        message.sender == rimz::store::message::MessageSender::System
            && message.text == text
            && agent.card_ref().matches(message.card_ref())
    }) {
        tracing::debug!("resume: an earlier try's continue is still queued");
        return Ok(false);
    }
    if leader
        && store.list_messages()?.iter().any(|message| {
            !message.team_return.is_empty() && agent.card_ref().matches(message.card_ref())
        })
    {
        tracing::debug!("resume: the team resume prompt stands in for the leader's continue");
        return Ok(false);
    }
    let now = jiff::Timestamp::now();
    let on_argv = argv_slot && !rimz::store::message::opens_slash_command(text) && {
        // The model the delivery check reads: the card with its context sidecar attached.
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            workspace.workspace_id.clone(),
            projection.agents.clone(),
            now,
        )
        .with_agent_context(rimz::store::agent_context::read_all(store.runtime_paths()));
        let card = find_agent(&snapshot.agents, target.0.as_str(), &target.1).unwrap_or(agent);
        rimz::harness::CardStatus::new(&store)
            .held(&snapshot, card, now)
            .is_none()
    };
    let record = rimz::message::synthetic::SyntheticMessage {
        agent,
        text: text.to_owned(),
        sender: rimz::store::message::MessageSender::System,
        gate: rimz::store::message::DeliveryGate::Done,
        premises: last_prompt_at
            .filter(|_| !on_argv)
            .map(
                |last_prompt_at| rimz::store::message::Premise::NotPromptedSince { last_prompt_at },
            )
            .into_iter()
            .collect(),
    }
    .record(workspace);
    if on_argv {
        store.record_argv_prompt(&record, &workspace.session_name)?;
    } else {
        store.queue_message(&record, &workspace.session_name)?;
    }
    Ok(on_argv)
}

/// Re-wake a stamped resumed card when it owns its team's open stage, and say what wake it
/// is owed; a failed read is logged and owes none. `since` precedes the provider's start, so a
/// Stage notice it already took counts, and so does `last_prompt_at`, the card's prompt stamp
/// read then.
fn rewake_resumed(
    invocation: &ExecInvocationContext<'_>,
    target: &(AgentKind, AgentSessionId),
    mux: Option<rimz::ids::MuxName>,
    since: jiff::Timestamp,
    last_prompt_at: Option<Option<jiff::Timestamp>>,
) -> rimz::harness::team_stage::ResumeWake {
    use rimz::harness::team_stage::ResumeWake;
    let wake = invocation.store().and_then(|store| {
        Ok(rimz::harness::team_stage::rewake_resumed(
            invocation.workspace,
            &store,
            &target.0,
            &target.1,
            mux,
            jiff::Timestamp::now(),
            since,
            last_prompt_at,
        )?)
    });
    match wake {
        Ok(ResumeWake::Stage(receipt)) => {
            tracing::debug!(delivery = ?receipt.delivery, "resume: re-woke team stage owner");
            ResumeWake::Stage(receipt)
        }
        Ok(ResumeWake::Leader) => {
            tracing::debug!("resume: no team stage is open; the leader takes the continue");
            ResumeWake::Leader
        }
        Ok(ResumeWake::Nobody) => {
            tracing::debug!("resume: no team stage to re-wake");
            ResumeWake::Nobody
        }
        Err(err) => {
            tracing::warn!(
                kind = %target.0,
                agent_id = %target.1,
                error = %err,
                "could not re-wake the resumed team stage owner",
            );
            ResumeWake::Nobody
        }
    }
}

/// Append one wrapper-written lifecycle event, stamped with the launch and
/// epoch the wrapper runs under so a later swap's fold can fence it.
fn append_agent_lifecycle_trace(
    invocation: &ExecInvocationContext<'_>,
    identity: &rimz::harness::launch::ExecIdentity,
    kind: AgentKind,
    agent_id: AgentSessionId,
    signal: rimz::agents::LifecycleSignal,
    event_name: &'static str,
    label: &'static str,
) {
    let workspace = invocation.workspace;
    let appended = (|| -> Result<()> {
        let store = invocation
            .store()
            .context("opening store for agent lifecycle trace")?;
        let mut observation =
            rimz::agents::AgentLifecycleObservation::new(Some(agent_id.clone()), signal);
        observation.launch_id = identity.launch_id.as_deref().map(AgentSessionId::from);
        observation.launch.epoch = identity.params.epoch;
        let event = rimz::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            kind.as_str(),
            event_name,
            &observation,
        );
        store.append_event(&event)?;
        Ok(())
    })();
    if let Err(err) = appended {
        tracing::warn!(
            kind = %kind,
            agent_id = %agent_id,
            error = %err,
            "could not record {label}",
        );
    }
}

/// Whether the launch's card is still the provisional one, keyed by the launch
/// id under the launch name; `None` when the store cannot say.
fn launch_card_provisional(
    invocation: &ExecInvocationContext<'_>,
    identity: &LaunchIdentity,
) -> Option<bool> {
    if !identity.agent_id.is_provisional() {
        return Some(false);
    }
    match invocation.store().and_then(|store| {
        duty::run_card_evidence(&store, &identity.kind, &identity.agent_id, &identity.name)
    }) {
        Ok(provisional) => Some(provisional),
        Err(err) => {
            tracing::debug!(
                agent_name = %identity.name,
                error = %err,
                "could not inspect launch card",
            );
            None
        }
    }
}

fn picker_session_bound(
    invocation: &ExecInvocationContext<'_>,
    identity: &LaunchIdentity,
) -> Option<bool> {
    match invocation.store().and_then(|store| {
        let projection = store.runtime_projection(rimz::RuntimeScope::Audit)?;
        Ok(own_epoch_launch_row(
            projection.agents.iter(),
            &identity.kind,
            identity.launch_id(),
            identity.launch.epoch,
        )
        .is_some_and(|agent| agent.agent_id != identity.agent_id))
    }) {
        Ok(bound) => Some(bound),
        Err(err) => {
            tracing::debug!(
                agent_name = %identity.name,
                error = %err,
                "could not inspect picker session binding",
            );
            None
        }
    }
}

fn fail_run_if_child_exited_first(
    context: &RunExecContext,
    globals: &GlobalFlags,
    terminal_grace: Duration,
    own_pane: Option<&rimz::ids::PaneId>,
    child_exit_code: Option<i32>,
) {
    let step_refused = child_exit_code == Some(rimz::agents::capabilities::SESSION_STEP_REFUSED);
    if let Err(error) = rimz::hook_drain::drain_through(&context.store, 0, None, HOOK_DRAIN_WAIT) {
        tracing::debug!(%error, "could not drain terminal hooks before child-exit settlement");
    }
    if superseded(context, own_pane) {
        return;
    }
    if !step_refused
        && let Ok(record) = rimz::harness::run::load(context.store.paths(), &context.run_id)
        && record.lifecycle == rimz::store::run::RunLifecycle::Session
    {
        match rimz::harness::run::settle_session_exit(
            &context.store,
            &context.run_id,
            own_pane,
            || capture_own_failure_tail(&context.session_name, globals).map(|(_, tail)| tail),
        ) {
            Ok(Some(record)) => rimz::store::run::wake_run(context.store.runtime_paths(), &record),
            Ok(None) => wake_if_already_terminal(context, own_pane),
            Err(error) => tracing::debug!(run_id = %context.run_id, %error,
                "could not settle session run after provider exit"),
        }
        return;
    }
    let grace = if step_refused {
        Duration::ZERO
    } else {
        terminal_grace
    };
    if wait_for_terminal_run(context, grace) {
        if let Ok(record) = rimz::harness::run::load(context.store.paths(), &context.run_id)
            && record.status.is_terminal()
            && !own_pane.is_some_and(|pane| record.superseded_in(pane))
        {
            if record.status != rimz::store::run::RunStatus::Completed
                && record.failure_tail.is_none()
            {
                // The provider exited independently; self-close must not race the waiter's capture.
                record_own_run_failure_tail(context, globals, own_pane);
            }
            wake_settled_run(context, &record);
        }
        return;
    }
    // A restart may have stamped the run during the grace wait; the locked
    // write below rechecks the same rule.
    if superseded(context, own_pane) {
        return;
    }
    record_own_run_failure_tail(context, globals, own_pane);
    // No reason: the evidence is the pane tail, which the waiter still
    // captures when the read above found none.
    if !fail_run_if_owned(context, own_pane, "") {
        wake_if_already_terminal(context, own_pane);
    }
}

fn wake_if_already_terminal(context: &RunExecContext, own_pane: Option<&rimz::ids::PaneId>) {
    if let Ok(record) = rimz::harness::run::load(context.store.paths(), &context.run_id)
        && record.status.is_terminal()
        && !own_pane.is_some_and(|pane| record.superseded_in(pane))
    {
        wake_settled_run(context, &record);
    }
}

fn wake_settled_run(context: &RunExecContext, record: &rimz::store::run::RunRecord) {
    rimz::store::run::wake_run(context.store.runtime_paths(), record);
    rimz::harness::run::wake_workflow(context.store.paths(), record);
}

fn fail_run_if_owned(
    context: &RunExecContext,
    own_pane: Option<&rimz::ids::PaneId>,
    reason: &str,
) -> bool {
    match rimz::harness::run::fail_if_owned(
        context.store.paths(),
        context.store.runtime_paths(),
        &context.run_id,
        own_pane,
        reason,
    ) {
        Ok(Some(record)) => {
            rimz::store::run::wake_run(context.store.runtime_paths(), &record);
            true
        }
        Ok(None) => false,
        Err(err) => {
            tracing::debug!(
                run_id = %context.run_id,
                error = %err,
                "could not mark supervised run failed",
            );
            false
        }
    }
}

fn capture_own_failure_tail(
    session_name: &str,
    globals: &GlobalFlags,
) -> Option<(rimz::ids::PaneId, String)> {
    let mux = rimz::mux::auto_detect_backend(globals.mux).ok()?;
    let own = own_pane_id(mux)?;
    let backend = rimz::mux::backend_for(mux);
    supervised::pane::capture_failure_tail(backend.as_ref(), &own, session_name)
        .map(|tail| (own, tail))
}

fn record_own_run_failure_tail(
    context: &RunExecContext,
    globals: &GlobalFlags,
    own_pane: Option<&rimz::ids::PaneId>,
) {
    let Some((own, tail)) = capture_own_failure_tail(&context.session_name, globals) else {
        return;
    };
    if let Err(err) = rimz::harness::run::record_failure_tail(
        context.store.paths(),
        &context.run_id,
        own_pane,
        &tail,
    ) {
        tracing::debug!(
            run_id = %context.run_id,
            pane = %own,
            error = %err,
            "could not record supervised run failure pane tail",
        );
    }
}

fn wait_for_terminal_run(context: &RunExecContext, cap: Duration) -> bool {
    let deadline = Instant::now() + cap;
    loop {
        if context.is_terminal() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(CHILD_WAIT_POLL);
    }
}

fn subagent_parent_watchdog(
    request: &rimz::harness::launch::ExecRequest,
    run_context: Option<&RunExecContext>,
    launch_identity: Option<&LaunchIdentity>,
) -> Option<rimz::harness::parent_watch::WatchdogSeed> {
    if !request.subagent {
        return None;
    }
    let Some(context) = run_context else {
        tracing::debug!("subagent parent watchdog has no supervised run context");
        return None;
    };
    let Some(identity) = launch_identity else {
        tracing::debug!("subagent parent watchdog has no launch identity");
        return None;
    };
    let paths = context.store.paths();
    let cursor = duty::parent_cursor(paths).unwrap_or_else(|error| {
        tracing::debug!(%error, "could not capture parent watchdog cursor");
        rimz::store::event_log::LogExtent {
            generation: 0,
            offset: 0,
        }
    });
    let child_pane = rimz::mux::ambient_pane_id();
    let seed = match context.store.runtime_projection(rimz::RuntimeScope::Audit) {
        Ok(projection) => rimz::harness::parent_watch::seed(
            &projection.agents,
            identity.kind.clone(),
            identity.launch_id().clone(),
            child_pane.clone(),
            context.session_name.clone(),
            cursor,
        ),
        Err(error) => {
            tracing::debug!(%error, "could not seed parent watchdog projection");
            None
        }
    };
    Some(
        seed.unwrap_or_else(|| rimz::harness::parent_watch::WatchdogSeed {
            child_kind: identity.kind.clone(),
            child_launch_id: identity.launch_id().clone(),
            parent_kind: identity.kind.clone(),
            parent_refs: Vec::new(),
            members: Default::default(),
            parent_pane: None,
            child_pane,
            session_name: context.session_name.clone(),
            cursor,
        }),
    )
}

fn reset_cleanup_signal_flag() {
    cleanup_signal_flag().store(false, Ordering::SeqCst);
}

fn cleanup_signal_received() -> bool {
    cleanup_signal_flag().load(Ordering::SeqCst)
}

fn cleanup_signal_flag() -> &'static Arc<AtomicBool> {
    CLEANUP_SIGNAL_RECEIVED.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

fn interrupt_signal_flag() -> &'static Arc<AtomicBool> {
    INTERRUPT_SIGNAL_RECEIVED.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

#[cfg(unix)]
fn install_cleanup_signal_handlers() -> Result<()> {
    use signal_hook::consts::signal::{SIGHUP, SIGTERM};

    for signal in [SIGHUP, SIGTERM] {
        signal_hook::flag::register(signal, cleanup_signal_flag().clone())?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_cleanup_signal_handlers() -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn install_interrupt_signal_handler() -> Result<()> {
    use signal_hook::consts::signal::SIGINT;

    // Registering a handler keeps the wrapper alive when the agent handles
    // Ctrl-C, so the wrapper can record the exit trace and drop to a shell.
    signal_hook::flag::register(SIGINT, interrupt_signal_flag().clone())?;
    Ok(())
}

#[cfg(not(unix))]
fn install_interrupt_signal_handler() -> Result<()> {
    Ok(())
}

fn session_accepts_agent_close(globals: &GlobalFlags, session_name: &str) -> bool {
    let Ok(mux) = rimz::mux::auto_detect_backend(globals.mux) else {
        return false;
    };
    let backend = rimz::mux::backend_for(mux);
    backend.session_accepts_agent_close(session_name)
}

pub(super) fn close_own_pane(globals: &GlobalFlags, session_name: &str) {
    let Ok(mux) = rimz::mux::auto_detect_backend(globals.mux) else {
        return;
    };
    let Some(own) = own_pane_id(mux) else {
        return;
    };
    let wake = (|| -> Result<()> {
        if let Some(room) = rimz::room::session::workspace_record_for_session(session_name)? {
            let paths = rimz::StatePaths::for_workspace(room.workspace_id)?;
            rimz::harness::hibernate::withdraw_pane_for_close(&paths, &own)?;
        }
        Ok(())
    })();
    if let Err(error) = wake {
        tracing::warn!(%error, pane = %own, "could not wake provider before closing pane");
    }
    let backend = rimz::mux::backend_for(mux);
    if let Err(err) = backend.close_pane(session_name, &own) {
        tracing::debug!(
            pane = %own,
            error = %err,
            "supervised run wrapper could not close its pane",
        );
    }
}

#[cfg(unix)]
fn exec_card_handle(identity: &rimz::harness::launch::ExecIdentity) -> Option<String> {
    rimz::agents::pane_title::card_handle(
        identity.params.role.as_deref(),
        identity.name.as_deref(),
        identity.name_explicit,
        identity.params.profile.as_deref(),
    )
}

/// Append the double terminal-mode reset around leaving the alternate screen so
/// DEC private modes and the kitty keyboard stack are cleared on both screens.
#[cfg(unix)]
fn push_hold_terminal_mode_reset(buf: &mut Vec<u8>) {
    let reset = rimz::remote::tty::EMULATOR_RESET.as_bytes();
    buf.extend_from_slice(reset);
    buf.extend_from_slice(b"\x1b[?1007l");
    buf.extend_from_slice(b"\x1b[?1049l");
    buf.extend_from_slice(reset);
    buf.extend_from_slice(b"\x1b[?1007l");
}

#[cfg(unix)]
fn stdout_winsize() -> Option<(u16, u16)> {
    rustix::termios::tcgetwinsize(std::io::stdout())
        .ok()
        .map(|ws| (ws.ws_col, ws.ws_row))
}

#[cfg(unix)]
fn rest_in_hold(
    mut request: rimz::harness::launch::HibernateHoldRequest,
    control_sock_fd: Option<i32>,
    wake: bool,
    globals: &GlobalFlags,
) -> Result<()> {
    use std::os::unix::net::UnixStream;

    let paths = rimz::StatePaths::for_project_root(&request.project_root)?;
    let runtime = rimz::RuntimePaths::for_state(&paths)?;
    let own_pane =
        rimz::mux::ambient_pane_id().context("hibernation hold requires an ambient mux pane id")?;
    let mut control_sock = match control_sock_fd {
        Some(fd) => {
            supervisor::ControlSocket::handover(fd, runtime.wrapper_control_socket_path(&own_pane))
                .or_else(|_| supervisor::ControlSocket::bind(&runtime, &own_pane))?
        }
        None => supervisor::ControlSocket::bind(&runtime, &own_pane)?,
    };
    let mut unrecorded = None;
    let mut ordered = false;
    if request.attach_on_start && !wake {
        ordered = has_untried_order(&request);
        match attach_and_record_hibernating(&paths, &runtime, &own_pane, &mut request) {
            Ok(entry) => unrecorded = entry,
            Err(error) => {
                let _ = writeln!(crate::cli::render::err(), "rimz: {error:#}");
                drop(control_sock);
                close_own_pane(globals, &request.session_name);
                return Ok(());
            }
        }
    }

    // Register signal and resize pipes before reading size and entering the
    // alternate screen so setup failures never leave the screen altered and
    // startup resizes are buffered immediately.
    let (sig_rx, sig_tx) = UnixStream::pair().context("creating hold signal pipe")?;
    sig_rx.set_nonblocking(true)?;
    sig_tx.set_nonblocking(true)?;
    signal_hook::low_level::pipe::register(
        signal_hook::consts::signal::SIGHUP,
        sig_tx.try_clone().context("cloning hold signal pipe")?,
    )
    .context("registering hold SIGHUP handler")?;
    signal_hook::low_level::pipe::register(signal_hook::consts::signal::SIGTERM, sig_tx)
        .context("registering hold SIGTERM handler")?;

    let (winch_rx, winch_tx) = UnixStream::pair().context("creating hold resize signal pipe")?;
    winch_rx.set_nonblocking(true)?;
    winch_tx.set_nonblocking(true)?;
    signal_hook::low_level::pipe::register(signal_hook::consts::signal::SIGWINCH, winch_tx)
        .context("registering hold SIGWINCH handler")?;
    rimz::child_process::CleanupSignalMask::unblock()?;
    if wake {
        let (automatic, restart) = rimz::harness::hibernate::requested_wake(&runtime, &own_pane);
        request.restart = ordered_wake(restart, request.restart.take());
        let Err(error) =
            exec_woken_agent(&request, &runtime, &mut control_sock, automatic, globals);
        unrecorded = record_failed_wake(&paths, &runtime, &own_pane, &mut request, &error);
    }

    struct AltScreenGuard {
        active: bool,
    }
    impl Drop for AltScreenGuard {
        fn drop(&mut self) {
            if self.active {
                let _ = hold_screen::write_hold_close(&mut std::io::stdout().lock());
            }
        }
    }

    let theme = hold_screen::HoldTheme::load(request.kind.as_str());
    let stdout_tty = std::io::stdout().is_terminal();
    let mut last_size = stdout_tty.then(stdout_winsize).flatten().unwrap_or((0, 0));
    let mut state =
        hold_screen::HoldState::from_request(&request, &own_pane, jiff::Timestamp::now());
    let mut last_age = state.hibernated_age.clone();
    let mut last_next_try = state.next_try.clone();
    if stdout_tty {
        let _ =
            hold_screen::write_hold_start(&mut std::io::stdout().lock(), last_size, &state, &theme);
    }
    let mut alt_screen = AltScreenGuard { active: stdout_tty };

    loop {
        let stdin = std::io::stdin();
        let tty = stdin.is_terminal().then(|| stdin.as_fd());
        let exit = if std::mem::take(&mut ordered) {
            supervisor::HoldExit::Resume
        } else {
            supervisor::hold_loop_with(
                &paths,
                &runtime,
                &own_pane,
                &request.kind,
                &request.agent_id,
                control_sock.socket(),
                tty,
                sig_rx.as_fd(),
                Some(winch_rx.as_fd()),
                Duration::from_secs(1),
                &mut unrecorded,
                &mut |resized, entry| {
                    if !stdout_tty {
                        return;
                    }
                    let size = stdout_winsize().unwrap_or((0, 0));
                    let age = request
                        .since
                        .map(|ts| rimz::theme::fmt::age_short(ts, jiff::Timestamp::now()));
                    let next_try = crate::cli::render::minutes_until(
                        entry
                            .map_or(request.wake_retry, |entry| entry.wake_retry)
                            .map(|retry| retry.next_at),
                        jiff::Timestamp::now(),
                    );
                    let size_changed = size != last_size;
                    let text_changed = age != last_age || next_try != last_next_try;
                    last_size = size;
                    last_age = age.clone();
                    last_next_try = next_try.clone();
                    if (resized || size_changed || text_changed) && size.0 > 0 && size.1 > 0 {
                        state.hibernated_age = age;
                        state.next_try = next_try;
                        let _ = hold_screen::write_rest_frame(
                            &mut std::io::stdout().lock(),
                            size,
                            &state,
                            &theme,
                        );
                    }
                },
            )?
        };
        match exit {
            supervisor::HoldExit::Close => {
                drop(alt_screen);
                rimz::harness::hibernate::clear_pane_closing(&paths, &own_pane);
                drop(control_sock);
                settle_closed_hibernate_hold(&request, &own_pane, globals);
                return Ok(());
            }
            supervisor::HoldExit::Resume => {
                let wake_size = stdout_tty
                    .then(stdout_winsize)
                    .flatten()
                    .unwrap_or(last_size);
                // The waking hand-off leaves the alternate screen and restores
                // the cursor itself; disarm so a failure before re-entry does
                // not emit a second leave sequence.
                alt_screen.active = false;
                if stdout_tty {
                    let _ = hold_screen::write_waking_frame(
                        &mut std::io::stdout().lock(),
                        wake_size,
                        &state,
                        &theme,
                    );
                }
                let Err(error) = supervisor::reexec_hibernate_hold(
                    &runtime,
                    &request,
                    Some(&mut control_sock),
                    true,
                );
                unrecorded = record_failed_wake(&paths, &runtime, &own_pane, &mut request, &error);
                state = hold_screen::HoldState::from_request(
                    &request,
                    &own_pane,
                    jiff::Timestamp::now(),
                );
                last_age = state.hibernated_age.clone();
                last_next_try = state.next_try.clone();
                last_size = stdout_tty.then(stdout_winsize).flatten().unwrap_or((0, 0));
                if stdout_tty {
                    let _ = hold_screen::write_reenter_rest_frame(
                        &mut std::io::stdout().lock(),
                        last_size,
                        &state,
                        &theme,
                    );
                    alt_screen.active = true;
                }
            }
        }
    }
}

#[cfg(unix)]
fn record_failed_wake(
    paths: &rimz::StatePaths,
    runtime: &rimz::RuntimePaths,
    own_pane: &rimz::ids::PaneId,
    request: &mut rimz::harness::launch::HibernateHoldRequest,
    error: &anyhow::Error,
) -> Option<rimz::store::hibernate::Entry> {
    let (_, ordered) = rimz::harness::hibernate::requested_wake(runtime, own_pane);
    request.restart = ordered_wake(ordered, request.restart.take());
    rimz::harness::hibernate::refuse_wake(
        request,
        refusal::bounded(&format!("{error:#}")),
        jiff::Timestamp::now(),
    );
    record_hibernating_entry(paths, runtime, own_pane, request)
}

#[cfg(unix)]
fn record_hibernating_entry(
    paths: &rimz::StatePaths,
    runtime: &rimz::RuntimePaths,
    own_pane: &rimz::ids::PaneId,
    request: &mut rimz::harness::launch::HibernateHoldRequest,
) -> Option<rimz::store::hibernate::Entry> {
    rimz::harness::hibernate::clear_pane_closing(paths, own_pane);
    let mut entry = resting_entry(own_pane, request);
    let recorded = rimz::harness::hibernate::record_rest(paths, runtime, &mut entry);
    request.restart = entry.restart.clone();
    let error = recorded.err()?;
    tracing::warn!(%error, "could not record the hibernating agent; its hold keeps trying");
    Some(entry)
}

#[cfg(unix)]
fn has_untried_order(request: &rimz::harness::launch::HibernateHoldRequest) -> bool {
    request.restart.as_ref().is_some_and(|order| !order.tried)
}

#[cfg(unix)]
fn resting_entry(
    own_pane: &rimz::ids::PaneId,
    request: &rimz::harness::launch::HibernateHoldRequest,
) -> rimz::store::hibernate::Entry {
    let pid = std::process::id();
    rimz::store::hibernate::Entry {
        kind: request.kind.clone(),
        agent_id: request.agent_id.clone(),
        pane_id: own_pane.clone(),
        since: request.since.unwrap_or_else(jiff::Timestamp::now),
        wake_error: request.wake_error.clone(),
        wake_retry: request.wake_retry,
        restart: request.restart.clone(),
        reclaimed_bytes: request.reclaimed_bytes,
        stage: rimz::store::hibernate::Stage::Hibernating,
        wrapper_pid: Some(pid),
        wrapper_start: rimz::proc::process_start_token(pid),
    }
}

#[cfg(unix)]
fn attach_and_record_hibernating(
    paths: &rimz::StatePaths,
    runtime: &rimz::RuntimePaths,
    own_pane: &rimz::ids::PaneId,
    request: &mut rimz::harness::launch::HibernateHoldRequest,
) -> Result<Option<rimz::store::hibernate::Entry>> {
    let unrecorded = if has_untried_order(request) {
        rimz::harness::hibernate::record_hold_wake(
            paths,
            runtime,
            &resting_entry(own_pane, request),
            rimz::harness::hibernate::WakeCause::Restart,
            None,
        );
        None
    } else {
        record_hibernating_entry(paths, runtime, own_pane, request)
    };
    if let Some(store) = rimz::Store::open_existing(paths.clone(), runtime.clone()) {
        let login = store
            .audit_rows()
            .ok()
            .and_then(|rows| {
                rows.find(&request.kind, &request.agent_id)
                    .and_then(|row| row.login.clone())
            })
            .unwrap_or_default();
        let owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            request.agent_id.as_str(),
        );
        match store.attach_agent_pane(
            &request.kind,
            &request.agent_id,
            request.launch_id.as_ref(),
            &login,
            &request.session_name,
            own_pane,
            owner,
            None,
            None,
            Some(&rimz::agents::LaunchParams {
                epoch: request.epoch,
                ..rimz::agents::LaunchParams::default()
            }),
        ) {
            Ok(()) => {
                rimz::harness::hibernate::take_over_rest(
                    paths,
                    &request.kind,
                    &request.agent_id,
                    own_pane,
                );
                if let Some(run) = request
                    .restart
                    .as_ref()
                    .and_then(|order| order.run.as_ref())
                    && let Err(error) =
                        rimz::harness::run::hand_over(paths, run, Some(own_pane.clone()))
                {
                    tracing::warn!(%run, %error, "could not hold the sleeping agent's run open");
                }
            }
            Err(error @ rimz::store::StoreErr::AgentLaunchIdentity(_)) => {
                withdraw_pane_entry(paths, &request.kind, &request.agent_id, own_pane);
                rimz::harness::hibernate::clear_wake_pending(runtime, own_pane);
                return Err(error.into());
            }
            Err(error) => {
                tracing::debug!(%error, "could not attach wrapper ownership on hibernation hold start");
            }
        }
    }
    Ok(unrecorded)
}

#[cfg(unix)]
fn exec_woken_agent(
    request: &rimz::harness::launch::HibernateHoldRequest,
    runtime: &rimz::RuntimePaths,
    control_sock: &mut supervisor::ControlSocket,
    automatic: bool,
    globals: &GlobalFlags,
) -> Result<std::convert::Infallible> {
    use std::os::unix::process::CommandExt as _;

    let workspace =
        WorkspaceResolver::resolve_participant(&request.project_root, globals.root.clone())
            .context("resolving workspace for wake resume")?;
    let store = require_existing_store(&workspace)?;
    let audit = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .context("reading agent state for wake resume")?;
    let agent = find_agent(&audit.agents, request.kind.as_str(), &request.agent_id)
        .context("hibernating agent session is no longer in the store")?;
    if agent.ended_at.is_some() {
        bail!("hibernating agent session has already ended");
    }
    let built = rimz::launcher::relaunch::build_relaunch(
        &workspace,
        &store,
        agent,
        &audit.agents,
        &crate::cli::machine_config(),
        &rimz::launcher::relaunch::RelaunchOptions::from(request.restart.as_ref()),
    )?;
    if let Some(warning) = built.warning {
        let _ = writeln!(crate::cli::render::err(), "{warning}");
    }
    let mut exec_request = built.request;
    if let Some(fresh) = &built.fresh {
        let _ = writeln!(
            crate::cli::render::err(),
            "rimz: {} starts a fresh session: {}",
            request.handle.as_deref().unwrap_or(request.kind.as_str()),
            fresh.reason
        );
        if let Err(error) = rimz::harness::schedule::arm::release_replaced_session(
            &workspace.project_root,
            &agent.kind,
            &agent.agent_id,
            true,
        ) {
            tracing::warn!(%error, "could not retire the replaced conversation's attention");
        }
    }
    if let Some(order) = &request.restart
        && let Some(run) = take_restarted_run(
            &workspace,
            &store,
            order,
            built.fresh.as_ref().map(|fresh| fresh.reason),
        )
    {
        exec_request = rimz::launcher::swap::with_run(exec_request, &run);
    }
    let session = built.fresh.as_ref().and_then(|_| {
        if agent.agent_id.is_provisional() {
            exec_request
                .identity
                .row_key
                .as_deref()
                .map(AgentSessionId::from)
        } else {
            Some(agent.agent_id.clone())
        }
    });
    exec_request.worktree_path = if agent.checkout.is_some() {
        Some(built.cwd.clone())
    } else {
        request.entered_worktree.clone()
    };
    exec_request.close_pane_on_exit = request.close_pane_on_exit;
    exec_request.hibernate_wake = Some(rimz::harness::launch::HibernateWakeContext {
        since: request.since.unwrap_or_else(jiff::Timestamp::now),
        reclaimed_bytes: request.reclaimed_bytes,
        entered_worktree: request.entered_worktree.clone(),
        close_pane_on_exit: request.close_pane_on_exit,
        wake_retry: request.wake_retry,
        restart: request.restart.clone(),
        session,
        automatic,
    });
    let binary = rimz::reload::wake_reexec_target(&request.workspace_id);
    let error = match rimz::harness::launch::exec_argv(&binary, runtime, &exec_request) {
        Ok(argv) => {
            control_sock.defuse_unlink();
            let error = Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(&built.cwd)
                .exec();
            control_sock.cancel_handoff();
            anyhow::Error::new(error).context(format!("re-execing resumed {}", request.kind))
        }
        Err(error) => anyhow::Error::new(error).context("encoding resumed exec request"),
    };
    if let Some(fresh) = &built.fresh
        && let Ok(identity) = fresh.batch.single_identity()
        && let Err(error) = store.abort_agent_swap(identity, fresh.batch.scope())
    {
        tracing::debug!(%error, "could not release the fresh session's reservation");
    }
    Err(error)
}

#[cfg(unix)]
fn take_restarted_run(
    workspace: &rimz::ResolvedWorkspace,
    store: &rimz::Store,
    order: &rimz::agents::state::RestartOrder,
    fresh_reason: Option<&str>,
) -> Option<rimz::store::run::RunRecord> {
    let run = rimz::harness::run::load(store.paths(), order.run.as_ref()?)
        .inspect_err(|error| tracing::warn!(%error, "could not read the restarted agent's run"))
        .ok()
        .filter(|run| !run.status.is_terminal())?;
    let Some(failure) = abandoned_run(order, fresh_reason) else {
        return Some(run);
    };
    fail_sleeping_run(workspace, store, &run.run_id, &failure);
    None
}

#[cfg(unix)]
fn abandoned_run(
    order: &rimz::agents::state::RestartOrder,
    fresh_reason: Option<&str>,
) -> Option<String> {
    fresh_reason
        .map(|reason| format!("restarted fresh ({reason}); its session did not resume"))
        .or_else(|| order.abandons_run.clone())
}

#[cfg(unix)]
fn fail_sleeping_run(
    workspace: &rimz::ResolvedWorkspace,
    store: &rimz::Store,
    run: &rimz::RunId,
    failure: &str,
) {
    match rimz::harness::run::fail_if_nonterminal(
        store.paths(),
        store.runtime_paths(),
        run,
        failure,
    ) {
        Ok(Some(record)) => {
            rimz::store::run::wake_run(store.runtime_paths(), &record);
            if let Err(error) =
                super::subagent_report::report_settled_child(workspace, store, &record)
            {
                tracing::warn!(%run, %error, "could not report the failed run to its parent");
            }
        }
        Ok(None) => {}
        Err(error) => {
            let _ = writeln!(
                crate::cli::render::err(),
                "warning: the child's open run was not failed: {error:#}"
            );
        }
    }
}

/// Withdraw the hibernation entry of `kind`/`agent_id` only while it stands for `pane`: a
/// replacement pane that carries the session on may hold an entry of its own.
#[cfg(unix)]
fn withdraw_pane_entry(
    paths: &rimz::StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    pane: &rimz::ids::PaneId,
) {
    if rimz::store::hibernate::read(paths)
        .iter()
        .any(|entry| entry.kind == *kind && entry.agent_id == *agent_id && entry.pane_id == *pane)
    {
        let _ = rimz::store::hibernate::withdraw(paths, kind, agent_id);
    }
}

#[cfg(unix)]
fn settle_closed_hibernate_hold(
    request: &rimz::harness::launch::HibernateHoldRequest,
    own_pane: &rimz::ids::PaneId,
    globals: &GlobalFlags,
) {
    let Ok(workspace) =
        WorkspaceResolver::resolve_participant(&request.project_root, globals.root.clone())
    else {
        return;
    };
    let cwd = request
        .cwd
        .clone()
        .unwrap_or_else(|| workspace.worktree_root.clone());
    let invocation = ExecInvocationContext::new(&workspace, cwd);
    let Ok(store) = invocation.store() else {
        return;
    };
    rimz::harness::hibernate::clear_wake_pending(store.runtime_paths(), own_pane);
    let Ok(audit) = store.runtime_projection(rimz::RuntimeScope::Audit) else {
        return;
    };
    let superseded = session_bound_to_another_pane(
        &audit.agents,
        &request.kind,
        &request.agent_id,
        Some(own_pane),
    );
    if !superseded
        && !close_is_deliberate(
            true,
            || session_accepts_agent_close(globals, &request.session_name),
            || store.is_pending_recovery(&request.kind, &request.agent_id),
        )
    {
        return;
    }
    withdraw_pane_entry(store.paths(), &request.kind, &request.agent_id, own_pane);
    if superseded {
        return;
    }
    if let Some(run) = request
        .restart
        .as_ref()
        .and_then(|order| order.run.as_ref())
    {
        fail_sleeping_run(
            &workspace,
            &store,
            run,
            "its pane closed while the agent was asleep after a refused restart",
        );
    }
    let identity = rimz::harness::launch::ExecIdentity {
        launch_id: request.launch_id.as_ref().map(ToString::to_string),
        name: request.name.clone(),
        params: rimz::agents::LaunchParams {
            epoch: request.epoch,
            ..rimz::agents::LaunchParams::default()
        },
        ..rimz::harness::launch::ExecIdentity::default()
    };
    finish_session_end(
        &invocation,
        globals,
        SessionEndTail {
            identity: &identity,
            stamp_target: Some((
                &request.kind,
                &request.agent_id,
                "hibernation hold close end stamp",
            )),
            settle_target: Some((&request.kind, &request.agent_id, request.name.as_deref())),
            worktree: request.entered_worktree.as_deref(),
            keep_dirty: false,
            force_remove: true,
        },
        || {},
    );
}

/// Whether a woken provider's unsuccessful exit failed its resume: the provider never reported
/// after the wrapper's resume stamp, which lands just before the spawn. A kind that reports its
/// start on resume (`resumed_provider_unreported`) failed whenever the stamp still stands; any
/// other kind may report nothing until a prompt, so only its exit inside `CARD_EVIDENCE_WINDOW`
/// of the stamp counts.
#[cfg(unix)]
fn resume_failed(agent: Option<&rimz::agents::AgentState>, now: jiff::Timestamp) -> bool {
    agent.is_none_or(|agent| {
        agent.resumed_at.is_some_and(|resumed_at| {
            agent.resumed_provider_unreported()
                || now.duration_since(resumed_at).unsigned_abs()
                    <= rimz::harness::run::CARD_EVIDENCE_WINDOW
        })
    })
}

#[cfg(unix)]
fn carries_an_older_order(
    request: &rimz::harness::launch::ExecRequest,
    standing: Option<&rimz::agents::state::RestartOrder>,
) -> bool {
    let Some(wake) = &request.hibernate_wake else {
        return false;
    };
    let carried = wake.restart.as_ref().map(|order| order.ordered_at);
    standing.is_some_and(|order| !order.tried && Some(order.ordered_at) != carried)
}

#[cfg(unix)]
fn ordered_wake(
    requested: Option<rimz::agents::state::RestartOrder>,
    carried: Option<rimz::agents::state::RestartOrder>,
) -> Option<rimz::agents::state::RestartOrder> {
    requested
        .or(carried)
        .map(|order| rimz::agents::state::RestartOrder {
            tried: true,
            ..order
        })
}

#[cfg(unix)]
fn woken_hold_request(
    request: &rimz::harness::launch::ExecRequest,
    invocation: &ExecInvocationContext<'_>,
) -> Option<rimz::harness::launch::HibernateHoldRequest> {
    let ctx = request.hibernate_wake.as_ref()?;
    let (kind, agent_id) = woken_session(request)?;
    let identity = &request.identity;
    Some(rimz::harness::launch::HibernateHoldRequest {
        workspace_id: invocation.workspace.workspace_id.clone(),
        session_name: invocation.workspace.session_name.clone(),
        project_root: invocation.workspace.project_root.clone(),
        kind,
        agent_id,
        launch_id: identity.launch_id.as_deref().map(AgentSessionId::from),
        name: identity.name.clone(),
        handle: exec_card_handle(identity),
        epoch: identity.params.epoch,
        cwd: Some(invocation.cwd.clone()),
        entered_worktree: ctx.entered_worktree.clone(),
        close_pane_on_exit: ctx.close_pane_on_exit,
        attach_on_start: true,
        wake_error: None,
        wake_retry: ctx.wake_retry,
        restart: ctx.restart.clone(),
        since: Some(ctx.since),
        reclaimed_bytes: ctx.reclaimed_bytes,
    })
}

#[cfg(unix)]
fn hold_after_refused_resume(
    request: &rimz::harness::launch::ExecRequest,
    invocation: &ExecInvocationContext<'_>,
    terminal: &ProviderTerminal,
    status: &ExitStatus,
    globals: &GlobalFlags,
) -> Option<rimz::harness::launch::HibernateHoldRequest> {
    let mut hold = woken_hold_request(request, invocation)?;
    let store = invocation.store().ok()?;
    let _ = rimz::hook_drain::drain_through(&store, 0, None, HOOK_DRAIN_WAIT);
    let audit = store.runtime_projection(rimz::RuntimeScope::Audit).ok()?;
    let refused = if exec_attach_target(request).is_some() {
        resume_failed(
            find_agent(&audit.agents, hold.kind.as_str(), &hold.agent_id),
            jiff::Timestamp::now(),
        )
    } else {
        launch_card_provisional(invocation, &exec_launch_identity(request).ok()??).unwrap_or(true)
    };
    if !refused {
        return None;
    }
    let cols = stdout_winsize().map(|(cols, _)| usize::from(cols));
    let read = || capture_own_failure_tail(&hold.session_name, globals).map(|(_, tail)| tail);
    let mut tail = read();
    let drawn_by = Instant::now() + REFUSAL_DRAW_WAIT;
    while !refusal::has_words(tail.as_deref(), cols) && Instant::now() < drawn_by {
        std::thread::sleep(CHILD_WAIT_POLL);
        tail = read();
    }
    terminal.restore();
    let error = refusal::describe(
        &refusal::actor(
            &hold.kind,
            request.identity.params.login.as_ref(),
            &crate::cli::machine_config().accounts,
        ),
        tail.as_deref(),
        cols,
        status,
    );
    rimz::harness::hibernate::refuse_wake(&mut hold, error, jiff::Timestamp::now());
    Some(hold)
}

#[cfg(unix)]
fn return_to_hold(
    request: rimz::harness::launch::HibernateHoldRequest,
    globals: &GlobalFlags,
) -> Result<()> {
    let paths = rimz::StatePaths::for_project_root(&request.project_root)?;
    let runtime = rimz::RuntimePaths::for_state(&paths)?;
    let Err(error) = supervisor::reexec_hibernate_hold(&runtime, &request, None, false);
    tracing::debug!(%error, "resting in the wrapper image");
    rest_in_hold(request, None, false, globals)
}

#[cfg(test)]
mod tests;
