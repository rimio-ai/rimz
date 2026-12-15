use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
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
    extract_caught, extract_exception, find_location, make_module_key, parse_module_key, pump_jobs,
};
use super::{
    AcceptedPlan, Chain, ChainError, EntrySpec, EvalOutcome, FactKey, FactReader, HoldOutcome,
    Limits, LogEntry, MiddlewareChange, PlanFields, RefusalOutcome, RejectOutcome, RequestField,
    ResolvedPlan, build_plan_json, changed_fields,
};
use crate::harness::seat::{SeatRequest, normalized_preset_value};
use crate::harness::workflow_script::heap::Heap;
use crate::harness::workflow_script::{json_of, json_value, resolve_relative};

enum WorkerMsg {
    Resolve(Box<SeatRequest>),
    Fact(Box<FactKey>),
    Done(Box<Result<JsRunOutcome, ChainError>>),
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
}

enum JsRunOutcome {
    Plan {
        handle_id: usize,
        request: SeatRequest,
        fields: Box<PlanFields>,
        notes: Vec<String>,
        logs: Vec<LogEntry>,
        facts: Vec<FactKey>,
    },
    Reject(RejectOutcome),
    Hold(HoldOutcome),
    Refusal {
        err_id: usize,
        request: SeatRequest,
        changes: Vec<MiddlewareChange>,
        logs: Vec<LogEntry>,
        facts: Vec<FactKey>,
    },
}

struct InvocationFrame {
    id: u64,
    stem: String,
    file: PathBuf,
    req_in: SeatRequest,
    active_next_req: Option<SeatRequest>,
}

