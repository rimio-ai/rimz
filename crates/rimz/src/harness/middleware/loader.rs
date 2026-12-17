use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use rquickjs::context::{EvalOptions, intrinsic};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::promise::PromiseState;
use rquickjs::{
    CatchResultExt as _, CaughtError, Context, Ctx, Exception, Function, Module, Object, Runtime,
    Value as JsValue,
};

use super::{Chain, ChainError, EntrySpec, Limits, LoadCheck, SourceLocation};
use crate::harness::workflow_script::heap::{Capped, Heap};
use crate::harness::workflow_script::{ResolveErr, first_frame, resolve_relative};

pub(super) const PRELUDE: &str = include_str!("prelude.js");
pub(super) const PRELUDE_NAME: &str = "<rimz-mw>";
pub(super) const MODULE_KEY_PREFIX: &str = "#mw/";
pub(super) const DYNAMIC_IMPORT_MSG: &str =
    "launch middleware imports helper files with static `import`, not dynamic `import()`";
const NO_DEFAULT_MSG: &str = "middleware must have a default export function: `export default function (req, ctx, next) { ... }`";
const NOT_FUNCTION_MSG: &str = "middleware default export must be a function";

pub(super) fn make_module_key(rel: &str) -> String {
    format!("{MODULE_KEY_PREFIX}{rel}")
}

pub(super) fn parse_module_key(key: &str) -> Option<&str> {
    key.strip_prefix(MODULE_KEY_PREFIX)
}

pub(super) fn eval_options(name: &str) -> EvalOptions {
    let mut options = EvalOptions::default();
    options.global = true;
    options.strict = true;
    options.filename = Some(name.to_owned());
    options
}

pub(super) fn null_proto_object<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    Object::new_proto(ctx.clone(), None)
}

pub(super) struct JsRuntimeEnv {
    pub(super) context: Context,
    pub(super) runtime: Runtime,
    pub(super) heap: Rc<Heap>,
    pub(super) interrupted: Rc<Cell<bool>>,
}

pub(super) fn build_runtime(limits: Limits, deadline: Instant) -> Result<JsRuntimeEnv, String> {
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
    heap.cap(limits.memory);
    let interrupted = Rc::new(Cell::new(false));
    let flag = Rc::clone(&interrupted);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let over = Instant::now() >= deadline;
        if over {
            flag.set(true);
        }
        over
    })));
    Ok(JsRuntimeEnv {
        context,
        runtime,
        heap,
        interrupted,
    })
}

pub(super) fn cap_error(
    heap: &Heap,
    interrupted: &Cell<bool>,
    deadline: Instant,
    limits: Limits,
    stem: Option<String>,
    file: PathBuf,
    location: Option<SourceLocation>,
) -> Option<ChainError> {
    if interrupted.get() || Instant::now() >= deadline {
        interrupted.set(true);
        return Some(ChainError {
            stem,
            file,
            location,
            message: format!(
                "middleware exceeded the {}s wall-time limit",
                limits.wall_time.as_secs_f64()
            ),
        });
    }
    if heap.refused() {
        return Some(ChainError {
            stem,
            file,
            location,
            message: format!(
                "middleware exceeded the {} MiB memory limit",
                limits.memory >> 20
            ),
        });
    }
    None
}

pub(super) fn find_location(
    stack: &str,
    display: &BTreeMap<String, String>,
) -> Option<SourceLocation> {
    let names = display
        .iter()
        .map(|(key, shown)| (key.as_str(), shown.as_str()));
    first_frame(stack, names).map(|(file, line)| SourceLocation {
        file: file.to_owned(),
        line,
    })
}

pub(super) fn rewrite_module_keys(display: &BTreeMap<String, String>, message: &str) -> String {
    let mut out = message.to_owned();
    for (key, shown) in display {
        if out.contains(key.as_str()) {
            out = out.replace(key.as_str(), shown);
        }
    }
    out
}

