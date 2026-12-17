use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;

use super::middleware::{
    AttemptMiddlewareLogger, MiddlewareError, MiddlewareHoldKey, SeatTraceEntry,
};
use super::{Interaction, Notice, Starter};
use crate::agents::AgentState;
use crate::config::{ThrottleConfig, WorktreeConfig};
use crate::harness::middleware::{ChainError, LimitWindow, PlanLimit, TraceOutcome};
use crate::harness::spec::AgentCell;
use crate::harness::throttle::{
    AdmitOutcome, AdmittedStart, LabelLimit, LaunchReservationSeat, POLL_INTERVAL, StartRequest,
    ThrottleError, admit_once, admit_reservations, try_admit,
};
use crate::ids::{AgentKind, AgentSessionId, HoldKind, WorkspaceId};
use crate::utils::time::format_duration_compact;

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

const MAX_STALE_RETRIES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeatLimit {
    pub(super) seat: String,
    pub(super) trace_index: Option<usize>,
    pub(super) key: String,
    pub(super) max: u32,
    pub(super) per: Option<LimitWindow>,
    pub(super) file: PathBuf,
    pub(super) reason: Option<String>,
}

pub(super) fn seat_limits_from_plan(
    seat: &str,
    trace_index: Option<usize>,
    limits: Vec<PlanLimit>,
) -> Vec<SeatLimit> {
    limits
        .into_iter()
        .map(|limit| SeatLimit {
            seat: seat.to_owned(),
            trace_index,
            key: limit.key,
            max: limit.max,
            per: limit.per,
            file: limit.file,
            reason: limit.reason,
        })
        .collect()
}

fn tightest_seat_limits(limits: &[SeatLimit]) -> BTreeMap<(&str, Option<LimitWindow>), &SeatLimit> {
    let mut tightest: BTreeMap<(&str, Option<LimitWindow>), &SeatLimit> = BTreeMap::new();
    for limit in limits {
        tightest
            .entry((limit.key.as_str(), limit.per))
            .and_modify(|existing| {
                if limit.max < existing.max {
                    *existing = limit;
                }
            })
            .or_insert(limit);
    }
    tightest
}

fn launch_label_counts<'a>(reservations: &'a [LaunchReservationSeat]) -> BTreeMap<&'a str, usize> {
    let mut counts: BTreeMap<&'a str, usize> = BTreeMap::new();
    for seat in reservations {
        for label in &seat.labels {
            *counts.entry(label.as_str()).or_insert(0) += 1;
        }
    }
    counts
}

fn check_whole_launch_limits<'a>(
    needed_counts: &BTreeMap<&str, usize>,
    tightest: &BTreeMap<(&'a str, Option<LimitWindow>), &'a SeatLimit>,
) -> Option<(&'a SeatLimit, usize)> {
    for ((key, _), limit) in tightest {
        let needed = needed_counts.get(key).copied().unwrap_or(0);
        if u64::try_from(needed).unwrap_or(u64::MAX) > u64::from(limit.max) {
            return Some((*limit, needed));
        }
    }
    None
}

fn check_whole_launch_capacity<'a>(
    census: Option<&crate::harness::throttle::LabelCensus>,
    starts: Option<&crate::harness::throttle::LaunchStarts>,
    attempt_ms: u64,
    needed_counts: &BTreeMap<&str, usize>,
    tightest: &BTreeMap<(&'a str, Option<LimitWindow>), &'a SeatLimit>,
) -> Option<(&'a SeatLimit, usize, usize)> {
    for ((key, per), limit) in tightest {
        let needed = needed_counts.get(key).copied().unwrap_or(0);
        let current = match per {
            None => {
                let Some(census) = census else {
                    continue;
                };
                census.count(key)
            }
            Some(window) => {
                let Some(starts) = starts else {
                    continue;
                };
                starts.count(key, window.as_duration(), attempt_ms)
            }
        };
        let total = u64::try_from(current)
            .unwrap_or(u64::MAX)
            .saturating_add(u64::try_from(needed).unwrap_or(u64::MAX));
        if total > u64::from(limit.max) {
            return Some((*limit, current, needed));
        }
    }
    None
}

