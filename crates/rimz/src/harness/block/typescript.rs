//! The TypeScript declarations `rimz workflow types` prints for the globals of a workflow
//! script. Each block's object, its result, and the failure are printed from their schemas, so
//! a field added to a block shows here without a second edit.

use serde_json::{Map, Value};

use super::{
    Agent, Block, BlockName, Cause, Failure, Now, Schedule, Shell, Sleep, Team, Watch, Workflow,
    schema,
};

const GLOBALS_HEAD: &str = "\
// The globals of a RimZ workflow script, printed by `rimz workflow types`.
//
// A workflow script is an ES module:
//   export const meta = { name: '...', description: '...' }
//   export default async function () { ... }
// Helpers in the workflow directory can be imported statically with `./` or `../` paths
// and reach the same globals as the entry file.

/** What the start passed, or `undefined`. */
declare const args: any;

/** The text of a file of the workflow's directory; a path that leaves the directory is refused. */
declare function file(path: string): string;

/**
 * Reads `path` from the workflow's directory as `file` does, and appends `data` as indented JSON
 * (`file(path) + '\\n\\n' + JSON.stringify(data, null, 2)`), or returns `file(path)` alone when
 * `data` is `undefined`. Throws when `data` is given and `JSON.stringify` yields no text.
 */
declare function brief(path: string, data?: unknown): string;

/**
 * Runs every item through the stages in turn and gives one result per item, in the order of
 * the items. A stage is called with the result of the stage before it (the item itself, for the
 * first stage), the item, and its index. Waits for every lane to settle, then throws the first
 * failure in item order.
 */
declare function pipeline<T>(
  items: T[],
  stage: (previous: any, item: T, index: number) => unknown,
  ...stages: ((previous: any, item: T, index: number) => unknown)[]
): Promise<any[]>;

/**
 * Calls every task and gives their results in the order of the list. Waits for every task to
 * settle, then throws the first failure in list order.
 */
declare function parallel(tasks: (() => unknown)[]): Promise<any[]>;
";

const GLOBALS_TAIL: &str = "\
/**
 * Returns a `.catch(...)` handler that calls `handler(failure)` for a block `Failure` whose
 * `cause` is among `causes` (one catchable cause or a list of one or more), and rethrows anything
 * else unchanged (failures of other causes and plain script errors included). Throws at the call
 * for an unknown cause, an empty list, or a non-function `handler`. Throws if `handler` returns or
 * resolves to the failure itself. It makes no call.
 */
declare function onCause<T>(
  causes: CallCause | readonly CallCause[],
  handler: (failure: Failure) => T,
): (failure: unknown) => T;

/**
 * Returns a limiter `withSlot(fn)` over `slots`: a positive whole number of anonymous slots (`0`
 * to `slots - 1`) or a list of one or more distinct slot names. Each `withSlot(fn)` waits for a
 * free slot (taken in list order), calls `fn(slot)`, and hands the slot straight to the longest
 * waiter when `fn` settles, a throw included. Throws at the call for any other `slots`. It makes
 * no call.
 */
declare function pool(slots: number): <T>(fn: (slot: number) => T | Promise<T>) => Promise<T>;
declare function pool<S extends string>(
  slots: readonly S[],
): <T>(fn: (slot: S) => T | Promise<T>) => Promise<T>;

/**
 * Runs each item's `lane(item, deps)` once every item named in its `after` list has settled,
 * passing their results in `after` order, and gives the results in item order. Lanes with no
 * dependencies start in item order. A lane that throws fails its dependents with the same value
 * (the first failed dependency in `after` order) without running them. Like `parallel`, waits for
 * every lane to settle, then throws the first failure in item order. `id` defaults to
 * `item => item.id` and `after` to `item => item.after ?? []`. Throws before any lane runs for a
 * non-text or duplicate id, a non-list `after`, an unknown dependency id, or a cycle.
 */
declare function dag<T>(
  items: readonly T[],
  lane: (item: T, deps: any[]) => unknown,
  options?: { id?: (item: T) => string; after?: (item: T) => readonly string[] },
): Promise<any[]>;

