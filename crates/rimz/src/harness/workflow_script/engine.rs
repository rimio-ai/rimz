//! The sandboxed QuickJS context one pass runs in, and the pass: the module graph loads and
//! evaluates, the entry file's default export runs until nothing more can run, then each line of
//! the log settles its call's promise and the pass runs again.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use rquickjs::context::{EvalOptions, intrinsic};
use rquickjs::function::Opt;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::{Declarations, Exports, ModuleDef};
use rquickjs::promise::PromiseState;
use rquickjs::{
    Array, CatchResultExt as _, CaughtError, Context, Ctx, Exception, Function, IntoJs as _,
    Module, Object, Persistent, Promise, Runtime, String as JsString, Value as JsValue,
};
use serde_json::Value;

use super::heap::{Capped, Heap};
use super::load::Meta;
use super::{
    Call, Called, Calling, Caps, End, Log, Mark, Outcome, Pass, Progress, Reader, Replay,
    pass_failure,
};
use crate::harness::block::{
    Agent, Block, BlockName, Caller, Cause, Failure, Now, Schedule, Shell, Sleep, Team, Watch,
    Workflow, WorkflowTarget, digest, ms, parse, reads,
};

const PRELUDE: &str = include_str!("prelude.js");

/// The name the prelude's own frames carry, apart from the script's.
const PRELUDE_NAME: &str = "<rimz>";

/// How many `workflow` calls deep a call may run, the outermost one counted.
const DEPTH: usize = 8;

/// The per-body names bound in every module of a body via its engine-made bindings module.
const PER_BODY: &[&str] = &[
    "agent", "team", "shell", "watch", "workflow", "schedule", "now", "sleep", "cases", "poll",
    "check", "file", "brief", "phase", "args",
];

/// Internal specifier for a body's engine-made bindings module.
const BODY_SPEC: &str = "\u{1f}rimz:body";

/// Prefix for a body's engine-made bindings module key, disjoint from real module keys (`#<id>/`).
const BINDINGS_KEY_PREFIX: &str = "\u{1f}rimz:bindings:";

/// Sentinel thrown by the resolver when the syntax probe reaches module resolution.
const PROBE_STOP: &str = "\u{1f}rimz:probe-stop";

const NO_DEFAULT: &str = "a workflow script exports its flow as its default export: `export default async function () { ... }`";
pub(super) const NOT_FUNCTION: &str = "a workflow script's default export must be a function: `export default async function () { ... }`";
const DYNAMIC_IMPORT: &str = "a workflow script imports helper files with the static `import` statement, not dynamic `import()`";

type Settlers = (Persistent<Function<'static>>, Persistent<Function<'static>>);
type BodyExports<'js> = RefCell<BTreeMap<String, Object<'js>>>;

/// What the block functions and the rejection tracker share with the pass. None of it is in the
/// engine's heap, so the allocator never counts it: a field that keeps a copy of what the script
/// passed charges the copy's bytes through `Heap::hold`, as `mark` and `keep` do.
#[derive(Default)]
struct State {
    calls: Vec<Call>,
    /// The calls no line has answered yet, with their promise's settle functions.
    open: BTreeMap<u64, Settlers>,
    /// The calls taken out of `open` when a `workflow` call they ran under settled: a line for
    /// one is the run's, answered before the pass saw the call settle, and settles nothing.
    dropped: BTreeSet<u64>,
    /// Open call numbers moved out of `open` by each closing `workflow` call (when its body
    /// settled or a recorded failure line answered it); kept off the pass's heap charge, like
    /// `called`.
    dropped_by: BTreeMap<u64, BTreeSet<u64>>,
    /// A recorded log's block and digest per call number.
    expected: BTreeMap<u64, (BlockName, String)>,
    /// [`Pass::open`], by call number.
    recorded_open: BTreeMap<u64, (BlockName, String)>,
    /// The first failure of the pass itself: a call that differs from the log, or the call past
    /// the step cap.
    halt: Option<Failure>,
    /// Rejected promises nothing handles yet, with their reasons, in the order they were rejected.
    unhandled: Vec<(Persistent<JsValue<'static>>, Persistent<JsValue<'static>>)>,
    /// Prelude helpers: failure error maker, per-body `cases`, `poll`, `brief`, and `check`
    /// makers, promise link, default-export runners.
    fail: Option<Persistent<Function<'static>>>,
    cases_of: Option<Persistent<Function<'static>>>,
    poll_of: Option<Persistent<Function<'static>>>,
    brief_of: Option<Persistent<Function<'static>>>,
    check_of: Option<Persistent<Function<'static>>>,
    link: Option<Persistent<Function<'static>>>,
    invoke: Option<Persistent<Function<'static>>>,
    after_eval: Option<Persistent<Function<'static>>>,
    /// The title of each body's last `phase`, the run's own script's under none: one allocation
    /// that its mark and every call made under it share, so the mark's charge against the heap's
    /// cap covers them all.
    phases: BTreeMap<Option<u64>, Arc<str>>,
    marks: Vec<Mark>,
    /// How many of the log's lines the pass has handed back, and how many the run's last pass
    /// covered.
    used: usize,
    covered: Option<usize>,
    steps: Option<u64>,
    reader: Option<Rc<Reader>>,
    /// Per-pass module table shared with the QuickJS resolver and loader.
    modules: Rc<RefCell<Modules>>,
    /// Settled outcomes of `workflow` calls whose bodies finished during this pass, serialized at
    /// settle in settlement order; kept off the pass's heap charge so display bookkeeping never
    /// fails a run.
    called: Vec<(u64, End)>,
}

struct BodyMeta {
    dir: Option<PathBuf>,
    root: Option<PathBuf>,
    entry_rel: String,
    label: Option<String>,
}

#[derive(Default)]
struct Modules {
    bodies: BTreeMap<u64, BodyMeta>,
    /// Maps each QuickJS module key (`#<body_id>/<rel>`) to `(display_name, is_entry)`.
    display: BTreeMap<String, (String, bool)>,
    /// Canonical filesystem path of each resolved helper module key.
    files: BTreeMap<String, PathBuf>,
    /// True only while declaring a static module graph; false during runtime execution so dynamic
    /// `import()` is always distinguished and refused.
    declaring: bool,
    /// True only while running the parse-only redeclaration probe.
    probing: bool,
    /// First formatted load error produced by the resolver or loader in the current declare.
    load_error: Option<String>,
}

struct BodyModule;

impl ModuleDef for BodyModule {
    fn declare<'js>(decl: &Declarations<'js>) -> rquickjs::Result<()> {
        for name in PER_BODY {
            decl.declare(*name)?;
        }
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> rquickjs::Result<()> {
        let key: String = exports.module().name()?;
        let bindings = {
            let table = ctx
                .userdata::<BodyExports<'js>>()
                .ok_or(rquickjs::Error::Unknown)?;
            table
                .borrow_mut()
                .remove(&key)
                .ok_or(rquickjs::Error::Unknown)?
        };
        for name in PER_BODY {
            let value: JsValue<'js> = bindings.get(*name)?;
            exports.export(*name, value)?;
        }
        Ok(())
    }
}

struct ScriptResolver {
    modules: Rc<RefCell<Modules>>,
}

struct ScriptLoader {
    modules: Rc<RefCell<Modules>>,
    heap: Rc<Heap>,
}

pub(in crate::harness) enum ResolveErr {
    Leaves,
    NotFile,
}

