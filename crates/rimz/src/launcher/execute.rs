use super::*;
use crate::harness::run::RunCancellation;
use crate::harness::run_wake::{ExpectedRunFrame, RunWaiter};
use crate::store::run::RunRecord;
use crate::store::writer::{AgentLaunchName, LaunchLogin};
use std::sync::Mutex;
use std::time::Duration;

pub struct SupervisedContext {
    pub root: Option<PathBuf>,
    pub worktree_existing_command: Option<String>,
    pub machine: Arc<crate::config::MachineConfig>,
    pub mux: Option<crate::ids::MuxName>,
    pub recovery: crate::room::AttendedRecovery,
    pub completion: RunCompletion,
}

#[derive(Clone)]
pub enum RunCompletion {
    Detached,
    Watched {
        cancellation: RunCancellation,
        install_interrupts: fn(RunCancellation) -> Result<()>,
        termination: Option<Arc<Mutex<Option<crate::harness::check_run::CheckSignalGuard>>>>,
    },
}

#[derive(Clone)]
pub struct LeaderRun {
    pub resume: Option<crate::ids::AgentSessionId>,
    pub lifecycle: crate::store::run::RunLifecycle,
    pub keep: bool,
    pub report_to: ReportTo,
    pub timeout: Option<Duration>,
    pub retry_of: Option<crate::RunId>,
    pub cleanup: bool,
    pub subagent: bool,
    pub warn: Vec<Duration>,
    pub grace: Option<Duration>,
    pub loop_task: Option<String>,
    /// The loop fire this launch was made under, stamped on its run and on every cell.
    pub loop_fire: Option<crate::ids::FireId>,
    /// The booking chain of the loop fire behind a workflow step's launch, stamped on every
    /// cell.
    pub loop_booked_by: Vec<crate::agents::LaunchedBy>,
    pub loop_on: Option<crate::config::CheckOn>,
    /// The step of a script's run this launch is made for, stamped on its run.
    pub workflow_step: Option<crate::store::workflow_run::Pin>,
    pub reminder_section: Option<crate::harness::launch::ReminderSection>,
    pub reader: Option<String>,
    pub response_receipt: bool,
    /// When this run's first attempt launched; none before it opens. A retry's call record
    /// takes its deadline from then, so no attempt moves the launch's deadline.
    pub launched_at: Option<jiff::Timestamp>,
    pub completion: RunCompletion,
}

pub struct PreparedLaunch {
    pub(super) state: PreparedState,
    pub(super) leader_run: Option<LeaderRun>,
}

impl PreparedLaunch {
    pub fn accepted_seat(&self) -> Option<&crate::harness::seat::SeatRequest> {
        match &self.state {
            PreparedState::Ready(fresh) => fresh.accepted_seat.as_ref(),
            PreparedState::Layout(_) => None,
        }
    }
}

pub(super) enum PreparedState {
    Layout(Box<PreparedLayout>),
    Ready(Box<FreshLaunch>),
}

pub(super) enum SettledLayout {
    Fresh(Box<FreshLaunch>),
    Handled(LaunchOutcome),
}

