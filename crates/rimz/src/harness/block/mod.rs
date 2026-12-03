//! The eight blocks a workflow script calls: one Rust type, one schema, and one parser per
//! block, each block's result, and the one failure a call that did not end as asked gives in
//! place of a result. Beside them, the two field grammars a script also reads by hand: a
//! duration (`ms`) and a condition's truth over readings (`reads`).
//!
//! The parser knows its caller: a script awaits its calls, so the fields that tell RimZ when to
//! wake a calling agent are refused there. A field grammar this module cannot reach without
//! the loop scheduler (a `schedule` block's `cron` value) is checked by the booking.
//!
//! A doc on a block's type or one of its fields is also the text `rimz workflow types` prints,
//! which `tests::the_types_are_stable` pins: a change to one accepts that snapshot in the same
//! commit, and a note for maintainers goes in a `//` comment instead.

use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use crate::harness::when::WhenExpr;
use crate::utils::time::OnceAt;

mod template;
mod typescript;

pub use template::template;
pub use typescript::typescript;

/// Who made a call: an agent through its MCP tool, or a workflow script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    Tool,
    Script,
}

/// The name of a block, which is also the name of its script function and, for every block but
/// `now` and `sleep`, of its tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum BlockName {
    Agent,
    Team,
    Shell,
    Watch,
    Workflow,
    Schedule,
    Now,
    Sleep,
}

impl BlockName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Team => "team",
            Self::Shell => "shell",
            Self::Watch => "watch",
            Self::Workflow => "workflow",
            Self::Schedule => "schedule",
            Self::Now => "now",
            Self::Sleep => "sleep",
        }
    }
}

/// One block: its object, the fields a script may not pass, and its result.
pub(crate) trait Block: DeserializeOwned + JsonSchema {
    const NAME: BlockName;
    /// Fields that tell RimZ when to wake a calling agent, or that belong to a script's own run;
    /// a script awaits its calls, so the parser refuses these from one.
    const SCRIPT_REFUSED: &'static [&'static str] = &[];
    /// A block with no fields: a script calls it bare, as `now()`, and its call's object is `{}`.
    const BARE: bool = false;
    /// What an awaited call gives.
    type Result: JsonSchema;

    /// Why an object that fits the block's shape still cannot run.
    fn refusal(&self, caller: Caller) -> Option<String>;
}

/// Parse a block's object for `caller`: the typed block, or the sentence that refuses it.
pub(crate) fn parse<B: Block>(object: Value, caller: Caller) -> Result<B, String> {
    let Value::Object(fields) = &object else {
        return Err(format!(
            "a `{}` block is one object of named fields",
            B::NAME.as_str()
        ));
    };
    if caller == Caller::Script
        && let Some(field) = B::SCRIPT_REFUSED
            .iter()
            .find(|field| fields.get(**field).is_some_and(|value| !value.is_null()))
    {
        return Err(format!(
            "a script awaits its calls and owns its run, so its `{}` does not take `{field}`",
            B::NAME.as_str()
        ));
    }
    let block = serde_json::from_value::<B>(object).map_err(|error| error.to_string())?;
    match block.refusal(caller) {
        Some(reason) => Err(reason),
        None => Ok(block),
    }
}

/// Lowercase hex SHA-256 over the block's name, a newline, and the canonical JSON of the
/// object it was called with (keys sorted at every depth), so a call's digest covers everything
/// it passed, a prompt's text included.
pub(in crate::harness) fn digest(block: BlockName, object: &Value) -> String {
    let mut text = format!("{}\n", block.as_str());
    write_canonical(&mut text, object);
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// The field that tells one call of a block from another, as `rimz workflow try` and a run's
/// answer log show it.
pub fn summary(block: BlockName, object: &Value) -> String {
    let field = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or_default();
    match block {
        BlockName::Agent => match object.get("name").and_then(Value::as_str) {
            Some(name) => format!("{} ({name})", field("profile")),
            None => field("profile").to_owned(),
        },
        BlockName::Team => field("team").to_owned(),
        BlockName::Shell => field("command").to_owned(),
        BlockName::Watch => match object.get("timeout").and_then(Value::as_str) {
            Some(timeout) => format!("{} (timeout {timeout})", field("when")),
            None => field("when").to_owned(),
        },
        BlockName::Workflow => match (
            object.get("name").and_then(Value::as_str),
            object.get("path").and_then(Value::as_str),
            object.get("script").and_then(Value::as_str),
        ) {
            (Some(name), None, None) => format!("name {name}"),
            (None, Some(path), None) => format!("path {path}"),
            (None, None, Some(script)) => format!("script {script}"),
            _ => String::new(),
        },
        BlockName::Schedule => field("name").to_owned(),
        BlockName::Now => String::new(),
        BlockName::Sleep => field("for").to_owned(),
    }
}

fn write_canonical(out: &mut String, value: &Value) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            out.push('{');
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(out, value);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(out, item);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// The draft-07 schema of `T`, inlined, with an optional field's `null` dropped: a caller
/// omits a field rather than passing `null`. A value that holds `null` (a map's) keeps it.
/// Every MCP tool's input schema is made here too, a tool's arguments that are no block's
/// included.
pub(crate) fn schema<T: JsonSchema>() -> Value {
    let mut schema = schemars::generate::SchemaSettings::draft07()
        .with(|settings| {
            settings.inline_subschemas = true;
            settings.meta_schema = None;
        })
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    if let Some(root) = schema.as_object_mut() {
        root.remove("title");
    }
    drop_null(&mut schema);
    schema
}

fn drop_null(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(fields)) = map.get_mut("properties") {
                fields.values_mut().for_each(drop_field_null);
            }
            map.values_mut().for_each(drop_null);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_null),
        _ => {}
    }
}