fn whole_launch_reject_detail(limit: &SeatLimit, needed: usize) -> (String, Vec<String>) {
    let seat_word = if needed == 1 { "seat" } else { "seats" };
    let label_desc = match limit.per {
        Some(window) => format!("`{}` (per {window})", limit.key),
        None => format!("`{}`", limit.key),
    };
    let reason = limit.reason.clone().unwrap_or_else(|| {
        format!(
            "limit {label_desc} allows at most {}, but this launch needs {needed} {seat_word}",
            limit.max
        )
    });
    let raise = format!(
        "raise the {label_desc} limit in {} to at least {needed}",
        limit.file.display()
    );
    let fixes = vec![if limit.max == 0 {
        raise
    } else {
        format!("{raise}, or launch fewer seats under `{}`", limit.key)
    }];
    (reason, fixes)
}

fn rewrite_trace_outcome(
    mut traces: Vec<SeatTraceEntry>,
    trace_index: Option<usize>,
    file: &Path,
    make_outcome: impl FnOnce(String) -> TraceOutcome,
) -> Vec<SeatTraceEntry> {
    if let Some(entry) = trace_index.and_then(|index| traces.get_mut(index))
        && let Some(mw) = entry.trace.chain.iter().find(|mw| mw.file == file)
    {
        let stem = mw.stem.clone();
        entry.trace.result = make_outcome(stem);
        for call in &mut entry.trace.next_calls {
            call.returned = false;
        }
        for log in &mut entry.trace.logs {
            log.returned = false;
        }
    }
    traces
}

fn traces_with_limit_reject(
    traces: Vec<SeatTraceEntry>,
    limit: &SeatLimit,
    reason: &str,
    fixes: &[String],
) -> Vec<SeatTraceEntry> {
    rewrite_trace_outcome(traces, limit.trace_index, &limit.file, |stem| {
        TraceOutcome::Reject {
            stem,
            file: limit.file.clone(),
            reason: reason.to_owned(),
            fixes: fixes.to_vec(),
        }
    })
}

fn limit_hold_key(key: &str, per: Option<Duration>) -> String {
    match per {
        Some(window) => format!("limit:{key}/{}", format_duration_compact(window)),
        None => format!("limit:{key}"),
    }
}

fn limit_hold_raw_reason(
    key: &str,
    max: u32,
    per: Option<Duration>,
    count: usize,
    needed: usize,
) -> String {
    let scope = match per {
        Some(window) => format!("started in {}", format_duration_compact(window)),
        None => "running".to_owned(),
    };
    if needed > 1 {
        format!("limit `{key}` reached ({count}/{max} {scope}, this launch needs {needed})")
    } else {
        format!("limit `{key}` reached ({count}/{max} {scope})")
    }
}

fn limit_hold_with_traces(
    traces: Vec<SeatTraceEntry>,
    limit: &SeatLimit,
    count: usize,
    needed: usize,
) -> (String, String, Vec<SeatTraceEntry>) {
    let per = limit.per.map(LimitWindow::as_duration);
    let hold_key = limit_hold_key(&limit.key, per);
    let raw_reason = limit
        .reason
        .clone()
        .unwrap_or_else(|| limit_hold_raw_reason(&limit.key, limit.max, per, count, needed));
    let reason = super::middleware::format_hold_reason(&limit.file, &limit.seat, &raw_reason);
    let hold_traces = rewrite_trace_outcome(traces, limit.trace_index, &limit.file, |stem| {
        TraceOutcome::Hold {
            stem,
            file: limit.file.clone(),
            reason: raw_reason,
            key: hold_key.clone(),
        }
    });
    (reason, hold_key, hold_traces)
}