impl Resolver for ScriptResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let (probing, declaring) = {
            let modules = self.modules.borrow();
            (modules.probing, modules.declaring)
        };
        if probing {
            return Err(Exception::throw_message(ctx, PROBE_STOP));
        }
        if !declaring {
            return Err(Exception::throw_message(ctx, DYNAMIC_IMPORT));
        }
        let Some((body_id, importing_rel)) = parse_key(base) else {
            return Err(Exception::throw_message(ctx, DYNAMIC_IMPORT));
        };
        if name == BODY_SPEC && attributes.is_none() {
            return Ok(bindings_key(body_id));
        }
        let mut modules = self.modules.borrow_mut();
        let (importer, dir, cached_root, label) = {
            let Some(body) = modules.bodies.get(&body_id) else {
                return Err(rquickjs::Error::Unknown);
            };
            let importer = if importing_rel == body.entry_rel {
                None
            } else {
                Some(
                    modules
                        .display
                        .get(base)
                        .map(|(display, _)| display.clone())
                        .unwrap_or_else(|| importing_rel.to_owned()),
                )
            };
            (
                importer,
                body.dir.clone(),
                body.root.clone(),
                body.label.clone(),
            )
        };
        let fail = |modules: &mut Modules, detail: String| -> rquickjs::Result<String> {
            let reason = match &importer {
                Some(importer) => format!("{importer}: cannot import '{name}': {detail}"),
                None => format!("cannot import '{name}': {detail}"),
            };
            modules.load_error.get_or_insert_with(|| reason.clone());
            Err(Exception::throw_message(ctx, &reason))
        };
        if attributes.is_some() {
            return fail(
                &mut modules,
                "import attributes are not supported".to_owned(),
            );
        }
        let Some(dir) = dir else {
            return fail(
                &mut modules,
                "a workflow that is one file has no directory to import from".to_owned(),
            );
        };
        if !name.starts_with("./") && !name.starts_with("../") {
            return fail(
                &mut modules,
                "imports must use a relative path starting with `./` or `../`".to_owned(),
            );
        }
        let resolved_rel = match resolve_relative(importing_rel, name) {
            Ok(rel) => rel,
            Err(ResolveErr::Leaves) => {
                return fail(
                    &mut modules,
                    "path leaves the workflow's directory".to_owned(),
                );
            }
            Err(ResolveErr::NotFile) => {
                return fail(&mut modules, "path is not a file".to_owned());
            }
        };
        let root = match cached_root {
            Some(root) => root,
            None => match dir.canonicalize() {
                Ok(root) => {
                    if let Some(body) = modules.bodies.get_mut(&body_id) {
                        body.root = Some(root.clone());
                    }
                    root
                }
                Err(error) => {
                    return fail(&mut modules, error.to_string());
                }
            },
        };
        let full = match root.join(&resolved_rel).canonicalize() {
            Ok(full) => full,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return fail(&mut modules, "file does not exist".to_owned());
            }
            Err(error) => {
                return fail(&mut modules, error.to_string());
            }
        };
        if !full.starts_with(&root) {
            return fail(
                &mut modules,
                "path leaves the workflow's directory".to_owned(),
            );
        }
        match std::fs::metadata(&full) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                return fail(&mut modules, "path is a directory, not a file".to_owned());
            }
            Err(error) => {
                return fail(&mut modules, error.to_string());
            }
        }
        let target_key = module_key(body_id, &resolved_rel);
        let display = match &label {
            Some(label) => format!("{label}/{resolved_rel}"),
            None => resolved_rel,
        };
        modules
            .display
            .entry(target_key.clone())
            .or_insert_with(|| (display, false));
        modules.files.insert(target_key.clone(), full);
        Ok(target_key)
    }
}

impl Loader for ScriptLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        if name.starts_with(BINDINGS_KEY_PREFIX) {
            return Module::declare_def::<BodyModule, _>(ctx.clone(), name);
        }
        let (full, display_name, is_entry) = {
            let modules = self.modules.borrow();
            let Some(full) = modules.files.get(name).cloned() else {
                return Err(rquickjs::Error::Unknown);
            };
            let (display_name, is_entry) = modules
                .display
                .get(name)
                .cloned()
                .unwrap_or_else(|| (name.to_owned(), false));
            (full, display_name, is_entry)
        };
        let mut handle = match std::fs::File::open(&full) {
            Ok(handle) => handle,
            Err(error) => {
                let reason = format!("{display_name}: {error}");
                self.modules
                    .borrow_mut()
                    .load_error
                    .get_or_insert_with(|| reason.clone());
                return Err(Exception::throw_message(ctx, &reason));
            }
        };
        let len = match handle.metadata() {
            Ok(meta) => usize::try_from(meta.len()).unwrap_or(usize::MAX),
            Err(error) => {
                let reason = format!("{display_name}: {error}");
                self.modules
                    .borrow_mut()
                    .load_error
                    .get_or_insert_with(|| reason.clone());
                return Err(Exception::throw_message(ctx, &reason));
            }
        };
        if !self.heap.hold(len) {
            return Err(rquickjs::Error::Allocation);
        }
        let mut source = String::new();
        if let Err(error) = handle.read_to_string(&mut source) {
            let reason = format!("{display_name}: {error}");
            self.modules
                .borrow_mut()
                .load_error
                .get_or_insert_with(|| reason.clone());
            return Err(Exception::throw_message(ctx, &reason));
        }
        if source.len() > len && !self.heap.hold(source.len() - len) {
            return Err(rquickjs::Error::Allocation);
        }
        match declare_module(
            ctx,
            &self.modules,
            &self.heap,
            name,
            &display_name,
            is_entry,
            &source,
        ) {
            Ok(module) => Ok(module),
            Err(DeclareErr::Cap) => Err(rquickjs::Error::Allocation),
            Err(DeclareErr::Load(reason)) => {
                self.modules
                    .borrow_mut()
                    .load_error
                    .get_or_insert_with(|| reason.clone());
                Err(Exception::throw_message(ctx, &reason))
            }
        }
    }
}

impl State {
    /// Keep `progress` as a mark of the pass. The pass keeps it outside the engine's heap, so its
    /// bytes count against the heap's cap.
    fn mark(&mut self, heap: &Heap, progress: Progress) -> rquickjs::Result<()> {
        let text: &str = match &progress {
            Progress::Phase(title) => title,
            Progress::Log(line) => line,
        };
        if !heap.hold(std::mem::size_of::<Mark>() + text.len()) {
            return Err(rquickjs::Error::Allocation);
        }
        self.marks.push(Mark {
            after: self.calls.len() as u64,
            replayed: self.covered.is_some_and(|covered| self.used <= covered),
            progress,
        });
        Ok(())
    }

    /// Keep `call` as a call of the pass. The pass keeps it outside the engine's heap, so its
    /// bytes, its object's included, count against the heap's cap.
    fn keep(&mut self, heap: &Heap, call: Call) -> rquickjs::Result<()> {
        let bytes = std::mem::size_of::<Call>() + json_bytes(&call.object) + call.digest.len();
        if !heap.hold(bytes) {
            return Err(rquickjs::Error::Allocation);
        }
        self.calls.push(call);
        Ok(())
    }

    /// Whether call `number` is a `workflow` call, which no line but its failure answers.
    fn is_workflow(&self, number: u64) -> bool {
        self.call(number)
            .is_some_and(|call| call.block == BlockName::Workflow)
    }

    fn call(&self, number: u64) -> Option<&Call> {
        let index = usize::try_from(number.checked_sub(1)?).ok()?;
        self.calls.get(index)
    }

    /// Take every call open under `workflow` call `number`, at any depth, out of the open calls
    /// into the dropped ones, so none is ever settled, and record the moved call numbers under
    /// `number`.
    fn drop_under(&mut self, number: u64) {
        let mut under = BTreeSet::from([number]);
        let mut moved = BTreeSet::new();
        let after = usize::try_from(number).unwrap_or(usize::MAX);
        for call in self.calls.iter().skip(after) {
            if call.parent.is_some_and(|parent| under.contains(&parent)) {
                under.insert(call.number);
                if self.open.remove(&call.number).is_some() {
                    self.dropped.insert(call.number);
                    moved.insert(call.number);
                }
            }
        }
        if !moved.is_empty() {
            self.dropped_by.insert(number, moved);
        }
    }

    fn track<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        promise: JsValue<'js>,
        reason: JsValue<'js>,
        handled: bool,
    ) {
        if !handled {
            let entry = (
                Persistent::save(ctx, promise),
                Persistent::save(ctx, reason),
            );
            self.unhandled.push(entry);
            return;
        }
        self.unhandled.retain(|(tracked, _)| {
            tracked
                .clone()
                .restore(ctx)
                .is_ok_and(|tracked| tracked != promise)
        });
    }
}

pub(super) fn run(pass: &Pass<'_>, meta: Meta) -> Result<Replay, String> {
    let failed = |error: rquickjs::Error| format!("the script engine did not start: {error}");
    let heap = Heap::new();
    let runtime = Runtime::new_with_alloc(Capped(Rc::clone(&heap))).map_err(failed)?;
    let context = Context::builder()
        .with::<(
            intrinsic::Date,
            intrinsic::Eval,
            intrinsic::RegExpCompiler,
            intrinsic::RegExp,
            intrinsic::Json,
            intrinsic::Proxy,
            intrinsic::MapSet,
            intrinsic::Promise,
        )>()
        .build(&runtime)
        .map_err(failed)?;
    let modules = Rc::new(RefCell::new(Modules::default()));
    runtime.set_loader(
        ScriptResolver {
            modules: Rc::clone(&modules),
        },
        ScriptLoader {
            modules: Rc::clone(&modules),
            heap: Rc::clone(&heap),
        },
    );
    heap.cap(pass.caps.memory);
    let interrupted = Rc::new(Cell::new(false));
    let deadline = Instant::now() + pass.caps.time;
    let flag = Rc::clone(&interrupted);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let over = Instant::now() >= deadline;
        flag.set(flag.get() || over);
        over
    })));
    let mut state = State {
        recorded_open: pass.open.cloned().unwrap_or_default(),
        covered: pass.covered,
        steps: pass.steps,
        reader: pass.reader.clone(),
        modules: Rc::clone(&modules),
        ..State::default()
    };
    if let Log::Recorded(lines) = pass.log {
        for line in lines {
            let twice = state
                .expected
                .insert(line.number, (line.block, line.digest.clone()))
                .is_some();
            if twice && state.halt.is_none() {
                let reason = format!("the log answers call {} twice", line.number);
                state.halt = Some(pass_failure(Cause::Replay, reason, Some(line.number)));
            }
        }
    }
    let state = Rc::new(RefCell::new(state));
    let tracker = Rc::clone(&state);
    runtime.set_host_promise_rejection_tracker(Some(Box::new(
        move |ctx, promise, reason, handled| {
            tracker.borrow_mut().track(&ctx, promise, reason, handled);
        },
    )));
    let engine = Engine {
        context: &context,
        runtime: &runtime,
        state: &state,
        modules: &modules,
        interrupted: &interrupted,
        heap: &heap,
        caps: pass.caps,
    };
    let replayed = engine.replay(pass);
    // Every engine value the state or userdata holds must go before the context does.
    context.with(|ctx| {
        let _ = ctx.remove_userdata::<BodyExports<'_>>();
    });
    let (calls, marks, used, open, called, dropped, held) = {
        let mut state = state.borrow_mut();
        state.reader = None;
        let open = state.open.keys().copied().collect::<Vec<_>>();
        let held = (
            std::mem::take(&mut state.unhandled),
            std::mem::take(&mut state.open),
            (
                state.fail.take(),
                state.cases_of.take(),
                state.poll_of.take(),
                state.brief_of.take(),
                state.check_of.take(),
                state.link.take(),
                state.invoke.take(),
                state.after_eval.take(),
            ),
        );
        (
            std::mem::take(&mut state.calls),
            std::mem::take(&mut state.marks),
            state.used,
            open,
            std::mem::take(&mut state.called),
            std::mem::take(&mut state.dropped_by),
            held,
        )
    };
    drop(held);
    let end = replayed?;
    Ok(Replay {
        meta,
        calls,
        open,
        used,
        marks,
        called,
        dropped,
        end,
    })
}

