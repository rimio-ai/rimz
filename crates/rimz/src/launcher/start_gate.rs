use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;

use super::middleware::{
    AttemptMiddlewareLogger, MiddlewareError, MiddlewareHoldKey, SeatTraceEntry,
};
use super::{Interaction, Notice, Starter};
use crate::agents::AgentState;
use crate::config::{ThrottleConfig, WorktreeConfig};
use crate::harness::middleware::ChainError;
use crate::harness::spec::AgentCell;
use crate::harness::throttle::{
    AdmitOutcome, AdmittedStart, LaunchReservationSeat, POLL_INTERVAL, StartRequest, ThrottleError,
    admit_once, try_admit, write_launch_reservations,
};
use crate::ids::{AgentKind, AgentSessionId, HoldKind, WorkspaceId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartClass {
    WorkflowStep,
    Automated,
    Typed,
}

pub(super) fn classify_start(
    starter: Starter,
    has_caller: bool,
    has_loop_fire: bool,
    has_workflow_run_env: bool,
) -> StartClass {
    match starter {
        Starter::Workflow => StartClass::WorkflowStep,
        Starter::Agent => StartClass::Automated,
        Starter::Human => {
            if has_caller || has_loop_fire || has_workflow_run_env {
                StartClass::Automated
            } else {
                StartClass::Typed
            }
        }
    }
}

pub(super) fn should_gate(class: StartClass) -> bool {
    matches!(class, StartClass::Automated | StartClass::WorkflowStep)
}

pub(super) type StartGroupSpec = (AgentKind, usize);

pub(super) fn group_seat_kinds<'a>(
    kinds: impl IntoIterator<Item = &'a AgentKind>,
) -> Vec<StartGroupSpec> {
    let mut groups: Vec<StartGroupSpec> = Vec::new();
    for kind in kinds {
        match groups.iter_mut().find(|(existing, _)| existing == kind) {
            Some(group) => group.1 += 1,
            None => groups.push((kind.clone(), 1)),
        }
    }
    groups
}

pub(super) fn prepare_seat_reservation(
    workspace_id: &WorkspaceId,
    labels: &BTreeSet<String>,
) -> (Option<AgentSessionId>, Option<LaunchReservationSeat>) {
    if labels.is_empty() {
        return (None, None);
    }
    let seat_id = crate::harness::plan::mint_launch_id();
    let reservation = LaunchReservationSeat {
        seat_id: seat_id.clone(),
        workspace_id: workspace_id.clone(),
        labels: labels.iter().cloned().collect(),
    };
    (Some(seat_id), Some(reservation))
}

pub(super) fn prepare_cell_reservations<'a>(
    workspace_id: &WorkspaceId,
    cells: impl IntoIterator<Item = &'a mut AgentCell>,
) -> Vec<LaunchReservationSeat> {
    let mut reservations = Vec::new();
    for cell in cells {
        let (seat_id, reservation) = prepare_seat_reservation(workspace_id, &cell.launch.labels);
        cell.seat_id = seat_id;
        if let Some(reservation) = reservation {
            reservations.push(reservation);
        }
    }
    reservations
}

pub(super) fn existing_checkout(
    cwd: Option<&Path>,
    workspace: &crate::ResolvedWorkspace,
    worktree_config: &WorktreeConfig,
    worktree_name: Option<&str>,
) -> Result<PathBuf> {
    if let Some(worktree) =
        super::existing_launch_worktree(workspace, worktree_config, worktree_name)?
    {
        return Ok(std::fs::canonicalize(&worktree.worktree_root).unwrap_or(worktree.worktree_root));
    }
    if let Some(path) = cwd.filter(|path| path.is_dir()) {
        return Ok(path.to_path_buf());
    }
    if workspace.worktree_root.is_dir() {
        return Ok(workspace.worktree_root.clone());
    }
    Ok(workspace.project_root.clone())
}

pub(super) fn gate_task(
    explicit_task: Option<&str>,
    caller: Option<&AgentState>,
    fire_env: Option<&crate::harness::loop_task::FireEnv>,
) -> String {
    explicit_task
        .or_else(|| caller.and_then(|caller| caller.loop_task.as_deref()))
        .or_else(|| fire_env.map(|fire| fire.task.as_str()))
        .unwrap_or("")
        .to_owned()
}

pub(super) struct GateContext<'a> {
    pub(super) throttle: &'a ThrottleConfig,
    pub(super) root: &'a Path,
    pub(super) task: &'a str,
    pub(super) automation_stamped: bool,
    pub(super) skip_capacity: bool,
}

pub(super) trait GateClock {
    fn now_ms(&self) -> u64;
    fn sleep(&self, duration: Duration);
}

pub(super) struct SystemClock;

