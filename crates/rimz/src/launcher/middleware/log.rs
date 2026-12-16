use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::paths::logs_dir;
use crate::harness::middleware::{ChainError, EvalTrace, PlanFields, PlanPassReason, TraceOutcome};
use crate::harness::seat::SeatRequest;
use crate::ids::WorkspaceId;

const NAME: &str = "middleware.log.jsonl";
const MAX_BYTES: u64 = 4 * 1_048_576;
const RECORD_CAP_BYTES: usize = 64 * 1024;
const TEXT_CAP: usize = 2 * 1024;
const TIGHT_TEXT_CAP: usize = 256;
const MAX_FIXES: usize = 32;
const MAX_NOTES: usize = 32;
const MAX_LABELS: usize = 32;
const MAX_LIMITS: usize = 32;
const MAX_PASSES: usize = 32;
const MAX_LOGS: usize = 128;
const MAX_FACTS: usize = 128;
const MAX_NEXT_CALLS: usize = 64;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::launcher) struct MiddlewareHoldKey {
    pub(in crate::launcher) reason: String,
    pub(in crate::launcher) key: String,
}

impl MiddlewareHoldKey {
    pub(in crate::launcher) fn from_workflow_hold(
        hold: Option<&crate::store::workflow_run::Hold>,
    ) -> Option<Self> {
        match hold {
            Some(crate::store::workflow_run::Hold::Room {
                reason,
                key: Some(key),
                ..
            }) => Some(Self {
                reason: reason.clone(),
                key: key.clone(),
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(in crate::launcher) struct SeatTraceEntry {
    pub(in crate::launcher) seat: String,
    pub(in crate::launcher) trace: EvalTrace,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(in crate::launcher) struct MiddlewareLogRecord {
    pub at: Timestamp,
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    pub origin: String,
    #[serde(default)]
    pub seat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<EvalTrace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<ChainError>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

pub(in crate::launcher) fn log_path() -> PathBuf {
    logs_dir().join(NAME)
}

pub(super) fn should_log_trace(trace: &EvalTrace) -> bool {
    if !trace.logs.is_empty() {
        return true;
    }
    match &trace.result {
        TraceOutcome::Plan { .. } => false,
        TraceOutcome::Reject { .. } | TraceOutcome::Hold { .. } | TraceOutcome::Fault { .. } => {
            true
        }
        TraceOutcome::Refusal { changes, .. } => !changes.is_empty(),
    }
}

fn truncate_text(value: &mut String, cap: usize, truncated: &mut bool) {
    if value.len() <= cap {
        return;
    }
    let mut end = cap;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    *truncated = true;
}

fn truncate_vec<T>(items: &mut Vec<T>, cap: usize, truncated: &mut bool) {
    if items.len() > cap {
        items.truncate(cap);
        *truncated = true;
    }
}

fn cap_seat_request(request: &mut SeatRequest, text_cap: usize, truncated: &mut bool) {
    if let Some(profile) = &mut request.profile {
        truncate_text(profile, text_cap, truncated);
    }
    if let Some(model) = &mut request.model {
        truncate_text(model, text_cap, truncated);
    }
    if let Some(effort) = &mut request.effort {
        truncate_text(effort, text_cap, truncated);
    }
}

fn cap_plan_fields(fields: &mut PlanFields, text_cap: usize, truncated: &mut bool) {
    truncate_text(&mut fields.kind, text_cap, truncated);
    truncate_text(&mut fields.harness, text_cap, truncated);
    if let Some(model) = &mut fields.model {
        truncate_text(model, text_cap, truncated);
    }
    if let Some(tier) = &mut fields.tier {
        truncate_text(tier, text_cap, truncated);
    }
    truncate_text(&mut fields.account, text_cap, truncated);
    if let Some(mode) = &mut fields.mode {
        truncate_text(mode, text_cap, truncated);
    }
    truncate_text(&mut fields.isolation, text_cap, truncated);
    if let Some(budget) = &mut fields.budget {
        truncate_text(budget, text_cap, truncated);
    }
    if let Some(read_at) = &mut fields.read_at {
        truncate_text(read_at, text_cap, truncated);
    }
    truncate_vec(&mut fields.passes, MAX_PASSES, truncated);
    for pass in &mut fields.passes {
        truncate_text(&mut pass.model, text_cap, truncated);
        if let PlanPassReason::Unbuildable { error } = &mut pass.reason {
            truncate_text(error, text_cap, truncated);
        }
    }
}

fn cap_trace_outcome(outcome: &mut TraceOutcome, text_cap: usize, truncated: &mut bool) {
    match outcome {
        TraceOutcome::Plan { plan } => {
            cap_seat_request(&mut plan.request, text_cap, truncated);
            cap_plan_fields(&mut plan.fields, text_cap, truncated);
            truncate_vec(&mut plan.notes, MAX_NOTES, truncated);
            for note in &mut plan.notes {
                truncate_text(note, text_cap, truncated);
            }
            if plan.labels.len() > MAX_LABELS {
                plan.labels = std::mem::take(&mut plan.labels)
                    .into_iter()
                    .take(MAX_LABELS)
                    .collect();
                *truncated = true;
            }
            truncate_vec(&mut plan.limits, MAX_LIMITS, truncated);
            for limit in &mut plan.limits {
                truncate_text(&mut limit.key, text_cap, truncated);
            }
        }
        TraceOutcome::Reject { reason, fixes, .. } => {
            truncate_text(reason, text_cap, truncated);
            truncate_vec(fixes, MAX_FIXES, truncated);
            for fix in fixes {
                truncate_text(fix, text_cap, truncated);
            }
        }
        TraceOutcome::Hold { reason, key, .. } => {
            truncate_text(reason, text_cap, truncated);
            truncate_text(key, text_cap, truncated);
        }
        TraceOutcome::Refusal {
            message, request, ..
        } => {
            truncate_text(message, text_cap, truncated);
            cap_seat_request(request, text_cap, truncated);
        }
        TraceOutcome::Fault { message, .. } => {
            truncate_text(message, text_cap, truncated);
        }
    }
}

fn cap_trace(trace: &mut EvalTrace, text_cap: usize, truncated: &mut bool) {
    truncate_vec(&mut trace.next_calls, MAX_NEXT_CALLS, truncated);
    for call in &mut trace.next_calls {
        cap_seat_request(&mut call.request, text_cap, truncated);
        cap_trace_outcome(&mut call.outcome, text_cap, truncated);
    }
    cap_trace_outcome(&mut trace.result, text_cap, truncated);
    truncate_vec(&mut trace.logs, MAX_LOGS, truncated);
    for entry in &mut trace.logs {
        truncate_text(&mut entry.message, text_cap, truncated);
    }
    truncate_vec(&mut trace.facts, MAX_FACTS, truncated);
}

fn exceeds_record_cap(record: &MiddlewareLogRecord) -> bool {
    serde_json::to_vec(record).is_ok_and(|bytes| bytes.len() > RECORD_CAP_BYTES)
}

pub(in crate::launcher) fn capped_record(record: &MiddlewareLogRecord) -> MiddlewareLogRecord {
    let mut capped = record.clone();
    let mut truncated = capped.truncated;
    if let Some(load_error) = &mut capped.load_error {
        truncate_text(&mut load_error.message, TEXT_CAP, &mut truncated);
    }
    if let Some(trace) = &mut capped.trace {
        cap_trace(trace, TEXT_CAP, &mut truncated);
    }
    capped.truncated = truncated;
    if !exceeds_record_cap(&capped) {
        return capped;
    }

    if let Some(load_error) = &mut capped.load_error {
        truncate_text(
            &mut load_error.message,
            TIGHT_TEXT_CAP,
            &mut capped.truncated,
        );
    }
    if let Some(trace) = &mut capped.trace {
        cap_trace(trace, TIGHT_TEXT_CAP, &mut capped.truncated);
    }
    while exceeds_record_cap(&capped) {
        let Some(trace) = &mut capped.trace else {
            break;
        };
        if !trace.next_calls.is_empty() {
            let next_len = trace.next_calls.len() / 2;
            trace.next_calls.truncate(next_len);
            capped.truncated = true;
            continue;
        }
        if !trace.logs.is_empty() {
            let next_len = trace.logs.len() / 2;
            trace.logs.truncate(next_len);
            capped.truncated = true;
            continue;
        }
        if !trace.facts.is_empty() {
            let next_len = trace.facts.len() / 2;
            trace.facts.truncate(next_len);
            capped.truncated = true;
            continue;
        }
        break;
    }
    if exceeds_record_cap(&capped)
        && let Some(trace) = &mut capped.trace
    {
        match &mut trace.result {
            TraceOutcome::Plan { plan } => {
                if !plan.notes.is_empty()
                    || !plan.labels.is_empty()
                    || !plan.limits.is_empty()
                    || !plan.fields.passes.is_empty()
                {
                    plan.notes.clear();
                    plan.labels.clear();
                    plan.limits.clear();
                    plan.fields.passes.clear();
                    capped.truncated = true;
                }
            }
            TraceOutcome::Reject { fixes, .. } => {
                if !fixes.is_empty() {
                    fixes.clear();
                    capped.truncated = true;
                }
            }
            TraceOutcome::Refusal { changes, .. } => {
                if !changes.is_empty() {
                    changes.clear();
                    capped.truncated = true;
                }
            }
            TraceOutcome::Hold { .. } | TraceOutcome::Fault { .. } => {}
        }
    }
    capped
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LastAttempt {
    Hold(MiddlewareHoldKey),
    Accepted,
}

pub(in crate::launcher) struct AttemptMiddlewareLogger {
    workspace_id: WorkspaceId,
    project_root: PathBuf,
    origin: String,
    last: Option<LastAttempt>,
    path_override: Option<PathBuf>,
}

impl AttemptMiddlewareLogger {
    pub(in crate::launcher) fn new(
        workspace_id: WorkspaceId,
        project_root: PathBuf,
        origin: impl Into<String>,
        prior_hold: Option<MiddlewareHoldKey>,
    ) -> Self {
        Self {
            workspace_id,
            project_root,
            origin: origin.into(),
            last: prior_hold.map(LastAttempt::Hold),
            path_override: None,
        }
    }

    #[cfg(test)]
    pub(in crate::launcher) fn with_path(mut self, path: PathBuf) -> Self {
        self.path_override = Some(path);
        self
    }

    pub(in crate::launcher) fn record_load_error(&mut self, err: &ChainError, at: Timestamp) {
        self.last = None;
        let record = MiddlewareLogRecord {
            at,
            workspace_id: self.workspace_id.clone(),
            project_root: self.project_root.clone(),
            origin: self.origin.clone(),
            seat: None,
            trace: None,
            load_error: Some(err.clone()),
            truncated: false,
        };
        self.append_record(&record);
    }

    pub(in crate::launcher) fn record_hold(
        &mut self,
        traces: &[SeatTraceEntry],
        hold: MiddlewareHoldKey,
        at: Timestamp,
    ) {
        let next = LastAttempt::Hold(hold);
        if self.last.as_ref() == Some(&next) {
            return;
        }
        self.last = Some(next);
        self.append_traces(traces, at);
    }

    pub(in crate::launcher) fn record_accepted(
        &mut self,
        traces: &[SeatTraceEntry],
        at: Timestamp,
    ) {
        if self.last == Some(LastAttempt::Accepted) {
            return;
        }
        if traces.iter().any(|entry| should_log_trace(&entry.trace)) {
            self.last = Some(LastAttempt::Accepted);
            self.append_traces(traces, at);
        } else {
            self.last = None;
        }
    }

    pub(in crate::launcher) fn record_traces(&mut self, traces: &[SeatTraceEntry], at: Timestamp) {
        self.last = None;
        self.append_traces(traces, at);
    }

    fn append_traces(&self, traces: &[SeatTraceEntry], at: Timestamp) {
        for entry in traces {
            if !should_log_trace(&entry.trace) {
                continue;
            }
            let record = MiddlewareLogRecord {
                at,
                workspace_id: self.workspace_id.clone(),
                project_root: self.project_root.clone(),
                origin: self.origin.clone(),
                seat: Some(entry.seat.clone()),
                trace: Some(entry.trace.clone()),
                load_error: None,
                truncated: false,
            };
            self.append_record(&record);
        }
    }

    fn append_record(&self, record: &MiddlewareLogRecord) {
        let bounded = capped_record(record);
        crate::disk::rotating::append(&self.target_path(), MAX_BYTES, &bounded);
    }

    fn target_path(&self) -> PathBuf {
        self.path_override.clone().unwrap_or_else(log_path)
    }
}