struct Engine<'a> {
    context: &'a Context,
    runtime: &'a Runtime,
    state: &'a Rc<RefCell<State>>,
    modules: &'a Rc<RefCell<Modules>>,
    interrupted: &'a Cell<bool>,
    heap: &'a Rc<Heap>,
    caps: Caps,
}

impl Engine<'_> {
    fn replay(&self, pass: &Pass<'_>) -> Result<End, String> {
        let body = match self.start(pass)? {
            Ok(body) => body,
            Err(end) => return Ok(end),
        };
        if let Some(end) = self.pump() {
            return Ok(end);
        }
        let lines: Vec<(u64, &Outcome)> = match pass.log {
            Log::Recorded(lines) => lines
                .iter()
                .map(|line| (line.number, &line.outcome))
                .collect(),
            Log::Answers(answers) => (1..).zip(answers).collect(),
        };
        let recorded = matches!(pass.log, Log::Recorded(_));
        for (number, outcome) in lines {
            if self.settled(&body) || self.state.borrow().halt.is_some() {
                break;
            }
            let taken = {
                let mut state = self.state.borrow_mut();
                let dropped = state.dropped.remove(&number);
                let block = state.call(number).map(|call| call.block);
                match (state.open.remove(&number), block) {
                    (settlers, Some(BlockName::Workflow))
                        if (settlers.is_some() || dropped)
                            && matches!(outcome, Outcome::Result(_)) =>
                    {
                        let reason = format!(
                            "the log answers call {number}, a workflow, with a result: a workflow's body gives its result"
                        );
                        state.halt = Some(pass_failure(Cause::Replay, reason, Some(number)));
                        None
                    }
                    // Its call was made as the line's block and digest, or the pass halted there.
                    _ if dropped => {
                        state.used += 1;
                        continue;
                    }
                    (Some(settlers), Some(block)) => {
                        if block == BlockName::Workflow {
                            state.drop_under(number);
                        }
                        Some((settlers, block))
                    }
                    // A recorded line answers a call the run made, so one the replay has not
                    // made is a script that differs; an answers file just runs out of calls.
                    _ if !recorded && state.open.is_empty() => None,
                    (_, made) => {
                        let reason = match made {
                            Some(BlockName::Workflow) => format!(
                                "the log answers call {number}, a workflow whose body has ended"
                            ),
                            Some(_) => format!("the log answers call {number} twice"),
                            None => format!(
                                "the log answers call {number}, which the script has not made"
                            ),
                        };
                        state.halt = Some(pass_failure(Cause::Replay, reason, Some(number)));
                        None
                    }
                }
            };
            let Some((settlers, block)) = taken else {
                break;
            };
            self.state.borrow_mut().used += 1;
            if let Some(end) = self
                .settle(number, block, outcome, settlers)
                .or_else(|| self.pump())
            {
                return Ok(end);
            }
        }
        Ok(self.end(body))
    }

    /// Build the true globals, run the prelude, load the root module graph, and call its default
    /// export: the body's promise, or how the pass ended before it had one. An error is a script
    /// that does not load.
    fn start(&self, pass: &Pass<'_>) -> Result<Result<Persistent<Promise<'static>>, End>, String> {
        self.context.with(|ctx| {
            if let Err(error) = install(&ctx, self.state, self.heap).catch(&ctx) {
                return Ok(Err(self.caught(&ctx, error)));
            }
            match start_body(
                &ctx,
                self.state,
                self.modules,
                self.heap,
                BodyStart {
                    body_id: 0,
                    parent: None,
                    name: pass.name,
                    label: None,
                    text: pass.text,
                    dir: pass.dir.map(Path::to_path_buf),
                    args: pass.args,
                },
            ) {
                Ok(promise) => Ok(Ok(Persistent::save(&ctx, promise))),
                Err(StartErr::Load(reason)) => Err(reason),
                Err(StartErr::Cap) => Ok(Err(self
                    .cap()
                    .unwrap_or_else(|| pass_failure_end("the script engine ran out of memory")))),
                Err(StartErr::Js(error)) => Ok(Err(self.caught(&ctx, error))),
            }
        })
    }

    /// Run every job the engine has queued, or say how the pass ended in one.
    fn pump(&self) -> Option<End> {
        loop {
            match self.runtime.execute_pending_job() {
                Ok(true) => {}
                Ok(false) => return None,
                Err(job) => {
                    return Some(job.0.with(|ctx| {
                        let thrown = ctx.catch();
                        self.thrown(&ctx, thrown)
                    }));
                }
            }
        }
    }

    fn settled(&self, body: &Persistent<Promise<'static>>) -> bool {
        self.context.with(|ctx| {
            body.clone()
                .restore(&ctx)
                .map_or(true, |body| body.state() != PromiseState::Pending)
        })
    }

    /// Hand `outcome` back to call `number`, filling a failure's block and step, or say how the
    /// pass ended in doing so.
    fn settle(
        &self,
        number: u64,
        block: BlockName,
        outcome: &Outcome,
        (resolve, reject): Settlers,
    ) -> Option<End> {
        self.context.with(|ctx| {
            let settled = match outcome {
                Outcome::Result(value) => resolve.restore(&ctx).and_then(|resolve| {
                    resolve.call::<_, ()>((ctx.json_parse(value.to_string())?,))
                }),
                Outcome::Failure(failure) => {
                    let failure = Failure {
                        block: Some(block),
                        step: Some(number),
                        ..failure.clone()
                    };
                    reject.restore(&ctx).and_then(|reject| {
                        reject.call::<_, ()>((failure_error(&ctx, self.state, &failure)?,))
                    })
                }
            };
            settled
                .catch(&ctx)
                .err()
                .map(|error| self.caught(&ctx, error))
        })
    }

    /// How the pass ended, a cap first: a script that caught the cap's error still passed it.
    fn end(&self, body: Persistent<Promise<'static>>) -> End {
        let end = self.body_end(body);
        self.cap().unwrap_or(end)
    }

    fn body_end(&self, body: Persistent<Promise<'static>>) -> End {
        if let Some(failure) = self.state.borrow_mut().halt.take() {
            return End::Failed(failure);
        }
        self.context.with(|ctx| {
            let body = match body.restore(&ctx) {
                Ok(body) => body,
                Err(error) => return self.caught(&ctx, CaughtError::Error(error)),
            };
            match body.state() {
                PromiseState::Resolved => {
                    if let Some(end) = self.unhandled(&ctx) {
                        return end;
                    }
                    let returned = body
                        .result::<JsValue>()
                        .unwrap_or_else(|| Ok(JsValue::new_undefined(ctx.clone())));
                    match returned.catch(&ctx).map(|value| json_of(&ctx, value)) {
                        Ok(Ok(value)) => End::Returned(value),
                        Ok(Err(reason)) => End::Threw(reason),
                        Err(error) => self.caught(&ctx, error),
                    }
                }
                PromiseState::Rejected => {
                    match body.result::<JsValue>().map(|result| result.catch(&ctx)) {
                        Some(Err(error)) => self.caught(&ctx, error),
                        Some(Ok(value)) => self.thrown(&ctx, value),
                        None => self.caught(&ctx, CaughtError::Error(rquickjs::Error::Unknown)),
                    }
                }
                PromiseState::Pending if self.waits_on_a_step() => End::Pending,
                PromiseState::Pending => self.unhandled(&ctx).unwrap_or_else(|| {
                    let reason = "the script awaits something no call will settle".to_owned();
                    End::Failed(pass_failure(Cause::Stuck, reason, None))
                }),
            }
        })
    }

    /// Whether a call other than a `workflow` call is open: one a line may still answer.
    fn waits_on_a_step(&self) -> bool {
        let state = self.state.borrow();
        state.open.keys().any(|number| !state.is_workflow(*number))
    }

    /// How the run ends for the first rejection nothing handled: a failed call never awaited.
    fn unhandled<'js>(&self, ctx: &Ctx<'js>) -> Option<End> {
        let reason = self
            .state
            .borrow()
            .unhandled
            .first()
            .map(|(_, reason)| reason.clone())?;
        let reason = reason.restore(ctx).ok()?;
        Some(self.thrown(ctx, reason))
    }

    fn caught<'js>(&self, ctx: &Ctx<'js>, error: CaughtError<'js>) -> End {
        match error {
            CaughtError::Exception(error) => self.thrown(ctx, error.into_value()),
            CaughtError::Value(value) => self.thrown(ctx, value),
            CaughtError::Error(error) => self
                .cap()
                .unwrap_or_else(|| pass_failure_end(&format!("the script engine failed: {error}"))),
        }
    }

    /// The cap this pass passed, if any: the interrupt handler's deadline, or an allocation the
    /// heap refused, whatever the script caught after.
    fn cap(&self) -> Option<End> {
        let reason = if self.interrupted.get() {
            format!(
                "the script ran past the {}s time cap of one pass",
                self.caps.time.as_secs_f64()
            )
        } else if self.heap.refused() {
            format!(
                "the script passed the {} MiB memory cap of one pass",
                self.caps.memory >> 20
            )
        } else {
            return None;
        };
        Some(End::Failed(pass_failure(Cause::Invalid, reason, None)))
    }

    /// How the run ends for a thrown value: a cap, a call's failure, or the script's own error.
    fn thrown<'js>(&self, ctx: &Ctx<'js>, value: JsValue<'js>) -> End {
        let end = self.thrown_end(ctx, value);
        self.cap().unwrap_or(end)
    }

    fn thrown_end<'js>(&self, ctx: &Ctx<'js>, value: JsValue<'js>) -> End {
        thrown_end_for(ctx, self.state, value)
    }
}