#[derive(Clone)]
pub(super) struct FreshLaunch {
    pub(super) context: LaunchContext,
    pub(super) layout: LayoutSpec,
    pub(super) launch: crate::worktree::LaunchCheckout,
    pub(super) checkout: Option<String>,
    pub(super) name: Option<String>,
    pub(super) generated_name: Option<String>,
    pub(super) team: Option<(String, crate::config::Team)>,
    pub(super) lane: crate::ids::Lane,
    pub(super) logins: Vec<LoginName>,
    pub(super) managed_launches: Vec<crate::agents::ManagedLaunchState>,
    pub(super) ancestry: Option<LaunchAncestry>,
    pub(super) focus: LaunchFocus,
    pub(super) prompt: Option<String>,
    pub(super) prompt_index: Option<usize>,
    pub(super) leader_index: Option<usize>,
    pub(super) placement: Placement,
    pub(super) pick_session: bool,
    pub(super) reminder_section: Option<crate::harness::launch::ReminderSection>,
    pub(super) loop_task: Option<String>,
    /// The booking chain of the loop fire behind a launch no run of the fire owns.
    pub(super) loop_booked_by: Vec<crate::agents::LaunchedBy>,
    pub(super) loop_on: Option<crate::config::CheckOn>,
    /// The loop fire a room launch was made under, stamped on every cell.
    pub(super) loop_fire: Option<crate::ids::FireId>,
    pub(super) description: Option<String>,
    pub(super) report: Option<bool>,
    pub(super) report_to: ReportTo,
    pub(super) cleanup_worktree: bool,
    pub(super) force_new_tab: bool,
    pub(super) agent_shell_persistence: crate::harness::launch::AgentShellPersistence,
    pub(super) room: Option<Arc<RoomContext>>,
    pub(super) recovery: crate::room::AttendedRecovery,
    pub(super) entry: RoomEntry,
    pub(super) soft_name: bool,
    pub(super) throttle_turn: Option<crate::harness::throttle::Turn>,
    pub(super) launch_reservations: Option<crate::harness::throttle::LaunchReservationGuard>,
    pub(super) fallback_assist: Option<crate::harness::assist_log::Assist>,
    pub(super) call: Option<crate::harness::call::CallSpec>,
    pub(super) history: Option<super::history::HistoryCandidate>,
    pub(super) accepted_seat: Option<crate::harness::seat::SeatRequest>,
    pub(super) named_worktree_lane: bool,
    pub(super) fill: Option<fill::FillExecution>,
}

pub struct OpenedRun {
    pub record: RunRecord,
    pub waiter: Option<RunWaiter>,
    pub response_path: Option<PathBuf>,
    pub workspace: crate::ResolvedWorkspace,
    pub store: crate::Store,
    pub room: Arc<RoomContext>,
    pub owns_checkout_lifecycle: bool,
    next: Box<FreshLaunch>,
    leader: LeaderRun,
}

impl OpenedRun {
    pub fn retry(mut self, prompt: String, retry_of: crate::RunId) -> PreparedLaunch {
        self.next.prompt = Some(prompt);
        self.next.soft_name = true;
        self.leader.retry_of = Some(retry_of);
        PreparedLaunch {
            state: PreparedState::Ready(self.next),
            leader_run: Some(self.leader),
        }
    }
}

pub fn execute(
    prepared: PreparedLaunch,
    interaction: &mut dyn Interaction,
) -> Result<LaunchOutcome> {
    let fresh = match prepared.state {
        PreparedState::Ready(fresh) => fresh,
        PreparedState::Layout(layout) => match settle_layout(*layout, interaction)? {
            SettledLayout::Fresh(fresh) => fresh,
            SettledLayout::Handled(outcome) => return Ok(outcome),
        },
    };
    execute_fresh(*fresh, prepared.leader_run, interaction)
}

fn budget_gate(fresh: &FreshLaunch, scope: bool) -> Option<String> {
    for (index, cell) in fresh.layout.agent_cells().enumerate() {
        let login = crate::ids::LoginKey {
            kind: cell.kind.clone(),
            name: fresh.logins[index].clone(),
        };
        if let Some(binding) = fresh
            .managed_launches
            .get(index)
            .and_then(|state| state.binding())
            && let Some(reason) = crate::agents::provider_budget_gate(
                fresh.context.store.runtime_paths(),
                &login,
                binding,
                jiff::Timestamp::now(),
            )
        {
            return Some(reason);
        }
        if scope
            && let Some(reason) = crate::harness::budget::scope_gate(
                fresh.context.store.runtime_paths(),
                fresh.context.store.paths(),
                Some(&login),
                &fresh.context.machine,
                jiff::Timestamp::now(),
            )
        {
            return Some(reason);
        }
    }
    None
}

