use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::Instant;

use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::promise::PromiseState;
use rquickjs::{
    Array, CatchResultExt as _, CaughtError, Ctx, Exception, Function, Module, Object,
    Type as JsType, Value as JsValue,
};
use serde::Deserialize as _;
use serde::de::{DeserializeSeed, IntoDeserializer as _, MapAccess};
use serde_json::{Value, json};

use super::loader::{
    DYNAMIC_IMPORT_MSG, PRELUDE, PRELUDE_NAME, build_runtime, cap_error, eval_options,
    extract_caught, extract_exception, find_location, make_module_key, null_proto_object,
    parse_module_key, pump_jobs,
};
use super::{
    AcceptedPlan, Chain, ChainError, EntrySpec, EvalOutcome, EvalTrace, Evaluation, FactKey,
    FactReader, HoldOutcome, LabelCount, LimitWindow, Limits, LogEntry, MiddlewareChange,
    NextCallTrace, PlanFields, PlanLimit, PlanPassReason, RefusalOutcome, RejectOutcome,
    RequestField, ResolvedPlan, TraceLimit, TraceOutcome, TracePlan, build_plan_json,
    changed_fields, trace_limits, validate_label_key,
};
use crate::harness::seat::{SeatRequest, normalized_preset_value};
use crate::harness::workflow_script::heap::Heap;
use crate::harness::workflow_script::{json_of, json_value, resolve_relative};

struct WorkerResult {
    outcome: Result<JsRunOutcome, ChainError>,
    trace: EvalTrace,
}

enum WorkerMsg {
    Resolve(Box<SeatRequest>),
    Fact(Box<FactKey>),
    Count {
        key: String,
        per: Option<LimitWindow>,
    },
    Done(Box<WorkerResult>),
}

enum HostReply {
    Plan {
        handle_id: usize,
        fields: Box<PlanFields>,
    },
    Refusal {
        err_id: usize,
        message: String,
    },
    Fact(Result<(FactKey, Value), String>),
    Count(Result<LabelCount, String>),
}

enum JsRunOutcome {
    Plan {
        handle_id: usize,
        request: SeatRequest,
        fields: Box<PlanFields>,
        notes: Vec<String>,
        labels: BTreeSet<String>,
        limits: Vec<PlanLimit>,
    },
    Reject(RejectOutcome),
    Hold(HoldOutcome),
    Refusal {
        err_id: usize,
        request: SeatRequest,
        changes: Vec<MiddlewareChange>,
    },
}

struct InvocationFrame {
    id: u64,
    stem: String,
    file: PathBuf,
    req_in: SeatRequest,
    enclosing_next_call: Option<u64>,
    active_next_req: Option<SeatRequest>,
    active_next_call: Option<usize>,
}

struct PendingNextCall {
    id: u64,
    parent: Option<u64>,
    stem: String,
    file: PathBuf,
    request: SeatRequest,
    outcome: Option<TraceOutcome>,
}

#[derive(Clone)]
struct StoredPlan {
    owner_inv_id: u64,
    origin_next_call: u64,
    handle_id: usize,
    request: SeatRequest,
    fields: Box<PlanFields>,
    notes: Vec<String>,
    labels: BTreeSet<String>,
    limits: Vec<PlanLimit>,
}

impl StoredPlan {
    fn heap_bytes(&self) -> usize {
        let notes_bytes: usize = self.notes.iter().map(String::len).sum();
        let labels_bytes: usize = self.labels.iter().map(String::len).sum();
        let limits_bytes: usize = self
            .limits
            .iter()
            .map(|limit| {
                std::mem::size_of::<PlanLimit>()
                    + limit.key.len()
                    + limit.file.as_os_str().len()
                    + limit.reason.as_ref().map_or(0, String::len)
            })
            .sum();
        std::mem::size_of::<Self>() + notes_bytes + labels_bytes + limits_bytes
    }
}

fn insert_plan_limit(limits: &mut Vec<PlanLimit>, limit: PlanLimit) {
    match limits.binary_search_by(|entry| {
        (entry.key.as_str(), entry.per).cmp(&(limit.key.as_str(), limit.per))
    }) {
        Ok(idx) => {
            if limit.max < limits[idx].max {
                limits[idx] = limit;
            }
        }
        Err(idx) => limits.insert(idx, limit),
    }
}

enum LatchedOutcome {
    Reject {
        stem: String,
        file: PathBuf,
        reason: String,
        fixes: Vec<String>,
    },
    Hold {
        stem: String,
        file: PathBuf,
        reason: String,
        key: String,
    },
    Refusal {
        err_id: usize,
        message: String,
        request: SeatRequest,
        changes: Vec<MiddlewareChange>,
    },
}

struct EvalState {
    entries: Vec<EntrySpec>,
    files: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    display: BTreeMap<String, String>,
    base: SeatRequest,
    limits: Limits,
    enforce_limits: bool,
    deadline: Instant,
    declaring: bool,
    loading_entry: Option<(String, PathBuf)>,
    next_inv_id: u64,
    next_plan_id: u64,
    next_call_seq: u64,
    next_calls: usize,
    invocations: Vec<InvocationFrame>,
    next_call_traces: Vec<PendingNextCall>,
    plans: BTreeMap<u64, StoredPlan>,
    logs: Vec<LogEntry>,
    facts: Vec<FactKey>,
    counts: BTreeMap<(String, Option<LimitWindow>), LabelCount>,
    latched: Option<LatchedOutcome>,
    fault: Option<ChainError>,
}

impl EvalState {
    fn target_for_invocation(&self, inv_id: u64) -> (Option<String>, PathBuf) {
        if let Some(frame) = self.invocations.iter().rev().find(|f| f.id == inv_id) {
            return (Some(frame.stem.clone()), frame.file.clone());
        }
        self.current_target()
    }

    fn current_target(&self) -> (Option<String>, PathBuf) {
        if let Some(frame) = self.invocations.last() {
            return (Some(frame.stem.clone()), frame.file.clone());
        }
        if let Some((stem, file)) = &self.loading_entry {
            return (Some(stem.clone()), file.clone());
        }
        if let Some(first) = self.entries.first() {
            return (Some(first.stem.clone()), first.file.clone());
        }
        (None, PathBuf::new())
    }

    fn target_for_module_key(&self, key: &str) -> Option<(Option<String>, PathBuf)> {
        let rel = parse_module_key(key)?;
        if let Some(entry) = self.entries.iter().find(|entry| entry.rel == rel) {
            return Some((Some(entry.stem.clone()), entry.file.clone()));
        }
        self.display
            .get(key)
            .map(|shown| (None, PathBuf::from(shown)))
    }
}

struct SnapshotResolver {
    state: Rc<RefCell<EvalState>>,
}

struct SnapshotLoader {
    state: Rc<RefCell<EvalState>>,
    heap: Rc<Heap>,
}

impl Resolver for SnapshotResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let has_attributes = attributes.is_some();
        drop(attributes);
        let resolved: Result<String, String> = (|| {
            let mut state = self.state.borrow_mut();
            if !state.declaring {
                let (stem, file) = state
                    .target_for_module_key(base)
                    .unwrap_or_else(|| state.current_target());
                state.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location: None,
                    message: DYNAMIC_IMPORT_MSG.to_owned(),
                });
                return Err(DYNAMIC_IMPORT_MSG.to_owned());
            }
            let Some(importing_rel) = parse_module_key(base) else {
                let (stem, file) = state.current_target();
                state.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location: None,
                    message: DYNAMIC_IMPORT_MSG.to_owned(),
                });
                return Err(DYNAMIC_IMPORT_MSG.to_owned());
            };
            if has_attributes {
                let (stem, file) = state.current_target();
                let reason = format!("cannot import '{name}': import attributes are not supported");
                state.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location: None,
                    message: reason.clone(),
                });
                return Err(reason);
            }
            let resolved_rel = match resolve_relative(importing_rel, name) {
                Ok(rel) => rel,
                Err(_) => {
                    let (stem, file) = state.current_target();
                    let reason = format!("cannot import '{name}': path not in middleware snapshot");
                    state.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: reason.clone(),
                    });
                    return Err(reason);
                }
            };
            let canonical_rel = state
                .aliases
                .get(&resolved_rel)
                .cloned()
                .unwrap_or(resolved_rel);
            if !state.files.contains_key(&canonical_rel) {
                let (stem, file) = state.current_target();
                let reason = format!("cannot import '{name}': file not in middleware snapshot");
                state.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location: None,
                    message: reason.clone(),
                });
                return Err(reason);
            }
            Ok(make_module_key(&canonical_rel))
        })();
        resolved.map_err(|reason| Exception::throw_message(ctx, &reason))
    }
}

impl Loader for SnapshotLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        let Some(rel) = parse_module_key(name).map(str::to_owned) else {
            return Err(rquickjs::Error::Unknown);
        };
        let source = {
            let state = self.state.borrow();
            state.files.get(&rel).cloned()
        };
        let Some(source) = source else {
            return Err(rquickjs::Error::Unknown);
        };
        if !self.heap.hold(source.len()) {
            return Err(rquickjs::Error::Allocation);
        }
        match Module::declare(ctx.clone(), name, source).catch(ctx) {
            Ok(module) => Ok(module),
            Err(caught) => {
                if self.heap.refused() {
                    return Err(rquickjs::Error::Allocation);
                }
                let (display, stem, file) = {
                    let state = self.state.borrow();
                    let (stem, file) = state.current_target();
                    (state.display.clone(), stem, file)
                };
                let (message, location) = extract_caught(ctx, caught, &display, &self.heap);
                self.state.borrow_mut().fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location,
                    message: message.clone(),
                });
                Err(Exception::throw_message(ctx, &message))
            }
        }
    }
}