struct StoredPlan {
    owner_inv_id: u64,
    handle_id: usize,
    request: SeatRequest,
    fields: Box<PlanFields>,
    notes: Vec<String>,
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
    deadline: Instant,
    declaring: bool,
    loading_entry: Option<(String, PathBuf)>,
    next_inv_id: u64,
    next_plan_id: u64,
    next_calls: usize,
    invocations: Vec<InvocationFrame>,
    plans: BTreeMap<u64, StoredPlan>,
    logs: Vec<LogEntry>,
    facts: Vec<FactKey>,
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
            return Err(Exception::throw_message(ctx, DYNAMIC_IMPORT_MSG));
        }
        let Some(importing_rel) = parse_module_key(base) else {
            let (stem, file) = state.current_target();
            state.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message: DYNAMIC_IMPORT_MSG.to_owned(),
            });
            return Err(Exception::throw_message(ctx, DYNAMIC_IMPORT_MSG));
        };
        if attributes.is_some() {
            let (stem, file) = state.current_target();
            let reason = format!("cannot import '{name}': import attributes are not supported");
            state.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message: reason.clone(),
            });
            return Err(Exception::throw_message(ctx, &reason));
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
                return Err(Exception::throw_message(ctx, &reason));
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
            return Err(Exception::throw_message(ctx, &reason));
        }
        Ok(make_module_key(&canonical_rel))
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
) -> Result<EvalOutcome<H, E>, ChainError>
where
    E: fmt::Display,
    F: FnMut(&SeatRequest) -> Result<ResolvedPlan<H>, E>,
{
    if chain.entries.is_empty() {
        return match next(base) {
            Ok(resolved) => Ok(EvalOutcome::Plan(Box::new(AcceptedPlan {
                handle: resolved.handle,
                request: base.clone(),
                fields: resolved.fields,
                notes: Vec::new(),
                logs: Vec::new(),
                facts: Vec::new(),
            }))),
            Err(error) => Ok(EvalOutcome::Refusal(RefusalOutcome {
                error,
                request: base.clone(),
                changes: Vec::new(),
                logs: Vec::new(),
                facts: Vec::new(),
            })),
        };
    }

    let lazy_props = facts.properties();
    let (to_host_tx, to_host_rx) = mpsc::sync_channel::<WorkerMsg>(0);
    let (to_worker_tx, to_worker_rx) = mpsc::sync_channel::<HostReply>(0);
    let mut handles: Vec<Option<H>> = Vec::new();
    let mut refusals: Vec<Option<E>> = Vec::new();

    let run_result = thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let outcome = run_worker(
                chain,
                base,
                ctx_value,
                lazy_props,
                limits,
                to_host_tx.clone(),
                to_worker_rx,
            );
            let _ = to_host_tx.send(WorkerMsg::Done(Box::new(outcome)));
        });

        let final_outcome = loop {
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
                        break Err(fallback_chain_error(
                            chain,
                            "middleware evaluator stopped unexpectedly".to_owned(),
                        ));
                    }
                }
                Ok(WorkerMsg::Fact(fact)) => {
                    let reply = HostReply::Fact(facts.read(&fact));
                    if to_worker_tx.send(reply).is_err() {
                        break Err(fallback_chain_error(
                            chain,
                            "middleware evaluator stopped unexpectedly".to_owned(),
                        ));
                    }
                }
                Ok(WorkerMsg::Done(result)) => break *result,
                Err(_) => {
                    break Err(fallback_chain_error(
                        chain,
                        "middleware evaluator stopped unexpectedly".to_owned(),
                    ));
                }
            }
        };

        drop(to_worker_tx);
        drop(to_host_rx);
        if worker.join().is_err() {
            return Err(fallback_chain_error(
                chain,
                "middleware evaluator panicked".to_owned(),
            ));
        }
        final_outcome
    })?;

    match run_result {
        JsRunOutcome::Plan {
            handle_id,
            request,
            fields,
            notes,
            logs,
            facts,
        } => {
            let handle = handles
                .get_mut(handle_id)
                .and_then(Option::take)
                .ok_or_else(|| {
                    fallback_chain_error(
                        chain,
                        "middleware returned a missing plan handle".to_owned(),
                    )
                })?;
            Ok(EvalOutcome::Plan(Box::new(AcceptedPlan {
                handle,
                request,
                fields: *fields,
                notes,
                logs,
                facts,
            })))
        }
        JsRunOutcome::Reject(rejected) => Ok(EvalOutcome::Reject(rejected)),
        JsRunOutcome::Hold(held) => Ok(EvalOutcome::Hold(held)),
        JsRunOutcome::Refusal {
            err_id,
            request,
            changes,
            logs,
            facts,
        } => {
            let error = refusals
                .get_mut(err_id)
                .and_then(Option::take)
                .ok_or_else(|| {
                    fallback_chain_error(chain, "middleware returned a missing refusal".to_owned())
                })?;
            Ok(EvalOutcome::Refusal(RefusalOutcome {
                error,
                request,
                changes,
                logs,
                facts,
            }))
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

enum ChainReturn {
    Plan(u64),
    Latched,
    Fault,
}

fn status_fault<'js>(ctx: &Ctx<'js>, needs_stack: bool) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("status", "fault")?;
    obj.set("needsStack", needs_stack)?;
    Ok(obj)
}