fn drop_field_null(field: &mut Value) {
    let Value::Object(map) = field else {
        return;
    };
    if let Some(Value::Array(types)) = map.get_mut("type") {
        types.retain(|kind| kind != "null");
        if let [only] = types.as_slice() {
            let only = only.clone();
            map.insert("type".to_owned(), only);
        }
    }
    if let Some(Value::Array(values)) = map.get_mut("enum") {
        values.retain(|value| !value.is_null());
    }
}

/// Launches one agent: one seat, never a team. Without a place (`worktree` or `cwd`) it works
/// in its body's base (the run's checkout, or the enclosing `workflow` call's `cwd`). A script's
/// call resolves when a staying agent's session has closed, a rest's included, or when a
/// `stay: false` agent finishes a turn with nothing owed. A script's call with a `worktree`
/// enters that worktree as it is, whatever `existing` it passes.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// Agent profile, registered provider kind or launch variant, or `team.role`; one seat,
    /// never a team.
    pub profile: String,
    /// The brief: the agent's first turn.
    pub prompt: String,
    /// Label for `tasks` and the sidebar, 3 to 5 words.
    pub description: Option<String>,
    /// Distinct handle when the channel already holds this profile's, the caller's own included.
    pub name: Option<String>,
    /// Inherit this profile or provider kind below the launched profile; omit unless the user
    /// asks.
    pub agent: Option<String>,
    /// Kebab-case worktree name (at most two words); not with `cwd`. A new one branches from
    /// `agents.worktree.base` when set, else from the `HEAD` of the main checkout; a `team.role`
    /// branches as its team does. For a pull request, name the tree `rimz worktree new --from-pr`
    /// made.
    pub worktree: Option<String>,
    /// `worktree` only: start a new session in an existing worktree that holds work (uncommitted
    /// files, or commits neither the trunk, its upstream, nor its pull request head has), which
    /// is otherwise refused.
    #[serde(default)]
    pub existing: bool,
    /// Existing directory to work in; relative paths read against the caller's base (an agent's
    /// session start directory, or a script body's base).
    pub cwd: Option<PathBuf>,
    /// `true` or `"true"` (the default): the agent stays in the room after its first turn until
    /// it is closed. `false` or `"false"`: one task, and it closes once a turn ends with nothing
    /// owed (no open ask, wait, subagent, team, workflow, queued prompt, or missing schema answer,
    /// after any report goes out). A duration (`"10m"`, at most `365d`): it stays, and once its
    /// first turn has ended it closes after resting that long, unless a prompt the user types
    /// withdraws the close.
    #[serde(default)]
    pub stay: Stay,
    /// JSON Schema the agent's answer must fit, over `type`, `required`, `properties`,
    /// `enum`, and `items` only. The agent is told how to hand the answer in, and the
    /// answer stands in for its last message in `join`, any report, and the call's result.
    pub schema: Option<Map<String, Value>>,
    /// Stop the agent after this long (`90m`, `2h`, `3d`), staying or not: `join`, any report,
    /// and a script's call read timed out. A script's call pauses this clock while the agent
    /// waits on the user; the MCP tool's clock runs from launch without pausing. None by default.
    pub timeout: Option<String>,
    /// Ask for an `AGENT_REPORT` when the agent settles (`true`), or suppress a `stay: false`
    /// run's report (`false`). Absent follows `stay`: staying agents send no report, while
    /// `stay: false` reports by default.
    pub report: Option<bool>,
}

/// How long a launched agent stays: until it is closed, until its turn ends, or until it has
/// rested a duration after its first turn ends. A tool or a script spells it `true`, `false`,
/// or a duration, each also as a string; `rimz agents --stay` parses the same strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stay {
    #[default]
    UntilStopped,
    TurnEnd,
    Rest(std::time::Duration),
}

impl Stay {
    /// The rest a `Rest` stay closes after.
    pub(crate) fn rest(self) -> Option<std::time::Duration> {
        match self {
            Self::Rest(rest) => Some(rest),
            Self::UntilStopped | Self::TurnEnd => None,
        }
    }
}

const STAY_FORMS: &str = "`true`, `false`, or a rest such as `10m`";

impl std::str::FromStr for Stay {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, String> {
        match raw {
            "true" => return Ok(Self::UntilStopped),
            "false" => return Ok(Self::TurnEnd),
            _ => {}
        }
        match crate::harness::duration::duration(raw) {
            Ok(rest) if rest.is_zero() => Err(format!(
                "a rest of `{raw}` closes at the turn end; pass `false` for that"
            )),
            Ok(rest) => Ok(Self::Rest(rest)),
            Err(error) => Err(format!("expected {STAY_FORMS}: {error}")),
        }
    }
}

impl Serialize for Stay {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::UntilStopped => serializer.serialize_bool(true),
            Self::TurnEnd => serializer.serialize_bool(false),
            Self::Rest(rest) => {
                serializer.serialize_str(&crate::utils::time::format_duration_compact(*rest))
            }
        }
    }
}

impl<'de> Deserialize<'de> for Stay {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StayVisitor;

        impl serde::de::Visitor<'_> for StayVisitor {
            type Value = Stay;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str(STAY_FORMS)
            }

            fn visit_bool<E: serde::de::Error>(self, stays: bool) -> Result<Stay, E> {
                Ok(if stays {
                    Stay::UntilStopped
                } else {
                    Stay::TurnEnd
                })
            }

            fn visit_str<E: serde::de::Error>(self, raw: &str) -> Result<Stay, E> {
                raw.parse()
                    .map_err(|error| E::custom(format!("`stay` `{raw}`: {error}")))
            }
        }

        deserializer.deserialize_any(StayVisitor)
    }
}

/// A boolean or a string, written by hand: a derived union renders an `anyOf`, which no tool
/// schema carries.
impl JsonSchema for Stay {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Stay".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({"type": ["boolean", "string"]})
    }
}

