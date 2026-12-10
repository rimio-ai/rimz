//! The production `Room` of a script's run: it reads the room's facts for the engine and
//! carries out its acts through the shared launcher, the tree stop, and the detached helper
//! spawn. `harness::workflow_run` decides; this room prints nothing and asks no one.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde_json::Value;

use super::start_gate;
use super::stop::{self, StopRoom};
use super::{LaunchOutcome, Preparation, Unattended};
use crate::harness::block::{self, BlockName, Caller};
use crate::harness::throttle::{AccountAmendment, StepGate, Turn};
use crate::harness::workflow_run::{
    Admit, LaunchEnding, Launched, Look, Pin, Room, Seen, StepFacts,
};
use crate::ids::{RunId, WorkflowRunId};
use crate::store::run::{ReportTo, RunLifecycle, RunRecord, RunStatus};
use crate::store::workflow_run::{
    Ending, Process, Record, Starter, StepAgent, StepAgents, StepSeat, TimeoutAgent, TimeoutChild,
    TimeoutChildKind, TimeoutChildStop, TimeoutSnapshot, is_seat_launch, seat_launch,
};
use crate::{ResolvedWorkspace, RuntimePaths, StatePaths, Store};

/// A profile's `headroom` clause, by the profile's name.
type Headroom = (String, String);

/// One seat a call opens: its provider kind, its account (none for the room's), and its
/// profile's `headroom` clause.
struct Seat {
    kind: crate::ids::AgentKind,
    account: Option<crate::ids::LoginName>,
    headroom: Option<Headroom>,
}

/// The seats a call of `block` with `object` opens, resolved as `WorkflowRoom::open` resolves
/// its launch (an agent call's `harness` and `model` included), each with the account its launch
/// pins and its profile's `headroom` clause.
fn seats(
    effective: &crate::config::effective::LaunchAgents,
    machine: &crate::config::MachineConfig,
    block: BlockName,
    object: &Value,
    workflow: Option<&str>,
) -> Result<Vec<Seat>> {
    let key = if block == BlockName::Team {
        "team"
    } else {
        "profile"
    };
    let workflow = (block == BlockName::Agent).then_some(workflow).flatten();
    let raw_spec = object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let embedded = workflow.map_or(
        crate::harness::plan::EmbeddedAdmission::None,
        crate::harness::plan::EmbeddedAdmission::Workflow,
    );
    embedded.check_spec(raw_spec).map_err(anyhow::Error::msg)?;
    let (harness, model) = match block {
        BlockName::Agent => {
            let agent: block::Agent =
                block::parse(object.clone(), Caller::Script).map_err(anyhow::Error::msg)?;
            let harness = crate::agents::resolve_optional_harness(agent.harness.as_deref())?;
            let model = crate::harness::plan::normalized_preset_value(agent.model.as_deref());
            (harness, model)
        }
        _ => (None, None),
    };
    let resolved = crate::harness::plan::resolve_launch(
        effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some(raw_spec),
        &crate::config::Selection::new(&machine.tiers)
            .harness(harness)
            .model(model.as_deref()),
        embedded,
    )?;
    let seats = resolved
        .layout
        .agent_cells()
        .map(|cell| Seat {
            kind: cell.kind.clone(),
            account: cell.launch.login.clone(),
            headroom: crate::config::effective::resolve_seat_setting(
                cell.launch.profile.as_deref(),
                Some(cell.kind.as_str()),
                crate::config::effective::ProfileScope::Agents,
                &effective.profiles,
                &effective.subagent_profiles,
                |profile| profile.headroom.clone(),
            )
            .map(|clause| {
                let label = cell
                    .launch
                    .profile
                    .as_deref()
                    .map(|profile| crate::config::public_profile_name(profile).to_owned())
                    .unwrap_or_else(|| cell.kind.to_string());
                (label, clause)
            }),
        })
        .collect();
    Ok(seats)
}

/// The hold of the first seat whose profile's `headroom` clause a reading of the seat's own
/// provider and account finds short in `checkout`: a window no reading covers holds nothing. A
/// clause that does not parse refuses.
fn short_headroom(
    seats: &[Seat],
    checkout: &Path,
    windows: &crate::harness::when::WindowReadings<'_>,
) -> std::result::Result<Option<String>, String> {
    for seat in seats {
        let Some((profile, clause)) = &seat.headroom else {
            continue;
        };
        let expr = crate::harness::when::WhenExpr::parse(&[window_condition(clause)])
            .map_err(|error| format!("profile `{profile}` headroom `{clause}`: {error}"))?;
        let truth = crate::harness::when::evaluate(
            &expr,
            checkout,
            None,
            Some(&seat.kind),
            seat.account.as_ref(),
            windows,
        )
        .truth;
        if truth == Some(false) {
            return Ok(Some(format!(
                "profile `{profile}` waits for headroom {clause}"
            )));
        }
    }
    Ok(None)
}

/// A `headroom` clause in the condition grammar: each `<span>.left` key it reads becomes that
/// grammar's `window.<span>.left`.
fn window_condition(clause: &str) -> String {
    let key = |char: char| char.is_ascii_alphanumeric() || matches!(char, '.' | '_');
    let mut condition = String::with_capacity(clause.len());
    let mut rest = clause;
    while let Some(start) = rest.find(key) {
        condition.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(|char| !key(char)).unwrap_or(rest.len());
        let token = &rest[..end];
        if token.ends_with(".left") && !token.starts_with("window.") {
            condition.push_str("window.");
        }
        condition.push_str(token);
        rest = &rest[end..];
    }
    condition.push_str(rest);
    condition
}

/// The room of the run `run` in the workspace of `state`.
pub(crate) struct WorkflowRoom {
    state: StatePaths,
    run: WorkflowRunId,
    admitted: RefCell<Option<(Turn, Vec<AccountAmendment>)>>,
}

/// The room a call acts in, opened for that call.
struct Ctx {
    workspace: ResolvedWorkspace,
    store: Store,
}

impl WorkflowRoom {
    pub(crate) fn new(state: &StatePaths, run: &WorkflowRunId) -> Self {
        Self {
            state: state.clone(),
            run: run.clone(),
            admitted: RefCell::new(None),
        }
    }

    fn project_root(&self) -> Result<PathBuf> {
        Ok(crate::workspace::record::read(&self.state.workspace_record)?.project_root)
    }