pub(super) fn evaluate_chain<H, E, F>(
    chain: &Chain,
    base: &SeatRequest,
    ctx_value: &Value,
    facts: &mut dyn FactReader,
    limits: Limits,
    mut next: F,
) -> Evaluation<H, E>
where
    E: fmt::Display,
    F: FnMut(&SeatRequest) -> Result<ResolvedPlan<H>, E>,
{
    if chain.entries.is_empty() {
        return match next(base) {
            Ok(resolved) => {
                let fields = resolved.fields;
                let trace = EvalTrace {
                    chain: Vec::new(),
                    next_calls: Vec::new(),
                    result: TraceOutcome::Plan {
                        plan: Box::new(TracePlan {
                            request: base.clone(),
                            fields: fields.clone(),
                            notes: Vec::new(),
                            labels: BTreeSet::new(),
                            limits: Vec::new(),
                        }),
                    },
                    logs: Vec::new(),
                    facts: Vec::new(),
                };
                Evaluation {
                    outcome: Ok(EvalOutcome::Plan(Box::new(AcceptedPlan {
                        handle: resolved.handle,
                        request: base.clone(),
                        fields,
                        notes: Vec::new(),
                        labels: BTreeSet::new(),
                        limits: Vec::new(),
                    }))),
                    trace,
                }
            }
            Err(error) => {
                let message = error.to_string();
                let trace = EvalTrace {
                    chain: Vec::new(),
                    next_calls: Vec::new(),
                    result: TraceOutcome::Refusal {
                        message,
                        request: base.clone(),
                        changes: Vec::new(),
                    },
                    logs: Vec::new(),
                    facts: Vec::new(),
                };
                Evaluation {
                    outcome: Ok(EvalOutcome::Refusal(RefusalOutcome {
                        error,
                        request: base.clone(),
                        changes: Vec::new(),
                    })),
                    trace,
                }
            }
        };
    }

    let eval_config = WorkerEvalConfig {
        lazy_props: facts.properties(),
        data_sources: facts.data_sources(),
        limits,
        enforce_limits: facts.enforce_limits(),
    };
    let (to_host_tx, to_host_rx) = mpsc::sync_channel::<WorkerMsg>(0);
    let (to_worker_tx, to_worker_rx) = mpsc::sync_channel::<HostReply>(0);
    let mut handles: Vec<Option<H>> = Vec::new();
    let mut refusals: Vec<Option<E>> = Vec::new();

    let worker_result = thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let result = run_worker(
                chain,
                base,
                ctx_value,
                eval_config,
                to_host_tx.clone(),
                to_worker_rx,
            );
            let _ = to_host_tx.send(WorkerMsg::Done(Box::new(result)));
        });

        let final_result = loop {
            match to_host_rx.recv() {
                Ok(WorkerMsg::Resolve(request)) => {
                    let reply = match next(&request) {
                        Ok(resolved) => {
                            let handle_id = handles.len();
                            handles.push(Some(resolved.handle));
                            HostReply::Plan {
                                handle_id,
                                fields: Box::new(resolved.fields),
                            }
                        }
                        Err(error) => {
                            let message = error.to_string();
                            let err_id = refusals.len();
                            refusals.push(Some(error));
                            HostReply::Refusal { err_id, message }
                        }
                    };
                    if to_worker_tx.send(reply).is_err() {
                        let err = fallback_chain_error(
                            chain,
                            "middleware evaluator stopped unexpectedly".to_owned(),
                        );
                        break WorkerResult {
                            trace: fallback_fault_trace(chain, &err),
                            outcome: Err(err),
                        };
                    }
                }
                Ok(WorkerMsg::Fact(fact)) => {
                    let reply = HostReply::Fact(facts.read(&fact));
                    if to_worker_tx.send(reply).is_err() {
                        let err = fallback_chain_error(
                            chain,
                            "middleware evaluator stopped unexpectedly".to_owned(),
                        );
                        break WorkerResult {
                            trace: fallback_fault_trace(chain, &err),
                            outcome: Err(err),
                        };
                    }
                }
                Ok(WorkerMsg::Count { key, per }) => {
                    let reply = HostReply::Count(facts.read_count(&key, per));
                    if to_worker_tx.send(reply).is_err() {
                        let err = fallback_chain_error(
                            chain,
                            "middleware evaluator stopped unexpectedly".to_owned(),
                        );
                        break WorkerResult {
                            trace: fallback_fault_trace(chain, &err),
                            outcome: Err(err),
                        };
                    }
                }
                Ok(WorkerMsg::Done(result)) => break *result,
                Err(_) => {
                    let err = fallback_chain_error(
                        chain,
                        "middleware evaluator stopped unexpectedly".to_owned(),
                    );
                    break WorkerResult {
                        trace: fallback_fault_trace(chain, &err),
                        outcome: Err(err),
                    };
                }
            }
        };

        drop(to_worker_tx);
        drop(to_host_rx);
        if worker.join().is_err() {
            let err = fallback_chain_error(chain, "middleware evaluator panicked".to_owned());
            return WorkerResult {
                trace: fallback_fault_trace(chain, &err),
                outcome: Err(err),
            };
        }
        final_result
    });

    let WorkerResult { outcome, mut trace } = worker_result;
    let run_result = match outcome {
        Ok(ok) => ok,
        Err(err) => {
            return Evaluation {
                outcome: Err(err),
                trace,
            };
        }
    };

    match run_result {
        JsRunOutcome::Plan {
            handle_id,
            request,
            fields,
            notes,
            labels,
            limits,
        } => {
            let Some(handle) = handles.get_mut(handle_id).and_then(Option::take) else {
                let err = fallback_chain_error(
                    chain,
                    "middleware returned a missing plan handle".to_owned(),
                );
                trace.result = fault_trace_outcome(&err);
                return Evaluation {
                    outcome: Err(err),
                    trace,
                };
            };
            Evaluation {
                outcome: Ok(EvalOutcome::Plan(Box::new(AcceptedPlan {
                    handle,
                    request,
                    fields: *fields,
                    notes,
                    labels,
                    limits,
                }))),
                trace,
            }
        }
        JsRunOutcome::Reject(outcome) => Evaluation {
            outcome: Ok(EvalOutcome::Reject(outcome)),
            trace,
        },
        JsRunOutcome::Hold(outcome) => Evaluation {
            outcome: Ok(EvalOutcome::Hold(outcome)),
            trace,
        },
        JsRunOutcome::Refusal {
            err_id,
            request,
            changes,
        } => {
            let Some(error) = refusals.get_mut(err_id).and_then(Option::take) else {
                let err =
                    fallback_chain_error(chain, "middleware returned a missing refusal".to_owned());
                trace.result = fault_trace_outcome(&err);
                return Evaluation {
                    outcome: Err(err),
                    trace,
                };
            };
            Evaluation {
                outcome: Ok(EvalOutcome::Refusal(RefusalOutcome {
                    error,
                    request,
                    changes,
                })),
                trace,
            }
        }
    }
}

enum RequestDecodeErr<'js> {
    Invalid(String),
    Js(CaughtError<'js>),
}

fn normalize_seat_request(mut request: SeatRequest) -> SeatRequest {
    request.model = normalized_preset_value(request.model.as_deref());
    request.effort = normalized_preset_value(request.effort.as_deref());
    request
}

fn decode_request_js<'js>(
    ctx: &Ctx<'js>,
    value: JsValue<'js>,
) -> Result<Value, RequestDecodeErr<'js>> {
    if value.type_of() != JsType::Object {
        return Err(RequestDecodeErr::Invalid(format!(
            "expected a request object, got {}",
            value.type_name()
        )));
    }
    let Some(obj) = value.as_object() else {
        return Err(RequestDecodeErr::Invalid(
            "expected a request object".to_owned(),
        ));
    };
    for prop in obj.props::<String, JsValue>() {
        let (key, field_val) = prop.catch(ctx).map_err(RequestDecodeErr::Js)?;
        let bad_type = match field_val.type_of() {
            JsType::Undefined => Some("undefined"),
            JsType::Function | JsType::Constructor => Some("function"),
            JsType::Symbol => Some("symbol"),
            JsType::Float if field_val.as_float().is_some_and(|n| !n.is_finite()) => {
                Some("non-finite number")
            }
            _ => None,
        };
        if let Some(bad_type) = bad_type {
            return Err(RequestDecodeErr::Invalid(format!(
                "field `{key}` cannot be {bad_type}"
            )));
        }
    }
    json_of(ctx, value).map_err(RequestDecodeErr::Invalid)
}

struct FieldTrackingMapAccess<'a> {
    entries: serde_json::map::IntoIter,
    current_value: Option<Value>,
    current_field: &'a mut Option<String>,
}

impl<'de> MapAccess<'de> for FieldTrackingMapAccess<'_> {
    type Error = serde_json::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        *self.current_field = None;
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        let decoded = seed.deserialize(key.clone().into_deserializer())?;
        *self.current_field = Some(key);
        self.current_value = Some(value);
        Ok(Some(decoded))
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let value = self
            .current_value
            .take()
            .ok_or_else(|| serde::de::Error::custom("value is missing"))?;
        seed.deserialize(value)
    }
}

fn deserialize_seat_request(value: Value) -> Result<SeatRequest, String> {
    let Value::Object(map) = value else {
        return serde_json::from_value(value).map_err(|err| err.to_string());
    };
    let mut current_field = None;
    let access = FieldTrackingMapAccess {
        entries: map.into_iter(),
        current_value: None,
        current_field: &mut current_field,
    };
    SeatRequest::deserialize(serde::de::value::MapAccessDeserializer::new(access)).map_err(|err| {
        match current_field {
            Some(field) => format!("field `{field}`: {err}"),
            None => err.to_string(),
        }
    })
}

fn fallback_chain_error(chain: &Chain, message: String) -> ChainError {
    match chain.entries.first() {
        Some(entry) => ChainError {
            stem: Some(entry.stem.clone()),
            file: entry.file.clone(),
            location: None,
            message,
        },
        None => ChainError {
            stem: None,
            file: PathBuf::new(),
            location: None,
            message,
        },
    }
}

fn fault_trace_outcome(err: &ChainError) -> TraceOutcome {
    TraceOutcome::Fault {
        stem: err.stem.clone(),
        file: err.file.clone(),
        location: err.location.clone(),
        message: err.message.clone(),
    }
}

fn latched_trace_outcome(latched: &LatchedOutcome) -> TraceOutcome {
    match latched {
        LatchedOutcome::Reject {
            stem,
            file,
            reason,
            fixes,
        } => TraceOutcome::Reject {
            stem: stem.clone(),
            file: file.clone(),
            reason: reason.clone(),
            fixes: fixes.clone(),
        },
        LatchedOutcome::Hold {
            stem,
            file,
            reason,
            key,
        } => TraceOutcome::Hold {
            stem: stem.clone(),
            file: file.clone(),
            reason: reason.clone(),
            key: key.clone(),
        },
        LatchedOutcome::Refusal {
            message,
            request,
            changes,
            ..
        } => TraceOutcome::Refusal {
            message: message.clone(),
            request: request.clone(),
            changes: changes.clone(),
        },
    }
}

fn seat_request_heap_bytes(req: &SeatRequest) -> usize {
    req.profile.as_ref().map_or(0, String::len)
        + req.model.as_ref().map_or(0, String::len)
        + req.effort.as_ref().map_or(0, String::len)
        + req.account.as_ref().map_or(0, |a| a.as_str().len())
}

fn plan_fields_heap_bytes(fields: &PlanFields) -> usize {
    fields.kind.len()
        + fields.harness.len()
        + fields.model.as_ref().map_or(0, String::len)
        + fields.tier.as_ref().map_or(0, String::len)
        + fields.account.len()
        + fields.mode.as_ref().map_or(0, String::len)
        + fields.isolation.len()
        + fields.budget.as_ref().map_or(0, String::len)
        + fields.read_at.as_ref().map_or(0, String::len)
        + fields
            .passes
            .iter()
            .map(|pass| {
                pass.model.len()
                    + match &pass.reason {
                        PlanPassReason::Unavailable(_) => 0,
                        PlanPassReason::Unbuildable { error } => error.len(),
                    }
            })
            .sum::<usize>()
}