/// What an agent's call gives without a `schema`; with one, the answer it handed in.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentResult {
    /// The agent's last message.
    pub report: String,
    /// The agent's handle.
    pub handle: String,
}

/// Launches a configured team on a brief, which goes to its leader; the call resolves the first
/// time the team's board is done. A script's call enters that `worktree` as it is, whatever
/// `existing` it passes.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Team {
    /// Configured team to launch.
    pub team: String,
    /// The brief, delivered to the team's leader.
    pub prompt: String,
    /// Kebab-case worktree name (at most two words). A new one branches from
    /// `agents.worktree.base` when set, else from origin's default branch fetched at launch (or
    /// `HEAD` with no origin). For a pull request, name the tree `rimz worktree new --from-pr`
    /// made.
    pub worktree: String,
    /// Start new sessions in an existing worktree that holds work (uncommitted files, or commits
    /// neither the trunk, its upstream, nor its pull request head has), which is otherwise
    /// refused.
    #[serde(default)]
    pub existing: bool,
    /// Label each seat carries in the sidebar, a few words; `tasks` shows the team's goal.
    pub description: Option<String>,
    /// Stop every seat this launch opened after this long (`90m`, `2h`, `3d`): `join`, any
    /// report, and a script's call read timed out. A script's call pauses this clock while any
    /// seat waits on the user; the MCP tool's clock runs from launch without pausing. None by
    /// default.
    pub timeout: Option<String>,
    /// Ask for a `TEAM_REPORT` each time the team's board reaches `Done` (`true`). Absent or
    /// `false`: no report is sent; read the result with `join`.
    pub report: Option<bool>,
}

/// What a team's call gives.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TeamResult {
    /// The leader's last message.
    pub report: String,
}

/// Which ending of a command wakes the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum On {
    Fail,
    Success,
}

/// Runs one command; a nonzero exit fails the call with cause `exit`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Shell {
    /// The whole command as one string, run once through POSIX `sh -c` with stdin closed, stdout
    /// and stderr going to the shell's output file.
    pub command: String,
    /// What you will do on waking, one line, cut past 60 characters.
    pub label: Option<String>,
    /// A JSON object the command reads as `input` from the `context.json` in the directory
    /// `RIMZ_WORKFLOW_DIR` names to it.
    pub input: Option<Map<String, Value>>,
    /// Wake only on this outcome (default either; `fail` for a server left running).
    pub on: Option<On>,
    /// Repeating status interval while the command runs, whatever `on` says (never a stop); 20m
    /// when absent.
    pub check_in: Option<String>,
    /// Directory to run in; relative paths read against, and omitting defaults to, the caller's
    /// base (an agent's session start directory, or a script body's base).
    pub cwd: Option<PathBuf>,
    /// Kill the command and every process it started after this long (`90m`, `2h`, `3d`):
    /// its outcome reads timed out, and a script's call fails with `timeout`. None by default.
    pub timeout: Option<String>,
}

/// What a command's call gives.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShellResult {
    /// The exit code, `0`.
    pub code: i32,
    /// What the command printed, up to a cap.
    pub stdout: String,
    /// The path of the log that holds everything it printed.
    pub output: String,
}

/// Waits until a condition reads true, already true when called included.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    /// A condition, firing once it reads true, already true when set included.
    pub when: String,
    /// What you will do on waking, one line, cut past 60 characters; the wake carries only what
    /// fired.
    pub label: Option<String>,
    /// One still-not-met notice after this long (never a stop); 30m when absent.
    pub check_in: Option<String>,
    /// Directory to arm in, whose branch bare forge terms read; relative paths read against, and
    /// omitting defaults to, the caller's base (an agent's session start directory, or a script
    /// body's base).
    pub cwd: Option<PathBuf>,
    /// Stop watching after this long (`90m`, `2h`, `3d`): one wake names the timeout, and a
    /// script's call fails with `timeout`. None by default.
    pub timeout: Option<String>,
}

/// What a watch's call gives.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WatchResult {
    /// The reading of each key the condition names, at the look that read it true: `null` for a
    /// key that look had not read.
    pub readings: BTreeMap<String, Option<String>>,
}

/// Which workflow a `workflow` block names, and its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowTarget<'a> {
    Name(&'a str),
    Path(&'a str),
    Script(&'a str),
}

impl<'a> WorkflowTarget<'a> {
    /// The workflow's name, path, or script text.
    pub(in crate::harness) const fn text(self) -> &'a str {
        match self {
            Self::Name(text) | Self::Path(text) | Self::Script(text) => text,
        }
    }

    const fn field(self) -> &'static str {
        match self {
            Self::Name(_) => "name",
            Self::Path(_) => "path",
            Self::Script(_) => "script",
        }
    }
}

/// Runs a workflow; the call gives what its script returned, and fails with what it threw.
// Read by key, or by a type of their own, where a change of this shape does not stop compiling:
// `summary`, `workflow_run::step::owner`, `cli::workflow_view::render::format_what_ran`, and
// `mcp_tools::schedule::ScriptBookedWorkflow`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the tools and the run steps of later changes read the fields no refusal reads"
)]
pub(in crate::harness) struct Workflow {
    /// Installed workflow name (not a path).
    pub name: Option<String>,
    /// Workflow directory or script file path, absolute or relative to the caller's workflow
    /// directory.
    pub path: Option<String>,
    /// Inline workflow script text.
    pub script: Option<String>,
    /// Any JSON value, which the script reads as the global `args`.
    pub args: Option<Value>,
    /// RimZ-owned worktree to run in, created when missing.
    pub worktree: Option<String>,
    /// Existing directory the called workflow's steps work in unless a step names its own
    /// place: absolute, or relative to the caller's base.
    pub cwd: Option<PathBuf>,
    /// How long the call may take (`8h`, `5d`); pauses while an agent or team step under it waits
    /// on the user. None by default.
    pub timeout: Option<String>,
    /// The run's launch cap.
    pub max_launches: Option<u32>,
    /// When to give up capacity waits: a workflow time (`8h`, `18:00`, `mon 09:00`, a date, a
    /// date-time, or a timestamp).
    pub give_up: Option<String>,
    /// Launch agent steps past every capacity hold.
    #[serde(default)]
    pub skip_capacity: bool,
    /// Send no report when the run ends and do not hold the calling session open.
    #[serde(default)]
    pub detach: bool,
}