    fn ctx(&self) -> Result<Ctx> {
        let workspace_id = self.state.workspace_id.clone();
        let no_room = || {
            crate::workspace::WorkspaceErr::NoRoom {
                location: format!("for workspace {workspace_id}"),
            }
            .to_string()
        };
        let record =
            crate::workspace::record::read(&self.state.workspace_record).with_context(no_room)?;
        let runtime = RuntimePaths::for_state(&self.state).context("preparing runtime paths")?;
        let store = Store::open_existing(self.state.clone(), runtime).with_context(no_room)?;
        let workspace = ResolvedWorkspace {
            workspace_id: workspace_id.clone(),
            project_root: record.project_root.clone(),
            cwd_project_root: None,
            root_class: record.root_class,
            worktree_root: record.project_root,
            worktree_branch: None,
            session_name: record.session_name,
            mux_hint: None,
        };
        Ok(Ctx { workspace, store })
    }

    fn pinned(&self, run: &WorkflowRunId) -> Result<Vec<(Pin, RunRecord)>> {
        Ok(crate::harness::run::list(&self.state)?
            .into_iter()
            .filter_map(|record| {
                let pin = record.workflow_step.clone().filter(|pin| &pin.run == run)?;
                Some((pin, record))
            })
            .collect())
    }

    fn build_open_request(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        pin: &Pin,
        owner: Option<&str>,
    ) -> std::result::Result<super::LayoutRequest, String> {
        let workflow = (block == BlockName::Agent).then_some(owner).flatten();
        let machine = crate::config::MachineConfig::load_lenient();
        let ctx = self.ctx().map_err(|error| format!("{error:#}"))?;
        let effective = workflow
            .map(|_| {
                crate::config::effective::load(&machine, &ctx.workspace.project_root)
                    .map_err(|error| format!("{error:#}"))
            })
            .transpose()?;
        let mut launch = layout_launch(
            block,
            object,
            base,
            workflow
                .zip(effective.as_ref())
                .map(|(workflow, effective)| (workflow, effective, &machine.agents.commands)),
        )?;
        let fire = self.task_fire();
        if let Some(fire) = &fire {
            if let (Some(evidence), Some(prompt)) = (&fire.evidence, launch.prompt.as_mut())
                && !prompt.trim().is_empty()
            {
                prompt.push_str("\n\n");
                prompt.push_str(evidence);
            }
            launch.loop_task = Some(fire.task.clone());
            launch.loop_fire = Some(fire.fire.clone());
            launch.loop_booked_by.clone_from(&fire.booked_by);
        }
        let team = block == BlockName::Team;
        let stay = launch
            .call
            .as_ref()
            .is_some_and(|call| call.stay != crate::harness::block::Stay::TurnEnd);
        let mux = crate::room::session::pick_mux_for_session(&ctx.workspace.session_name, None)
            .map_err(|error| format!("{:#}", error.source))?
            .mux;
        let cwd = launch.cwd.clone();
        let automation = self.step_stamp(block, object)?;
        let (throttle_turn, account_amendments) = self
            .admitted
            .borrow_mut()
            .take()
            .map_or((None, Vec::new()), |(turn, amendments)| {
                (Some(turn), amendments)
            });
        Ok(super::LayoutRequest {
            context: super::LaunchContext {
                workspace: ctx.workspace,
                store: ctx.store,
                machine,
                mux: Some(mux),
                root: None,
                channel: None,
            },
            launch,
            cwd,
            allow_in_place: false,
            entry: super::RoomEntry::Birth,
            starter: super::Starter::Workflow,
            automation: Some(automation),
            leader_run: Some(super::LeaderRun {
                resume: None,
                reminder_section: None,
                // A team keeps its leader's run until its board reads done, and an agent that
                // stays keeps its run until its session closes; any other agent's closes at a
                // clean turn end once nothing is owed (harness wakes, raised asks, schema
                // answers, or prompts).
                lifecycle: if team || stay {
                    RunLifecycle::Session
                } else {
                    RunLifecycle::Turn
                },
                keep: false,
                report_to: ReportTo::Nobody,
                timeout: None,
                retry_of: None,
                cleanup: !team && !stay,
                subagent: false,
                warn: Vec::new(),
                grace: None,
                loop_task: fire.as_ref().map(|fire| fire.task.clone()),
                loop_fire: fire.as_ref().map(|fire| fire.fire.clone()),
                loop_on: fire.as_ref().and_then(|fire| fire.on),
                loop_booked_by: fire.map(|fire| fire.booked_by).unwrap_or_default(),
                workflow_step: Some(pin.clone()),
                throttle_turn,
                reader: None,
                response_receipt: false,
                launched_at: None,
                completion: super::RunCompletion::Detached,
            }),
            embedded_workflow: workflow.map(str::to_owned),
            account_amendments,
        })
    }

    #[cfg(test)]
    pub(super) fn build_open_request_for_test(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        pin: &Pin,
        owner: Option<&str>,
    ) -> std::result::Result<super::LayoutRequest, String> {
        self.build_open_request(block, object, base, pin, owner)
    }