/// Read a thrown script value as a block `Failure` (own enumerable JSON fields with a `block`
/// that parse as `Failure`), or `None` when the engine would treat it as a plain throw.
fn thrown_failure<'js>(ctx: &Ctx<'js>, value: JsValue<'js>) -> Option<Failure> {
    let Ok(Value::Object(fields)) = json_of(ctx, value) else {
        return None;
    };
    if !fields.contains_key("block") {
        return None;
    }
    serde_json::from_value::<Failure>(Value::Object(fields)).ok()
}

fn thrown_end_for<'js>(ctx: &Ctx<'js>, state: &RefCell<State>, value: JsValue<'js>) -> End {
    let error = value
        .as_object()
        .and_then(|object| Exception::from_object(object.clone()));
    if let Some(mut failure) = thrown_failure(ctx, value.clone()) {
        let calls = state.borrow().calls.len() as u64;
        if failure.step.is_some_and(|step| step == 0 || step > calls) {
            failure.step = None;
        }
        return End::Failed(failure);
    }
    End::Threw(match error {
        Some(error) => describe_for(state, &error),
        None => value
            .get::<rquickjs::convert::Coerced<String>>()
            .catch(ctx)
            .map_or_else(|_| "a value that is not text".to_owned(), |text| text.0),
    })
}

/// An error's message and the script or helper line it was thrown at.
fn describe_for(state: &RefCell<State>, error: &Exception<'_>) -> String {
    let name = error
        .get::<_, String>("name")
        .catch(error.ctx())
        .unwrap_or_default();
    let message = error.message().unwrap_or_default();
    let text = if name.is_empty() || name == "Error" {
        message
    } else {
        format!("{name}: {message}")
    };
    // A script's own `stack` getter may call a block function, which borrows the state.
    let stack = error.stack();
    let state = state.borrow();
    let modules = state.modules.borrow();
    let names = modules
        .display
        .iter()
        .map(|(key, (display, _))| (key.as_str(), display.as_str()));
    match stack.and_then(|stack| first_frame(&stack, names)) {
        Some((display, line)) => format!("{text} ({display}:{line})"),
        None => text,
    }
}

fn pass_failure_end(reason: &str) -> End {
    End::Failed(pass_failure(Cause::Invalid, reason.to_owned(), None))
}

fn options(name: &str) -> EvalOptions {
    let mut options = EvalOptions::default();
    options.global = true;
    options.strict = true;
    options.filename = Some(name.to_owned());
    options
}

struct BodyStart<'a> {
    body_id: u64,
    parent: Option<u64>,
    name: &'a str,
    label: Option<&'a str>,
    text: &'a str,
    dir: Option<PathBuf>,
    args: Option<&'a Value>,
}

enum StartErr<'js> {
    Load(String),
    Cap,
    Js(CaughtError<'js>),
}

enum DeclareErr {
    Load(String),
    Cap,
}

/// Declare, link, evaluate, and invoke the default export of one body (root or called), using the
/// same engine-made bindings module mechanism for both.
fn start_body<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    modules: &Rc<RefCell<Modules>>,
    heap: &Rc<Heap>,
    start: BodyStart<'_>,
) -> Result<Promise<'js>, StartErr<'js>> {
    let entry_rel = if start.dir.is_some() {
        "workflow.js".to_owned()
    } else {
        start.name.to_owned()
    };
    let entry_key = module_key(start.body_id, &entry_rel);
    let bkey = bindings_key(start.body_id);
    {
        let mut table = modules.borrow_mut();
        table.bodies.insert(
            start.body_id,
            BodyMeta {
                dir: start.dir.clone(),
                root: None,
                entry_rel,
                label: start.label.map(str::to_owned),
            },
        );
        table
            .display
            .insert(entry_key.clone(), (start.name.to_owned(), true));
        table.load_error = None;
    }
    let bindings = body_bindings(ctx, state, heap, start.parent, start.dir, start.args)
        .catch(ctx)
        .map_err(|error| {
            if heap.refused() {
                StartErr::Cap
            } else {
                StartErr::Js(error)
            }
        })?;
    {
        let table = ctx
            .userdata::<BodyExports<'js>>()
            .ok_or(StartErr::Js(CaughtError::Error(rquickjs::Error::Unknown)))?;
        table.borrow_mut().insert(bkey.clone(), bindings);
    }

    let declared = {
        let _guard = DeclaringGuard::enter(modules);
        declare_module(ctx, modules, heap, &entry_key, start.name, true, start.text)
    };
    let declared = match declared {
        Ok(module) => module,
        Err(DeclareErr::Cap) => {
            remove_body_exports(ctx, &bkey);
            return Err(StartErr::Cap);
        }
        Err(DeclareErr::Load(reason)) => {
            remove_body_exports(ctx, &bkey);
            return Err(StartErr::Load(reason));
        }
    };

    let (evaluated, eval_promise) = match declared.eval().catch(ctx) {
        Ok(pair) => pair,
        Err(error) => {
            remove_body_exports(ctx, &bkey);
            if heap.refused() {
                return Err(StartErr::Cap);
            }
            return match error {
                CaughtError::Exception(error) => {
                    let message = error.message().unwrap_or_default();
                    Err(StartErr::Load(rewrite_module_keys(modules, &message)))
                }
                other => Err(StartErr::Js(other)),
            };
        }
    };

    let ns = evaluated.namespace().catch(ctx).map_err(StartErr::Js)?;
    if !ns
        .contains_key("default")
        .catch(ctx)
        .map_err(StartErr::Js)?
    {
        return Err(StartErr::Load(NO_DEFAULT.to_owned()));
    }
    // A default export a throw or a top-level `await` came before is still uninitialized, and
    // reading it throws: that one is judged when the evaluation settles.
    match ns.get::<_, JsValue<'js>>("default").catch(ctx) {
        Ok(default) if !default.is_function() => {
            return Err(StartErr::Load(NOT_FUNCTION.to_owned()));
        }
        Err(_) if heap.refused() => return Err(StartErr::Cap),
        Ok(_) | Err(_) => {}
    }

    match eval_promise.state() {
        PromiseState::Rejected => Ok(eval_promise),
        PromiseState::Resolved => {
            let default: JsValue<'js> = ns.get("default").catch(ctx).map_err(StartErr::Js)?;
            let Some(func) = default.into_function() else {
                return Err(StartErr::Load(NOT_FUNCTION.to_owned()));
            };
            let invoke = state
                .borrow()
                .invoke
                .clone()
                .ok_or(StartErr::Js(CaughtError::Error(rquickjs::Error::Unknown)))?;
            invoke
                .restore(ctx)
                .and_then(|invoke| invoke.call::<_, Promise<'js>>((func,)))
                .catch(ctx)
                .map_err(|error| {
                    if heap.refused() {
                        StartErr::Cap
                    } else {
                        StartErr::Js(error)
                    }
                })
        }
        PromiseState::Pending => {
            let get_default = Function::new(ctx.clone(), move || ns.get::<_, JsValue>("default"))
                .catch(ctx)
                .map_err(StartErr::Js)?;
            let after_eval = state
                .borrow()
                .after_eval
                .clone()
                .ok_or(StartErr::Js(CaughtError::Error(rquickjs::Error::Unknown)))?;
            after_eval
                .restore(ctx)
                .and_then(|after_eval| {
                    after_eval.call::<_, Promise<'js>>((eval_promise, get_default, NOT_FUNCTION))
                })
                .catch(ctx)
                .map_err(|error| {
                    if heap.refused() {
                        StartErr::Cap
                    } else {
                        StartErr::Js(error)
                    }
                })
        }
    }
}