/**
 * Runs the executable file `path` inside the workflow's directory as a `shell` call
 * (`\"$RIMZ_WORKFLOW_FILES\"/<path>` followed by each word, shell-quoted (a plain word stays bare)
 * and joined by single spaces; RimZ names no runner, so the file must be executable and name its
 * own runner on its first line) and parses the stdout the result carries (the last 64 KiB of
 * stdout) as one JSON object whose `outcome` is text and among `options.outcomes`. Fails as a
 * `shell` `Failure` of cause `invalid` at the call's step when stdout is not such an object; a
 * failed command (`exit`, `timeout`, and the rest) passes through unchanged. `outcomes` does not
 * enter the `shell` call or its digest. Throws before any call is numbered for a one-file
 * workflow, a path that leaves the workflow directory, non-text or non-finite words, missing or
 * malformed `outcomes`, or a `command` in `options`.
 */
declare function check<O extends string = string>(
  path: string,
  words: readonly (string | number)[],
  options: {
    outcomes: readonly O[];
    input?: Record<string, unknown>;
    timeout?: string;
    label?: string;
    cwd?: string;
  },
): Promise<{ outcome: O; [key: string]: any }>;

/**
 * The milliseconds of a duration in the grammar `timeout` takes (`90s`, `30m`, `2h`, `3d`);
 * one that does not parse throws. It makes no call.
 */
declare function ms(duration: string): number;

/**
 * Whether a condition in the grammar `watch` takes reads true over `readings`, decided as a
 * watch decides it: three-valued, `null` for unknown. A key absent or `null` is not read, so
 * `unread || true` is true, `false && unread` false, and `!unread` unknown. A condition that
 * does not parse throws. It makes no call.
 */
declare function reads(when: string, readings: Record<string, string | null>): boolean | null;

/**
 * Names the run's stage from here until the next `phase`, and each call made after it carries
 * the title. It makes no call and gives nothing back.
 */
declare function phase(title: string): void;

/** Shows one narrator line among the run's calls. It makes no call and gives nothing back. */
declare function log(message: string): void;

/**
 * Returns a plain object of `failure`'s own enumerable fields without `stdout` (`output` kept),
 * filling `reason` from `message` when absent. Non-objects, `null` included, give
 * `{ reason: String(failure) }`. It makes no call.
 */
declare function describe(failure: unknown): Record<string, unknown>;

/**
 * Watches until a case of `list` wins, and gives its `outcome` with the readings of the look it
 * won on. The first case in order whose `when` reads true wins. A case with no `outcome` waits:
 * while it reads true, no case after it wins. A case with `for` wins once that long passes
 * without it reading false or a case before it reading true, so an unread stretch counts, and a
 * look after the hold still has it win. `label` and `cwd` go to each watch; `timeout` is one
 * deadline for the whole call, read with a `now` call before each watch, and does not pause for
 * a user wait. A list it cannot decide throws before any call.
 */
declare function cases(
  list: Case[],
  options?: { label?: string; cwd?: string; timeout?: string },
): Promise<CasesResult>;

/** One case of `cases`. */
interface Case {
  /** A condition in the grammar `watch` takes. */
  when: string;
  /** What `cases` gives when this case wins; a case without one waits. */
  outcome?: string;
  /** How long the case must go without reading false, or a case before it true, to win (`30m`). */
  for?: string;
}

/** What `cases` gives. */
interface CasesResult {
  /** The `outcome` of the case that won. */
  outcome: string;
  /** The reading of each key the condition names, at the look the case won on: `null` unread. */
  readings: Record<string, string | null>;
}

/**
 * Calls `probe()` until `until(result)` is true, sleeping `every` (a duration such as `5m`)
 * between misses, and gives that result. With `timeout`, one deadline for the whole call is set
 * from a `now` call at entry, each miss reads `now` and cuts the last sleep to what is left
 * (rounded up to whole seconds), and running out throws a `Failure` with cause `timeout` (which
 * `onCause('timeout', ...)` catches) at that first `now` call's step; the deadline does not
 * pause for a user wait. A failure of `probe` propagates untouched. Bad options throw before any
 * call.
 */