    /// A launch of an agent or team call as the script passed it: `Err` before anything opened.
    fn open(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        pin: &Pin,
        owner: Option<&str>,
    ) -> std::result::Result<Launched, String> {
        let request = self.build_open_request(block, object, base, pin, owner)?;
        let mut interaction = Unattended;
        let prepared =
            super::prepare_layout(request, &mut interaction).map_err(|error| {
                match error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<super::trust::TrustRefusal>())
                {
                    Some(refusal) => refusal.detail(),
                    None => format!("{error:#}"),
                }
            })?;
        let outcome = match prepared {
            Preparation::Prepared(prepared) => match super::execute(*prepared, &mut interaction) {
                Ok(outcome) => outcome,
                Err(error) => return Ok(Launched::Unknown(format!("{error:#}"))),
            },
            Preparation::Handled(outcome) => outcome,
        };
        Ok(match outcome {
            LaunchOutcome::Opened(opened) => match opened.run {
                Some(run) => Launched::Started {
                    launches: vec![run.record.run_id.to_string()],
                    handle: run.record.agent_name.map(|name| format!("@{name}")),
                },
                None => Launched::Unknown("the launch published no run".to_owned()),
            },
            LaunchOutcome::BudgetExceeded { reason } => Launched::Refused(reason),
            LaunchOutcome::Declined => Launched::Refused("the launch was declined".to_owned()),
            LaunchOutcome::Existing { .. } => Launched::Refused(
                "a cohort is already live in this checkout; nothing launched".to_owned(),
            ),
        })
    }

    /// The automation stamp of a launch the step calling `block` with `object` opens: the run's
    /// workflow, the step, and the run's depth, which the launch's own peers and children inherit.
    fn step_stamp(
        &self,
        block: BlockName,
        object: &Value,
    ) -> std::result::Result<crate::agents::Automation, String> {
        let record = crate::store::workflow_run::load(&self.state.workflow_run(&self.run))
            .map_err(|error| format!("{error:#}"))?
            .ok_or_else(|| format!("workflow run {} has no record", self.run))?;
        Ok(crate::agents::Automation::Workflow {
            workflow: record.origin.label(),
            step: block::summary(block, object),
            depth: Some(record.depth),
        })
    }

    /// The seats an agent or team call opens, each on the account it runs under.
    fn demand(&self, block: BlockName, object: &Value, owner: Option<&str>) -> Result<Vec<Seat>> {
        let machine = crate::config::MachineConfig::load_lenient();
        let project_root = self.project_root()?;
        let effective = crate::config::effective::load(&machine, &project_root)?;
        let workflow = (block == BlockName::Agent).then_some(owner).flatten();
        let room_logins = crate::agents::RoomLoginSet::resolve(
            &self.state.workspace_record,
            Some(&project_root),
            &machine,
        );
        seats(&effective, &machine, block, object, workflow)?
            .into_iter()
            .map(|mut seat| {
                let requested = seat.account.take().map_or(
                    crate::store::writer::LaunchLogin::RoomDefault,
                    crate::store::writer::LaunchLogin::Pinned,
                );
                seat.account = start_gate::forecast_account(
                    &seat.kind,
                    &requested,
                    &room_logins,
                    &machine.accounts,
                )?;
                Ok(seat)
            })
            .collect()
    }

    /// The run's record, and the loop fire that started it when one did.
    fn task_fire(&self) -> Option<TaskFire> {
        let record = crate::store::workflow_run::load(&self.state.workflow_run(&self.run))
            .ok()
            .flatten()?;
        match record.starter {
            Starter::Task {
                task,
                fire,
                evidence,
                booked_by,
                on,
                ..
            } => Some(TaskFire {
                task,
                fire,
                evidence,
                booked_by,
                on,
            }),
            Starter::Hand | Starter::Agent { .. } => None,
        }
    }

    /// The provider whose usage windows the run's `watch` reads, as the starting agent's own
    /// `watch` would: the agent that started it, or the agent that booked its task. A run
    /// started by hand reads none.
    fn starter_kind(&self) -> Option<crate::ids::AgentKind> {
        let record = crate::store::workflow_run::load(&self.state.workflow_run(&self.run))
            .ok()
            .flatten()?;
        match record.starter {
            Starter::Agent { kind, .. } => Some(kind),
            Starter::Task { booked_by, .. } => booked_by.into_iter().next().map(|link| link.kind),
            Starter::Hand => None,
        }
    }
}

/// What a launch of a task-started run carries of the fire: the task's name at the fire, the
/// fire, the trigger's evidence line, the booking chain, and the row's `on`.
struct TaskFire {
    task: String,
    fire: crate::ids::FireId,
    evidence: Option<String>,
    booked_by: Vec<crate::agents::LaunchedBy>,
    on: Option<crate::config::CheckOn>,
}

/// Queue the report the run `record` owes the agent that started it, while that agent lives.
pub(super) fn report(state: &StatePaths, record: &Record) -> Result<()> {
    let Starter::Agent { kind, launch, .. } = &record.starter else {
        return Ok(());
    };
    let runtime = RuntimePaths::for_state(state)?;
    let Some(store) = Store::open_existing(state.clone(), runtime) else {
        return Ok(());
    };
    let projection = store.runtime_projection(crate::store::runtime::RuntimeScope::Audit)?;
    let Some(agent) = crate::address::launch_row(&projection.agents, kind, launch)
        .filter(|agent| agent.ended_at.is_none())
    else {
        return Ok(());
    };
    let room = crate::workspace::record::read(&state.workspace_record)?;
    let message = report_message(room.workspace_id, agent, record);
    store.queue_message_once(&message, &room.session_name)?;
    Ok(())
}

/// One look at `expr` from `dir`, under the freshness a condition task's fire reads with: a
/// forge reading older than `since`, the step's start, or than CI's commit reads nothing.
fn look_at(
    expr: &crate::harness::when::WhenExpr,
    dir: &Path,
    source: Option<&crate::harness::when::CiSource>,
    provider: Option<&crate::ids::AgentKind>,
    windows: &crate::harness::when::WindowReadings<'_>,
    since: Timestamp,
    now: Timestamp,
) -> Look {
    let verdict = crate::harness::when::evaluate(expr, dir, source, provider, None, windows)
        .freshen(expr, dir, source, Some(since), Some(now), true);
    Look {
        truth: verdict.truth,
        readings: verdict.readings,
    }
}

/// The `WORKFLOW_REPORT` of the ended run `record` to its starter `agent`, under an id derived
/// from the run and its ending, so every delivery of one ending queues one message.
fn report_message(
    workspace_id: crate::WorkspaceId,
    agent: &crate::agents::AgentState,
    record: &Record,
) -> crate::store::message::MessageRecord {
    let ended_at = record
        .ended
        .as_ref()
        .map_or(record.created_at, |ended| ended.at);
    let key = format!("workflow-report:{}:{ended_at}", record.id);
    let mut message = crate::store::message::MessageRecord::new(
        workspace_id,
        agent,
        crate::harness::schedule::run_log::report_text(record),
        crate::store::message::DeliveryGate::Done,
    )
    .with_channel(agent.lane_name())
    .with_sender(crate::store::message::MessageSender::Harness {
        notice: crate::store::message::HarnessNotice::WorkflowReport,
    })
    .with_automated(true);
    message.message_id = crate::ids::MessageId::derived(ended_at, &key);
    message
}

/// How a pinned launch's supervised run ended, once it has.
fn ending(state: &StatePaths, record: &RunRecord) -> Option<LaunchEnding> {
    Some(match record.status {
        RunStatus::Pending | RunStatus::Running => return None,
        RunStatus::Completed => LaunchEnding::Completed {
            message: record.last_message.clone().unwrap_or_default(),
            answer: record
                .launch_id
                .as_ref()
                .and_then(|launch| crate::store::call::load(state, launch).ok().flatten())
                .and_then(|call| call.answer)
                .map(|answer| answer.value),
        },
        RunStatus::Canceled => LaunchEnding::Canceled(
            record
                .cancel_reason
                .as_ref()
                .map_or_else(|| "canceled".to_owned(), |reason| format!("{reason:?}")),
        ),
        status => LaunchEnding::Failed(
            record
                .failure_tail
                .clone()
                .unwrap_or_else(|| status.as_str().to_owned()),
        ),
    })
}