/// What fires a booking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleTrigger {
    At,
    Cron,
    When,
}

/// The block a booking launches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleTool {
    Agent,
    Team,
    Workflow,
    Shell,
}

/// What a repeating booking does about a trigger during a live fire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleOverlap {
    Skip,
    Coalesce,
    Queue,
    Replace,
    Allow,
}

/// Books a launch or a command for later; the call gives the booking's id at once, and a message
/// follows each fire.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// Booking name; reusing a name you hold replaces it (canceling unstarted live runs and
    /// clearing strikes and history), while another starter's name is refused.
    pub name: String,
    /// What fires the booking.
    pub trigger: ScheduleTrigger,
    /// The trigger's argument: for `at`, a delay (`30m`, `2h`) or a clock time (`HH:MM`,
    /// `<weekday> HH:MM`, `YYYY-MM-DD HH:MM`); for `cron`, a five-field expression; for `when`,
    /// a condition, whose fire appends its evidence line to the launched prompt.
    pub value: String,
    /// What each fire launches, or `shell` for a command it runs.
    pub tool: ScheduleTool,
    /// The object `tool` takes as a call of its own, without `worktree` (pass top-level
    /// `worktree`).
    pub arguments: Map<String, Value>,
    /// `when` only: how long the condition must hold before firing.
    #[serde(rename = "for")]
    pub hold: Option<String>,
    /// `when` only: fire each time the condition comes to hold rather than once (default once).
    #[serde(default)]
    pub repeat: bool,
    /// RimZ-owned worktree for every fire, created from the project root's repository at the
    /// first fire when missing.
    pub worktree: Option<String>,
    /// Repeating triggers only: answer to a trigger during a live fire (`skip` default;
    /// `coalesce` or `queue` hold it, `replace` stops the live fire first, `allow` launches beside
    /// it for `agent` only).
    pub overlap: Option<ScheduleOverlap>,
    /// Message you only on this outcome of a fire (default either): `fail` a nonzero exit, a
    /// timeout, a failed, canceled, or given-up run, a failed launch, or an agent or team that
    /// ends without its report; `success` the rest.
    pub on: Option<On>,
    /// Disable after this many failed fires in a row (default `3`; `0` never); an agent or team
    /// fire fails only when its launch does.
    pub max_strikes: Option<u32>,
}

/// What a booking's call gives.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduleResult {
    /// The booking's id.
    pub id: String,
}

/// The current time, as Unix epoch milliseconds: RimZ reads it and the run's log keeps it as the
/// call's result, so a replay and a resume read the time the first pass read.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::harness) struct Now {}

/// Waits for a duration in the grammar `timeout` takes (`90s`, `15m`, `2h`, `3d`, at most
/// `365d`), then resolves to `null`. Survives restarts of RimZ and of the machine; never pauses
/// for a user wait.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::harness) struct Sleep {
    /// How long to sleep, in the grammar `timeout` takes (`15m`, `2h`, `3d`).
    #[serde(rename = "for")]
    pub duration: String,
}

/// Why a call did not end as asked, or why a run ended without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Cause {
    // A command's nonzero exit.
    Exit,
    // An agent or a team gone with its task unfinished.
    Died,
    Timeout,
    // A launch whose wait for headroom was given up.
    Capacity,
    // An agent whose answers never fit its schema, a call whose object does not fit its block,
    // or a script over a cap.
    Invalid,
    // A replayed call whose block or object differs from the one its log answers.
    Replay,
    // A script that can run no further while no call of it but a `workflow` call is open.
    Stuck,
    // A run that would launch past its launch cap.
    Launches,
    // A run whose script would make a call past its step cap.
    Steps,
}

/// A call that did not end as asked, given in place of its result. In a script every block's
/// failure, a refused object's included, arrives one way: the awaited call throws an `Error`
/// whose own fields are these, so a script tells one failure from another by `cause`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    /// The block whose call failed; `null` for a `poll` timeout, or absent for a run that ended
    /// without a call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<BlockName>,
    /// `exit`, `died`, `timeout`, `capacity`, or `invalid` for a call; `replay`, `stuck`,
    /// `invalid` (a cap of a pass), or a bound of the run (`launches`, `steps`, `timeout`) for a
    /// run that ended without one.
    pub cause: Cause,
    /// What happened, in a sentence.
    pub reason: String,
    /// The call's number in the run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
    /// A command's exit code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    /// What a command printed, up to a cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    /// The path of a command's log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// An agent's handle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exit => "exit",
            Self::Died => "died",
            Self::Timeout => "timeout",
            Self::Capacity => "capacity",
            Self::Invalid => "invalid",
            Self::Replay => "replay",
            Self::Stuck => "stuck",
            Self::Launches => "launches",
            Self::Steps => "steps",
        }
    }

    /// The causes a call can fail with and a workflow script can catch.
    pub(in crate::harness) const fn catchable() -> &'static [Self] {
        &[
            Self::Exit,
            Self::Died,
            Self::Timeout,
            Self::Capacity,
            Self::Invalid,
        ]
    }
}