fn execute_fresh(
    mut fresh: FreshLaunch,
    leader: Option<LeaderRun>,
    interaction: &mut dyn Interaction,
) -> Result<LaunchOutcome> {
    if fresh.room.is_none() && matches!(fresh.entry, RoomEntry::Birth) {
        let mux = crate::mux::auto_detect_backend(fresh.context.mux)?;
        let mut room = RoomContext::from_resolved(
            &fresh.context.workspace,
            fresh.context.machine.clone(),
            mux,
        )?
        .with_agent_shell_persistence(fresh.agent_shell_persistence);
        if let Some(reason) = budget_gate(&fresh, false) {
            return Ok(LaunchOutcome::BudgetExceeded { reason });
        }
        let birth = room.birth(crate::room::RoomBirth::supervised(
            fresh.launch.cwd.clone(),
            fresh.recovery,
        ));
        let reset = match &birth {
            Ok(birth) => birth.reset.as_ref(),
            Err(error) => error
                .downcast_ref::<crate::room::ResetRecoveryError>()
                .map(|error| &error.report),
        };
        if let Some(report) = reset {
            interaction.notice(Notice::RoomReset {
                session: room.session_name(),
                report,
            })?;
        }
        let birth = birth?;
        for warning in birth.skipped {
            interaction.notice(Notice::Warning(&format!(
                "rimz: warning: {}",
                warning.message
            )))?;
        }
        if let Some(warning) = birth.deferred_sidebar_warning {
            interaction.notice(Notice::Warning(&format!("rimz: warning: {warning}")))?;
        }
        fresh.context.workspace.session_name = room.session_name().to_owned();
        fresh.room = Some(Arc::new(room));
    }
    if leader.is_some()
        && let Some(reason) = budget_gate(&fresh, true)
    {
        return Ok(LaunchOutcome::BudgetExceeded { reason });
    }
    let room = fresh
        .room
        .as_ref()
        .context("prepared launch has no room")?
        .clone();
    open_fresh(fresh, leader, interaction, room.backend())
}

/// The seats of a launch's call record, its leader (`identities[leader]`) first.
fn call_seats(
    identities: &[crate::store::writer::AgentLaunchIdentity],
    leader: usize,
) -> Vec<crate::store::call::Seat> {
    let seat = |identity: &crate::store::writer::AgentLaunchIdentity| crate::store::call::Seat {
        kind: identity.kind.clone(),
        launch_id: identity.launch_id().clone(),
    };
    let leader = identities.get(leader);
    leader
        .into_iter()
        .chain(
            identities
                .iter()
                .filter(|identity| Some(*identity) != leader),
        )
        .map(seat)
        .collect()
}