pub(super) fn extract_exception<'js>(
    ctx: &Ctx<'js>,
    value: JsValue<'js>,
    display: &BTreeMap<String, String>,
    heap: &Heap,
) -> (String, Option<SourceLocation>) {
    heap.soft(|| {
        if let Some(error) = value
            .as_object()
            .and_then(|object| Exception::from_object(object.clone()))
        {
            let name = error
                .get::<_, String>("name")
                .catch(ctx)
                .unwrap_or_default();
            let raw_message = error.message().unwrap_or_default();
            let text = if name.is_empty() || name == "Error" {
                raw_message
            } else if raw_message.is_empty() {
                name
            } else {
                format!("{name}: {raw_message}")
            };
            let location = error
                .stack()
                .and_then(|stack| find_location(&stack, display));
            return (rewrite_module_keys(display, &text), location);
        }
        let text = value
            .get::<rquickjs::convert::Coerced<String>>()
            .catch(ctx)
            .map_or_else(|_| "a value that is not text".to_owned(), |text| text.0);
        (rewrite_module_keys(display, &text), None)
    })
}

pub(super) fn extract_caught<'js>(
    ctx: &Ctx<'js>,
    caught: CaughtError<'js>,
    display: &BTreeMap<String, String>,
    heap: &Heap,
) -> (String, Option<SourceLocation>) {
    match caught {
        CaughtError::Exception(error) => extract_exception(ctx, error.into_value(), display, heap),
        CaughtError::Value(value) => extract_exception(ctx, value, display, heap),
        CaughtError::Error(error) => (format!("the script engine failed: {error}"), None),
    }
}

pub(super) fn pump_jobs(
    env: &JsRuntimeEnv,
    deadline: Instant,
    limits: Limits,
    display: &BTreeMap<String, String>,
    stem: Option<&str>,
    file: &Path,
) -> Option<ChainError> {
    loop {
        if let Some(err) = cap_error(
            &env.heap,
            &env.interrupted,
            deadline,
            limits,
            stem.map(str::to_owned),
            file.to_path_buf(),
            None,
        ) {
            return Some(err);
        }
        match env.runtime.execute_pending_job() {
            Ok(true) => {}
            Ok(false) => {
                return cap_error(
                    &env.heap,
                    &env.interrupted,
                    deadline,
                    limits,
                    stem.map(str::to_owned),
                    file.to_path_buf(),
                    None,
                );
            }
            Err(job) => {
                let (message, location) = job.0.with(|ctx| {
                    let thrown = ctx.catch();
                    extract_exception(&ctx, thrown, display, &env.heap)
                });
                if let Some(err) = cap_error(
                    &env.heap,
                    &env.interrupted,
                    deadline,
                    limits,
                    stem.map(str::to_owned),
                    file.to_path_buf(),
                    location.clone(),
                ) {
                    return Some(err);
                }
                return Some(ChainError {
                    stem: stem.map(str::to_owned),
                    file: file.to_path_buf(),
                    location,
                    message,
                });
            }
        }
    }
}

#[derive(Default)]
struct DiskSnapshot {
    canonical_dir: Option<PathBuf>,
    files: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    display: BTreeMap<String, String>,
}

struct LoadState {
    dir: PathBuf,
    canonical_dir: PathBuf,
    stem: String,
    entry_file: PathBuf,
    declaring: bool,
    limits: Limits,
    resolved_paths: BTreeMap<String, PathBuf>,
    files: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    display: BTreeMap<String, String>,
    fault: Option<ChainError>,
}

struct DiskResolver {
    state: Rc<RefCell<LoadState>>,
}

struct DiskLoader {
    state: Rc<RefCell<LoadState>>,
    heap: Rc<Heap>,
}

