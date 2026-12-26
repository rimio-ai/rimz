use super::resolve::supervised_prompt;
use super::*;
use crate::agents::{
    AgentDefinition, HookPreflightErr, ProviderLogin, TurnLifecycleNeed, preflight_hooks,
};
use crate::harness::run::SupervisedRunRequest;
use std::time::Duration;

pub(super) fn prepare_run_layout(
    request: LayoutRequest,
    leader: LeaderRun,
    interaction: &mut dyn Interaction,
    clock: &dyn start_gate::GateClock,
) -> Result<Preparation> {
    let seat = match &request.launch.ask {
        LayoutAsk::Fresh { seat, .. } => seat.clone(),
        _ => bail!("a run-bearing layout requires a fresh launch"),
    };
    let mut supervised = SupervisedRunRequest::new(
        seat,
        request.launch.prompt.clone().unwrap_or_default(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    supervised.cwd.clone_from(&request.cwd);
    supervised
        .worktree
        .clone_from(&request.launch.cohort.worktree);
    supervised.existing = request.launch.cohort.existing;
    supervised
        .channel
        .clone_from(&request.launch.cohort.channel);
    supervised.name.clone_from(&request.launch.name);
    supervised
        .description
        .clone_from(&request.launch.cohort.description);
    supervised.workflow_step.clone_from(&leader.workflow_step);
    supervised.loop_task.clone_from(&leader.loop_task);
    supervised.loop_fire.clone_from(&leader.loop_fire);
    supervised.loop_booked_by.clone_from(&leader.loop_booked_by);
    supervised.loop_booked_tier = request.launch.loop_booked_tier;
    supervised.loop_on = leader.loop_on;
    supervised
        .reminder_section
        .clone_from(&leader.reminder_section);
    supervised.subagent = leader.subagent;
    supervised.force_new_tab = true;
    supervised.report = request.launch.report;
    supervised.report_to = leader.report_to;
    supervised.call.clone_from(&request.launch.call);
    let context = SupervisedContext {
        root: Some(request.context.workspace.project_root.clone()),
        worktree_existing_command: None,
        machine: request.context.machine.clone(),
        mux: request.context.mux,
        recovery: crate::room::AttendedRecovery::RequireExplicitReset,
        completion: leader.completion.clone(),
    };
    prepare(
        &supervised,
        context,
        Some((request, leader)),
        None,
        interaction,
        clock,
    )
}

pub fn prepare_supervised(
    request: &SupervisedRunRequest,
    context: SupervisedContext,
    history_origin: Option<crate::launch_history::LaunchOrigin>,
    interaction: &mut dyn Interaction,
) -> Result<Preparation> {
    prepare(
        request,
        context,
        None,
        history_origin,
        interaction,
        &start_gate::SystemClock,
    )
}

/// A background supervised run whose pane opened: its agent's name, its run id, and the file
/// its response lands in.
#[derive(Debug)]
pub struct BackgroundLaunch {
    pub name: String,
    pub run_id: crate::ids::RunId,
    pub response_path: Option<PathBuf>,
    pub report_without_recipient: bool,
}

#[derive(Debug)]
pub enum BackgroundLaunchOutcome {
    Launched(BackgroundLaunch),
    BudgetExceeded {
        reason: String,
    },
    Declined,
    /// Handled before its pane opened or found already open.
    Aborted,
}

/// Prepare `request` and open its pane as a background run, which settles on its own: the
/// one sequence a background launch from the CLI or from an MCP tool goes through.
pub fn launch_background(
    request: &SupervisedRunRequest,
    mut context: SupervisedContext,
    history_origin: Option<crate::launch_history::LaunchOrigin>,
    interaction: &mut dyn Interaction,
) -> Result<BackgroundLaunchOutcome> {
    if !request.background {
        bail!("a background launch needs a background request");
    }
    context.completion = RunCompletion::Detached;
    let prepared = match prepare_supervised(request, context, history_origin, interaction)? {
        Preparation::Prepared(prepared) => *prepared,
        Preparation::Handled(LaunchOutcome::Declined) => {
            return Ok(BackgroundLaunchOutcome::Declined);
        }
        Preparation::Handled(_) => return Ok(BackgroundLaunchOutcome::Aborted),
    };
    let opened = match execute(prepared, interaction)? {
        LaunchOutcome::Opened(opened) => opened,
        LaunchOutcome::BudgetExceeded { reason } => {
            return Ok(BackgroundLaunchOutcome::BudgetExceeded { reason });
        }
        LaunchOutcome::Declined => return Ok(BackgroundLaunchOutcome::Declined),
        LaunchOutcome::Existing { .. } => {
            return Ok(BackgroundLaunchOutcome::Aborted);
        }
    };
    let report_without_recipient = opened.report_without_recipient;
    let run = opened
        .run
        .context("supervised launch returned no leader run")?;
    Ok(BackgroundLaunchOutcome::Launched(BackgroundLaunch {
        name: run
            .record
            .agent_name
            .clone()
            .context("run has no agent name")?,
        run_id: run.record.run_id,
        response_path: run.response_path,
        report_without_recipient,
    }))
}

/// Hydrates the calling parent row for a subagent launch with its context sidecar via
/// `Store::agent_with_context`, so downstream planning sees current runtime state (such as
/// post-launch `/model` switches). Propagates store-read errors; if the row vanished between
/// caller resolution and the read, keeps the caller row as is.
pub(super) fn hydrate_subagent_parent(
    store: &crate::Store,
    caller: &crate::agents::AgentState,
) -> Result<crate::agents::AgentState> {
    Ok(store
        .agent_with_context(&caller.kind, &caller.agent_id, crate::RuntimeScope::Audit)?
        .unwrap_or_else(|| caller.clone()))
}

pub(super) fn prepare(
    request: &SupervisedRunRequest,
    context: SupervisedContext,
    run_layout: Option<(LayoutRequest, LeaderRun)>,
    history_origin: Option<crate::launch_history::LaunchOrigin>,
    interaction: &mut dyn Interaction,
    clock: &dyn start_gate::GateClock,
) -> Result<Preparation> {
    context.machine.require_readable_core_for_launch()?;
    // Harness-owned launches have no agent caller, from either env or ancestry: a launch under
    // a loop fire, and a workflow step's.
    let harness_owned = request.loop_fire.is_some()
        || request.for_workflow()
        || run_layout
            .as_ref()
            .is_some_and(|(layout, _)| matches!(layout.starter, Starter::Workflow));
    if !harness_owned {
        checkout::check_launch_room(context.root.as_deref())?;
    }
    let workspace = match &run_layout {
        Some((layout, _)) => layout.context.workspace.clone(),
        None => crate::WorkspaceResolver::resolve_participant(".", context.root.clone())
            .context("resolving current workspace")?,
    };
    let machine_config = context.machine;
    machine_config.agents.startup_relaunch_wait()?;
    let worktree_launch = request.worktree.is_some();
    let store = match &run_layout {
        Some((layout, _)) => layout.context.store.clone(),
        None => checkout::open_launch_store(&workspace)?,
    };
    let cwd = checkout::resolve_launch_cwd(request.cwd.as_deref())?;
    let mut add_dirs = Vec::new();
    for dir in &request.add_dirs {
        // A supplied path always resolves to Some.
        let dir = checkout::resolve_launch_cwd(Some(dir))
            .context("resolving --add-dir")?
            .expect("an explicit directory resolves to a path")
            .display()
            .to_string();
        if !add_dirs.contains(&dir) {
            add_dirs.push(dir);
        }
    }
    // Inside a team's lane, a bare role names that team's role, exactly as it
    // does for an interactive launch: in `#forge`, `reviewer` means
    // `forge.reviewer`.
    let effective = crate::config::effective::load(&machine_config, &workspace.project_root)?;
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    let caller_identity = if harness_owned {
        None
    } else {
        crate::harness::ancestry::resolve_caller(&projection.agents)
    };
    let caller = caller_identity
        .as_ref()
        .map(|identity| {
            crate::harness::ancestry::resolve_launch_caller(&projection.agents, identity)
        })
        .transpose()?
        .cloned();
    let ancestry = crate::harness::ancestry::resolve_launch_ancestry(
        caller.as_ref(),
        request.subagent,
        machine_config.agents.max_chain_length,
    )?;
    let agent_launched = caller.is_some();
    let reader = caller.as_ref().and_then(|caller| caller.name.clone());
    // The room pin keeps the store and effective config on the same project root.
    let workspace =
        checkout::anchor_caller_workspace(workspace, caller.as_ref(), context.root.as_deref())?;
    let caller_lane =
        super::context::caller_lane(&workspace.project_root, caller.as_ref(), harness_owned);
    let typed_seat = request.seat.clone();
    let lane = request
        .channel
        .as_deref()
        .map(LaneName::dashed)
        .or_else(|| {
            if harness_owned {
                super::context::directory_channel(
                    &workspace,
                    cwd.as_deref().unwrap_or(&workspace.worktree_root),
                )
            } else {
                super::context::current_channel(&workspace, Some(&store)).into_name()
            }
        });
    let automation = super::context::launch_automation(
        store.paths(),
        run_layout
            .as_ref()
            .and_then(|(layout, _)| layout.automation.clone()),
        caller.as_ref(),
        request.loop_fire.is_some(),
    )?;
    let starter = run_layout.as_ref().map_or(
        if request.for_workflow() {
            Starter::Workflow
        } else {
            Starter::Human
        },
        |(layout, _)| layout.starter,
    );
    let fire_env = crate::harness::loop_task::read_fire_env();
    let has_loop_fire = request.loop_fire.is_some()
        || run_layout.as_ref().is_some_and(|(layout, leader)| {
            layout.launch.loop_fire.is_some() || leader.loop_fire.is_some()
        })
        || fire_env.is_some();
    let parent_isolation = crate::config::Isolation::ambient(&crate::agents::ambient_env());
    let start_class = start_gate::classify_start(
        starter,
        caller.is_some(),
        has_loop_fire,
        crate::harness::ancestry::workflow_run_env().is_some(),
    );
    let gate_task = start_gate::gate_task(
        request.loop_task.as_deref(),
        caller.as_ref(),
        fire_env
            .as_ref()
            .filter(|_| !matches!(starter, Starter::Workflow)),
    );
    let skip_capacity = run_layout
        .as_ref()
        .is_some_and(|(args, _)| args.skip_capacity);
    let gate_ctx = start_gate::GateContext {
        throttle: &machine_config.throttle,
        root: &workspace.project_root,
        task: &gate_task,
        automation_stamped: automation.is_some(),
        skip_capacity,
    };
    let worktree_name = parse_worktree_name(request.worktree.as_deref())?;
    let (
        mut layout,
        team_name,
        typed_team_name,
        inferred_lane,
        leader_index,
        login,
        isolation,
        companion_seats,
        accepted_seat,
        deadline_ladder,
        projection,
        throttle_turn,
        launch_reservations,
    ) = if let Some((args, leader)) = &run_layout
        && let Some(session) = leader.resume.as_ref()
    {
        let snapshot = lane
            .is_some()
            .then(|| store.snapshot_cached())
            .transpose()
            .context("reading agent snapshot")?;
        crate::harness::lanes::admit_launch_worktree_name(
            &workspace,
            &machine_config.agents.worktree,
            &projection.agents,
            request.worktree.as_deref(),
        )?;
        let run_embedded = super::layout_embedded(args, &effective)?;
        let overrides = args.launch.ask.resolve_overrides();
        let finalized = super::resolve::resolve_finalized_layout(
            snapshot.as_ref(),
            &machine_config,
            &effective,
            crate::config::effective::ProfileScope::Agents,
            args.launch.ask.spec(),
            args.launch.prompt.as_deref(),
            overrides.as_ref(),
            args.launch.cohort.budget,
            args.launch.ask.max_turns(),
            lane.as_ref(),
            args.launch.name.is_some(),
            Some((store.runtime_paths(), store.paths())),
            run_embedded,
            jiff::Timestamp::now(),
        )?;
        for warning in &finalized.warnings {
            interaction.notice(Notice::LaunchWarning(warning))?;
        }
        if finalized.resolved.team_name.is_some() {
            bail!("{}", seat_resolver::RUN_BEARING_TEAM_REFUSAL);
        }
        let mut layout = finalized.resolved.layout;
        let leader_index = crate::harness::spec::prompt_leader(&layout)?;
        if let Some(leader_cell) = layout.agent_cells_mut().nth(leader_index)
            && leader_cell.launch.mode.is_none()
        {
            let adapter = crate::agents::find_definition(&leader_cell.kind)
                .with_context(|| format!("unknown agent kind `{}`", leader_cell.kind))?;
            if let Some(warning) =
                crate::harness::plan::LaunchFinalizeWarning::settle_permission_mode(
                    leader_cell,
                    adapter,
                    None,
                    Some(PermissionMode::Auto),
                )
            {
                interaction.notice(Notice::LaunchWarning(&warning))?;
            }
        }
        let leader_cell = layout
            .agent_cells()
            .nth(leader_index)
            .context("run-bearing layout needs an agent leader")?;
        let previous =
            crate::store::snapshot::find_agent(&projection.agents, &leader_cell.kind, session)
                .with_context(|| {
                    format!(
                        "no recorded {} session {session}; restart fresh instead",
                        leader_cell.kind
                    )
                })?;
        let login =
            crate::harness::resume::relaunch_login(previous, None, true, &machine_config.accounts)?;
        if !crate::harness::resume::resume_session_present(previous) {
            bail!("session {session} is no longer available; restart fresh instead");
        }
        let isolation = crate::config::Isolation::resolve(
            leader_cell.launch.isolation,
            leader_cell.isolation_default,
            machine_config.agents.isolation,
        );
        let mut companions = Vec::new();
        for cell in companion_cells(&layout, leader_index) {
            let companion_login = seat_resolver::replay_cell_login(
                &cell.kind,
                cell.launch.login.as_ref(),
                store.paths(),
                &workspace.project_root,
                &machine_config,
            )?;
            let companion_isolation = crate::config::Isolation::resolve(
                cell.launch.isolation,
                cell.isolation_default,
                machine_config.agents.isolation,
            );
            companions.push((companion_login, companion_isolation));
        }
        (
            layout,
            None,
            None,
            finalized.inferred_lane,
            leader_index,
            login,
            isolation,
            companions,
            request.seat.clone(),
            None,
            projection,
            None,
            None,
        )
    } else if let Some((args, leader)) = &run_layout {
        let LayoutAsk::Fresh { seat, knobs } = &args.launch.ask else {
            bail!("a run-bearing layout requires a fresh launch");
        };
        let run_embedded = super::layout_embedded(args, &effective)?;
        let pass_request = seat_resolver::LayoutPassRequest {
            seat,
            knobs,
            scope: crate::config::effective::ProfileScope::Agents,
            prompt: args.launch.prompt.as_deref(),
            budget: args.launch.cohort.budget,
            lane: args.launch.qualifying_lane(lane.as_ref()),
            enforce_name_cardinality: args.launch.name.is_some(),
            embedded: run_embedded,
            teams_scene: args.launch.teams_scene,
            one_seat: args.launch.one_seat,
            single_agent_only: false,
            call: args.launch.call.as_ref(),
            leader_default_mode: Some(PermissionMode::Auto),
            disallow_team: true,
            cohort_probe: None,
        };
        let origin = middleware::LaunchOriginContext::resolve(
            starter,
            leader.workflow_step.as_ref(),
            request
                .loop_task
                .as_deref()
                .or(args.launch.loop_task.as_deref()),
            fire_env.as_ref(),
            has_loop_fire,
            caller.is_some(),
        );
        let mut mw_logger = middleware::AttemptMiddlewareLogger::new(
            store.paths().workspace_id.clone(),
            workspace.project_root.clone(),
            origin.as_str(),
            args.prior_middleware_hold.clone(),
        );
        let mut initial_projection = Some(projection);
        let ((pass, leader_index, projection), admitted) = start_gate::run_attempts(
            start_class,
            &gate_ctx,
            interaction,
            clock,
            &mut mw_logger,
            |attempt_now, interaction| {
                let projection = match initial_projection.take() {
                    Some(projection) => projection,
                    None => store.runtime_projection(crate::RuntimeScope::Audit)?,
                };
                let snapshot = lane
                    .is_some()
                    .then(|| store.snapshot_cached())
                    .transpose()
                    .context("reading agent snapshot")?;
                let chain = middleware::load_launch_chain(&machine_config.middleware)
                    .map_err(start_gate::AttemptError::load)?;
                let facts = seat_resolver::ResolveFacts::read(
                    store.runtime_paths(),
                    store.paths(),
                    &workspace.project_root,
                    &machine_config,
                    attempt_now,
                );
                let ctx_input = middleware::build_launch_ctx_input(
                    &chain,
                    middleware::LaunchCtxParams {
                        origin: &origin,
                        caller: caller.as_ref(),
                        paths: middleware::LaunchCtxPaths::Pending {
                            cwd: cwd.as_deref().or(args.workflow_base.as_deref()),
                            workspace: &workspace,
                            worktree_config: &machine_config.agents.worktree,
                            worktree_name: worktree_name.as_deref(),
                        },
                        facts: middleware::LaunchFactScope {
                            runtime: store.runtime_paths(),
                            state: store.paths(),
                            workspace: &workspace,
                            machine: &machine_config,
                            room_accounts: &facts.room_accounts,
                        },
                        fact_memo: None,
                        now: attempt_now,
                        context_override: None,
                        exclude_launch: None,
                    },
                )?;
                let pass_outcome = seat_resolver::resolve_layout_pass_with_chain(
                    &pass_request,
                    snapshot.as_ref(),
                    &machine_config,
                    &effective,
                    &facts,
                    &chain,
                    ctx_input.as_ref(),
                );
                let census = ctx_input
                    .as_ref()
                    .and_then(|input| input.take_label_census());
                let starts = ctx_input
                    .as_ref()
                    .and_then(|input| input.take_launch_starts());
                drop(ctx_input);
                let mut pass = match pass_outcome.map_err(|err| {
                    start_gate::AttemptError::with_traces(
                        emit_resolve_error(err.error, interaction),
                        err.traces,
                    )
                })? {
                    seat_resolver::LayoutPassOutcome::Ready(pass) => *pass,
                    seat_resolver::LayoutPassOutcome::Hold {
                        reason,
                        key,
                        traces,
                        ..
                    } => {
                        return Ok(start_gate::AttemptStep::Hold {
                            reason,
                            key,
                            traces,
                        });
                    }
                };
                let traces = std::mem::take(&mut pass.traces);
                let post_pass = (|| -> anyhow::Result<_> {
                    let headroom_hold = if matches!(starter, Starter::Workflow) && !skip_capacity {
                        let headroom_checkout = args
                            .workflow_base
                            .as_deref()
                            .or(cwd.as_deref())
                            .unwrap_or(&workspace.project_root);
                        super::workflow_host::check_accepted_headroom(
                            &pass.seats,
                            &effective,
                            crate::config::effective::ProfileScope::Agents,
                            headroom_checkout,
                            store.runtime_paths(),
                            attempt_now,
                        )?
                    } else {
                        None
                    };
                    if headroom_hold.is_some() {
                        let reservations = start_gate::prepare_cell_reservations(
                            &workspace.workspace_id,
                            pass.layout.agent_cells_mut(),
                        );
                        return Ok((0, None, reservations, headroom_hold));
                    }
                    let leader_index = crate::harness::spec::prompt_leader(&pass.layout)?;
                    crate::harness::lanes::admit_launch_worktree_name(
                        &workspace,
                        &machine_config.agents.worktree,
                        &projection.agents,
                        request.worktree.as_deref(),
                    )?;
                    let reservations = start_gate::prepare_cell_reservations(
                        &workspace.workspace_id,
                        pass.layout.agent_cells_mut(),
                    );
                    let admission = if start_gate::should_gate(start_class) {
                        let groups = start_gate::group_seat_kinds(
                            pass.seats.iter().map(|seat| &seat.cell.kind),
                        );
                        if groups.is_empty() {
                            None
                        } else {
                            let checkout = start_gate::existing_checkout(
                                cwd.as_deref().or(args.workflow_base.as_deref()),
                                &workspace,
                                &machine_config.agents.worktree,
                                worktree_name.as_deref(),
                            )?;
                            Some(start_gate::MachineAdmission { checkout, groups })
                        }
                    } else {
                        None
                    };
                    Ok((leader_index, admission, reservations, None))
                })();
                match post_pass {
                    Ok((leader_index, admission, reservations, headroom_hold)) => {
                        let limits = std::mem::take(&mut pass.limits);
                        Ok(start_gate::AttemptStep::Ready {
                            value: (pass, leader_index, projection),
                            admission,
                            reservations,
                            limits,
                            exclude_launch: None,
                            census,
                            starts,
                            headroom_hold,
                            traces,
                        })
                    }
                    Err(err) => Err(start_gate::AttemptError::with_traces(err, traces)),
                }
            },
        )?;
        for notice in &pass.change_notices {
            interaction.notice(Notice::Warning(notice))?;
        }
        for warning in &pass.warnings {
            interaction.notice(Notice::LaunchWarning(warning))?;
        }
        let accepted_seat = pass
            .accepted_requests
            .get(leader_index)
            .cloned()
            .unwrap_or_else(|| request.seat.clone());
        let mut leader_seat = None;
        let mut companions = Vec::with_capacity(pass.seats.len().saturating_sub(1));
        for (index, seat) in pass.seats.into_iter().enumerate() {
            if index == leader_index {
                leader_seat = Some((seat.login, seat.isolation));
            } else {
                companions.push((seat.login, seat.isolation));
            }
        }
        let (login, isolation) = leader_seat.context("run-bearing layout needs an agent leader")?;
        (
            pass.layout,
            None,
            None,
            pass.inferred_lane,
            leader_index,
            login,
            isolation,
            companions,
            accepted_seat,
            None,
            projection,
            admitted.turn,
            admitted.reservations,
        )
    } else {
        let knobs = LaunchKnobs {
            auto_compact: None,
            system_prompt_file: request.system_prompt_file.clone(),
            append_system_prompt_files: request.append_system_prompt_files.clone(),
            passthrough: request.passthrough.clone(),
        };
        let mut base_request = request.seat.clone();
        if !request.subagent {
            base_request.timeout = request
                .call
                .as_ref()
                .and_then(|call| call.timeout)
                .or(request.seat.timeout);
        }
        let non_empty_prompt =
            (!request.prompt.trim().is_empty()).then_some(request.prompt.as_str());
        let scope = if request.subagent || request.subagent_profile {
            crate::config::effective::ProfileScope::Subagents
        } else {
            crate::config::effective::ProfileScope::Agents
        };
        let origin = middleware::LaunchOriginContext::resolve(
            starter,
            request.workflow_step.as_ref(),
            request.loop_task.as_deref(),
            fire_env.as_ref(),
            has_loop_fire,
            caller.is_some(),
        );
        let mut mw_logger = middleware::AttemptMiddlewareLogger::new(
            store.paths().workspace_id.clone(),
            workspace.project_root.clone(),
            origin.as_str(),
            None,
        );
        let mut initial_projection = Some(projection);
        let (
            (resolved, deadline_ladder, accepted_seat, change_notice, projection, typed_team_name),
            admitted,
        ) = start_gate::run_attempts(
            start_class,
            &gate_ctx,
            interaction,
            clock,
            &mut mw_logger,
            |attempt_now, interaction| {
                let projection = match initial_projection.take() {
                    Some(projection) => projection,
                    None => store.runtime_projection(crate::RuntimeScope::Audit)?,
                };
                let snapshot = lane
                    .is_some()
                    .then(|| store.snapshot_cached())
                    .transpose()
                    .context("reading agent snapshot")?;
                let hydrated_caller = caller
                    .as_ref()
                    .filter(|_| request.subagent)
                    .map(|caller| hydrate_subagent_parent(&store, caller))
                    .transpose()?;
                let chain = middleware::load_launch_chain(&machine_config.middleware)
                    .map_err(start_gate::AttemptError::load)?;
                let facts = seat_resolver::ResolveFacts::read(
                    store.runtime_paths(),
                    store.paths(),
                    &workspace.project_root,
                    &machine_config,
                    attempt_now,
                );
                let team_lane = super::resolve::lane_team_context(snapshot.as_ref(), lane.as_ref());
                let plan_caller = hydrated_caller.as_ref().or(caller.as_ref());
                let fire_embedded = if request
                    .loop_booked_tier
                    .is_some_and(|tier| !tier.allows_repo())
                {
                    crate::harness::plan::EmbeddedAdmission::Machine
                } else {
                    crate::harness::plan::EmbeddedAdmission::None
                };
                let (seat_team, seat_role) = if chain.is_empty() || request.subagent {
                    (None, None)
                } else {
                    standalone_seat_team_role(
                        base_request.profile.as_deref().unwrap_or_default(),
                        team_lane,
                        &effective,
                        scope,
                        &machine_config.agents.commands,
                        request.subagent_profile,
                        fire_embedded,
                    )
                };
                let ctx_input = middleware::build_launch_ctx_input(
                    &chain,
                    middleware::LaunchCtxParams {
                        origin: &origin,
                        caller: plan_caller,
                        paths: middleware::LaunchCtxPaths::Pending {
                            cwd: cwd.as_deref(),
                            workspace: &workspace,
                            worktree_config: &machine_config.agents.worktree,
                            worktree_name: worktree_name.as_deref(),
                        },
                        facts: middleware::LaunchFactScope {
                            runtime: store.runtime_paths(),
                            state: store.paths(),
                            workspace: &workspace,
                            machine: &machine_config,
                            room_accounts: &facts.room_accounts,
                        },
                        fact_memo: None,
                        now: attempt_now,
                        context_override: None,
                        exclude_launch: None,
                    },
                )?;
                let mut builder = ctx_input
                    .as_ref()
                    .map(|input| {
                        middleware::SeatCtxBuilder::new(
                            input,
                            seat_team.as_deref(),
                            std::slice::from_ref(&base_request),
                        )
                    })
                    .transpose()?;
                let seat_ctx = builder.as_ref().map_or(serde_json::Value::Null, |builder| {
                    builder.seat_ctx(0, seat_role.as_deref(), non_empty_prompt, None)
                });
                let label = middleware::seat_label(
                    0,
                    1,
                    seat_role.as_deref(),
                    base_request.profile.as_deref(),
                );
                let report = middleware::evaluate_seat(
                    &chain,
                    &label,
                    &base_request,
                    &seat_ctx,
                    builder.as_mut().map(middleware::SeatCtxBuilder::facts_mut),
                    |seat_req| {
                        if !request.subagent && seat_req.timeout != base_request.timeout {
                            return Err(seat_resolver::launch_context_error(
                                "timeout",
                                "a non-subagent supervised run",
                            ));
                        }
                        let (effective_req, next_embedded) = if request.subagent {
                            let raw = seat_req.profile.as_deref().unwrap_or_default();
                            let sub = resolve_subagent_request(
                                raw,
                                plan_caller,
                                &effective,
                                &machine_config.agents.commands,
                            )
                            .map_err(|msg| {
                                seat_resolver::ResolveSeatError::plain(anyhow::Error::msg(msg))
                            })?;
                            let mut next_req = seat_req.clone();
                            if sub.spec.as_ref() != raw {
                                next_req.profile = Some(sub.spec.into_owned());
                            }
                            (std::borrow::Cow::Owned(next_req), sub.embedded)
                        } else {
                            (std::borrow::Cow::Borrowed(seat_req), fire_embedded)
                        };
                        let seat = seat_resolver::resolve_seat(
                            &effective_req,
                            seat_resolver::SeatContext::Supervised(
                                seat_resolver::SupervisedSeatContext {
                                    prompt: &request.prompt,
                                    subagent: request.subagent,
                                    subagent_profile: request.subagent_profile,
                                    background: request.background,
                                    team_seat_alone: request.team_seat_alone,
                                    call: request.call.as_ref(),
                                    knobs: &knobs,
                                    caller: plan_caller,
                                    lane: team_lane,
                                    parent_isolation,
                                    machine: &machine_config,
                                    effective: &effective,
                                    embedded: next_embedded,
                                },
                            ),
                            &facts,
                        )?;
                        let deadline_ladder = if request.subagent {
                            match resolve_deadline_ladder(
                                seat_req.timeout,
                                request.warn.as_deref(),
                                request.grace,
                                seat.cell.timeout,
                                &machine_config.agents.subagents,
                                attempt_now,
                            ) {
                                Ok(ladder) => Some(ladder),
                                Err(source) => {
                                    return Err(seat_resolver::ResolveSeatError {
                                        source,
                                        warnings: seat.warnings,
                                    });
                                }
                            }
                        } else {
                            None
                        };
                        let fields = middleware::build_plan_fields(&seat);
                        Ok(((seat, deadline_ladder), fields))
                    },
                );
                let census = ctx_input
                    .as_ref()
                    .and_then(|input| input.take_label_census());
                let starts = ctx_input
                    .as_ref()
                    .and_then(|input| input.take_launch_starts());
                drop(builder);
                drop(ctx_input);
                let seat_traces: Vec<middleware::SeatTraceEntry> = report
                    .trace
                    .into_iter()
                    .map(|trace| middleware::SeatTraceEntry {
                        seat: label.clone(),
                        trace,
                    })
                    .collect();
                let trace_index = (!seat_traces.is_empty()).then_some(0);
                let outcome = report.result.map_err(|err| {
                    start_gate::AttemptError::with_traces(
                        emit_resolve_error(err, interaction),
                        seat_traces.clone(),
                    )
                })?;
                let (
                    (mut resolved, deadline_ladder),
                    accepted_seat,
                    change_notice,
                    stamp,
                    labels,
                    limits,
                ) = match outcome {
                    middleware::SeatEvalOutcome::Hold { reason, key } => {
                        return Ok(start_gate::AttemptStep::Hold {
                            reason,
                            key,
                            traces: seat_traces,
                        });
                    }
                    middleware::SeatEvalOutcome::Accepted {
                        handle,
                        request,
                        change_notice,
                        stamp,
                        labels,
                        limits,
                        ..
                    } => (handle, *request, change_notice, stamp, labels, limits),
                };
                resolved.cell.launch.middleware = stamp;
                resolved.cell.launch.labels = labels;
                let post_pass = (|| -> anyhow::Result<_> {
                    let headroom_hold = if matches!(starter, Starter::Workflow) && !skip_capacity {
                        let headroom_checkout = cwd.as_deref().unwrap_or(&workspace.project_root);
                        super::workflow_host::check_accepted_headroom(
                            std::slice::from_ref(&resolved),
                            &effective,
                            scope,
                            headroom_checkout,
                            store.runtime_paths(),
                            attempt_now,
                        )?
                    } else {
                        None
                    };
                    if headroom_hold.is_some() {
                        let reservations = start_gate::prepare_cell_reservations(
                            &workspace.workspace_id,
                            std::iter::once(&mut resolved.cell),
                        );
                        return Ok((None, reservations, headroom_hold));
                    }
                    crate::harness::lanes::admit_launch_worktree_name(
                        &workspace,
                        &machine_config.agents.worktree,
                        &projection.agents,
                        request.worktree.as_deref(),
                    )?;
                    let reservations = start_gate::prepare_cell_reservations(
                        &workspace.workspace_id,
                        std::iter::once(&mut resolved.cell),
                    );
                    let admission = if start_gate::should_gate(start_class) {
                        let groups = vec![(resolved.cell.kind.clone(), 1)];
                        let checkout = start_gate::existing_checkout(
                            cwd.as_deref(),
                            &workspace,
                            &machine_config.agents.worktree,
                            worktree_name.as_deref(),
                        )?;
                        Some(start_gate::MachineAdmission { checkout, groups })
                    } else {
                        None
                    };
                    Ok((admission, reservations, None))
                })();
                match post_pass {
                    Ok((admission, reservations, headroom_hold)) => {
                        let typed_team_name = if chain.is_empty() {
                            resolved.team_name.clone()
                        } else {
                            seat_team
                        };
                        Ok(start_gate::AttemptStep::Ready {
                            value: (
                                resolved,
                                deadline_ladder,
                                accepted_seat,
                                change_notice,
                                projection,
                                typed_team_name,
                            ),
                            admission,
                            reservations,
                            limits: start_gate::seat_limits_from_plan(&label, trace_index, limits),
                            exclude_launch: None,
                            census,
                            starts,
                            headroom_hold,
                            traces: seat_traces,
                        })
                    }
                    Err(err) => Err(start_gate::AttemptError::with_traces(err, seat_traces)),
                }
            },
        )?;
        if let Some(notice) = &change_notice {
            interaction.notice(Notice::Warning(notice))?;
        }
        for warning in &resolved.warnings {
            interaction.notice(Notice::LaunchWarning(warning))?;
        }
        let profile = resolved
            .cell
            .launch
            .profile
            .as_deref()
            .unwrap_or(&resolved.cell.kind);
        if let Some(source) = &resolved.isolation_clamp {
            interaction.notice(Notice::IsolationClamp { profile, source })?;
        }
        if let Some(clamp) = &resolved.permission_clamp {
            interaction.notice(Notice::PermissionClamp { profile, clamp })?;
        }
        if resolved.yolo_sandbox {
            interaction.notice(Notice::YoloSandbox(profile))?;
        }
        (
            LayoutSpec::single(Cell::Agent(resolved.cell)),
            resolved.team_name,
            typed_team_name,
            resolved.inferred_lane,
            0,
            resolved.login,
            resolved.isolation,
            Vec::new(),
            accepted_seat,
            deadline_ladder,
            projection,
            admitted.turn,
            admitted.reservations,
        )
    };
    let typed_seat_inputs = typed_seat.to_seat_inputs();
    let history = (run_layout.is_none() && history_origin.is_some())
        .then(|| {
            history::compute_candidate(history::CandidateInputs {
                origin: history_origin,
                effective: &effective,
                machine_config: &machine_config,
                layout: &layout,
                raw_spec: Some(typed_seat.profile.as_deref().unwrap_or_default()),
                team_name: typed_team_name.as_deref(),
                teams_scene: false,
                subagent: request.subagent,
                subagent_profile: request.subagent_profile,
                selection: Selection::Fresh,
                starter: if harness_owned {
                    Starter::Workflow
                } else {
                    Starter::Human
                },
                ancestry: ancestry.as_ref(),
                automation: automation.as_ref(),
                loop_fire: request.loop_fire.as_ref(),
                loop_task: request.loop_task.as_deref(),
                typed_model: typed_seat_inputs.overrides.preset.model.as_deref(),
                typed_tier: typed_seat_inputs.overrides.tier,
                typed_harness: typed_seat_inputs.overrides.harness,
                typed_effort: typed_seat_inputs.overrides.preset.effort.as_deref(),
                typed_fast: typed_seat_inputs.overrides.preset.fast,
                typed_mode: typed_seat_inputs.overrides.mode,
            })
        })
        .flatten();
    for row in layout
        .columns
        .iter_mut()
        .flat_map(|column| &mut column.rows)
    {
        if let Cell::Agent(cell) = row {
            cell.launch.automation.clone_from(&automation);
            cell.launch.add_dirs.clone_from(&add_dirs);
        }
    }
    let agent_cell = layout
        .agent_cells()
        .nth(leader_index)
        .context("run-bearing layout needs an agent leader")?;
    let (timeout, warn, grace) = if let Some(ladder) = deadline_ladder {
        (Some(ladder.timeout), ladder.warn, Some(ladder.grace))
    } else {
        (
            request.seat.timeout,
            request.warn.clone().unwrap_or_default(),
            request.grace,
        )
    };
    let adapter = crate::agents::find_definition(&agent_cell.kind)
        .ok_or_else(|| anyhow::anyhow!("unknown agent kind `{}`", agent_cell.kind))?;
    if !add_dirs.is_empty()
        && let Some(warning) = crate::harness::launch_plan::LaunchPlanWarning::added_dirs(
            &agent_cell.kind,
            adapter.added_dirs(),
        )
    {
        interaction.notice(Notice::Warning(&warning.to_string()))?;
    }
    crate::sandbox::preflight_launch(isolation, &agent_cell.kind, agent_cell.skills.is_some())?;
    let prompt = supervised_prompt(request, adapter, agent_cell);
    let hook_fix = || {
        let profile = agent_cell.launch.profile.as_deref();
        let account = trust::non_room_account(
            &store.paths().workspace_record,
            &workspace.project_root,
            &machine_config,
            &login,
        );
        crate::config::definitions::hook_trust_fix(
            &agent_cell.kind,
            profile,
            Some(&effective.profiles),
            account,
            team_name.is_some(),
            None,
        )
    };
    if request.for_workflow() {
        // A workflow reads the leader's hooks before its checkout exists, so a launch that waits
        // on them makes no checkout.
        let problems = trust::workflow_problems(
            trust::TrustRecipe::Supervised,
            adapter,
            &login,
            None,
            hook_fix,
        );
        if !problems.is_empty() {
            return Err(trust::TrustRefusal(problems).into());
        }
    } else {
        login.preflight(&crate::agents::ambient_env())?;
    }
    let companion_unattended = run_layout.as_ref().map(|(args, _)| match args.starter {
        Starter::Workflow => Some(trust::Unattended::Workflow),
        Starter::Agent => Some(trust::Unattended::Agent),
        Starter::Human => agent_launched.then_some(trust::Unattended::Agent),
    });
    let mut checked_folder_trust = HashSet::new();
    let mut noticed_hook_trust = HashSet::new();
    if let Some(unattended) = companion_unattended {
        let mut prospective = cwd
            .as_deref()
            .map(|cwd| workspace.at_launch_dir(cwd))
            .transpose()?
            .unwrap_or_else(|| workspace.clone());
        if worktree_launch {
            prospective.cwd_project_root = Some(workspace.launch_repo_root().to_path_buf());
        }
        let launch_worktree = super::existing_launch_worktree(
            &workspace,
            &machine_config.agents.worktree,
            worktree_name.as_deref(),
        )?;
        check_companions(
            launch_worktree.as_ref().unwrap_or(&prospective),
            store.runtime_paths(),
            (&layout, leader_index, Some(&effective.profiles)),
            &companion_seats,
            &machine_config.accounts,
            (&mut checked_folder_trust, &mut noticed_hook_trust),
            (
                unattended,
                if worktree_launch && launch_worktree.is_none() {
                    crate::harness::launch::PreflightCheckout::Pending
                } else {
                    crate::harness::launch::PreflightCheckout::Cwd
                },
            ),
            interaction,
        )?;
    }
    if worktree_launch && !checkout::confirm_cross_repo_worktree(&workspace, interaction)? {
        return Ok(Preparation::Handled(LaunchOutcome::Declined));
    }
    if !harness_owned
        && let Some(name) = request.worktree.as_deref().filter(|name| !name.is_empty())
    {
        let name = crate::worktree::parse_requested_name(name)?.name;
        worktree_entry::check(
            &workspace,
            &machine_config,
            &store,
            &name,
            accepted_seat.profile.as_deref().unwrap_or_default(),
            team_name.as_deref(),
            None,
            request.existing,
            context.worktree_existing_command.as_deref(),
            request.subagent_profile,
            request.report,
            interaction,
        )?;
    }
    let Some(mut launch) = checkout::resolve_launch_checkout(
        &workspace,
        &machine_config,
        request.worktree.as_deref(),
        cwd.as_deref(),
        if team_name.is_some() || request.from_trunk {
            crate::worktree::LaunchBase::Team
        } else {
            crate::worktree::LaunchBase::Configured
        },
        interaction,
    )?
    else {
        return Ok(Preparation::Handled(LaunchOutcome::Declined));
    };
    checkout::stamp_created_tree(&launch, request.loop_fire.as_ref());
    let mut created_tree = CreatedTreeGuard::arm(&launch, &machine_config.agents.worktree.hooks);
    if cwd.is_some() {
        launch.repo_root = workspace.at_launch_dir(&launch.cwd)?.cwd_project_root;
    }
    let home_fix = if request.for_workflow() {
        trust::WORKFLOW_HOME_FIX
    } else if request.loop_fire.is_some() {
        "re-add the loop task from a project directory"
    } else if request.subagent {
        "pass `--cwd <DIR>`, or launch the parent agent from a project directory"
    } else {
        "run it from a project directory, or pass `--cwd <DIR>`"
    };
    if request.empty_dir {
        match crate::agents::preflight_launch_dir(
            adapter,
            &launch.cwd,
            launch.repo_root.as_deref(),
            &login.env(&crate::agents::ambient_env()),
            crate::agents::LaunchDirMode::Displaced,
        ) {
            Err(error @ crate::agents::LaunchDirRefusal::Home { .. }) => {
                bail!("{error}; {home_fix}")
            }
            verdict => verdict?,
        }
    }
    let file_access = matches!(
        adapter.added_dirs(),
        crate::agents::capabilities::AddedDirs::FileAccess { .. }
    );
    let fallback = if request.subagent && cwd.is_some() && !request.empty_dir && file_access {
        match trust::preflight_supervised_dir(
            adapter,
            &login,
            &login.env(&crate::agents::ambient_env()),
            &launch.cwd,
            launch.repo_root.as_deref(),
        ) {
            Err(refusal @ crate::agents::LaunchDirRefusal::Undecided { .. }) => Some(refusal),
            Err(error @ crate::agents::LaunchDirRefusal::Home { .. }) => {
                bail!("{error}; {home_fix}")
            }
            Err(error) => bail!("`rimz agents -p` supervised launch refused: {error}"),
            Ok(()) => None,
        }
    } else {
        None
    };
    let mut preflight_launch = agent_cell.launch.clone();
    if fallback.is_some() {
        let target = launch.cwd.display().to_string();
        if !preflight_launch.add_dirs.contains(&target) {
            preflight_launch.add_dirs.push(target);
        }
        preflight_launch.untrusted_checkout = true;
    }
    preflight_launch.login = login.stamp();
    let mut checkout = None;
    let mut empty_dir_name = None;
    let prepared = prepare_empty_dir(
        store.paths(),
        &projection.agents,
        request.name.as_deref(),
        agent_cell,
        &login,
        if request.empty_dir || fallback.is_some() {
            EmptyDirRequest::Required
        } else if layout
            .columns
            .iter()
            .map(|column| column.rows.len())
            .sum::<usize>()
            == 1
            && !worktree_launch
            && request.cwd.is_none()
        {
            EmptyDirRequest::Profile
        } else {
            EmptyDirRequest::Disabled
        },
        interaction,
    );
    let prepared = match fallback.as_ref() {
        Some(refusal) => {
            prepared.with_context(|| format!("supervised launch refused: {refusal}"))?
        }
        None => prepared?,
    };
    if let Some(prepared) = prepared {
        checkout = Some(launch.cwd.display().to_string());
        launch.cwd = prepared.cwd;
        launch.repo_root = None;
        empty_dir_name = Some(prepared.name);
    }
    preflight_launch.checkout.clone_from(&checkout);
    let launch_invocation = crate::harness::launch::ExecRequest {
        action: crate::harness::launch::ExecAction::Launch {
            prompt: Some(prompt.to_string()),
            extra_args: agent_cell.args.clone(),
        },
        subagent: request.subagent,
        ..crate::harness::launch::ExecRequest::fresh(
            agent_cell,
            crate::harness::launch::ExecIdentity {
                params: preflight_launch,
                ..Default::default()
            },
            None,
            false,
        )
    };
    let (process, managed_launch) = crate::harness::launch::compile_managed_agent_process(
        &workspace.project_root,
        &launch_invocation,
        &launch.cwd,
        &request.managed_launch,
        (!isolation.is_scoped()).then_some(store.runtime_paths()),
    )?;
    // Judge the agent's hooks in the account home it will run under before
    // touching the multiplexer.
    if request.for_workflow() {
        let problems = trust::workflow_problems(
            trust::TrustRecipe::Supervised,
            adapter,
            &login,
            Some((&launch.cwd, launch.repo_root.as_deref())),
            hook_fix,
        );
        if !problems.is_empty() {
            return Err(trust::TrustRefusal(problems).into());
        }
    } else {
        preflight_agent(adapter, &launch, &login, home_fix)?;
    }
    preflight_launch_blocker(adapter, &process, &launch.cwd)?;
    if !request.subagent {
        super::lsp_admission::admit(&launch.cwd, &machine_config, interaction)?;
    }
    let room_lane = crate::harness::lanes::decide(&crate::harness::lanes::LaneRequest {
        project_root: &workspace.project_root,
        target: checkout.as_deref().map(Path::new).unwrap_or(&launch.cwd),
        typed: request.channel.as_deref(),
        team: team_name.as_deref(),
        joins_cohort: inferred_lane.is_some(),
        caller: caller_lane,
        agents: &projection.agents,
    })?;
    let mut preflighted_logins = Vec::new();
    let mut managed_launches = Vec::new();
    for (cell, (companion_login, companion_isolation)) in
        companion_cells(&layout, leader_index).zip(companion_seats)
    {
        let login_name = companion_login.name().clone();
        let mut params = cell.launch.clone();
        params.login = Some(login_name.clone());
        let invocation = crate::harness::launch::ExecRequest::fresh(
            cell,
            crate::harness::launch::ExecIdentity {
                params,
                ..Default::default()
            },
            None,
            false,
        );
        let (_, managed) = crate::harness::launch::compile_managed_agent_process(
            &workspace.project_root,
            &invocation,
            &launch.cwd,
            &crate::agents::ManagedLaunchState::PendingResolution,
            (!companion_isolation.is_scoped()).then_some(store.runtime_paths()),
        )?;
        preflighted_logins.push(login_name);
        managed_launches.push(managed);
    }
    preflighted_logins.insert(leader_index, login.name().clone());
    managed_launches.insert(leader_index, managed_launch.clone());
    let mut fallback_assist = None;
    if fallback.is_some() {
        // Required placement can return neither Skip nor a successful Fallback.
        let target = Path::new(
            checkout
                .as_deref()
                .expect("a fallback requires empty placement"),
        );
        let seat_inputs = accepted_seat.to_seat_inputs();
        let fallback_model = seat_inputs
            .overrides
            .harness
            .and(seat_inputs.overrides.preset.model.as_deref());
        let fallback_tier = seat_inputs
            .overrides
            .harness
            .and(seat_inputs.overrides.tier);
        let fallback_spec = seat_inputs.spec.as_deref().unwrap_or_default();
        interaction.notice(Notice::UntrustedCwdFallback {
            provider: adapter.spec().display_name,
            profile: fallback_spec,
            harness: seat_inputs
                .overrides
                .harness
                .map(crate::agents::Runtime::name),
            model: fallback_model,
            tier: fallback_tier,
            target,
            cwd: &launch.cwd,
        })?;
        fallback_assist = Some(crate::harness::assist_log::Assist::UntrustedCwdFallback {
            kind: agent_cell.kind.clone(),
            login: login.key(),
            target: target.to_path_buf(),
            cwd: launch.cwd.clone(),
            profile: Some(fallback_spec.to_owned()),
        });
        for row in layout
            .columns
            .iter_mut()
            .flat_map(|column| &mut column.rows)
        {
            if let Cell::Agent(cell) = row {
                cell.launch
                    .add_dirs
                    .clone_from(&launch_invocation.identity.params.add_dirs);
                cell.launch.untrusted_checkout = true;
            }
        }
    }
    let entry = run_layout
        .as_ref()
        .map_or(RoomEntry::Birth, |(layout, _)| layout.entry);
    let leader = run_layout
        .map(|(_, leader)| leader)
        .unwrap_or_else(|| LeaderRun {
            resume: None,
            lifecycle: crate::store::run::RunLifecycle::Turn,
            keep: request.keep,
            report_to: request.report_to,
            timeout,
            retry_of: None,
            cleanup: request.self_cleanup_on_completion && !request.keep,
            subagent: request.subagent,
            warn,
            grace,
            loop_task: request.loop_task.clone(),
            loop_fire: request.loop_fire.clone(),
            loop_booked_by: request.loop_booked_by.clone(),
            loop_on: request.loop_on,
            workflow_step: request.workflow_step.clone(),
            reminder_section: request.reminder_section.clone(),
            reader,
            response_receipt: agent_launched,
            launched_at: None,
            completion: context.completion,
        });
    let room = if matches!(entry, RoomEntry::Live) {
        Some(Arc::new(RoomContext::live_tab(
            &workspace,
            machine_config.clone(),
            context.mux,
        )?))
    } else {
        None
    };
    created_tree.disarm();
    Ok(Preparation::Prepared(Box::new(PreparedLaunch {
        state: PreparedState::Ready(Box::new(FreshLaunch {
            context: LaunchContext {
                workspace,
                store,
                machine: machine_config,
                mux: context.mux,
                root: context.root,
                channel: room_lane.pin_name(),
            },
            layout,
            launch,
            checkout,
            name: request.name.clone(),
            generated_name: empty_dir_name,
            team: None,
            lane: room_lane,
            logins: preflighted_logins,
            ancestry,
            focus: LaunchFocus::Keep,
            prompt: Some(prompt.into_owned()),
            prompt_index: Some(leader_index),
            leader_index: Some(leader_index),
            placement: Placement::NewTab,
            pick_session: false,
            reminder_section: request.reminder_section.clone(),
            description: request.description.clone(),
            report: request.report,
            report_to: request.report_to,
            managed_launches,
            loop_task: None,
            loop_booked_by: Vec::new(),
            loop_on: None,
            loop_fire: None,
            cleanup_worktree: request.retries == 0,
            force_new_tab: request.force_new_tab,
            agent_shell_persistence: request.agent_shell_persistence,
            room,
            recovery: context.recovery,
            entry,
            soft_name: false,
            throttle_turn,
            launch_reservations,
            fallback_assist,
            call: request.call.clone(),
            history,
            accepted_seat: Some(accepted_seat),
            named_worktree_lane: false,
            fill: None,
        })),
        leader_run: Some(leader),
    })))
}

fn parse_worktree_name(worktree: Option<&str>) -> Result<Option<String>> {
    worktree
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| crate::worktree::parse_requested_name(name).map(|requested| requested.name))
        .transpose()
        .map_err(Into::into)
}

fn emit_resolve_error(
    err: seat_resolver::ResolveSeatError,
    interaction: &mut dyn Interaction,
) -> anyhow::Error {
    for warning in &err.warnings {
        let _ = interaction.notice(Notice::LaunchWarning(warning));
    }
    err.source
}

fn standalone_seat_team_role(
    raw_spec: &str,
    lane_ctx: Option<(&LaneName, &str, &[AgentState])>,
    effective: &crate::config::effective::LaunchAgents,
    scope: crate::config::effective::ProfileScope,
    commands: &crate::config::CommandsConfig,
    subagent_profile: bool,
    embedded: crate::harness::plan::EmbeddedAdmission<'_>,
) -> (Option<String>, Option<String>) {
    let spec: std::borrow::Cow<'_, str> = if let Some(lane_ctx) =
        lane_ctx.filter(|_| !subagent_profile)
        && let Ok((qualified, _, _)) = crate::harness::plan::qualify_spec_in_lane(
            raw_spec, lane_ctx, effective, scope, commands, embedded,
        ) {
        qualified
    } else {
        std::borrow::Cow::Borrowed(raw_spec)
    };
    let teams = if embedded.allows_repo(effective) {
        &effective.teams
    } else {
        &effective.machine_teams
    };
    let trimmed = spec.trim();
    if let Some((team, role)) = teams.role_spec(trimmed) {
        return (Some(team.to_owned()), Some(role.to_owned()));
    }
    let team_key = trimmed.split_once('#').map_or(trimmed, |(team, _)| team);
    if teams.0.contains_key(team_key) {
        return (Some(team_key.to_owned()), None);
    }
    let (_, inline_role) =
        crate::harness::spec::split_inline_role(trimmed, effective.profiles_for(scope), commands);
    (None, inline_role.map(str::to_owned))
}

fn companion_cells(
    layout: &LayoutSpec,
    leader_index: usize,
) -> impl Iterator<Item = &crate::harness::spec::AgentCell> {
    layout
        .agent_cells()
        .enumerate()
        .filter_map(move |(index, cell)| (index != leader_index).then_some(cell))
}

#[expect(
    clippy::too_many_arguments,
    reason = "preflight passes the resolved companion seats, accounts, and shared trust caches explicitly"
)]
fn check_companions(
    workspace: &crate::ResolvedWorkspace,
    runtime: &crate::RuntimePaths,
    (layout, leader_index, profiles): (&LayoutSpec, usize, Option<&crate::config::ProfilesConfig>),
    companions: &[(ProviderLogin, crate::config::Isolation)],
    accounts: &crate::config::AccountsConfig,
    (checked_folder_trust, noticed_hook_trust): (
        &mut HashSet<(crate::ids::LoginKey, PathBuf)>,
        &mut HashSet<crate::ids::LoginKey>,
    ),
    (unattended, checkout): (
        Option<trust::Unattended>,
        crate::harness::launch::PreflightCheckout,
    ),
    interaction: &mut dyn Interaction,
) -> Result<()> {
    for (cell, (login, isolation)) in companion_cells(layout, leader_index).zip(companions) {
        check_cell(
            workspace,
            runtime,
            cell,
            login,
            accounts,
            *isolation,
            CellStart::Launch(None),
            checked_folder_trust,
            noticed_hook_trust,
            |_| {
                crate::config::definitions::hook_trust_fix(
                    &cell.kind,
                    cell.launch.profile.as_deref(),
                    profiles,
                    cell.launch.login.as_ref(),
                    // A run-bearing layout refuses a team in `prepare`, so no companion is a
                    // team seat.
                    false,
                    None,
                )
            },
            unattended,
            None,
            None,
            checkout,
            interaction,
        )?;
    }
    Ok(())
}