fn trace_outcome_heap_bytes(outcome: &TraceOutcome) -> usize {
    std::mem::size_of::<TraceOutcome>()
        + match outcome {
            TraceOutcome::Plan { plan } => {
                std::mem::size_of::<TracePlan>()
                    + seat_request_heap_bytes(&plan.request)
                    + plan_fields_heap_bytes(&plan.fields)
                    + plan.notes.iter().map(String::len).sum::<usize>()
                    + plan.labels.iter().map(String::len).sum::<usize>()
                    + plan
                        .limits
                        .iter()
                        .map(|limit| {
                            std::mem::size_of::<TraceLimit>()
                                + limit.key.len()
                                + limit.per.as_ref().map_or(0, String::len)
                        })
                        .sum::<usize>()
            }
            TraceOutcome::Reject {
                stem,
                file,
                reason,
                fixes,
            } => {
                stem.len()
                    + file.as_os_str().len()
                    + reason.len()
                    + fixes.iter().map(String::len).sum::<usize>()
            }
            TraceOutcome::Hold {
                stem,
                file,
                reason,
                key,
            } => stem.len() + file.as_os_str().len() + reason.len() + key.len(),
            TraceOutcome::Refusal {
                message,
                request,
                changes,
            } => {
                message.len()
                    + seat_request_heap_bytes(request)
                    + changes
                        .iter()
                        .map(|change| {
                            std::mem::size_of::<MiddlewareChange>()
                                + change.stem.len()
                                + change.file.as_os_str().len()
                                + change.fields.len() * std::mem::size_of::<RequestField>()
                        })
                        .sum::<usize>()
            }
            TraceOutcome::Fault {
                stem,
                file,
                location,
                message,
            } => {
                stem.as_ref().map_or(0, String::len)
                    + file.as_os_str().len()
                    + location.as_ref().map_or(0, |loc| loc.file.len())
                    + message.len()
            }
        }
}

fn fallback_fault_trace(chain: &Chain, err: &ChainError) -> EvalTrace {
    EvalTrace {
        chain: chain.trace_middlewares(),
        next_calls: Vec::new(),
        result: fault_trace_outcome(err),
        logs: Vec::new(),
        facts: Vec::new(),
    }
}

fn build_eval_trace(
    chain: &Chain,
    pending_calls: Vec<PendingNextCall>,
    mut logs: Vec<LogEntry>,
    facts: Vec<FactKey>,
    result: TraceOutcome,
    accepted_origin: Option<u64>,
) -> EvalTrace {
    let mut returned_calls = BTreeSet::new();
    let mut cursor = accepted_origin;
    while let Some(call_id) = cursor {
        if !returned_calls.insert(call_id) {
            break;
        }
        cursor = call_id
            .checked_sub(1)
            .and_then(|idx| usize::try_from(idx).ok())
            .and_then(|idx| pending_calls.get(idx))
            .filter(|call| call.id == call_id)
            .and_then(|call| call.parent);
    }

    let next_calls = pending_calls
        .into_iter()
        .map(|call| {
            let returned = returned_calls.contains(&call.id);
            NextCallTrace {
                id: call.id,
                parent: call.parent,
                stem: call.stem,
                file: call.file,
                request: call.request,
                outcome: call.outcome.unwrap_or_else(|| result.clone()),
                returned,
            }
        })
        .collect();

    let accepted = accepted_origin.is_some();
    for entry in &mut logs {
        entry.returned = accepted
            && entry
                .next_call
                .is_none_or(|call_id| returned_calls.contains(&call_id));
    }

    EvalTrace {
        chain: chain.trace_middlewares(),
        next_calls,
        result,
        logs,
        facts,
    }
}

enum ChainReturn {
    Plan(u64),
    Latched,
    Fault,
}

enum EarlyReply {
    Fault(bool),
    Latched,
}

impl EarlyReply {
    fn into_js<'js>(self, ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
        match self {
            Self::Fault(needs_stack) => status_fault(ctx, needs_stack),
            Self::Latched => status_simple(ctx, "latched"),
        }
    }
}

fn status_fault<'js>(ctx: &Ctx<'js>, needs_stack: bool) -> rquickjs::Result<Object<'js>> {
    let obj = null_proto_object(ctx)?;
    obj.set("status", "fault")?;
    obj.set("needsStack", needs_stack)?;
    Ok(obj)
}

fn status_simple<'js>(ctx: &Ctx<'js>, status: &str) -> rquickjs::Result<Object<'js>> {
    let obj = null_proto_object(ctx)?;
    obj.set("status", status)?;
    Ok(obj)
}

fn status_type_error<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Result<Object<'js>> {
    let obj = null_proto_object(ctx)?;
    obj.set("status", "type_error")?;
    obj.set("message", message)?;
    Ok(obj)
}

fn record_fault(state: &RefCell<EvalState>, inv_id: Option<u64>, message: String) {
    let mut held = state.borrow_mut();
    let (stem, file) = match inv_id {
        Some(id) => held.target_for_invocation(id),
        None => held.current_target(),
    };
    held.fault.get_or_insert(ChainError {
        stem,
        file,
        location: None,
        message,
    });
}

fn check_fault_or_latched(
    state: &RefCell<EvalState>,
    heap: &Heap,
    interrupted: &Cell<bool>,
    inv_id: Option<u64>,
) -> Option<EarlyReply> {
    let mut held = state.borrow_mut();
    if held.fault.is_some() || record_cap_if_hit(&mut held, heap, interrupted, inv_id) {
        return Some(EarlyReply::Fault(false));
    }
    if held.latched.is_some() {
        return Some(EarlyReply::Latched);
    }
    None
}

fn record_json_fault<'js>(
    ctx: &Ctx<'js>,
    state: &RefCell<EvalState>,
    heap: &Heap,
    interrupted: &Cell<bool>,
    inv_id: Option<u64>,
    caught: CaughtError<'js>,
) {
    let info = {
        let mut held = state.borrow_mut();
        if record_cap_if_hit(&mut held, heap, interrupted, inv_id) {
            None
        } else {
            let display = held.display.clone();
            let (stem, file) = match inv_id {
                Some(id) => held.target_for_invocation(id),
                None => held.current_target(),
            };
            Some((display, stem, file))
        }
    };
    if let Some((display, stem, file)) = info {
        let (message, location) = extract_caught(ctx, caught, &display, heap);
        state.borrow_mut().fault.get_or_insert(ChainError {
            stem,
            file,
            location,
            message,
        });
    }
}

fn record_cap_if_hit(
    state: &mut EvalState,
    heap: &Heap,
    interrupted: &Cell<bool>,
    inv_id: Option<u64>,
) -> bool {
    let (stem, file) = match inv_id {
        Some(id) => state.target_for_invocation(id),
        None => state.current_target(),
    };
    if let Some(err) = cap_error(
        heap,
        interrupted,
        state.deadline,
        state.limits,
        stem,
        file,
        None,
    ) {
        state.fault.get_or_insert(err);
        return true;
    }
    false
}

fn compute_refusal_changes(
    base: &SeatRequest,
    refused: &SeatRequest,
    invocations: &[InvocationFrame],
) -> Vec<MiddlewareChange> {
    let base_diff = changed_fields(base, refused);
    if base_diff.is_empty() {
        return Vec::new();
    }
    let mut changes = Vec::new();
    for frame in invocations {
        let Some(out_req) = frame.active_next_req.as_ref() else {
            continue;
        };
        let frame_diff = changed_fields(&frame.req_in, out_req);
        let contributed: Vec<RequestField> = frame_diff
            .into_iter()
            .filter(|field| base_diff.contains(field))
            .collect();
        if !contributed.is_empty() {
            changes.push(MiddlewareChange {
                stem: frame.stem.clone(),
                file: frame.file.clone(),
                fields: contributed,
            });
        }
    }
    changes
}

fn latched_to_js_value(outcome: &LatchedOutcome) -> Value {
    match outcome {
        LatchedOutcome::Reject { reason, fixes, .. } => json!({
            "reject": {
                "reason": reason,
                "fixes": fixes,
            }
        }),
        LatchedOutcome::Hold { reason, key, .. } => json!({
            "hold": {
                "reason": reason,
                "key": key,
            }
        }),
        LatchedOutcome::Refusal { message, .. } => json!({
            "refusal": {
                "message": message,
            }
        }),
    }
}

fn read_fact_js<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<EvalState>>,
    heap: &Rc<Heap>,
    interrupted: &Rc<Cell<bool>>,
    to_host: &Rc<SyncSender<WorkerMsg>>,
    to_worker: &Rc<Receiver<HostReply>>,
    fact: FactKey,
) -> rquickjs::Result<Object<'js>> {
    if let Some(reply) = check_fault_or_latched(state, heap, interrupted, None) {
        return reply.into_js(ctx);
    }

    if to_host
        .send(WorkerMsg::Fact(Box::new(fact.clone())))
        .is_err()
    {
        record_fault(state, None, "fact channel closed".to_owned());
        return status_fault(ctx, false);
    }

    let reply = match to_worker.recv() {
        Ok(HostReply::Fact(result)) => result,
        Ok(_) | Err(_) => {
            record_fault(state, None, "fact channel closed".to_owned());
            return status_fault(ctx, false);
        }
    };

    let faulted = {
        let mut held = state.borrow_mut();
        held.fault.is_some() || record_cap_if_hit(&mut held, heap, interrupted, None)
    };
    if faulted {
        return status_fault(ctx, false);
    }

    let (canonical_fact, value) = match reply {
        Ok(pair) => pair,
        Err(message) => {
            record_fault(state, None, message);
            return status_fault(ctx, true);
        }
    };

    let capped = {
        let mut held = state.borrow_mut();
        if !held.facts.contains(&canonical_fact) {
            if !heap.hold(canonical_fact.heap_bytes()) {
                record_cap_if_hit(&mut held, heap, interrupted, None);
                true
            } else {
                held.facts.push(canonical_fact.clone());
                false
            }
        } else {
            false
        }
    };
    if capped {
        return status_fault(ctx, false);
    }

    let js_val = match json_value(ctx, Some(&value)).catch(ctx) {
        Ok(js) => js,
        Err(caught) => {
            record_json_fault(ctx, state, heap, interrupted, None, caught);
            return status_fault(ctx, false);
        }
    };

    let obj = null_proto_object(ctx)?;
    obj.set("status", "ok")?;
    obj.set("value", js_val)?;
    if let FactKey::Reading {
        key,
        provider,
        account,
    } = canonical_fact
    {
        obj.set("key", key)?;
        obj.set("provider", provider)?;
        obj.set("account", account)?;
    }
    Ok(obj)
}