impl Room for WorkflowRoom {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn zone(&self) -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::system()
    }

    fn me(&self) -> Process {
        let pid = std::process::id();
        Process {
            pid,
            start: crate::proc::process_start_token(pid),
        }
    }

    fn alive(&self, process: &Process) -> bool {
        crate::proc::process_liveness(process.pid, process.start.as_deref())
            != crate::proc::ProcessLiveness::Dead
    }

    fn admit(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        skip: bool,
        owner: Option<&str>,
    ) -> Admit {
        let mut seats = match self.demand(block, object, owner) {
            Ok(seats) => seats,
            Err(error) => return Admit::Refuse(format!("{error:#}")),
        };
        let runtime = RuntimePaths::for_state(&self.state).ok();
        let windows = crate::harness::when::WindowReadings::new(runtime.as_ref(), Timestamp::now());
        match short_headroom(&seats, base, &windows) {
            Ok(Some(hold)) if !skip => return Admit::Hold(hold, None),
            Err(refusal) if !skip => return Admit::Refuse(refusal),
            _ => {}
        }
        let groups = start_gate::group_forecast(
            seats.iter().map(|seat| (&seat.kind, seat.account.as_ref())),
        );
        let root = match self.project_root() {
            Ok(root) => root,
            Err(_) if skip => return Admit::Go,
            Err(error) => return Admit::Hold(format!("{error:#}"), None),
        };
        self.admitted.borrow_mut().take();
        match crate::harness::throttle::admit_step(&root, base, groups, skip) {
            StepGate::Go(turn, amendments) => {
                if !skip && !amendments.is_empty() {
                    let mut amended = false;
                    for seat in &mut seats {
                        if let Some(amendment) = amendments.iter().find(|amendment| {
                            amendment.kind == seat.kind && amendment.asked == seat.account
                        }) && seat.account.as_ref() != Some(&amendment.answered)
                        {
                            seat.account = Some(amendment.answered.clone());
                            amended = true;
                        }
                    }
                    if amended {
                        let windows = crate::harness::when::WindowReadings::new(
                            runtime.as_ref(),
                            Timestamp::now(),
                        );
                        match short_headroom(&seats, base, &windows) {
                            Ok(Some(hold)) => {
                                drop(turn);
                                return Admit::Hold(hold, None);
                            }
                            Err(refusal) => {
                                drop(turn);
                                return Admit::Refuse(refusal);
                            }
                            Ok(None) => {}
                        }
                    }
                }
                *self.admitted.borrow_mut() = Some((turn, amendments));
                Admit::Go
            }
            // A step that skips capacity launches whatever the gate answers.
            _ if skip => Admit::Go,
            StepGate::Hold(reason, kind) => Admit::Hold(reason, kind),
            StepGate::Never(reason) => Admit::Refuse(reason),
        }
    }

    fn launch(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        pin: &Pin,
        owner: Option<&str>,
    ) -> Launched {
        self.open(block, object, base, pin, owner)
            .unwrap_or_else(Launched::Refused)
    }

    fn launches(&self, run: &WorkflowRunId) -> Result<Vec<Seen>> {
        let pinned = self.pinned(run)?;
        let needs_rows = pinned.iter().any(|(_, record)| {
            !record.status.is_terminal() || record.lifecycle == RunLifecycle::Session
        });
        let mut rows = if needs_rows {
            self.ctx()?
                .store
                .runtime_projection(crate::RuntimeScope::Audit)?
                .agents
        } else {
            Vec::new()
        };
        if !rows.is_empty() {
            crate::store::raised::attach_slice(&mut rows, &self.state);
        }
        Ok(seen_launches(&self.state, &pinned, &rows, self.now()))
    }

    fn board(&self, pin: &Pin) -> Option<String> {
        let (_, leader) = self
            .pinned(&pin.run)
            .ok()?
            .into_iter()
            .find(|(seen, _)| seen == pin)?;
        let stage = crate::harness::scratch::board_stage(&leader.worktree_path)?;
        (stage.name == crate::config::DONE_STAGE).then(|| leader.last_message.unwrap_or_default())
    }

    fn step_facts(&self, block: BlockName, pin: &Pin, timeout: bool) -> StepFacts {
        let all_runs = match crate::harness::run::list(&self.state) {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(
                    run = %self.run,
                    step = pin.step,
                    %error,
                    "could not list supervised runs for workflow step facts"
                );
                return StepFacts::default();
            }
        };
        let Some(leader_run) = all_runs
            .iter()
            .find(|run| run.workflow_step.as_ref() == Some(pin))
        else {
            return StepFacts {
                at_timeout: timeout.then(TimeoutSnapshot::not_registered),
                ..StepFacts::default()
            };
        };
        let runtime = RuntimePaths::for_state(&self.state).ok();
        let mut agents = self
            .ctx()
            .ok()
            .and_then(|ctx| {
                ctx.store
                    .runtime_projection(crate::RuntimeScope::Audit)
                    .ok()
            })
            .map(|projection| projection.agents)
            .unwrap_or_default();
        if !agents.is_empty() {
            crate::store::raised::attach_slice(&mut agents, &self.state);
        }
        if let Some(runtime) = &runtime {
            crate::store::agent_context::attach_rest_certificates(runtime, &mut agents);
            if timeout {
                merge_activity_touches(runtime, &mut agents);
            }
        }
        let holder = find_holder(&agents, leader_run);
        let agent = Some(step_agent(leader_run, holder));
        let (cohort, seats, board) = if block == BlockName::Team {
            let cohort = team_step_seats(&agents, leader_run, holder);
            let seats = cohort
                .iter()
                .map(|row| {
                    let is_leader = leader_run.matches_agent(row);
                    StepSeat {
                        handle: agent_handle(row.name.as_deref()),
                        name: row.name.clone(),
                        role: row.role.clone(),
                        leader: is_leader,
                        provider: row.kind.to_string(),
                        session: real_session(&row.agent_id),
                        run: is_leader.then(|| leader_run.run_id.to_string()),
                    }
                })
                .collect();
            let board = crate::harness::scratch::board_stage(&leader_run.worktree_path)
                .map(|stage| stage.name);
            (cohort, seats, board)
        } else {
            (Vec::new(), Vec::new(), None)
        };
        let at_timeout = timeout.then(|| {
            let subject = if cohort.is_empty() {
                holder
            } else {
                let live_cohort: Vec<crate::agents::AgentState> = cohort
                    .iter()
                    .filter(|row| row.ended_at.is_none())
                    .copied()
                    .cloned()
                    .collect();
                let step_agents = StepAgents::new(&all_runs, &live_cohort);
                cohort
                    .iter()
                    .copied()
                    .find(|row| {
                        let launch = if leader_run.matches_agent(row) {
                            leader_run.run_id.to_string()
                        } else {
                            seat_launch(row)
                        };
                        step_agents.asking(&launch)
                    })
                    .or(holder)
            };
            let mut roots = cohort;
            if let Some(holder) = holder
                && !roots
                    .iter()
                    .any(|row| row.kind == holder.kind && row.agent_id == holder.agent_id)
            {
                roots.push(holder);
            }
            TimeoutSnapshot {
                agent: TimeoutAgent::from_agent(&self.state, subject),
                children: timeout_children(&self.state, &agents, &all_runs, &roots),
            }
        });
        StepFacts {
            agent,
            seats,
            board,
            at_timeout,
        }
    }

    fn stop_launches(&self, launches: &[String]) -> Result<()> {
        let ctx = self.ctx()?;
        let room = StopRoom {
            workspace: &ctx.workspace,
            store: &ctx.store,
            mux: None,
        };
        let mut notices = Vec::new();
        let mut failures = Vec::new();
        let (seats, runs): (Vec<&String>, Vec<&String>) =
            launches.iter().partition(|launch| is_seat_launch(launch));
        if !seats.is_empty() {
            let snapshot = ctx.store.snapshot_cached()?;
            let agents: Vec<&crate::agents::AgentState> = snapshot
                .agents
                .iter()
                .filter(|row| row.ended_at.is_none() && seats.contains(&&seat_launch(row)))
                .collect();
            for stopped in stop::stop_resolved(room, &snapshot, &agents, &mut notices)? {
                failures.extend(stopped.error());
            }
        }
        for launch in runs {
            let run: RunId = launch.parse().with_context(|| format!("launch {launch}"))?;
            let record = crate::harness::run::load(&self.state, &run)?;
            if record.status.is_terminal() {
                continue;
            }
            let stopped = stop::stop_run_agent(room, &record, &mut notices)?;
            failures.extend(stopped.error());
        }
        if !failures.is_empty() {
            anyhow::bail!("{}", failures.join("; "));
        }
        Ok(())
    }

    fn kill(&self, process: &Process, _group: bool) -> Result<()> {
        // A host leads its own group, so the group a stop kills is its own either way.
        crate::proc::kill_owned_group(
            process.pid,
            process.start.as_deref(),
            ("RIMZ_WORKFLOW_RUN", self.run.as_str()),
        );
        Ok(())
    }

    fn start_host(&self, pin: &Pin) -> Result<Process> {
        let runtime = RuntimePaths::for_state(&self.state)?;
        let args = crate::harness::workflow_run::host_args(&self.project_root()?, pin);
        let pid = crate::child_process::spawn_detached_reaped(
            crate::proc::rimz_exe(),
            |cmd| {
                crate::harness::check_run::drop_room_identity(cmd);
                crate::child_process::anchor_detached_command(cmd, &runtime)
                    .args(&args)
                    .env("RIMZ_WORKFLOW_RUN", pin.run.as_str());
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    cmd.process_group(0);
                }
                Ok(())
            },
            "workflow-host",
        )?;
        Ok(Process {
            pid,
            start: crate::proc::process_start_token(pid),
        })
    }

    fn look(&self, when: &str, dir: &Path, since: Timestamp) -> Look {
        let expr = match crate::harness::when::WhenExpr::parse(&[when.to_owned()]) {
            Ok(expr) => expr,
            Err(_) => {
                return Look {
                    truth: None,
                    readings: Default::default(),
                };
            }
        };
        let root = self.project_root().unwrap_or_else(|_| dir.to_owned());
        let source = crate::harness::schedule::wait::RoomSource::read(
            &root,
            crate::sidebar::fresh_sidebar_present,
        );
        let now = Timestamp::now();
        let windows = crate::harness::when::WindowReadings::new(source.runtime.as_ref(), now);
        let provider = self.starter_kind();
        look_at(
            &expr,
            dir,
            source.source.as_ref(),
            provider.as_ref(),
            &windows,
            since,
            now,
        )
    }

    fn book(
        &self,
        run: &WorkflowRunId,
        object: &Value,
        base: &Path,
        owner: Option<&str>,
    ) -> std::result::Result<String, String> {
        let record = crate::store::workflow_run::load(&self.state.workflow_run(run))
            .map_err(|error| format!("{error:#}"))?
            .ok_or_else(|| format!("no record of run {run}"))?;
        if let Some(workflow) = owner {
            refuse_embedded_schedule(workflow, object, || {
                let machine = crate::config::MachineConfig::load_lenient();
                let project_root = self.project_root().map_err(|error| format!("{error:#}"))?;
                let effective = crate::config::effective::load(&machine, &project_root)
                    .map_err(|error| format!("{error:#}"))?;
                Ok((effective, machine.agents.commands.clone()))
            })?;
        }
        crate::mcp_tools::book_for_run(
            &self.state,
            &record.checkout,
            base,
            &record.starter,
            object.clone(),
        )
    }

    fn installed(&self, name: &str) -> std::result::Result<Option<(PathBuf, bool)>, String> {
        let project_root = self.project_root().map_err(|error| format!("{error:#}"))?;
        super::workflow_start::installed_with_origin(name, &project_root)
            .map_err(|error| format!("{error:#}"))
    }

    fn env(&self, record: &Record) -> Vec<(String, String)> {
        use crate::harness::loop_task::{
            LOOP_BOOKED_BY_ENV, LOOP_FIRE_ENV, LOOP_ON_ENV, LOOP_TASK_ENV, LOOP_TRIGGER_ENV,
        };
        let mut env = Vec::new();
        // Whichever process starts or wakes the run, `start_host` strips inherited agent, channel,
        // worktree, loop-fire, team, launch, supervised-run, workflow, view, and pane variables
        // from the host process via `check_run::drop_room_identity` before this overlay runs, so a
        // step command counts as the run and sees the same environment on every start and wake:
        // pinned to the room, on its saved PATH, and with `RIMZ_WORKTREE_PATH` at the run's own
        // checkout.
        if let Ok(room) = crate::workspace::record::read(&self.state.workspace_record) {
            env.extend(crate::workspace::pin_env(
                &self.state.workspace_id,
                &room.project_root,
            ));
            env.extend(room.terminal_path.map(|path| ("PATH".to_owned(), path)));
        }
        env.push((
            crate::workspace::ENV_WORKTREE_PATH.to_owned(),
            record.checkout.display().to_string(),
        ));
        let Starter::Task {
            task,
            fire,
            evidence,
            booked_by,
            on,
            ..
        } = &record.starter
        else {
            return env;
        };
        env.extend([
            (LOOP_FIRE_ENV.to_owned(), fire.to_string()),
            (LOOP_TASK_ENV.to_owned(), task.clone()),
        ]);
        env.extend(
            evidence
                .clone()
                .map(|evidence| (LOOP_TRIGGER_ENV.to_owned(), evidence)),
        );
        if !booked_by.is_empty()
            && let Ok(chain) = serde_json::to_string(booked_by)
        {
            env.push((LOOP_BOOKED_BY_ENV.to_owned(), chain));
        }
        if let Some(on) = on
            && let Ok(on) = serde_json::to_string(on)
        {
            env.push((LOOP_ON_ENV.to_owned(), on));
        }
        env
    }

    fn published(&self, before: &Record, after: &Record, settled: &[u64]) {
        record_assists(before, after, settled);
        let signals = crate::harness::schedule::signal::workflow::run_signals(before, after);
        if signals.is_empty() {
            return;
        }
        let ctx = match self.ctx() {
            Ok(ctx) => ctx,
            Err(error) => {
                tracing::warn!(%error, run = %after.id, "could not open the room to fire workflow signals");
                return;
            }
        };
        for signal in &signals {
            crate::harness::schedule::signal::emit_in_process(
                &ctx.store,
                &ctx.workspace.session_name,
                &ctx.workspace.project_root,
                signal,
            );
        }
    }
}