impl GateClock for SystemClock {
    fn now_ms(&self) -> u64 {
        crate::utils::time::unix_now_ms()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

pub(super) struct MachineAdmission {
    pub(super) checkout: PathBuf,
    pub(super) groups: Vec<StartGroupSpec>,
}

pub(super) enum AttemptStep<T> {
    Ready {
        value: T,
        admission: Option<MachineAdmission>,
        reservations: Vec<LaunchReservationSeat>,
        traces: Vec<SeatTraceEntry>,
    },
    Hold {
        reason: String,
        key: String,
        traces: Vec<SeatTraceEntry>,
    },
}

pub(super) struct AttemptError {
    pub(super) error: anyhow::Error,
    pub(super) traces: Vec<SeatTraceEntry>,
    pub(super) load_error: Option<Box<ChainError>>,
}

impl AttemptError {
    pub(super) fn plain(error: impl Into<anyhow::Error>) -> Self {
        Self {
            error: error.into(),
            traces: Vec::new(),
            load_error: None,
        }
    }

    pub(super) fn load(err: MiddlewareError) -> Self {
        let load_error = match &err {
            MiddlewareError::Chain(chain_err) => Some(Box::new(chain_err.clone())),
            _ => None,
        };
        Self {
            error: err.into(),
            traces: Vec::new(),
            load_error,
        }
    }

    pub(super) fn with_traces(
        error: impl Into<anyhow::Error>,
        traces: Vec<SeatTraceEntry>,
    ) -> Self {
        Self {
            error: error.into(),
            traces,
            load_error: None,
        }
    }
}

impl From<anyhow::Error> for AttemptError {
    fn from(error: anyhow::Error) -> Self {
        Self::plain(error)
    }
}

impl From<crate::store::StoreErr> for AttemptError {
    fn from(error: crate::store::StoreErr) -> Self {
        Self::plain(error)
    }
}

impl From<crate::harness::spec::LayoutErr> for AttemptError {
    fn from(error: crate::harness::spec::LayoutErr) -> Self {
        Self::plain(error)
    }
}

enum AdmissionCall<'a> {
    WorkflowOnce {
        request: StartRequest<'a>,
        skip: bool,
    },
    AutomatedShot {
        request: StartRequest<'a>,
        gives_up_ms: u64,
    },
    ReserveOnly {
        reservations: &'a [LaunchReservationSeat],
    },
}

enum AdmissionResult {
    Admitted(AdmittedStart),
    Held { kind: HoldKind, text: String },
}

#[derive(Clone, PartialEq, Eq)]
enum HeldBy {
    Machine { kind: HoldKind, text: String },
    Middleware { reason: String, key: String },
}

impl HeldBy {
    fn text(&self) -> &str {
        match self {
            Self::Machine { text, .. } => text,
            Self::Middleware { reason, .. } => reason,
        }
    }

    fn reports_same(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Machine {
                    kind: HoldKind::Stagger,
                    ..
                },
                Self::Machine {
                    kind: HoldKind::Stagger,
                    ..
                },
            ) => true,
            (
                Self::Machine {
                    kind: left_kind,
                    text: left_text,
                },
                Self::Machine {
                    kind: right_kind,
                    text: right_text,
                },
            ) => left_kind == right_kind && left_text == right_text,
            (Self::Middleware { reason: left, .. }, Self::Middleware { reason: right, .. }) => {
                left == right
            }
            _ => false,
        }
    }

    fn into_timeout(self, waited: Duration) -> anyhow::Error {
        match self {
            Self::Machine { kind, text } => ThrottleError::TimedOut {
                waited,
                kind: Some(kind),
                hold: text,
            }
            .into(),
            Self::Middleware { reason, key } => MiddlewareError::HoldTimeout {
                waited,
                hold: reason,
                key,
            }
            .into(),
        }
    }
}

pub(super) fn run_attempts<T>(
    class: StartClass,
    ctx: &GateContext<'_>,
    interaction: &mut dyn Interaction,
    clock: &dyn GateClock,
    logger: &mut AttemptMiddlewareLogger,
    attempt: impl FnMut(
        jiff::Timestamp,
        &mut dyn Interaction,
    ) -> std::result::Result<AttemptStep<T>, AttemptError>,
) -> Result<(T, AdmittedStart)> {
    run_attempts_with(
        class,
        ctx,
        interaction,
        clock,
        Some(logger),
        |config, call| match call {
            AdmissionCall::WorkflowOnce { request, skip } => {
                admit_once(config, &request, skip).map(AdmissionResult::Admitted)
            }
            AdmissionCall::AutomatedShot {
                request,
                gives_up_ms,
            } => match try_admit(config, &request, Some(gives_up_ms))? {
                AdmitOutcome::Admitted(admitted) => Ok(AdmissionResult::Admitted(admitted)),
                AdmitOutcome::Held { kind, text } => Ok(AdmissionResult::Held { kind, text }),
            },
            AdmissionCall::ReserveOnly { reservations } => write_launch_reservations(reservations)
                .map(|guard| {
                    AdmissionResult::Admitted(AdmittedStart {
                        turn: None,
                        reservations: Some(guard),
                    })
                })
                .map_err(ThrottleError::from),
        },
        attempt,
    )
}