fn status_simple<'js>(ctx: &Ctx<'js>, status: &str) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("status", status)?;
    Ok(obj)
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
    {
        let mut held = state.borrow_mut();
        if held.fault.is_some() || record_cap_if_hit(&mut held, heap, interrupted, None) {
            return status_fault(ctx, false);
        }
        if held.latched.is_some() {
            return status_simple(ctx, "latched");
        }
    }

    if to_host
        .send(WorkerMsg::Fact(Box::new(fact.clone())))
        .is_err()
    {
        let mut held = state.borrow_mut();
        let (stem, file) = held.current_target();
        held.fault.get_or_insert(ChainError {
            stem,
            file,
            location: None,
            message: "fact channel closed".to_owned(),
        });
        return status_fault(ctx, false);
    }

    let reply = match to_worker.recv() {
        Ok(HostReply::Fact(result)) => result,
        Ok(_) | Err(_) => {
            let mut held = state.borrow_mut();
            let (stem, file) = held.current_target();
            held.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message: "fact channel closed".to_owned(),
            });
            return status_fault(ctx, false);
        }
    };

    {
        let mut held = state.borrow_mut();
        if held.fault.is_some() || record_cap_if_hit(&mut held, heap, interrupted, None) {
            return status_fault(ctx, false);
        }
    }

    let (canonical_fact, value) = match reply {
        Ok(pair) => pair,
        Err(message) => {
            let mut held = state.borrow_mut();
            let (stem, file) = held.current_target();
            held.fault.get_or_insert(ChainError {
                stem,
                file,
                location: None,
                message,
            });
            return status_fault(ctx, true);
        }
    };

    {
        let mut held = state.borrow_mut();
        if !held.facts.contains(&canonical_fact) {
            if !heap.hold(canonical_fact.heap_bytes()) {
                record_cap_if_hit(&mut held, heap, interrupted, None);
                return status_fault(ctx, false);
            }
            held.facts.push(canonical_fact.clone());
        }
    }

    let js_val = match json_value(ctx, Some(&value)).catch(ctx) {
        Ok(js) => js,
        Err(caught) => {
            let mut held = state.borrow_mut();
            if record_cap_if_hit(&mut held, heap, interrupted, None) {
                return status_fault(ctx, false);
            }
            let display = held.display.clone();
            let (stem, file) = held.current_target();
            drop(held);
            let (message, location) = extract_caught(ctx, caught, &display, heap);
            state.borrow_mut().fault.get_or_insert(ChainError {
                stem,
                file,
                location,
                message,
            });
            return status_fault(ctx, false);
        }
    };

    let obj = Object::new(ctx.clone())?;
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

