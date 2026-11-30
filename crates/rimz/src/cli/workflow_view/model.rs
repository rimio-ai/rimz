//! View models and state readers for `rimz workflow show <RUN> [STEP]`.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use jiff::Timestamp;
use rimz::agents::AgentState;
use rimz::disk::paths::StatePaths;
use rimz::ids::{AgentKind, AgentSessionId, RunId};
use rimz::launcher::workflow_start;
use rimz::store::run::RunRecord;
use rimz::store::snapshot::SidebarSnapshot;
use rimz::store::workflow_run::{
    self as records, AnswerLine, DroppedStep, Ending, Hold, OpenStep, Paused, Pin, Record, Settled,
    Step, StepAgent, StepAgents, StepSeat, TimeoutAgent, TimeoutAgentState, TimeoutChild,
    TimeoutChildKind, TimeoutChildStop, TimeoutSnapshot, WatchLook, Work,
};
use rimz::transcript::{self, EntryOrigin, TranscriptEntry, TranscriptKind};
use serde::Serialize;
use serde_json::Value;

use super::resolve;

const CONVERSATION_TAIL: usize = 6;
const SHELL_LOG_TAIL: usize = 20;
const SHELL_LINE_BYTE_CAP: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct RunView {
    pub(crate) record: Record,
    pub(crate) run: RunSummary,
    pub(crate) steps: Vec<StepItem>,
    pub(crate) next: Vec<NextCommand>,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct StepView {
    pub(crate) run: RunSummary,
    pub(crate) step: StepItem,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) conversation: Option<ConversationView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) log: Option<LogTailView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) steps: Option<Vec<StepItem>>,
    pub(crate) next: Vec<NextCommand>,
    #[serde(skip)]
    pub(crate) total_steps: u64,
    #[serde(skip)]
    pub(crate) context_path: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) log_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct RunSummary {
    pub(crate) id: String,
    pub(crate) workflow: String,
    pub(crate) state: String,
    pub(crate) checkout: PathBuf,
    pub(crate) started: Timestamp,
    pub(crate) ended: Option<Timestamp>,
    pub(crate) took_ms: u64,
    pub(crate) launches: LaunchesView,
    pub(crate) timeout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) timeout_paused: Option<Paused>,
    pub(crate) failed_steps: Vec<u64>,
    pub(crate) ending: Option<RunEndingView>,
    #[serde(skip)]
    pub(crate) expires: Option<Timestamp>,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct LaunchesView {
    pub(crate) made: u32,
    pub(crate) cap: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(in crate::cli) enum RunEndingView {
    Done { returned: Value },
    Failed { step: Option<u64>, reason: String },
    Canceled,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct StepItem {
    pub(crate) number: u64,
    pub(crate) parent: Option<u64>,
    pub(crate) phase: Option<String>,
    pub(crate) block: String,
    pub(crate) summary: String,
    pub(crate) label: Option<String>,
    pub(crate) state: String,
    pub(crate) opened: Option<Timestamp>,
    pub(crate) settled: Option<Timestamp>,
    pub(crate) took_ms: Option<u64>,
    pub(crate) attempts: Option<u32>,
    pub(crate) input: Option<Value>,
    pub(crate) result: Option<Value>,
    pub(crate) failure: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<StepAgent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) seats: Option<Vec<StepSeat>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) board: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) at_timeout: Option<TimeoutView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_look: Option<WatchLook>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_message: Option<Option<LastMessageView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) hold: Option<HoldView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) live: Option<LiveView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) until: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) timeout_paused: Option<Paused>,
    pub(crate) view: String,
    #[serde(skip)]
    pub(crate) fallback_handle: Option<String>,
    #[serde(skip)]
    pub(crate) shell_last_line: Option<String>,
    #[serde(skip)]
    pub(crate) stopped_with_call: bool,
}

impl StepItem {
    /// Display handle for this step's agent or team leader, falling back to result/failure/open
    /// handles on legacy records.
    pub(super) fn display_handle(&self) -> Option<&str> {
        self.agent
            .as_ref()
            .and_then(|agent| agent.handle.as_deref())
            .or(self.fallback_handle.as_deref())
    }

    /// Plain Markdown report text when this is a succeeded `agent` or `team` step without `schema`.
    pub(super) fn plain_report(&self) -> Option<&str> {
        if self.state != "done" {
            return None;
        }
        let result = self.result.as_ref()?.as_object()?;
        match self.block.as_str() {
            "agent" => {
                let has_schema = self
                    .input
                    .as_ref()
                    .and_then(|input| input.get("schema"))
                    .is_some_and(|schema| !schema.is_null());
                if has_schema || result.len() != 2 {
                    return None;
                }
                result.get("handle")?.as_str()?;
                result.get("report")?.as_str()
            }
            "team" => {
                if result.len() != 1 {
                    return None;
                }
                result.get("report")?.as_str()
            }
            _ => None,
        }
    }