fn remove_body_exports<'js>(ctx: &Ctx<'js>, bkey: &str) {
    if let Some(table) = ctx.userdata::<BodyExports<'js>>() {
        table.borrow_mut().remove(bkey);
    }
}

struct DeclaringGuard<'a> {
    modules: &'a RefCell<Modules>,
    prev: bool,
}

impl<'a> DeclaringGuard<'a> {
    fn enter(modules: &'a RefCell<Modules>) -> Self {
        let mut table = modules.borrow_mut();
        let prev = table.declaring;
        table.declaring = true;
        Self { modules, prev }
    }
}

impl Drop for DeclaringGuard<'_> {
    fn drop(&mut self) {
        self.modules.borrow_mut().declaring = self.prev;
    }
}

struct ProbingGuard<'a> {
    modules: &'a RefCell<Modules>,
    prev: bool,
}

impl<'a> ProbingGuard<'a> {
    fn enter(modules: &'a RefCell<Modules>) -> Self {
        let mut table = modules.borrow_mut();
        let prev = table.probing;
        table.probing = true;
        Self { modules, prev }
    }
}

impl Drop for ProbingGuard<'_> {
    fn drop(&mut self) {
        self.modules.borrow_mut().probing = self.prev;
    }
}

/// Probe `source` for parse errors and top-level redeclarations of per-body names, then declare
/// the real module importing its body's bindings.
fn declare_module<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<Modules>>,
    heap: &Heap,
    mod_key: &str,
    display_name: &str,
    is_entry: bool,
    source: &str,
) -> Result<Module<'js>, DeclareErr> {
    // Pass 1: parse-only probe with `const` declarations for all per-body names, because
    // QuickJS-NG 0.16.2 checks top-level `const`/`let`/`var`/`function`/`class` collisions against
    // module global declarations, not against `import` bindings.
    let probe_key = format!("{mod_key}#probe");
    let probe_source = format!("{}{source}", probe_decl_prefix(PER_BODY));
    let probed = {
        let _guard = ProbingGuard::enter(modules);
        Module::declare(ctx.clone(), probe_key.as_str(), probe_source).catch(ctx)
    };
    if let Err(error) = probed {
        if heap.refused() {
            return Err(DeclareErr::Cap);
        }
        match error {
            CaughtError::Exception(error) => {
                let message = error.message().unwrap_or_default();
                if message != PROBE_STOP {
                    return Err(DeclareErr::Load(format_parse_error(
                        ctx,
                        modules,
                        &probe_key,
                        display_name,
                        is_entry,
                        source,
                        &error,
                        false,
                    )));
                }
            }
            CaughtError::Value(value) => {
                return Err(DeclareErr::Load(
                    value
                        .get::<rquickjs::convert::Coerced<String>>()
                        .map_or_else(|_| "failed to parse module".to_owned(), |text| text.0),
                ));
            }
            CaughtError::Error(error) => {
                return Err(DeclareErr::Load(format!(
                    "the script engine failed: {error}"
                )));
            }
        }
    }

    // Pass 2: declare the real module importing its body's bindings module.
    let wrapped = format!("{}{source}", body_import_prefix());
    match Module::declare(ctx.clone(), mod_key, wrapped).catch(ctx) {
        Ok(module) => Ok(module),
        Err(error) => {
            if heap.refused() {
                return Err(DeclareErr::Cap);
            }
            if let Some(reason) = modules.borrow_mut().load_error.take() {
                return Err(DeclareErr::Load(reason));
            }
            match error {
                CaughtError::Exception(error) => Err(DeclareErr::Load(format_parse_error(
                    ctx,
                    modules,
                    mod_key,
                    display_name,
                    is_entry,
                    source,
                    &error,
                    true,
                ))),
                CaughtError::Value(value) => Err(DeclareErr::Load(
                    value
                        .get::<rquickjs::convert::Coerced<String>>()
                        .map_or_else(|_| "failed to load module".to_owned(), |text| text.0),
                )),
                CaughtError::Error(error) => Err(DeclareErr::Load(format!(
                    "the script engine failed: {error}"
                ))),
            }
        }
    }
}

fn body_import_prefix() -> String {
    format!(
        "import {{ {} }} from \"\\u001frimz:body\";",
        PER_BODY.join(", ")
    )
}

fn probe_decl_prefix(names: &[&str]) -> String {
    if names.is_empty() {
        "import \"\\u001frimz:probe\";".to_owned()
    } else {
        let decls: Vec<String> = names.iter().map(|name| format!("{name}=0")).collect();
        format!("import \"\\u001frimz:probe\";const {};", decls.join(","))
    }
}

fn probe_import_prefix(name: &str) -> String {
    format!("import {{ {name} }} from \"\\u001frimz:probe\";")
}

/// Format a parse error caught while declaring `mod_key` (`display_name`), applying the Contract's
/// messages for top-level `return` and redeclarations of per-body names.
#[allow(clippy::too_many_arguments)]
fn format_parse_error<'js>(
    ctx: &Ctx<'js>,
    modules: &RefCell<Modules>,
    mod_key: &str,
    display_name: &str,
    is_entry: bool,
    source: &str,
    error: &Exception<'js>,
    from_import: bool,
) -> String {
    let message = error.message().unwrap_or_default();
    let line = error
        .stack()
        .and_then(|stack| first_frame(&stack, std::iter::once((mod_key, display_name))))
        .map(|(_, line)| line);
    let prefix = |detail: String| match (is_entry, line) {
        (true, Some(line)) => format!("line {line}: {detail}"),
        (false, Some(line)) => format!("{display_name}: line {line}: {detail}"),
        (true, None) => detail,
        (false, None) => format!("{display_name}: {detail}"),
    };
    if message == "return not in a function" {
        return prefix(
            "a workflow script's flow is its default export, `export default async function () { ... }`; move `return` inside it"
                .to_owned(),
        );
    }
    let is_redef = if from_import {
        message == "duplicate import binding"
    } else {
        message.starts_with("invalid redefinition of ")
    };
    if is_redef
        && let Some(global) =
            find_redeclared_global(ctx, modules, mod_key, source, &message, line, from_import)
    {
        return prefix(format!(
            "`{global}` is a workflow global and cannot be redeclared at top level"
        ));
    }
    prefix(message)
}

/// If `source` parsed cleanly without our per-body bindings (or failed at a different line or with
/// a different error), identify which per-body name collided.
fn find_redeclared_global<'js>(
    ctx: &Ctx<'js>,
    modules: &RefCell<Modules>,
    mod_key: &str,
    source: &str,
    error_message: &str,
    error_line: Option<usize>,
    from_import: bool,
) -> Option<&'static str> {
    let probe_err = |prefix: String| -> Option<(String, Option<usize>)> {
        let key = format!("{mod_key}#id");
        let text = format!("{prefix}{source}");
        let result = {
            let _guard = ProbingGuard::enter(modules);
            Module::declare(ctx.clone(), key.as_str(), text).catch(ctx)
        };
        let Err(CaughtError::Exception(err)) = result else {
            return None;
        };
        let msg = err.message().unwrap_or_default();
        if msg == PROBE_STOP {
            return None;
        }
        let line = err
            .stack()
            .and_then(|stack| first_frame(&stack, std::iter::once((key.as_str(), ""))))
            .map(|(_, line)| line);
        Some((msg, line))
    };

    // If bare `source` produces the exact same error at the same line, it is the user's own
    // duplicate declaration rather than a collision with a workflow global.
    if let Some((bare_msg, bare_line)) = probe_err(probe_decl_prefix(&[]))
        && bare_msg == error_message
        && bare_line == error_line
    {
        return None;
    }
    for &name in PER_BODY {
        let prefix = if from_import {
            probe_import_prefix(name)
        } else {
            probe_decl_prefix(&[name])
        };
        if let Some((msg, line)) = probe_err(prefix)
            && msg == error_message
            && line == error_line
        {
            return Some(name);
        }
    }
    None
}

/// Replace any internal module keys (`#<id>/<rel>`) in a QuickJS link error with their display
/// names.
fn rewrite_module_keys(modules: &RefCell<Modules>, message: &str) -> String {
    let mut out = message.to_owned();
    for (key, (display, _)) in &modules.borrow().display {
        if out.contains(key.as_str()) {
            out = out.replace(key.as_str(), display);
        }
    }
    out
}