fn install_eval_prelude<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<EvalState>>,
    heap: &Rc<Heap>,
    interrupted: &Rc<Cell<bool>>,
    to_host: &Rc<SyncSender<WorkerMsg>>,
    to_worker: &Rc<Receiver<HostReply>>,
) -> rquickjs::Result<Function<'js>> {
    let host = Object::new(ctx.clone())?;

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
            let mut held = state.borrow_mut();
            if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                return status_simple(&ctx, "fault");
            }
            let Some(entry) = held.entries.get(index).cloned() else {
                let (stem, file) = held.current_target();
                held.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location: None,
                    message: "middleware index out of bounds".to_owned(),
                });
                return status_simple(&ctx, "fault");
            };
            let req_in = if index == 0 {
                held.base.clone()
            } else {
                match held
                    .invocations
                    .last()
                    .and_then(|frame| frame.active_next_req.clone())
                {
                    Some(req) => req,
                    None => {
                        held.fault.get_or_insert(ChainError {
                            stem: Some(entry.stem),
                            file: entry.file,
                            location: None,
                            message: "missing parent request when entering middleware".to_owned(),
                        });
                        return status_simple(&ctx, "fault");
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
                active_next_req: None,
            });
            let obj = Object::new(ctx)?;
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
                {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return status_fault(&ctx, false);
                    }
                    if held.latched.is_some() {
                        return status_simple(&ctx, "latched");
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
                        return status_fault(&ctx, true);
                    }
                }

                let decoded_json = match decode_request_js(&ctx, next_req) {
                    Ok(value) => value,
                    Err(RequestDecodeErr::Invalid(msg)) => {
                        let mut held = state.borrow_mut();
                        if held.fault.is_some()
                            || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                        {
                            return status_fault(&ctx, false);
                        }
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: format!("invalid request passed to `next`: {msg}"),
                        });
                        return status_fault(&ctx, true);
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
                        let mut held = state.borrow_mut();
                        if record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id)) {
                            return status_fault(&ctx, false);
                        }
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location,
                            message: format!("invalid request passed to `next`: {message}"),
                        });
                        return status_fault(&ctx, needs_stack);
                    }
                };

                {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return status_fault(&ctx, false);
                    }
                    if held.latched.is_some() {
                        return status_simple(&ctx, "latched");
                    }
                }

                let decoded: SeatRequest = match deserialize_seat_request(decoded_json) {
                    Ok(req) => normalize_seat_request(req),
                    Err(err) => {
                        let mut held = state.borrow_mut();
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: format!("invalid request passed to `next`: {err}"),
                        });
                        return status_fault(&ctx, true);
                    }
                };

                let clean_json = match serde_json::to_value(&decoded) {
                    Ok(val) => val,
                    Err(err) => {
                        let mut held = state.borrow_mut();
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: format!("failed to serialize request: {err}"),
                        });
                        return status_fault(&ctx, false);
                    }
                };

                let clean_js = match json_value(&ctx, Some(&clean_json)).catch(&ctx) {
                    Ok(js) => js,
                    Err(caught) => {
                        let mut held = state.borrow_mut();
                        if record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id)) {
                            return status_fault(&ctx, false);
                        }
                        let display = held.display.clone();
                        let (stem, file) = held.target_for_invocation(inv_id);
                        drop(held);
                        let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                        state.borrow_mut().fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location,
                            message,
                        });
                        return status_fault(&ctx, false);
                    }
                };

                {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return status_fault(&ctx, false);
                    }
                    if let Some(frame) = held.invocations.last_mut().filter(|f| f.id == inv_id) {
                        frame.active_next_req = Some(decoded);
                    } else {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "middleware invocation stack corrupted".to_owned(),
                        });
                        return status_fault(&ctx, false);
                    }
                }

                let obj = Object::new(ctx)?;
                obj.set("status", "ok")?;
                obj.set("req", clean_js)?;
                Ok(obj)
            },
        )?
    })?;

    host.set("afterNext", {
        let state = Rc::clone(state);
        Function::new(ctx.clone(), move |inv_id: u64| {
            let mut held = state.borrow_mut();
            if let Some(frame) = held.invocations.last_mut().filter(|f| f.id == inv_id) {
                frame.active_next_req = None;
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
                let (plan_json, cloned) = {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return status_simple(&ctx, "fault");
                    }
                    let Some(inner) = held.plans.get(&inner_plan_id) else {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "missing inner plan handle".to_owned(),
                        });
                        return status_simple(&ctx, "fault");
                    };
                    let notes_bytes: usize = inner.notes.iter().map(String::len).sum();
                    if !heap.hold(std::mem::size_of::<StoredPlan>() + notes_bytes) {
                        record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                        return status_simple(&ctx, "fault");
                    }
                    let plan_json =
                        match build_plan_json(&inner.request, &inner.fields, &inner.notes) {
                            Ok(val) => val,
                            Err(err) => {
                                let (stem, file) = held.target_for_invocation(inv_id);
                                held.fault.get_or_insert(ChainError {
                                    stem,
                                    file,
                                    location: None,
                                    message: format!("failed to build plan object: {err}"),
                                });
                                return status_simple(&ctx, "fault");
                            }
                        };
                    (
                        plan_json,
                        StoredPlan {
                            owner_inv_id: inv_id,
                            handle_id: inner.handle_id,
                            request: inner.request.clone(),
                            fields: inner.fields.clone(),
                            notes: inner.notes.clone(),
                        },
                    )
                };

                let plan_js = match json_value(&ctx, Some(&plan_json)).catch(&ctx) {
                    Ok(js) => js,
                    Err(caught) => {
                        let mut held = state.borrow_mut();
                        if record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id)) {
                            return status_simple(&ctx, "fault");
                        }
                        let display = held.display.clone();
                        let (stem, file) = held.target_for_invocation(inv_id);
                        drop(held);
                        let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                        state.borrow_mut().fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location,
                            message,
                        });
                        return status_simple(&ctx, "fault");
                    }
                };

                let new_plan_id = {
                    let mut held = state.borrow_mut();
                    held.next_plan_id += 1;
                    let id = held.next_plan_id;
                    held.plans.insert(id, cloned);
                    id
                };

                let obj = Object::new(ctx)?;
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
            let req = {
                let mut held = state.borrow_mut();
                if held.fault.is_some()
                    || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                {
                    return status_fault(&ctx, false);
                }
                if held.latched.is_some() {
                    return status_simple(&ctx, "latched");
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
                    return status_fault(&ctx, false);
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
                    return status_fault(&ctx, true);
                }
                held.next_calls += 1;
                req
            };

            if to_host
                .send(WorkerMsg::Resolve(Box::new(req.clone())))
                .is_err()
            {
                let mut held = state.borrow_mut();
                let (stem, file) = held.target_for_invocation(inv_id);
                held.fault.get_or_insert(ChainError {
                    stem,
                    file,
                    location: None,
                    message: "resolver channel closed".to_owned(),
                });
                return status_fault(&ctx, false);
            }

            let reply = match to_worker.recv() {
                Ok(reply) => reply,
                Err(_) => {
                    let mut held = state.borrow_mut();
                    let (stem, file) = held.target_for_invocation(inv_id);
                    held.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: "resolver channel closed".to_owned(),
                    });
                    return status_fault(&ctx, false);
                }
            };

            {
                let mut held = state.borrow_mut();
                if held.fault.is_some()
                    || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                {
                    return status_fault(&ctx, false);
                }
            }

            match reply {
                HostReply::Refusal { err_id, message } => {
                    let mut held = state.borrow_mut();
                    let changes = compute_refusal_changes(&held.base, &req, &held.invocations);
                    held.latched = Some(LatchedOutcome::Refusal {
                        err_id,
                        message,
                        request: req,
                        changes,
                    });
                    status_simple(&ctx, "latched")
                }
                HostReply::Plan { handle_id, fields } => {
                    let plan_json = match build_plan_json(&req, &fields, &[]) {
                        Ok(val) => val,
                        Err(err) => {
                            let mut held = state.borrow_mut();
                            let (stem, file) = held.target_for_invocation(inv_id);
                            held.fault.get_or_insert(ChainError {
                                stem,
                                file,
                                location: None,
                                message: format!("failed to build plan object: {err}"),
                            });
                            return status_fault(&ctx, false);
                        }
                    };
                    if !heap.hold(std::mem::size_of::<StoredPlan>()) {
                        let mut held = state.borrow_mut();
                        record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                        return status_fault(&ctx, false);
                    }
                    let plan_js = match json_value(&ctx, Some(&plan_json)).catch(&ctx) {
                        Ok(js) => js,
                        Err(caught) => {
                            let mut held = state.borrow_mut();
                            if record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id)) {
                                return status_fault(&ctx, false);
                            }
                            let display = held.display.clone();
                            let (stem, file) = held.target_for_invocation(inv_id);
                            drop(held);
                            let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                            state.borrow_mut().fault.get_or_insert(ChainError {
                                stem,
                                file,
                                location,
                                message,
                            });
                            return status_fault(&ctx, false);
                        }
                    };
                    let plan_id = {
                        let mut held = state.borrow_mut();
                        held.next_plan_id += 1;
                        let id = held.next_plan_id;
                        held.plans.insert(
                            id,
                            StoredPlan {
                                owner_inv_id: inv_id,
                                handle_id,
                                request: req,
                                fields,
                                notes: Vec::new(),
                            },
                        );
                        id
                    };
                    let obj = Object::new(ctx)?;
                    obj.set("status", "ok")?;
                    obj.set("planId", plan_id)?;
                    obj.set("plan", plan_js)?;
                    Ok(obj)
                }
                HostReply::Fact(_) => {
                    let mut held = state.borrow_mut();
                    let (stem, file) = held.target_for_invocation(inv_id);
                    held.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: "unexpected fact reply for resolver call".to_owned(),
                    });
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

    host.set("addNote", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, inv_id: u64, plan_id: u64, text: String| {
                let (plan_json, updated) = {
                    let mut held = state.borrow_mut();
                    if held.fault.is_some()
                        || record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id))
                    {
                        return status_simple(&ctx, "fault");
                    }
                    let Some(existing) = held.plans.get(&plan_id) else {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "`note` expects a plan returned by `next`".to_owned(),
                        });
                        return status_simple(&ctx, "fault");
                    };
                    if existing.owner_inv_id != inv_id {
                        let (stem, file) = held.target_for_invocation(inv_id);
                        held.fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location: None,
                            message: "`note` cannot annotate a plan from another invocation"
                                .to_owned(),
                        });
                        return status_simple(&ctx, "fault");
                    }
                    let mut notes = existing.notes.clone();
                    notes.push(text);
                    let notes_bytes: usize = notes.iter().map(String::len).sum();
                    if !heap.hold(std::mem::size_of::<StoredPlan>() + notes_bytes) {
                        record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id));
                        return status_simple(&ctx, "fault");
                    }
                    let plan_json =
                        match build_plan_json(&existing.request, &existing.fields, &notes) {
                            Ok(val) => val,
                            Err(err) => {
                                let (stem, file) = held.target_for_invocation(inv_id);
                                held.fault.get_or_insert(ChainError {
                                    stem,
                                    file,
                                    location: None,
                                    message: format!("failed to build plan object: {err}"),
                                });
                                return status_simple(&ctx, "fault");
                            }
                        };
                    (
                        plan_json,
                        StoredPlan {
                            owner_inv_id: inv_id,
                            handle_id: existing.handle_id,
                            request: existing.request.clone(),
                            fields: existing.fields.clone(),
                            notes,
                        },
                    )
                };

                let plan_js = match json_value(&ctx, Some(&plan_json)).catch(&ctx) {
                    Ok(js) => js,
                    Err(caught) => {
                        let mut held = state.borrow_mut();
                        if record_cap_if_hit(&mut held, &heap, &interrupted, Some(inv_id)) {
                            return status_simple(&ctx, "fault");
                        }
                        let display = held.display.clone();
                        let (stem, file) = held.target_for_invocation(inv_id);
                        drop(held);
                        let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                        state.borrow_mut().fault.get_or_insert(ChainError {
                            stem,
                            file,
                            location,
                            message,
                        });
                        return status_simple(&ctx, "fault");
                    }
                };

                let new_plan_id = {
                    let mut held = state.borrow_mut();
                    held.next_plan_id += 1;
                    let id = held.next_plan_id;
                    held.plans.insert(id, updated);
                    id
                };

                let obj = Object::new(ctx)?;
                obj.set("status", "ok")?;
                obj.set("planId", new_plan_id)?;
                obj.set("plan", plan_js)?;
                Ok(obj)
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
            held.logs.push(LogEntry {
                stem: stem.unwrap_or_default(),
                file,
                message: line,
            });
            true
        })?
    })?;

    host.set("beginAttempt", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            let mut held = state.borrow_mut();
            if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                return status_simple(&ctx, "fault");
            }
            if held.latched.is_some() {
                return status_simple(&ctx, "latched");
            }
            let Some(inv_id) = held.invocations.last().map(|frame| frame.id) else {
                return status_simple(&ctx, "no_invocation");
            };
            let obj = Object::new(ctx)?;
            obj.set("status", "ok")?;
            obj.set("invId", inv_id)?;
            Ok(obj)
        })?
    })?;

    host.set("takeLatched", {
        let state = Rc::clone(state);
        let heap = Rc::clone(heap);
        let interrupted = Rc::clone(interrupted);
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            let value_json = {
                let mut held = state.borrow_mut();
                if held.fault.is_some() || record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                    return status_simple(&ctx, "fault");
                }
                let Some(outcome) = held.latched.take() else {
                    let (stem, file) = held.current_target();
                    held.fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location: None,
                        message: "missing latched outcome inside `attempt`".to_owned(),
                    });
                    return status_simple(&ctx, "fault");
                };
                latched_to_js_value(&outcome)
            };
            let js_val = match json_value(&ctx, Some(&value_json)).catch(&ctx) {
                Ok(js) => js,
                Err(caught) => {
                    let mut held = state.borrow_mut();
                    if record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                        return status_simple(&ctx, "fault");
                    }
                    let display = held.display.clone();
                    let (stem, file) = held.current_target();
                    drop(held);
                    let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                    state.borrow_mut().fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location,
                        message,
                    });
                    return status_simple(&ctx, "fault");
                }
            };
            let obj = Object::new(ctx)?;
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
                    return status_simple(&ctx, "fault");
                }
                held.latched
                    .take()
                    .map(|outcome| latched_to_js_value(&outcome))
            };
            let Some(value_json) = maybe_json else {
                return status_simple(&ctx, "ok");
            };
            let js_val = match json_value(&ctx, Some(&value_json)).catch(&ctx) {
                Ok(js) => js,
                Err(caught) => {
                    let mut held = state.borrow_mut();
                    if record_cap_if_hit(&mut held, &heap, &interrupted, None) {
                        return status_simple(&ctx, "fault");
                    }
                    let display = held.display.clone();
                    let (stem, file) = held.current_target();
                    drop(held);
                    let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                    state.borrow_mut().fault.get_or_insert(ChainError {
                        stem,
                        file,
                        location,
                        message,
                    });
                    return status_simple(&ctx, "fault");
                }
            };
            let obj = Object::new(ctx)?;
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