/// The assists one publish of a run records: each step it answered (`settled`, the numbers of
/// its answer lines), and its ending. A task-started run that has launched nothing records none:
/// it records its start when it first launches, or when it ends other than done, and its assists
/// follow from there.
fn record_assists(before: &Record, after: &Record, settled: &[u64]) {
    let at = Timestamp::now();
    for assist in assists(before, after, settled) {
        crate::harness::assist_log::append(&crate::harness::assist_log::AssistRecord {
            at,
            assist,
        });
    }
}

fn assists(
    before: &Record,
    after: &Record,
    settled: &[u64],
) -> Vec<crate::harness::assist_log::Assist> {
    use crate::harness::assist_log::Assist;
    let quiet =
        |record: &Record| matches!(record.starter, Starter::Task { .. }) && record.launches == 0;
    let ends_undone = before.ended.is_none()
        && after
            .ended
            .as_ref()
            .is_some_and(|ended| !matches!(ended.ending, Ending::Done { .. }));
    if quiet(after) && !ends_undone {
        return Vec::new();
    }
    let workflow = after.origin.label();
    let mut assists = Vec::new();
    if let Starter::Task { task, .. } = &after.starter
        && quiet(before)
    {
        assists.push(Assist::WorkflowStart {
            run: after.id.clone(),
            workflow: workflow.clone(),
            task: Some(task.clone()),
            checkout: after.checkout.clone(),
            prompt: false,
        });
    }
    for step in before
        .open
        .values()
        .filter(|step| !quiet(before) && settled.contains(&step.number))
    {
        let (handle, run_id) = match &step.work {
            crate::store::workflow_run::Work::Launch { launches, handle } => (
                handle.clone(),
                launches.first().and_then(|launch| launch.parse().ok()),
            ),
            _ => (None, None),
        };
        assists.push(Assist::WorkflowStep {
            run: after.id.clone(),
            workflow: workflow.clone(),
            step: step.summary.clone(),
            visit: u64::from(step.attempt),
            seq: step.number,
            handle,
            run_id,
        });
    }
    if after.ended.is_some() && before.ended.is_none() {
        assists.push(Assist::WorkflowEnd {
            run: after.id.clone(),
            workflow,
            state: after.state().to_owned(),
        });
    }
    assists
}