    pub(super) fn is_agent_or_team(&self) -> bool {
        matches!(self.block.as_str(), "agent" | "team")
    }
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct TimeoutView {
    pub(crate) agent: TimeoutAgent,
    pub(crate) children: Vec<TimeoutChildView>,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct TimeoutChildView {
    pub(crate) handle: Option<String>,
    pub(crate) kind: TimeoutChildKind,
    pub(crate) profile: Option<String>,
    pub(crate) provider: String,
    pub(crate) session: Option<String>,
    pub(crate) run: Option<String>,
    pub(crate) transcript: Option<String>,
    pub(crate) started: Option<Timestamp>,
    pub(crate) state: TimeoutAgentState,
    pub(crate) last_activity: Option<Timestamp>,
    pub(crate) task: Option<String>,
    pub(crate) stop: TimeoutChildStop,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stopped_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct HoldView {
    pub(crate) by: String,
    pub(crate) reason: Option<String>,
    pub(crate) since: Timestamp,
    pub(crate) gives_up: Option<Timestamp>,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct LiveView {
    pub(crate) state: TimeoutAgentState,
    pub(crate) since: Option<Timestamp>,
    pub(crate) last_activity: Option<Timestamp>,
    pub(crate) asks_user: bool,
    #[serde(skip)]
    pub(crate) ask: Option<String>,
    #[serde(skip)]
    pub(crate) actor_handle: Option<String>,
    #[serde(skip)]
    pub(crate) actor_provider: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct LastMessageView {
    pub(crate) at: Timestamp,
    pub(crate) text: String,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct ConversationView {
    pub(crate) entries: Vec<ConversationEntry>,
    pub(crate) shown: usize,
    pub(crate) total: usize,
    #[serde(skip)]
    pub(crate) human_entries: Vec<ConversationEntry>,
    #[serde(skip)]
    pub(crate) dropped_prompt: bool,
    #[serde(skip)]
    pub(crate) dropped_report: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct ConversationEntry {
    pub(crate) at: Timestamp,
    pub(crate) from: String,
    pub(crate) origin: EntryOrigin,
    pub(crate) text: String,
    #[serde(skip)]
    pub(crate) human_from: String,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::cli) struct LogTailView {
    pub(crate) path: PathBuf,
    pub(crate) lines: usize,
    pub(crate) tail: Vec<String>,
    #[serde(skip)]
    pub(crate) matches_stdout: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(in crate::cli) struct NextCommand {
    pub(crate) command: String,
    pub(crate) reads: String,
}

pub(in crate::cli) struct BuildContext<'a> {
    pub(crate) state: &'a StatePaths,
    pub(crate) record: &'a Record,
    pub(crate) foreign_root: Option<&'a Path>,
    pub(crate) reader: &'a rimz::address::AddressContext,
    pub(crate) now: Timestamp,
}

struct RoomCache {
    store: Option<rimz::Store>,
    snapshot: Option<SidebarSnapshot>,
    audit_agents: Option<Vec<AgentState>>,
    runs: Option<Vec<RunRecord>>,
    transcript_loaded: bool,
    transcript_entries: Vec<TranscriptEntry>,
}

impl RoomCache {
    fn open(state: &StatePaths) -> Self {
        let store = crate::cli::open_existing_store_at(state.clone())
            .ok()
            .flatten();
        let snapshot = store.as_ref().and_then(|s| s.snapshot_cached().ok());
        Self {
            store,
            snapshot,
            audit_agents: None,
            runs: None,
            transcript_loaded: false,
            transcript_entries: Vec::new(),
        }
    }

    fn runs(&mut self, state: &StatePaths) -> &[RunRecord] {
        self.runs
            .get_or_insert_with(|| rimz::harness::run::list(state).unwrap_or_default())
    }

    fn audit_agents(&mut self) -> &[AgentState] {
        self.audit_agents.get_or_insert_with(|| {
            self.store
                .as_ref()
                .and_then(|s| s.runtime_projection(rimz::RuntimeScope::Audit).ok())
                .map(|p| p.agents)
                .unwrap_or_default()
        })
    }

    fn transcript(&mut self, state: &StatePaths, since: Option<Timestamp>) -> &[TranscriptEntry] {
        if !self.transcript_loaded {
            self.transcript_loaded = true;
            self.transcript_entries = match since {
                Some(ts) => transcript::read_since(state, ts)
                    .map(|r| r.entries)
                    .unwrap_or_default(),
                None => transcript::read_all(state).unwrap_or_default(),
            };
        }
        &self.transcript_entries
    }
}

pub(in crate::cli) fn build_run_view(ctx: &BuildContext<'_>) -> Result<RunView> {
    let paths = ctx.state.workflow_run(&ctx.record.id);
    let raw_steps = records::steps(&paths, ctx.record)?;
    let mut cache = RoomCache::open(ctx.state);
    let earliest_opened = earliest_transcript_floor(&raw_steps);

    let mut steps = Vec::with_capacity(raw_steps.len());
    for raw in &raw_steps {
        let item = project_step(ctx, raw, &mut cache, earliest_opened, false);
        steps.push(item);
    }

    let failed_steps: Vec<u64> = steps
        .iter()
        .filter(|step| step.state == "failed")
        .map(|step| step.number)
        .collect();
    let run = build_run_summary(ctx.record, ctx.now, failed_steps);

    let mut next = Vec::new();
    if let Some(first_failed) = run.failed_steps.first().copied() {
        next.push(NextCommand {
            command: resolve::show_step_command(
                ctx.record.id.as_str(),
                first_failed,
                ctx.foreign_root,
            ),
            reads: "the first failed step".into(),
        });
    } else if let Some(first_open) = steps
        .iter()
        .find(|step| matches!(step.state.as_str(), "running" | "held" | "due" | "starting"))
    {
        next.push(NextCommand {
            command: resolve::show_step_command(
                ctx.record.id.as_str(),
                first_open.number,
                ctx.foreign_root,
            ),
            reads: "the first open step".into(),
        });
    }
    if matches!(run.state.as_str(), "failed" | "canceled")
        && workflow_start::can_resume(ctx.state, ctx.record)
    {
        next.push(NextCommand {
            command: resolve::resume_command(ctx.record.id.as_str(), ctx.foreign_root),
            reads: "resume the run".into(),
        });
    }

    Ok(RunView {
        record: ctx.record.clone(),
        run,
        steps,
        next,
    })
}

pub(in crate::cli) fn build_step_view(
    ctx: &BuildContext<'_>,
    step_number: u64,
) -> Result<StepView> {
    let paths = ctx.state.workflow_run(&ctx.record.id);
    let raw_steps = records::steps(&paths, ctx.record)?;
    let all_numbers = all_resolvable_step_numbers(&raw_steps, ctx.record);
    let total_steps = all_numbers.last().copied().unwrap_or(0);
    let failed_steps: Vec<u64> = raw_steps
        .iter()
        .filter(|step| is_failed_raw(step))
        .map(Step::number)
        .collect();
    let run = build_run_summary(ctx.record, ctx.now, failed_steps);

    let Some(target) = raw_steps.iter().find(|step| step.number() == step_number) else {
        if let Some((step, next)) = resolve_synthetic_step(ctx, &raw_steps, step_number) {
            return Ok(StepView {
                run,
                step,
                conversation: None,
                log: None,
                steps: None,
                next,
                total_steps,
                context_path: None,
                log_path: None,
            });
        }
        if let (Some(first), Some(last)) = (all_numbers.first(), all_numbers.last()) {
            bail!(
                "run {} has no step {step_number}; its steps are {first} to {last}",
                ctx.record.id,
            );
        }
        bail!(
            "run {} has no step {step_number}; it has no steps yet",
            ctx.record.id
        );
    };

    let mut cache = RoomCache::open(ctx.state);
    let earliest_opened = earliest_transcript_floor(&raw_steps);
    let step = project_step(ctx, target, &mut cache, earliest_opened, true);

    let conversation = if step.is_agent_or_team() {
        build_conversation(&step, ctx.state, &mut cache, earliest_opened)
    } else {
        None
    };

    let (log, log_path, context_path) = if step.block == "shell" {
        read_shell_files(target)
    } else {
        (None, None, None)
    };

    let child_steps = if step.block == "workflow" {
        Some(build_workflow_children(
            ctx,
            target,
            &raw_steps,
            &mut cache,
            earliest_opened,
        ))
    } else {
        None
    };

    let next = build_step_next(
        ctx,
        target,
        &step,
        conversation.as_ref(),
        child_steps.as_deref(),
        &mut cache,
        earliest_opened,
    );

    Ok(StepView {
        run,
        step,
        conversation,
        log,
        steps: child_steps,
        next,
        total_steps,
        context_path,
        log_path,
    })
}

fn all_resolvable_step_numbers(raw_steps: &[Step], record: &Record) -> BTreeSet<u64> {
    let mut numbers = BTreeSet::new();
    for step in raw_steps {
        numbers.insert(step.number());
        if let Step::Answered(line) | Step::Called(line) = step {
            for dropped in &line.dropped {
                numbers.insert(dropped.number);
            }
        }
    }
    if let Some(ended) = &record.ended {
        for &number in &ended.open {
            numbers.insert(number);
        }
        if let Ending::Failed {
            step: Some(number), ..
        } = &ended.ending
        {
            numbers.insert(*number);
        }
    }
    numbers
}

/// Resolve a step number that is absent from `raw_steps` because it was dropped by a closing
/// `workflow` call or stopped when the run ended (including launch-cap / step-cap / replay
/// endings that name the step in `ended.open` or `Ending::Failed { step }`).
fn resolve_synthetic_step(
    ctx: &BuildContext<'_>,
    raw_steps: &[Step],
    step_number: u64,
) -> Option<(StepItem, Vec<NextCommand>)> {
    for raw in raw_steps {
        let (Step::Answered(closing) | Step::Called(closing)) = raw else {
            continue;
        };
        if let Some(dropped) = closing.dropped.iter().find(|d| d.number == step_number) {
            let mut item = dropped_step_item(ctx, closing.number, dropped);
            item.settled = Some(closing.at);
            let next = vec![NextCommand {
                command: resolve::show_step_command(
                    ctx.record.id.as_str(),
                    closing.number,
                    ctx.foreign_root,
                ),
                reads: "the workflow call that stopped this step".into(),
            }];
            return Some((item, next));
        }
    }
    let ended = ctx.record.ended.as_ref()?;
    let failed_here = match &ended.ending {
        Ending::Failed {
            reason,
            step: Some(n),
            failure,
        } if *n == step_number => Some((reason, failure.as_ref())),
        _ => None,
    };
    if failed_here.is_none() && !ended.open.contains(&step_number) {
        return None;
    }
    let (block, failure) = match failed_here {
        Some((reason, failure)) => {
            let block = failure
                .and_then(|f| f.get("block"))
                .and_then(Value::as_str)
                .unwrap_or("step")
                .to_owned();
            let val = failure.cloned().unwrap_or_else(|| {
                serde_json::json!({
                    "reason": reason,
                    "step": step_number,
                })
            });
            (block, val)
        }
        None => (
            "step".to_owned(),
            serde_json::json!({
                "cause": "canceled",
                "reason": "stopped with the run",
                "step": step_number,
            }),
        ),
    };
    let item = StepItem {
        number: step_number,
        parent: None,
        phase: None,
        block,
        summary: String::new(),
        label: None,
        state: "failed".to_owned(),
        opened: None,
        settled: Some(ended.at),
        took_ms: None,
        attempts: None,
        input: None,
        result: None,
        failure: Some(failure),
        agent: None,
        seats: None,
        board: None,
        at_timeout: None,
        last_look: None,
        last_message: None,
        hold: None,
        live: None,
        until: None,
        timeout_paused: None,
        view: resolve::show_step_command(ctx.record.id.as_str(), step_number, ctx.foreign_root),
        fallback_handle: None,
        shell_last_line: None,
        stopped_with_call: false,
    };
    Some((item, Vec::new()))
}

fn is_failed_raw(step: &Step) -> bool {
    matches!(
        step,
        Step::Answered(AnswerLine {
            settled: Settled::Failure(_),
            ..
        }) | Step::Called(AnswerLine {
            settled: Settled::Failure(_),
            ..
        })
    )
}

fn earliest_transcript_floor(steps: &[Step]) -> Option<Timestamp> {
    let mut min: Option<Timestamp> = None;
    for step in steps {
        let opened = match step {
            Step::Answered(line) | Step::Called(line) => {
                // Any legacy step without `opened` means we may need older buckets.
                line.opened?
            }
            Step::Open(open) => open.opened,
        };
        min = Some(min.map_or(opened, |cur| cur.min(opened)));
    }
    min
}

fn build_run_summary(record: &Record, now: Timestamp, failed_steps: Vec<u64>) -> RunSummary {
    let ended_at = record.ended.as_ref().map(|ended| ended.at);
    let end_clock = ended_at.unwrap_or(now);
    let took_ms = duration_ms(record.created_at, end_clock);
    let ending = record.ended.as_ref().map(|ended| match &ended.ending {
        Ending::Done { result } => RunEndingView::Done {
            returned: result.clone(),
        },
        Ending::Failed { reason, step, .. } => RunEndingView::Failed {
            step: *step,
            reason: reason.clone(),
        },
        Ending::Canceled => RunEndingView::Canceled,
    });
    RunSummary {
        id: record.id.to_string(),
        workflow: record.origin.label(),
        state: record.state().to_owned(),
        checkout: record.checkout.clone(),
        started: record.created_at,
        ended: ended_at,
        took_ms,
        launches: LaunchesView {
            made: record.launches,
            cap: record.bounds.launches,
        },
        timeout: record.bounds.timeout.clone(),
        timeout_paused: record
            .ended
            .is_none()
            .then_some(record.bounds.paused)
            .flatten(),
        failed_steps,
        ending,
        expires: record.bounds.expires,
    }
}

fn project_step(
    ctx: &BuildContext<'_>,
    raw: &Step,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
    is_step_view: bool,
) -> StepItem {
    match raw {
        Step::Answered(line) | Step::Called(line) => {
            project_answered(ctx, line, cache, earliest_opened, is_step_view)
        }
        Step::Open(open) => project_open(ctx, open, cache, earliest_opened, is_step_view),
    }
}

fn project_answered(
    ctx: &BuildContext<'_>,
    line: &AnswerLine,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
    is_step_view: bool,
) -> StepItem {
    let (state, result, failure) = match &line.settled {
        Settled::Result(val) => ("done".to_owned(), Some(val.clone()), None),
        Settled::Failure(val) => ("failed".to_owned(), None, Some(val.clone())),
    };
    let took_ms = line.opened.map(|opened| duration_ms(opened, line.at));
    let label = step_label(&line.block, line.input.as_ref());
    let fallback_handle = result
        .as_ref()
        .and_then(|v| v.get("handle"))
        .or_else(|| failure.as_ref().and_then(|v| v.get("handle")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let at_timeout = line
        .at_timeout
        .as_ref()
        .map(|snap| project_timeout(ctx.state, snap));
    let seats = (!line.seats.is_empty()).then(|| line.seats.clone());
    let shell_last_line = if line.block == "shell" && state == "failed" {
        failure
            .as_ref()
            .and_then(|f| f.get("output"))
            .and_then(Value::as_str)
            .and_then(read_last_non_empty_line)
    } else {
        None
    };

    let agent = line.agent.clone().or_else(|| {
        (line.opened.is_none() && matches!(line.block.as_str(), "agent" | "team"))
            .then(|| pinned_step_agent(ctx.state, ctx.record, line.number, line.attempts, cache))
            .flatten()
    });
    let want_last_message =
        matches!(line.block.as_str(), "agent" | "team") && (is_step_view || state == "failed");
    let last_message = want_last_message.then(|| {
        agent.as_ref().and_then(|agent| {
            let session = agent.session.as_deref()?;
            find_last_message(
                ctx.state,
                cache,
                earliest_opened,
                &agent.provider,
                session,
                line.opened,
                Some(line.at),
            )
        })
    });

    StepItem {
        number: line.number,
        parent: line.parent,
        phase: line.phase.clone(),
        block: line.block.clone(),
        summary: line.summary.clone(),
        label,
        state,
        opened: line.opened,
        settled: Some(line.at),
        took_ms,
        attempts: line.attempts,
        input: line.input.clone(),
        result,
        failure,
        agent,
        seats,
        board: line.board.clone(),
        at_timeout,
        last_look: line.last_look.clone(),
        last_message,
        hold: None,
        live: None,
        until: None,
        timeout_paused: None,
        view: resolve::show_step_command(ctx.record.id.as_str(), line.number, ctx.foreign_root),
        fallback_handle,
        shell_last_line,
        stopped_with_call: false,
    }
}

/// Recover agent facts for a legacy settled step (written before `AnswerLine.agent` and
/// `AnswerLine.opened` existed) from its pinned supervised run record, matching the attempt when
/// known.
fn pinned_step_agent(
    state: &StatePaths,
    record: &Record,
    step_number: u64,
    attempts: Option<u32>,
    cache: &mut RoomCache,
) -> Option<StepAgent> {
    if attempts == Some(0) {
        return None;
    }
    let expected_attempt = attempts.map(|n| records::first_attempt(record.files) + n);
    let run = cache
        .runs(state)
        .iter()
        .filter(|run| {
            run.workflow_step.as_ref().is_some_and(|pin| {
                pin.run == record.id
                    && pin.step == step_number
                    && expected_attempt.is_none_or(|want| pin.attempt == want)
            })
        })
        .max_by_key(|run| {
            (
                run.workflow_step.as_ref().map_or(0, |pin| pin.attempt),
                run.started_at,
            )
        })?
        .clone();
    build_open_step_agent(Some(&run), None)
}

fn project_open(
    ctx: &BuildContext<'_>,
    open: &OpenStep,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
    is_step_view: bool,
) -> StepItem {
    let state = match &open.work {
        Work::Due => "due",
        Work::Held { .. } => "held",
        Work::Starting { .. } => "starting",
        Work::Command { .. }
        | Work::Launch { .. }
        | Work::Watch
        | Work::Sleep { .. }
        | Work::Workflow { .. } => "running",
    }
    .to_owned();
    let until = match open.work {
        Work::Sleep { until } => Some(until),
        _ => None,
    };
    let label = step_label(&open.block, Some(&open.object));
    let hold = match &open.work {
        Work::Held { since, hold } => {
            let (by, reason, gives_up) = match hold {
                Hold::Parallel => ("parallel".to_owned(), None, None),
                Hold::Room { reason, .. } => (
                    "room".to_owned(),
                    Some(reason.clone()),
                    ctx.record.give_up(open).or(ctx.record.give_up),
                ),
            };
            Some(HoldView {
                by,
                reason,
                since: *since,
                gives_up,
            })
        }
        _ => None,
    };

    let (agent, live, fallback_handle) = if let Work::Launch { launches, handle } = &open.work {
        let pin = Pin {
            run: ctx.record.id.clone(),
            step: open.number,
            attempt: open.attempt,
        };
        let (step_agent, live_view) = read_open_launch(ctx.state, &pin, launches, cache);
        (step_agent, Some(live_view), handle.clone())
    } else {
        (None, None, None)
    };

    let last_message = if matches!(open.block.as_str(), "agent" | "team") && is_step_view {
        Some(agent.as_ref().and_then(|agent| {
            let session = agent.session.as_deref()?;
            find_last_message(
                ctx.state,
                cache,
                earliest_opened,
                &agent.provider,
                session,
                Some(open.opened),
                None,
            )
        }))
    } else {
        None
    };

    StepItem {
        number: open.number,
        parent: open.parent,
        phase: open.phase.clone(),
        block: open.block.clone(),
        summary: open.summary.clone(),
        label,
        state,
        opened: Some(open.opened),
        settled: None,
        took_ms: Some(duration_ms(open.opened, ctx.now)),
        attempts: ctx.record.step_attempts(open),
        input: Some(open.object.clone()),
        result: None,
        failure: None,
        agent,
        seats: None,
        board: None,
        at_timeout: None,
        last_look: open.last_look.clone(),
        last_message,
        hold,
        live,
        until,
        timeout_paused: open.paused,
        view: resolve::show_step_command(ctx.record.id.as_str(), open.number, ctx.foreign_root),
        fallback_handle,
        shell_last_line: None,
        stopped_with_call: false,
    }
}

fn read_open_launch(
    state: &StatePaths,
    pin: &Pin,
    launches: &[String],
    cache: &mut RoomCache,
) -> (Option<StepAgent>, LiveView) {
    let runs = cache.runs(state).to_vec();
    let leader_run = runs
        .iter()
        .find(|run| run.workflow_step.as_ref() == Some(pin))
        .or_else(|| {
            launches
                .iter()
                .filter(|launch| !records::is_seat_launch(launch))
                .find_map(|launch| runs.iter().find(|run| run.run_id.as_str() == launch))
        });

    let (leader_holder, asking_holder) = match cache.snapshot.as_ref() {
        Some(snapshot) => {
            let step_agents = StepAgents::new(&runs, &snapshot.agents);
            let leader = launches
                .iter()
                .filter(|launch| !records::is_seat_launch(launch))
                .find_map(|launch| step_agents.agent(launch).cloned())
                .or_else(|| {
                    leader_run.and_then(|run| {
                        snapshot
                            .agents
                            .iter()
                            .find(|agent| run.matches_agent(agent))
                            .cloned()
                    })
                })
                .or_else(|| {
                    launches
                        .iter()
                        .find_map(|launch| step_agents.agent(launch).cloned())
                });
            let asking = launches
                .iter()
                .filter(|launch| step_agents.asking(launch))
                .find_map(|launch| step_agents.agent(launch).cloned());
            (leader, asking)
        }
        None => (None, None),
    };

    let step_agent = build_open_step_agent(leader_run, leader_holder.as_ref());
    let mut state_holder = asking_holder.or(leader_holder);
    if let Some(holder) = state_holder.as_mut()
        && !holder.agent_id.is_provisional()
        && let Ok(runtime) = rimz::RuntimePaths::for_state(state)
    {
        for touch in rimz::agent_activity::read_for_keys(
            &runtime,
            [(holder.kind.as_str(), holder.agent_id.as_str())],
        ) {
            if touch.at > holder.last_activity {
                holder.last_activity = touch.at;
            }
        }
    }

    let classified = TimeoutAgent::from_agent(state, state_holder.as_ref());
    let live = LiveView {
        state: classified.state,
        since: classified.since,
        last_activity: classified.last_activity,
        asks_user: classified.state == TimeoutAgentState::AskingUser,
        ask: classified.ask,
        actor_handle: classified.handle,
        actor_provider: classified.provider,
    };
    (step_agent, live)
}

fn build_open_step_agent(
    run: Option<&RunRecord>,
    holder: Option<&AgentState>,
) -> Option<StepAgent> {
    let provider = holder
        .map(|row| row.kind.to_string())
        .or_else(|| run.map(|r| r.kind.to_string()))?;
    let handle = holder
        .and_then(|row| row.name.as_deref())
        .or_else(|| run.and_then(|r| r.agent_name.as_deref()))
        .filter(|name| !name.is_empty())
        .map(|name| format!("@{name}"));
    let (session, transcript) = match holder {
        Some(row) if !row.agent_id.is_provisional() => (
            Some(row.agent_id.as_str().to_owned()),
            row.transcript_path.clone().or_else(|| {
                run.filter(|r| r.kind == row.kind && r.agent_id.as_ref() == Some(&row.agent_id))
                    .and_then(|r| r.transcript_path.clone())
            }),
        ),
        Some(_) => (None, None),
        None => match run
            .and_then(|r| r.agent_id.as_ref())
            .filter(|id| !id.is_provisional())
        {
            Some(id) => (
                Some(id.as_str().to_owned()),
                run.and_then(|r| r.transcript_path.clone()),
            ),
            None => (None, None),
        },
    };
    Some(StepAgent {
        handle,
        provider,
        session,
        run: run.map(|r| r.run_id.to_string()),
        transcript,
    })
}

fn project_timeout(state: &StatePaths, snap: &TimeoutSnapshot) -> TimeoutView {
    let children = snap
        .children
        .iter()
        .map(|child| project_timeout_child(state, child))
        .collect();
    TimeoutView {
        agent: snap.agent.clone(),
        children,
    }
}

fn project_timeout_child(state: &StatePaths, child: &TimeoutChild) -> TimeoutChildView {
    let stopped_at = child
        .run
        .as_deref()
        .and_then(|id| RunId::parse(id).ok())
        .and_then(|run_id| rimz::harness::run::load(state, &run_id).ok())
        .and_then(|record| record.completed_at);
    TimeoutChildView {
        handle: child.handle.clone(),
        kind: child.kind,
        profile: child.profile.clone(),
        provider: child.provider.clone(),
        session: child.session.clone(),
        run: child.run.clone(),
        transcript: child.transcript.clone(),
        started: child.started,
        state: child.state,
        last_activity: child.last_activity,
        task: child.task.clone(),
        stop: child.stop,
        stopped_at,
    }
}

fn step_label(block: &str, input: Option<&Value>) -> Option<String> {
    if !matches!(block, "shell" | "watch") {
        return None;
    }
    input?
        .get("label")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn duration_ms(start: Timestamp, end: Timestamp) -> u64 {
    end.duration_since(start).as_millis().max(0) as u64
}

fn read_last_non_empty_line(path: &str) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(SHELL_LINE_BYTE_CAP as u64);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(SHELL_LINE_BYTE_CAP as u64)
        .read_to_end(&mut buf)
        .ok()?;
    String::from_utf8_lossy(&buf)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

/// Read one `\n`-terminated (or EOF-terminated) line from `reader`, keeping at most `cap` bytes
/// in `out` while discarding any remainder up to the newline so pathological single-line logs
/// stay bounded in memory. Appends `…` when content bytes past `cap` were discarded. Returns
/// `Ok(false)` at EOF.
pub(super) fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<bool> {
    out.clear();
    let mut saw_any = false;
    let mut truncated = false;
    let mut pending_cr = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if truncated || pending_cr {
                out.extend_from_slice("…".as_bytes());
            }
            return Ok(saw_any);
        }
        saw_any = true;
        let (chunk, ended) = match buf.iter().position(|b| *b == b'\n') {
            Some(pos) => (&buf[..pos], Some(pos + 1)),
            None => (buf, None),
        };
        let take = chunk.len().min(cap.saturating_sub(out.len()));
        out.extend_from_slice(&chunk[..take]);
        let rest = &chunk[take..];
        if !rest.is_empty() {
            if pending_cr || truncated || rest != b"\r" {
                truncated = true;
                pending_cr = false;
            } else {
                pending_cr = true;
            }
        }
        if let Some(consume) = ended {
            reader.consume(consume);
            // A `pending_cr` directly before `\n` is the CRLF line ending, not cut content.
            if truncated {
                out.extend_from_slice("…".as_bytes());
            }
            return Ok(true);
        }
        let available = buf.len();
        reader.consume(available);
    }
}

fn read_shell_files(raw: &Step) -> (Option<LogTailView>, Option<PathBuf>, Option<PathBuf>) {
    let (log_path, stdout) = match raw {
        Step::Answered(line) | Step::Called(line) => match &line.settled {
            Settled::Result(val) | Settled::Failure(val) => (
                val.get("output")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from),
                val.get("stdout").and_then(Value::as_str),
            ),
        },
        Step::Open(open) => match &open.work {
            Work::Command { dir, .. } => (Some(dir.join("output.log")), None),
            _ => (None, None),
        },
    };
    let context_path = log_path
        .as_deref()
        .and_then(Path::parent)
        .map(|dir| dir.join("context.json"))
        .filter(|path| path.is_file());

    let log_view = log_path.as_ref().and_then(|path| {
        let file = fs::File::open(path).ok()?;
        let file_len = file.metadata().ok()?.len();
        let stdout_trimmed = stdout.map(str::trim).filter(|s| !s.is_empty());
        let matches_stdout = stdout_trimmed.is_some_and(|out| {
            let max_bytes = (out.len() as u64).saturating_add(1024);
            file_len <= max_bytes
                && fs::read(path)
                    .ok()
                    .is_some_and(|bytes| String::from_utf8_lossy(&bytes).trim() == out)
        });
        let mut reader = BufReader::new(file);
        let mut raw_line = Vec::new();
        let mut tail: VecDeque<String> = VecDeque::with_capacity(SHELL_LOG_TAIL);
        let mut total = 0usize;
        while read_bounded_line(&mut reader, &mut raw_line, SHELL_LINE_BYTE_CAP).ok()? {
            total += 1;
            let trimmed_cr = raw_line.strip_suffix(b"\r").unwrap_or(&raw_line);
            let line = String::from_utf8_lossy(trimmed_cr).into_owned();
            if tail.len() == SHELL_LOG_TAIL {
                tail.pop_front();
            }
            tail.push_back(line);
        }
        Some(LogTailView {
            path: path.clone(),
            lines: total,
            tail: tail.into_iter().collect(),
            matches_stdout,
        })
    });
    (log_view, log_path, context_path)
}

fn session_entries(
    state: &StatePaths,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
    provider: &str,
    session: &str,
    opened: Option<Timestamp>,
    settled: Option<Timestamp>,
) -> Vec<TranscriptEntry> {
    let matched: Vec<TranscriptEntry> = cache
        .transcript(state, earliest_opened)
        .iter()
        .filter(|entry| {
            entry.kind.as_str() == provider
                && entry.agent_id.as_str() == session
                && opened.is_none_or(|o| entry.at >= o)
                && settled.is_none_or(|s| entry.at <= s)
        })
        .cloned()
        .collect();
    dedup_session_asks(matched)
}

fn dedup_session_asks(entries: Vec<TranscriptEntry>) -> Vec<TranscriptEntry> {
    let answered_ids: HashSet<_> = entries
        .iter()
        .filter(|entry| entry.entry == TranscriptKind::Answer)
        .filter_map(|entry| entry.id.as_ref())
        .cloned()
        .collect();
    let mut latest_ask: Option<(usize, Timestamp)> = None;
    for (idx, entry) in entries.iter().enumerate() {
        if entry.entry == TranscriptKind::Ask && latest_ask.is_none_or(|(_, at)| entry.at >= at) {
            latest_ask = Some((idx, entry.at));
        }
    }
    let latest_idx = latest_ask.map(|(idx, _)| idx);
    entries
        .into_iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            if entry.entry == TranscriptKind::Ask {
                let is_latest = latest_idx == Some(idx);
                let is_answered = entry
                    .id
                    .as_ref()
                    .is_some_and(|id| answered_ids.contains(id));
                return (is_latest || is_answered).then_some(entry);
            }
            Some(entry)
        })
        .collect()
}

fn find_last_message(
    state: &StatePaths,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
    provider: &str,
    session: &str,
    opened: Option<Timestamp>,
    settled: Option<Timestamp>,
) -> Option<LastMessageView> {
    let entries = session_entries(
        state,
        cache,
        earliest_opened,
        provider,
        session,
        opened,
        settled,
    );
    entries
        .into_iter()
        .rev()
        .find(|entry| entry.entry == TranscriptKind::Assistant && !entry.text.trim().is_empty())
        .map(|entry| LastMessageView {
            at: entry.at,
            text: entry.text,
        })
}

fn build_conversation(
    step: &StepItem,
    state: &StatePaths,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
) -> Option<ConversationView> {
    let agent = step.agent.as_ref()?;
    let session = agent.session.as_deref()?;
    let raw = session_entries(
        state,
        cache,
        earliest_opened,
        &agent.provider,
        session,
        step.opened,
        step.settled,
    );
    if raw.is_empty() {
        return None;
    }

    let agent_handle = richest_transcript_handle(&raw, &agent.provider);
    let projected: Vec<(TranscriptKind, ConversationEntry)> = raw
        .into_iter()
        .map(|entry| {
            let kind = entry.entry;
            let origin = entry.origin();
            let (from, human_from) = project_sender(&entry, origin, &agent_handle);
            let text = project_entry_text(&entry);
            (
                kind,
                ConversationEntry {
                    at: entry.at,
                    from,
                    origin,
                    text,
                    human_from,
                },
            )
        })
        .collect();

    let total = projected.len();
    let json_start = total.saturating_sub(CONVERSATION_TAIL);
    let json_entries: Vec<ConversationEntry> = projected[json_start..]
        .iter()
        .map(|(_, entry)| entry.clone())
        .collect();

    let prompt_text = step
        .input
        .as_ref()
        .and_then(|input| input.get("prompt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let report_text = step.plain_report().map(str::trim).filter(|s| !s.is_empty());

    let prompt_drop_idx = prompt_text.and_then(|prompt| {
        projected.iter().position(|(kind, entry)| {
            matches!(kind, TranscriptKind::Prompt | TranscriptKind::Message) && {
                let body = entry.text.trim();
                body == prompt || body.starts_with(prompt)
            }
        })
    });
    let report_drop_idx = report_text.and_then(|report| {
        projected.iter().rposition(|(kind, entry)| {
            *kind == TranscriptKind::Assistant && {
                let body = entry.text.trim();
                !body.is_empty() && (body == report || report.ends_with(body))
            }
        })
    });

    let filtered: Vec<ConversationEntry> = projected
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| Some(*idx) != prompt_drop_idx && Some(*idx) != report_drop_idx)
        .map(|(_, (_, entry))| entry)
        .collect();
    let human_start = filtered.len().saturating_sub(CONVERSATION_TAIL);
    let human_entries = filtered[human_start..].to_vec();

    Some(ConversationView {
        shown: json_entries.len(),
        entries: json_entries,
        total,
        human_entries,
        dropped_prompt: prompt_drop_idx.is_some(),
        dropped_report: report_drop_idx.is_some(),
    })
}

fn richest_transcript_handle(entries: &[TranscriptEntry], provider: &str) -> String {
    let mut role: Option<&str> = None;
    let mut name: Option<&str> = None;
    for entry in entries {
        if entry.role.is_some() {
            role = entry.role.as_deref();
        }
        if entry.name.is_some() {
            name = entry.name.as_deref();
        }
    }
    rimz::agents::petname::sender_handle(role, name, &AgentKind::new_unchecked(provider))
}

fn project_sender(
    entry: &TranscriptEntry,
    origin: EntryOrigin,
    agent_handle: &str,
) -> (String, String) {
    match entry.entry {
        TranscriptKind::Assistant | TranscriptKind::Ask | TranscriptKind::Error => {
            (agent_handle.to_owned(), agent_handle.to_owned())
        }
        TranscriptKind::Prompt
        | TranscriptKind::Message
        | TranscriptKind::SubagentReport
        | TranscriptKind::Wait
        | TranscriptKind::Answer => match origin {
            EntryOrigin::Human => (transcript::HUMAN_FROM.to_owned(), "you".to_owned()),
            EntryOrigin::Harness => {
                let raw = entry.from.as_deref().unwrap_or(transcript::HARNESS_FROM);
                let normalized = if raw.starts_with('@') {
                    raw.to_owned()
                } else {
                    format!("@{raw}")
                };
                (normalized.clone(), normalized)
            }
            EntryOrigin::Agent => {
                let raw = entry.from.as_deref().unwrap_or(agent_handle);
                let normalized = if raw.starts_with('@') {
                    raw.to_owned()
                } else {
                    format!("@{raw}")
                };
                (normalized.clone(), normalized)
            }
        },
    }
}

fn project_entry_text(entry: &TranscriptEntry) -> String {
    if !entry.text.trim().is_empty() {
        return entry.text.clone();
    }
    if entry.entry == TranscriptKind::Answer && !entry.answers.is_empty() {
        return transcript::answers_text(&entry.answers);
    }
    if entry.entry == TranscriptKind::Ask && !entry.questions.is_empty() {
        return entry
            .questions
            .iter()
            .map(|q| q.question.trim())
            .filter(|q| !q.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
    entry.text.clone()
}

fn build_workflow_children(
    ctx: &BuildContext<'_>,
    parent_step: &Step,
    all_raw: &[Step],
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
) -> Vec<StepItem> {
    let parent_num = parent_step.number();
    let mut children = Vec::new();
    let mut seen_numbers = HashSet::new();

    for raw in all_raw {
        if raw.parent() == Some(parent_num) {
            seen_numbers.insert(raw.number());
            children.push(project_step(ctx, raw, cache, earliest_opened, false));
        }
    }

    if let Step::Answered(line) | Step::Called(line) = parent_step {
        for dropped in &line.dropped {
            if seen_numbers.contains(&dropped.number) {
                continue;
            }
            children.push(dropped_step_item(ctx, parent_num, dropped));
        }
    }
    children.sort_by_key(|step| step.number);
    children
}

fn dropped_step_item(ctx: &BuildContext<'_>, closing_call: u64, dropped: &DroppedStep) -> StepItem {
    StepItem {
        number: dropped.number,
        parent: None,
        phase: None,
        block: dropped.block.clone(),
        summary: dropped.summary.clone(),
        label: None,
        state: "failed".to_owned(),
        opened: None,
        settled: None,
        took_ms: None,
        attempts: None,
        input: None,
        result: None,
        failure: Some(serde_json::json!({
            "block": dropped.block,
            "cause": "canceled",
            "reason": format!("stopped with the call (step {closing_call})"),
            "step": dropped.number,
        })),
        agent: None,
        seats: None,
        board: None,
        at_timeout: None,
        last_look: None,
        last_message: None,
        hold: None,
        live: None,
        until: None,
        timeout_paused: None,
        view: resolve::show_step_command(ctx.record.id.as_str(), dropped.number, ctx.foreign_root),
        fallback_handle: None,
        shell_last_line: None,
        stopped_with_call: true,
    }
}

fn build_step_next(
    ctx: &BuildContext<'_>,
    raw: &Step,
    step: &StepItem,
    conversation: Option<&ConversationView>,
    children: Option<&[StepItem]>,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
) -> Vec<NextCommand> {
    if step.block == "workflow" {
        let Some(children) = children else {
            return Vec::new();
        };
        let real_children: Vec<&StepItem> = children
            .iter()
            .filter(|child| !child.stopped_with_call)
            .collect();
        let picked = real_children
            .iter()
            .copied()
            .find(|child| child.state == "failed")
            .or_else(|| {
                real_children.iter().copied().find(|child| {
                    matches!(
                        child.state.as_str(),
                        "running" | "held" | "due" | "starting"
                    )
                })
            })
            .or_else(|| real_children.last().copied());
        return picked
            .map(|child| {
                vec![NextCommand {
                    command: resolve::show_step_command(
                        ctx.record.id.as_str(),
                        child.number,
                        ctx.foreign_root,
                    ),
                    reads: "step inside the called workflow".into(),
                }]
            })
            .unwrap_or_default();
    }

    if !step.is_agent_or_team() {
        return Vec::new();
    }

    // Open live agent or team step: point straight to `agents focus` when the pane is bound and
    // the printed target resolves uniquely in the live snapshot.
    if let Step::Open(open) = raw
        && let Work::Launch { launches, .. } = &open.work
        && let Some(target) = live_focus_target(ctx, open, launches, cache)
    {
        return vec![NextCommand {
            command: resolve::focus_command(&target, ctx.foreign_root),
            reads: "focus the live agent's pane".into(),
        }];
    }

    // Team step with recorded seats: one transcript command per seat that resolves.
    if step.block == "team"
        && let Some(seats) = step.seats.as_deref()
        && !seats.is_empty()
    {
        let mut next = Vec::new();
        for seat in seats {
            let Some(session) = seat.session.as_deref() else {
                continue;
            };
            if session_resolves_transcript(
                ctx.state,
                cache,
                earliest_opened,
                &seat.provider,
                session,
                None,
            ) {
                next.push(NextCommand {
                    command: resolve::transcript_command(session, ctx.foreign_root),
                    reads: "the whole conversation RimZ recorded".into(),
                });
            }
        }
        return next;
    }

    let Some(agent) = step.agent.as_ref() else {
        return Vec::new();
    };
    let Some(session) = agent.session.as_deref() else {
        return Vec::new();
    };
    let mut next = Vec::new();
    if session_resolves_transcript(
        ctx.state,
        cache,
        earliest_opened,
        &agent.provider,
        session,
        conversation,
    ) {
        next.push(NextCommand {
            command: resolve::transcript_command(session, ctx.foreign_root),
            reads: "the whole conversation RimZ recorded".into(),
        });
    }
    if session_resolves_history(ctx.record, cache, &agent.provider, session) {
        next.push(NextCommand {
            command: resolve::history_command(session, ctx.foreign_root),
            reads: "each turn's start, duration, tokens, and cost".into(),
        });
    }
    next
}

fn live_focus_target(
    ctx: &BuildContext<'_>,
    open: &OpenStep,
    launches: &[String],
    cache: &mut RoomCache,
) -> Option<String> {
    let runs = cache.runs(ctx.state).to_vec();
    let store = cache.store.as_ref()?;
    let snapshot = cache.snapshot.as_ref()?;
    let pin = Pin {
        run: ctx.record.id.clone(),
        step: open.number,
        attempt: open.attempt,
    };
    let leader_run = runs
        .iter()
        .find(|run| run.workflow_step.as_ref() == Some(&pin));
    let step_agents = StepAgents::new(&runs, &snapshot.agents);
    let holder = launches
        .iter()
        .filter(|launch| step_agents.asking(launch))
        .find_map(|launch| step_agents.agent(launch))
        .or_else(|| launches.iter().find_map(|launch| step_agents.agent(launch)))
        .or_else(|| {
            leader_run.and_then(|run| {
                snapshot
                    .agents
                    .iter()
                    .find(|agent| run.matches_agent(agent))
            })
        })?;
    if holder.ended_at.is_some() || holder.pane.is_none() {
        return None;
    }

    let mut candidates = Vec::with_capacity(3);
    if !holder.agent_id.is_provisional() {
        candidates.push(format!("@{}", holder.agent_id.as_str()));
    }
    if let Some(name) = holder.name.as_deref().filter(|name| !name.is_empty()) {
        candidates.push(format!("@{name}"));
    }
    candidates.push(rimz::address::paste_address(holder, snapshot, ctx.reader));

    candidates.into_iter().find(|target| {
        crate::cli::resolve_agent_one(store, snapshot, target, None, ctx.reader)
            .is_ok_and(|agent| agent.kind == holder.kind && agent.agent_id == holder.agent_id)
    })
}

fn session_resolves_transcript(
    state: &StatePaths,
    cache: &mut RoomCache,
    earliest_opened: Option<Timestamp>,
    provider: &str,
    session: &str,
    known_conversation: Option<&ConversationView>,
) -> bool {
    let sid = AgentSessionId::from(session);
    if sid.is_provisional() {
        return false;
    }
    if known_conversation.is_some_and(|conv| conv.total > 0) {
        return true;
    }
    if cache.snapshot.as_ref().is_some_and(|snapshot| {
        snapshot
            .agents
            .iter()
            .any(|agent| agent.kind.as_str() == provider && agent.agent_id.as_str() == session)
    }) {
        return true;
    }
    !session_entries(state, cache, earliest_opened, provider, session, None, None).is_empty()
}

fn session_resolves_history(
    record: &Record,
    cache: &mut RoomCache,
    provider: &str,
    session: &str,
) -> bool {
    let sid = AgentSessionId::from(session);
    if sid.is_provisional() || rimz::agents::find_definition(provider).is_none() {
        return false;
    }
    let reference = format!("@{session}");
    let unscoped = crate::cli::CurrentChannel::Unscoped.address_context();
    if let Some(snapshot) = cache.snapshot.as_ref()
        && let Ok(matches) = rimz::address::resolve_many(snapshot, &reference, None, &unscoped)
        && matches.len() == 1
    {
        return matches[0]
            .transcript_path
            .as_deref()
            .filter(|p| !p.is_empty())
            .is_some_and(|p| Path::new(p).is_file());
    }
    let audit_rows = cache.audit_agents().to_vec();
    if audit_rows.is_empty() {
        return false;
    }
    let audit_snapshot = SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(&record.checkout),
        audit_rows,
        Timestamp::now(),
    );
    let Ok(matches) = rimz::address::resolve_many(&audit_snapshot, &reference, None, &unscoped)
    else {
        return false;
    };
    matches.len() == 1
        && matches[0]
            .transcript_path
            .as_deref()
            .filter(|p| !p.is_empty())
            .is_some_and(|p| Path::new(p).is_file())
}

/// Extract watch readings map from a settled `watch` result value.
pub(super) fn watch_readings_from_result(
    value: &Value,
) -> Option<BTreeMap<String, Option<String>>> {
    let readings = value.get("readings")?.as_object()?;
    let mut out = BTreeMap::new();
    for (k, v) in readings {
        out.insert(k.clone(), v.as_str().map(ToOwned::to_owned));
    }
    Some(out)
}