impl Resolver for DiskResolver {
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
                let file = parse_module_key(base)
                    .map(|rel| state.dir.join(rel))
                    .unwrap_or_else(|| state.entry_file.clone());
                if state.fault.is_none() {
                    state.fault = Some(ChainError {
                        stem: Some(state.stem.clone()),
                        file,
                        location: None,
                        message: DYNAMIC_IMPORT_MSG.to_owned(),
                    });
                }
                return Err(DYNAMIC_IMPORT_MSG.to_owned());
            }
            let Some(importing_rel) = parse_module_key(base) else {
                if state.fault.is_none() {
                    state.fault = Some(ChainError {
                        stem: Some(state.stem.clone()),
                        file: state.entry_file.clone(),
                        location: None,
                        message: DYNAMIC_IMPORT_MSG.to_owned(),
                    });
                }
                return Err(DYNAMIC_IMPORT_MSG.to_owned());
            };
            let importer_file = state.dir.join(importing_rel);
            let fail = |state: &mut LoadState, detail: String| -> Result<String, String> {
                let reason = format!("cannot import '{name}': {detail}");
                if state.fault.is_none() {
                    state.fault = Some(ChainError {
                        stem: Some(state.stem.clone()),
                        file: state.entry_file.clone(),
                        location: None,
                        message: if importer_file == state.entry_file {
                            reason.clone()
                        } else {
                            format!("{}: {reason}", importer_file.display())
                        },
                    });
                }
                Err(reason)
            };
            if has_attributes {
                return fail(&mut state, "import attributes are not supported".to_owned());
            }
            if !name.starts_with("./") && !name.starts_with("../") {
                return fail(
                    &mut state,
                    "imports must use a relative path starting with `./` or `../`".to_owned(),
                );
            }
            let resolved_rel = match resolve_relative(importing_rel, name) {
                Ok(rel) => rel,
                Err(ResolveErr::Leaves) => {
                    return fail(
                        &mut state,
                        "path leaves the middleware directory".to_owned(),
                    );
                }
                Err(ResolveErr::NotFile) => {
                    return fail(&mut state, "path is not a file".to_owned());
                }
            };
            let canonical = match state.canonical_dir.join(&resolved_rel).canonicalize() {
                Ok(path) => path,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return fail(&mut state, "file does not exist".to_owned());
                }
                Err(error) => {
                    return fail(&mut state, error.to_string());
                }
            };
            let Some(canonical_rel) = canonical_relative(&canonical, &state.canonical_dir) else {
                return fail(
                    &mut state,
                    "path leaves the middleware directory".to_owned(),
                );
            };
            let target_key = make_module_key(&canonical_rel);
            let shown = state.dir.join(&canonical_rel).display().to_string();
            if resolved_rel != canonical_rel {
                state.aliases.insert(resolved_rel, canonical_rel);
            }
            state.display.entry(target_key.clone()).or_insert(shown);
            state.resolved_paths.insert(target_key.clone(), canonical);
            Ok(target_key)
        })();
        resolved.map_err(|reason| Exception::throw_message(ctx, &reason))
    }
}

impl Loader for DiskLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        let Some(rel) = parse_module_key(name).map(str::to_owned) else {
            return Err(rquickjs::Error::Unknown);
        };
        let (cached, path, max_bytes, stem, entry_file) = {
            let state = self.state.borrow();
            (
                state.files.get(&rel).cloned(),
                state.resolved_paths.get(name).cloned(),
                state.limits.memory,
                state.stem.clone(),
                state.entry_file.clone(),
            )
        };
        let source = match cached {
            Some(source) => source,
            None => {
                let Some(path) = path else {
                    return Err(rquickjs::Error::Unknown);
                };
                match read_regular_file(&path, max_bytes) {
                    Ok(source) => {
                        self.state.borrow_mut().files.insert(rel, source.clone());
                        source
                    }
                    Err(ReadFileErr::TooLarge) => {
                        let _ = self.heap.admit(max_bytes.saturating_add(1));
                        return Err(rquickjs::Error::Allocation);
                    }
                    Err(ReadFileErr::Detail(detail)) => {
                        let shown = self
                            .state
                            .borrow()
                            .display
                            .get(name)
                            .cloned()
                            .unwrap_or_else(|| path.display().to_string());
                        let message = format!("{shown}: {detail}");
                        self.state.borrow_mut().fault.get_or_insert(ChainError {
                            stem: Some(stem),
                            file: entry_file,
                            location: None,
                            message: message.clone(),
                        });
                        return Err(Exception::throw_message(ctx, &message));
                    }
                }
            }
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
                let display = self.state.borrow().display.clone();
                let (message, location) = extract_caught(ctx, caught, &display, &self.heap);
                self.state.borrow_mut().fault.get_or_insert(ChainError {
                    stem: Some(stem),
                    file: entry_file,
                    location,
                    message: message.clone(),
                });
                Err(Exception::throw_message(ctx, &message))
            }
        }
    }
}