impl Block for Agent {
    const NAME: BlockName = BlockName::Agent;
    const SCRIPT_REFUSED: &'static [&'static str] = &["report"];
    type Result = AgentResult;

    fn refusal(&self, _caller: Caller) -> Option<String> {
        if let Some(blank) = blank_field(&[("profile", &self.profile), ("prompt", &self.prompt)]) {
            return Some(blank);
        }
        if self.worktree.is_some() && self.cwd.is_some() {
            return Some("give at most one of `worktree` and `cwd`".to_owned());
        }
        if self.existing && self.worktree.is_none() {
            return Some("`existing` needs `worktree`".to_owned());
        }
        blank_worktree(self.worktree.as_deref())
            .or_else(|| {
                self.schema
                    .as_ref()
                    .and_then(|schema| schema_refusal("schema", schema))
            })
            .or_else(|| duration_refusal("timeout", self.timeout.as_deref()))
    }
}

impl Block for Team {
    const NAME: BlockName = BlockName::Team;
    const SCRIPT_REFUSED: &'static [&'static str] = &["report"];
    type Result = TeamResult;

    fn refusal(&self, _caller: Caller) -> Option<String> {
        blank_field(&[
            ("team", &self.team),
            ("prompt", &self.prompt),
            ("worktree", &self.worktree),
        ])
        .or_else(|| duration_refusal("timeout", self.timeout.as_deref()))
    }
}

impl Block for Shell {
    const NAME: BlockName = BlockName::Shell;
    const SCRIPT_REFUSED: &'static [&'static str] = &["on", "check_in"];
    type Result = ShellResult;

    fn refusal(&self, _caller: Caller) -> Option<String> {
        blank_field(&[("command", &self.command)])
            .or_else(|| interval_refusal("check_in", self.check_in.as_deref()))
            .or_else(|| duration_refusal("timeout", self.timeout.as_deref()))
    }
}

impl Block for Watch {
    const NAME: BlockName = BlockName::Watch;
    const SCRIPT_REFUSED: &'static [&'static str] = &["check_in"];
    type Result = WatchResult;

    fn refusal(&self, _caller: Caller) -> Option<String> {
        blank_field(&[("when", &self.when)])
            .or_else(|| when_refusal("when", &self.when))
            .or_else(|| interval_refusal("check_in", self.check_in.as_deref()))
            .or_else(|| duration_refusal("timeout", self.timeout.as_deref()))
    }
}

impl Workflow {
    /// The single workflow target this call names (`name`, `path`, or `script`), or `None` when
    /// none or more than one is set.
    pub(in crate::harness) fn target(&self) -> Option<WorkflowTarget<'_>> {
        match (
            self.name.as_deref(),
            self.path.as_deref(),
            self.script.as_deref(),
        ) {
            (Some(name), None, None) => Some(WorkflowTarget::Name(name)),
            (None, Some(path), None) => Some(WorkflowTarget::Path(path)),
            (None, None, Some(script)) => Some(WorkflowTarget::Script(script)),
            _ => None,
        }
    }
}

impl Block for Workflow {
    const NAME: BlockName = BlockName::Workflow;
    const SCRIPT_REFUSED: &'static [&'static str] = &["worktree", "max_launches", "detach"];
    type Result = Value;

    fn refusal(&self, caller: Caller) -> Option<String> {
        let Some(target) = self.target() else {
            return Some("give exactly one of `name`, `path`, or `script`".to_owned());
        };
        if target.text().trim().is_empty() {
            return Some(format!("`{}` is blank", target.field()));
        }
        if let WorkflowTarget::Name(name) = target {
            let mut components = std::path::Path::new(name).components();
            if !matches!(
                (components.next(), components.next()),
                (Some(std::path::Component::Normal(_)), None)
            ) {
                return Some(
                    "`name` is an installed workflow's name, not a path; pass `path` instead"
                        .to_owned(),
                );
            }
        }
        if caller == Caller::Tool && self.cwd.is_some() {
            return Some(
                "`cwd` belongs to a script's `workflow` call, not a tool or booking".to_owned(),
            );
        }
        if self
            .cwd
            .as_deref()
            .is_some_and(|cwd| cwd.as_os_str().is_empty())
        {
            return Some("`cwd` is blank".to_owned());
        }
        blank_worktree(self.worktree.as_deref())
            .or_else(|| duration_refusal("timeout", self.timeout.as_deref()))
            .or_else(|| {
                let error = crate::harness::duration::parse_when(self.give_up.as_deref()?).err()?;
                Some(format!("`give_up`: {error}"))
            })
    }
}

impl Block for Schedule {
    const NAME: BlockName = BlockName::Schedule;
    type Result = ScheduleResult;

    fn refusal(&self, caller: Caller) -> Option<String> {
        use ScheduleTrigger::{At, Cron, When};
        if let Some(blank) = blank_field(&[("name", &self.name)]) {
            return Some(blank);
        }
        if self.hold.is_some() && self.trigger != When {
            return Some("`for` takes a `when` trigger".to_owned());
        }
        if self.repeat && self.trigger != When {
            return Some("`repeat` takes a `when` trigger".to_owned());
        }
        if self.overlap.is_some() && !self.repeats() {
            return Some("`overlap` takes a repeating trigger".to_owned());
        }
        if let Some(name) = self.worktree.as_deref() {
            if name.trim().is_empty() {
                return Some("`worktree` is blank".to_owned());
            }
            if let Some(reason) =
                flag_refusal("worktree", name).or_else(|| nul_refusal("worktree", Some(name)))
            {
                return Some(reason);
            }
        }
        if let Some(reason) = nul_refusal("value", Some(&self.value))
            .or_else(|| nul_refusal("for", self.hold.as_deref()))
        {
            return Some(reason);
        }
        if self.arguments.contains_key("worktree") {
            return Some("`arguments.worktree`: pass top-level `worktree` instead".to_owned());
        }
        let value_refusal = match self.trigger {
            At => at_refusal("value", &self.value),
            When => when_refusal("value", &self.value),
            // The cron grammar lives with the loop scheduler, which the booking reaches.
            Cron => blank_field(&[("value", &self.value)]),
        };
        value_refusal
            .or_else(|| delay_refusal("for", self.hold.as_deref()))
            .or_else(|| self.carried_refusal(caller))
    }
}