fn preflight_agent(
    adapter: &AgentDefinition,
    launch: &crate::worktree::LaunchCheckout,
    login: &crate::agents::ProviderLogin,
    home_fix: &str,
) -> Result<()> {
    let definition = adapter.spec();
    let kind = definition.kind;
    let login_env = login.env(&crate::agents::ambient_env());
    match preflight_hooks(adapter, &login_env, TurnLifecycleNeed::Required) {
        Ok(()) => {}
        Err(HookPreflightErr::TurnLifecycleUnsupported { reason }) => bail!(
            "`rimz agents -p` cannot supervise {kind}: a verified executable turn-lifecycle signal is required; {}",
            reason
        ),
        Err(HookPreflightErr::HooksMissing) => bail!(
            "`rimz agents -p` requires {kind} hooks so the supervised turn can report completion; run `rimz hooks install {kind}`"
        ),
        Err(HookPreflightErr::HooksUntrusted { hooks, fix }) => bail!(
            "{kind} hooks are installed but not trusted ({}); {}",
            hooks,
            fix
        ),
        Err(HookPreflightErr::HooksDisabled { reason, fix }) => {
            bail!("`rimz agents -p` cannot supervise {kind}: {reason}; {fix}")
        }
    }
    match trust::preflight_supervised_dir(
        adapter,
        login,
        &login_env,
        &launch.cwd,
        launch.repo_root.as_deref(),
    ) {
        Ok(()) => Ok(()),
        Err(error @ crate::agents::LaunchDirRefusal::Home { .. }) => bail!("{error}; {home_fix}"),
        Err(error) => bail!("`rimz agents -p` supervised launch refused: {error}"),
    }
}