fn stale_limit_hold_with_traces(
    traces: Vec<SeatTraceEntry>,
    tightest: &BTreeMap<(&str, Option<LimitWindow>), &SeatLimit>,
    needed_counts: &BTreeMap<&str, usize>,
    key: &str,
    max: u32,
    per: Option<Duration>,
    count: usize,
) -> (String, String, Vec<SeatTraceEntry>) {
    let needed = needed_counts.get(key).copied().unwrap_or(1);
    let Some(&limit) = tightest.iter().find_map(|((entry_key, window), limit)| {
        (*entry_key == key && window.map(LimitWindow::as_duration) == per).then_some(limit)
    }) else {
        return (
            limit_hold_raw_reason(key, max, per, count, needed),
            limit_hold_key(key, per),
            traces,
        );
    };
    limit_hold_with_traces(traces, limit, count, needed)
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
        limits: Vec<SeatLimit>,
        exclude_launch: Option<AgentSessionId>,
        census: Option<crate::harness::throttle::LabelCensus>,
        starts: Option<crate::harness::throttle::LaunchStarts>,
        headroom_hold: Option<super::workflow_host::HeadroomHold>,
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
        limits: &'a [LabelLimit],
        exclude_launch: Option<&'a AgentSessionId>,
    },
}

enum AdmissionResult {
    Admitted(AdmittedStart),
    Held {
        kind: HoldKind,
        text: String,
    },
    OverLimit {
        key: String,
        max: u32,
        per: Option<Duration>,
        count: usize,
    },
}