enum CountRead {
    Ok(LabelCount),
    Fault(bool),
    Latched,
}

struct CountQuery<'a> {
    inv_id: Option<u64>,
    key: &'a str,
    per: Option<LimitWindow>,
}

fn read_count_worker(
    state: &Rc<RefCell<EvalState>>,
    heap: &Rc<Heap>,
    interrupted: &Rc<Cell<bool>>,
    to_host: &Rc<SyncSender<WorkerMsg>>,
    to_worker: &Rc<Receiver<HostReply>>,
    query: CountQuery<'_>,
) -> CountRead {
    let CountQuery { inv_id, key, per } = query;
    let cache_key = (key.to_owned(), per);
    {
        let mut held = state.borrow_mut();
        if held.fault.is_some() || record_cap_if_hit(&mut held, heap, interrupted, inv_id) {
            return CountRead::Fault(false);
        }
        if held.latched.is_some() {
            return CountRead::Latched;
        }
        if let Some(&cached) = held.counts.get(&cache_key) {
            return CountRead::Ok(cached);
        }
    }

    if to_host
        .send(WorkerMsg::Count {
            key: key.to_owned(),
            per,
        })
        .is_err()
    {
        let mut held = state.borrow_mut();
        let (stem, file) = match inv_id {
            Some(id) => held.target_for_invocation(id),
            None => held.current_target(),
        };
        held.fault.get_or_insert(ChainError {
            stem,
            file,
            location: None,
            message: "fact channel closed".to_owned(),
        });
        return CountRead::Fault(false);
    }

    let reply = match to_worker.recv() {
        Ok(HostReply::Count(result)) => result,
        Ok(_) | Err(_) => {
            let mut held = state.borrow_mut();
            let (stem, file) = match inv_id {
                Some(id) => held.target_for_invocation(id),
                None => held.current_target(),
            };
            held.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message: "fact channel closed".to_owned(),
            });
            return CountRead::Fault(false);
        }
    };

    let mut held = state.borrow_mut();
    if held.fault.is_some() || record_cap_if_hit(&mut held, heap, interrupted, inv_id) {
        return CountRead::Fault(false);
    }

    let count = match reply {
        Ok(count) => count,
        Err(message) => {
            let (stem, file) = match inv_id {
                Some(id) => held.target_for_invocation(id),
                None => held.current_target(),
            };
            held.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message,
            });
            return CountRead::Fault(true);
        }
    };

    let canonical_fact = FactKey::Count {
        key: key.to_owned(),
        per: per.map(LimitWindow::canonical),
    };
    if !held.facts.contains(&canonical_fact) {
        if !heap.hold(canonical_fact.heap_bytes()) {
            record_cap_if_hit(&mut held, heap, interrupted, inv_id);
            return CountRead::Fault(false);
        }
        held.facts.push(canonical_fact);
    }
    if !heap.hold(std::mem::size_of::<(Option<LimitWindow>, LabelCount)>() + key.len()) {
        record_cap_if_hit(&mut held, heap, interrupted, inv_id);
        return CountRead::Fault(false);
    }
    held.counts.insert(cache_key, count);
    CountRead::Ok(count)
}

struct PlanDeriveCall {
    inv_id: u64,
    plan_id: u64,
    helper: &'static str,
    foreign_action: &'static str,
}

fn derive_plan_js<'js, F>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<EvalState>>,
    heap: &Rc<Heap>,
    interrupted: &Rc<Cell<bool>>,
    call: PlanDeriveCall,
    mutate: F,
) -> rquickjs::Result<Object<'js>>
where
    F: FnOnce(&mut StoredPlan) -> Result<(), String>,
{
    enum DeriveErr {
        TypeError(String),
        Fault,
    }

    let step: Result<(Value, StoredPlan), DeriveErr> = (|| {
        let mut held = state.borrow_mut();
        if held.fault.is_some()
            || record_cap_if_hit(&mut held, heap, interrupted, Some(call.inv_id))
        {
            return Err(DeriveErr::Fault);
        }
        let Some(existing) = held.plans.get(&call.plan_id) else {
            let (stem, file) = held.target_for_invocation(call.inv_id);
            held.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message: format!("`{}` expects a plan returned by `next`", call.helper),
            });
            return Err(DeriveErr::Fault);
        };
        if existing.owner_inv_id != call.inv_id {
            let (stem, file) = held.target_for_invocation(call.inv_id);
            held.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message: format!(
                    "`{}` cannot {} a plan from another invocation",
                    call.helper, call.foreign_action
                ),
            });
            return Err(DeriveErr::Fault);
        }
        let mut updated = existing.clone();
        if let Err(message) = mutate(&mut updated) {
            return Err(DeriveErr::TypeError(message));
        }
        if !heap.hold(updated.heap_bytes()) {
            record_cap_if_hit(&mut held, heap, interrupted, Some(call.inv_id));
            return Err(DeriveErr::Fault);
        }
        let limits_view = trace_limits(&updated.limits);
        let plan_json = match build_plan_json(
            &updated.request,
            &updated.fields,
            &updated.notes,
            &updated.labels,
            &limits_view,
        ) {
            Ok(val) => val,
            Err(err) => {
                let (stem, file) = held.target_for_invocation(call.inv_id);
                held.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location: None,
                    message: format!("failed to build plan object: {err}"),
                });
                return Err(DeriveErr::Fault);
            }
        };
        Ok((plan_json, updated))
    })();
    let (plan_json, updated) = match step {
        Ok(pair) => pair,
        Err(DeriveErr::TypeError(message)) => return status_type_error(ctx, &message),
        Err(DeriveErr::Fault) => return status_simple(ctx, "fault"),
    };

    let plan_js = match json_value(ctx, Some(&plan_json)).catch(ctx) {
        Ok(js) => js,
        Err(caught) => {
            record_json_fault(ctx, state, heap, interrupted, Some(call.inv_id), caught);
            return status_simple(ctx, "fault");
        }
    };

    let new_plan_id = {
        let mut held = state.borrow_mut();
        held.next_plan_id += 1;
        let id = held.next_plan_id;
        held.plans.insert(id, updated);
        id
    };

    let obj = null_proto_object(ctx)?;
    obj.set("status", "ok")?;
    obj.set("planId", new_plan_id)?;
    obj.set("plan", plan_js)?;
    Ok(obj)
}