impl Block for Now {
    const NAME: BlockName = BlockName::Now;
    const BARE: bool = true;
    type Result = u64;

    fn refusal(&self, _caller: Caller) -> Option<String> {
        None
    }
}

impl Block for Sleep {
    const NAME: BlockName = BlockName::Sleep;
    type Result = ();

    fn refusal(&self, _caller: Caller) -> Option<String> {
        duration_refusal("for", Some(&self.duration))
    }
}

impl Schedule {
    /// Whether the booking's trigger can fire more than once.
    pub(crate) fn repeats(&self) -> bool {
        self.trigger == ScheduleTrigger::Cron || self.repeat
    }

    /// `arguments`, with top-level `worktree` merged in, as the launch each fire stores. A fire
    /// starts it afresh, outside any script, so it parses as a tool's call. A `shell` call takes
    /// no `worktree`: its fires run the command in the tree the row's own `worktree` names.
    pub(crate) fn booked<B: Booked>(&self) -> Result<B, String> {
        let mut carried = self.arguments.clone();
        if let Some(worktree) = &self.worktree
            && self.tool != ScheduleTool::Shell
        {
            carried.insert("worktree".to_owned(), Value::String(worktree.clone()));
        }
        let booked = B::parse_call(Value::Object(carried)).map_err(carried_reason)?;
        match booked.booking_refusal() {
            Some(reason) => Err(reason),
            None => Ok(booked),
        }
    }

    fn carried_refusal(&self, caller: Caller) -> Option<String> {
        match self.tool {
            ScheduleTool::Agent => self.booked::<Agent>().err(),
            ScheduleTool::Team => self.booked::<Team>().err(),
            // For `Caller::Tool`, `mcp::catalog::parse_schedule` and
            // `mcp_tools::schedule::book_for_run` parse the carried workflow arguments with their
            // own booking types (`WorkflowArgs` and `ScriptBookedWorkflow`), which accept only an
            // installed `name`.
            ScheduleTool::Workflow if caller == Caller::Tool => None,
            ScheduleTool::Workflow => self.booked::<Workflow>().err(),
            ScheduleTool::Shell => self.booked::<Shell>().err(),
        }
    }
}

/// A launch a booking stores for its fires, which pass each of its fields as a word of a `rimz`
/// argv.
pub(crate) trait Booked: Sized {
    /// The carried object, parsed as a call of its own and refused with that call's sentence.
    fn parse_call(object: Value) -> Result<Self, String>;
    /// Why a call that runs on its own cannot ride a fire's stored launch.
    fn booking_refusal(&self) -> Option<String>;
}

impl Booked for Shell {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse(object, Caller::Tool)
    }

    fn booking_refusal(&self) -> Option<String> {
        let unfit = [
            (
                self.input.is_some(),
                "input",
                "a fire runs its command with no input",
            ),
            (
                self.check_in.is_some(),
                "check_in",
                "a fire's command sends no still-running notice; set `timeout` to bound it",
            ),
            (self.on.is_some(), "on", "pass top-level `on`"),
        ];
        if let Some((_, field, reason)) = unfit.iter().find(|(given, ..)| *given) {
            return Some(format!("`arguments.{field}`: {reason}"));
        }
        nul_refusal("arguments.command", Some(&self.command))
            .or_else(|| nul_refusal("arguments.label", self.label.as_deref()))
            .or_else(|| {
                let timeout = crate::harness::duration::duration(self.timeout.as_deref()?).ok()?;
                timeout
                    .is_zero()
                    .then(|| "`arguments.timeout`: must be greater than zero".to_owned())
            })
    }
}

impl Booked for Agent {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse(object, Caller::Tool)
    }

    fn booking_refusal(&self) -> Option<String> {
        if self.report.is_some() {
            return Some(
                "`arguments.report`: a fire's launch always reports to its booker".to_owned(),
            );
        }
        let profile = self.profile.trim();
        nul_refusal("arguments.profile", Some(&self.profile))
            .or_else(|| flag_refusal("arguments.profile", profile))
            .or_else(|| {
                profile
                    .starts_with(['@', '#'])
                    .then(|| "`arguments.profile` is a profile, not an address or scope".to_owned())
            })
            .or_else(|| {
                // `launch` is the verb a launch spec may follow, so a spec named that is a verb too.
                let launches = profile != "launch"
                    && crate::pane::command_is_launch_chrome(&format!(
                        "rimz agents {profile} prompt"
                    ));
                (!launches).then(|| {
                    format!(
                        "`arguments.profile` `{profile}` is a `rimz agents` verb, which a fire's \
                     launch reads in place of a profile"
                    )
                })
            })
            .or_else(|| nul_refusal("arguments.prompt", Some(&self.prompt)))
            .or_else(|| nul_refusal("arguments.description", self.description.as_deref()))
            .or_else(|| nul_refusal("arguments.name", self.name.as_deref()))
            .or_else(|| nul_refusal("arguments.agent", self.agent.as_deref()))
            .or_else(|| {
                let cwd = self.cwd.as_deref().map(|path| path.to_string_lossy());
                nul_refusal("arguments.cwd", cwd.as_deref())
            })
    }
}