fn parse_key(key: &str) -> Option<(u64, &str)> {
    let rest = key.strip_prefix('#')?;
    let (id, rel) = rest.split_once('/')?;
    Some((id.parse().ok()?, rel))
}

fn bindings_key(body_id: u64) -> String {
    format!("{BINDINGS_KEY_PREFIX}{body_id}")
}

fn module_key(body_id: u64, rel: &str) -> String {
    format!("#{body_id}/{rel}")
}

pub(in crate::harness) fn resolve_relative(
    importing_rel: &str,
    specifier: &str,
) -> Result<String, ResolveErr> {
    let mut parts: Vec<&str> = match importing_rel.rsplit_once('/') {
        Some((dir, _)) => dir.split('/').collect(),
        None => Vec::new(),
    };
    for segment in specifier.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(ResolveErr::Leaves);
                }
            }
            other => {
                if other.contains('\\') || other.contains('\0') {
                    return Err(ResolveErr::Leaves);
                }
                parts.push(other);
            }
        }
    }
    if parts.is_empty() {
        return Err(ResolveErr::NotFile);
    }
    Ok(parts.join("/"))
}

/// The true globals shared by every body in the context: `ms`, `reads`, `log`, and the prelude's
/// `pipeline`, `parallel`, `onCause`, `pool`, `dag`, and `describe` (plus its determinism guards).
/// Per-body names stay off `globalThis`.
fn install<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
) -> rquickjs::Result<()> {
    ctx.store_userdata(BodyExports::<'js>::new(BTreeMap::new()))
        .map_err(|_| rquickjs::Error::Unknown)?;
    let globals = ctx.globals();
    globals.set(
        "ms",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, duration: String| {
            ms(&duration)
                .map_err(|reason| Exception::throw_message(&ctx, &format!("`ms`: {reason}")))
        })?,
    )?;
    globals.set(
        "reads",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, when: String, readings: JsValue<'js>| truth(&ctx, &when, readings),
        )?,
    )?;
    globals.set("log", {
        let (state, heap) = (Rc::clone(state), Rc::clone(heap));
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, line: Opt<JsValue<'js>>| {
                let line = text(&ctx, line, "`log` takes its line as text")?;
                state.borrow_mut().mark(&heap, Progress::Log(line))
            },
        )?
    })?;
    let init = ctx.eval_with_options::<Function, _>(PRELUDE, options(PRELUDE_NAME))?;
    let catchable: Vec<&'static str> = Cause::catchable()
        .iter()
        .map(|cause| cause.as_str())
        .collect();
    let failure_cause =
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, value: JsValue<'js>| match thrown_failure(&ctx, value) {
                Some(failure) => failure.cause.as_str().into_js(&ctx),
                None => Ok(JsValue::new_undefined(ctx.clone())),
            },
        )?;
    let made: Object = init.call((catchable, failure_cause))?;
    let mut state = state.borrow_mut();
    state.fail = Some(Persistent::save(ctx, made.get::<_, Function>("fail")?));
    state.cases_of = Some(Persistent::save(ctx, made.get::<_, Function>("casesOf")?));
    state.poll_of = Some(Persistent::save(ctx, made.get::<_, Function>("pollOf")?));
    state.brief_of = Some(Persistent::save(ctx, made.get::<_, Function>("briefOf")?));
    state.check_of = Some(Persistent::save(ctx, made.get::<_, Function>("checkOf")?));
    state.link = Some(Persistent::save(ctx, made.get::<_, Function>("link")?));
    state.invoke = Some(Persistent::save(ctx, made.get::<_, Function>("invoke")?));
    state.after_eval = Some(Persistent::save(ctx, made.get::<_, Function>("afterEval")?));
    Ok(())
}

/// The per-body bindings object exported by one body's engine-made bindings module: the eight
/// blocks, `cases`, `poll`, `check`, `file`, `brief`, `phase`, and `args`.
fn body_bindings<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    parent: Option<u64>,
    dir: Option<PathBuf>,
    args: Option<&Value>,
) -> rquickjs::Result<Object<'js>> {
    let bindings = Object::new(ctx.clone())?;
    for (name, function) in blocks(ctx, state, heap, parent)? {
        bindings.set(name, function)?;
    }
    let (cases_of, poll_of, brief_of, check_of) = {
        let held = state.borrow();
        (
            held.cases_of.clone().ok_or(rquickjs::Error::Unknown)?,
            held.poll_of.clone().ok_or(rquickjs::Error::Unknown)?,
            held.brief_of.clone().ok_or(rquickjs::Error::Unknown)?,
            held.check_of.clone().ok_or(rquickjs::Error::Unknown)?,
        )
    };
    let cases = cases_of.restore(ctx)?.call::<_, Function>((
        bindings.get::<_, JsValue>("watch")?,
        bindings.get::<_, JsValue>("now")?,
    ))?;
    bindings.set("cases", cases)?;
    let now_call = {
        let (state, heap) = (Rc::clone(state), Rc::clone(heap));
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            call_now(&ctx, &state, &heap, parent)
        })?
    };
    let poll = poll_of
        .restore(ctx)?
        .call::<_, Function>((now_call, bindings.get::<_, JsValue>("sleep")?))?;
    bindings.set("poll", poll)?;
    let has_dir = dir.is_some();
    let run_check = {
        let (state, heap) = (Rc::clone(state), Rc::clone(heap));
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: JsString<'js>, words: Array<'js>, options: Object<'js>| {
                let command = check_command(&ctx, &heap, has_dir, path, words)?;
                call_check(&ctx, &state, &heap, command, options, parent)
            },
        )?
    };
    let check = check_of.restore(ctx)?.call::<_, Function>((run_check,))?;
    bindings.set("check", check)?;
    let read = file(ctx, dir)?;
    let brief = brief_of
        .restore(ctx)?
        .call::<_, Function>((read.clone(),))?;
    bindings.set("file", read)?;
    bindings.set("brief", brief)?;
    bindings.set("phase", phase(ctx, state, heap, parent)?)?;
    bindings.set("args", json_value(ctx, args)?)?;
    Ok(bindings)
}

/// The eight blocks, by name, whose calls carry `parent`.
fn blocks<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    parent: Option<u64>,
) -> rquickjs::Result<[(&'static str, Function<'js>); 8]> {
    Ok([
        block::<Agent>(ctx, state, heap, parent)?,
        block::<Team>(ctx, state, heap, parent)?,
        block::<Shell>(ctx, state, heap, parent)?,
        block::<Watch>(ctx, state, heap, parent)?,
        block::<Workflow>(ctx, state, heap, parent)?,
        block::<Schedule>(ctx, state, heap, parent)?,
        block::<Now>(ctx, state, heap, parent)?,
        block::<Sleep>(ctx, state, heap, parent)?,
    ])
}

fn block<'js, B: Block>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    parent: Option<u64>,
) -> rquickjs::Result<(&'static str, Function<'js>)> {
    let (state, heap) = (Rc::clone(state), Rc::clone(heap));
    let function = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, object: Opt<JsValue<'js>>| {
            call::<B>(&ctx, &state, &heap, object.0, parent)
        },
    )?;
    Ok((B::NAME.as_str(), function))
}

/// A body's `file`, which reads inside `dir`.
fn file<'js>(ctx: &Ctx<'js>, dir: Option<PathBuf>) -> rquickjs::Result<Function<'js>> {
    Function::new(ctx.clone(), move |ctx: Ctx<'js>, path: String| {
        let read = match &dir {
            Some(dir) => read_in(dir, &path),
            None => {
                Err("a workflow that is one file has no directory for `file` to read".to_owned())
            }
        };
        read.map_err(|reason| Exception::throw_message(&ctx, &reason))
    })
}

/// A body's `phase`, which titles the calls the body under `parent` makes.
fn phase<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    parent: Option<u64>,
) -> rquickjs::Result<Function<'js>> {
    let (state, heap) = (Rc::clone(state), Rc::clone(heap));
    Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, title: Opt<JsValue<'js>>| {
            let title = text(&ctx, title, "`phase` takes its title as text")?;
            let mut state = state.borrow_mut();
            if state.phases.get(&parent).map(|title| &**title) == Some(title.as_str()) {
                return Ok(());
            }
            let title = Arc::<str>::from(title);
            state.phases.insert(parent, Arc::clone(&title));
            state.mark(&heap, Progress::Phase(title))
        },
    )
}

/// `args` as a script value, `undefined` for none.
pub(in crate::harness) fn json_value<'js>(
    ctx: &Ctx<'js>,
    value: Option<&Value>,
) -> rquickjs::Result<JsValue<'js>> {
    match value {
        Some(value) => ctx.json_parse(value.to_string()),
        None => Ok(JsValue::new_undefined(ctx.clone())),
    }
}

/// A call of block `B` by the body under `parent`: a pending promise numbered as the next call,
/// one already rejected with `invalid` for an object the block's parser refuses, or one that
/// never settles and takes no number for a call past the step cap or under a `workflow` call
/// that has settled.
fn call<'js, B: Block>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    object: Option<JsValue<'js>>,
    parent: Option<u64>,
) -> rquickjs::Result<Promise<'js>> {
    Ok(call_numbered::<B>(ctx, state, heap, object, parent)?.0)
}