fn run_worker(
    chain: &Chain,
    base: &SeatRequest,
    ctx_value: &Value,
    lazy_props: &'static [&'static str],
    limits: Limits,
    to_host_tx: SyncSender<WorkerMsg>,
    to_worker_rx: Receiver<HostReply>,
) -> Result<JsRunOutcome, ChainError> {
    let deadline = Instant::now() + limits.wall_time;
    let env = build_runtime(limits, deadline).map_err(|msg| fallback_chain_error(chain, msg))?;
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
        deadline,
        declaring: false,
        loading_entry: None,
        next_inv_id: 0,
        next_plan_id: 0,
        next_calls: 0,
        invocations: Vec::new(),
        plans: BTreeMap::new(),
        logs: Vec::new(),
        facts: Vec::new(),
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

        let lazy_props_js = (|| -> rquickjs::Result<Array<'_>> {
            let arr = Array::new(ctx.clone())?;
            for (idx, prop) in lazy_props.iter().enumerate() {
                arr.set(idx, *prop)?;
            }
            Ok(arr)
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

        let result_obj: Object = match run_chain
            .call((middlewares, base_js, ctx_js, lazy_props_js))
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

    if let Some(err) = state.borrow_mut().fault.take() {
        return Err(err);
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
        return Err(err);
    }
    if let Some(err) = pump_err {
        return Err(err);
    }

    let chain_return = chain_return?;
    let mut final_state = state.borrow_mut();
    let logs = std::mem::take(&mut final_state.logs);
    let facts = std::mem::take(&mut final_state.facts);
    match chain_return {
        ChainReturn::Plan(plan_id) => {
            let Some(plan) = final_state.plans.remove(&plan_id) else {
                return Err(fallback_chain_error(
                    chain,
                    "middleware returned a missing plan".to_owned(),
                ));
            };
            Ok(JsRunOutcome::Plan {
                handle_id: plan.handle_id,
                request: plan.request,
                fields: plan.fields,
                notes: plan.notes,
                logs,
                facts,
            })
        }
        ChainReturn::Latched => match final_state.latched.take() {
            Some(LatchedOutcome::Reject {
                stem,
                file,
                reason,
                fixes,
            }) => Ok(JsRunOutcome::Reject(RejectOutcome {
                stem,
                file,
                reason,
                fixes,
                logs,
                facts,
            })),
            Some(LatchedOutcome::Hold {
                stem,
                file,
                reason,
                key,
            }) => Ok(JsRunOutcome::Hold(HoldOutcome {
                stem,
                file,
                reason,
                key,
                logs,
                facts,
            })),
            Some(LatchedOutcome::Refusal {
                err_id,
                request,
                changes,
                ..
            }) => Ok(JsRunOutcome::Refusal {
                err_id,
                request,
                changes,
                logs,
                facts,
            }),
            None => Err(fallback_chain_error(
                chain,
                "middleware ended without a recorded outcome".to_owned(),
            )),
        },
        ChainReturn::Fault => Err(fallback_chain_error(
            chain,
            "middleware evaluation failed".to_owned(),
        )),
    }
}
