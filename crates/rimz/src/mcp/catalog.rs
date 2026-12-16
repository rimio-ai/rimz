use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::Failure;
use super::wording::Wording;
use crate::harness::block::{
    Agent, Block, Booked, Caller, On, Schedule, ScheduleOverlap, ScheduleTool, ScheduleTrigger,
    Shell, Stay, Team, Watch, flag_refusal, nul_refusal, schema,
};

pub const SERVER_NAME: &str = "rimz";

pub(crate) const SERVER_CALL_TIMEOUT_SECS: u32 = 600;

macro_rules! with_join_wait_reminder {
    ($prefix:literal) => {
        concat!(
            $prefix,
            "reporting starts message you when they finish, so you can keep working or end \
             your turn instead of calling `join`"
        )
    };
}

pub(crate) const JOIN_WAIT_REMINDER: &str = with_join_wait_reminder!("");

const JOIN_PARSE_HINT: &str =
    with_join_wait_reminder!("pass `ids` from `tasks` to block on items; ");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    Lsp,
    Shell,
    Watch,
    Subagents,
    Agents,
    Teams,
    Workflow,
    Loop,
    Message,
    Ask,
    Control,
    Notes,
    Blackboard,
    Submit,
}

impl Capability {
    pub const ALL: [Capability; 14] = [
        Self::Lsp,
        Self::Shell,
        Self::Watch,
        Self::Subagents,
        Self::Agents,
        Self::Teams,
        Self::Workflow,
        Self::Loop,
        Self::Message,
        Self::Ask,
        Self::Control,
        Self::Notes,
        Self::Blackboard,
        Self::Submit,
    ];

    pub const LISTED: [Capability; 12] = [
        Self::Lsp,
        Self::Shell,
        Self::Watch,
        Self::Subagents,
        Self::Agents,
        Self::Teams,
        Self::Workflow,
        Self::Loop,
        Self::Message,
        Self::Ask,
        Self::Control,
        Self::Notes,
    ];

    pub(super) fn starts_things(self) -> bool {
        matches!(
            self,
            Self::Shell
                | Self::Watch
                | Self::Subagents
                | Self::Agents
                | Self::Teams
                | Self::Workflow
                | Self::Loop
        )
    }

    pub fn launches_agents(self) -> bool {
        matches!(self, Self::Subagents | Self::Agents | Self::Teams)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Lsp => "rimz-lsp",
            Self::Shell => "rimz-shell",
            Self::Watch => "rimz-watch",
            Self::Subagents => "rimz-subagents",
            Self::Agents => "rimz-agents",
            Self::Teams => "rimz-teams",
            Self::Workflow => "rimz-workflow",
            Self::Loop => "rimz-loop",
            Self::Message => "rimz-message",
            Self::Ask => "rimz-ask",
            Self::Control => "rimz-control",
            Self::Notes => "rimz-notes",
            Self::Blackboard => "rimz-blackboard",
            Self::Submit => "rimz-submit",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.name() == name)
    }

    pub fn from_listed_name(name: &str) -> Option<Self> {
        Self::LISTED
            .into_iter()
            .find(|capability| capability.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LoadMode {
    Always,
    Deferred,
}

impl LoadMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Deferred => "deferred",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Always, Self::Deferred]
            .into_iter()
            .find(|mode| mode.name() == name)
    }
}

pub fn serve_args(only: &[Capability]) -> Vec<String> {
    let mut args = vec!["mcp".to_owned(), "serve".to_owned()];
    for capability in only {
        args.extend(["--only".to_owned(), capability.name().to_owned()]);
    }
    args
}

#[derive(Debug)]
pub enum Call {
    Lsp(LspArgs),
    Shell(Shell),
    Watch(Watch),
    Subagent(SubagentArgs),
    Agent(Agent),
    Team(Team),
    Workflow(WorkflowArgs),
    Schedule(Box<Booking>),
    Message(MessageArgs),
    Ask(AskArgs),
    Tasks(TasksArgs),
    Join(JoinArgs),
    Stop(StopArgs),
    SelfStop(SelfStopArgs),
    SelfCompact(SelfCompactArgs),
    SelfMolt(SelfMoltArgs),
    Notes(NotesArgs),
    BlackboardFlip(BlackboardFlipArgs),
    BlackboardRecord(BlackboardRecordArgs),
    Submit(SubmitArgs),
    Guide(GuideArgs),
}

pub struct Tool {
    pub name: &'static str,
    pub capability: Option<Capability>,
    pub(super) purpose: Purpose,
    read_only: bool,
    schema: fn() -> Value,
    output: Option<fn() -> Value>,
    parse_error_hint: Option<&'static str>,
    parse: fn(Value) -> Result<Call, serde_json::Error>,
}

impl Tool {
    fn listing(&self, wording: &Wording) -> Value {
        let mut entry = serde_json::json!({
            "name": self.name,
            "description": wording.description(self).text(),
            "inputSchema": (self.schema)(),
        });
        if let Some(output) = self.output_schema() {
            entry["outputSchema"] = output;
        }
        if self.read_only {
            entry["annotations"] = serde_json::json!({ "readOnlyHint": true });
        }
        entry
    }

    pub fn output_schema(&self) -> Option<Value> {
        self.output.map(|output| output())
    }

    pub fn tokens(&self, wording: &Wording) -> u64 {
        crate::utils::tokens::estimate(&self.listing(wording).to_string())
    }