/// Refuses a script `schedule` call whose target profile would qualify into its owning
/// `workflow`: a scheduled launch fires outside the run and takes shared profiles.
/// Non-`agent` schedules return before `load` runs so a broken project agent config never blocks
/// them.
fn refuse_embedded_schedule(
    workflow: &str,
    object: &Value,
    load: impl FnOnce() -> std::result::Result<
        (
            crate::config::effective::LaunchAgents,
            crate::config::CommandsConfig,
        ),
        String,
    >,
) -> std::result::Result<(), String> {
    let schedule: block::Schedule = block::parse(object.clone(), Caller::Script)?;
    if schedule.tool != block::ScheduleTool::Agent {
        return Ok(());
    }
    let agent: block::Agent = schedule.booked()?;
    let (effective, commands) = load()?;
    let profile = agent.profile.trim();
    if crate::config::qualify_profile_spec(
        crate::config::ProfileReferrer::MachineWorkflow(workflow),
        crate::config::effective::ProfileScope::Agents,
        profile,
        &effective,
        &commands,
    ) != profile
    {
        return Err(format!(
            "`{profile}` is an embedded profile of workflow `{workflow}`; a scheduled launch runs \
             outside the run and takes shared profiles"
        ));
    }
    Ok(())
}

/// The launch an agent or team call asks for, as the script passed it, into `base`.
fn layout_launch(
    block: BlockName,
    object: &Value,
    base: &Path,
    embedded: Option<(
        &str,
        &crate::config::effective::LaunchAgents,
        &crate::config::CommandsConfig,
    )>,
) -> std::result::Result<super::LayoutLaunch, String> {
    Ok(match block {
        BlockName::Agent => {
            let agent: block::Agent = block::parse(object.clone(), Caller::Script)?;
            let raw_profile = agent.profile.trim();
            let spec = match embedded {
                Some((workflow, effective, commands)) => {
                    crate::harness::plan::EmbeddedAdmission::Workflow(workflow)
                        .check_spec(raw_profile)?;
                    let referrer = crate::config::ProfileReferrer::for_workflow(workflow, |name| {
                        effective.is_repo_workflow(name)
                    });
                    crate::config::qualify_profile_spec(
                        referrer,
                        crate::config::effective::ProfileScope::Agents,
                        raw_profile,
                        effective,
                        commands,
                    )
                    .into_owned()
                }
                None => raw_profile.to_owned(),
            };
            let cwd = agent
                .cwd
                .as_deref()
                .map_or_else(|| base.to_owned(), |cwd| base.join(cwd));
            let harness = crate::agents::resolve_optional_harness(agent.harness.as_deref())
                .map_err(|err| err.to_string())?;
            super::LayoutLaunch {
                spec: Some(spec),
                prompt: Some(agent.prompt),
                name: agent.name,
                cwd: agent.worktree.is_none().then_some(cwd),
                cohort: super::CohortRequest {
                    worktree: agent.worktree,
                    description: agent.description,
                    existing: true,
                    bg: true,
                    new_tab: true,
                    ..Default::default()
                },
                overrides: super::LaunchOverrides {
                    harness,
                    preset: crate::agents::LaunchPreset {
                        model: crate::harness::plan::normalized_preset_value(
                            agent.model.as_deref(),
                        ),
                        effort: crate::harness::plan::normalized_preset_value(
                            agent.effort.as_deref(),
                        ),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                one_seat: true,
                report_to: ReportTo::Nobody,
                call: Some(crate::harness::call::CallSpec {
                    stay: agent.stay,
                    schema: agent.schema,
                    timeout: None,
                }),
                ..Default::default()
            }
        }
        BlockName::Team => {
            let team: block::Team = block::parse(object.clone(), Caller::Script)?;
            super::LayoutLaunch {
                spec: Some(team.team.trim().to_owned()),
                prompt: Some(team.prompt),
                cohort: super::CohortRequest {
                    worktree: Some(team.worktree),
                    description: team.description,
                    existing: true,
                    bg: true,
                    new_tab: true,
                    ..Default::default()
                },
                teams_scene: true,
                report_to: ReportTo::Nobody,
                call: Some(crate::harness::call::CallSpec {
                    stay: crate::harness::block::Stay::UntilStopped,
                    schema: None,
                    timeout: None,
                }),
                ..Default::default()
            }
        }
        other => return Err(format!("the room launches no `{}` step", other.as_str())),
    })
}

/// When the agent of `launch` began waiting on the user (or `now` if the row carries no stamp),
/// read by the same [`StepAgents`] rule `waits_on_user` and the views use.
fn asking_at(agents: &StepAgents<'_>, launch: &str, now: Timestamp) -> Option<Timestamp> {
    agents.asking(launch).then(|| {
        let Some(agent) = agents.agent(launch) else {
            return now;
        };
        let native = (agent.status == crate::agents::AgentStatus::Waiting)
            .then_some(agent.waiting_since)
            .flatten();
        let raised = agent.raised_ask.as_ref().map(|ask| ask.since());
        match (native, raised) {
            (Some(a), Some(b)) => a.min(b),
            (Some(ts), None) | (None, Some(ts)) => ts,
            (None, None) => now,
        }
    })
}

/// The room's listing for a workflow run: every pinned launch and, for session-lifecycle
/// launches, each live team follower seat, with `asking` filled from `rows` for live launches.
fn seen_launches(
    state: &StatePaths,
    pinned: &[(Pin, RunRecord)],
    rows: &[crate::agents::AgentState],
    now: Timestamp,
) -> Vec<Seen> {
    let mut seen: Vec<Seen> = pinned
        .iter()
        .map(|(pin, record)| Seen {
            pin: pin.clone(),
            launch: record.run_id.to_string(),
            handle: record.agent_name.as_ref().map(|name| format!("@{name}")),
            alive: !record.status.is_terminal(),
            ending: ending(state, record),
            asking: None,
        })
        .collect();
    if pinned
        .iter()
        .any(|(_, record)| record.lifecycle == RunLifecycle::Session)
    {
        seen.extend(team_seats(pinned, rows));
    }
    let runs: Vec<RunRecord> = pinned.iter().map(|(_, record)| record.clone()).collect();
    let agents = StepAgents::new(&runs, rows);
    for item in &mut seen {
        if item.alive {
            item.asking = asking_at(&agents, &item.launch, now);
        }
    }
    seen
}

/// The live seats of each pinned team but its leader, each under its leader's pin: only the
/// leader's launch carries the run, so its team's other seats are found through its cohort.
/// `rows` are the room's audit rows, which keep the row of a leader that has ended.
fn team_seats(pinned: &[(Pin, RunRecord)], rows: &[crate::agents::AgentState]) -> Vec<Seen> {
    let cohorts = crate::address::team_cohorts(rows);
    let mut seats = Vec::new();
    for (pin, record) in pinned {
        let Some(instance) = rows
            .iter()
            .find(|row| row.is_team_seat() && record.matches_agent(row))
            .and_then(crate::agents::AgentState::team_instance)
        else {
            continue;
        };
        let members = cohorts
            .iter()
            .filter(|cohort| cohort.instance == instance)
            .flat_map(|cohort| &cohort.members);
        seats.extend(
            members
                .filter(|member| !record.matches_agent(member))
                .map(|member| Seen {
                    pin: pin.clone(),
                    launch: seat_launch(member),
                    handle: None,
                    alive: true,
                    ending: None,
                    asking: None,
                }),
        );
    }
    seats
}

/// Overlay fresher runtime activity heartbeats onto live non-provisional rows before reading
/// `last_activity` for a timeout snapshot.
fn merge_activity_touches(runtime: &RuntimePaths, agents: &mut [crate::agents::AgentState]) {
    let touches = {
        let keys = agents
            .iter()
            .filter(|agent| agent.ended_at.is_none() && !agent.agent_id.is_provisional())
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str()));
        crate::agent_activity::read_for_keys(runtime, keys)
    };
    for touch in touches {
        for agent in agents.iter_mut() {
            if agent.kind == touch.kind
                && agent.agent_id == touch.agent_id
                && touch.at > agent.last_activity
            {
                agent.last_activity = touch.at;
            }
        }
    }
}

