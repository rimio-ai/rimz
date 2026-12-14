use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;

use super::middleware::MiddlewareError;
use super::{Interaction, Notice, Starter};
use crate::agents::AgentState;
use crate::config::{ThrottleConfig, WorktreeConfig};
use crate::harness::throttle::{
    AdmitOutcome, POLL_INTERVAL, StartRequest, ThrottleError, Turn, admit_once, try_admit,
};
use crate::ids::{AgentKind, HoldKind};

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
    },
    Hold {
        reason: String,
        key: String,
    },
}

enum AdmissionCall {
    WorkflowOnce { skip: bool },
    AutomatedShot { gives_up_ms: u64 },
}

enum AdmissionResult {
    Turn(Option<Turn>),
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
    attempt: impl FnMut(jiff::Timestamp, &mut dyn Interaction) -> Result<AttemptStep<T>>,
) -> Result<(T, Option<Turn>)> {
    run_attempts_with(
        class,
        ctx,
        interaction,
        clock,
        |config, request, call| match call {
            AdmissionCall::WorkflowOnce { skip } => {
                admit_once(config, request, skip).map(AdmissionResult::Turn)
            }
            AdmissionCall::AutomatedShot { gives_up_ms } => {
                match try_admit(config, request, Some(gives_up_ms))? {
                    AdmitOutcome::Turn(turn) => Ok(AdmissionResult::Turn(Some(turn))),
                    AdmitOutcome::Held { kind, text } => Ok(AdmissionResult::Held { kind, text }),
                }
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
    mut admit: impl FnMut(
        &ThrottleConfig,
        &StartRequest<'_>,
        AdmissionCall,
    ) -> std::result::Result<AdmissionResult, ThrottleError>,
    mut attempt: impl FnMut(jiff::Timestamp, &mut dyn Interaction) -> Result<AttemptStep<T>>,
) -> Result<(T, Option<Turn>)> {
    let wait = ctx.throttle.wait_timeout();
    let mut attempt_ms = clock.now_ms();
    let deadline_ms = attempt_ms.saturating_add(duration_ms(wait));
    let mut last_reported: Option<HeldBy> = None;
    let mut last_hold: Option<HeldBy> = None;
    loop {
        let held = match attempt(timestamp_from_ms(attempt_ms), interaction)? {
            AttemptStep::Hold { reason, key } => {
                if class == StartClass::WorkflowStep {
                    return Err(MiddlewareError::Hold { reason, key }.into());
                }
                HeldBy::Middleware { reason, key }
            }
            AttemptStep::Ready { value, admission } => {
                if let Some(held) = last_hold.as_ref()
                    && clock.now_ms() >= deadline_ms
                {
                    return Err(held.clone().into_timeout(wait));
                }
                let Some(admission) = admission.filter(|admission| !admission.groups.is_empty())
                else {
                    return Ok((value, None));
                };
                let call = match class {
                    StartClass::Typed => return Ok((value, None)),
                    StartClass::WorkflowStep => AdmissionCall::WorkflowOnce {
                        skip: ctx.skip_capacity,
                    },
                    StartClass::Automated => AdmissionCall::AutomatedShot {
                        gives_up_ms: deadline_ms,
                    },
                };
                let request = StartRequest {
                    root: ctx.root,
                    checkout: &admission.checkout,
                    groups: &admission.groups,
                    task: ctx.task,
                    automation_stamped: ctx.automation_stamped,
                };
                match admit(ctx.throttle, &request, call)? {
                    AdmissionResult::Turn(turn) => return Ok((value, turn)),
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