    pub fn group_name(&self) -> &'static str {
        self.capability.map_or("-", Capability::name)
    }

    pub(super) fn wording_path(&self) -> String {
        match self.capability {
            Some(capability) => format!("{}/{}.md", capability.name(), self.name),
            None => format!("{}.md", self.name),
        }
    }

    pub(super) fn argument_text_len(&self) -> usize {
        schema_description_len(&(self.schema)())
    }

    pub fn call(&self, arguments: Value) -> Result<Call, Failure> {
        (self.parse)(arguments).map_err(|err| {
            let failure = Failure::new(format!("invalid arguments: {err}"));
            match self.parse_error_hint {
                Some(hint) => failure.with_hint(hint),
                None => failure,
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn commands(&self) -> Vec<String> {
        let commands: &[&str] = match self.name {
            "lsp" => {
                return LspVerb::ALL
                    .iter()
                    .map(|verb| format!("rimz lsp {}", verb.as_str()))
                    .collect();
            }
            "shell" => &["shell"],
            "watch" => &["watch"],
            "subagent" => &["subagents"],
            "agent" => &["agents"],
            "team" => &["teams launch"],
            "workflow" => &["workflow run"],
            "schedule" | GUIDE => &[],
            "message" => &["message"],
            "ask" => &["asks raise"],
            "tasks" => &["agents show"],
            "join" => &[
                "agents wait",
                "subagents wait",
                "teams wait",
                "workflow wait",
            ],
            "stop" => &[
                "agents stop",
                "subagents stop",
                "teams stop",
                "shell cancel",
                "watch cancel",
                "workflow cancel",
                "asks withdraw",
            ],
            "self_stop" => &["agents stop"],
            "self_compact" => &["agents compact"],
            "self_molt" => &["agents molt"],
            "notes" => &["notes add"],
            "blackboard_flip" => &["teams flip"],
            "blackboard_record" => &["teams record"],
            "submit" => &["submit"],
            other => panic!("no routine-command mapping for MCP tool `{other}`"),
        };
        commands
            .iter()
            .map(|command| format!("rimz {command}"))
            .collect()
    }
}

macro_rules! tool {
    (@cap None) => { None };
    (@cap $cap:ident) => { Some(Capability::$cap) };
    (@out None) => { None };
    (@out $out:ident) => { Some($out) };
    (@row $name:expr, $cap:ident, $purpose:ident, $args:ty, $output:ident, $parse:expr) => {
        Tool {
            name: $name,
            capability: tool!(@cap $cap),
            purpose: Purpose::$purpose,
            read_only: false,
            schema: mcp_schema::<$args>,
            output: tool!(@out $output),
            parse_error_hint: None,
            parse: $parse,
        }
    };
    (
        @row $name:expr, $cap:ident, $purpose:ident, $args:ty, $output:ident, $parse:expr,
        $($field:ident: $value:expr),+
    ) => {
        Tool {
            $($field: $value,)+
            ..tool!(@row $name, $cap, $purpose, $args, $output, $parse)
        }
    };
    (
        $name:expr, $cap:ident, $purpose:ident, $args:ty => into $variant:ident, $output:ident
        $(, $field:ident: $value:expr)* $(,)?
    ) => {
        tool!(
            @row $name, $cap, $purpose, $args, $output,
            |arguments| parse::<$args>(arguments).map(|args| Call::$variant(args.into()))
            $(, $field: $value)*
        )
    };
    (
        $name:expr, $cap:ident, $purpose:ident, $args:ty => $variant:ident, $output:ident
        $(, $field:ident: $value:expr)* $(,)?
    ) => {
        tool!(
            @row $name, $cap, $purpose, $args, $output,
            |arguments| parse::<$args>(arguments).map(Call::$variant)
            $(, $field: $value)*
        )
    };
    (
        $name:expr, $cap:ident, $purpose:ident, $args:ty, $output:ident, parse: $parse:expr
        $(, $field:ident: $value:expr)* $(,)?
    ) => {
        tool!(@row $name, $cap, $purpose, $args, $output, $parse $(, $field: $value)*)
    };
}

pub static TOOLS: [Tool; 21] = [
    tool!("lsp", Lsp, Code, LspArgs => Lsp, None),
    tool!("shell", Shell, Start, ShellArgs => into Shell, start_schema),
    tool!("watch", Watch, Start, WatchArgs => into Watch, start_schema),
    tool!("subagent", Subagents, Delegate, SubagentArgs => Subagent, start_schema),
    tool!("agent", Agents, Delegate, AgentArgs => into Agent, start_schema),
    tool!("team", Teams, Delegate, TeamArgs => into Team, start_schema),
    tool!("workflow", Workflow, Workflows, WorkflowArgs => Workflow, start_schema),
    tool!("schedule", Loop, Schedule, ScheduleArgs, start_schema, parse: parse_schedule),
    tool!("message", Message, Message, MessageArgs => Message, message_schema),
    tool!("ask", Ask, Ask, AskArgs => Ask, ask_schema),
    tool!("tasks", None, Started, TasksArgs => Tasks, tasks_schema, read_only: true),
    tool!(
        "join", None, Started, JoinArgs => Join, join_schema,
        parse_error_hint: Some(JOIN_PARSE_HINT),
    ),
    tool!("stop", None, Started, StopArgs => Stop, stop_schema),
    tool!("self_stop", Control, Yourself, SelfStopArgs => SelfStop, self_stop_schema),
    tool!("self_compact", Control, Yourself, SelfCompactArgs => SelfCompact, self_compact_schema),
    tool!("self_molt", Control, Yourself, SelfMoltArgs => SelfMolt, self_molt_schema),
    tool!("notes", Notes, Notes, NotesArgs => Notes, notes_schema),
    tool!(
        "blackboard_flip", Blackboard, Board,
        BlackboardFlipArgs => BlackboardFlip, blackboard_flip_schema,
    ),
    tool!("blackboard_record", Blackboard, Board, BlackboardRecordArgs => BlackboardRecord, None),
    tool!("submit", Submit, Submit, SubmitArgs => Submit, submit_schema),
    tool!(GUIDE, None, Guides, GuideArgs => Guide, None, read_only: true),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Purpose {
    Code,
    Start,
    Delegate,
    Workflows,
    Schedule,
    Message,
    Ask,
    Started,
    Yourself,
    Notes,
    Board,
    Submit,
    Guides,
}

impl Purpose {
    pub(super) fn phrase(self) -> &'static str {
        match self {
            Self::Code => "read code",
            Self::Start => "wait outside your turn",
            Self::Delegate => "delegate",
            Self::Workflows => "run workflows",
            Self::Schedule => "schedule launches",
            Self::Message => "message other agents",
            Self::Ask => "ask the user",
            Self::Started => "track what you started",
            Self::Yourself => "manage yourself",
            Self::Notes => "keep notes",
            Self::Board => "write your team's board",
            Self::Submit => "submit answers",
            Self::Guides => "load usage guides",
        }
    }
}

pub(super) const GUIDE: &str = "guide";

pub fn find_tool(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.name == name)
}

pub fn tools_for(only: &[Capability]) -> impl Iterator<Item = &'static Tool> {
    let groups = served_groups(only);
    let guided = groups
        .iter()
        .any(|group| super::wording::has_guides(*group));
    let starting = groups.iter().any(|group| group.starts_things());
    let asks = groups.contains(&Capability::Ask);
    TOOLS.iter().filter(move |tool| match tool.capability {
        Some(capability) => groups.contains(&capability),
        None if tool.name == GUIDE => guided,
        None if tool.name == "stop" => starting || asks,
        None => starting,
    })
}

pub(super) fn served_groups(only: &[Capability]) -> Vec<Capability> {
    Capability::ALL
        .into_iter()
        .filter(|capability| only.is_empty() || only.contains(capability))
        .collect()
}

pub fn tools_list(tools: &[&Tool], modes: &[(Capability, LoadMode)], wording: &Wording) -> Value {
    let listing: Vec<Value> = tools
        .iter()
        .map(|tool| {
            let mut entry = tool.listing(wording);
            let mode = modes
                .iter()
                .find(|(capability, _)| Some(*capability) == tool.capability);
            if let Some((_, mode)) = mode {
                let always = *mode == LoadMode::Always;
                entry["_meta"] = serde_json::json!({
                    "anthropic/alwaysLoad": always,
                    "antigravity/alwaysLoad": always,
                });
            }
            entry
        })
        .collect();
    serde_json::json!({ "tools": listing })
}

pub fn render_listing(
    tools: &[&Tool],
    groups: &[Capability],
    modes: &[(Capability, LoadMode)],
    load: impl Fn(&Tool) -> &'static str,
    wording: &Wording,
) -> String {
    let listing = tools_list(tools, modes, wording);
    let entries = listing["tools"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let instructions = wording.instructions(groups);
    let paths: Vec<String> = wording
        .instruction_paths(groups)
        .map(|path| path.display().to_string())
        .collect();
    let mark = if paths.is_empty() {
        String::new()
    } else {
        format!(" · text {}", paths.join(", "))
    };
    let mut text = format!(
        "Server instructions (~{} tokens{mark})\n\n{instructions}\n",
        crate::utils::tokens::estimate(&instructions)
    );
    for (tool, entry) in tools.iter().zip(entries) {
        let load = load(tool);
        let mark = wording
            .description(tool)
            .path()
            .map(|path| format!(" · text {}", path.display()))
            .unwrap_or_default();
        let schema = serde_json::to_string_pretty(&entry["inputSchema"]).unwrap_or_default();
        text.push_str(&format!(
            "\n## {}\n~{} tokens · {} · load {load}{mark}\n\n{}\n\n```json\n{schema}\n```\n",
            tool.name,
            tool.tokens(wording),
            tool.group_name(),
            entry["description"].as_str().unwrap_or_default(),
        ));
    }
    text
}

trait ToolArgs: DeserializeOwned + JsonSchema {
    fn refusal(&self) -> Option<String> {
        None
    }
}

fn parse<T: ToolArgs>(arguments: Value) -> Result<T, serde_json::Error> {
    let arguments = serde_json::from_value::<T>(arguments).map_err(|error| {
        serde::de::Error::custom(crate::harness::block::drop_expected_field(
            error.to_string(),
            "agent",
        ))
    })?;
    match arguments.refusal() {
        Some(reason) => Err(serde::de::Error::custom(reason)),
        None => Ok(arguments),
    }
}

fn mcp_schema<T: JsonSchema>() -> Value {
    let mut value = schema::<T>();
    if let Some(root) = value.as_object_mut() {
        root.remove("description");
    }
    strip_schema_boilerplate(&mut value);
    value
}

fn strip_schema_boilerplate(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if matches!(map.get("additionalProperties"), Some(Value::Bool(_))) {
                map.remove("additionalProperties");
            }
            if matches!(map.get("default"), Some(Value::Bool(false)))
                || matches!(map.get("default"), Some(Value::Object(obj)) if obj.is_empty())
            {
                map.remove("default");
            }
            if matches!(map.get("format").and_then(Value::as_str), Some("uint32")) {
                map.remove("format");
            }
            if matches!(map.get("minimum").and_then(Value::as_u64), Some(0)) {
                map.remove("minimum");
            }
            if let Some(Value::String(desc)) = map.get_mut("description")
                && desc.contains('\n')
            {
                *desc = desc.replace('\n', " ");
            }
            for child in map.values_mut() {
                strip_schema_boilerplate(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_schema_boilerplate(item);
            }
        }
        _ => {}
    }
}

fn schema_description_len(value: &Value) -> usize {
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, child)| match child {
                Value::String(text) if key == "description" => text.chars().count(),
                _ => schema_description_len(child),
            })
            .sum(),
        Value::Array(items) => items.iter().map(schema_description_len).sum(),
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LspVerb {
    Def,
    Hover,
    Refs,
    Callers,
    Callees,
    Impl,
    Symbols,
    Find,
    Show,
    Check,
}