fn real_session(id: &crate::ids::AgentSessionId) -> Option<String> {
    (!id.is_provisional()).then(|| id.as_str().to_owned())
}

fn agent_handle(name: Option<&str>) -> Option<String> {
    name.filter(|name| !name.is_empty())
        .map(|name| format!("@{name}"))
}

fn find_holder<'a>(
    agents: &'a [crate::agents::AgentState],
    run: &RunRecord,
) -> Option<&'a crate::agents::AgentState> {
    let by_launch = run
        .launch_id
        .as_ref()
        .and_then(|launch| crate::address::launch_row(agents, &run.kind, launch))
        .filter(|row| run.matches_agent(row));
    by_launch.or_else(|| {
        agents
            .iter()
            .filter(|row| run.matches_agent(row))
            .max_by_key(|row| {
                (
                    row.ended_at.is_none(),
                    !row.agent_id.is_provisional(),
                    row.last_activity,
                )
            })
    })
}

fn step_agent(run: &RunRecord, holder: Option<&crate::agents::AgentState>) -> StepAgent {
    let handle = agent_handle(
        holder
            .and_then(|row| row.name.as_deref())
            .or(run.agent_name.as_deref()),
    );
    let provider = holder
        .map(|row| row.kind.to_string())
        .unwrap_or_else(|| run.kind.to_string());
    let (session, transcript) = match holder {
        Some(row) if !row.agent_id.is_provisional() => (
            Some(row.agent_id.as_str().to_owned()),
            row.transcript_path.clone().or_else(|| {
                (run.kind == row.kind && run.agent_id.as_ref() == Some(&row.agent_id))
                    .then(|| run.transcript_path.clone())
                    .flatten()
            }),
        ),
        Some(_) => (None, None),
        None => match run.agent_id.as_ref().and_then(real_session) {
            Some(session) => (Some(session), run.transcript_path.clone()),
            None => (None, None),
        },
    };
    StepAgent {
        handle,
        provider,
        session,
        run: Some(run.run_id.to_string()),
        transcript,
    }
}