enum ReadFileErr {
    TooLarge,
    Detail(String),
}

fn read_regular_file(path: &Path, max_bytes: usize) -> Result<String, ReadFileErr> {
    let listed = std::fs::metadata(path).map_err(|err| ReadFileErr::Detail(err.to_string()))?;
    if !listed.is_file() {
        return Err(ReadFileErr::Detail("path is not a regular file".to_owned()));
    }
    let file = File::open(path).map_err(|err| ReadFileErr::Detail(err.to_string()))?;
    let meta = file
        .metadata()
        .map_err(|err| ReadFileErr::Detail(err.to_string()))?;
    if !meta.is_file() {
        return Err(ReadFileErr::Detail("path is not a regular file".to_owned()));
    }
    if usize::try_from(meta.len()).unwrap_or(usize::MAX) > max_bytes {
        return Err(ReadFileErr::TooLarge);
    }
    let mut bytes = Vec::new();
    let limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| ReadFileErr::Detail(err.to_string()))?;
    if bytes.len() > max_bytes {
        return Err(ReadFileErr::TooLarge);
    }
    String::from_utf8(bytes)
        .map_err(|err| ReadFileErr::Detail(format!("file is not valid UTF-8: {err}")))
}

fn canonical_relative(canonical_file: &Path, canonical_dir: &Path) -> Option<String> {
    let rel = canonical_file.strip_prefix(canonical_dir).ok()?;
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn install_load_prelude<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<LoadState>>,
    heap: &Rc<Heap>,
) -> rquickjs::Result<()> {
    let host = null_proto_object(ctx)?;
    host.set("refusedGlobal", {
        let state = Rc::clone(state);
        Function::new(ctx.clone(), move |sentence: String, stack: String| {
            let mut held = state.borrow_mut();
            let location = find_location(&stack, &held.display);
            let stem = held.stem.clone();
            let file = held.entry_file.clone();
            held.fault.get_or_insert(ChainError {
                stem: Some(stem),
                file,
                location,
                message: sentence,
            });
        })?
    })?;
    host.set("currentInvocation", Function::new(ctx.clone(), || 0u64)?)?;
    host.set(
        "beginAttempt",
        Function::new(ctx.clone(), |ctx: Ctx<'js>| {
            let obj = null_proto_object(&ctx)?;
            obj.set("status", "no_invocation")?;
            Ok::<_, rquickjs::Error>(obj)
        })?,
    )?;
    host.set("recordLog", {
        let heap = Rc::clone(heap);
        Function::new(ctx.clone(), move |line: String| heap.admit(line.len()))?
    })?;
    let init = ctx.eval_with_options::<Function, _>(PRELUDE, eval_options(PRELUDE_NAME))?;
    let _: Object = init.call((host,))?;
    Ok(())
}