impl LspVerb {
    #[cfg(test)]
    const ALL: [LspVerb; 10] = [
        Self::Def,
        Self::Hover,
        Self::Refs,
        Self::Callers,
        Self::Callees,
        Self::Impl,
        Self::Symbols,
        Self::Find,
        Self::Show,
        Self::Check,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Def => "def",
            Self::Hover => "hover",
            Self::Refs => "refs",
            Self::Callers => "callers",
            Self::Callees => "callees",
            Self::Impl => "impl",
            Self::Symbols => "symbols",
            Self::Find => "find",
            Self::Show => "show",
            Self::Check => "check",
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LspArgs {
    pub verb: LspVerb,
    #[schemars(length(min = 1))]
    pub targets: Vec<String>,
    /// Return every match (listing verbs).
    #[serde(default)]
    pub all: bool,
    /// Exclude test files and modules (`refs`, `callers`).
    #[serde(default)]
    pub no_tests: bool,
    /// Include matches outside the checkout (listing verbs).
    #[serde(default)]
    pub external: bool,
    /// Print the full body of a large item (`show`).
    #[serde(default)]
    pub full: bool,
    /// Rewrite drifted paths and line hints in place (`check`).
    #[serde(default)]
    pub fix: bool,
    /// Named language server to query (every verb except `check`).
    pub server: Option<String>,
    /// Checkout directory; defaults to yours.
    pub cwd: Option<PathBuf>,
}

impl ToolArgs for LspArgs {
    fn refusal(&self) -> Option<String> {
        if self.targets.is_empty() {
            return Some("give at least one target".to_owned());
        }
        let verb = self.verb;
        let listing = matches!(
            verb,
            LspVerb::Refs | LspVerb::Callers | LspVerb::Impl | LspVerb::Callees | LspVerb::Find
        );
        let references = matches!(verb, LspVerb::Refs | LspVerb::Callers);
        [
            ("all", self.all, listing),
            ("external", self.external, listing),
            ("no_tests", self.no_tests, references),
            ("full", self.full, verb == LspVerb::Show),
            ("fix", self.fix, verb == LspVerb::Check),
            ("server", self.server.is_some(), verb != LspVerb::Check),
        ]
        .into_iter()
        .find(|(_, given, taken)| *given && !*taken)
        .map(|(field, ..)| format!("`{}` does not take `{field}`", verb.as_str()))
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShellArgs {
    /// POSIX `sh -c` command run at the checkout root.
    pub command: String,
    /// Wake label, one line (cut past 60 chars).
    pub label: Option<String>,
    /// Wake only on this outcome (default either; `fail` for a server).
    pub on: Option<On>,
    /// Checkout directory; defaults to yours.
    pub cwd: Option<PathBuf>,
    /// Kill after this duration (`90m`, `2h`, `3d`).
    pub timeout: Option<String>,
}

impl From<ShellArgs> for Shell {
    fn from(args: ShellArgs) -> Self {
        Self {
            command: args.command,
            label: args.label,
            input: None,
            on: args.on,
            check_in: None,
            cwd: args.cwd,
            timeout: args.timeout,
        }
    }
}

impl ToolArgs for ShellArgs {
    fn refusal(&self) -> Option<String> {
        Shell::from(self.clone()).refusal(Caller::Tool)
    }
}

impl Booked for ShellArgs {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse::<Self>(object).map_err(|error| error.to_string())
    }

    fn booking_refusal(&self) -> Option<String> {
        Shell::from(self.clone()).booking_refusal()
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WatchArgs {
    /// Condition expression (e.g. `ci=passed,failed`, `pr=merged`).
    pub when: String,
    /// Wake label, one line (cut past 60 chars).
    pub label: Option<String>,
    /// Checkout directory; defaults to yours.
    pub cwd: Option<PathBuf>,
    /// Stop watching after this duration (`90m`, `2h`, `3d`).
    pub timeout: Option<String>,
}

impl From<WatchArgs> for Watch {
    fn from(args: WatchArgs) -> Self {
        Self {
            when: args.when,
            label: args.label,
            check_in: None,
            cwd: args.cwd,
            timeout: args.timeout,
        }
    }
}

impl ToolArgs for WatchArgs {
    fn refusal(&self) -> Option<String> {
        Watch::from(self.clone()).refusal(Caller::Tool)
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubagentArgs {
    /// Subagent profile from your Subagents reminder.
    pub profile: String,
    /// Self-contained brief, the child's only context.
    pub prompt: String,
    /// Short label for `tasks` and the sidebar.
    pub description: Option<String>,
    /// Checkout directory; defaults to yours.
    pub cwd: Option<PathBuf>,
    /// Cut off after this duration: one number and one unit (`90m`, `150m`, `2h`; not `2h30m`;
    /// default profile's or `30m`).
    pub timeout: Option<String>,
    /// Model override (switches agents to that model's provider; Pi/OpenCode profiles keep their
    /// engine); omit unless asked.
    pub model: Option<String>,
    /// Override reasoning effort; omit unless asked.
    pub effort: Option<String>,
    /// Harness (name, alias, or launch variant) to run `model` through another provider's plan;
    /// requires `model` (no-model harnesses such as `droid` and `deepseek` refuse); omit unless
    /// asked.
    pub harness: Option<String>,
}

impl ToolArgs for SubagentArgs {
    fn refusal(&self) -> Option<String> {
        if let Some(reason) = blank_field(&[("profile", &self.profile), ("prompt", &self.prompt)]) {
            return Some(reason);
        }
        if self
            .model
            .as_deref()
            .is_some_and(|value| value.trim() == "inherit")
        {
            return Some(
                "`model: \"inherit\"` is not a launch model: `inherit` belongs in a subagent \
                 profile's `model:`; pass a concrete model or omit `model`"
                    .to_owned(),
            );
        }
        None
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentArgs {
    /// Configured agent profile.
    pub profile: String,
    /// Self-contained brief.
    pub prompt: String,
    /// Short label for `tasks` and the sidebar.
    pub description: Option<String>,
    /// Custom `@handle` instead of the profile name.
    pub name: Option<String>,
    /// Model override (switches agents to that model's provider; Pi/OpenCode profiles keep their
    /// engine); omit unless asked.
    pub model: Option<String>,
    /// Override reasoning effort; omit unless asked.
    pub effort: Option<String>,
    /// Harness (name, alias, or launch variant) to run `model` through another provider's plan;
    /// requires `model` (no-model harnesses such as `droid` and `deepseek` refuse); omit unless
    /// asked.
    pub harness: Option<String>,
    /// RimZ worktree name (kebab-case, <=2 words); created if missing. Mutually exclusive with
    /// `cwd`.
    pub worktree: Option<String>,
    /// Allow launching in an existing worktree with uncommitted or unmerged work.
    #[serde(default)]
    pub existing: bool,
    /// Checkout directory; defaults to yours. Mutually exclusive with `worktree`.
    pub cwd: Option<PathBuf>,
    /// `true` or `"true"` (default) stays open, `false` or `"false"` closes at clean turn end
    /// once nothing is owed, or a rest like `"10m"` closes after idle rest.
    #[serde(default)]
    pub stay: Stay,
    /// Stop after this duration: one number and one unit (`90m`, `150m`, `2h`, `3d`; not `2h30m`).
    pub timeout: Option<String>,
    /// Send an `AGENT_REPORT` when finished (`true`, or default with `stay: false`).
    pub report: Option<bool>,
}

impl From<AgentArgs> for Agent {
    fn from(args: AgentArgs) -> Self {
        Self {
            profile: args.profile,
            prompt: args.prompt,
            description: args.description,
            name: args.name,
            model: args.model,
            effort: args.effort,
            harness: args.harness,
            worktree: args.worktree,
            existing: args.existing,
            cwd: args.cwd,
            stay: args.stay,
            schema: None,
            timeout: args.timeout,
            report: args.report,
            _agent: (),
        }
    }
}

impl ToolArgs for AgentArgs {
    fn refusal(&self) -> Option<String> {
        Agent::from(self.clone()).refusal(Caller::Tool)
    }
}

impl Booked for AgentArgs {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse::<Self>(object).map_err(|error| error.to_string())
    }

    fn booking_refusal(&self) -> Option<String> {
        Agent::from(self.clone()).booking_refusal()
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TeamArgs {
    /// Configured team name.
    pub team: String,
    /// Brief for the team's leader.
    pub prompt: String,
    /// RimZ worktree name (kebab-case, <=2 words); created if missing.
    pub worktree: String,
    /// Allow launching in an existing worktree with uncommitted or unmerged work.
    #[serde(default)]
    pub existing: bool,
    /// Short label for the sidebar.
    pub description: Option<String>,
    /// Stop all seats after this duration (`90m`, `2h`, `3d`).
    pub timeout: Option<String>,
    /// Send a `TEAM_REPORT` each time the board reaches `Done`.
    pub report: Option<bool>,
}

impl From<TeamArgs> for Team {
    fn from(args: TeamArgs) -> Self {
        Self {
            team: args.team,
            prompt: args.prompt,
            worktree: args.worktree,
            existing: args.existing,
            description: args.description,
            timeout: args.timeout,
            report: args.report,
        }
    }
}

impl ToolArgs for TeamArgs {
    fn refusal(&self) -> Option<String> {
        Team::from(self.clone()).refusal(Caller::Tool)
    }
}

impl Booked for TeamArgs {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse::<Self>(object).map_err(|error| error.to_string())
    }

    fn booking_refusal(&self) -> Option<String> {
        Team::from(self.clone()).booking_refusal()
    }
}

fn blank_field(fields: &[(&str, &String)]) -> Option<String> {
    fields
        .iter()
        .find(|(_, value)| value.trim().is_empty())
        .map(|(field, _)| format!("`{field}` is blank"))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowArgs {
    /// Installed workflow name (not a path).
    pub name: String,
    /// JSON value passed to the script as `args`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub args: Option<Value>,
    /// RimZ worktree name; created if missing. Mutually exclusive with `cwd`.
    pub worktree: Option<String>,
    /// Checkout root directory; defaults to yours. Mutually exclusive with `worktree`.
    pub cwd: Option<PathBuf>,
    /// Maximum run duration (`8h`, `5d`); pauses while an agent or team step waits on the user.
    pub timeout: Option<String>,
    /// Cap on total launches.
    pub max_launches: Option<u32>,
    /// Skip the completion report and do not hold this session open.
    #[serde(default)]
    pub detach: bool,
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl ToolArgs for WorkflowArgs {
    fn refusal(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("`name` is blank".to_owned());
        }
        let mut components = std::path::Path::new(&self.name).components();
        if !matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(_)), None)
        ) {
            return Some("`name` is an installed workflow's name, not a path".to_owned());
        }
        if self.worktree.is_some() && self.cwd.is_some() {
            return Some("give at most one of `worktree` and `cwd`".to_owned());
        }
        if self
            .cwd
            .as_deref()
            .is_some_and(|cwd| cwd.to_str().is_some_and(|cwd| cwd.trim().is_empty()))
        {
            return Some("`cwd` is blank".to_owned());
        }
        if self
            .worktree
            .as_deref()
            .is_some_and(|worktree| worktree.trim().is_empty())
        {
            return Some("`worktree` is blank".to_owned());
        }
        let error = crate::harness::block::timeout(self.timeout.as_deref()?).err()?;
        Some(format!("`timeout`: {error}"))
    }
}

#[derive(Debug)]
pub struct BookedWorkflow {
    pub name: String,
    pub args: Option<Value>,
    pub cwd: Option<PathBuf>,
    pub timeout: Option<String>,
    pub max_launches: Option<u32>,
    pub give_up: Option<String>,
    pub skip_capacity: bool,
}

impl From<WorkflowArgs> for BookedWorkflow {
    fn from(args: WorkflowArgs) -> Self {
        Self {
            name: args.name,
            args: args.args,
            cwd: args.cwd,
            timeout: args.timeout,
            max_launches: args.max_launches,
            give_up: None,
            skip_capacity: false,
        }
    }
}

impl Booked for WorkflowArgs {
    fn parse_call(object: Value) -> Result<Self, String> {
        parse::<Self>(object).map_err(|error| error.to_string())
    }

    fn booking_refusal(&self) -> Option<String> {
        nul_refusal("arguments.name", Some(&self.name))
            .or_else(|| flag_refusal("arguments.name", &self.name))
            .or_else(|| {
                let cwd = self.cwd.as_deref().map(|path| path.to_string_lossy());
                nul_refusal("arguments.cwd", cwd.as_deref())
            })
            .or_else(|| {
                self.detach
                    .then(|| "`arguments.detach`: a fire's run owes its task a report".to_owned())
            })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScheduleArgs {
    /// Booking name (reusing your own replaces it).
    pub name: String,
    /// When to fire.
    pub trigger: ScheduleTrigger,
    /// Trigger value: `at` delay/time (`30m`, `HH:MM`, `YYYY-MM-DD HH:MM`), `cron` 5-field
    /// expression, or `when` condition.
    pub value: String,
    /// What each fire runs.
    pub tool: ScheduleTool,
    /// Arguments for `tool`, without `worktree` (pass top-level `worktree`). For `workflow` and
    /// `shell`, `arguments.cwd` is also the checkout a `when` condition is read in (unlike
    /// `agent`, which reads in the booking checkout).
    pub arguments: Map<String, Value>,
    /// `when` only: fire each time the condition becomes true (default once).
    #[serde(default)]
    pub repeat: bool,
    /// RimZ worktree for every fire; created on first fire if missing.
    pub worktree: Option<String>,
    /// Repeating triggers only: policy during a live fire (`skip` default; `allow` for `agent`
    /// only).
    pub overlap: Option<ScheduleOverlap>,
    /// Message you only on this fire outcome (default either).
    pub on: Option<On>,
}

impl From<ScheduleArgs> for Schedule {
    fn from(args: ScheduleArgs) -> Self {
        Self {
            name: args.name,
            trigger: args.trigger,
            value: args.value,
            tool: args.tool,
            arguments: args.arguments,
            hold: None,
            repeat: args.repeat,
            worktree: args.worktree,
            overlap: args.overlap,
            on: args.on,
            max_strikes: None,
        }
    }
}

#[derive(Debug)]
pub enum ScheduleTarget {
    Agent(Agent),
    Team(Team),
    Workflow(BookedWorkflow),
    Shell(Shell),
}

#[derive(Debug)]
pub struct Booking {
    pub schedule: Schedule,
    pub target: ScheduleTarget,
}

fn parse_schedule(arguments: Value) -> Result<Call, serde_json::Error> {
    let args = serde_json::from_value::<ScheduleArgs>(arguments)?;
    let mut schedule = Schedule::from(args);
    let real_tool = std::mem::replace(&mut schedule.tool, ScheduleTool::Workflow);
    let top_level = schedule.refusal(Caller::Tool);
    schedule.tool = real_tool;
    if let Some(reason) = top_level {
        return Err(serde::de::Error::custom(reason));
    }
    let target = match schedule.tool {
        ScheduleTool::Agent => schedule
            .booked::<AgentArgs>()
            .map(|args| ScheduleTarget::Agent(args.into())),
        ScheduleTool::Team => schedule
            .booked::<TeamArgs>()
            .map(|args| ScheduleTarget::Team(args.into())),
        ScheduleTool::Workflow => schedule
            .booked::<WorkflowArgs>()
            .map(|args| ScheduleTarget::Workflow(args.into())),
        ScheduleTool::Shell => schedule
            .booked::<ShellArgs>()
            .map(|args| ScheduleTarget::Shell(args.into())),
    }
    .map_err(serde::de::Error::custom)?;
    Ok(Call::Schedule(Box::new(Booking { schedule, target })))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MessageMode {
    #[default]
    Park,
    Steer,
    Interrupt,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageArgs {
    /// Receiver: `@handle`, `@leader`, or `@handle#channel` in another channel.
    pub to: String,
    /// Message body, delivered as written.
    pub text: String,
    /// `park` (default) at turn boundary, `steer` mid-turn, `interrupt` stops turn first.
    #[serde(default)]
    pub mode: MessageMode,
    /// Mark header as wanting a reply.
    #[serde(default)]
    pub reply_wanted: bool,
}

impl ToolArgs for MessageArgs {
    fn refusal(&self) -> Option<String> {
        blank_field(&[("to", &self.to), ("text", &self.text)])
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TasksArgs {
    /// Include workflow open steps, and schedule next fire, strikes, and recent runs.
    #[serde(default)]
    pub full: bool,
}

impl ToolArgs for TasksArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JoinArgs {
    /// Task ids to wait for, e.g. `["subagent:warm-haven"]`.
    #[schemars(length(min = 1))]
    pub ids: Vec<String>,
    /// Block up to this duration across all `ids` (`90s`, `4m`; default `4m`, max `9m`).
    pub timeout: Option<String>,
}

impl ToolArgs for JoinArgs {
    fn refusal(&self) -> Option<String> {
        self.ids
            .is_empty()
            .then(|| "give at least one id".to_owned())
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopArgs {
    /// Task or ask id, e.g. `subagent:warm-haven` or `ask:0123abcd`.
    pub id: String,
}

impl ToolArgs for StopArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskArgs {
    /// One-sentence question for your card (truncated at 160 chars).
    pub brief: String,
}

impl ToolArgs for AskArgs {
    fn refusal(&self) -> Option<String> {
        self.brief
            .trim()
            .is_empty()
            .then(|| "`brief` is empty".to_owned())
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelfStopArgs {
    /// Idle rest before closing (`s`/`m`/`h`/`d`), or `off` to withdraw (default `3m`).
    pub when_idle: Option<String>,
}

impl ToolArgs for SelfStopArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::manual_non_exhaustive,
    reason = "serde tombstone for retired `agent` key"
)]
pub struct SelfMoltArgs {
    /// Successor's first prompt: molt note path and starting task.
    pub prompt: String,
    /// Model for the fresh session (switches agents to that model's provider; Pi/OpenCode profiles
    /// keep their engine); defaults to yours.
    pub model: Option<String>,
    /// Reasoning effort for the fresh session; defaults to yours.
    pub effort: Option<String>,
    /// Harness (name, alias, or launch variant) to run `model` through another provider's plan;
    /// requires `model` (no-model harnesses such as `droid` and `deepseek` refuse); defaults to
    /// yours.
    pub harness: Option<String>,
    /// Rest after this turn before closing (`s`/`m`/`h`/`d`); closes at turn end if omitted.
    pub when_idle: Option<String>,
    #[serde(
        default,
        rename = "agent",
        deserialize_with = "crate::harness::block::retired_agent_field"
    )]
    #[schemars(skip)]
    _agent: (),
}

impl ToolArgs for SelfMoltArgs {
    fn refusal(&self) -> Option<String> {
        self.prompt
            .trim()
            .is_empty()
            .then(|| "`prompt` is empty".to_owned())
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelfCompactArgs {
    /// Stay idle after a turn-end compaction instead of continuing.
    #[serde(default)]
    pub no_continue: bool,
}

impl ToolArgs for SelfCompactArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotesArgs {
    /// Note folder (e.g. `handoff`, `reflection`).
    pub kind: String,
    /// Note filename.
    pub title: String,
    /// Markdown body.
    pub body: Option<String>,
    /// Read body from this file instead.
    pub file: Option<String>,
    /// Extra header keys (RimZ keys take precedence).
    #[serde(default)]
    pub meta: BTreeMap<String, String>,
}

impl ToolArgs for NotesArgs {
    fn refusal(&self) -> Option<String> {
        if self.body.is_some() && self.file.is_some() {
            return Some("give the body or a file, not both".to_owned());
        }
        self.meta
            .keys()
            .find(|key| key.contains('='))
            .map(|key| format!("meta key {key:?} contains `=`"))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlackboardFlipArgs {
    /// The next stage by its exact name, or `Done`.
    pub stage: String,
    /// What is done; the reasoning stays in your stage file.
    pub note: String,
}

impl ToolArgs for BlackboardFlipArgs {
    fn refusal(&self) -> Option<String> {
        blank_field(&[("stage", &self.stage), ("note", &self.note)])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum RecordSection {
    Goal,
    Decisions,
    Result,
}

impl<'de> Deserialize<'de> for RecordSection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RecordSectionVisitor;

        impl serde::de::Visitor<'_> for RecordSectionVisitor {
            type Value = RecordSection;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("one of `goal`, `decisions`, `result`")
            }

            fn visit_str<E: serde::de::Error>(self, raw: &str) -> Result<RecordSection, E> {
                if raw.eq_ignore_ascii_case("goal") {
                    Ok(RecordSection::Goal)
                } else if raw.eq_ignore_ascii_case("decisions") {
                    Ok(RecordSection::Decisions)
                } else if raw.eq_ignore_ascii_case("result") {
                    Ok(RecordSection::Result)
                } else {
                    Err(E::unknown_variant(raw, &["goal", "decisions", "result"]))
                }
            }
        }

        deserializer.deserialize_str(RecordSectionVisitor)
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlackboardRecordArgs {
    pub section: RecordSection,
    /// The entry.
    pub text: String,
}

impl ToolArgs for BlackboardRecordArgs {
    fn refusal(&self) -> Option<String> {
        blank_field(&[("text", &self.text)])
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitArgs {
    /// The answer: one JSON value that fits the schema your launch was given.
    pub answer: Value,
}

impl ToolArgs for SubmitArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuideArgs {
    /// The guide, named as a tool description names it.
    pub name: String,
}

impl ToolArgs for GuideArgs {}

fn object(properties: Value, required: &[&str]) -> Value {
    serde_json::json!({ "type": "object", "properties": properties, "required": required })
}

fn array_of(items: Value) -> Value {
    serde_json::json!({ "type": "array", "items": items })
}

fn string() -> Value {
    serde_json::json!({ "type": "string" })
}

fn any_object() -> Value {
    serde_json::json!({ "type": "object" })
}

fn start_schema() -> Value {
    object(
        serde_json::json!({
            "id": string(), "status": string(), "stop": string(), "report": string(),
            "warnings": array_of(string()),
        }),
        &["id", "status", "stop", "report"],
    )
}

fn message_schema() -> Value {
    let row = object(
        serde_json::json!({
            "to": string(),
            "message_id": string(),
            "status": { "type": "string", "enum": ["sent", "queued", "not_sent"] },
            "detail": string(),
        }),
        &["to", "message_id", "status"],
    );
    object(
        serde_json::json!({
            "messages": array_of(row),
            "compacted": array_of(string()),
            "warnings": array_of(string()),
        }),
        &["messages"],
    )
}

fn tasks_schema() -> Value {
    let open_step = object(
        serde_json::json!({
            "step": { "type": "integer" },
            "block": string(),
            "summary": string(),
            "waits_on": string(),
            "waiting_on_user": { "type": "boolean" },
        }),
        &["step", "block", "waits_on"],
    );
    let recent_run = object(
        serde_json::json!({
            "at": string(),
            "result": string(),
            "detail": string(),
        }),
        &["at", "result"],
    );
    let row = object(
        serde_json::json!({
            "id": string(),
            "kind": string(),
            "status": { "type": "string", "enum": ["running", "done", "disabled"] },
            "on_your_stop": { "type": "string", "enum": ["holds", "closes", "outlives"] },
            "age": string(),
            "about": string(),
            "detail": string(),
            "open_steps": array_of(open_step),
            "next_fire": string(),
            "strikes": { "type": "integer" },
            "strike_threshold": { "type": "integer" },
            "recent_runs": array_of(recent_run),
        }),
        &["id", "kind", "status", "on_your_stop", "detail"],
    );
    object(serde_json::json!({ "tasks": array_of(row) }), &["tasks"])
}

fn join_schema() -> Value {
    let item = object(
        serde_json::json!({
            "id": string(),
            "status": { "type": "string", "enum": ["done", "running", "ended", "disabled"] },
            "result": string(),
            "detail": string(),
            "report": string(),
            "hint": string(),
        }),
        &["id", "status"],
    );
    object(serde_json::json!({ "joined": array_of(item) }), &["joined"])
}

fn stop_schema() -> Value {
    object(
        serde_json::json!({
            "id": string(),
            "status": { "type": "string", "enum": ["stopped", "ended"] },
            "still_running": array_of(string()),
            "hint": string(),
        }),
        &["id", "status"],
    )
}

fn ask_schema() -> Value {
    object(
        serde_json::json!({
            "id": string(),
            "status": { "type": "string", "enum": ["armed"] },
        }),
        &["id", "status"],
    )
}

fn self_stop_schema() -> Value {
    object(
        serde_json::json!({
            "booking": { "type": "string", "enum": ["withdrawn", "none_pending", "booked"] },
            "after_secs": { "type": "integer" },
            "replaces_after_secs": { "type": ["integer", "null"] },
            "started": object(
                serde_json::json!({
                    "holding": array_of(any_object()),
                    "closing": array_of(any_object()),
                    "outliving": array_of(any_object()),
                    "unread": string(),
                }),
                &[],
            ),
        }),
        &["booking"],
    )
}

fn self_compact_schema() -> Value {
    object(
        serde_json::json!({
            "message_id": string(),
            "status": { "type": "string", "enum": ["sent", "queued", "joined"] },
            "continues": { "type": "boolean" },
        }),
        &["message_id", "status"],
    )
}

fn self_molt_schema() -> Value {
    object(
        serde_json::json!({
            "agent": string(),
            "successor_kind": string(),
            "closes_after_secs": { "type": "integer" },
            "notices": array_of(string()),
        }),
        &["agent", "successor_kind", "closes_after_secs", "notices"],
    )
}

fn notes_schema() -> Value {
    object(
        serde_json::json!({
            "path": string(),
            "dropped_meta": array_of(string()),
            "unresolved_project": { "type": ["string", "null"] },
        }),
        &["path", "dropped_meta"],
    )
}

fn blackboard_flip_schema() -> Value {
    object(
        serde_json::json!({ "stage": string(), "owner": string() }),
        &["stage"],
    )
}

fn submit_schema() -> Value {
    object(
        serde_json::json!({
            "stored": { "type": "boolean" },
            "replaced": { "type": "boolean" },
        }),
        &["stored", "replaced"],
    )
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