declare function poll<T>(
  probe: () => T | Promise<T>,
  options: { until: (result: T) => boolean; every: string; timeout?: string },
): Promise<T>;
";

/// The declarations of every global a workflow script reaches: `args`, `file`, `brief`,
/// `pipeline`, `parallel`, `onCause`, `pool`, `dag`, `check`, `ms`, `reads`, `phase`, `log`,
/// `describe`, `cases`, `poll`, the eight blocks and their objects and results, and the failure a
/// call throws.
pub fn typescript() -> String {
    let mut out = String::from(GLOBALS_HEAD);
    out.push('\n');
    declare_call_cause(&mut out);
    out.push('\n');
    out.push_str(GLOBALS_TAIL);
    declare_block::<Agent>(&mut out);
    declare_block::<Team>(&mut out);
    declare_block::<Shell>(&mut out);
    declare_block::<Watch>(&mut out);
    declare_block::<Workflow>(&mut out);
    declare_block::<Schedule>(&mut out);
    declare_block::<Now>(&mut out);
    declare_block::<Sleep>(&mut out);
    let mut failure = schema::<Failure>();
    // `schema()` drops `null` from optional fields, while a `poll` timeout throws `block: null`.
    if let Some(values) = failure
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .and_then(|properties| properties.get_mut("block"))
        .and_then(Value::as_object_mut)
        .and_then(|block| block.get_mut("enum"))
        .and_then(Value::as_array_mut)
    {
        values.push(Value::Null);
    }
    out.push('\n');
    doc(&mut out, &failure, "");
    interface(&mut out, "Failure", &failure, " extends Error");
    out
}

fn declare_call_cause(out: &mut String) {
    let causes: Vec<String> = Cause::catchable()
        .iter()
        .map(|cause| format!("\"{}\"", cause.as_str()))
        .collect();
    out.push_str("/** A cause a call can fail with and `onCause` can catch. */\n");
    out.push_str(&format!("type CallCause = {};\n", causes.join(" | ")));
}

/// A block's function, its object without the fields a script may not pass, and its result.
fn declare_block<B: Block>(out: &mut String) {
    let name = B::NAME.as_str();
    let object = pascal(name);
    let mut object_schema = schema::<B>();
    if let Some(properties) = object_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        properties.retain(|field, _| !B::SCRIPT_REFUSED.contains(&field.as_str()));
    }
    let result_schema = schema::<B::Result>();
    let result = if result_schema.get("properties").is_some() {
        format!("{object}Result")
    } else {
        match type_of(&result_schema, "").as_str() {
            "unknown" => "any".to_owned(),
            known => known.to_owned(),
        }
    };
    out.push('\n');
    doc(out, &object_schema, "");
    if B::BARE {
        out.push_str(&format!("declare function {name}(): Promise<{result}>;\n"));
        return;
    }
    if B::NAME == BlockName::Sleep {
        out.push_str(&format!(
            "declare function {name}(duration: string): Promise<{result}>;\n"
        ));
        return;
    }
    if B::NAME == BlockName::Workflow {
        out.push_str(&format!(
            "declare function {name}(block: {object}): Promise<{result}>;\n"
        ));
        out.push('\n');
        one_of_object(
            out,
            &object,
            &mut object_schema,
            &["name", "path", "script"],
        );
        return;
    }
    if B::NAME == BlockName::Agent {
        out.push_str(&format!(
            "declare function {name}(block: {object} & {{ schema: string }}): Promise<any>;\n"
        ));
    }
    out.push_str(&format!(
        "declare function {name}(block: {object}): Promise<{result}>;\n"
    ));
    out.push('\n');
    interface(out, &object, &object_schema, "");
    if result != "any" {
        out.push('\n');
        interface(out, &result, &result_schema, "");
    }
}

fn interface(out: &mut String, name: &str, schema: &Value, extends: &str) {
    out.push_str(&format!("interface {name}{extends} "));
    out.push_str(&object_type(schema, ""));
    out.push('\n');
}