impl Booked for Team {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse(object, Caller::Tool)
    }

    fn booking_refusal(&self) -> Option<String> {
        if self.report.is_some() {
            return Some(
                "`arguments.report`: a fire's launch always reports to its booker".to_owned(),
            );
        }
        let team = self.team.trim();
        nul_refusal("arguments.team", Some(&self.team))
            .or_else(|| flag_refusal("arguments.team", team))
            .or_else(|| {
                team.contains('#').then(|| {
                    "`arguments.team` cannot include `#lane`; pass top-level `worktree` instead"
                        .to_owned()
                })
            })
            .or_else(|| nul_refusal("arguments.prompt", Some(&self.prompt)))
            .or_else(|| nul_refusal("arguments.description", self.description.as_deref()))
    }
}

impl Booked for Workflow {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse(object, Caller::Tool)
    }

    fn booking_refusal(&self) -> Option<String> {
        match self.target() {
            Some(WorkflowTarget::Name(_)) | None => None,
            Some(target) => Some(format!(
                "`arguments.{}`: a booked workflow takes an installed `name`",
                target.field()
            )),
        }
    }
}

/// A carried call's refusal, pointed at `arguments`. Top-level `worktree` is merged in before
/// the parse, so a refusal naming it says so, and a list of expected fields drops it.
fn carried_reason(mut reason: String) -> String {
    if let Some((head, tail)) = reason.split_once("expected one of ") {
        let tail = tail.replace(", `worktree`", "").replace("`worktree`, ", "");
        reason = format!("{head}expected one of {tail}");
    }
    if reason.contains("`worktree`") {
        format!("`arguments` (with top-level `worktree`): {reason}")
    } else {
        format!("`arguments`: {reason}")
    }
}

fn blank_field(fields: &[(&str, &String)]) -> Option<String> {
    fields
        .iter()
        .find(|(_, value)| value.trim().is_empty())
        .map(|(field, _)| format!("`{field}` is blank"))
}

fn blank_worktree(worktree: Option<&str>) -> Option<String> {
    worktree
        .is_some_and(|worktree| worktree.trim().is_empty())
        .then(|| "`worktree` is blank".to_owned())
}

/// Why a value a fire's launch passes as a word of its own would read as a flag there.
pub(crate) fn flag_refusal(field: &str, value: &str) -> Option<String> {
    value
        .starts_with('-')
        .then(|| format!("`{field}` starts with `-`, which a fire's launch reads as a flag"))
}

pub(crate) fn nul_refusal(field: &str, value: Option<&str>) -> Option<String> {
    value
        .is_some_and(|value| value.contains('\0'))
        .then(|| format!("`{field}` holds a NUL character, which a fire's launch cannot pass"))
}

/// A duration in the grammar `timeout` and `for` take, in milliseconds: what a script's `ms`
/// gives.
pub(in crate::harness) fn ms(raw: &str) -> Result<u64, String> {
    let duration = crate::harness::duration::duration(raw).map_err(|error| error.to_string())?;
    u64::try_from(duration.as_millis()).map_err(|error| error.to_string())
}

/// The truth of condition `when` over `readings` on the one walk a `watch` fires on, three-valued:
/// none for unknown, and a key absent or `None` is not read. What a script's `reads` gives.
pub(in crate::harness) fn reads(
    when: &str,
    readings: &BTreeMap<String, Option<String>>,
) -> Result<Option<bool>, String> {
    let condition = WhenExpr::parse(&[when.to_owned()]).map_err(|error| error.to_string())?;
    Ok(condition.truth(readings))
}

/// A launch's `timeout` in the grammar the blocks take it: one number and `s`, `m`, `h`, or
/// `d`, at most `365d`. `rimz agents`, `rimz teams`, `rimz shell`, and `rimz watch` parse
/// their `--timeout` with it.
pub fn timeout(raw: &str) -> Result<std::time::Duration, String> {
    crate::harness::duration::duration(raw).map_err(|error| error.to_string())
}

/// A duration in the loop scheduler's grammar, which a booking's `for` reaches: more than zero,
/// with no cap.
fn delay_refusal(field: &str, raw: Option<&str>) -> Option<String> {
    match crate::utils::time::parse_compact_duration(raw?) {
        Err(error) => Some(format!("`{field}`: {error}")),
        Ok(delay) if delay.is_zero() => Some(format!("`{field}`: must be greater than zero")),
        Ok(_) => None,
    }
}

fn duration_refusal(field: &str, raw: Option<&str>) -> Option<String> {
    let error = crate::harness::duration::duration(raw?).err()?;
    Some(format!("`{field}`: {error}"))
}

/// A duration a timer repeats or fires after: more than zero, and under a day for a poll or a
/// notice.
fn interval_refusal(field: &str, raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let interval = match crate::harness::duration::duration(raw) {
        Ok(interval) => interval,
        Err(error) => return Some(format!("`{field}`: {error}")),
    };
    if interval.is_zero() {
        return Some(format!("`{field}`: must be greater than zero"));
    }
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    (interval >= day).then(|| format!("`{field}`: must be less than 24h"))
}

fn when_refusal(field: &str, condition: &str) -> Option<String> {
    let error = WhenExpr::parse(&[condition.to_owned()]).err()?;
    Some(format!("`{field}`: {error}"))
}

fn at_refusal(field: &str, raw: &str) -> Option<String> {
    OnceAt::parse(raw).is_none().then(|| {
        format!(
            "`{field}`: `{raw}` is neither a delay above zero (`30m`, `2h`) nor a clock time \
             (`HH:MM`, `<weekday> HH:MM`, or `YYYY-MM-DD HH:MM`)"
        )
    })
}

/// Why `answer` does not fit `schema`, a schema `schema_refusal` passed: the path of the first
/// misfit (`answer` for the whole, then `.field` and `[index]`) and its reason. Keys a schema's
/// `properties` does not list are ignored.
pub(crate) fn answer_misfit(schema: &Map<String, Value>, answer: &Value) -> Option<String> {
    misfit_at("answer", schema, answer, false)
}