fn open_fresh(
    mut fresh: FreshLaunch,
    leader: Option<LeaderRun>,
    interaction: &mut dyn Interaction,
    backend: &dyn crate::mux::MuxBackend,
) -> Result<LaunchOutcome> {
    let room = fresh.room.as_ref().context("prepared launch has no room")?;
    let workspace = &fresh.context.workspace;
    let store = &fresh.context.store;
    let cwd = &fresh.launch.cwd;
    let leader_index = fresh.leader_index.unwrap_or(0);
    if let (Some(call), Some(index)) = (&fresh.call, fresh.prompt_index)
        && let Some(cell) = fresh.layout.agent_cells().nth(index)
        && let Some(adapter) = crate::agents::find_definition(&cell.kind)
    {
        fresh.prompt = fresh
            .prompt
            .take()
            .map(|prompt| super::resolve::call_prompt(prompt, call, adapter, cell));
    }
    let (mut record, writes_result_file) = leader
        .as_ref()
        .map(|leader| {
            let cell = fresh
                .layout
                .agent_cells()
                .nth(leader_index)
                .context("run-bearing launch has no leader cell")?;
            let adapter = crate::agents::find_definition(&cell.kind)
                .context("run-bearing launch has no agent definition")?;
            let prompt = fresh.prompt.as_deref().unwrap_or_default();
            let action = match &leader.resume {
                Some(session) => crate::harness::launch::ExecAction::Resume {
                    session_id: session.to_string(),
                    extra_args: cell.args.clone(),
                },
                None => crate::harness::launch::ExecAction::Launch {
                    prompt: Some(prompt.to_owned()),
                    extra_args: cell.args.clone(),
                },
            };
            crate::harness::launch::compile_provider_argv(
                adapter,
                cell.kind.as_str(),
                &action,
                cwd,
            )?;
            let mut record = RunRecord::new(
                workspace.workspace_id.clone(),
                cell.kind.clone(),
                cell.launch.mode.unwrap_or(PermissionMode::Auto),
                prompt.to_owned(),
                cwd.clone(),
            );
            record.lifecycle = leader.lifecycle;
            record.keep = leader.keep;
            record.self_cleanup = leader.cleanup;
            record.report_to = leader.report_to;
            record.subagent = leader.subagent;
            record.budget.clone_from(&cell.launch.budget);
            if leader.subagent {
                record.deadline_at = leader
                    .timeout
                    .map(|timeout| record.started_at.checked_add(timeout))
                    .transpose()
                    .context("computing supervised run deadline")?;
                record.timeout = leader.timeout;
                record.warn.clone_from(&leader.warn);
                record.grace = leader.grace.filter(|grace| !grace.is_zero());
            }
            record.retry_of.clone_from(&leader.retry_of);
            record.loop_task.clone_from(&leader.loop_task);
            record.loop_fire.clone_from(&leader.loop_fire);
            record.workflow_step.clone_from(&leader.workflow_step);
            record.reader.clone_from(&leader.reader);
            // A read-only child, and one whose launch text rides its prompt (composed before
            // it has a name), keep their final reply as their result.
            let writes_result_file = leader.subagent
                && cell.launch.mode != Some(PermissionMode::Plan)
                && cell
                    .tools
                    .as_ref()
                    .is_none_or(|tools| tools.iter().any(|tool| tool == "Write"))
                && super::resolve::launch_text_delivered(adapter, cell);
            Ok::<_, anyhow::Error>((record, writes_result_file))
        })
        .transpose()?
        .unzip();
    let mut requests = launch_identity_requests(
        &fresh.layout,
        fresh.name.as_deref(),
        fresh
            .generated_name
            .as_deref()
            .or_else(|| fresh.launch.generated_name()),
        fresh.team.as_ref().map(|(name, _)| name.as_str()),
        Some(&fresh.lane),
        fresh.prompt.as_deref().zip(fresh.prompt_index),
        None,
        fresh.ancestry.as_ref(),
    )?;
    for (index, (request, login)) in requests.iter_mut().zip(&fresh.logins).enumerate() {
        request.login = LaunchLogin::Pinned(login.clone());
        request.launch.checkout.clone_from(&fresh.checkout);
        request.launch.loop_booked_by.clone_from(
            leader
                .as_ref()
                .map_or(&fresh.loop_booked_by, |leader| &leader.loop_booked_by),
        );
        request.launch.loop_on = leader
            .as_ref()
            .map_or(fresh.loop_on, |leader| leader.loop_on);
        request.launch.loop_fire.clone_from(
            leader
                .as_ref()
                .map_or(&fresh.loop_fire, |leader| &leader.loop_fire),
        );
        if super::has_report_recipient(&request.launch) {
            request.launch.report_to = leader
                .as_ref()
                .map_or(fresh.report_to, |leader| leader.report_to);
        }
        if leader.is_some() {
            if fresh.soft_name
                && let AgentLaunchName::Explicit(name) = &request.name
            {
                request.name = AgentLaunchName::Soft(name.clone());
            }
            if index == leader_index {
                request.run_id = record.as_ref().map(|record| record.run_id.clone());
            }
        }
    }
    if let Some(index) = fresh.prompt_index {
        // A task's workflow step, and a launch made under a fire, launch their leader as that
        // task's agent; a taskless workflow step's leader carries none.
        let task = match &leader {
            None => fresh.loop_task.clone(),
            Some(leader) => leader.loop_task.clone(),
        };
        if leader.is_none() || task.is_some() {
            requests[index].launch.loop_task = task;
        }
    }
    let report_without_recipient = fresh.report == Some(true)
        && !requests
            .iter()
            .any(|request| super::has_report_recipient(&request.launch));
    let title_parents = if matches!(
        fresh.ancestry.as_ref(),
        Some(LaunchAncestry::Subagent { .. })
    ) {
        store.runtime_projection(crate::RuntimeScope::Audit)?.agents
    } else {
        Vec::new()
    };
    let scope = AgentLaunchScope {
        session_name: workspace.session_name.clone(),
        cwd: cwd.clone(),
        branch: fresh.launch.branch.clone(),
        description: fresh.description.clone(),
    };
    let batch =
        if let Some((team_name, _)) = fresh.team.as_ref().filter(|_| fresh.named_worktree_lane) {
            let expected = match &fresh.fill {
                Some(fill) => fill.expected_seats.clone(),
                None => requests
                    .iter()
                    .map(|request| {
                        (
                            request.launch.role.clone(),
                            request.launch.launch_ordinal,
                            false,
                        )
                    })
                    .collect(),
            };
            store.begin_agent_launch_batch_checked(&requests, scope, |agents, now| {
                fill::check_seats(agents, cwd, team_name, &expected, now)
            })?
        } else {
            store.begin_agent_launch_batch(&requests, scope)?
        };
    if let Some(reservations) = fresh.launch_reservations.take()
        && let Err(error) = reservations.commit()
    {
        let _ = store.fail_agent_launch_batch(&batch);
        return Err(anyhow::Error::from(error));
    }
    for cell in fresh.layout.agent_cells_mut() {
        cell.seat_id = None;
    }
    let launched_at = leader
        .as_ref()
        .and_then(|leader| leader.launched_at)
        .unwrap_or_else(jiff::Timestamp::now);
    if let Some(call) = &fresh.call
        && let Err(error) = call.publish(
            store.paths(),
            call_seats(batch.identities(), leader_index),
            launched_at,
        )
    {
        let _ = store.fail_agent_launch_batch(&batch);
        return Err(anyhow::Error::from(error).context("recording the call"));
    }
    if let Some(turn) = &fresh.throttle_turn {
        turn.report_launch(
            &workspace.workspace_id,
            &batch.identities()[leader_index].agent_id,
        );
    }
    if let (Some(leader), Some(record), Some(true)) = (&leader, &mut record, writes_result_file) {
        let identity = &batch.identities()[leader_index];
        // The unit `launch_plan::temp_owner` resolves at compile: a launched child's is its
        // launcher's, anyone else's its own.
        let owner = match &fresh.ancestry {
            Some(LaunchAncestry::Subagent { .. }) => leader.reader.as_deref(),
            _ => Some(identity.name.as_str()),
        };
        let path = store
            .paths()
            .temp_unit_dir(owner)
            .join(format!("{}.output", identity.name));
        crate::harness::run::result_file::remove(&path);
        record.result_file = Some(path);
    }
    let peer = if leader.is_none() {
        prepare_peer_prompt(store, batch.identities(), cwd, fresh.report_to).inspect_err(|_| {
            let _ = store.fail_agent_launch_batch(&batch);
        })?
    } else {
        None
    };
    let fail_peer = || {
        if let Some((peer, _)) = &peer {
            match crate::harness::run::fail_peer_run(store, peer, "peer launch failed") {
                Ok(Some(_)) => {
                    if let Some((_, launcher)) = crate::harness::fleet::report_recipient(peer) {
                        crate::harness::orphan_sweep::spawn_digest_helper(
                            store.runtime_paths(),
                            launcher.clone(),
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "could not fail peer launch run"),
            }
        }
    };
    let in_place = fresh.placement == Placement::SamePane && leader.is_none();
    let reminder_section = fresh
        .call
        .as_ref()
        .and_then(crate::harness::call::CallSpec::reminder)
        .or_else(|| fresh.reminder_section.clone());
    let mut panes = compile_layout_panes(
        &fresh.layout,
        LayoutPaneParams {
            runtime: store.runtime_paths(),
            cwd,
            cleanup_worktree: fresh.cleanup_worktree && fresh.launch.owns_checkout_lifecycle(),
            in_place,
            pick_session: fresh.pick_session,
            resume_seeds: None,
            launch_identities: batch.identities(),
            agents: &title_parents,
            reminder_section: reminder_section.as_ref(),
            leader_run: leader
                .as_ref()
                .zip(record.as_ref())
                .map(|(leader, record)| crate::harness::plan::LayoutRunParams {
                    run_id: &record.run_id,
                    resume: leader.resume.as_ref(),
                    leader_index,
                    managed_launch: fresh.managed_launches.get(leader_index),
                    cleanup: leader.cleanup,
                    subagent: leader.subagent,
                    result_file: record.result_file.as_deref(),
                }),
        },
    )
    .inspect_err(|_| {
        let _ = store.fail_agent_launch_batch(&batch);
        fail_peer();
    })
    .map_err(|err| match &fresh.fill {
        Some(fill) => fill.attach_kept_live(err, fresh.prompt.is_some()),
        None => err,
    })?;
    panes.focused_pane = team_leader_pane(&fresh.layout);
    let waiter = if let (Some(leader), Some(record)) = (&leader, &mut record) {
        let identity = &batch.identities()[leader_index];
        record.agent_name = Some(identity.name.clone());
        record.launch_id = Some(identity.launch_id().clone());
        publish_run(store, record, &leader.completion)?
    } else {
        None
    };
    if fresh.pick_session && in_place {
        interaction.notice(Notice::PickerReceipt {
            kind: batch.identities()[0].kind.as_str(),
            lane: &fresh.lane,
        })?;
    }
    let channel = fresh.lane.pin_name();
    let channel = channel.as_ref().map(LaneName::as_str);
    // A `stay: false` call's background run is a peer's launch, so its tab is titled as a peer's;
    // a blocking `-p` run keeps a run's title.
    let call_run = fresh
        .call
        .as_ref()
        .is_some_and(|call| call.stay == crate::harness::block::Stay::TurnEnd)
        && leader
            .as_ref()
            .is_some_and(|leader| matches!(leader.completion, RunCompletion::Detached));
    let title = if let Some(leader) = leader.as_ref().filter(|_| !call_run) {
        leader.loop_task.as_ref().map_or_else(
            || {
                placement::run_tab_title(
                    store,
                    channel,
                    leader.subagent,
                    &batch.identities()[leader_index].kind,
                )
            },
            |task| format!("loop {task}"),
        )
    } else {
        channel.map_or_else(
            || {
                crate::harness::spec::default_tab_title(
                    &fresh.layout,
                    fresh.launch.worktree_name.as_deref(),
                    fresh.team.as_ref().map(|(name, _)| name.as_str()),
                )
            },
            |channel| format!("#{channel}"),
        )
    };
    let placement = PlacementRequest {
        placement: fresh.placement,
        mux: room.mux_name(),
        tab_anchor: if let Some(anchor) =
            fresh.fill.as_ref().and_then(|fill| fill.tab_anchor.clone())
        {
            Some(anchor)
        } else if leader.is_some() {
            crate::mux::own_pane_id(room.mux_name())
        } else {
            placement::resolve_tab_anchor(
                fresh.placement,
                fresh.team.is_some(),
                crate::mux::own_pane_id(room.mux_name()),
                checkout::pinned_room_root().as_deref(),
                &workspace.project_root,
            )
        },
        cwd: cwd.clone(),
        title,
        panes,
        sidebar: room.sidebar_options(cwd),
        identity_env: crate::room::pane_identity_env(
            workspace,
            fresh.checkout.as_deref().map(Path::new).unwrap_or(cwd),
            channel,
        ),
        focus: fresh.focus,
        errors: if leader.is_some() {
            PlacementErrors {
                new_tab: "opening run pane",
                new_pane: "opening run pane",
                same_pane: "opening run pane",
            }
        } else {
            LAUNCH_PLACEMENT_ERRORS
        },
    };
    let mut history = fresh.history.take();
    let is_retry = leader
        .as_ref()
        .is_some_and(|leader| leader.retry_of.is_some());
    let mut record_opened = || {
        crate::harness::assist_log::record_tier_fallbacks(batch.identities());
        if !is_retry {
            crate::harness::assist_log::record_middleware_changes(batch.identities());
        }
        history::record_launch_history(history.take());
    };
    let opened = if let (Some(leader), Some(record)) = (&leader, &record) {
        placement::execute_run(
            backend,
            workspace,
            store,
            &batch,
            placement,
            &record.run_id,
            fresh.force_new_tab,
            leader.subagent,
            record_opened,
        )
    } else {
        placement::execute(backend, store, &batch, placement, interaction, |_| {
            record_opened()
        })
    };
    opened
        .inspect_err(|error| {
            fail_peer();
            if let Some(record) = &record {
                let _ = crate::harness::run::fail_if_nonterminal(
                    store.paths(),
                    store.runtime_paths(),
                    &record.run_id,
                    &failure_message(error),
                );
                let _ = store.fail_agent_launch_batch(&batch);
            }
        })
        .map_err(|err| match &fresh.fill {
            Some(fill) => fill.attach_kept_live(err, false),
            None => err,
        })?;
    let opened_fill = fresh
        .fill
        .take()
        .map(|fill| fill::finish_opened(fill, workspace, backend, store, interaction))
        .transpose()?;
    if let Some(assist) = fresh.fallback_assist.take() {
        crate::harness::assist_log::append(&crate::harness::assist_log::AssistRecord {
            at: jiff::Timestamp::now(),
            assist,
        });
    }
    let run = record.zip(leader).map(|(record, mut leader)| {
        leader.launched_at = Some(launched_at);
        OpenedRun {
            response_path: leader
                .response_receipt
                .then(|| crate::harness::run::response_path(store.paths(), &record))
                .flatten(),
            record,
            waiter,
            workspace: workspace.clone(),
            store: store.clone(),
            room: room.clone(),
            owns_checkout_lifecycle: fresh.launch.owns_checkout_lifecycle(),
            next: Box::new(fresh.clone()),
            leader,
        }
    });
    Ok(LaunchOutcome::Opened(Box::new(OpenedLayout {
        identities: batch.identities().to_vec(),
        leader_index: fresh.leader_index,
        team: fresh.team,
        lane: fresh.lane.clone(),
        cwd: fresh.launch.cwd,
        in_place,
        pick_session: fresh.pick_session,
        peer: peer.map(|(_, run)| run),
        run,
        report_without_recipient,
        fill: opened_fill,
    })))
}

fn failure_message(error: &anyhow::Error) -> String {
    let mut messages: Vec<String> = Vec::new();
    for cause in error.chain() {
        let message = cause.to_string();
        let message = message.trim();
        if !messages.last().is_some_and(|last| last.contains(message)) {
            messages.push(message.to_owned());
        }
    }
    messages.join(": ")
}

fn publish_run(
    store: &crate::Store,
    record: &RunRecord,
    completion: &RunCompletion,
) -> Result<Option<RunWaiter>> {
    let waiter = match completion {
        RunCompletion::Detached => None,
        RunCompletion::Watched {
            cancellation,
            termination,
            install_interrupts,
        } => {
            install_interrupts(cancellation.clone())?;
            let waiter = RunWaiter::bind(
                store.runtime_paths(),
                ExpectedRunFrame {
                    workspace_id: record.workspace_id.clone(),
                    run_id: record.run_id.clone(),
                },
                cancellation.clone(),
            )
            .context("binding run socket")?;
            if let Some(slot) = termination {
                *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(
                    crate::harness::check_run::cancel_run_on_sigterm(cancellation.clone())?,
                );
            }
            Some(waiter)
        }
    };
    crate::harness::run::create(store.paths(), record).context("recording run")?;
    Ok(waiter)
}

#[cfg(test)]
pub(super) fn open_fresh_for_test(
    fresh: FreshLaunch,
    leader: Option<LeaderRun>,
    interaction: &mut dyn Interaction,
    backend: &dyn crate::mux::MuxBackend,
) -> Result<LaunchOutcome> {
    open_fresh(fresh, leader, interaction, backend)
}

#[cfg(test)]
mod tests;