impl From<AdmitOutcome> for AdmissionResult {
    fn from(outcome: AdmitOutcome) -> Self {
        match outcome {
            AdmitOutcome::Admitted(admitted) => Self::Admitted(admitted),
            AdmitOutcome::Held { kind, text } => Self::Held { kind, text },
            AdmitOutcome::OverLimit {
                key,
                max,
                per,
                count,
            } => Self::OverLimit {
                key,
                max,
                per,
                count,
            },
        }
    }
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

fn middleware_hold(
    logger: Option<&mut AttemptMiddlewareLogger>,
    class: StartClass,
    traces: &[SeatTraceEntry],
    reason: String,
    key: String,
    now: jiff::Timestamp,
) -> std::result::Result<HeldBy, MiddlewareError> {
    if let Some(logger) = logger {
        logger.record_hold(
            traces,
            MiddlewareHoldKey {
                reason: reason.clone(),
                key: key.clone(),
            },
            now,
        );
    }
    if class == StartClass::WorkflowStep {
        return Err(MiddlewareError::Hold { reason, key });
    }
    Ok(HeldBy::Middleware { reason, key })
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
                admit_once(config, &request, skip).map(AdmissionResult::from)
            }
            AdmissionCall::AutomatedShot {
                request,
                gives_up_ms,
            } => try_admit(config, &request, Some(gives_up_ms)).map(AdmissionResult::from),
            AdmissionCall::ReserveOnly {
                reservations,
                limits,
                exclude_launch,
            } => {
                admit_reservations(reservations, limits, exclude_launch).map(AdmissionResult::from)
            }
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
    let mut stale_retries = 0usize;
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
            }) => middleware_hold(
                logger.as_deref_mut(),
                class,
                &traces,
                reason,
                key,
                attempt_now,
            )?,
            Ok(AttemptStep::Ready {
                value,
                admission,
                reservations,
                limits,
                exclude_launch,
                census,
                starts,
                headroom_hold,
                traces,
            }) => {
                debug_assert!(
                    limits.iter().all(|limit| {
                        reservations
                            .iter()
                            .any(|seat| seat.labels.iter().any(|label| label == &limit.key))
                    }),
                    "every limited key must label at least one seat of the launch"
                );
                let tightest = tightest_seat_limits(&limits);
                let needed_counts = launch_label_counts(&reservations);
                if let Some((limit, needed)) = check_whole_launch_limits(&needed_counts, &tightest)
                {
                    let (reason, fixes) = whole_launch_reject_detail(limit, needed);
                    if let Some(logger) = logger.as_deref_mut() {
                        let reject_traces =
                            traces_with_limit_reject(traces, limit, &reason, &fixes);
                        logger.record_traces(&reject_traces, attempt_now);
                    }
                    return Err(MiddlewareError::Reject {
                        file: limit.file.clone(),
                        seat: limit.seat.clone(),
                        reason,
                        fixes,
                    }
                    .into());
                }
                if let Some(hold) = headroom_hold {
                    if let Some(logger) = logger.as_deref_mut()
                        && !traces.is_empty()
                    {
                        logger.record_traces(&traces, attempt_now);
                    }
                    return Err(hold.into());
                }
                if (census.is_some() || starts.is_some())
                    && let Some((limit, count, needed)) = check_whole_launch_capacity(
                        census.as_ref(),
                        starts.as_ref(),
                        attempt_ms,
                        &needed_counts,
                        &tightest,
                    )
                {
                    let (reason, hold_key, hold_traces) =
                        limit_hold_with_traces(traces, limit, count, needed);
                    middleware_hold(
                        logger.as_deref_mut(),
                        class,
                        &hold_traces,
                        reason,
                        hold_key,
                        attempt_now,
                    )?
                } else {
                    if let Some(held) = last_hold.as_ref()
                        && clock.now_ms() >= deadline_ms
                    {
                        if let Some(logger) = logger.as_deref_mut() {
                            logger.record_accepted(&traces, attempt_now);
                        }
                        return Err(held.clone().into_timeout(wait));
                    }
                    let throttle_limits: Vec<LabelLimit> = tightest
                        .iter()
                        .map(|((key, _), limit)| LabelLimit {
                            key: (*key).to_owned(),
                            max: limit.max,
                            per: limit.per.map(LimitWindow::as_duration),
                        })
                        .collect();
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
                            limits: &throttle_limits,
                            exclude_launch: exclude_launch.as_ref(),
                        });
                    let call = match (class, request) {
                        (StartClass::WorkflowStep, Some(request)) => {
                            Some(AdmissionCall::WorkflowOnce {
                                request,
                                skip: ctx.skip_capacity,
                            })
                        }
                        (StartClass::Automated, Some(request)) => {
                            Some(AdmissionCall::AutomatedShot {
                                request,
                                gives_up_ms: deadline_ms,
                            })
                        }
                        _ if !reservations.is_empty() => Some(AdmissionCall::ReserveOnly {
                            reservations: &reservations,
                            limits: &throttle_limits,
                            exclude_launch: exclude_launch.as_ref(),
                        }),
                        _ => None,
                    };
                    let answer = match call {
                        Some(call) => admit(ctx.throttle, call),
                        None => Ok(AdmissionResult::Admitted(AdmittedStart::default())),
                    };
                    if !matches!(answer, Ok(AdmissionResult::OverLimit { .. }))
                        && let Some(logger) = logger.as_deref_mut()
                    {
                        logger.record_accepted(&traces, attempt_now);
                    }
                    match answer {
                        Ok(AdmissionResult::Admitted(admitted)) => {
                            return Ok((value, admitted));
                        }
                        Ok(AdmissionResult::Held { kind, text }) => HeldBy::Machine { kind, text },
                        Err(err) => {
                            return Err(err.into());
                        }
                        Ok(AdmissionResult::OverLimit {
                            key,
                            max,
                            per,
                            count,
                        }) => {
                            let now = clock.now_ms();
                            if stale_retries < MAX_STALE_RETRIES
                                && (class == StartClass::WorkflowStep || now < deadline_ms)
                            {
                                stale_retries += 1;
                                attempt_ms = now;
                                continue;
                            }
                            let (reason, hold_key, hold_traces) = stale_limit_hold_with_traces(
                                traces,
                                &tightest,
                                &needed_counts,
                                &key,
                                max,
                                per,
                                count,
                            );
                            middleware_hold(
                                logger.as_deref_mut(),
                                class,
                                &hold_traces,
                                reason,
                                hold_key,
                                attempt_now,
                            )?
                        }
                    }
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
        stale_retries = 0;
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