/// Make the numbered `shell` call behind `check(path, words, options)`. Returns `{ promise, step }`
/// (omitting `step` when the call was not numbered) so the prelude's `checkOf` can attach the
/// call's step number to an `invalid` stdout failure.
fn call_check<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    command: String,
    options: Object<'js>,
    parent: Option<u64>,
) -> rquickjs::Result<Object<'js>> {
    options.set("command", command)?;
    let (promise, number) =
        call_numbered::<Shell>(ctx, state, heap, Some(options.into_value()), parent)?;
    numbered_result(ctx, promise, number)
}

/// Make the numbered `now` call behind `poll(probe, options)`. Returns `{ promise, step }`
/// (omitting `step` when the call was not numbered) so the prelude's `pollOf` can attach its
/// first `now` call's step number to a timeout failure.
fn call_now<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    parent: Option<u64>,
) -> rquickjs::Result<Object<'js>> {
    let (promise, number) = call_numbered::<Now>(ctx, state, heap, None, parent)?;
    numbered_result(ctx, promise, number)
}

fn numbered_result<'js>(
    ctx: &Ctx<'js>,
    promise: Promise<'js>,
    number: Option<u64>,
) -> rquickjs::Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    out.set("promise", promise)?;
    if let Some(step) = number {
        out.set("step", step)?;
    }
    Ok(out)
}

/// Build `"$RIMZ_WORKFLOW_FILES"/<path> <words...>` quoted by `shlex`, refusing a one-file
/// workflow, a path that leaves the workflow's directory (on the path text alone), and a path or
/// word that holds a NUL or an unpaired surrogate. It reads one word at a time and tests the
/// command against the room `heap` has left before the word joins it, so many references to one
/// large string cannot pass the memory cap on the host. `State::keep` counts the command it keeps.
fn check_command<'js>(
    ctx: &Ctx<'js>,
    heap: &Heap,
    has_dir: bool,
    path: JsString<'js>,
    words: Array<'js>,
) -> rquickjs::Result<String> {
    let refuse = |sentence: &str| Exception::throw_message(ctx, sentence);
    // The engine writes an unpaired surrogate as bytes that are not UTF-8, which `to_string`
    // checks for and `rquickjs::CString::as_str` does not.
    let text = |value: JsString<'js>, what: &str| {
        value.to_string().map_err(|error| match error {
            rquickjs::Error::Utf8(_) => {
                refuse(&format!("`check`: {what} contains an unpaired surrogate"))
            }
            other => other,
        })
    };
    if !has_dir {
        return Err(refuse(
            "a workflow that is one file has no directory for `check` to run a file from",
        ));
    }
    let path = text(path, "path")?;
    if !path_stays_inside(&path) {
        return Err(refuse(&format!(
            "`check('{path}')` leaves the workflow's directory: \
             name a file inside it, such as `checks/gate.py`"
        )));
    }
    let quoted_path =
        shlex::try_quote(&path).map_err(|_| refuse("`check`: path contains a NUL character"))?;
    let mut command = format!("\"$RIMZ_WORKFLOW_FILES\"/{quoted_path}");
    for (index, word) in words.iter::<JsString<'js>>().enumerate() {
        let what = format!("word {}", index + 1);
        let word = text(word?, &what)?;
        let quoted = shlex::try_quote(&word)
            .map_err(|_| refuse(&format!("`check`: {what} contains a NUL character")))?;
        if !heap.admit(command.len() + 1 + quoted.len()) {
            return Err(rquickjs::Error::Allocation);
        }
        command.push(' ');
        command.push_str(&quoted);
    }
    Ok(command)
}

fn call_numbered<'js, B: Block>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    object: Option<JsValue<'js>>,
    parent: Option<u64>,
) -> rquickjs::Result<(Promise<'js>, Option<u64>)> {
    let (promise, resolve, reject) = ctx.promise()?;
    let object = match object {
        Some(_) if B::BARE => Err(format!(
            "a `{name}` call takes no object: call `{name}()`",
            name = B::NAME.as_str()
        )),
        Some(value) if B::NAME == BlockName::Sleep => match value.as_string() {
            Some(text) => text
                .to_string()
                .map(|raw| serde_json::json!({ "for": raw }))
                .map_err(|error| error.to_string()),
            None => {
                Err("a `sleep` call takes one duration string, such as `sleep('15m')`".to_owned())
            }
        },
        None if B::NAME == BlockName::Sleep => {
            Err("a `sleep` call takes one duration string, such as `sleep('15m')`".to_owned())
        }
        Some(object) => json_of(ctx, object),
        None if B::BARE => Ok(Value::Object(serde_json::Map::new())),
        None => Ok(Value::Null),
    };
    let refusal = match &object {
        Err(reason) => Some(reason.clone()),
        Ok(object) => parse::<B>(object.clone(), Caller::Script)
            .err()
            .or_else(|| {
                (B::NAME == BlockName::Workflow && state.borrow().reader.is_none()).then(|| {
                    "this walk of the script does not follow a call into another workflow"
                        .to_owned()
                })
            }),
    };
    let object = match (object, refusal) {
        (Ok(object), None) => object,
        (raw_object, refusal) => {
            if let Ok(ref raw_object) = raw_object {
                let mut held = state.borrow_mut();
                if !parent.is_some_and(|parent| !held.open.contains_key(&parent)) {
                    let number = held.calls.len() as u64 + 1;
                    let key = (B::NAME, digest(B::NAME, raw_object));
                    if (held.expected.get(&number) == Some(&key)
                        || held.recorded_open.get(&number) == Some(&key))
                        && carries_retired_agent_field(B::NAME, raw_object)
                    {
                        if held.halt.is_none() {
                            let reason = format!(
                                "call {number} passes the retired `agent` field on `{}`; replace \
                                 `agent` with `harness` and `model` (a harness needs a model) and \
                                 restart from updated source with `rimz workflow resume <RUN>`",
                                B::NAME.as_str()
                            );
                            held.halt = Some(pass_failure(Cause::Replay, reason, Some(number)));
                        }
                        return Ok((promise, None));
                    }
                }
            }
            let failure = Failure {
                block: Some(B::NAME),
                ..pass_failure(Cause::Invalid, refusal.unwrap_or_default(), None)
            };
            reject.call::<_, ()>((failure_error(ctx, state, &failure)?,))?;
            return Ok((promise, None));
        }
    };
    let digest = digest(B::NAME, &object);
    let mut held = state.borrow_mut();
    if parent.is_some_and(|parent| !held.open.contains_key(&parent)) {
        return Ok((promise, None));
    }
    let number = held.calls.len() as u64 + 1;
    if let Some(cap) = held.steps
        && number > cap
    {
        if held.halt.is_none() {
            let reason =
                format!("the script would make call {number}, past the run's step cap of {cap}");
            held.halt = Some(pass_failure(Cause::Steps, reason, Some(number)));
        }
        return Ok((promise, None));
    }
    if held.halt.is_none()
        && let Some((logged, logged_digest)) = held.expected.get(&number)
        && (*logged != B::NAME || *logged_digest != digest)
    {
        let reason = if *logged == B::NAME {
            format!(
                "call {number} passes `{}` another object than the log's",
                B::NAME.as_str()
            )
        } else {
            format!(
                "call {number} is `{}` here and `{}` in the log",
                B::NAME.as_str(),
                logged.as_str()
            )
        };
        held.halt = Some(pass_failure(Cause::Replay, reason, Some(number)));
    }
    let phase = held.phases.get(&parent).cloned();
    held.keep(
        heap,
        Call {
            number,
            block: B::NAME,
            object,
            digest,
            parent,
            phase,
        },
    )?;
    let settlers = (
        Persistent::save(ctx, resolve),
        Persistent::save(ctx, reject),
    );
    held.open.insert(number, settlers);
    drop(held);
    if B::NAME == BlockName::Workflow {
        start_called(ctx, state, heap, number)?;
    }
    Ok((promise, Some(number)))
}

fn carries_retired_agent_field(block: BlockName, object: &Value) -> bool {
    match block {
        BlockName::Agent => object.get("agent").is_some(),
        BlockName::Schedule => {
            object.get("tool").and_then(Value::as_str) == Some("agent")
                && object
                    .get("arguments")
                    .and_then(Value::as_object)
                    .is_some_and(|args| args.contains_key("agent"))
        }
        _ => false,
    }
}