fn run_attempts_with<T>(
    class: StartClass,
    ctx: &GateContext<'_>,
    interaction: &mut dyn Interaction,
    clock: &dyn GateClock,
    mut logger: Option<&mut AttemptMiddlewareLogger>,
    mut admit: impl FnMut(
        &ThrottleConfig,
        AdmissionCall<'_>,
    ) -> std::result::Result<AdmissionResult, ThrottleError>,
    mut attempt: impl FnMut(
        jiff::Timestamp,
        &mut dyn Interaction,
    ) -> std::result::Result<AttemptStep<T>, AttemptError>,
) -> Result<(T, AdmittedStart)> {
    let wait = ctx.throttle.wait_timeout();
    let mut attempt_ms = clock.now_ms();
    let deadline_ms = attempt_ms.saturating_add(duration_ms(wait));
    let mut last_reported: Option<HeldBy> = None;
    let mut last_hold: Option<HeldBy> = None;
    loop {
        let attempt_now = timestamp_from_ms(attempt_ms);
        let held = match attempt(attempt_now, interaction) {
            Err(err) => {
                if let Some(logger) = logger.as_deref_mut() {
                    if let Some(load_error) = &err.load_error {
                        logger.record_load_error(load_error, attempt_now);
                    } else if !err.traces.is_empty() {
                        logger.record_traces(&err.traces, attempt_now);
                    }
                }
                return Err(err.error);
            }
            Ok(AttemptStep::Hold {
                reason,
                key,
                traces,
            }) => {
                if let Some(logger) = logger.as_deref_mut() {
                    logger.record_hold(
                        &traces,
                        MiddlewareHoldKey {
                            reason: reason.clone(),
                            key: key.clone(),
                        },
                        attempt_now,
                    );
                }
                if class == StartClass::WorkflowStep {
                    return Err(MiddlewareError::Hold { reason, key }.into());
                }
                HeldBy::Middleware { reason, key }
            }
            Ok(AttemptStep::Ready {
                value,
                admission,
                reservations,
                traces,
            }) => {
                if let Some(logger) = logger.as_deref_mut() {
                    logger.record_accepted(&traces, attempt_now);
                }
                if let Some(held) = last_hold.as_ref()
                    && clock.now_ms() >= deadline_ms
                {
                    return Err(held.clone().into_timeout(wait));
                }
                let request = admission
                    .as_ref()
                    .filter(|admission| !admission.groups.is_empty() && should_gate(class))
                    .map(|admission| StartRequest {
                        root: ctx.root,
                        checkout: &admission.checkout,
                        groups: &admission.groups,
                        task: ctx.task,
                        automation_stamped: ctx.automation_stamped,
                        reservations: &reservations,
                    });
                let call = match (class, request) {
                    (StartClass::WorkflowStep, Some(request)) => AdmissionCall::WorkflowOnce {
                        request,
                        skip: ctx.skip_capacity,
                    },
                    (StartClass::Automated, Some(request)) => AdmissionCall::AutomatedShot {
                        request,
                        gives_up_ms: deadline_ms,
                    },
                    _ if !reservations.is_empty() => AdmissionCall::ReserveOnly {
                        reservations: &reservations,
                    },
                    _ => return Ok((value, AdmittedStart::default())),
                };
                match admit(ctx.throttle, call)? {
                    AdmissionResult::Admitted(admitted) => return Ok((value, admitted)),
                    AdmissionResult::Held { kind, text } => HeldBy::Machine { kind, text },
                }
            }
        };
        let now = clock.now_ms();
        if now >= deadline_ms {
            return Err(held.into_timeout(wait));
        }
        let changed = last_reported
            .as_ref()
            .is_none_or(|prev| !prev.reports_same(&held));
        if changed {
            let _ = interaction.notice(Notice::Warning(&format!(
                "rimz: waiting to start: {}",
                held.text()
            )));
            last_reported = Some(held.clone());
        }
        last_hold = Some(held.clone());
        let remaining = Duration::from_millis(deadline_ms.saturating_sub(now));
        clock.sleep(POLL_INTERVAL.min(remaining));
        attempt_ms = clock.now_ms();
        if attempt_ms >= deadline_ms {
            return Err(held.into_timeout(wait));
        }
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn timestamp_from_ms(ms: u64) -> jiff::Timestamp {
    i64::try_from(ms)
        .ok()
        .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
        .unwrap_or_else(jiff::Timestamp::now)
}

#[cfg(test)]
mod tests;