fn load_one_stem(
    dir: &Path,
    stem: &str,
    limits: Limits,
    snapshot: &mut DiskSnapshot,
) -> Result<EntrySpec, ChainError> {
    let entry_file = dir.join(format!("{stem}.js"));
    let make_err = |message: String, location: Option<SourceLocation>| ChainError {
        stem: Some(stem.to_owned()),
        file: entry_file.clone(),
        location,
        message,
    };
    if !crate::config::MiddlewareConfig::is_valid_stem(stem) {
        return Err(make_err(format!("invalid middleware name `{stem}`"), None));
    }
    let canonical_dir = match &snapshot.canonical_dir {
        Some(path) => path.clone(),
        None => match dir.canonicalize() {
            Ok(path) => {
                snapshot.canonical_dir = Some(path.clone());
                path
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(make_err("file does not exist".to_owned(), None));
            }
            Err(error) => {
                return Err(make_err(error.to_string(), None));
            }
        },
    };
    let canonical_entry = match canonical_dir.join(format!("{stem}.js")).canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(make_err("file does not exist".to_owned(), None));
        }
        Err(error) => return Err(make_err(error.to_string(), None)),
    };
    let Some(entry_rel) = canonical_relative(&canonical_entry, &canonical_dir) else {
        return Err(make_err(
            "path leaves the middleware directory".to_owned(),
            None,
        ));
    };
    let entry_source = match snapshot.files.get(&entry_rel).cloned() {
        Some(source) => source,
        None => match read_regular_file(&canonical_entry, limits.memory) {
            Ok(source) => {
                snapshot.files.insert(entry_rel.clone(), source.clone());
                source
            }
            Err(ReadFileErr::TooLarge) => {
                return Err(make_err(
                    format!(
                        "middleware exceeded the {} MiB memory limit",
                        limits.memory >> 20
                    ),
                    None,
                ));
            }
            Err(ReadFileErr::Detail(detail)) => return Err(make_err(detail, None)),
        },
    };
    let entry_key = make_module_key(&entry_rel);
    let entry_shown = entry_file.display().to_string();
    snapshot
        .display
        .entry(entry_key.clone())
        .or_insert(entry_shown);

    let deadline = Instant::now() + limits.wall_time;
    let env = build_runtime(limits, deadline).map_err(|msg| make_err(msg, None))?;
    let heap = Rc::clone(&env.heap);
    let interrupted = Rc::clone(&env.interrupted);

    let state = Rc::new(RefCell::new(LoadState {
        dir: dir.to_path_buf(),
        canonical_dir,
        stem: stem.to_owned(),
        entry_file: entry_file.clone(),
        declaring: false,
        limits,
        resolved_paths: BTreeMap::new(),
        files: snapshot.files.clone(),
        aliases: snapshot.aliases.clone(),
        display: snapshot.display.clone(),
        fault: None,
    }));
    env.runtime.set_loader(
        DiskResolver {
            state: Rc::clone(&state),
        },
        DiskLoader {
            state: Rc::clone(&state),
            heap: Rc::clone(&heap),
        },
    );

    let load_result: Result<(), ChainError> = env.context.with(|ctx| {
        if let Err(caught) = install_load_prelude(&ctx, &state, &heap).catch(&ctx) {
            if let Some(err) = cap_error(
                &heap,
                &interrupted,
                deadline,
                limits,
                Some(stem.to_owned()),
                entry_file.clone(),
                None,
            ) {
                return Err(err);
            }
            let display = state.borrow().display.clone();
            let (message, location) = extract_caught(&ctx, caught, &display, &heap);
            return Err(make_err(message, location));
        }

        if !heap.hold(entry_source.len()) {
            return Err(make_err(
                format!(
                    "middleware exceeded the {} MiB memory limit",
                    limits.memory >> 20
                ),
                None,
            ));
        }

        state.borrow_mut().declaring = true;
        let declared = Module::declare(ctx.clone(), entry_key.as_str(), entry_source).catch(&ctx);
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
                    Some(stem.to_owned()),
                    entry_file.clone(),
                    None,
                ) {
                    return Err(err);
                }
                let display = state.borrow().display.clone();
                let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                return Err(make_err(message, location));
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
                    Some(stem.to_owned()),
                    entry_file.clone(),
                    None,
                ) {
                    return Err(err);
                }
                let display = state.borrow().display.clone();
                let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                return Err(make_err(message, location));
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
            Some(stem.to_owned()),
            entry_file.clone(),
            None,
        ) {
            return Err(err);
        }

        match eval_promise.state() {
            PromiseState::Pending => {
                return Err(make_err(
                    "launch middleware cannot use top-level await".to_owned(),
                    None,
                ));
            }
            PromiseState::Rejected => {
                let display = state.borrow().display.clone();
                let (message, location) =
                    match eval_promise.result::<JsValue>().map(|res| res.catch(&ctx)) {
                        Some(Ok(val)) => extract_exception(&ctx, val, &display, &heap),
                        Some(Err(caught)) => extract_caught(&ctx, caught, &display, &heap),
                        None => ("middleware module evaluation failed".to_owned(), None),
                    };
                if let Some(err) = cap_error(
                    &heap,
                    &interrupted,
                    deadline,
                    limits,
                    Some(stem.to_owned()),
                    entry_file.clone(),
                    location.clone(),
                ) {
                    return Err(err);
                }
                return Err(make_err(message, location));
            }
            PromiseState::Resolved => {}
        }

        let ns = evaluated.namespace().catch(&ctx).map_err(|caught| {
            let display = state.borrow().display.clone();
            let (message, location) = extract_caught(&ctx, caught, &display, &heap);
            make_err(message, location)
        })?;
        let has_default = ns.contains_key("default").catch(&ctx).map_err(|caught| {
            let display = state.borrow().display.clone();
            let (message, location) = extract_caught(&ctx, caught, &display, &heap);
            make_err(message, location)
        })?;
        if !has_default {
            return Err(make_err(NO_DEFAULT_MSG.to_owned(), None));
        }
        let default = ns
            .get::<_, JsValue>("default")
            .catch(&ctx)
            .map_err(|caught| {
                let display = state.borrow().display.clone();
                let (message, location) = extract_caught(&ctx, caught, &display, &heap);
                make_err(message, location)
            })?;
        if !default.is_function() {
            return Err(make_err(NOT_FUNCTION_MSG.to_owned(), None));
        }
        Ok(())
    });

    load_result?;

    let display = state.borrow().display.clone();
    if let Some(err) = pump_jobs(&env, deadline, limits, &display, Some(stem), &entry_file) {
        if let Some(fault) = state.borrow_mut().fault.take() {
            return Err(fault);
        }
        return Err(err);
    }
    if let Some(fault) = state.borrow_mut().fault.take() {
        return Err(fault);
    }

    let final_state = state.borrow();
    snapshot.files = final_state.files.clone();
    snapshot.aliases = final_state.aliases.clone();
    snapshot.display = final_state.display.clone();

    Ok(EntrySpec {
        stem: stem.to_owned(),
        rel: entry_rel,
        file: entry_file,
    })
}

pub(super) fn load_chain(
    dir: &Path,
    stems: &[String],
    limits: Limits,
) -> Result<Chain, ChainError> {
    if stems.is_empty() {
        return Ok(Chain::empty());
    }
    let mut snapshot = DiskSnapshot::default();
    let mut entries = Vec::with_capacity(stems.len());
    for stem in stems {
        let entry = load_one_stem(dir, stem, limits, &mut snapshot)?;
        entries.push(entry);
    }
    Ok(Chain {
        entries,
        files: snapshot.files,
        aliases: snapshot.aliases,
        display: snapshot.display,
    })
}

fn check_file(dir: &Path, stem: &str, limits: Limits) -> LoadCheck {
    let file = dir.join(format!("{stem}.js"));
    let mut snapshot = DiskSnapshot::default();
    let error = load_one_stem(dir, stem, limits, &mut snapshot).err();
    LoadCheck {
        stem: stem.to_owned(),
        file,
        error,
    }
}

pub(super) fn check_chain(dir: &Path, stems: &[String], limits: Limits) -> Vec<LoadCheck> {
    stems
        .iter()
        .map(|stem| check_file(dir, stem, limits))
        .collect()
}