/// Start the body of `workflow` call `number` at once, its calls numbered in the caller's run,
/// or fail the call `invalid` at its number when its script cannot be read, does not load, refuses
/// its `args` against `meta.args`, or runs too deep.
fn start_called<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    heap: &Rc<Heap>,
    number: u64,
) -> rquickjs::Result<()> {
    let (workflow, parent, depth, reader, modules) = {
        let held = state.borrow();
        let call = held.call(number).ok_or(rquickjs::Error::Unknown)?;
        let workflow = parse::<Workflow>(call.object.clone(), Caller::Script)
            .map_err(|_| rquickjs::Error::Unknown)?;
        let depth = std::iter::successors(call.parent, |parent| {
            held.call(*parent).and_then(|call| call.parent)
        })
        .count()
            + 1;
        (
            workflow,
            call.parent,
            depth,
            held.reader.clone(),
            Rc::clone(&held.modules),
        )
    };
    let refused = |reason: String| {
        let failure = Failure {
            block: Some(BlockName::Workflow),
            ..pass_failure(Cause::Invalid, reason, Some(number))
        };
        let error = failure_error(ctx, state, &failure)?;
        settle_called(ctx, state, heap, number, Err(error))
    };
    if depth > DEPTH {
        return refused(format!(
            "call {number} would run a workflow {depth} calls deep, past the bound of {DEPTH}"
        ));
    }
    let target = workflow.target().ok_or(rquickjs::Error::Unknown)?;
    let read = reader.ok_or(rquickjs::Error::Unknown)?(&Calling {
        number,
        parent,
        target,
        cwd: workflow.cwd.as_deref(),
    });
    let Called { name, text, dir } = match read {
        Ok(called) => called,
        Err(reason) => return refused(reason),
    };
    let meta = match super::load::body(&text, matches!(target, WorkflowTarget::Script(_))) {
        Ok(meta) => meta,
        Err(reason) => return refused(format!("{name}: {reason}")),
    };
    if let Some(refusal) = meta
        .as_ref()
        .and_then(|meta| meta.args_refusal(workflow.args.as_ref()))
    {
        return refused(refusal);
    }
    let label = match target {
        WorkflowTarget::Name(value) | WorkflowTarget::Path(value) => {
            let trimmed = value.trim_end_matches('/');
            Some(if trimmed.is_empty() { value } else { trimmed })
        }
        WorkflowTarget::Script(_) => None,
    };
    let body = match start_body(
        ctx,
        state,
        &modules,
        heap,
        BodyStart {
            body_id: number,
            parent: Some(number),
            name: &name,
            label,
            text: &text,
            dir,
            args: workflow.args.as_ref(),
        },
    ) {
        Ok(promise) => promise,
        Err(StartErr::Load(reason)) => {
            let prefix = format!("{name}: ");
            let full = if reason.starts_with(&prefix) {
                reason
            } else {
                format!("{prefix}{reason}")
            };
            return refused(full);
        }
        Err(StartErr::Cap) => return Err(rquickjs::Error::Allocation),
        Err(StartErr::Js(CaughtError::Exception(error))) => {
            return Err(ctx.throw(error.into_value()));
        }
        Err(StartErr::Js(CaughtError::Value(value))) => return Err(ctx.throw(value)),
        Err(StartErr::Js(CaughtError::Error(error))) => return Err(error),
    };
    let link = state
        .borrow()
        .link
        .clone()
        .ok_or(rquickjs::Error::Unknown)?;
    let settled = {
        let (state, heap) = (Rc::clone(state), Rc::clone(heap));
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, value: JsValue<'js>| {
            settle_called(&ctx, &state, &heap, number, Ok(value))
        })?
    };
    let failed = {
        let (state, heap) = (Rc::clone(state), Rc::clone(heap));
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, value: JsValue<'js>| {
            settle_called(&ctx, &state, &heap, number, Err(value))
        })?
    };
    link.restore(ctx)?.call::<_, ()>((body, settled, failed))
}

/// Settle `workflow` call `number` with what its body gave, unless it is settled already,
/// serialize its display outcome as it stood at settle (without charging the pass's heap cap or
/// leaving a pending exception), and take every call still open under it out of the open calls.
fn settle_called<'js>(
    ctx: &Ctx<'js>,
    state: &RefCell<State>,
    heap: &Heap,
    number: u64,
    outcome: Result<JsValue<'js>, JsValue<'js>>,
) -> rquickjs::Result<()> {
    let settlers = {
        let mut held = state.borrow_mut();
        let Some(settlers) = held.open.remove(&number) else {
            return Ok(());
        };
        held.drop_under(number);
        settlers
    };
    // Serialize while `state` is unborrowed so `toJSON` or error getters cannot collide with a
    // RefCell borrow; `heap.soft` prevents display serialization from tripping the pass's
    // memory-cap latch.
    let end = heap.soft(|| match &outcome {
        Ok(value) => End::Returned(json_of(ctx, value.clone()).unwrap_or(Value::Null)),
        Err(value) => thrown_end_for(ctx, state, value.clone()),
    });
    let _ = ctx.catch();
    state.borrow_mut().called.push((number, end));
    let (resolve, reject) = settlers;
    match outcome {
        Ok(value) => resolve.restore(ctx)?.call((value,)),
        Err(value) => reject.restore(ctx)?.call((value,)),
    }
}

/// The text a script passed, or `refusal` thrown for anything else.
fn text<'js>(ctx: &Ctx<'js>, value: Opt<JsValue<'js>>, refusal: &str) -> rquickjs::Result<String> {
    match value.0.as_ref().and_then(JsValue::as_string) {
        Some(text) => text.to_string(),
        None => Err(Exception::throw_message(ctx, refusal)),
    }
}

/// A script's `reads`: the truth of `when` over `readings`, `null` for unknown.
fn truth<'js>(
    ctx: &Ctx<'js>,
    when: &str,
    readings: JsValue<'js>,
) -> rquickjs::Result<JsValue<'js>> {
    let refused = |reason: String| Exception::throw_message(ctx, &format!("`reads`: {reason}"));
    let readings = json_of(ctx, readings)
        .and_then(|readings| {
            serde_json::from_value(readings).map_err(|error| {
                format!("the readings are not an object of strings and nulls: {error}")
            })
        })
        .map_err(refused)?;
    Ok(match reads(when, &readings).map_err(refused)? {
        Some(truth) => JsValue::new_bool(ctx.clone(), truth),
        None => JsValue::new_null(ctx.clone()),
    })
}

/// A failure as the `Error` a script catches, with every field of it its own.
fn failure_error<'js>(
    ctx: &Ctx<'js>,
    state: &RefCell<State>,
    failure: &Failure,
) -> rquickjs::Result<JsValue<'js>> {
    let fail = state
        .borrow()
        .fail
        .clone()
        .ok_or(rquickjs::Error::Unknown)?;
    let fields = serde_json::to_string(failure).map_err(|_| rquickjs::Error::Unknown)?;
    fail.restore(ctx)?.call((ctx.json_parse(fields)?,))
}

/// A script value as JSON, or why it is not JSON.
pub(in crate::harness) fn json_of<'js>(
    ctx: &Ctx<'js>,
    value: JsValue<'js>,
) -> Result<Value, String> {
    let text = ctx
        .json_stringify(value)
        .and_then(|text| text.map(|text| text.to_string()).transpose())
        .catch(ctx)
        .map_err(|error| format!("the value is not JSON: {error}"))?;
    text.map_or(Ok(Value::Null), |text| {
        serde_json::from_str(&text).map_err(|error| format!("the value is not JSON: {error}"))
    })
}

/// About the bytes `value` holds beyond its own slot: its text, and the slots of its items and
/// entries with what each of them holds.
fn json_bytes(value: &Value) -> usize {
    let slot = std::mem::size_of::<Value>();
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
        Value::String(text) => text.capacity(),
        Value::Array(items) => {
            items.capacity() * slot + items.iter().map(json_bytes).sum::<usize>()
        }
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                std::mem::size_of::<String>() + key.capacity() + slot + json_bytes(value)
            })
            .sum(),
    }
}

/// The display name and line of the first stack frame matching one of the module keys in `names`.
pub(in crate::harness) fn first_frame<'n>(
    stack: &str,
    names: impl Iterator<Item = (&'n str, &'n str)>,
) -> Option<(&'n str, usize)> {
    names
        .filter_map(|(key, display)| {
            let marker = format!("{key}:");
            stack.match_indices(&marker).find_map(|(at, _)| {
                let digits: String = stack[at + marker.len()..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                Some((at, display, digits.parse().ok()?))
            })
        })
        .min_by_key(|(at, _, _)| *at)
        .map(|(_, display, line)| (display, line))
}

/// Whether `path` names a relative path inside the workflow's directory on the text alone.
fn path_stays_inside(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

/// The text of `path` inside `dir`, or why it is refused.
fn read_in(dir: &Path, path: &str) -> Result<String, String> {
    let leaves = || {
        format!(
            "`file('{path}')` leaves the workflow's directory: name a file inside it, such as `prompts/fix.md`"
        )
    };
    if !path_stays_inside(path) {
        return Err(leaves());
    }
    let relative = Path::new(path);
    let unread = |error: std::io::Error| format!("`file('{path}')`: {error}");
    let root: PathBuf = dir.canonicalize().map_err(unread)?;
    let full = root.join(relative).canonicalize().map_err(unread)?;
    if !full.starts_with(&root) {
        return Err(leaves());
    }
    std::fs::read_to_string(full).map_err(unread)
}