/// Why a workflow start's `args` do not fit `schema`, a schema `schema_refusal` passed: the path
/// of the first misfit (`args` for the whole, then `.field` and `[index]`) and its reason.
/// Unknown keys are refused wherever the schema lists `properties`; an object with no listed
/// `properties` stays open.
pub(in crate::harness) fn args_misfit(schema: &Map<String, Value>, args: &Value) -> Option<String> {
    misfit_at("args", schema, args, true)
}

fn misfit_at(at: &str, schema: &Map<String, Value>, value: &Value, strict: bool) -> Option<String> {
    if let Some(expected) = schema.get("type") {
        let types: Vec<&str> = match expected {
            Value::Array(types) => types.iter().filter_map(Value::as_str).collect(),
            other => other.as_str().into_iter().collect(),
        };
        if !types.iter().any(|kind| is_type(kind, value)) {
            return Some(format!("`{at}` is not of type {}", types.join(" or ")));
        }
    }
    if let Some(Value::Array(allowed)) = schema.get("enum")
        && !allowed.iter().any(|allowed| same_value(allowed, value))
    {
        return Some(format!("`{at}` is not one of the schema's `enum` values"));
    }
    if let Value::Object(fields) = value {
        if strict
            && let Some(Value::Object(properties)) = schema.get("properties")
            && let Some(unknown) = fields.keys().find(|name| !properties.contains_key(*name))
        {
            return Some(unknown_key_refusal(at, unknown, properties));
        }
        if let Some(Value::Array(required)) = schema.get("required")
            && let Some(missing) = required
                .iter()
                .filter_map(Value::as_str)
                .find(|name| !fields.contains_key(*name))
        {
            return Some(format!("`{at}` lacks the required `{missing}`"));
        }
        if let Some(Value::Object(properties)) = schema.get("properties")
            && let Some(misfit) = properties.iter().find_map(|(name, property)| {
                let (Value::Object(property), Some(field)) = (property, fields.get(name)) else {
                    return None;
                };
                misfit_at(&format!("{at}.{name}"), property, field, strict)
            })
        {
            return Some(misfit);
        }
    }
    if let (Value::Array(items), Some(Value::Object(item))) = (value, schema.get("items")) {
        return items
            .iter()
            .enumerate()
            .find_map(|(index, value)| misfit_at(&format!("{at}[{index}]"), item, value, strict));
    }
    None
}

fn unknown_key_refusal(at: &str, unknown: &str, properties: &Map<String, Value>) -> String {
    let allowed: Vec<String> = properties.keys().map(|name| format!("`{name}`")).collect();
    match allowed.as_slice() {
        [] => format!("`{at}` has unknown key `{unknown}`; expected no keys"),
        [only] => format!("`{at}` has unknown key `{unknown}`; expected only {only}"),
        keys => format!(
            "`{at}` has unknown key `{unknown}`; expected one of {}",
            keys.join(", ")
        ),
    }
}

/// Whether a schema's `type` is a JSON type name or a non-empty array of them, so some answer
/// can fit it.
fn names_json_types(kind: &Value) -> bool {
    let named = |kind: &Value| {
        kind.as_str().is_some_and(|kind| {
            [
                "object", "array", "string", "number", "integer", "boolean", "null",
            ]
            .contains(&kind)
        })
    };
    match kind {
        Value::Array(kinds) => !kinds.is_empty() && kinds.iter().all(named),
        kind => named(kind),
    }
}

/// Whether `left` and `right` are the same JSON value, numbers compared by value (`1` and
/// `1.0` alike), as JSON Schema compares an `enum` member.
fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            left == right
                || left
                    .as_f64()
                    .is_some_and(|left| Some(left) == right.as_f64())
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| same_value(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, left)| right.get(key).is_some_and(|right| same_value(left, right)))
        }
        _ => left == right,
    }
}

fn is_type(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        // A number with no fractional part is an integer, `1.0` included.
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value.as_f64().is_some_and(|number| number.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

/// The keywords an agent's answer schema or a workflow's `meta.args` schema may use.
const SCHEMA_KEYWORDS: [&str; 5] = ["type", "required", "properties", "enum", "items"];

/// Why `schema`, given at `at`, is no valid schema: a keyword beyond `SCHEMA_KEYWORDS`, or one
/// whose value is not that keyword's shape. `rimz agents --schema` and `meta.args` check with it
/// too.
pub fn schema_refusal(at: &str, schema: &Map<String, Value>) -> Option<String> {
    schema.iter().find_map(|(keyword, value)| {
        if !SCHEMA_KEYWORDS.contains(&keyword.as_str()) {
            return Some(format!(
                "`{at}` uses `{keyword}`; a schema takes only `type`, `required`, `properties`, `enum`, and `items`"
            ));
        }
        match (keyword.as_str(), value) {
            ("items", Value::Object(items)) => schema_refusal(&format!("{at}.items"), items),
            ("properties", Value::Object(properties)) => {
                properties.iter().find_map(|(name, property)| match property {
                    Value::Object(property) => {
                        schema_refusal(&format!("{at}.properties.{name}"), property)
                    }
                    _ => Some(format!("`{at}.properties.{name}` is not a schema object")),
                })
            }
            ("items" | "properties", _) => Some(format!("`{at}.{keyword}` is not an object")),
            ("enum", Value::Array(values)) if !values.is_empty() => None,
            ("enum", _) => Some(format!("`{at}.enum` is not a non-empty array of values")),
            ("required", Value::Array(names)) if names.iter().all(Value::is_string) => None,
            ("required", _) => Some(format!("`{at}.required` is not an array of field names")),
            ("type", kind) if !names_json_types(kind) => Some(format!(
                "`{at}.type` names no JSON type: one of `object`, `array`, `string`, `number`, `integer`, `boolean`, and `null`, or an array of them"
            )),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests;