fn install_eval_prelude<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<EvalState>>,
    heap: &Rc<Heap>,
    interrupted: &Rc<Cell<bool>>,
    to_host: &Rc<SyncSender<WorkerMsg>>,
    to_worker: &Rc<Receiver<HostReply>>,
) -> rquickjs::Result<Function<'js>> {
    let host = null_proto_object(ctx)?;

    host.set("refusedGlobal", {
        let state = Rc::clone(state);
        Function::new(ctx.clone(), move |sentence: String, stack: String| {
            let mut held = state.borrow_mut();
            let location = find_location(&stack, &held.display);
            let (stem, file) = held.current_target();
            held.fault.get_or_insert(ChainError {
                stem,
                file,
                location,
                message: sentence,
            });
        })?
    })?;

    host.set("currentInvocation", {
        let state = Rc::clone(state);
        Function::new(ctx.clone(), move || {
            state
                .borrow()
                .invocations
                .last()
                .map_or(0u64, |frame| frame.id)
        })?
    })?;

    host.set("enter", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, index: usize| {
            let inv_id = (|| {
                let mut held = state.borrow_mut();
                if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                    return None;
                }
                let Some(entry) = held.entries.get(index).cloned() else {
                    let (stem, file) = held.current_target();
                    held.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: "middleware index out of bounds".to_owned(),
                    });
                    return None;
                };
                let (req_in, enclosing_next_call) = if index == 0 {
                    (held.base.clone(), None)
                } else {
                    let parent_frame = held.invocations.last();
                    let req = parent_frame.and_then(|frame| frame.active_next_req.clone());
                    let enclosing = parent_frame
                        .and_then(|frame| frame.active_next_call)
                        .and_then(|idx| held.next_call_traces.get(idx))
                        .map(|call| call.id);
                    match req {
                        Some(req) => (req, enclosing),
                        None => {
                            held.fault.get_or_insert(ChainError {
                                stem: Some(entry.stem),
                                file: entry.file,
                                location: None,
                                message: "missing parent request when entering middleware"
                                    .to_owned(),
                            });
                            return None;
                        }
                    }
                };
                held.next_inv_id += 1;
                let inv_id = held.next_inv_id;
                held.invocations.push(InvocationFrame {
                    id: inv_id,
                    stem: entry.stem,
                    file: entry.file,
                    req_in,
                    enclosing_next_call,
                    active_next_req: None,
                    active_next_call: None,
                });
                Some(inv_id)
            })();
            let Some(inv_id) = inv_id else {
                return status_simple(&ctx, "fault");
            };
            let obj = null_proto_object(&ctx)?;
            obj.set("status", "ok")?;
            obj.set("invId", inv_id)?;
            Ok(obj)
        })?
    })?;

    host.set("exit", {
        let state = Rc::clone(state);
        Function::new(ctx.clone(), move |inv_id: u64| {
            let mut held = state.borrow_mut();
            if held
                .invocations
                .last()
                .is_some_and(|frame| frame.id == inv_id)
            {
                held.invocations.pop();
            }
        })?
    })?;

    host.set("checkExit", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |inv_id: u64| {
            let mut held = state.borrow_mut();
            if held.fault.is_some()
                || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
            {
                return "fault";
            }
            if held.latched.is_some() {
                return "latched";
            }
            "ok"
        })?
    })?;

    host.set("beforeNext", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, inv_id: u64, next_req: JsValue<'js>| {
                let early = (|| {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return Some(EarlyReply::Fault(false));
                    }
                    if held.latched.is_some() {
                        return Some(EarlyReply::Latched);
                    }
                    let valid = held
                        .invocations
                        .last()
                        .is_some_and(|frame| frame.id == inv_id && frame.active_next_req.is_none());
                    if !valid {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message:
                                "`next` cannot be called re-entrantly or outside its own invocation"
                                    .to_owned(),
                        });
                        return Some(EarlyReply::Fault(true));
                    }
                    None
                })();
                if let Some(reply) = early {
                    return reply.into_js(&ctx);
                }

                let decoded_json = match decode_request_js(&ctx, next_req) {
                    Ok(value) => value,
                    Err(RequestDecodeErr::Invalid(msg)) => {
                        let needs_stack = {
                            let mut held = state.borrow_mut();
                            if held.fault.is_some()
                                || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                            {
                                false
                            } else {
                                let (stem, file) = held.target_for_invocation(inv_id);
                                held.fault.get_or_insert(ChainError {
                                    stem,
                                    file,
                                    location: None,
                                    message: format!("invalid request passed to `next`: {msg}"),
                                });
                                true
                            }
                        };
                        return status_fault(&ctx, needs_stack);
                    }
                    Err(RequestDecodeErr::Js(caught)) => {
                        let (already_faulted, display, stem, file) = {
                            let mut held = state.borrow_mut();
                            let hit_cap =
                                record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                            let (stem, file) = held.target_for_invocation(inv_id);
                            (
                                held.fault.is_some() || hit_cap,
                                held.display.clone(),
                                stem,
                                file,
                            )
                        };
                        if already_faulted {
                            return status_fault(&ctx, false);
                        }
                        let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                        let needs_stack = location.is_none();
                        let needs_stack = {
                            let mut held = state.borrow_mut();
                            if record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id)) {
                                false
                            } else {
                                held.fault.get_or_insert(ChainError {
                                    stem,
                                    file,
                                    location,
                                    message: format!("invalid request passed to `next`: {message}"),
                                });
                                needs_stack
                            }
                        };
                        return status_fault(&ctx, needs_stack);
                    }
                };

                if let Some(reply) =
                    check_fault_or_latched(&state, &heap, &interrupted, Some(inv_id))
                {
                    return reply.into_js(&ctx);
                }

                let decoded: SeatRequest = match deserialize_seat_request(decoded_json) {
                    Ok(req) => normalize_seat_request(req),
                    Err(err) => {
                        record_fault(
                            &state,
                            Some(inv_id),
                            format!("invalid request passed to `next`: {err}"),
                        );
                        return status_fault(&ctx, true);
                    }
                };

                let clean_json = match serde_json::to_value(&decoded) {
                    Ok(val) => val,
                    Err(err) => {
                        record_fault(
                            &state,
                            Some(inv_id),
                            format!("failed to serialize request: {err}"),
                        );
                        return status_fault(&ctx, false);
                    }
                };

                let clean_js = match json_value(&ctx, Some(&clean_json)).catch(&ctx) {
                    Ok(js) => js,
                    Err(caught) => {
                        record_json_fault(&ctx, &state, &heap, &interrupted, Some(inv_id), caught);
                        return status_fault(&ctx, false);
                    }
                };

                let recorded = (|| {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return false;
                    }
                    let Some((parent, stem, file)) = held
                        .invocations
                        .last()
                        .filter(|f| f.id == inv_id)
                        .map(|f| (f.enclosing_next_call, f.stem.clone(), f.file.clone()))
                    else {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "middleware invocation stack corrupted".to_owned(),
                        });
                        return false;
                    };
                    let pending_bytes = std::mem::size_of::<PendingNextCall>()
                        + stem.len()
                        + file.as_os_str().len()
                        + seat_request_heap_bytes(&decoded);
                    if !heap.hold(pending_bytes) {
                        record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                        return false;
                    }
                    held.next_call_seq += 1;
                    let call_id = held.next_call_seq;
                    let trace_idx = held.next_call_traces.len();
                    held.next_call_traces.push(PendingNextCall {
                        id: call_id,
                        parent,
                        stem,
                        file,
                        request: decoded.clone(),
                        outcome: None,
                    });
                    if let Some(frame) = held.invocations.last_mut().filter(|f| f.id == inv_id) {
                        frame.active_next_req = Some(decoded);
                        frame.active_next_call = Some(trace_idx);
                    }
                    true
                })();
                if !recorded {
                    return status_fault(&ctx, false);
                }

                let obj = null_proto_object(&ctx)?;
                obj.set("status", "ok")?;
                obj.set("req", clean_js)?;
                Ok(obj)
            },
        )?
    })?;

    host.set("afterNext", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |inv_id: u64| {
            let mut held = state.borrow_mut();
            let trace_idx =
                if let Some(frame) = held.invocations.last_mut().filter(|f| f.id == inv_id) {
                    frame.active_next_req = None;
                    frame.active_next_call.take()
                } else {
                    None
                };
            let Some(idx) = trace_idx else {
                return;
            };
            if held
                .next_call_traces
                .get(idx)
                .is_none_or(|call| call.outcome.is_some())
            {
                return;
            }
            let outcome = if let Some(err) = held.fault.as_ref() {
                Some(fault_trace_outcome(err))
            } else {
                held.latched.as_ref().map(latched_trace_outcome)
            };
            if let Some(outcome) = outcome {
                if !heap.hold(trace_outcome_heap_bytes(&outcome)) {
                    record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                    if let Some(err) = held.fault.as_ref() {
                        let fault_outcome = fault_trace_outcome(err);
                        held.next_call_traces[idx].outcome = Some(fault_outcome);
                    }
                } else {
                    held.next_call_traces[idx].outcome = Some(outcome);
                }
            }
        })?
    })?;

    host.set("adoptPlan", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, inv_id: u64, inner_plan_id: u64| {
                let prepared = (|| {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return None;
                    }
                    let Some(inner) = held.plans.get(&inner_plan_id) else {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "missing inner plan handle".to_owned(),
                        });
                        return None;
                    };
                    let limits_view = trace_limits(&inner.limits);
                    let trace_outcome = TraceOutcome::Plan {
                        plan: Box::new(TracePlan {
                            request: inner.request.clone(),
                            fields: (*inner.fields).clone(),
                            notes: inner.notes.clone(),
                            labels: inner.labels.clone(),
                            limits: limits_view.clone(),
                        }),
                    };
                    if !heap.hold(inner.heap_bytes() + trace_outcome_heap_bytes(&trace_outcome)) {
                        record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                        return None;
                    }
                    let plan_json = match build_plan_json(
                        &inner.request,
                        &inner.fields,
                        &inner.notes,
                        &inner.labels,
                        &limits_view,
                    ) {
                        Ok(val) => val,
                        Err(err) => {
                            let (stem, file) = held.target_for_invocation(inv_id);
                            held.fault.get_or_insert(ChainError {
                                stem,
                                file,
                                location: None,
                                message: format!("failed to build plan object: {err}"),
                            });
                            return None;
                        }
                    };
                    Some((
                        plan_json,
                        StoredPlan {
                            owner_inv_id: inv_id,
                            origin_next_call: inner.origin_next_call,
                            handle_id: inner.handle_id,
                            request: inner.request.clone(),
                            fields: inner.fields.clone(),
                            notes: inner.notes.clone(),
                            labels: inner.labels.clone(),
                            limits: inner.limits.clone(),
                        },
                        trace_outcome,
                    ))
                })();
                let Some((plan_json, cloned, trace_outcome)) = prepared else {
                    return status_simple(&ctx, "fault");
                };

                let plan_js = match json_value(&ctx, Some(&plan_json)).catch(&ctx) {
                    Ok(js) => js,
                    Err(caught) => {
                        record_json_fault(&ctx, &state, &heap, &interrupted, Some(inv_id), caught);
                        return status_simple(&ctx, "fault");
                    }
                };

                let new_plan_id = {
                    let mut held = state.borrow_mut();
                    held.next_plan_id += 1;
                    let id = held.next_plan_id;
                    held.plans.insert(id, cloned);
                    if let Some(idx) = held
                        .invocations
                        .last()
                        .filter(|frame| frame.id == inv_id)
                        .and_then(|frame| frame.active_next_call)
                        && let Some(pending) = held.next_call_traces.get_mut(idx)
                    {
                        pending.outcome = Some(trace_outcome);
                    }
                    id
                };

                let obj = null_proto_object(&ctx)?;
                obj.set("status", "ok")?;
                obj.set("planId", new_plan_id)?;
                obj.set("plan", plan_js)?;
                Ok(obj)
            },
        )?
    })?;

    host.set("resolve", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        let to_host = Rc::clone(to_host);
        let to_worker = Rc::clone(to_worker);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, inv_id: u64| {
            let req = match (|| {
                let mut held = state.borrow_mut();
                if held.fault.is_some()
                    || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                {
                    return Err(EarlyReply::Fault(false));
                }
                if held.latched.is_some() {
                    return Err(EarlyReply::Latched);
                }
                let Some(req) = held
                    .invocations
                    .last()
                    .filter(|frame| frame.id == inv_id)
                    .and_then(|frame| frame.active_next_req.clone())
                else {
                    let (stem, file) = held.target_for_invocation(inv_id);
                    held.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: "missing request for resolver call".to_owned(),
                    });
                    return Err(EarlyReply::Fault(false));
                };
                if held.next_calls >= held.limits.max_next_calls {
                    let (stem, file) = held.target_for_invocation(inv_id);
                    let cap = held.limits.max_next_calls;
                    held.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: format!(
                            "middleware exceeded the limit of {cap} `next` calls per seat"
                        ),
                    });
                    return Err(EarlyReply::Fault(true));
                }
                held.next_calls += 1;
                Ok(req)
            })() {
                Ok(req) => req,
                Err(reply) => return reply.into_js(&ctx),
            };

            if to_host
                .send(WorkerMsg::Resolve(Box::new(req.clone())))
                .is_err()
            {
                record_fault(&state, Some(inv_id), "resolver channel closed".to_owned());
                return status_fault(&ctx, false);
            }

            let reply = match to_worker.recv() {
                Ok(reply) => reply,
                Err(_) => {
                    record_fault(&state, Some(inv_id), "resolver channel closed".to_owned());
                    return status_fault(&ctx, false);
                }
            };

            let faulted = {
                let mut held = state.borrow_mut();
                held.fault.is_some()
                    || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
            };
            if faulted {
                return status_fault(&ctx, false);
            }

            match reply {
                HostReply::Refusal { err_id, message } => {
                    {
                        let mut held = state.borrow_mut();
                        let changes = compute_refusal_changes(&held.base, &req, &held.invocations);
                        held.latched = Some(LatchedOutcome::Refusal {
                            err_id,
                            message,
                            request: req,
                            changes,
                        });
                    }
                    status_simple(&ctx, "latched")
                }
                HostReply::Plan { handle_id, fields } => {
                    let empty_labels = BTreeSet::new();
                    let plan_json = match build_plan_json(&req, &fields, &[], &empty_labels, &[]) {
                        Ok(val) => val,
                        Err(err) => {
                            record_fault(
                                &state,
                                Some(inv_id),
                                format!("failed to build plan object: {err}"),
                            );
                            return status_fault(&ctx, false);
                        }
                    };
                    let trace_outcome = TraceOutcome::Plan {
                        plan: Box::new(TracePlan {
                            request: req.clone(),
                            fields: (*fields).clone(),
                            notes: Vec::new(),
                            labels: BTreeSet::new(),
                            limits: Vec::new(),
                        }),
                    };
                    if !heap.hold(
                        std::mem::size_of::<StoredPlan>()
                            + trace_outcome_heap_bytes(&trace_outcome),
                    ) {
                        {
                            let mut held = state.borrow_mut();
                            record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                        }
                        return status_fault(&ctx, false);
                    }
                    let plan_js = match json_value(&ctx, Some(&plan_json)).catch(&ctx) {
                        Ok(js) => js,
                        Err(caught) => {
                            record_json_fault(
                                &ctx,
                                &state,
                                &heap,
                                &interrupted,
                                Some(inv_id),
                                caught,
                            );
                            return status_fault(&ctx, false);
                        }
                    };
                    let plan_id = {
                        let mut held = state.borrow_mut();
                        let active_trace_idx = held
                            .invocations
                            .last()
                            .filter(|frame| frame.id == inv_id)
                            .and_then(|frame| frame.active_next_call);
                        let origin_next_call = active_trace_idx
                            .and_then(|idx| held.next_call_traces.get(idx))
                            .map_or(0, |call| call.id);
                        if let Some(idx) = active_trace_idx
                            && let Some(pending) = held.next_call_traces.get_mut(idx)
                        {
                            pending.outcome = Some(trace_outcome);
                        }
                        held.next_plan_id += 1;
                        let id = held.next_plan_id;
                        held.plans.insert(
                            id,
                            StoredPlan {
                                owner_inv_id: inv_id,
                                origin_next_call,
                                handle_id,
                                request: req,
                                fields,
                                notes: Vec::new(),
                                labels: BTreeSet::new(),
                                limits: Vec::new(),
                            },
                        );
                        id
                    };
                    let obj = null_proto_object(&ctx)?;
                    obj.set("status", "ok")?;
                    obj.set("planId", plan_id)?;
                    obj.set("plan", plan_js)?;
                    Ok(obj)
                }
                HostReply::Fact(_) | HostReply::Count(_) => {
                    record_fault(
                        &state,
                        Some(inv_id),
                        "unexpected fact reply for resolver call".to_owned(),
                    );
                    status_fault(&ctx, false)
                }
            }
        })?
    })?;

    host.set("readProperty", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        let to_host = Rc::clone(to_host);
        let to_worker = Rc::clone(to_worker);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, name: String| {
            read_fact_js(
                &ctx,
                &state,
                &heap,
                &interrupted,
                &to_host,
                &to_worker,
                FactKey::Property(name),
            )
        })?
    })?;

    host.set("readData", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        let to_host = Rc::clone(to_host);
        let to_worker = Rc::clone(to_worker);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, name: String| {
            read_fact_js(
                &ctx,
                &state,
                &heap,
                &interrupted,
                &to_host,
                &to_worker,
                FactKey::Data { name, error: None },
            )
        })?
    })?;

    host.set("readReading", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        let to_host = Rc::clone(to_host);
        let to_worker = Rc::clone(to_worker);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String, provider: Option<String>, account: Option<String>| {
                read_fact_js(
                    &ctx,
                    &state,
                    &heap,
                    &interrupted,
                    &to_host,
                    &to_worker,
                    FactKey::Reading {
                        key,
                        provider,
                        account,
                    },
                )
            },
        )?
    })?;

    host.set("readCount", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        let to_host = Rc::clone(to_host);
        let to_worker = Rc::clone(to_worker);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String, raw_per: Option<String>| {
                if let Some(reply) = check_fault_or_latched(&state, &heap, &interrupted, None) {
                    return reply.into_js(&ctx);
                }
                if let Err(message) = validate_label_key(&key) {
                    return status_type_error(&ctx, &message);
                }
                let per = match raw_per.as_deref().map(LimitWindow::parse).transpose() {
                    Ok(per) => per,
                    Err(message) => return status_type_error(&ctx, &message),
                };
                let count = match read_count_worker(
                    &state,
                    &heap,
                    &interrupted,
                    &to_host,
                    &to_worker,
                    CountQuery {
                        inv_id: None,
                        key: &key,
                        per,
                    },
                ) {
                    CountRead::Ok(count) => count,
                    CountRead::Fault(needs_stack) => return status_fault(&ctx, needs_stack),
                    CountRead::Latched => return status_simple(&ctx, "latched"),
                };
                let total = Value::from(count.total());
                let js_val = match json_value(&ctx, Some(&total)).catch(&ctx) {
                    Ok(js) => js,
                    Err(caught) => {
                        record_json_fault(&ctx, &state, &heap, &interrupted, None, caught);
                        return status_fault(&ctx, false);
                    }
                };
                let obj = null_proto_object(&ctx)?;
                obj.set("status", "ok")?;
                obj.set("value", js_val)?;
                Ok(obj)
            },
        )?
    })?;

    host.set("addNote", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, inv_id: u64, plan_id: u64, text: String| {
                derive_plan_js(
                    &ctx,
                    &state,
                    &heap,
                    &interrupted,
                    PlanDeriveCall {
                        inv_id,
                        plan_id,
                        helper: "note",
                        foreign_action: "annotate",
                    },
                    |plan| {
                        plan.notes.push(text);
                        Ok(())
                    },
                )
            },
        )?
    })?;

    host.set("addLabel", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, inv_id: u64, plan_id: u64, key: String| {
                derive_plan_js(
                    &ctx,
                    &state,
                    &heap,
                    &interrupted,
                    PlanDeriveCall {
                        inv_id,
                        plan_id,
                        helper: "label",
                        foreign_action: "label",
                    },
                    |plan| {
                        validate_label_key(&key)?;
                        plan.labels.insert(key);
                        Ok(())
                    },
                )
            },
        )?
    })?;

    host.set("addLimit", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        let to_host = Rc::clone(to_host);
        let to_worker = Rc::clone(to_worker);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  inv_id: u64,
                  plan_id: u64,
                  key: String,
                  max: u32,
                  reason: Option<String>,
                  raw_per: Option<String>| {
                let (stem, file) = match (|| {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return Err(EarlyReply::Fault(false));
                    }
                    if held.latched.is_some() {
                        return Err(EarlyReply::Latched);
                    }
                    let Some(existing) = held.plans.get(&plan_id) else {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "`limit` expects a plan returned by `next`".to_owned(),
                        });
                        return Err(EarlyReply::Fault(false));
                    };
                    if existing.owner_inv_id != inv_id {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "`limit` cannot limit a plan from another invocation"
                                .to_owned(),
                        });
                        return Err(EarlyReply::Fault(false));
                    }
                    Ok(held.target_for_invocation(inv_id))
                })() {
                    Ok(target) => target,
                    Err(reply) => return reply.into_js(&ctx),
                };
                if let Err(message) = validate_label_key(&key) {
                    return status_type_error(&ctx, &message);
                }
                let per = match raw_per.as_deref().map(LimitWindow::parse).transpose() {
                    Ok(per) => per,
                    Err(message) => return status_type_error(&ctx, &message),
                };
                let count = match read_count_worker(
                    &state,
                    &heap,
                    &interrupted,
                    &to_host,
                    &to_worker,
                    CountQuery {
                        inv_id: Some(inv_id),
                        key: &key,
                        per,
                    },
                ) {
                    CountRead::Ok(count) => count,
                    CountRead::Fault(needs_stack) => return status_fault(&ctx, needs_stack),
                    CountRead::Latched => return status_simple(&ctx, "latched"),
                };
                let enforce_limits = state.borrow().enforce_limits;
                if enforce_limits {
                    let intra = u64::try_from(count.earlier_seats).unwrap_or(u64::MAX);
                    let external = u64::try_from(count.external).unwrap_or(u64::MAX);
                    let needed = intra.saturating_add(1);
                    let max_u64 = u64::from(max);
                    if needed > max_u64 {
                        let seat_word = if needed == 1 { "seat" } else { "seats" };
                        let label_desc = match per {
                            Some(window) => format!("`{key}` (per {window})"),
                            None => format!("`{key}`"),
                        };
                        let reject_reason = reason.unwrap_or_else(|| {
                            format!(
                                "limit {label_desc} allows at most {max}, but this launch needs at least {needed} {seat_word}"
                            )
                        });
                        let raise = format!(
                            "raise the {label_desc} limit in {} to at least {needed}",
                            file.display()
                        );
                        let fixes = vec![if max == 0 {
                            raise
                        } else {
                            format!("{raise}, or launch fewer seats under `{key}`")
                        }];
                        {
                            let mut held = state.borrow_mut();
                            if held.latched.is_none() {
                                held.latched = Some(LatchedOutcome::Reject {
                                    stem: stem.unwrap_or_default(),
                                    file,
                                    reason: reject_reason,
                                    fixes,
                                });
                            }
                        }
                        return status_simple(&ctx, "latched");
                    }
                    let current = external.saturating_add(intra);
                    if current.saturating_add(1) > max_u64 {
                        let hold_key = match per {
                            Some(window) => format!("limit:{key}/{window}"),
                            None => format!("limit:{key}"),
                        };
                        let hold_reason = reason.unwrap_or_else(|| match per {
                            Some(window) => {
                                format!("limit `{key}` reached ({current}/{max} started in {window})")
                            }
                            None => format!("limit `{key}` reached ({current}/{max} running)"),
                        });
                        {
                            let mut held = state.borrow_mut();
                            if held.latched.is_none() {
                                held.latched = Some(LatchedOutcome::Hold {
                                    stem: stem.unwrap_or_default(),
                                    file,
                                    reason: hold_reason,
                                    key: hold_key,
                                });
                            }
                        }
                        return status_simple(&ctx, "latched");
                    }
                }
                derive_plan_js(
                    &ctx,
                    &state,
                    &heap,
                    &interrupted,
                    PlanDeriveCall {
                        inv_id,
                        plan_id,
                        helper: "limit",
                        foreign_action: "limit",
                    },
                    |plan| {
                        plan.labels.insert(key.clone());
                        insert_plan_limit(
                            &mut plan.limits,
                            PlanLimit {
                                key,
                                max,
                                per,
                                file,
                                reason,
                            },
                        );
                        Ok(())
                    },
                )
            },
        )?
    })?;

    host.set("recordLog", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |line: String| {
            let mut held = state.borrow_mut();
            if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                return false;
            }
            if !heap.hold(std::mem::size_of::<LogEntry>() + line.len()) {
                record_cap_if_hit(&mut held, &heap, &interrupted, None);
                return false;
            }
            let (stem, file) = held.current_target();
            let next_call = held
                .invocations
                .last()
                .and_then(|frame| frame.enclosing_next_call);
            held.logs.push(LogEntry {
                stem: stem.unwrap_or_default(),
                file,
                message: line,
                next_call,
                returned: false,
            });
            true
        })?
    })?;

    host.set("beginAttempt", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            let status = (|| {
                let mut held = state.borrow_mut();
                if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                    return Err("fault");
                }
                if held.latched.is_some() {
                    return Err("latched");
                }
                held.invocations
                    .last()
                    .map(|frame| frame.id)
                    .ok_or("no_invocation")
            })();
            match status {
                Ok(inv_id) => {
                    let obj = null_proto_object(&ctx)?;
                    obj.set("status", "ok")?;
                    obj.set("invId", inv_id)?;
                    Ok(obj)
                }
                Err(code) => status_simple(&ctx, code),
            }
        })?
    })?;

    host.set("takeLatched", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            let value_json = (|| {
                let mut held = state.borrow_mut();
                if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                    return None;
                }
                let Some(outcome) = held.latched.take() else {
                    let (stem, file) = held.current_target();
                    held.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: "missing latched outcome inside `attempt`".to_owned(),
                    });
                    return None;
                };
                Some(latched_to_js_value(&outcome))
            })();
            let Some(value_json) = value_json else {
                return status_simple(&ctx, "fault");
            };
            let js_val = match json_value(&ctx, Some(&value_json)).catch(&ctx) {
                Ok(js) => js,
                Err(caught) => {
                    record_json_fault(&ctx, &state, &heap, &interrupted, None, caught);
                    return status_simple(&ctx, "fault");
                }
            };
            let obj = null_proto_object(&ctx)?;
            obj.set("status", "ok")?;
            obj.set("value", js_val)?;
            Ok(obj)
        })?
    })?;

    host.set("checkAttemptReturn", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            let maybe_json = {
                let mut held = state.borrow_mut();
                if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                    Err(())
                } else {
                    Ok(held
                        .latched
                        .take()
                        .map(|outcome| latched_to_js_value(&outcome)))
                }
            };
            let value_json = match maybe_json {
                Ok(Some(value_json)) => value_json,
                Ok(None) => return status_simple(&ctx, "ok"),
                Err(()) => return status_simple(&ctx, "fault"),
            };
            let js_val = match json_value(&ctx, Some(&value_json)).catch(&ctx) {
                Ok(js) => js,
                Err(caught) => {
                    record_json_fault(&ctx, &state, &heap, &interrupted, None, caught);
                    return status_simple(&ctx, "fault");
                }
            };
            let obj = null_proto_object(&ctx)?;
            obj.set("status", "latched")?;
            obj.set("value", js_val)?;
            Ok(obj)
        })?
    })?;

    host.set("latchReject", {
        let state = Rc::clone(state);
        Function::new(
            ctx.clone(),
            move |inv_id: u64, reason: String, fixes: Vec<String>| {
                let mut held = state.borrow_mut();
                if held.latched.is_none() {
                    let (stem, file) = held.target_for_invocation(inv_id);
                    held.latched = Some(LatchedOutcome::Reject {
                        stem: stem.unwrap_or_default(),
                        file,
                        reason,
                        fixes,
                    });
                }
            },
        )?
    })?;

    host.set("latchHold", {
        let state = Rc::clone(state);
        Function::new(
            ctx.clone(),
            move |inv_id: u64, reason: String, key: String| {
                let mut held = state.borrow_mut();
                if held.latched.is_none() {
                    let (stem, file) = held.target_for_invocation(inv_id);
                    held.latched = Some(LatchedOutcome::Hold {
                        stem: stem.unwrap_or_default(),
                        file,
                        reason,
                        key,
                    });
                }
            },
        )?
    })?;

    host.set("recordThrow", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, inv_id: u64, value: JsValue<'js>| {
                let (already_faulted, display, stem, file) = {
                    let mut held = state.borrow_mut();
                    let hit_cap = record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                    let (stem, file) = held.target_for_invocation(inv_id);
                    (
                        held.fault.is_some() || hit_cap,
                        held.display.clone(),
                        stem,
                        file,
                    )
                };
                if already_faulted {
                    return;
                }
                let (message, location) = extract_exception(&ctx, value, &display, &heap);
                let mut held = state.borrow_mut();
                if record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id)) {
                    return;
                }
                held.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location,
                    message,
                });
            },
        )?
    })?;

    host.set("recordFault", {
        let state = Rc::clone(state);
        Function::new(
            ctx.clone(),
            move |inv_id: u64, message: String, stack: String| {
                let mut held = state.borrow_mut();
                let location = if stack.is_empty() {
                    None
                } else {
                    find_location(&stack, &held.display)
                };
                let (stem, file) = held.target_for_invocation(inv_id);
                held.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location,
                    message,
                });
            },
        )?
    })?;

    host.set("attachFaultStack", {
        let state = Rc::clone(state);
        Function::new(ctx.clone(), move |stack: String| {
            let mut held = state.borrow_mut();
            let location = find_location(&stack, &held.display);
            if let Some(fault) = held.fault.as_mut()
                && fault.location.is_none()
            {
                fault.location = location;
            }
        })?
    })?;

    let init = ctx.eval_with_options::<Function, _>(PRELUDE, eval_options(PRELUDE_NAME))?;
    let exports: Object = init.call((host,))?;
    exports.get::<_, Function>("runChain")
}