fn seat_started_at(row: &crate::agents::AgentState) -> Timestamp {
    row.registered_at
        .or(row.turn_started_at)
        .or(row.ended_at)
        .unwrap_or(row.last_activity)
}

/// Standing seat rows of the leader's cohort, ended seats included, bounded to seats that started
/// at or after this attempt's launch (`leader_run.started_at`) so an earlier attempt or earlier
/// sequential cohort in the same lane is excluded.
fn team_step_seats<'a>(
    agents: &'a [crate::agents::AgentState],
    leader_run: &RunRecord,
    leader_holder: Option<&'a crate::agents::AgentState>,
) -> Vec<&'a crate::agents::AgentState> {
    let Some(instance) = leader_holder
        .filter(|row| row.is_team_seat())
        .and_then(crate::agents::AgentState::team_instance)
    else {
        return Vec::new();
    };
    let mut cohort: Vec<&crate::agents::AgentState> = crate::address::launch_occupants(agents)
        .into_iter()
        .filter(|row| row.is_team_seat() && row.team_instance().as_ref() == Some(&instance))
        .filter(|row| {
            leader_run.matches_agent(row) || seat_started_at(row) >= leader_run.started_at
        })
        .collect();
    cohort.sort_by(|a, b| {
        let a_leader = leader_run.matches_agent(a);
        let b_leader = leader_run.matches_agent(b);
        b_leader
            .cmp(&a_leader)
            .then_with(|| {
                a.launch_ordinal
                    .unwrap_or(u32::MAX)
                    .cmp(&b.launch_ordinal.unwrap_or(u32::MAX))
            })
            .then_with(|| a.registered_at.cmp(&b.registered_at))
            .then_with(|| a.name.as_deref().cmp(&b.name.as_deref()))
    });
    cohort
}

/// Live launched descendants under `roots` (the exact filter `Stopper::end_tree` stops),
/// deduped across shared parents and joined to their non-peer supervised runs.
fn timeout_children(
    state: &StatePaths,
    agents: &[crate::agents::AgentState],
    all_runs: &[RunRecord],
    roots: &[&crate::agents::AgentState],
) -> Vec<TimeoutChild> {
    let mut visited: std::collections::HashSet<(
        crate::ids::AgentKind,
        crate::ids::AgentSessionId,
    )> = roots
        .iter()
        .map(|root| (root.kind.clone(), root.agent_id.clone()))
        .collect();
    let mut queue: std::collections::VecDeque<&crate::agents::AgentState> =
        roots.iter().copied().collect();
    let mut live_children: Vec<&crate::agents::AgentState> = Vec::new();
    while let Some(parent) = queue.pop_front() {
        for child in crate::address::launched_children(agents, parent)
            .into_iter()
            .filter(|child| child.ended_at.is_none())
        {
            let key = (child.kind.clone(), child.agent_id.clone());
            if visited.insert(key) {
                live_children.push(child);
                queue.push_back(child);
            }
        }
    }
    live_children
        .into_iter()
        .map(|child| {
            let child_run = all_runs
                .iter()
                .filter(|run| run.peer.is_none() && run.matches_agent(child))
                .max_by_key(|run| run.started_at);
            let kind = if child_run.is_some_and(|run| run.subagent)
                || child.profile_scope == Some(crate::config::effective::ProfileScope::Subagents)
            {
                TimeoutChildKind::Subagent
            } else {
                TimeoutChildKind::Agent
            };
            let profile = child
                .profile
                .as_deref()
                .map(crate::config::display_profile_name)
                .map(str::to_owned);
            let snapshot = TimeoutAgent::from_agent(state, Some(child));
            let session = real_session(&child.agent_id);
            let transcript = if !child.agent_id.is_provisional() {
                child.transcript_path.clone().or_else(|| {
                    child_run
                        .filter(|run| {
                            run.kind == child.kind && run.agent_id.as_ref() == Some(&child.agent_id)
                        })
                        .and_then(|run| run.transcript_path.clone())
                })
            } else {
                None
            };
            let started = child_run
                .map(|run| run.started_at)
                .or(child.registered_at)
                .or(child.turn_started_at);
            TimeoutChild {
                handle: snapshot.handle.or_else(|| {
                    agent_handle(
                        child
                            .name
                            .as_deref()
                            .or_else(|| child_run.and_then(|run| run.agent_name.as_deref())),
                    )
                }),
                kind,
                profile,
                provider: snapshot.provider.unwrap_or_else(|| child.kind.to_string()),
                session,
                run: child_run.map(|run| run.run_id.to_string()),
                transcript,
                started,
                state: snapshot.state,
                last_activity: snapshot.last_activity,
                task: child_task(child, child_run),
                stop: TimeoutChildStop::WithParent,
            }
        })
        .collect()
}

fn child_task(child: &crate::agents::AgentState, child_run: Option<&RunRecord>) -> Option<String> {
    let first_line = |text: &str| {
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_owned)
    };
    child
        .description
        .as_deref()
        .and_then(first_line)
        .or_else(|| child.task.as_deref().and_then(first_line))
        .or_else(|| child.first_prompt.as_deref().and_then(first_line))
        .or_else(|| child_run.and_then(|run| first_line(&run.prompt)))
}

#[cfg(test)]
mod tests;