/// A type alias whose object requires exactly one of `exclusive` (forbidding the others with
/// `never`) and intersects it with the remaining properties of `schema`.
fn one_of_object(out: &mut String, name: &str, schema: &mut Value, exclusive: &[&str]) {
    let mut arms = Vec::with_capacity(exclusive.len());
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for &field in exclusive {
            if let Some(property) = properties.remove(field) {
                arms.push((field, property));
            }
        }
    }
    out.push_str(&format!("type {name} = (\n"));
    for (field, property) in &arms {
        out.push_str("  | {\n");
        doc(out, property, "      ");
        out.push_str(&format!(
            "      {field}: {};\n",
            type_of(property, "      ")
        ));
        for (other, _) in &arms {
            if other != field {
                out.push_str(&format!("      {other}?: never;\n"));
            }
        }
        out.push_str("    }\n");
    }
    out.push_str(") & ");
    out.push_str(&object_type(schema, ""));
    out.push_str(";\n");
}

/// A schema's `description` as a doc comment at `indent`.
fn doc(out: &mut String, schema: &Value, indent: &str) {
    let Some(description) = schema.get("description").and_then(Value::as_str) else {
        return;
    };
    if !description.contains('\n') {
        out.push_str(&format!("{indent}/** {description} */\n"));
        return;
    }
    out.push_str(&format!("{indent}/**\n"));
    for line in description.lines() {
        out.push_str(format!("{indent} * {line}").trim_end());
        out.push('\n');
    }
    out.push_str(&format!("{indent} */\n"));
}

/// An object schema with properties as a type literal: the required fields first, in the
/// order the schema requires them, then the optional ones in the schema's order.
fn object_type(schema: &Value, indent: &str) -> String {
    let empty = Map::new();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|field| properties.contains_key(*field))
        .collect();
    let optional = properties
        .keys()
        .map(String::as_str)
        .filter(|field| !required.contains(field));
    let inner = format!("{indent}  ");
    let mut out = String::from("{\n");
    for field in required.iter().copied().chain(optional) {
        let property = &properties[field];
        doc(&mut out, property, &inner);
        let mark = if required.contains(&field) { "" } else { "?" };
        out.push_str(&format!(
            "{inner}{field}{mark}: {};\n",
            type_of(property, &inner)
        ));
    }
    out.push_str(&format!("{indent}}}"));
    out
}

fn type_of(schema: &Value, indent: &str) -> String {
    let Some(map) = schema.as_object() else {
        return "unknown".to_owned();
    };
    if let Some(values) = map.get("enum").and_then(Value::as_array) {
        let values: Vec<String> = values.iter().map(Value::to_string).collect();
        return values.join(" | ");
    }
    match map.get("type") {
        Some(Value::Array(kinds)) => kinds
            .iter()
            .map(|kind| kind_type(schema, kind.as_str(), indent))
            .collect::<Vec<_>>()
            .join(" | "),
        kind => kind_type(schema, kind.and_then(Value::as_str), indent),
    }
}

/// The type of `schema` read as the one JSON type `kind`.
fn kind_type(schema: &Value, kind: Option<&str>, indent: &str) -> String {
    let Some(map) = schema.as_object() else {
        return "unknown".to_owned();
    };
    match kind {
        Some("null") => "null".to_owned(),
        Some("string") => "string".to_owned(),
        Some("integer" | "number") => "number".to_owned(),
        Some("boolean") => "boolean".to_owned(),
        Some("array") => {
            let item = map
                .get("items")
                .map_or_else(|| "unknown".to_owned(), |items| type_of(items, indent));
            if item.contains(' ') && !item.starts_with('{') {
                format!("({item})[]")
            } else {
                format!("{item}[]")
            }
        }
        Some("object") if map.contains_key("properties") => object_type(schema, indent),
        Some("object") => {
            let value = map
                .get("additionalProperties")
                .map_or_else(|| "unknown".to_owned(), |value| type_of(value, indent));
            format!("Record<string, {value}>")
        }
        _ => "unknown".to_owned(),
    }
}

fn pascal(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}