struct WorkerEvalConfig {
    lazy_props: &'static [&'static str],
    data_sources: Vec<String>,
    limits: Limits,
    enforce_limits: bool,
}

fn run_worker(
    chain: &Chain,
    base: &SeatRequest,
    ctx_value: &Value,
    eval_config: WorkerEvalConfig,
    to_host_tx: SyncSender<WorkerMsg>,
    to_worker_rx: Receiver<HostReply>,
) -> WorkerResult {
    let WorkerEvalConfig {
        lazy_props,
        data_sources,
        limits,
        enforce_limits,
    } = eval_config;
    let deadline = Instant::now() + limits.wall_time;
    let env = match build_runtime(limits, deadline) {
        Ok(env) => env,
        Err(msg) => {
            let err = fallback_chain_error(chain, msg);
            return WorkerResult {
                trace: fallback_fault_trace(chain, &err),
                outcome: Err(err),
            };
        }
    };
    let heap = Rc::clone(&env.heap);
    let interrupted = Rc::clone(&env.interrupted);

    let normalized_base = normalize_seat_request(base.clone());
    let state = Rc::new(RefCell::new(EvalState {
        entries: chain.entries.clone(),
        files: chain.files.clone(),
        aliases: chain.aliases.clone(),
        display: chain.display.clone(),
        base: normalized_base.clone(),
        limits,
        enforce_limits,
        deadline,
        declaring: false,
        loading_entry: None,
        next_inv_id: 0,
        next_plan_id: 0,
        next_call_seq: 0,
        next_calls: 0,
        invocations: Vec::new(),
        next_call_traces: Vec::new(),
        plans: BTreeMap::new(),
        logs: Vec::new(),
        facts: Vec::new(),
        counts: BTreeMap::new(),
        latched: None,
        fault: None,
    }));

    env.runtime.set_loader(
        SnapshotResolver {
            state: Rc::clone(&state),
        },
        SnapshotLoader {
            state: Rc::clone(&state),
            heap: Rc::clone(&heap),
        },
    );

    let to_host = Rc::new(to_host_tx);
    let to_worker = Rc::new(to_worker_rx);

    let chain_return: Result<ChainReturn, ChainError> = env.context.with(|ctx| {
        let run_chain =
            match install_eval_prelude(&ctx, &state, &heap, &interrupted, &to_host, &to_worker)
                .catch(&ctx)
            {
                Ok(func) => func,
                Err(caught) => {
                    if let Some(err) = state.borrow_mut().fault.take() {
                        return Err(err);
                    }
                    let (stem, file) = state.borrow().current_target();
                    if let Some(err) = cap_error(
                        &heap,
                        &interrupted,
                        deadline,
                        limits,
                        stem.clone(),
                        file.clone(),
                        None,
                    ) {
                        return Err(err);
                    }
                    let display = state.borrow().display.clone();
                    let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                    return Err(ChainError {
                        stem,
                        file,
                        location,
                        message,
                    });
                }
            };

        let middlewares = Array::new(ctx.clone()).catch(&ctx).map_err(|caught| {
            let (stem, file) = state.borrow().current_target();
            let display = state.borrow().display.clone();
            let (message, location) = extract_caught(&ctx, caught, &display, &heap);
            ChainError {
                stem,
                file,
                location,
                message,
            }
        })?;
        let mut loaded_exports: BTreeMap<String, Function<'_>> = BTreeMap::new();

        for (idx, entry) in chain.entries.iter().enumerate() {
            let func = if let Some(existing) = loaded_exports.get(&entry.rel) {
                existing.clone()
            } else {
                let Some(source) = chain.files.get(&entry.rel) else {
                    return Err(ChainError {
                        stem: Some(entry.stem.clone()),
                        file: entry.file.clone(),
                        location: None,
                        message: "middleware source missing from snapshot".to_owned(),
                    });
                };
                if !heap.hold(source.len()) {
                    return Err(ChainError {
                        stem: Some(entry.stem.clone()),
                        file: entry.file.clone(),
                        location: None,
                        message: format!(
                            "middleware exceeded the {} MiB memory limit",
                            limits.memory >> 20
                        ),
                    });
                }
                let entry_key = make_module_key(&entry.rel);
                {
                    let mut held = state.borrow_mut();
                    held.loading_entry = Some((entry.stem.clone(), entry.file.clone()));
                    held.declaring = true;
                }
                let declared =
                    Module::declare(ctx.clone(), entry_key.as_str(), source.as_str()).catch(&ctx);
                state.borrow_mut().declaring = false;

                let declared = match declared {
                    Ok(module) => module,
                    Err(caught) => {
                        if let Some(err) = state.borrow_mut().fault.take() {
                            return Err(err);
                        }
                        if let Some(err) = cap_error(
                            &heap,
                            &interrupted,
                            deadline,
                            limits,
                            Some(entry.stem.clone()),
                            entry.file.clone(),
                            None,
                        ) {
                            return Err(err);
                        }
                        let display = state.borrow().display.clone();
                        let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                        return Err(ChainError {
                            stem: Some(entry.stem.clone()),
                            file: entry.file.clone(),
                            location,
                            message,
                        });
                    }
                };

                let (evaluated, eval_promise) = match declared.eval().catch(&ctx) {
                    Ok(pair) => pair,
                    Err(caught) => {
                        if let Some(err) = state.borrow_mut().fault.take() {
                            return Err(err);
                        }
                        if let Some(err) = cap_error(
                            &heap,
                            &interrupted,
                            deadline,
                            limits,
                            Some(entry.stem.clone()),
                            entry.file.clone(),
                            None,
                        ) {
                            return Err(err);
                        }
                        let display = state.borrow().display.clone();
                        let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                        return Err(ChainError {
                            stem: Some(entry.stem.clone()),
                            file: entry.file.clone(),
                            location,
                            message,
                        });
                    }
                };

                if let Some(err) = state.borrow_mut().fault.take() {
                    return Err(err);
                }
                if let Some(err) = cap_error(
                    &heap,
                    &interrupted,
                    deadline,
                    limits,
                    Some(entry.stem.clone()),
                    entry.file.clone(),
                    None,
                ) {
                    return Err(err);
                }

                match eval_promise.state() {
                    PromiseState::Pending => {
                        return Err(ChainError {
                            stem: Some(entry.stem.clone()),
                            file: entry.file.clone(),
                            location: None,
                            message: "launch middleware cannot use top-level await".to_owned(),
                        });
                    }
                    PromiseState::Rejected => {
                        let display = state.borrow().display.clone();
                        let (message, location) =
                            match eval_promise.result::<JsValue>().map(|res| res.catch(&ctx)) {
                                Some(Ok(val)) => extract_exception(&ctx, val, &display, &heap),
                                Some(Err(caught)) => extract_caught(&ctx, caught, &display, &heap),
                                None => ("middleware module evaluation failed".to_owned(), None),
                            };
                        return Err(ChainError {
                            stem: Some(entry.stem.clone()),
                            file: entry.file.clone(),
                            location,
                            message,
                        });
                    }
                    PromiseState::Resolved => {}
                }

                let ns = evaluated.namespace().catch(&ctx).map_err(|caught| {
                    let display = state.borrow().display.clone();
                    let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                    ChainError {
                        stem: Some(entry.stem.clone()),
                        file: entry.file.clone(),
                        location,
                        message,
                    }
                })?;
                let default = ns
                    .get::<_, JsValue>("default")
                    .catch(&ctx)
                    .map_err(|caught| {
                        let display = state.borrow().display.clone();
                        let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                        ChainError {
                            stem: Some(entry.stem.clone()),
                            file: entry.file.clone(),
                            location,
                            message,
                        }
                    })?;
                let Some(func) = default.into_function() else {
                    return Err(ChainError {
                        stem: Some(entry.stem.clone()),
                        file: entry.file.clone(),
                        location: None,
                        message: "middleware default export must be a function".to_owned(),
                    });
                };
                loaded_exports.insert(entry.rel.clone(), func.clone());
                func
            };

            middlewares.set(idx, func).catch(&ctx).map_err(|caught| {
                let display = state.borrow().display.clone();
                let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                ChainError {
                    stem: Some(entry.stem.clone()),
                    file: entry.file.clone(),
                    location,
                    message,
                }
            })?;
        }
        state.borrow_mut().loading_entry = None;

        let base_json = serde_json::to_value(&normalized_base).map_err(|err| {
            fallback_chain_error(chain, format!("failed to serialize request: {err}"))
        })?;
        let base_js = json_value(&ctx, Some(&base_json))
            .catch(&ctx)
            .map_err(|caught| {
                if let Some(err) = cap_error(
                    &heap,
                    &interrupted,
                    deadline,
                    limits,
                    chain.entries.first().map(|e| e.stem.clone()),
                    chain
                        .entries
                        .first()
                        .map_or_else(PathBuf::new, |e| e.file.clone()),
                    None,
                ) {
                    return err;
                }
                let display = state.borrow().display.clone();
                let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                ChainError {
                    stem: chain.entries.first().map(|e| e.stem.clone()),
                    file: chain
                        .entries
                        .first()
                        .map_or_else(PathBuf::new, |e| e.file.clone()),
                    location,
                    message,
                }
            })?;
        let ctx_js = json_value(&ctx, Some(ctx_value))
            .catch(&ctx)
            .map_err(|caught| {
                if let Some(err) = cap_error(
                    &heap,
                    &interrupted,
                    deadline,
                    limits,
                    chain.entries.first().map(|e| e.stem.clone()),
                    chain
                        .entries
                        .first()
                        .map_or_else(PathBuf::new, |e| e.file.clone()),
                    None,
                ) {
                    return err;
                }
                let display = state.borrow().display.clone();
                let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                ChainError {
                    stem: chain.entries.first().map(|e| e.stem.clone()),
                    file: chain
                        .entries
                        .first()
                        .map_or_else(PathBuf::new, |e| e.file.clone()),
                    location,
                    message,
                }
            })?;

        let lazy_args = (|| -> rquickjs::Result<(Array<'_>, Array<'_>)> {
            let props = Array::new(ctx.clone())?;
            for (idx, prop) in lazy_props.iter().enumerate() {
                props.set(idx, *prop)?;
            }
            let sources = Array::new(ctx.clone())?;
            for (idx, name) in data_sources.iter().enumerate() {
                sources.set(idx, name.as_str())?;
            }
            Ok((props, sources))
        })()
        .catch(&ctx)
        .map_err(|caught| {
            let (stem, file) = state.borrow().current_target();
            let display = state.borrow().display.clone();
            let (message, location) = extract_caught(&ctx, caught, &display, &heap);
            ChainError {
                stem,
                file,
                location,
                message,
            }
        })?;

        let (lazy_props_js, data_sources_js) = lazy_args;
        let result_obj: Object = match run_chain
            .call((middlewares, base_js, ctx_js, lazy_props_js, data_sources_js))
            .catch(&ctx)
        {
            Ok(obj) => obj,
            Err(caught) => {
                let (stem, file) = state.borrow().current_target();
                if let Some(err) = state.borrow_mut().fault.take() {
                    return Err(err);
                }
                if let Some(err) = cap_error(
                    &heap,
                    &interrupted,
                    deadline,
                    limits,
                    stem.clone(),
                    file.clone(),
                    None,
                ) {
                    return Err(err);
                }
                let display = state.borrow().display.clone();
                let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                return Err(ChainError {
                    stem,
                    file,
                    location,
                    message,
                });
            }
        };

        let status = result_obj
            .get::<_, String>("status")
            .catch(&ctx)
            .unwrap_or_else(|_| "fault".to_owned());
        match status.as_str() {
            "plan" => {
                let plan_id = result_obj.get::<_, u64>("planId").catch(&ctx).unwrap_or(0);
                Ok(ChainReturn::Plan(plan_id))
            }
            "latched" => Ok(ChainReturn::Latched),
            _ => Ok(ChainReturn::Fault),
        }
    });

    let display = state.borrow().display.clone();
    let (fallback_stem, fallback_file) = state.borrow().current_target();
    let pump_err = pump_jobs(
        &env,
        deadline,
        limits,
        &display,
        fallback_stem.as_deref(),
        &fallback_file,
    );

    let finish_fault = |err: ChainError| -> WorkerResult {
        let mut final_state = state.borrow_mut();
        let pending_calls = std::mem::take(&mut final_state.next_call_traces);
        let logs = std::mem::take(&mut final_state.logs);
        let facts = std::mem::take(&mut final_state.facts);
        let result = fault_trace_outcome(&err);
        let trace = build_eval_trace(chain, pending_calls, logs, facts, result, None);
        WorkerResult {
            outcome: Err(err),
            trace,
        }
    };

    let pending_fault = state.borrow_mut().fault.take();
    if let Some(err) = pending_fault {
        return finish_fault(err);
    }
    if let Some(err) = cap_error(
        &heap,
        &interrupted,
        deadline,
        limits,
        fallback_stem,
        fallback_file,
        None,
    ) {
        return finish_fault(err);
    }
    if let Some(err) = pump_err {
        return finish_fault(err);
    }

    let chain_return = match chain_return {
        Ok(ret) => ret,
        Err(err) => return finish_fault(err),
    };

    let mut final_state = state.borrow_mut();
    let pending_calls = std::mem::take(&mut final_state.next_call_traces);
    let logs = std::mem::take(&mut final_state.logs);
    let facts = std::mem::take(&mut final_state.facts);
    match chain_return {
        ChainReturn::Plan(plan_id) => {
            let Some(plan) = final_state.plans.remove(&plan_id) else {
                let err =
                    fallback_chain_error(chain, "middleware returned a missing plan".to_owned());
                let result = fault_trace_outcome(&err);
                let trace = build_eval_trace(chain, pending_calls, logs, facts, result, None);
                return WorkerResult {
                    outcome: Err(err),
                    trace,
                };
            };
            let result = TraceOutcome::Plan {
                plan: Box::new(TracePlan {
                    request: plan.request.clone(),
                    fields: (*plan.fields).clone(),
                    notes: plan.notes.clone(),
                    labels: plan.labels.clone(),
                    limits: trace_limits(&plan.limits),
                }),
            };
            let trace = build_eval_trace(
                chain,
                pending_calls,
                logs,
                facts,
                result,
                Some(plan.origin_next_call),
            );
            WorkerResult {
                outcome: Ok(JsRunOutcome::Plan {
                    handle_id: plan.handle_id,
                    request: plan.request,
                    fields: plan.fields,
                    notes: plan.notes,
                    labels: plan.labels,
                    limits: plan.limits,
                }),
                trace,
            }
        }
        ChainReturn::Latched => match final_state.latched.take() {
            Some(LatchedOutcome::Reject {
                stem,
                file,
                reason,
                fixes,
            }) => {
                let result = TraceOutcome::Reject {
                    stem: stem.clone(),
                    file: file.clone(),
                    reason: reason.clone(),
                    fixes: fixes.clone(),
                };
                let trace = build_eval_trace(chain, pending_calls, logs, facts, result, None);
                WorkerResult {
                    outcome: Ok(JsRunOutcome::Reject(RejectOutcome {
                        stem,
                        file,
                        reason,
                        fixes,
                    })),
                    trace,
                }
            }
            Some(LatchedOutcome::Hold {
                stem,
                file,
                reason,
                key,
            }) => {
                let result = TraceOutcome::Hold {
                    stem: stem.clone(),
                    file: file.clone(),
                    reason: reason.clone(),
                    key: key.clone(),
                };
                let trace = build_eval_trace(chain, pending_calls, logs, facts, result, None);
                WorkerResult {
                    outcome: Ok(JsRunOutcome::Hold(HoldOutcome {
                        stem,
                        file,
                        reason,
                        key,
                    })),
                    trace,
                }
            }
            Some(LatchedOutcome::Refusal {
                err_id,
                message,
                request,
                changes,
            }) => {
                let result = TraceOutcome::Refusal {
                    message,
                    request: request.clone(),
                    changes: changes.clone(),
                };
                let trace = build_eval_trace(chain, pending_calls, logs, facts, result, None);
                WorkerResult {
                    outcome: Ok(JsRunOutcome::Refusal {
                        err_id,
                        request,
                        changes,
                    }),
                    trace,
                }
            }
            None => {
                let err = fallback_chain_error(
                    chain,
                    "middleware ended without a recorded outcome".to_owned(),
                );
                let result = fault_trace_outcome(&err);
                let trace = build_eval_trace(chain, pending_calls, logs, facts, result, None);
                WorkerResult {
                    outcome: Err(err),
                    trace,
                }
            }
        },
        ChainReturn::Fault => {
            let err = fallback_chain_error(chain, "middleware evaluation failed".to_owned());
            let result = fault_trace_outcome(&err);
            let trace = build_eval_trace(chain, pending_calls, logs, facts, result, None);
            WorkerResult {
                outcome: Err(err),
                trace,
            }
        }
    }
}