fn preflight_launch_blocker(
    adapter: &AgentDefinition,
    process: &crate::harness::launch::CompiledAgentProcess,
    cwd: &Path,
) -> Result<()> {
    if let Some(error) =
        adapter.launch_blocker(cwd, &process.effective_env(), &process.provider_argv)
    {
        return Err(error.into());
    }
    Ok(())
}

struct CreatedTreeGuard {
    launch: Option<crate::worktree::LaunchCheckout>,
    hooks: crate::config::WorktreeHooks,
}

impl CreatedTreeGuard {
    fn arm(launch: &crate::worktree::LaunchCheckout, hooks: &crate::config::WorktreeHooks) -> Self {
        let launch =
            (launch.created.is_some() && launch.generated_name().is_some()).then(|| launch.clone());
        Self {
            launch,
            hooks: hooks.clone(),
        }
    }

    fn disarm(&mut self) {
        self.launch = None;
    }
}

impl Drop for CreatedTreeGuard {
    fn drop(&mut self) {
        if let Some(launch) = self.launch.take() {
            checkout::discard_created_tree(&launch, &self.hooks);
        }
    }
}

/// A subagent run's resolved deadline ladder, as its run record stores it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct DeadlineLadder {
    pub(super) timeout: Duration,
    pub(super) warn: Vec<Duration>,
    pub(super) grace: Duration,
}

/// Resolve a subagent launch's ladder: the launch's own values, then the definition's timeout,
/// then `[agents.subagents]`. Warn offsets are kept only strictly inside the final timeout,
/// longest first, since the deadline check trusts the stored list.
pub(super) fn resolve_deadline_ladder(
    seat_timeout: Option<Duration>,
    request_warn: Option<&[Duration]>,
    request_grace: Option<Duration>,
    definition_timeout: Option<Duration>,
    defaults: &crate::config::SubagentsConfig,
    now: jiff::Timestamp,
) -> Result<DeadlineLadder> {
    let parse = |raw: &str, key: &str| {
        crate::utils::time::parse_compact_duration(raw)
            .with_context(|| format!("parsing agents.subagents.{key}"))
    };
    let timeout = match seat_timeout.or(definition_timeout) {
        Some(timeout) => timeout,
        None => parse(&defaults.timeout, "timeout")?,
    };
    let mut warn = match request_warn {
        Some(warn) => warn.to_vec(),
        None => defaults
            .warn
            .iter()
            .map(|offset| parse(offset, "warn"))
            .collect::<Result<_>>()?,
    };
    warn.retain(|offset| !offset.is_zero() && *offset < timeout);
    warn.sort_unstable_by(|a, b| b.cmp(a));
    warn.dedup();
    let grace = match request_grace {
        Some(grace) => grace,
        None => parse(&defaults.grace, "grace")?,
    };
    now.checked_add(timeout)
        .and_then(|deadline| deadline.checked_add(grace))
        .context("computing subagent kill deadline")?;
    Ok(DeadlineLadder {
        timeout,
        warn,
        grace,
    })
}

struct ResolvedSubagentRequest<'a> {
    spec: std::borrow::Cow<'a, str>,
    embedded: crate::harness::plan::EmbeddedAdmission<'a>,
}

fn resolve_subagent_request<'a>(
    raw: &'a str,
    caller: Option<&'a AgentState>,
    effective: &crate::config::effective::LaunchAgents,
    commands: &crate::config::CommandsConfig,
) -> std::result::Result<ResolvedSubagentRequest<'a>, String> {
    let referrer = crate::config::ProfileReferrer::for_caller(
        caller.and_then(|caller| caller.profile.as_deref()),
        caller.map(|caller| caller.kind.as_str()),
        |workflow| effective.is_repo_workflow(workflow),
    );
    let caller_workflow = match referrer {
        crate::config::ProfileReferrer::RepoWorkflow(workflow)
        | crate::config::ProfileReferrer::MachineWorkflow(workflow) => Some(workflow),
        _ => None,
    };
    let raw_admission = caller_workflow.map_or(
        crate::harness::plan::EmbeddedAdmission::None,
        crate::harness::plan::EmbeddedAdmission::Workflow,
    );
    raw_admission.check_spec(raw)?;

    if let Some(resolved) = crate::harness::subagent_policy::admitted_request_spec(
        referrer, raw, caller, effective, commands,
    ) {
        let embedded = match crate::config::split_profile_key(resolved.as_ref()) {
            crate::config::ProfileKey::Workflow { .. } => caller_workflow.map_or(
                crate::harness::plan::EmbeddedAdmission::Any,
                crate::harness::plan::EmbeddedAdmission::Workflow,
            ),
            crate::config::ProfileKey::Repo(_) => crate::harness::plan::EmbeddedAdmission::Any,
            crate::config::ProfileKey::Machine(_) => {
                crate::harness::plan::EmbeddedAdmission::Machine
            }
        };
        return Ok(ResolvedSubagentRequest {
            spec: resolved,
            embedded,
        });
    }

    let spec = crate::config::qualify_profile_spec(
        referrer,
        crate::config::effective::ProfileScope::Subagents,
        raw,
        effective,
        commands,
    );
    let embedded = match (referrer, caller_workflow) {
        _ if spec.as_ref() != raw && raw_admission.check_spec(spec.as_ref()).is_err() => {
            crate::harness::plan::EmbeddedAdmission::Any
        }
        (_, Some(workflow)) => crate::harness::plan::EmbeddedAdmission::Workflow(workflow),
        (crate::config::ProfileReferrer::Machine, None) => {
            crate::harness::plan::EmbeddedAdmission::Machine
        }
        _ => crate::harness::plan::EmbeddedAdmission::None,
    };
    Ok(ResolvedSubagentRequest { spec, embedded })
}

#[cfg(test)]
mod tests;
