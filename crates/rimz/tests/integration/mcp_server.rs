//! `rimz mcp serve` integration tests: the stdio protocol a provider speaks to
//! a spawned server, and the tool calls it serves.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use rimz::mcp::catalog::Capability;
use rimz::mcp::wording::Wording;

use crate::common::Env;

const REPLY_DEADLINE: Duration = Duration::from_secs(60);

const ALL_TOOLS: [&str; 21] = [
    "lsp",
    "shell",
    "watch",
    "subagent",
    "agent",
    "team",
    "workflow",
    "schedule",
    "message",
    "ask",
    "tasks",
    "join",
    "stop",
    "self_stop",
    "self_compact",
    "self_molt",
    "notes",
    "blackboard_flip",
    "blackboard_record",
    "submit",
    "guide",
];

/// The LOAD cell of `tool`'s row in the Tools table of `explain --mcps`,
/// read only between the table's header and its total line, since the
/// tool text printed after it names every tool too.
fn tool_load(out: &str, tool: &str) -> String {
    out.lines()
        .skip_while(|line| !line.trim_start().starts_with("CAPABILITY"))
        .take_while(|line| !line.trim_start().starts_with("total:"))
        .find(|line| line.split_whitespace().nth(1) == Some(tool))
        .map(|line| {
            line.split_whitespace()
                .skip(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_else(|| panic!("no {tool} row in {out}"))
}

/// A spawned server, leading its own process group as a provider starts one.
pub(crate) struct McpServer {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    seen: Vec<String>,
    unclaimed: Vec<Value>,
}

impl McpServer {
    pub(crate) fn spawn(command: Command) -> Self {
        Self::spawn_with_stderr(command, Stdio::null())
    }

    fn spawn_with_stderr(mut command: Command, stderr: Stdio) -> Self {
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .expect("spawn rimz mcp serve");
        let stdout = child.stdout.take().expect("server stdout");
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            seen: Vec::new(),
            unclaimed: Vec::new(),
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(bytes).expect("write request");
        stdin.flush().expect("flush request");
    }

    fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        self.send_raw(&line);
    }

    fn next_line(&mut self, deadline: Instant) -> Option<Value> {
        let wait = deadline.saturating_duration_since(Instant::now());
        match self.lines.recv_timeout(wait) {
            Ok(line) => {
                let value = serde_json::from_str(&line)
                    .unwrap_or_else(|err| panic!("stdout line is not JSON ({err}): {line:?}"));
                self.seen.push(line);
                Some(value)
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }

    /// The reply to `id`, holding any other reply for a later claim.
    fn reply(&mut self, id: &Value) -> Value {
        if let Some(index) = self.unclaimed.iter().position(|reply| &reply["id"] == id) {
            return self.unclaimed.remove(index);
        }
        let deadline = Instant::now() + REPLY_DEADLINE;
        loop {
            let reply = self
                .next_line(deadline)
                .unwrap_or_else(|| panic!("no reply to {id}; saw {:?}", self.seen));
            if &reply["id"] == id {
                return reply;
            }
            self.unclaimed.push(reply);
        }
    }

    fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.reply(&json!(id))
    }

    pub(crate) fn initialize(&mut self) -> Value {
        let reply = self.request(
            0,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "0"},
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        reply
    }

    fn start_call(&mut self, id: i64, tool: &str, arguments: Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        }));
    }

    /// A tool call's result: its text and whether it is an error.
    pub(super) fn call(&mut self, id: i64, tool: &str, arguments: Value) -> (String, bool) {
        self.start_call(id, tool, arguments);
        tool_result(&self.reply(&json!(id)))
    }

    /// A tool call's answer, read as `tool_answer` reads it.
    pub(crate) fn answer(&mut self, id: i64, tool: &str, arguments: Value) -> (Value, bool) {
        self.start_call(id, tool, arguments);
        tool_answer(tool, &self.reply(&json!(id)))
    }

    /// Wait for the `notifications/tools/list_changed` a replaced server sends
    /// first, which `reply` may already have held while it read for a reply.
    #[cfg(target_os = "linux")]
    fn list_changed(&mut self) {
        let changed = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        if let Some(index) = self.unclaimed.iter().position(|line| line == &changed) {
            self.unclaimed.remove(index);
            return;
        }
        let line = self.next_line(Instant::now() + REPLY_DEADLINE);
        assert_eq!(line, Some(changed), "saw {:?}", self.seen);
    }

    fn assert_silent_for(&mut self, wait: Duration) {
        if let Some(line) = self.next_line(Instant::now() + wait) {
            panic!("unexpected output: {line}");
        }
    }

    fn wait_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + REPLY_DEADLINE;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll server") {
                return status;
            }
            assert!(Instant::now() < deadline, "server did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Close stdin, wait for the exit, and return the status with every line
    /// the server wrote.
    fn close(mut self) -> (ExitStatus, Vec<String>) {
        drop(self.stdin.take());
        let status = self.wait_exit();
        while self
            .next_line(Instant::now() + Duration::from_secs(5))
            .is_some()
        {}
        (status, std::mem::take(&mut self.seen))
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn tool_result(reply: &Value) -> (String, bool) {
    let result = reply
        .get("result")
        .unwrap_or_else(|| panic!("a tool result: {reply}"));
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("text content: {reply}"))
        .to_owned();
    (text, result["isError"] == json!(true))
}

/// A tool call's answer and whether it is a failure: the structured value of a
/// data answer or a failure, which its text item repeats as JSON, or a text
/// answer's text as a string. A data answer fits the output schema its tool
/// lists, and a failure names its error.
fn tool_answer(tool: &str, reply: &Value) -> (Value, bool) {
    let (text, is_error) = tool_result(reply);
    let schema = rimz::mcp::catalog::TOOLS
        .iter()
        .find(|entry| entry.name == tool)
        .and_then(rimz::mcp::catalog::Tool::output_schema);
    let Some(structured) = reply["result"].get("structuredContent") else {
        assert!(!is_error, "a failure carries structured content: {reply}");
        assert!(schema.is_none(), "{tool} lists an output schema: {reply}");
        return (Value::String(text), false);
    };
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("the text item is the structured JSON ({err}): {reply}"));
    assert_eq!(&parsed, structured, "{reply}");
    if is_error {
        assert!(structured["error"].is_string(), "{reply}");
        return (parsed, true);
    }
    let schema =
        schema.unwrap_or_else(|| panic!("{tool} answers data without an output schema: {reply}"));
    assert_fits(&schema, &parsed, tool);
    for key in parsed
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::keys)
    {
        assert!(
            schema["properties"].get(key).is_some(),
            "{tool}'s output schema lacks {key}: {reply}"
        );
    }
    (parsed, false)
}

#[track_caller]
fn join_one(joined: Value) -> Value {
    let items = joined["joined"]
        .as_array()
        .unwrap_or_else(|| panic!("join answer lacks `joined` array: {joined}"));
    assert_eq!(items.len(), 1, "expected one joined entry: {joined}");
    items[0].clone()
}

/// `value` fits `schema` in the keywords the catalog's output schemas use:
/// `type`, `required`, `properties`, and `items`.
fn assert_fits(schema: &Value, value: &Value, at: &str) {
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let fits = |expected: &Value| expected == kind || (expected == "number" && kind == "integer");
    match &schema["type"] {
        Value::Null => {}
        Value::Array(kinds) => assert!(kinds.iter().any(fits), "{at}: {value} is not {schema}"),
        expected => assert!(fits(expected), "{at}: {value} is not {expected}"),
    }
    for key in schema["required"].as_array().into_iter().flatten() {
        let key = key.as_str().unwrap();
        assert!(value.get(key).is_some(), "{at}: {value} lacks {key}");
    }
    if let (Some(properties), Some(object)) = (schema["properties"].as_object(), value.as_object())
    {
        for (key, property) in properties {
            if let Some(field) = object.get(key) {
                assert_fits(property, field, &format!("{at}.{key}"));
            }
        }
    }
    if let Some(items) = value.as_array().filter(|_| schema.get("items").is_some()) {
        for item in items {
            assert_fits(&schema["items"], item, &format!("{at}[]"));
        }
    }
}

pub(super) fn serve(env: &Env, args: &[&str]) -> McpServer {
    let mut command = env.rimz();
    command.args(["mcp", "serve"]).args(args);
    McpServer::spawn(command)
}

/// The server as the calling agent of `common::wait` starts it.
fn serve_as_agent(env: &Env) -> McpServer {
    let mut command = crate::common::wait::agent_wait(env);
    command.args(["mcp", "serve"]);
    McpServer::spawn(command)
}

/// The server as `serve_as_agent` starts it, on the tracing Zellij shim listing Zellij
/// terminals `panes`, each running `claude`; its `close-pane` drops the closed one.
fn serve_live(env: &Env, panes: &[u64]) -> McpServer {
    McpServer::spawn(live_server(env, panes))
}

/// The command of [`serve_live`]'s server, for a test that adds to its environment.
fn live_server(env: &Env, panes: &[u64]) -> Command {
    let session = env.resolve_workspace(&env.project_root).session_name;
    let listing = env.project_root.join("stop-panes.json");
    let rows: Vec<Value> = panes
        .iter()
        .map(|id| json!({"id": id, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": "claude"}))
        .collect();
    std::fs::write(&listing, serde_json::to_vec(&rows).unwrap()).unwrap();
    let mut command = crate::common::wait::agent_wait(env);
    command
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.project_root.join("stop-trace.log"),
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", listing)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session} [Created 1s ago]\n"),
        )
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "2000")
        .args(["mcp", "serve"]);
    command
}

/// Registers `name` (session `<name>-session`, launch `launch-<name>`) as `launch` says, in
/// Zellij terminal `pane` and owned by a process of its own that a stop can end, and returns
/// that process.
fn live_seat(env: &Env, name: &str, pane: u64, launch: rimz::agents::LaunchParams) -> Child {
    use crate::common::ScrubSessionEnvExt;
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};

    let session = format!("{name}-session");
    let process = Command::new("sleep")
        .scrub_session_env()
        .arg("30")
        .spawn()
        .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    let mut observation =
        AgentLifecycleObservation::new(Some(session.as_str().into()), LifecycleSignal::Registered);
    observation.agent_name = Some(name.to_owned());
    observation.launch_id = Some(format!("launch-{name}").into());
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.pane_id = Some(rimz::ids::PaneId::from_parts(
        rimz::ids::MuxName::Zellij,
        format!("terminal_{pane}"),
    ));
    observation.runtime_owner = Some(rimz::store::runtime::process_owner(
        rimz::pane::RuntimeOwnerKind::Agent,
        &session,
        process.id(),
    ));
    observation.launch = rimz::agents::LaunchParams {
        lane: Some(match launch.channel.as_deref() {
            Some(channel) => crate::common::wait::stamped_lane(env, &env.project_root, channel),
            None => rimz::worktree::own_lane(&env.project_root, &env.project_root),
        }),
        ..launch
    };
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    process
}

/// Records the provider's end of session `session`.
fn end_session(env: &Env, session: &str) {
    session_event(
        env,
        session,
        rimz::agents::LifecycleSignal::Ended,
        "SessionEnd",
    );
}

/// Appends `session`'s lifecycle `signal` as its provider's `event` hook would.
fn session_event(env: &Env, session: &str, signal: rimz::agents::LifecycleSignal, event: &str) {
    let observation = rimz::agents::AgentLifecycleObservation::new(Some(session.into()), signal);
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: rimz::ids::AgentKind::new_unchecked("claude"),
            event_name: event,
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
}

fn launched_by(launch: &str) -> rimz::agents::LaunchParams {
    rimz::agents::LaunchParams {
        launched_by: Some(Box::new(rimz::agents::LaunchedBy {
            kind: rimz::ids::AgentKind::new_unchecked("claude"),
            agent_id: rimz::ids::AgentSessionId::from(launch),
        })),
        ..rimz::agents::LaunchParams::default()
    }
}

fn child_of_caller() -> rimz::agents::LaunchParams {
    rimz::agents::LaunchParams {
        parent_agent_id: Some(rimz::ids::AgentSessionId::from("launch-session")),
        parent_agent_kind: Some(rimz::ids::AgentKind::new_unchecked("claude")),
        launch_depth: Some(1),
        ..rimz::agents::LaunchParams::default()
    }
}

/// A `subagent` call launches the child in a one-shot `rimz mcp run-one` child, in the caller's
/// room and recorded as the caller's child, from a server whose process cwd is outside the room;
/// `tasks` then lists it under the id the launch answered. A subagent's call answers the library's
/// refusal and launches nothing.
#[cfg(unix)]
#[test]
fn a_subagent_call_launches_a_child_of_the_caller_from_outside_the_room() {
    use crate::common::room::{MATERIALIZED_ROOM_PANES, bind_child_panes, seed_live_zellij_room};
    use rimz::agents::LaunchParams;
    use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let env = Env::new();
    env.install_agent_hooks("codex");
    crate::common::trust_codex_preflight_hooks(&env);
    crate::common::trust_codex_project(&env, &env.project_root);
    env.install_agent_hooks("qwen");
    let agent_bin = crate::common::write_failing_agent_shim(&env, "codex", 1);
    crate::common::write_failing_agent_shim(&env, "qwen", 1);
    let shell = crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).expect("record room");
    let seed = |launch: &str, name: &str, pane: &str, launch_params: LaunchParams| {
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(format!("{name}-session")),
                    launch_id: Some(AgentSessionId::from(launch)),
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch: launch_params,
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane)),
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed an agent");
    };
    seed(
        "parent-launch",
        "parent",
        "terminal_2",
        LaunchParams::default(),
    );
    seed(
        "child-launch",
        "child",
        "terminal_1",
        LaunchParams {
            parent_agent_id: Some(AgentSessionId::from("elsewhere-launch")),
            parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
            launch_depth: Some(1),
            ..LaunchParams::default()
        },
    );
    seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").expect("write presence fixture");
    let trace = env.project_root.join("launch-trace.log");
    let outside = tempfile::tempdir().expect("a directory outside the room");
    let serve = |launch: &str| {
        let mut command = env.rimz();
        command
            .current_dir(outside.path())
            .args(["mcp", "serve", "--launch-env"])
            .env("RIMZ_MCP_SERVE", "rimz-subagents")
            .env("RIMZ_MCP_CWD", &env.project_root)
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, launch)
            .env("SHELL", &shell)
            .env("PATH", crate::common::path_with_front(&agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_PRESENCE_PLUGIN", &presence)
            .env("ZELLIJ_PANE_ID", "2")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", MATERIALIZED_ROOM_PANES);
        let mut server = McpServer::spawn(command);
        server.initialize();
        server
    };
    let call = json!({"profile": "codex", "prompt": "audit the parser"});

    let mut refused = serve("child-launch");
    let (answer, is_error) = refused.answer(1, "subagent", call.clone());
    assert!(is_error, "{answer}");
    assert_eq!(
        answer,
        json!({"error": "launch refused: subagents cannot launch agents or subagents. Do the work \
            yourself and report the result to your caller; do not retry this command."})
    );
    assert!(
        rimz::harness::run::list(store.paths())
            .expect("list runs")
            .is_empty()
    );

    let mut server = serve("parent-launch");
    let binder = bind_child_panes(&store, &trace, &workspace.session_name);
    let (answer, is_error) = server.answer(1, "subagent", call);
    assert!(!is_error, "{answer}");
    drop(binder);
    let runs = rimz::harness::run::list(store.paths()).expect("list runs");
    let [run] = runs.as_slice() else {
        panic!("one run: {runs:?}")
    };
    let name = run.agent_name.clone().expect("a minted petname");
    let id = format!("subagent:{name}");
    assert_eq!(answer["id"], json!(id), "{answer}");
    assert_eq!(answer["status"], json!("running"), "{answer}");
    assert_eq!(
        answer["report"],
        json!(
            "a SUBAGENT_REPORT message to you once every subagent you have running settles; keep \
             working or end your turn"
        ),
        "{answer}"
    );
    assert!(answer.get("warnings").is_none(), "{answer}");
    assert!(run.subagent, "{run:?}");
    assert_eq!(
        std::fs::canonicalize(&run.worktree_path).unwrap(),
        std::fs::canonicalize(&env.project_root).unwrap()
    );
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("launch history")
        .agents;
    let child = agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some(name.as_str()))
        .expect("the child's launch row");
    assert_eq!(
        child.parent_agent_id,
        Some(AgentSessionId::from("parent-launch")),
        "{child:?}"
    );
    let (listed, is_error) = server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), [id.as_str()], "{listed}");

    let binder = bind_child_panes(&store, &trace, &workspace.session_name);
    let (answer, is_error) = server.answer(
        3,
        "subagent",
        json!({"profile": "qwen", "prompt": "audit the lexer", "effort": "high"}),
    );
    assert!(!is_error, "{answer}");
    drop(binder);
    fn non_gate_warnings(answer: &serde_json::Value) -> Vec<&str> {
        answer["warnings"]
            .as_array()
            .expect("warnings array")
            .iter()
            .map(|entry| entry.as_str().expect("warning string"))
            .filter(|line| !line.starts_with("rimz: waiting to start: queued: "))
            .collect()
    }
    assert_eq!(
        non_gate_warnings(&answer),
        vec!["warning: `qwen` effort high is unsupported on qwen; launching without it"],
        "{answer}"
    );

    // A timeout past the last representable instant fails after the plan's notice.
    let (answer, is_error) = server.answer(
        4,
        "subagent",
        json!({
            "profile": "qwen",
            "prompt": "audit the lexer",
            "effort": "high",
            "timeout": "100000000h",
        }),
    );
    assert!(is_error, "{answer}");
    assert!(
        answer["error"]
            .as_str()
            .is_some_and(|error| error.starts_with("computing subagent kill deadline")),
        "{answer}"
    );
    assert_eq!(
        non_gate_warnings(&answer),
        vec!["warning: `qwen` effort high is unsupported on qwen; launching without it"],
        "{answer}"
    );
    assert_eq!(
        rimz::harness::run::list(store.paths())
            .expect("list runs")
            .len(),
        2,
        "the failed launch starts no run"
    );
}

#[cfg(unix)]
#[test]
fn a_subagent_call_routes_harness_and_refuses_incompatible_model_or_unknown_harness() {
    use crate::common::room::{MATERIALIZED_ROOM_PANES, bind_child_panes, seed_live_zellij_room};
    use rimz::agents::LaunchParams;
    use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let env = Env::new();
    env.install_agent_hooks("claude");
    env.install_agent_hooks("codex");
    env.install_agent_hooks("pi");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::trust_codex_preflight_hooks(&env);
    crate::common::trust_codex_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "subagents",
        "opus-reviewer",
        "description: Opus reviewer\nharness: claude\nmodel: opus\ntools: [Read]",
        "Review carefully.",
    );
    let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 1);
    crate::common::write_failing_agent_shim(&env, "codex", 1);
    crate::common::write_failing_agent_shim(&env, "pi", 1);
    let shell = crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).expect("record room");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("parent-session"),
                launch_id: Some(AgentSessionId::from("parent-launch")),
                agent_name: "parent".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed parent");
    seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").expect("write presence fixture");
    let trace = env.project_root.join("launch-trace.log");
    let mut command = env.rimz();
    command
        .args(["mcp", "serve", "--launch-env"])
        .env("RIMZ_MCP_SERVE", "rimz-subagents")
        .env("RIMZ_MCP_CWD", &env.project_root)
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch")
        .env("SHELL", &shell)
        .env("PATH", crate::common::path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_PRESENCE_PLUGIN", &presence)
        .env("ZELLIJ_PANE_ID", "2")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", MATERIALIZED_ROOM_PANES);
    let mut server = McpServer::spawn(command);
    server.initialize();

    // Harness alone (and harness with a blank model) refuses with profile facts in tool terms.
    for (id, args) in [
        (
            1,
            json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "codex"}),
        ),
        (
            11,
            json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "codex", "model": "   "}),
        ),
    ] {
        let (alone, is_error) = server.answer(id, "subagent", args);
        assert!(is_error, "{alone}");
        let err = alone["error"].as_str().unwrap_or("");
        assert!(
            err.contains("Subagent profile `opus-reviewer` runs `opus`, a Claude model")
                && err.contains("`harness` alone does not change the model")
                && !err.contains("--model")
                && !err.contains("--tier")
                && !err.contains("--harness"),
            "harness alone must explain in tool terms: {alone}"
        );
    }

    // Explicit incompatible harness + model refuses in tool terms with no CLI flags or tier.
    let (incompatible, is_error) = server.answer(
        12,
        "subagent",
        json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "codex", "model": "opus"}),
    );
    assert!(is_error, "{incompatible}");
    let err = incompatible["error"].as_str().unwrap_or("");
    assert!(
        err.contains("`opus` is a Claude model, and harness `codex` cannot run it; pass a Codex `model` or drop `harness`.")
            && !err.contains("--model")
            && !err.contains("--tier")
            && !err.contains("--harness"),
        "incompatible harness/model must explain fix in tool terms: {incompatible}"
    );

    // Unknown profile with harness alone falls back to plain tool-term refusal.
    let (missing, is_error) = server.answer(
        13,
        "subagent",
        json!({"profile": "no-such-profile", "prompt": "audit", "harness": "codex"}),
    );
    assert!(is_error, "{missing}");
    let err = missing["error"].as_str().unwrap_or("");
    assert!(
        err.contains(
            "Harness `codex` alone does not change the model; pass the `model` you want with it, or drop `harness`."
        ) && !err.contains("--model")
            && !err.contains("--tier")
            && !err.contains("--harness"),
        "unknown profile + harness alone must fall back to plain refusal: {missing}"
    );

    // Harnesses whose adapters take no per-launch model refuse the pin in tool terms whether or
    // not a model is supplied.
    for (id, name, args) in [
        (
            14,
            "droid",
            json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "droid"}),
        ),
        (
            15,
            "droid",
            json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "droid", "model": "opus"}),
        ),
        (
            16,
            "deepseek",
            json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "deepseek", "model": "deepseek-v4-pro"}),
        ),
    ] {
        let (refused, is_error) = server.answer(id, "subagent", args);
        assert!(is_error, "{refused}");
        let err = refused["error"].as_str().unwrap_or("");
        let want = format!(
            "Harness `{name}` takes no model, so `harness` cannot pin it; launch `{name}` by name instead."
        );
        assert!(
            err.contains(&want)
                && !err.contains("--model")
                && !err.contains("--tier")
                && !err.contains("--harness"),
            "no-model harness pin must refuse in tool terms: {refused}"
        );
    }
    assert!(
        rimz::harness::run::list(store.paths())
            .expect("list runs")
            .is_empty(),
        "harness refusals start no run"
    );

    let (unknown, is_error) = server.answer(
        2,
        "subagent",
        json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "nosuch"}),
    );
    assert!(is_error, "{unknown}");
    let err = unknown["error"].as_str().unwrap_or("");
    assert!(
        err.contains("nosuch") && err.contains("claude") && err.contains("codex"),
        "unknown harness must list registered runtimes: {unknown}"
    );
    assert!(
        rimz::harness::run::list(store.paths())
            .expect("list runs")
            .is_empty(),
        "unknown harness refusal starts no run"
    );

    let binder = bind_child_panes(&store, &trace, &workspace.session_name);
    let (ok, is_error) = server.answer(
        3,
        "subagent",
        json!({"profile": "opus-reviewer", "prompt": "audit", "harness": "pi", "model": "opus"}),
    );
    assert!(!is_error, "{ok}");
    drop(binder);
    let runs = rimz::harness::run::list(store.paths()).expect("list runs");
    let [run] = runs.as_slice() else {
        panic!("one run: {runs:?}");
    };
    let name = run.agent_name.as_deref().expect("minted petname");
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("launch history")
        .agents;
    let child = agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some(name))
        .expect("child launch row");
    assert_eq!(child.kind.as_str(), "pi", "{child:?}");
    assert_eq!(child.model.as_deref(), Some("opus"), "{child:?}");
    assert_eq!(
        child.record.as_ref().and_then(|r| r.harness.as_deref()),
        Some("pi"),
        "{child:?}"
    );
}

/// A live room with a git checkout, a `worker` profile, and a `solo` team, whose servers run
/// from a directory outside it as the agent `parent-launch` or the subagent `child-launch`.
#[cfg(unix)]
struct LayoutRoom {
    env: Env,
    store: rimz::Store,
    session: String,
    agent_bin: std::path::PathBuf,
    shell: std::path::PathBuf,
    presence: std::path::PathBuf,
    trace: std::path::PathBuf,
    outside: tempfile::TempDir,
}

#[cfg(unix)]
impl LayoutRoom {
    fn new() -> Self {
        use crate::common::git::git;
        use crate::common::room::{MATERIALIZED_ROOM_PANES, seed_live_zellij_room};
        use rimz::agents::LaunchParams;
        use rimz::ids::{AgentKind, AgentSessionId};

        let env = Env::new();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "rimz@example.test"],
            &["config", "user.name", "RimZ Test"],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            git(&env.project_root, args);
        }
        env.install_agent_hooks("claude");
        crate::common::trust_claude_project(&env, &env.project_root);
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\ntools: []",
            "",
        );
        crate::common::write_definition(
            &env,
            "teams",
            "solo",
            "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
            "Complete the work.",
        );
        let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 1);
        let shell = crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]);
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        store.record_workspace(&workspace).expect("record room");
        for (launch, name, pane, launch_params) in [
            (
                "parent-launch",
                "parent",
                "terminal_2",
                LaunchParams::default(),
            ),
            (
                "child-launch",
                "child",
                "terminal_1",
                LaunchParams {
                    parent_agent_id: Some(AgentSessionId::from("elsewhere-launch")),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    ..LaunchParams::default()
                },
            ),
        ] {
            seed_agent(
                &store,
                &workspace,
                launch,
                name,
                pane,
                launch_params,
                &env.project_root,
            );
        }
        seed_live_zellij_room(
            store.runtime_paths(),
            &workspace.session_name,
            serde_json::from_str(MATERIALIZED_ROOM_PANES).unwrap(),
        );
        let presence = env.home_root.join("presence.wasm");
        std::fs::write(&presence, b"test-presence").expect("write presence fixture");
        let trace = env.home_root.join("launch-trace.log");
        Self {
            session: workspace.session_name,
            store,
            agent_bin,
            shell,
            presence,
            trace,
            outside: tempfile::tempdir().expect("a directory outside the room"),
            env,
        }
    }

    fn serve(&self, launch: &str) -> McpServer {
        self.serve_capabilities(launch, "rimz-agents,rimz-teams")
    }

    fn serve_capabilities(&self, launch: &str, capabilities: &str) -> McpServer {
        use crate::common::room::MATERIALIZED_ROOM_PANES;

        let mut command = self.env.rimz();
        command
            .current_dir(self.outside.path())
            .args(["mcp", "serve", "--launch-env"])
            .env("RIMZ_MCP_SERVE", capabilities)
            .env("RIMZ_MCP_CWD", &self.env.project_root)
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, launch)
            .env("SHELL", &self.shell)
            .env("PATH", crate::common::path_with_front(&self.agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &self.trace)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env("RIMZ_PRESENCE_PLUGIN", &self.presence)
            .env("ZELLIJ_PANE_ID", "2")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", self.session),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", MATERIALIZED_ROOM_PANES);
        let mut server = McpServer::spawn(command);
        server.initialize();
        server
    }

    /// `rimz <args>` run as the parent agent from the room, through the same fake room the
    /// server launches into.
    fn cli(&self, args: &[&str]) -> std::process::Output {
        self.cli_as("parent-launch", "2", &self.env.project_root, args)
    }

    /// `rimz <args>` run as agent `launch` in zellij pane `pane` from `cwd`, through the same
    /// fake room the server launches into.
    fn cli_as(
        &self,
        launch: &str,
        pane: &str,
        cwd: &std::path::Path,
        args: &[&str],
    ) -> std::process::Output {
        use crate::common::room::MATERIALIZED_ROOM_PANES;

        self.env
            .rimz()
            .current_dir(cwd)
            .args(["--mux", "zellij"])
            .args(args)
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, launch)
            .env("SHELL", &self.shell)
            .env("PATH", crate::common::path_with_front(&self.agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &self.trace)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env("RIMZ_PRESENCE_PLUGIN", &self.presence)
            .env("ZELLIJ_PANE_ID", pane)
            .env("ZELLIJ_SESSION_NAME", &self.session)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", self.session),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", MATERIALIZED_ROOM_PANES)
            .output()
            .expect("run rimz")
    }

    fn agents(&self) -> Vec<rimz::agents::AgentState> {
        self.store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("launch history")
            .agents
    }

    /// Registers launched `seat` as live in zellij pane `pane`, its provider process the
    /// returned sleep, as its provider's session start would.
    fn register(&self, seat: &rimz::agents::AgentState, pane: &str) -> std::process::Child {
        use crate::common::ScrubSessionEnvExt;

        let process = Command::new("sleep")
            .scrub_session_env()
            .arg("30")
            .spawn()
            .unwrap();
        let session = format!("{}-session", seat.name.as_deref().expect("a seat name"));
        let mut observation = rimz::agents::AgentLifecycleObservation::new(
            Some(session.as_str().into()),
            rimz::agents::LifecycleSignal::Registered,
        );
        observation.agent_name.clone_from(&seat.name);
        observation.launch_id = Some(seat.agent_id.clone());
        observation.worktree_path.clone_from(&seat.worktree_path);
        observation.pane_id = Some(rimz::ids::PaneId::from_parts(
            rimz::ids::MuxName::Zellij,
            pane,
        ));
        observation.runtime_owner = Some(rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            &session,
            process.id(),
        ));
        observation.launch = rimz::agents::LaunchParams {
            team: seat.team.clone(),
            role: seat.role.clone(),
            lane: seat.lane.clone(),
            ..launched_by("parent-launch")
        };
        let workspace = self.env.resolve_workspace(&self.env.project_root);
        self.store
            .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                workspace.session_name,
                "claude",
                "SessionStart",
                &observation,
            ))
            .expect("the seat goes live");
        process
    }
}

/// `rimz agents P "..." --timeout` without `-p` gives the staying launch its call deadline, the
/// launch plus the timeout, and `--stay` a rest; a launch that opens no fresh seat refuses them.
#[cfg(unix)]
#[test]
fn a_cli_launch_with_a_timeout_records_its_deadline_from_the_launch() {
    let room = LayoutRoom::new();
    let before = jiff::Timestamp::now();
    let out = room.cli(&[
        "agents",
        "worker",
        "audit the parser",
        "-n",
        "timed",
        "--bg",
        "--new-tab",
        "--timeout",
        "1h",
        "--stay",
        "10m",
    ]);
    assert!(out.status.success(), "{out:?}");
    let agents = room.agents();
    let seat = agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some("timed"))
        .expect("the launch row");
    let launch_id = seat.launch_id.clone().expect("a launch id");
    let record = rimz::store::call::load(room.store.paths(), &launch_id)
        .unwrap()
        .expect("the call record");
    assert!(record.stay, "{record:?}");
    assert_eq!(record.rest_secs, Some(600), "{record:?}");
    assert!(record.created_at >= before, "{record:?}");
    assert_eq!(
        record.deadline,
        Some(record.created_at + std::time::Duration::from_secs(3600)),
        "{record:?}"
    );

    let rows = room.agents().len();
    let out = room.cli(&[
        "agents",
        "worker,worker",
        "audit the parser",
        "--stay",
        "10m",
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        stderr
            .contains("`worker,worker` is a layout of several seats; `--stay` launches one agent"),
        "{stderr}"
    );
    assert!(!stderr.contains("`agent` launches one"), "{stderr}");
    assert_eq!(room.agents().len(), rows, "a refused launch opens nothing");

    let config = room.env.rimz_home().join("config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[agents.commands]\ntailer = 'true'\n");
    std::fs::write(&config, text).unwrap();
    for (argv, refusal) in [
        (
            &["agents", "solo", "build it", "--stay", "10m"][..],
            "`solo` is a team; `--stay` launches one agent",
        ),
        (
            &["agents", "solo", "build it", "--stay", "false"],
            "`solo` is a team; `--stay false` launches one agent",
        ),
        (
            &["agents", "solo", "build it", "--schema", "object"],
            "`solo` is a team; `--schema` launches one agent",
        ),
        (
            &["agents", "tailer", "--timeout", "1m"],
            "`tailer` runs no agent; `--timeout` needs one",
        ),
    ] {
        let out = room.cli(argv);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{argv:?}: {out:?}");
        assert!(stderr.contains(refusal), "{argv:?}: {stderr}");
        assert_eq!(
            room.agents().len(),
            rows,
            "{argv:?}: a refused launch opens nothing"
        );
    }
}

/// `rimz teams <team> --timeout` records the team launch's deadline on its call record, counted
/// from the launch, as the `team` tool's `timeout` does.
#[cfg(unix)]
#[test]
fn a_cli_team_launch_with_a_timeout_records_its_deadline_from_the_launch() {
    let room = LayoutRoom::new();
    let before = jiff::Timestamp::now();
    let out = room.cli(&[
        "teams",
        "solo",
        "build it",
        "-w",
        "demo",
        "--bg",
        "--new-tab",
        "--timeout",
        "8h",
    ]);
    assert!(out.status.success(), "{out:?}");
    let agents = room.agents();
    let seat = agents
        .iter()
        .find(|agent| agent.team.as_deref() == Some("solo"))
        .expect("the seat's launch row");
    let launch_id = seat.launch_id.clone().expect("a launch id");
    let record = rimz::store::call::load(room.store.paths(), &launch_id)
        .unwrap()
        .expect("the call record");
    assert!(record.created_at >= before, "{record:?}");
    assert_eq!(
        record.deadline,
        Some(record.created_at + std::time::Duration::from_secs(8 * 3600)),
        "{record:?}"
    );
}

/// An `agent` call opens a persistent peer started by the caller in a new tab, from a server
/// whose process directory is outside the room, and the answered id works in `tasks`, `join`,
/// and `stop`. Every refusal answers before anything launches.
#[cfg(unix)]
#[test]
fn an_agent_call_opens_a_peer_of_the_caller_from_outside_the_room() {
    let room = LayoutRoom::new();
    let rows = room.agents().len();
    let call = json!({"profile": "worker", "prompt": "audit the parser", "description": "audit"});

    let (answer, is_error) = room.serve("child-launch").answer(1, "agent", call.clone());
    assert!(is_error, "{answer}");
    assert_eq!(
        answer,
        json!({"error": "launch refused: subagents cannot launch agents or subagents. Do the work \
            yourself and report the result to your caller; do not retry this command."})
    );
    let (answer, is_error) = room
        .serve("unknown-launch")
        .answer(1, "agent", call.clone());
    assert!(is_error, "{answer}");
    assert_eq!(
        answer["error"],
        json!(
            "launch refused: RimZ could not resolve the calling agent's durable launch identity, \
             so it cannot safely verify the configured chain limit. Launching another agent from \
             here is not permitted; do not retry this command."
        ),
    );
    let mut server = room.serve("parent-launch");
    for (id, profile, error) in [
        (2, "solo", "`solo` is a team; launch it with `team`"),
        (
            3,
            "worker,worker",
            "`worker,worker` is a layout of several seats; `agent` launches one",
        ),
    ] {
        let (answer, is_error) =
            server.answer(id, "agent", json!({"profile": profile, "prompt": "p"}));
        assert!(is_error, "{answer}");
        assert_eq!(answer["error"], json!(error), "{answer}");
    }
    assert_eq!(room.agents().len(), rows, "a refusal launches nothing");

    let (answer, is_error) = server.answer(4, "agent", call);
    assert!(!is_error, "{answer}");
    let agents = room.agents();
    let peer = agents
        .iter()
        .find(|agent| agent.profile.as_deref() == Some("worker"))
        .expect("the peer's launch row");
    let name = peer.name.clone().expect("a handle");
    let id = format!("agent:{name}");
    assert_eq!(answer["id"], json!(id), "{answer}");
    assert_eq!(answer["status"], json!("running"), "{answer}");
    assert_eq!(
        answer["report"],
        json!(
            "no report comes; `join` on the id is the way to its answers (pass `report: true` \
             for an AGENT_REPORT)"
        ),
        "{answer}"
    );
    assert_eq!(peer.report_to, rimz::agents::ReportTo::Nobody);
    let peer_runs = rimz::harness::run::list(room.store.paths()).unwrap();
    let launch_run = peer_runs
        .iter()
        .find(|run| {
            run.peer
                .as_ref()
                .is_some_and(|p| Some(&p.launch_id) == peer.launch_id.as_ref())
        })
        .expect("default agent launch run");
    assert_eq!(launch_run.report_to, rimz::store::run::ReportTo::Nobody);
    assert_eq!(
        peer.launcher().map(|(_, id)| id.to_string()),
        Some("parent-launch".to_owned()),
    );
    assert_eq!(
        std::fs::canonicalize(peer.worktree_path.as_deref().unwrap()).unwrap(),
        std::fs::canonicalize(&room.env.project_root).unwrap()
    );
    let trace = std::fs::read_to_string(&room.trace).unwrap();
    assert!(trace.contains("new-tab"), "{trace}");

    let (listed, is_error) = server.answer(5, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), [id.as_str()], "{listed}");
    assert_eq!(
        listed["tasks"][0]["on_your_stop"],
        json!("outlives"),
        "{listed}"
    );
    let (joined, is_error) = server.answer(6, "join", json!({"ids": [id], "timeout": "1s"}));
    assert!(!is_error, "{joined}");
    let joined = join_one(joined);
    assert_eq!(joined["status"], json!("running"), "{joined}");
    let (stopped, is_error) = server.answer(7, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped["id"], json!(id), "{stopped}");

    // Opting in with `report: true` asks for an AGENT_REPORT and stamps `ReportTo::Launcher`.
    let (opted, is_error) = server.answer(
        8,
        "agent",
        json!({"profile": "worker", "prompt": "audit again", "name": "reporter", "report": true}),
    );
    assert!(!is_error, "{opted}");
    assert_eq!(
        opted["report"],
        json!(
            "an AGENT_REPORT message to you once every reporting agent you launched has settled; \
             keep working or end your turn"
        ),
        "{opted}"
    );
    let opted_peer = room
        .agents()
        .into_iter()
        .find(|agent| agent.name.as_deref() == Some("reporter"))
        .expect("reporter launch row");
    assert_eq!(opted_peer.report_to, rimz::agents::ReportTo::Launcher);
    let opted_run = rimz::harness::run::list(room.store.paths())
        .unwrap()
        .into_iter()
        .find(|run| {
            run.peer
                .as_ref()
                .is_some_and(|p| Some(&p.launch_id) == opted_peer.launch_id.as_ref())
        })
        .expect("opted-in launch run");
    assert_eq!(opted_run.report_to, rimz::store::run::ReportTo::Launcher);
}

/// An `agent` call with `stay: false` and a `timeout` opens one task that closes once its turn
/// ends, and records the call its deadline is read from.
#[cfg(unix)]
#[test]
fn an_agent_call_for_one_task_records_its_deadline() {
    let room = LayoutRoom::new();
    let mut server = room.serve("parent-launch");
    let call = json!({
        "profile": "worker",
        "prompt": "audit the parser",
        "name": "tasker",
        "worktree": "audit",
        "stay": false,
        "timeout": "30m",
    });
    let (refused, is_error) = server.answer(
        1,
        "agent",
        json!({"profile": "worker,worker", "prompt": "p", "stay": false}),
    );
    assert!(is_error, "{refused}");
    assert_eq!(
        refused["error"],
        json!("`worker,worker` is a layout of several seats; `agent` launches one"),
        "{refused}"
    );
    let (answer, is_error) = server.answer(2, "agent", call);
    assert!(!is_error, "{answer}");
    assert_eq!(answer["status"], json!("running"), "{answer}");
    assert_eq!(
        answer["report"],
        json!(
            "an AGENT_REPORT message to you once a turn ends with nothing owed, then it closes; \
             keep working or end your turn"
        ),
        "{answer}"
    );
    assert_eq!(answer["id"], json!("agent:tasker"), "{answer}");
    let agents = room.agents();
    let worker = agents
        .iter()
        .find(|agent| agent.profile.as_deref() == Some("worker"))
        .expect("the worker's launch row");
    assert_eq!(worker.name.as_deref(), Some("tasker"));
    let checkout = worker.worktree_path.as_deref().expect("a checkout");
    assert!(
        checkout.ends_with("/audit") && checkout != room.env.project_root.display().to_string(),
        "`worktree` places it in its own checkout, as on the peer path: {checkout}"
    );
    let trace = std::fs::read_to_string(&room.trace).unwrap();
    let tabs: Vec<&str> = trace
        .lines()
        .filter(|line| line.contains("new-tab"))
        .collect();
    assert!(
        tabs.iter().any(|line| line.contains("#audit")),
        "a background tab titled by its lane: {tabs:?}"
    );
    assert!(!trace.contains("run claude"), "{tabs:?}");
    let launch_id = worker.launch_id.clone().expect("a launch id");
    let record = rimz::store::call::load(room.store.paths(), &launch_id)
        .unwrap()
        .expect("the call record");
    assert!(!record.stay, "{record:?}");
    assert_eq!(record.answer_type, None, "{record:?}");
    assert_eq!(
        record
            .deadline
            .map(|deadline| deadline.duration_since(record.created_at)),
        Some(jiff::SignedDuration::from_mins(30)),
    );
    assert!(!record.owes_answer());

    // `stay: false` with `report: false` suppresses the report while keeping the one-task run.
    let (silent, is_error) = server.answer(
        3,
        "agent",
        json!({
            "profile": "worker",
            "prompt": "quick check",
            "name": "silent-tasker",
            "stay": false,
            "report": false,
        }),
    );
    assert!(!is_error, "{silent}");
    assert_eq!(
        silent["report"],
        json!(
            "no report comes (`report: false`); `join` on the id is the way to its answer, and \
             it closes once a turn ends with nothing owed"
        ),
        "{silent}"
    );
    let silent_run = rimz::harness::run::list(room.store.paths())
        .unwrap()
        .into_iter()
        .find(|run| run.agent_name.as_deref() == Some("silent-tasker"))
        .expect("silent one-task run");
    assert_eq!(silent_run.report_to, rimz::store::run::ReportTo::Nobody);
}

/// An `agent` call with a rest stays: it opens a staying peer and records the rest on its call,
/// which books no close before the launch's first turn ends.
#[cfg(unix)]
#[test]
fn an_agent_call_with_a_rest_stays_and_records_its_rest() {
    let room = LayoutRoom::new();
    let mut server = room.serve("parent-launch");
    let (answer, is_error) = server.answer(
        1,
        "agent",
        json!({"profile": "worker", "prompt": "audit the parser", "stay": "10m"}),
    );
    assert!(!is_error, "{answer}");
    assert_eq!(answer["status"], json!("running"), "{answer}");
    let agents = room.agents();
    let peer = agents
        .iter()
        .find(|agent| agent.profile.as_deref() == Some("worker"))
        .expect("the peer's launch row");
    let trace = std::fs::read_to_string(&room.trace).unwrap();
    assert!(
        !trace.contains("run claude"),
        "a staying peer, not a run: {trace}"
    );
    let launch_id = peer.launch_id.clone().expect("a launch id");
    let record = rimz::store::call::load(room.store.paths(), &launch_id)
        .unwrap()
        .expect("the call record");
    assert!(
        record.stay && record.rest_secs == Some(600) && record.rest_booked_at.is_none(),
        "{record:?}"
    );
    assert!(
        !record.owes_answer() && record.deadline.is_none(),
        "{record:?}"
    );
    assert!(rimz::store::idle_stop::read(room.store.paths()).is_empty());
}

/// A `team` call opens the team's cohort in the named worktree, through a real launch: the
/// answered id is the seats' team instance, and `tasks`, `join`, and `stop` act on it. A second
/// call onto the live cohort says its brief went to the leader, so it is not sent again.
#[cfg(unix)]
#[test]
fn a_team_call_opens_its_cohort_in_the_named_worktree() {
    let room = LayoutRoom::new();
    let rows = room.agents().len();
    let mut server = room.serve("parent-launch");
    for (id, team, error) in [
        (
            1,
            "worker",
            "unknown team `worker`; configured teams: peer, solo",
        ),
        (
            2,
            "solo.lead",
            "`solo.lead` names one role; launch it with `agent`",
        ),
    ] {
        let (answer, is_error) = server.answer(
            id,
            "team",
            json!({"team": team, "prompt": "p", "worktree": "demo"}),
        );
        assert!(is_error, "{answer}");
        assert_eq!(answer["error"], json!(error), "{answer}");
    }
    assert_eq!(room.agents().len(), rows, "a refusal launches nothing");

    let call = json!({"team": "solo", "prompt": "build it", "worktree": "demo"});
    let (answer, is_error) = server.answer(3, "team", call.clone());
    assert!(!is_error, "{answer}");
    let agents = room.agents();
    let seat = agents
        .iter()
        .find(|agent| agent.team.as_deref() == Some("solo"))
        .expect("the seat's launch row");
    let id = format!("team:{}", seat.team_instance().expect("a team instance"));
    assert_eq!(id, "team:solo#demo");
    assert_eq!(answer["id"], json!(id), "{answer}");
    assert_eq!(
        answer["report"],
        json!(
            "no report comes; `join` on the id is the way to the answer (pass `report: true` \
             for a TEAM_REPORT at Done)"
        ),
        "{answer}"
    );
    assert_eq!(seat.report_to, rimz::agents::ReportTo::Nobody);
    let team_run =
        rimz::harness::run::open_team_run_for(room.store.paths(), &"solo#demo".parse().unwrap())
            .unwrap()
            .expect("default team run");
    assert_eq!(team_run.report_to, rimz::store::run::ReportTo::Nobody);
    assert!(room.env.home_root.join("project-worktrees/demo").exists());

    let (listed, is_error) = server.answer(4, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), [id.as_str()], "{listed}");
    let (joined, is_error) = server.answer(5, "join", json!({"ids": [id], "timeout": "1s"}));
    assert!(!is_error, "{joined}");
    let joined = join_one(joined);
    assert_eq!(joined["status"], json!("running"), "{joined}");

    let mut process = room.register(seat, "terminal_3");
    let (again, is_error) = server.answer(6, "team", call);
    process.kill().unwrap();
    process.wait().unwrap();
    assert!(is_error, "{again}");
    assert_eq!(
        again["error"],
        json!(
            "the cohort already live in this worktree took your brief: it went to its leader, and nothing new started"
        ),
        "{again}"
    );
    assert_eq!(
        again["hint"],
        json!("do not send the brief again; its leader answers in its own turn"),
    );
    let queued = room.store.list_messages().expect("the message queue");
    assert!(
        queued.iter().any(|message| message.text == "build it"),
        "{queued:?}"
    );

    let (stopped, is_error) = server.answer(7, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped["id"], json!(id), "{stopped}");

    // Opting in with `report: true` opens a reporting team run and says TEAM_REPORT comes.
    let (opted, is_error) = server.answer(
        8,
        "team",
        json!({"team": "solo", "prompt": "build it", "worktree": "demo-report", "report": true}),
    );
    assert!(!is_error, "{opted}");
    assert_eq!(
        opted["report"],
        json!(
            "a TEAM_REPORT message to you each time the team's board reaches Done; keep working \
             or end your turn"
        ),
        "{opted}"
    );
    let opted_run = rimz::harness::run::open_team_run_for(
        room.store.paths(),
        &"solo#demo-report".parse().unwrap(),
    )
    .unwrap()
    .expect("opted-in team run");
    assert_eq!(opted_run.report_to, rimz::store::run::ReportTo::Launcher);
}

#[cfg(unix)]
#[test]
fn mcp_team_fills_partly_live_lane_and_refuses_fully_live_lane() {
    use rimz::agents::LaunchParams;

    let room = LayoutRoom::new();
    crate::common::write_definition(
        &room.env,
        "teams",
        "forge",
        "layout: coder/scout,reviewer\nleader: coder\nstages: [Build, Review]\nroles:\n  \
         - {role: coder, profile: worker, owns: [Build]}\n  \
         - {role: scout, profile: worker}\n  \
         - {role: reviewer, profile: worker, owns: [Review]}",
        "Work together.",
    );
    let wt_out = room
        .env
        .rimz()
        .args(["worktree", "new", "partial"])
        .output()
        .unwrap();
    assert!(wt_out.status.success(), "{wt_out:?}");
    let worktree =
        rimz::worktree::worktree_path(&room.env.project_root, &Default::default(), "partial")
            .unwrap();
    let worktree = std::fs::canonicalize(&worktree).unwrap_or(worktree);
    crate::common::trust_claude_project(&room.env, &worktree);
    let workspace = room.env.resolve_workspace(&room.env.project_root);
    let lane = rimz::worktree::own_lane(&room.env.project_root, &worktree);

    let seed_seat = |id: &str, name: &str, role: &str, ordinal: u32, pane: &str| {
        seed_agent(
            &room.store,
            &workspace,
            id,
            name,
            pane,
            LaunchParams {
                lane: Some(lane.clone()),
                team: Some("forge".into()),
                role: Some(role.into()),
                launch_ordinal: Some(ordinal),
                ..LaunchParams::default()
            },
            &worktree,
        );
    };
    seed_seat("coder-live", "otter", "coder", 0, "terminal_3");
    seed_seat("scout-live", "lynx", "scout", 1, "terminal_4");

    let mut server = room.serve("parent-launch");
    let (filled, is_error) = server.answer(
        1,
        "team",
        json!({"team": "forge", "prompt": "fix the footer", "worktree": "partial", "report": true}),
    );
    assert!(!is_error, "{filled}");
    assert_eq!(filled["id"], json!("team:forge#partial"), "{filled}");
    assert_eq!(
        filled["report"],
        json!(
            "no report comes: this launch joined a team that was already running and keeps its \
             own report; `join` on the id is the way to the answer"
        ),
        "{filled}"
    );
    assert_eq!(
        filled["warnings"],
        json!([
            "forge#partial was already running: started reviewer fresh and sent your brief to \
             its live leader; stopping this id closes every seat"
        ]),
        "{filled}"
    );
    let messages = room.store.list_messages().unwrap();
    assert!(
        messages.iter().any(|msg| {
            msg.launch_id.as_ref().map(|id| id.as_str()) == Some("coder-live")
                && msg.text == "fix the footer"
        }),
        "{messages:?}"
    );

    let agents = room.agents();
    let reviewer = agents
        .iter()
        .find(|agent| {
            agent.team.as_deref() == Some("forge")
                && agent.role.as_deref() == Some("reviewer")
                && agent.lane_name().as_ref().map(|lane| lane.as_str()) == Some("partial")
        })
        .expect("fresh reviewer seat");
    let mut rev_proc = room.register(reviewer, "terminal_5");
    let (full, is_error) = server.answer(
        2,
        "team",
        json!({"team": "forge", "prompt": "second brief", "worktree": "partial"}),
    );
    rev_proc.kill().unwrap();
    rev_proc.wait().unwrap();
    assert!(is_error, "fully live team must stay an error: {full}");
    assert_eq!(
        full["error"],
        json!(
            "the cohort already live in this worktree took your brief: it went to its leader, \
             and nothing new started"
        ),
        "{full}"
    );

    let wt_out = room
        .env
        .rimz()
        .args(["worktree", "new", "no-leader"])
        .output()
        .unwrap();
    assert!(wt_out.status.success(), "{wt_out:?}");
    let wt_no_leader =
        rimz::worktree::worktree_path(&room.env.project_root, &Default::default(), "no-leader")
            .unwrap();
    let wt_no_leader = std::fs::canonicalize(&wt_no_leader).unwrap_or(wt_no_leader);
    crate::common::trust_claude_project(&room.env, &wt_no_leader);
    let nl_lane = rimz::worktree::own_lane(&room.env.project_root, &wt_no_leader);
    seed_agent(
        &room.store,
        &workspace,
        "scout-only",
        "lynx-two",
        "terminal_6",
        LaunchParams {
            lane: Some(nl_lane),
            team: Some("forge".into()),
            role: Some("scout".into()),
            launch_ordinal: Some(1),
            ..LaunchParams::default()
        },
        &wt_no_leader,
    );
    let (fresh_leader, is_error) = server.answer(
        3,
        "team",
        json!({"team": "forge", "prompt": "take over", "worktree": "no-leader", "report": true}),
    );
    assert!(!is_error, "{fresh_leader}");
    assert_eq!(
        fresh_leader["report"],
        json!(
            "a TEAM_REPORT message to you each time the team's board reaches Done; keep working \
             or end your turn"
        ),
        "{fresh_leader}"
    );
    let warnings = fresh_leader["warnings"]
        .as_array()
        .expect("fill warning array");
    assert_eq!(warnings.len(), 1, "{fresh_leader}");
    assert!(
        !warnings[0]
            .as_str()
            .unwrap_or_default()
            .contains("already running without"),
        "{fresh_leader}"
    );

    crate::common::write_definition(
        &room.env,
        "teams",
        "headless",
        "layout: first,second\nstages: [Build, Review]\nroles:\n  \
         - {role: first, profile: worker, owns: [Build]}\n  \
         - {role: second, profile: worker, owns: [Review]}",
        "Work without an explicit leader key.",
    );
    let headless_wt_out = room
        .env
        .rimz()
        .args(["worktree", "new", "headless-wt"])
        .output()
        .unwrap();
    assert!(headless_wt_out.status.success(), "{headless_wt_out:?}");
    let headless_wt =
        rimz::worktree::worktree_path(&room.env.project_root, &Default::default(), "headless-wt")
            .unwrap();
    let headless_wt = std::fs::canonicalize(&headless_wt).unwrap_or(headless_wt);
    crate::common::trust_claude_project(&room.env, &headless_wt);
    let headless_lane = rimz::worktree::own_lane(&room.env.project_root, &headless_wt);
    seed_agent(
        &room.store,
        &workspace,
        "second-only",
        "fox",
        "terminal_7",
        LaunchParams {
            lane: Some(headless_lane),
            team: Some("headless".into()),
            role: Some("second".into()),
            launch_ordinal: Some(1),
            ..LaunchParams::default()
        },
        &headless_wt,
    );
    let (headless_fill, is_error) = server.answer(
        4,
        "team",
        json!({"team": "headless", "prompt": "take over", "worktree": "headless-wt", "report": true}),
    );
    assert!(!is_error, "{headless_fill}");
    assert_eq!(
        headless_fill["report"],
        json!(
            "a TEAM_REPORT message to you each time the team's board reaches Done; keep working \
             or end your turn"
        ),
        "{headless_fill}"
    );
}

/// Edge cases on `report` for MCP `agent`:
/// 1. `report: true` on a provider that cannot report preserves the "cannot report" wording.
/// 2. `report: true` on a `team.role` seat says no `AGENT_REPORT` comes (opening the team's run
///    names `TEAM_REPORT` at Done; seating into an already-open team says a seat does not report on
///    its own, and so does the seat's CLI receipt from the leader's shell).
/// 3. `timeout` on a no-report launch promises no report, keeps `ReportTo::Nobody`, and leaves the
///    answer readable via `join`.
#[cfg(unix)]
#[test]
fn mcp_agent_report_edge_cases_cover_unreportable_provider_team_seat_and_timeout() {
    let room = LayoutRoom::new();
    let reg = room
        .env
        .rimz()
        .args(["agents", "register", "testbot"])
        .output()
        .unwrap();
    assert!(
        reg.status.success(),
        "register testbot failed: {}",
        String::from_utf8_lossy(&reg.stderr)
    );
    let bot_bin = crate::common::write_failing_agent_shim(&room.env, "testbot", 0);
    std::fs::copy(bot_bin.join("testbot"), room.agent_bin.join("testbot")).unwrap();
    crate::common::write_definition(
        &room.env,
        "teams",
        "duo",
        "layout: lead,helper\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: \
         worker, owns: [Build]}\n  - {role: helper, profile: worker}",
        "Complete the work.",
    );

    let mut server = room.serve("parent-launch");

    // 1. Unreportable provider with `report: true` keeps the "cannot report" wording.
    let (unreportable, is_error) = server.answer(
        1,
        "agent",
        json!({"profile": "testbot", "prompt": "go", "report": true}),
    );
    assert!(!is_error, "{unreportable}");
    assert_eq!(
        unreportable["report"],
        json!(
            "no report comes, since this agent's provider cannot report; `join` on the id is the \
             way to its answers"
        ),
        "{unreportable}"
    );

    // 2. `report: true` on a `team.role` seat: lead opens a reporting team run, helper does not.
    let (lead_ans, is_error) = server.answer(
        2,
        "agent",
        json!({
            "profile": "duo.lead",
            "prompt": "lead it",
            "worktree": "duo-optin",
            "report": true,
        }),
    );
    assert!(!is_error, "{lead_ans}");
    assert_eq!(
        lead_ans["report"],
        json!(
            "no AGENT_REPORT comes, since this agent is a seat of team `duo`: a TEAM_REPORT \
             message reaches you each time `team:duo#duo-optin`'s board reaches Done; `join` on \
             the id is the way to this seat's answer, and `tasks` lists it under \
             `team:duo#duo-optin`"
        ),
        "{lead_ans}"
    );
    let team_run = rimz::harness::run::open_team_run_for(
        room.store.paths(),
        &"duo#duo-optin".parse().unwrap(),
    )
    .unwrap()
    .expect("lead opened team run");
    assert_eq!(team_run.report_to, rimz::store::run::ReportTo::Launcher);

    let lead = room
        .agents()
        .into_iter()
        .find(|agent| agent.team.as_deref() == Some("duo") && agent.role.as_deref() == Some("lead"))
        .expect("lead row");
    let mut live_lead = room.register(&lead, "terminal_4");
    let mut seat_server = room.serve(lead.agent_id.as_str());
    let (helper_ans, is_error) = seat_server.answer(
        1,
        "agent",
        json!({"profile": "helper", "prompt": "help", "report": true}),
    );
    assert!(!is_error, "{helper_ans}");
    assert_eq!(
        helper_ans["report"],
        json!(
            "no AGENT_REPORT comes, since this agent is a seat of team `duo`: a seat does not \
             report on its own; `join` on the id is the way to its answer, and `tasks` lists it \
             under `team:duo#duo-optin`"
        ),
        "{helper_ans}"
    );
    let checkout = std::path::Path::new(lead.worktree_path.as_deref().expect("lead's checkout"));
    let out = room.cli_as(
        lead.agent_id.as_str(),
        "4",
        checkout,
        &["agents", "helper", "--prompt", "help", "--report"],
    );
    assert!(out.status.success(), "{out:?}");
    let receipt = String::from_utf8_lossy(&out.stdout);
    assert!(
        receipt.ends_with(
            "This launch joined duo#duo-optin's open run, and a seat does not report on its own: \
             no TEAM_REPORT will reach you from this launch.\nTo block until Done: rimz teams \
             wait duo#duo-optin\n"
        ),
        "{receipt}"
    );
    assert!(
        receipt.contains("  prompt    → @helper  \"help\"\n"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("<- leader"),
        "only the leader's seat is marked: {receipt}"
    );
    let joined_run = rimz::harness::run::open_team_run_for(
        room.store.paths(),
        &"duo#duo-optin".parse().unwrap(),
    )
    .unwrap()
    .expect("the run the seat joined");
    assert_eq!(joined_run.report_to, rimz::store::run::ReportTo::Launcher);
    assert_eq!(joined_run.reader, team_run.reader);
    // From outside the team, a one-seat launch starts a fresh seat when no live member holds that
    // role, and prompts that seat once it is live.
    let to_helper = [
        "agents",
        "duo.helper",
        "--worktree",
        "duo-optin",
        "--prompt",
        "help",
    ];
    crate::common::fail_starting_launches(&room.store);
    let helpers_before: std::collections::HashSet<_> = room
        .agents()
        .into_iter()
        .filter(|agent| agent.role.as_deref() == Some("helper"))
        .map(|agent| agent.agent_id)
        .collect();
    let readded = room.cli(&to_helper);
    assert!(readded.status.success(), "{readded:?}");
    let readded_stderr = String::from_utf8_lossy(&readded.stderr);
    assert!(
        readded_stderr.contains(
            "duo#duo-optin is already running without its helper seat; starting a fresh one\n"
        ),
        "{readded_stderr}"
    );
    let helper = room
        .agents()
        .into_iter()
        .find(|agent| {
            agent.role.as_deref() == Some("helper") && !helpers_before.contains(&agent.agent_id)
        })
        .expect("re-added helper row");
    let helper_name = helper.name.as_deref().expect("re-added helper name");
    let readded_stdout = String::from_utf8_lossy(&readded.stdout);
    assert!(
        readded_stdout.contains("  prompt    → @helper  \"help\"\n"),
        "{readded_stdout}"
    );
    assert!(
        readded_stdout.contains(&format!("  @helper (@{helper_name})")),
        "{readded_stdout}"
    );
    assert!(
        !readded_stdout.contains("<- leader"),
        "only the leader's seat is marked: {readded_stdout}"
    );
    let mut live_helper = room.register(&helper, "terminal_6");
    let sent = room.cli(&to_helper);
    assert!(sent.status.success(), "{sent:?}");
    let notice = String::from_utf8_lossy(&sent.stderr);
    assert!(
        notice.contains("duo#duo-optin is already running; prompt sent to its helper seat\n"),
        "{notice}"
    );
    live_helper.kill().unwrap();
    live_helper.wait().unwrap();
    live_lead.kill().unwrap();
    live_lead.wait().unwrap();

    // 3. `timeout` on a no-report staying launch promises no report (not even on timeout) and
    // records `Nobody`.
    let (timed_stay, is_error) = server.answer(
        3,
        "agent",
        json!({
            "profile": "worker",
            "prompt": "verdict?",
            "name": "judger",
            "timeout": "1h",
        }),
    );
    assert!(!is_error, "{timed_stay}");
    assert_eq!(
        timed_stay["report"],
        json!(
            "no report comes; `join` on the id is the way to its answers (pass `report: true` \
             for an AGENT_REPORT)"
        ),
        "{timed_stay}"
    );
    let judger = room
        .agents()
        .into_iter()
        .find(|agent| agent.name.as_deref() == Some("judger"))
        .expect("judger launch row");
    assert_eq!(judger.report_to, rimz::agents::ReportTo::Nobody);
    let judger_run = rimz::harness::run::list(room.store.paths())
        .unwrap()
        .into_iter()
        .find(|run| {
            run.peer
                .as_ref()
                .is_some_and(|p| Some(&p.launch_id) == judger.launch_id.as_ref())
        })
        .expect("judger launch run");
    assert_eq!(judger_run.report_to, rimz::store::run::ReportTo::Nobody);
    // `owed_wake` checks `OwedWake::Subagents` before `OwedWake::Team`: returning `Some(Team)`
    // (from case 2's `report: true` team) proves `judger` (with `timeout` and no `report`) holds
    // no agent wait on its launcher.
    let snapshot = room.store.snapshot().unwrap();
    let parent = snapshot
        .agents
        .iter()
        .find(|a| a.launch_id.as_deref() == Some("parent-launch"))
        .expect("parent");
    assert!(
        !parent.pending_waits.iter().any(|wait| matches!(
            wait.trigger,
            rimz::agents::PendingWaitTrigger::Subagent { .. }
        )),
        "no-report timeout launch holds no agent wait on the launcher: {:?}",
        parent.pending_waits
    );
    assert_eq!(
        rimz::harness::owed::owed_wake(&room.store, &parent.kind, &parent.agent_id).unwrap(),
        Some(rimz::harness::owed::OwedWake::Team),
        "only case 2's reporting team owes a wake; judger owes none"
    );

    let mut live_judger = room.register(&judger, "terminal_5");
    let judger_hook = |event: &str, prompt: &str, answer: &str| {
        let mut command = room.env.hook_command("claude");
        command
            .env("RIMZ_BIN", room.env.rimz_bin())
            .env("RIMZ_AGENT_KIND", "claude")
            .env("ZELLIJ_PANE_ID", "5")
            .env("RIMZ_AGENT_ID", judger.agent_id.as_str());
        let out = room
            .env
            .spawn_payload(
                command,
                &json!({
                    "hook_event_name": event,
                    "session_id": "judger-session",
                    "cwd": room.env.project_root,
                    "prompt": prompt,
                    "last_assistant_message": answer,
                })
                .to_string(),
            )
            .wait_with_output()
            .unwrap();
        assert!(
            out.status.success(),
            "judger hook {event} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        room.env.drain_hooks();
    };
    judger_hook("UserPromptSubmit", "verdict?", "");
    judger_hook("Stop", "", "verdict: ok");
    let (joined, is_error) =
        server.answer(4, "join", json!({"ids": ["agent:judger"], "timeout": "1s"}));
    assert!(!is_error, "{joined}");
    let joined = join_one(joined);
    assert_eq!(joined["status"], json!("done"), "{joined}");
    assert_eq!(joined["result"], json!("verdict: ok"), "{joined}");
    live_judger.kill().unwrap();
    live_judger.wait().unwrap();
}

/// A worktree whose cohort has closed is entered again while it holds no work. Once it holds an
/// uncommitted file a plain launch is refused, and the hint names `existing` on both `agent` and
/// `team`, which then launches; `fresh` is refused as an unknown field on both.
///
/// The seat never goes live, so the entry and the refusal come from `worktree_entry::check`.
#[cfg(unix)]
#[test]
fn a_closed_worktree_refusal_hints_in_the_called_tools_terms() {
    let room = LayoutRoom::new();
    let mut server = room.serve("parent-launch");
    let worktrees = room.env.home_root.join("project-worktrees");
    let call = json!({"profile": "worker", "prompt": "p", "worktree": "closed-agent"});
    let (opened, is_error) = server.answer(1, "agent", call.clone());
    assert!(!is_error, "{opened}");
    let (entered, is_error) = server.answer(11, "agent", call.clone());
    assert!(!is_error, "{entered}");
    std::fs::write(worktrees.join("closed-agent/unfinished.txt"), "keep\n").unwrap();
    let (refused, is_error) = server.answer(2, "agent", call.clone());
    assert!(is_error, "{refused}");
    assert_eq!(
        refused["hint"],
        json!("set `existing` to start a new session in this worktree"),
        "{refused}"
    );
    let mut old_flag = call.clone();
    old_flag["fresh"] = json!(true);
    let (unknown, is_error) = server.answer(21, "agent", old_flag);
    assert!(is_error, "{unknown}");
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("unknown field `fresh`"),
        "{unknown}"
    );
    let mut existing = call;
    existing["existing"] = json!(true);
    let (relaunched, is_error) = server.answer(3, "agent", existing);
    assert!(!is_error, "{relaunched}");

    let call = json!({"team": "solo", "prompt": "p", "worktree": "closed-team"});
    let (opened, is_error) = server.answer(4, "team", call.clone());
    assert!(!is_error, "{opened}");
    crate::common::fail_starting_launches(&room.store);
    let (entered, is_error) = server.answer(41, "team", call.clone());
    assert!(!is_error, "{entered}");
    crate::common::fail_starting_launches(&room.store);
    std::fs::write(worktrees.join("closed-team/unfinished.txt"), "keep\n").unwrap();
    let (refused, is_error) = server.answer(5, "team", call.clone());
    assert!(is_error, "{refused}");
    assert_eq!(
        refused["hint"],
        json!("set `existing` to start new sessions in this worktree"),
        "{refused}"
    );
    let mut old_flag = call.clone();
    old_flag["fresh"] = json!(true);
    let (unknown, is_error) = server.answer(51, "team", old_flag);
    assert!(is_error, "{unknown}");
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("unknown field `fresh`"),
        "{unknown}"
    );
    let mut existing = call;
    existing["existing"] = json!(true);
    let (relaunched, is_error) = server.answer(6, "team", existing);
    assert!(!is_error, "{relaunched}");
}

/// A `team` call enters an external PR tree `rimz worktree new --from-pr` made while its `HEAD` is
/// the PR head, and refuses it while a commit only the tree has sits on top.
#[cfg(unix)]
#[test]
fn a_team_call_enters_an_external_pr_tree_at_its_head() {
    use crate::common::git::git;
    let room = LayoutRoom::new();
    let root = &room.env.project_root;
    let origin = room.env.home_root.join("origin.git");
    let origin = origin.to_str().unwrap();
    git(root, &["init", "-q", "--bare", origin]);
    git(root, &["remote", "add", "origin", origin]);
    git(root, &["push", "-q", "origin", "main"]);
    crate::common::git::commit_file(root, "outside.txt", "outside\n", "outside work");
    git(root, &["push", "-q", "origin", "HEAD:refs/pull/1/head"]);
    git(root, &["reset", "-q", "--hard", "HEAD~1"]);
    let checkout = room
        .env
        .rimz()
        .args([
            "worktree",
            "new",
            "review/x",
            "--from-pr",
            "1",
            "--allow-external",
        ])
        .output()
        .unwrap();
    assert!(checkout.status.success(), "{checkout:?}");
    let tree = room.env.home_root.join("project-worktrees/review-x");
    crate::common::trust_claude_project(&room.env, &tree);
    let mut server = room.serve("parent-launch");
    let call = json!({"team": "solo", "prompt": "p", "worktree": "review/x"});
    crate::common::git::commit_file(&tree, "on-top.txt", "local\n", "on top");
    let (refused, is_error) = server.answer(1, "team", call.clone());
    assert!(is_error, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("worktree `review-x` has work in progress"),
        "{refused}"
    );
    assert_eq!(
        refused["hint"],
        json!("set `existing` to start new sessions in this worktree"),
        "{refused}"
    );
    git(&tree, &["reset", "-q", "--hard", "HEAD~1"]);
    let (entered, is_error) = server.answer(2, "team", call);
    assert!(!is_error, "{entered}");
}

/// `agent` and `team` take no `from_pr`: a call carrying one is refused as an unknown field
/// before anything launches.
#[cfg(unix)]
#[test]
fn a_from_pr_call_is_refused_as_an_unknown_field() {
    let room = LayoutRoom::new();
    let mut server = room.serve("parent-launch");
    let before = room.agents().len();
    for (id, tool, call) in [
        (
            1,
            "agent",
            json!({"profile": "solo.lead", "prompt": "p", "from_pr": "1"}),
        ),
        (
            2,
            "team",
            json!({"team": "solo", "prompt": "p", "from_pr": "1"}),
        ),
    ] {
        let (refused, is_error) = server.answer(id, tool, call);
        assert!(is_error, "{refused}");
        let error = refused["error"].as_str().unwrap();
        assert!(error.starts_with("invalid arguments: "), "{refused}");
        assert!(error.contains("unknown field `from_pr`"), "{refused}");
    }
    assert_eq!(room.agents().len(), before, "nothing launched");
}

/// A caller whose recorded checkout is in another repository gets the tools' cross-repository
/// refusal from `agent` and `team`, worded for a tool caller, and no worktree appears in the
/// room's repository.
#[cfg(unix)]
#[test]
fn a_caller_in_another_repository_gets_the_cross_repository_refusal() {
    use crate::common::git::git;

    let room = LayoutRoom::new();
    let other = room.env.home_root.join("other-repo");
    std::fs::create_dir_all(&other).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "rimz@example.test"],
        &["config", "user.name", "RimZ Test"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        git(&other, args);
    }
    let other = std::fs::canonicalize(&other).unwrap();
    crate::common::trust_claude_project(&room.env, &other);
    let workspace = room.env.resolve_workspace(&room.env.project_root);
    seed_agent(
        &room.store,
        &workspace,
        "stranger-launch",
        "stranger",
        "terminal_2",
        rimz::agents::LaunchParams::default(),
        &other,
    );
    let mut server = room.serve("stranger-launch");
    let room_root = std::fs::canonicalize(&room.env.project_root).unwrap();
    let refusal = format!(
        "this agent's checkout is in another repository than room root {}; `worktree` works \
         only from the room's checkout",
        room_root.display()
    );
    for (id, tool, call) in [
        (
            1,
            "agent",
            json!({"profile": "worker", "prompt": "p", "worktree": "elsewhere-agent"}),
        ),
        (
            2,
            "team",
            json!({"team": "solo", "prompt": "p", "worktree": "elsewhere-team"}),
        ),
    ] {
        let name = call["worktree"].as_str().unwrap().to_owned();
        let (answer, is_error) = server.answer(id, tool, call);
        assert!(is_error, "{answer}");
        assert_eq!(answer["error"], json!(refusal), "{answer}");
        assert!(
            !room
                .env
                .home_root
                .join("project-worktrees")
                .join(&name)
                .exists(),
            "{tool} made a worktree in the room's repository"
        );
    }
}

/// A seat of a team launched through `agent`, by a literal `<team>.<role>` or by a bare role the
/// caller's lane qualifies, answers its `agent:` id with the way to its answer: no AGENT_REPORT
/// comes, `join` on the id answers, and `tasks` lists the seat under its team.
#[cfg(unix)]
#[test]
fn an_agent_call_that_seats_a_team_says_how_its_answer_comes() {
    let room = LayoutRoom::new();
    crate::common::write_definition(
        &room.env,
        "teams",
        "duo",
        "layout: lead,helper\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: \
         worker, owns: [Build]}\n  - {role: helper, profile: worker}",
        "Complete the work.",
    );
    let seat_answer = |answer: &Value, role: &str| {
        let agents = room.agents();
        let seat = agents
            .iter()
            .find(|agent| {
                agent.team.as_deref() == Some("duo") && agent.role.as_deref() == Some(role)
            })
            .unwrap_or_else(|| panic!("the {role} seat's launch row: {answer}"))
            .clone();
        let team = format!("team:{}", seat.team_instance().expect("a team instance"));
        assert_eq!(
            answer["id"],
            json!(format!("agent:{}", seat.name.as_deref().unwrap())),
            "{answer}"
        );
        assert_eq!(
            answer["report"],
            json!(format!(
                "no AGENT_REPORT comes, since this agent is a seat of team `duo`: `join` on the \
                 id is the way to its answer, and `tasks` lists it under `{team}`"
            )),
            "{answer}"
        );
        (seat, team)
    };

    let mut server = room.serve("parent-launch");
    let (answer, is_error) = server.answer(
        1,
        "agent",
        json!({"profile": "duo.lead", "prompt": "lead it", "worktree": "duo-lane"}),
    );
    assert!(!is_error, "{answer}");
    let (lead, team) = seat_answer(&answer, "lead");
    assert_eq!(team, "team:duo#duo-lane");
    let (listed, is_error) = server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), [team.as_str()], "{listed}");

    let mut live = room.register(&lead, "terminal_3");
    let mut seat = room.serve(lead.agent_id.as_str());
    let (answer, is_error) =
        seat.answer(1, "agent", json!({"profile": "helper", "prompt": "help"}));
    assert!(!is_error, "{answer}");
    let (_, helper_team) = seat_answer(&answer, "helper");
    assert_eq!(helper_team, team);
    let (listed, is_error) = seat.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), [team.as_str()], "{listed}");
    live.kill().unwrap();
    live.wait().unwrap();
}

/// A bad `name` is refused before anything opens: no worktree appears.
#[cfg(unix)]
#[test]
fn an_agent_call_with_a_bad_name_is_refused_before_a_worktree_exists() {
    let room = LayoutRoom::new();
    let (answer, is_error) = room.serve("parent-launch").answer(
        1,
        "agent",
        json!({"profile": "worker", "prompt": "p", "name": "bad name", "worktree": "named"}),
    );
    assert!(is_error, "{answer}");
    assert_eq!(
        answer["error"],
        json!("invalid agent name `bad name`; use ASCII letters, numbers, and `-`"),
        "{answer}"
    );
    assert!(!room.env.home_root.join("project-worktrees/named").exists());
}

#[cfg(unix)]
#[test]
fn mcp_agent_call_refuses_under_unreadable_core_config() {
    let room = LayoutRoom::new();
    let config = room.env.rimz_home().join("config.toml");
    std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();
    let events_before = room.env.store().read_events().unwrap().len();
    let (answer, is_error) =
        room.serve("parent-launch")
            .answer(1, "agent", json!({"profile": "worker", "prompt": "p"}));
    assert!(is_error, "{answer}");
    let err = answer["error"].as_str().unwrap_or("");
    assert!(
        err.contains("cannot launch:")
            && err.contains(&config.display().to_string())
            && err.contains("rimz config get"),
        "{answer}"
    );
    assert_eq!(
        room.env.store().read_events().unwrap().len(),
        events_before,
        "refused MCP agent launch must not append store events"
    );
}

#[cfg(unix)]
#[test]
fn mcp_team_call_refuses_under_unreadable_core_config() {
    let room = LayoutRoom::new();
    let config = room.env.rimz_home().join("config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[agents.commands]\ntailer = 'true'\n");
    std::fs::write(&config, text).unwrap();
    crate::common::write_definition(
        &room.env,
        "teams",
        "cmd-team",
        "layout: lead,tailer\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Work.",
    );
    std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();
    let events_before = room.env.store().read_events().unwrap().len();
    let (answer, is_error) = room.serve("parent-launch").answer(
        1,
        "team",
        json!({"team": "cmd-team", "prompt": "p", "worktree": "cmd-lane"}),
    );
    assert!(is_error, "{answer}");
    let err = answer["error"].as_str().unwrap_or("");
    assert!(
        err.contains("cannot launch:")
            && err.contains(&config.display().to_string())
            && err.contains("rimz config get"),
        "MCP team under broken core must report the core refusal, not team resolution:\n{answer}"
    );
    assert_eq!(
        room.env.store().read_events().unwrap().len(),
        events_before,
        "refused MCP team launch must not append store events"
    );
    assert!(
        !room
            .env
            .home_root
            .join("project-worktrees/cmd-lane")
            .exists(),
        "refused MCP team launch must not create a worktree"
    );
}

#[cfg(unix)]
#[test]
fn mcp_launch_tools_run_middleware_in_run_one_child() {
    let room = LayoutRoom::new();
    crate::common::write_definition(
        &room.env,
        "subagents",
        "helper",
        "description: Helper\nharness: claude\ntools: []",
        "",
    );
    let mw_dir = room.env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    let deny_path = mw_dir.join("deny.js");
    std::fs::write(
        &deny_path,
        "export default function (req, ctx) {\n\
         if (ctx.origin !== 'agent' || !ctx.caller) {\n\
           return reject('unexpected origin ' + ctx.origin);\n\
         }\n\
         return reject('blocked mcp ' + req.profile, ['fix mcp']);\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        room.env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
    )
    .unwrap();
    let events_before = room.env.store().read_events().unwrap().len();
    let mut server =
        room.serve_capabilities("parent-launch", "rimz-agents,rimz-teams,rimz-subagents");

    for (id, label, tool, args, expected_profile) in [
        (
            1,
            "agent stay",
            "agent",
            json!({"profile": "worker", "prompt": "p", "stay": true}),
            "worker",
        ),
        (
            2,
            "agent stay:false",
            "agent",
            json!({"profile": "worker", "prompt": "p", "stay": false}),
            "worker",
        ),
        (
            3,
            "team",
            "team",
            json!({"team": "solo", "prompt": "p", "worktree": "mw-team"}),
            "solo.lead",
        ),
        (
            4,
            "subagent",
            "subagent",
            json!({"profile": "helper", "prompt": "p"}),
            "helper",
        ),
    ] {
        let (answer, is_error) = server.answer(id, tool, args);
        assert!(is_error, "{label}: expected error, got {answer}");
        let err = answer["error"].as_str().unwrap_or("");
        assert!(
            err.contains(&deny_path.display().to_string())
                && err.contains(&format!("blocked mcp {expected_profile}"))
                && err.contains("fix mcp"),
            "{label}: unexpected error payload:\n{answer}"
        );
    }

    let events_after = room.env.store().read_events().unwrap();
    assert_eq!(
        events_after.len(),
        events_before,
        "refused MCP launches must not append store events: {events_after:?}"
    );
    assert!(
        !room
            .env
            .home_root
            .join("project-worktrees/mw-team")
            .exists(),
        "refused MCP team launch must not create a worktree"
    );
    assert!(
        !room.trace.exists(),
        "refused MCP launches must not reach the mux"
    );
}

/// Records agent `name` of launch `launch` as bound to `pane` in its checkout `worktree`.
#[cfg(unix)]
fn seed_agent(
    store: &rimz::Store,
    workspace: &rimz::ResolvedWorkspace,
    launch: &str,
    name: &str,
    pane: &str,
    launch_params: rimz::agents::LaunchParams,
    worktree: &std::path::Path,
) {
    use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(format!("{name}-session")),
                launch_id: Some(AgentSessionId::from(launch)),
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch: launch_params,
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane)),
                runtime_owner: None,
                worktree_path: Some(worktree.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed an agent");
}

/// The id of each row a `tasks` answer lists.
fn task_ids(listed: &Value) -> Vec<&str> {
    listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect()
}

/// Writes subagent `name`'s running supervised run and returns its id.
fn seed_subagent_run(env: &Env, name: &str) -> rimz::ids::RunId {
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        rimz::ids::AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some(format!("{name}-session").into());
    run.agent_name = Some(name.to_owned());
    run.status = rimz::store::run::RunStatus::Running;
    run.subagent = true;
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    run.run_id
}

fn assert_protocol_lines(lines: &[String]) {
    assert!(!lines.is_empty());
    for line in lines {
        let value: Value = serde_json::from_str(line).expect("protocol line");
        assert_eq!(value["jsonrpc"], "2.0", "{line}");
    }
}

fn notes_written(env: &Env) -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(&env.rimz_home().join("notes"), &mut found);
    found
}

#[test]
fn serve_in_a_terminal_prints_a_note_and_exits() {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let env = Env::new();
    // The note wins over `--launch-env`'s own early exit too.
    for extra in [&[][..], &["--launch-env"]] {
        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let mut command = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut command);
        command.cwd(&env.home_root);
        command.args(["mcp", "serve"]);
        command.args(extra);
        assert_terminal_note(pair, command);
    }
}

fn assert_terminal_note(pair: portable_pty::PtyPair, command: portable_pty::CommandBuilder) {
    use std::io::Read;

    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("rimz mcp serve kept reading a terminal");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{status:?}");
    let output = output.join().unwrap();
    assert!(
        output.contains("Claude, Codex, Antigravity, OpenCode, Pi, and Grok launches"),
        "{output}"
    );
    assert!(
        output.contains("rimz agents explain <profile> --mcps"),
        "{output}"
    );
    assert!(output.contains("rimz mcp tools"), "{output}");
    assert!(!output.contains("jsonrpc"), "{output}");
}

/// Under `--launch-env` the server serves what the launch's variables name, with their marks,
/// and runs each call in the launch's directory, not its own.
#[test]
fn launch_env_serves_the_launchs_selection_in_its_directory() {
    let env = Env::new();
    let launched = env.home_root.join("launched-here");
    std::fs::create_dir_all(&launched).unwrap();
    let launched = launched.canonicalize().unwrap();
    let mut command = env.rimz();
    command
        .args(["mcp", "serve", "--launch-env"])
        .env("RIMZ_MCP_SERVE", "rimz-watch:always,rimz-lsp")
        .env("RIMZ_MCP_CWD", &launched);
    let mut server = McpServer::spawn(command);
    server.initialize();
    let tools = server.request(1, "tools/list", json!({}));
    let always = Some(json!({"anthropic/alwaysLoad": true, "antigravity/alwaysLoad": true}));
    assert_eq!(
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| (tool["name"].clone(), tool.get("_meta").cloned()))
            .collect::<Vec<_>>(),
        [
            (json!("lsp"), None),
            (json!("watch"), always),
            (json!("tasks"), None),
            (json!("join"), None),
            (json!("stop"), None),
            (json!("guide"), None),
        ]
    );
    let (text, is_error) = server.call(2, "tasks", json!({}));
    assert!(is_error, "{text}");
    assert!(
        text.contains(&format!(
            "no room at {}: run `rimz start` there\"",
            launched.display()
        )),
        "{text}"
    );
    server.close();
}

/// Under `--launch-env` with nothing named the server exits 0 before it reads a request,
/// leaving one stderr line for agy's `/mcp` row; a value that does not parse is an error
/// naming its entry, and the flag refuses the argv selection flags.
#[test]
fn launch_env_with_nothing_served_exits_at_once() {
    let env = Env::new();
    for value in [None, Some("")] {
        let mut command = env.rimz();
        command.args(["mcp", "serve", "--launch-env"]);
        if let Some(value) = value {
            command.env("RIMZ_MCP_SERVE", value);
        }
        let mut server = McpServer::spawn(command);
        assert_eq!(server.wait_exit().code(), Some(0), "{value:?}");

        let mut command = env.rimz();
        command.args(["mcp", "serve", "--launch-env"]);
        if let Some(value) = value {
            command.env("RIMZ_MCP_SERVE", value);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "rimz mcp serve: RimZ serves no tools in this session, as expected in a \
             session RimZ did not launch or a launch whose profile serves none\n"
        );
    }

    let output = env
        .rimz()
        .args(["mcp", "serve", "--launch-env"])
        .env("RIMZ_MCP_SERVE", "rimz-watch,github")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "RIMZ_MCP_SERVE entry `github` is not a RimZ capability (rimz-lsp, rimz-shell, \
             rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, \
             rimz-message, rimz-ask, rimz-control, rimz-notes, rimz-blackboard, rimz-submit) with \
             an optional `:always` or `:deferred`, named once"
        ),
        "{stderr}"
    );
    assert!(output.stdout.is_empty(), "{output:?}");

    for flag in ["--only", "--always", "--deferred"] {
        let output = env
            .rimz()
            .args(["mcp", "serve", "--launch-env", flag, "rimz-lsp"])
            .env("RIMZ_MCP_SERVE", "rimz-lsp")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{flag}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("cannot be used with"),
            "{flag}: {output:?}"
        );
    }
}

#[test]
fn marked_capabilities_carry_their_load_mode_in_the_listing() {
    let env = Env::new();
    let meta = |args: &[&str]| {
        let mut server = serve(&env, args);
        server.initialize();
        let tools = server.request(1, "tools/list", json!({}));
        server.close();
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| (tool["name"].clone(), tool.get("_meta").cloned()))
            .collect::<Vec<_>>()
    };
    assert!(meta(&[]).iter().all(|(_, meta)| meta.is_none()));
    let always = Some(json!({"anthropic/alwaysLoad": true, "antigravity/alwaysLoad": true}));
    let deferred = Some(json!({"anthropic/alwaysLoad": false, "antigravity/alwaysLoad": false}));
    let only = [
        "--only",
        "rimz-lsp",
        "--only",
        "rimz-watch",
        "--only",
        "rimz-notes",
    ];
    let marks = ["--always", "rimz-lsp", "--deferred", "rimz-watch"];
    assert_eq!(
        meta(&[&only[..], &marks].concat()),
        [
            (json!("lsp"), always),
            (json!("watch"), deferred),
            (json!("tasks"), None),
            (json!("join"), None),
            (json!("stop"), None),
            (json!("notes"), None),
            (json!("guide"), None),
        ]
    );

    let output = env
        .rimz()
        .args([
            "mcp",
            "serve",
            "--always",
            "rimz-lsp",
            "--deferred",
            "rimz-lsp",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("rimz-lsp is marked both --always and --deferred"),
        "{output:?}"
    );
}

#[test]
fn tools_sizes_each_tool_and_json_is_the_servers_listing() {
    let env = Env::new();
    let run = |args: &[&str]| {
        let output = env
            .rimz()
            .args(["mcp", "tools"])
            .args(args)
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (output.status, text(&output.stdout), text(&output.stderr))
    };

    let (status, stdout, stderr) = run(&["--json", "--only", "rimz-watch"]);
    assert!(status.success(), "{stderr}");
    let printed: Value = serde_json::from_str(&stdout).expect("tools json");
    let mut server = serve(&env, &["--only", "rimz-watch"]);
    server.initialize();
    let listing = server.request(2, "tools/list", json!({}));
    assert_eq!(printed, listing["result"]);
    server.close();

    let (status, stdout, stderr) = run(&[]);
    assert!(status.success(), "{stderr}");
    let mut sum = 0;
    for name in ALL_TOOLS {
        let line = stdout
            .lines()
            .find(|line| line.split_whitespace().nth(1) == Some(name))
            .unwrap_or_else(|| panic!("{name}: {stdout}"));
        let size = line.split_whitespace().last().unwrap();
        sum += size.strip_prefix('~').unwrap().parse::<u64>().unwrap();
    }
    let total = stdout.lines().last().unwrap();
    assert_eq!(
        total,
        format!("total: ~{sum} tokens in {} tools", ALL_TOOLS.len()),
        "{stdout}"
    );

    let (status, _, stderr) = run(&["--only", "rimz-chat"]);
    assert_eq!(status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains(
            "expected one of rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes, rimz-blackboard"
        ),
        "{stderr}"
    );
}

#[test]
fn handshake_lists_the_tools_and_answers_only_known_methods() {
    let env = Env::new();
    let mut server = serve(&env, &[]);
    let discover = server.request(1, "server/discover", json!({}));
    assert_eq!(discover["error"]["code"], -32601, "{discover}");

    let init = server.initialize();
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], "2025-06-18", "{init}");
    assert_eq!(
        result["capabilities"],
        json!({"tools": {"listChanged": true}}),
        "{init}"
    );
    assert_eq!(result["serverInfo"]["name"], "rimz", "{init}");
    let instructions = result["instructions"].as_str().expect("instructions");
    let first = instructions.lines().next().expect("a first line");
    assert!(
        !first.is_empty() && first.chars().count() < 250,
        "{first:?}"
    );
    server.assert_silent_for(Duration::from_millis(300));

    let older = server.request(
        2,
        "initialize",
        json!({"protocolVersion": "2024-11-05", "capabilities": {}}),
    );
    assert_eq!(older["result"]["protocolVersion"], "2025-11-25", "{older}");

    assert_eq!(server.request(3, "ping", json!({}))["result"], json!({}));
    let tools = server.request(4, "tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names, ALL_TOOLS);
    for tool in tools["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert!(
            tool["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
    }

    let unknown = server.request(5, "resources/list", json!({}));
    assert_eq!(unknown["error"]["code"], -32601, "{unknown}");

    server.send_raw(b"{not json\n");
    let parse = server.reply(&Value::Null);
    assert_eq!(parse["error"]["code"], -32700, "{parse}");
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 999},
    }));
    assert_eq!(server.request(6, "ping", json!({}))["result"], json!({}));

    let (status, lines) = server.close();
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_protocol_lines(&lines);
}

#[test]
fn only_serves_the_named_capability() {
    let env = Env::new();
    let mut server = serve(&env, &["--only", "rimz-lsp"]);
    let init = server.initialize();
    assert_eq!(
        init["result"]["instructions"],
        Wording::built_in().instructions(&[Capability::Lsp]),
        "{init}"
    );
    let tools = server.request(1, "tools/list", json!({}));
    assert_eq!(
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].clone())
            .collect::<Vec<_>>(),
        [json!("lsp")]
    );
    server.start_call(2, "watch", json!({"when": "pr=merged"}));
    let wait = server.reply(&json!(2));
    assert!(wait["error"]["code"].is_i64(), "{wait}");
    server.start_call(3, "no_such_tool", json!({}));
    assert!(server.reply(&json!(3))["error"]["code"].is_i64());
    server.start_call(4, "guide", json!({"name": "conditions"}));
    let guide = server.reply(&json!(4));
    assert_eq!(guide["error"]["code"], -32602, "{guide}");

    let output = env
        .rimz()
        .args(["mcp", "serve", "--only", "rimz-nope"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}

/// `guide` is served beside a group that has a guide, answers a served name
/// with the guide's text, and any other name with the guides the launch has.
#[test]
fn guide_answers_a_served_guide_and_lists_the_served_guides_for_any_other() {
    let env = Env::new();
    let mut server = serve(&env, &["--only", "rimz-watch"]);
    server.initialize();
    let tools = server.request(1, "tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["watch", "tasks", "join", "stop", "guide"]);

    let (text, is_error) = server.call(2, "guide", json!({"name": "conditions"}));
    assert!(!is_error, "{text}");
    assert_eq!(
        Ok(text.as_str()),
        Wording::built_in().guide(&[Capability::Watch], "conditions")
    );
    for (id, name) in [(3, "rimz-watch/conditions"), (4, "rimz-lsp/conditions")] {
        let (failure, is_error) = server.answer(id, "guide", json!({"name": name}));
        assert!(is_error, "{failure}");
        assert_eq!(
            failure,
            json!({
                "error": format!("no guide {name:?}"),
                "hint": "this launch has: conditions",
            }),
        );
    }
    let (failure, is_error) = server.answer(5, "guide", json!({}));
    assert!(
        is_error
            && failure["error"]
                .as_str()
                .unwrap()
                .starts_with("invalid arguments: "),
        "{failure}"
    );
    let (status, lines) = server.close();
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_protocol_lines(&lines);
}

/// A replacement file under the home's `mcps/` reaches `tools/list`,
/// `initialize`, `rimz mcp tools`, and `rimz agents explain --mcps`, which
/// marks it with its path.
#[test]
fn a_replacement_reaches_every_reader_of_the_wording() {
    let env = Env::new();
    let mcps = env.rimz_home().join("mcps/rimz-watch");
    std::fs::create_dir_all(&mcps).unwrap();
    let list = format!(
        "Wait outside your turn, replaced. {}",
        "Each wait, its name. ".repeat(40)
    );
    std::fs::write(mcps.join("watch.md"), format!("{list}\n")).unwrap();
    std::fs::write(mcps.join("instructions.md"), "Use `watch`, replaced.\n").unwrap();

    let mut server = serve(&env, &["--only", "rimz-watch"]);
    let init = server.initialize();
    let instructions = init["result"]["instructions"].as_str().unwrap().to_owned();
    assert_eq!(
        instructions.lines().nth(1),
        Some("Use `watch`, replaced."),
        "{instructions}"
    );
    let listing = server.request(1, "tools/list", json!({}));
    let described = listing["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "watch")
        .map(|tool| tool["description"].clone());
    assert_eq!(described, Some(json!(list.trim())));
    server.close();

    let output = env
        .rimz()
        .args(["mcp", "tools", "--json", "--only", "rimz-watch"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed, listing["result"]);
    let output = env.rimz().args(["mcp", "tools"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let tokens: u64 = stdout
        .lines()
        .find(|line| line.split_whitespace().nth(1) == Some("watch"))
        .and_then(|line| line.split_whitespace().last())
        .and_then(|cell| cell.strip_prefix('~')?.parse().ok())
        .unwrap_or_else(|| panic!("no watch row: {stdout}"));
    assert!(tokens > 150, "{stdout}");
    assert!(output.stderr.is_empty(), "{output:?}");

    crate::common::write_definition(
        &env,
        "agents",
        "cwait",
        "description: cwait profile\nharness: claude\ntools: [Bash]\nmcps: [rimz-watch]",
        "",
    );
    let bin = crate::common::write_failing_agent_shim(&env, "claude", 0);
    let shell = crate::common::write_fake_login_shell(&env, "mcps-wording-sh", &[]);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = env
        .rimz()
        .args(["agents", "explain", "cwait", "--mcps"])
        .env("SHELL", shell)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let out = String::from_utf8(output.stdout).unwrap();
    assert!(out.contains(&instructions), "{out}");
    assert!(out.contains(list.trim()), "{out}");
    assert!(
        out.contains(&format!(
            " · text {})\n",
            mcps.join("instructions.md").display()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "· rimz-watch · load default · text {}\n",
            mcps.join("watch.md").display()
        )),
        "{out}"
    );
    assert!(out.contains("## watch\n~"), "{out}");
    assert_eq!(out.matches(" · text ").count(), 2, "{out}");
}

/// A launch whose home holds a rejected or misplaced wording file carries a
/// warning for each on its plan, which `rimz agents explain` prints; a clean
/// home carries none.
#[test]
fn a_bad_wording_file_warns_on_the_launch_plan() {
    let env = Env::new();
    crate::common::write_definition(
        &env,
        "agents",
        "cwait",
        "description: cwait profile\nharness: claude\ntools: [Bash]\nmcps: [rimz-watch]",
        "",
    );
    let explain = || {
        let bin = crate::common::write_failing_agent_shim(&env, "claude", 0);
        let shell = crate::common::write_fake_login_shell(&env, "mcps-wording-sh", &[]);
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = env
            .rimz()
            .args(["agents", "explain", "cwait"])
            .env("SHELL", shell)
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    let mcps = env.rimz_home().join("mcps");
    assert!(!explain().contains("mcps"), "{}", explain());

    std::fs::create_dir_all(mcps.join("rimz-watch")).unwrap();
    std::fs::create_dir_all(mcps.join("rimz-lsp")).unwrap();
    std::fs::write(mcps.join("rimz-watch/instructions.md"), " \n").unwrap();
    std::fs::write(mcps.join("rimz-lsp/watch.md"), "Misplaced.\n").unwrap();
    std::fs::write(mcps.join("rimz-lsp/lsp.md"), "\n").unwrap();
    let stderr = explain();
    let rejected = format!(
        "rimz: {} is not used, so the built-in text is served: it is empty\n",
        mcps.join("rimz-watch/instructions.md").display()
    );
    let misplaced = format!(
        "rimz: {} is ignored: RimZ has no wording file rimz-lsp/watch.md; it belongs at {}\n",
        mcps.join("rimz-lsp/watch.md").display(),
        mcps.join("rimz-watch/watch.md").display()
    );
    assert!(stderr.contains(&rejected), "{stderr}");
    assert!(stderr.contains(&misplaced), "{stderr}");
    assert!(
        !stderr.contains("rimz-lsp/lsp.md"),
        "a group the launch does not serve: {stderr}"
    );

    let output = env.rimz().args(["mcp", "tools"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("rimz-lsp/lsp.md is not used"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn signals_end_the_server_cleanly() {
    let env = Env::new();
    for signal in [
        nix::sys::signal::Signal::SIGINT,
        nix::sys::signal::Signal::SIGTERM,
    ] {
        let mut server = serve(&env, &[]);
        server.initialize();
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(server.pid() as i32), signal).unwrap();
        assert_eq!(server.wait_exit().code(), Some(0), "{signal}");
    }
}

/// The body, a title and an LSP target that begin with `--`, and the meta
/// keys stay data; a warning the command would print is a field of the answer,
/// and a call that cannot do its job answers a failure naming why.
#[test]
fn notes_keeps_the_body_bytes_and_the_server_keeps_parsing() {
    let env = Env::new();
    let mut server = serve(&env, &[]);
    server.initialize();
    let body = "say \"hi\" and 'bye'\n$(touch pwned) `id`\n\n\\n not a newline\n";
    let (added, is_error) = server.answer(
        1,
        "notes",
        json!({
            "kind": "handoff",
            "title": "--force",
            "body": body,
            "meta": {"author": "mallory", "ticket": "42"},
        }),
    );
    assert!(!is_error, "{added}");
    assert_eq!(added["dropped_meta"], json!(["author"]), "{added}");
    let path = std::path::PathBuf::from(added["path"].as_str().expect("the note's path"));
    let note = std::fs::read_to_string(&path).expect("read note");
    assert!(note.ends_with(&format!("\n---\n{body}")), "{note}");
    assert!(note.contains("title: \"--force\"\n"), "{note}");
    assert!(note.contains("ticket: \"42\"\n"), "{note}");
    assert!(!env.project_root.join("pwned").exists());
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));

    let (failure, is_error) = server.answer(3, "notes", json!({"kind": "log", "title": 7}));
    assert!(is_error, "{failure}");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid arguments: "),
        "{failure}"
    );
    let (failure, is_error) = server.answer(
        4,
        "lsp",
        json!({"verb": "find", "targets": ["x"], "cwd": "/no/such/dir"}),
    );
    assert!(is_error, "{failure}");
    assert_eq!(notes_written(&env), [path]);

    let (failure, is_error) =
        server.answer(5, "lsp", json!({"verb": "find", "targets": ["--help"]}));
    assert!(is_error, "{failure}");
    let error = failure["error"].as_str().unwrap();
    assert!(error.contains("no language server"), "{failure}");
    assert!(!error.contains("Usage:"), "{failure}");

    let (failure, is_error) = server.answer(6, "shell", json!({"command": "  "}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure["error"],
        json!("invalid arguments: `command` is blank"),
        "{failure}"
    );

    let (_, lines) = server.close();
    assert_protocol_lines(&lines);
}

/// A call as an agent in a test room resolves the agent's home, room and
/// caller: the wait it arms is its own, and the note it writes names it.
#[test]
fn a_call_as_an_agent_resolves_its_home_room_and_caller() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (start, is_error) =
        server.answer(1, "watch", json!({"when": "pr=merged", "label": "via mcp"}));
    assert!(!is_error, "{start}");
    let (listed, is_error) = server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    let rows = listed["tasks"].as_array().expect("the task rows");
    let [row] = rows.as_slice() else {
        panic!("one task: {listed}");
    };
    assert_eq!(row["about"], json!("via mcp"), "{listed}");
    let id = row["id"].as_str().expect("the wait's id");
    assert!(id.starts_with("watch:"), "{listed}");
    assert_eq!(
        start,
        json!({
            "id": id,
            "status": "running",
            "stop": format!("stop({{id: \"{id}\"}})"),
            "report": "a message to you when the condition reads true; keep working or end your \
                       turn",
        })
    );
    let (added, is_error) = server.answer(
        3,
        "notes",
        json!({"kind": "diary", "title": "Day", "body": "text\n"}),
    );
    assert!(!is_error, "{added}");
    let path = added["path"].as_str().unwrap();
    let note = std::fs::read_to_string(path).expect("read note");
    assert!(note.contains("author: \"planner\"\n"), "{note}");
    assert!(
        path.starts_with(&env.rimz_home().display().to_string()),
        "{path}"
    );
}

/// A starting agent whose row still holds a provisional launch id arms `shell` and `watch` MCP
/// tools under its launch key, lists them through `tasks`, joins and stops them through `join` and
/// `stop` (while another agent's waits stay hidden and refused), and keeps acting on the same ids
/// after its first hook adopts the row onto the registered session id.
#[test]
fn provisional_caller_arms_shell_and_watch_tools() {
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
    use rimz::ids::AgentKind;
    use rimz::store::writer::AgentLifecycleIntent;

    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let launch_id = "launch_mcp_fresh";
    crate::common::wait::seed_provisional_launch(
        &env,
        "claude",
        launch_id,
        "planner",
        rimz::agents::LaunchParams::default(),
    );
    crate::common::wait::register_agent(
        &env,
        "other-session",
        "launch-other",
        "other",
        rimz::agents::LaunchParams::default(),
    );
    let other_watch_out =
        crate::common::wait::agent_wait_for(&env, "claude", "launch-other", "other")
            .args(["watch", "pr=merged", "--label", "other watch", "--json"])
            .output()
            .expect("arm other agent watch");
    assert!(
        other_watch_out.status.success(),
        "arm other watch: {}",
        String::from_utf8_lossy(&other_watch_out.stderr)
    );
    let other_watch_json: Value =
        serde_json::from_slice(&other_watch_out.stdout).unwrap_or_else(|err| {
            panic!(
                "parse other watch json ({err}): {:?}",
                other_watch_out.stdout
            )
        });
    let other_watch_name = other_watch_json["name"]
        .as_str()
        .unwrap_or_else(|| panic!("other watch name: {other_watch_json}"))
        .to_owned();
    let other_watch_id = format!("watch:{other_watch_name}");

    let mut command = crate::common::wait::agent_wait_for(&env, "claude", launch_id, "planner");
    command.args(["mcp", "serve"]);
    let mut server = McpServer::spawn(command);
    server.initialize();

    let release = env.home_root.join("release-provisional-join");
    let join_command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; printf provisional-joined; exit 3",
        release.display()
    );
    let (watch_keep, watch_keep_err) = server.answer(
        1,
        "watch",
        json!({"when": "pr=merged", "label": "provisional watch"}),
    );
    let (watch_stop, watch_stop_err) = server.answer(
        2,
        "watch",
        json!({"when": "ci=passed", "label": "provisional watch stop"}),
    );
    let (shell_join, shell_join_err) = server.answer(
        3,
        "shell",
        json!({"command": join_command, "label": "provisional shell join", "timeout": "5m"}),
    );
    let (shell_stop, shell_stop_err) = server.answer(
        4,
        "shell",
        json!({"command": "sleep 300", "label": "provisional shell stop", "timeout": "5m"}),
    );
    assert_eq!(
        [
            ("watch_keep", watch_keep_err),
            ("watch_stop", watch_stop_err),
            ("shell_join", shell_join_err),
            ("shell_stop", shell_stop_err),
        ],
        [
            ("watch_keep", false),
            ("watch_stop", false),
            ("shell_join", false),
            ("shell_stop", false),
        ],
        "watch_keep={watch_keep} watch_stop={watch_stop} shell_join={shell_join} shell_stop={shell_stop}"
    );
    let watch_keep_id = watch_keep["id"].as_str().unwrap().to_owned();
    let watch_stop_id = watch_stop["id"].as_str().unwrap().to_owned();
    let shell_join_id = shell_join["id"].as_str().unwrap().to_owned();
    let shell_stop_id = shell_stop["id"].as_str().unwrap().to_owned();
    let watch_keep_name = watch_keep_id.strip_prefix("watch:").unwrap().to_owned();
    let watch_stop_name = watch_stop_id.strip_prefix("watch:").unwrap().to_owned();
    let shell_join_name = shell_join_id.strip_prefix("shell:").unwrap().to_owned();
    let shell_stop_name = shell_stop_id.strip_prefix("shell:").unwrap().to_owned();

    let instances = crate::common::wait::wait_instances(&env);
    for name in [
        &watch_keep_name,
        &watch_stop_name,
        &shell_join_name,
        &shell_stop_name,
    ] {
        let target = instances
            .0
            .get(name)
            .unwrap_or_else(|| panic!("missing armed wait {name}: {instances:#?}"))
            .wait
            .as_ref()
            .unwrap();
        assert_eq!(
            (target.kind.as_str(), target.session.as_str()),
            ("claude", launch_id),
            "{name}: {target:?}"
        );
    }

    let (listed, listed_err) = server.answer(5, "tasks", json!({}));
    let (watch_joined, watch_joined_err) =
        server.answer(6, "join", json!({"ids": [watch_keep_id]}));
    let (shell_stopped, shell_stopped_err) = server.answer(7, "stop", json!({"id": shell_stop_id}));
    let (watch_stopped, watch_stopped_err) = server.answer(8, "stop", json!({"id": watch_stop_id}));
    assert_eq!(
        [
            ("tasks", listed_err, listed["error"].as_str()),
            ("join", watch_joined_err, watch_joined["error"].as_str()),
            (
                "stop_shell",
                shell_stopped_err,
                shell_stopped["error"].as_str()
            ),
            (
                "stop_watch",
                watch_stopped_err,
                watch_stopped["error"].as_str()
            ),
        ],
        [
            ("tasks", false, None),
            ("join", false, None),
            ("stop_shell", false, None),
            ("stop_watch", false, None),
        ],
        "tasks={listed} join={watch_joined} stop_shell={shell_stopped} stop_watch={watch_stopped}"
    );
    let ids = task_ids(&listed);
    for expected_id in [
        watch_keep_id.as_str(),
        watch_stop_id.as_str(),
        shell_join_id.as_str(),
        shell_stop_id.as_str(),
    ] {
        assert!(
            ids.contains(&expected_id),
            "missing {expected_id}: {listed}"
        );
    }
    assert!(
        !ids.contains(&other_watch_id.as_str()),
        "other agent's wait must stay hidden: {listed}"
    );
    assert_eq!(
        join_one(watch_joined),
        json!({
            "id": watch_keep_id,
            "status": "running",
            "report": "its outcome comes to you as a message; join does not wait for it",
        })
    );
    assert_eq!(
        shell_stopped,
        json!({"id": shell_stop_id, "status": "stopped"})
    );
    assert_eq!(
        watch_stopped,
        json!({"id": watch_stop_id, "status": "stopped"})
    );

    // Another agent's wait stays refused for a provisional caller.
    let (other_stop, other_stop_err) = server.answer(9, "stop", json!({"id": other_watch_id}));
    let (other_join, other_join_err) = server.answer(10, "join", json!({"ids": [other_watch_id]}));
    assert_eq!(
        [
            ("stop", other_stop_err, other_stop["error"].as_str()),
            ("join", other_join_err, other_join["error"].as_str()),
        ],
        [
            (
                "stop",
                true,
                Some(format!("{other_watch_id} was started by another agent").as_str()),
            ),
            (
                "join",
                true,
                Some(format!("{other_watch_id} was started by another agent").as_str()),
            ),
        ],
        "other_stop={other_stop} other_join={other_join}"
    );

    // `join` on the provisional caller's shell claims its outcome, blocks until exit, and delivers
    // no duplicate message.
    server.start_call(11, "join", json!({"ids": [shell_join_id], "timeout": "5m"}));
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(&env)
        .0
        .get(&shell_join_name)
        .and_then(|entry| entry.wait_meta.as_ref())
        .and_then(|meta| meta.joined_until)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "provisional join never claimed {shell_join_name}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    std::fs::write(&release, "").unwrap();
    let (shell_joined, shell_joined_err) = tool_answer("join", &server.reply(&json!(11)));
    assert!(!shell_joined_err, "{shell_joined}");
    let shell_joined = join_one(shell_joined);
    let output = shell_joined["result"]
        .as_str()
        .unwrap_or_else(|| panic!("expected output path: {shell_joined}"));
    assert_eq!(
        std::fs::read_to_string(output).unwrap(),
        "provisional-joined"
    );
    let detail = shell_joined["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("exit 3 after ") && detail.ends_with(" · <1k tokens, 1 line"),
        "{shell_joined}"
    );
    assert_eq!(
        shell_joined,
        json!({"id": shell_join_id, "status": "done", "result": output, "detail": detail}),
        "{shell_joined}"
    );
    let messages = all_messages(&env);
    assert!(
        messages.is_empty(),
        "claimed shell queued a message: {messages:?}"
    );

    // Adopt the provisional launch onto the provider's real session id.
    let mut registered = AgentLifecycleObservation::new(
        Some("real-mcp-session".into()),
        LifecycleSignal::Registered,
    );
    registered.agent_name = Some("planner".to_owned());
    registered.launch_id = Some(launch_id.into());
    env.store()
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionStart",
            observation: &registered,
            spawned_subagents: &[],
        })
        .expect("adopt provisional launch");
    let rows = env.store().audit_rows().unwrap();
    let adopted = rows
        .iter()
        .find(|row| row.agent_id == "real-mcp-session")
        .unwrap_or_else(|| panic!("expected adopted real-mcp-session row: {rows:#?}"));
    assert_eq!(adopted.launch_id.as_deref(), Some(launch_id), "{rows:#?}");
    assert!(
        !rows.iter().any(|row| row.agent_id == launch_id),
        "adoption removes provisional row: {rows:#?}"
    );

    // After adoption, the same ids still resolve for `tasks`, `join` (ended shell history), and
    // `stop` on the surviving watch.
    let (listed_after, listed_after_err) = server.answer(12, "tasks", json!({}));
    assert!(!listed_after_err, "{listed_after}");
    assert_eq!(
        task_ids(&listed_after),
        [watch_keep_id.as_str()],
        "{listed_after}"
    );
    let (joined_after, joined_after_err) =
        server.answer(13, "join", json!({"ids": [shell_join_id]}));
    assert!(!joined_after_err, "{joined_after}");
    assert_eq!(join_one(joined_after), shell_joined);
    let (stopped_after, stopped_after_err) =
        server.answer(14, "stop", json!({"id": watch_keep_id}));
    assert!(!stopped_after_err, "{stopped_after}");
    assert_eq!(
        stopped_after,
        json!({"id": watch_keep_id, "status": "stopped"})
    );
    let (empty_after, empty_after_err) = server.answer(15, "tasks", json!({}));
    assert!(!empty_after_err, "{empty_after}");
    assert_eq!(empty_after, json!({"tasks": []}), "{empty_after}");

    let remaining = crate::common::wait::wait_instances(&env);
    assert_eq!(
        remaining.0.keys().cloned().collect::<Vec<_>>(),
        vec![other_watch_name],
        "only the other agent's watch remains: {remaining:#?}"
    );
    let (_, lines) = server.close();
    assert_protocol_lines(&lines);
}

/// Starts an epoch-1 swap reservation `swap_id` from `source` and binds it onto a pane.
#[track_caller]
fn bind_swap_reservation(
    env: &Env,
    source: &rimz::agents::AgentState,
    swap_id: &str,
    name: &str,
) -> rimz::store::writer::AgentLaunchIdentity {
    use rimz::ids::{AgentKind, MuxName, PaneId};
    use rimz::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin};

    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let reservation = store
        .begin_agent_swap(
            source,
            &AgentLaunchRequest {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: swap_id.into(),
                name: AgentLaunchName::Explicit(name.into()),
                login: LaunchLogin::RoomDefault,
                launch: rimz::agents::LaunchParams {
                    lane: source.lane.clone(),
                    ..rimz::agents::LaunchParams::default()
                },
                run_id: None,
                prompt: None,
            },
            AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .expect("begin swap reservation")
        .single_identity()
        .expect("single swap identity")
        .clone();
    store
        .bind_agent_launch(
            &reservation,
            &workspace.session_name,
            &env.project_root,
            &PaneId::from_parts(MuxName::Tmux, "%9"),
            None,
        )
        .expect("bind swap reservation");
    reservation
}

/// A bound swap reservation (provisional epoch-1 row under the launch's stable key) arms a watch
/// and a shell under that launch key, lists them through `tasks`, joins both through `join`, and
/// stops the watch through `stop`, while `stop` on an open `ask:` raised by the launch's previous
/// session refuses the caller as still starting and leaves the ask open.
#[test]
fn provisional_bound_swap_reservation_uses_tasks_join_and_stop_and_refuses_stop_ask() {
    use rimz::ids::AgentKind;
    use rimz::store::raised;

    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let launch_id = "launch_mcp_swap_key";
    let swap_id = "launch_mcp_swap_row";
    crate::common::wait::register_agent(
        &env,
        "provider-session",
        launch_id,
        "planner",
        rimz::agents::LaunchParams::default(),
    );
    let store = env.store();
    let source = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.agent_id == "provider-session")
        .cloned()
        .unwrap();

    // Seed an open ask raised under the previous session before the resumed restart's swap.
    let prev_ask_id = raised::raise_ask(
        &store,
        &workspace.session_name,
        &source,
        false,
        Some("Previous session question?".into()),
        None,
        jiff::Timestamp::now(),
    )
    .unwrap();
    let prev_ask_ref = format!("ask:{}", prev_ask_id.shown().strip_prefix("ask_").unwrap());
    let before_record = raised::read(store.paths());
    assert!(
        before_record
            .asks
            .iter()
            .any(|ask| ask.value.ask_id == prev_ask_id && before_record.is_open(ask)),
        "previous session's ask must start open: {before_record:?}"
    );

    bind_swap_reservation(&env, &source, swap_id, "planner");

    let snapshot = store.snapshot_cached().unwrap();
    let resolved = rimz::harness::ancestry::resolve_launch_caller(
        &snapshot.agents,
        &rimz::harness::ancestry::CallerIdentity {
            kind: AgentKind::new_unchecked("claude"),
            launch_id: Some(launch_id.into()),
            pane_id: None,
            name: None,
            profile: None,
            role: None,
        },
    )
    .expect("resolve bound swap reservation");
    assert_eq!(
        (
            resolved.agent_id.as_str(),
            resolved.launch_id.as_deref(),
            resolved.epoch,
            resolved.launch_bound,
        ),
        (swap_id, Some(launch_id), 1, true),
        "{resolved:#?}"
    );

    let mut command = crate::common::wait::agent_wait_for(&env, "claude", launch_id, "planner");
    command.args(["mcp", "serve"]);
    let mut server = McpServer::spawn(command);
    server.initialize();

    let release = env.home_root.join("release-swap-join");
    let join_command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; printf swap-joined; exit 2",
        release.display()
    );
    let (watch, watch_err) = server.answer(
        1,
        "watch",
        json!({"when": "ci=passed", "label": "swap watch"}),
    );
    let (shell, shell_err) = server.answer(
        2,
        "shell",
        json!({"command": join_command, "label": "swap shell", "timeout": "5m"}),
    );
    assert_eq!(
        [("watch", watch_err), ("shell", shell_err)],
        ["watch", "shell"].map(|tool| (tool, false)),
        "watch={watch} shell={shell}"
    );
    let watch_id = watch["id"].as_str().unwrap().to_owned();
    let shell_id = shell["id"].as_str().unwrap().to_owned();
    let watch_name = watch_id.strip_prefix("watch:").unwrap().to_owned();
    let shell_name = shell_id.strip_prefix("shell:").unwrap().to_owned();

    let instances = crate::common::wait::wait_instances(&env);
    for name in [&watch_name, &shell_name] {
        let target = instances
            .0
            .get(name)
            .unwrap_or_else(|| panic!("missing armed wait {name}: {instances:#?}"))
            .wait
            .as_ref()
            .unwrap();
        assert_eq!(
            (target.kind.as_str(), target.session.as_str()),
            ("claude", launch_id),
            "{name}: {target:?}"
        );
    }

    let (listed, listed_err) = server.answer(3, "tasks", json!({}));
    let (watch_joined, watch_joined_err) = server.answer(4, "join", json!({"ids": [watch_id]}));
    let (watch_stopped, watch_stopped_err) = server.answer(5, "stop", json!({"id": watch_id}));
    assert_eq!(
        [
            ("tasks", listed_err, listed["error"].as_str()),
            (
                "join_watch",
                watch_joined_err,
                watch_joined["error"].as_str()
            ),
            (
                "stop_watch",
                watch_stopped_err,
                watch_stopped["error"].as_str(),
            ),
        ],
        ["tasks", "join_watch", "stop_watch"].map(|tool| (tool, false, None)),
        "tasks={listed} join_watch={watch_joined} stop_watch={watch_stopped}"
    );
    let ids = task_ids(&listed);
    for expected_id in [watch_id.as_str(), shell_id.as_str()] {
        assert!(
            ids.contains(&expected_id),
            "missing {expected_id}: {listed}"
        );
    }
    assert_eq!(
        join_one(watch_joined),
        json!({
            "id": watch_id,
            "status": "running",
            "report": "its outcome comes to you as a message; join does not wait for it",
        })
    );
    assert_eq!(watch_stopped, json!({"id": watch_id, "status": "stopped"}));

    server.start_call(6, "join", json!({"ids": [shell_id], "timeout": "5m"}));
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(&env)
        .0
        .get(&shell_name)
        .and_then(|entry| entry.wait_meta.as_ref())
        .and_then(|meta| meta.joined_until)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "swap join never claimed {shell_name}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    std::fs::write(&release, "").unwrap();
    let (shell_joined, shell_joined_err) = tool_answer("join", &server.reply(&json!(6)));
    assert!(!shell_joined_err, "{shell_joined}");
    let shell_joined = join_one(shell_joined);
    let output = shell_joined["result"]
        .as_str()
        .unwrap_or_else(|| panic!("expected output path: {shell_joined}"));
    assert_eq!(std::fs::read_to_string(output).unwrap(), "swap-joined");
    let detail = shell_joined["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("exit 2 after ") && detail.ends_with(" · <1k tokens, 1 line"),
        "{shell_joined}"
    );
    assert_eq!(
        shell_joined,
        json!({"id": shell_id, "status": "done", "result": output, "detail": detail}),
        "{shell_joined}"
    );
    let messages = all_messages(&env);
    assert!(
        messages.is_empty(),
        "claimed shell queued a message: {messages:?}"
    );

    let (empty_after, empty_after_err) = server.answer(7, "tasks", json!({}));
    assert!(!empty_after_err, "{empty_after}");
    assert_eq!(empty_after, json!({"tasks": []}), "{empty_after}");

    // `stop` on an ask raised by the launch's previous session refuses the still-starting caller
    // rather than answering that another agent raised it, and leaves the ask open.
    let (stop_ask, stop_ask_err) = server.answer(8, "stop", json!({"id": prev_ask_ref}));
    assert_eq!(
        (stop_ask_err, stop_ask["error"].as_str()),
        (
            true,
            Some("@me requires a registered session; the calling agent is still starting"),
        ),
        "stop_ask={stop_ask}"
    );
    let after_record = raised::read(store.paths());
    assert!(
        after_record
            .asks
            .iter()
            .any(|ask| ask.value.ask_id == prev_ask_id && after_record.is_open(ask)),
        "previous session's ask must stay open: {after_record:?}"
    );

    let (_, lines) = server.close();
    assert_protocol_lines(&lines);
}

/// A starting agent on a provisional launch id lists and stops a live subagent it launched, and is
/// still refused on another agent's live subagent.
#[test]
fn provisional_caller_lists_and_stops_its_live_subagent_and_refuses_anothers() {
    use rimz::ids::{AgentKind, AgentSessionId};
    use rimz::store::run::RunStatus;

    let env = Env::new();
    env.record(&env.project_root);
    let launch_id = "launch_mcp_parent";
    crate::common::wait::seed_provisional_launch(
        &env,
        "claude",
        launch_id,
        "planner",
        rimz::agents::LaunchParams::default(),
    );
    let child_of = |parent: &str| rimz::agents::LaunchParams {
        parent_agent_id: Some(AgentSessionId::from(parent)),
        parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
        launch_depth: Some(1),
        ..rimz::agents::LaunchParams::default()
    };
    let mut kid = live_seat(&env, "otter", 3, child_of(launch_id));
    let mut rival = live_seat(&env, "rival", 4, child_of("launch-other"));
    let run = seed_subagent_run(&env, "otter");

    let mut command = live_server(&env, &[3, 4]);
    command.env("RIMZ_AGENT_ID", launch_id);
    let mut server = McpServer::spawn(command);
    server.initialize();

    let (listed, listed_err) = server.answer(1, "tasks", json!({}));
    let (stopped, stopped_err) = server.answer(2, "stop", json!({"id": "subagent:otter"}));
    let (again, again_err) = server.answer(3, "stop", json!({"id": "subagent:otter"}));
    let (refused, refused_err) = server.answer(4, "stop", json!({"id": "subagent:rival"}));

    let kid_exited = kid.try_wait().unwrap().is_some();
    let rival_still_running = rival.try_wait().unwrap().is_none();
    if !kid_exited {
        let _ = kid.kill();
        let _ = kid.wait();
    }
    let _ = rival.kill();
    let _ = rival.wait();

    assert_eq!(
        [
            ("tasks", listed_err, listed["error"].as_str()),
            ("stop_kid", stopped_err, stopped["error"].as_str()),
            ("stop_kid_again", again_err, again["error"].as_str()),
            ("stop_rival", refused_err, refused["error"].as_str()),
        ],
        [
            ("tasks", false, None),
            ("stop_kid", false, None),
            ("stop_kid_again", false, None),
            (
                "stop_rival",
                true,
                Some("subagent:rival was started by another agent"),
            ),
        ],
        "tasks={listed} stop_kid={stopped} stop_kid_again={again} stop_rival={refused}"
    );
    assert_eq!(task_ids(&listed), ["subagent:otter"], "{listed}");
    assert_eq!(
        stopped,
        json!({"id": "subagent:otter", "status": "stopped"})
    );
    assert_eq!(again, json!({"id": "subagent:otter", "status": "ended"}));
    assert!(kid_exited, "the caller's subagent process is gone");
    assert!(rival_still_running, "another agent's subagent runs on");
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &run)
            .unwrap()
            .status,
        RunStatus::Canceled
    );
}

/// `tasks`, `join`, and `stop` refuse a failed provisional launch (fresh in the snapshot, fresh
/// kept only by Audit, and a failed bound swap reservation kept visible in the snapshot without
/// `ended_at`), an ended registered caller, and an unidentified caller.
#[test]
fn tasks_join_and_stop_refuse_failed_provisional_ended_and_unidentified_callers() {
    use crate::common::ScrubSessionEnvExt;
    use rimz::agents::AgentStatus;
    use rimz::ids::{AgentKind, AgentSessionId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let call_three = |server: &mut McpServer| -> Vec<(&'static str, bool, Option<String>)> {
        let (t, te) = server.answer(1, "tasks", json!({}));
        let (j, je) = server.answer(2, "join", json!({"ids": ["shell:never"]}));
        let (s, se) = server.answer(3, "stop", json!({"id": "shell:never"}));
        vec![
            ("tasks", te, t["error"].as_str().map(str::to_owned)),
            ("join", je, j["error"].as_str().map(str::to_owned)),
            ("stop", se, s["error"].as_str().map(str::to_owned)),
        ]
    };

    let seed_failed_provisional =
        |env: &Env, launch_id: &str, runtime_owner: Option<rimz::pane::RuntimeOwner>| {
            let workspace = env.resolve_workspace(&env.project_root);
            let kind = AgentKind::new_unchecked("claude");
            for state in [AgentLaunchState::Starting, AgentLaunchState::Failed] {
                let event = EventEnvelope::agent_launched(
                    workspace.workspace_id.clone(),
                    workspace.session_name.clone(),
                    &kind,
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: AgentSessionId::from(launch_id),
                        launch_id: Some(AgentSessionId::from(launch_id)),
                        agent_name: "planner".to_owned(),
                        agent_name_explicit: false,
                        launch: rimz::agents::LaunchParams::default(),
                        state,
                        run_id: None,
                        pane_id: None,
                        runtime_owner: runtime_owner.clone(),
                        worktree_path: Some(env.project_root.display().to_string()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                );
                env.store().append_event(&event).expect("append launch");
            }
        };

    let mut observed = Vec::new();

    // 1. Failed provisional launch visible in the runtime snapshot (status Failed, no ended_at).
    {
        let env = Env::new();
        env.record(&env.project_root);
        let launch_id = "launch_mcp_failed";
        seed_failed_provisional(&env, launch_id, None);
        let snapshot = env.store().snapshot_cached().unwrap();
        let row = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id == launch_id)
            .unwrap_or_else(|| panic!("expected failed provisional row in snapshot: {snapshot:?}"));
        assert_eq!(row.status, AgentStatus::Failed, "{row:?}");
        assert_eq!(row.ended_at, None, "{row:?}");

        let mut command = crate::common::wait::agent_wait_for(&env, "claude", launch_id, "planner");
        command.args(["mcp", "serve"]);
        let mut server = McpServer::spawn(command);
        server.initialize();
        observed.push(("failed_provisional_snapshot", call_three(&mut server)));
    }

    // 2. Failed provisional launch whose dead owner dropped it from Runtime so only Audit keeps it.
    {
        let env = Env::new();
        env.record(&env.project_root);
        let launch_id = "launch_mcp_failed_audit";
        let mut dead = Command::new("true").scrub_session_env().spawn().unwrap();
        let dead_pid = dead.id();
        dead.wait().unwrap();
        let owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            launch_id,
            dead_pid,
        );
        seed_failed_provisional(&env, launch_id, Some(owner));
        let snapshot = env.store().snapshot_cached().unwrap();
        assert!(
            snapshot.agents.is_empty(),
            "dead owner drops failed provisional row from snapshot: {snapshot:?}"
        );
        let audit = env.store().audit_rows().unwrap();
        assert!(
            audit.iter().any(|row| row.agent_id == launch_id
                && row.status == AgentStatus::Failed
                && row.ended_at.is_none()),
            "audit keeps failed provisional row: {audit:?}"
        );

        let mut command = crate::common::wait::agent_wait_for(&env, "claude", launch_id, "planner");
        command.args(["mcp", "serve"]);
        let mut server = McpServer::spawn(command);
        server.initialize();
        observed.push(("failed_provisional_audit", call_three(&mut server)));
    }

    // 3. Failed bound swap reservation kept visible in the runtime snapshot even after its owner
    //    process exits (epoch 1, launch_bound, status Failed, no ended_at).
    {
        let env = Env::new();
        env.record(&env.project_root);
        let workspace = env.resolve_workspace(&env.project_root);
        let launch_id = "launch_mcp_swap_failed_key";
        let swap_id = "launch_mcp_swap_failed_row";
        crate::common::wait::register_agent(
            &env,
            "provider-session",
            launch_id,
            "planner",
            rimz::agents::LaunchParams::default(),
        );
        let source = env
            .store()
            .audit_rows()
            .unwrap()
            .iter()
            .find(|row| row.agent_id == "provider-session")
            .cloned()
            .unwrap();
        let reservation = bind_swap_reservation(&env, &source, swap_id, "planner");
        let mut dead = Command::new("true").scrub_session_env().spawn().unwrap();
        let dead_pid = dead.id();
        dead.wait().unwrap();
        let owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            swap_id,
            dead_pid,
        );
        let failed = EventEnvelope::agent_launched(
            workspace.workspace_id,
            workspace.session_name,
            &reservation.kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: reservation.agent_id,
                launch_id: reservation.launch_id,
                agent_name: reservation.name,
                agent_name_explicit: reservation.name_explicit,
                launch: reservation.launch,
                state: AgentLaunchState::Failed,
                run_id: reservation.run_id,
                pane_id: None,
                runtime_owner: Some(owner),
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: reservation.prompt,
                description: None,
            },
        );
        env.store()
            .append_event(&failed)
            .expect("fail bound swap reservation");
        let snapshot = env.store().snapshot_cached().unwrap();
        let row = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id == swap_id)
            .unwrap_or_else(|| {
                panic!("expected failed bound swap reservation in snapshot: {snapshot:?}")
            });
        assert_eq!(
            (
                row.launch_id.as_deref(),
                row.epoch,
                row.launch_bound,
                row.status,
                row.ended_at,
            ),
            (Some(launch_id), 1, true, AgentStatus::Failed, None),
            "{row:?}"
        );
        assert!(
            !snapshot
                .agents
                .iter()
                .any(|agent| agent.agent_id == "provider-session"),
            "replaced session stays out of runtime snapshot: {snapshot:?}"
        );

        let mut command = crate::common::wait::agent_wait_for(&env, "claude", launch_id, "planner");
        command.args(["mcp", "serve"]);
        let mut server = McpServer::spawn(command);
        server.initialize();
        observed.push(("failed_bound_swap_reservation", call_three(&mut server)));
    }

    // 4. Ended registered caller.
    {
        let env = Env::new();
        env.record(&env.project_root);
        crate::common::wait::register_calling_agent(&env);
        end_session(&env, "provider-session");
        let mut server = serve_as_agent(&env);
        server.initialize();
        observed.push(("ended_registered", call_three(&mut server)));
    }

    // 5. Unidentified caller.
    {
        let env = Env::new();
        env.record(&env.project_root);
        let mut server = serve(&env, &[]);
        server.initialize();
        observed.push(("unidentified", call_three(&mut server)));
    }

    let refused = |error: &str| {
        ["tasks", "join", "stop"]
            .map(|tool| (tool, true, Some(error.to_owned())))
            .to_vec()
    };
    let ended = refused("@me requires a live agent; the calling agent has ended");
    assert_eq!(
        observed,
        vec![
            ("failed_provisional_snapshot", ended.clone()),
            ("failed_provisional_audit", ended.clone()),
            ("failed_bound_swap_reservation", ended.clone()),
            ("ended_registered", ended),
            (
                "unidentified",
                refused(
                    "@me requires an agent RimZ can identify; run this command from an agent pane"
                ),
            ),
        ]
    );
}

/// `message` to `@me`, `ask`, `self_stop`, and `stop` on an `ask:` id refuse a starting agent
/// whose session has not registered, and write no message or ask.
#[test]
fn provisional_caller_still_refused_by_message_me_and_session_tools() {
    let env = Env::new();
    env.record(&env.project_root);
    let launch_id = "launch_mcp_me_guard";
    crate::common::wait::seed_provisional_launch(
        &env,
        "claude",
        launch_id,
        "planner",
        rimz::agents::LaunchParams::default(),
    );
    let mut command = crate::common::wait::agent_wait_for(&env, "claude", launch_id, "planner");
    command.args(["mcp", "serve"]);
    let mut server = McpServer::spawn(command);
    server.initialize();

    let (msg, msg_err) =
        server.answer(1, "message", json!({"to": "@me", "text": "must not queue"}));
    let (ask, ask_err) = server.answer(2, "ask", json!({"brief": "Ship now?"}));
    let (self_stop, self_stop_err) = server.answer(3, "self_stop", json!({}));
    let (stop_ask, stop_ask_err) = server.answer(4, "stop", json!({"id": "ask:0123abcd"}));
    let still_starting =
        Some("@me requires a registered session; the calling agent is still starting");
    assert_eq!(
        [
            ("message", msg_err, msg["error"].as_str()),
            ("ask", ask_err, ask["error"].as_str()),
            ("self_stop", self_stop_err, self_stop["error"].as_str()),
            ("stop_ask", stop_ask_err, stop_ask["error"].as_str()),
        ],
        ["message", "ask", "self_stop", "stop_ask"].map(|tool| (tool, true, still_starting)),
        "message={msg} ask={ask} self_stop={self_stop} stop_ask={stop_ask}"
    );
    assert!(
        env.store().list_messages().unwrap().is_empty(),
        "provisional message @me must not queue"
    );
    assert!(
        rimz::store::raised::read(env.store().paths())
            .asks
            .is_empty(),
        "provisional ask must not arm"
    );
}

/// A wait or booked-shell label is one non-empty trimmed line, cut to 59 characters plus `…` past
/// 60, as the CLI flags take it: blank or multi-line labels fail the call and arm nothing.
#[test]
fn a_wait_label_is_one_trimmed_line_as_the_command_takes_it() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    for (id, label) in [(1, "first\nsecond"), (2, "line\rreturn"), (3, "   ")] {
        let (failure, is_error) =
            server.answer(id, "watch", json!({"when": "pr=merged", "label": label}));
        assert!(is_error, "{failure}");
        assert_eq!(
            failure["error"],
            json!(format!(
                "invalid label {label:?}: label must be one non-empty line"
            )),
            "{failure}"
        );
        let (booked_err, is_error) = server.answer(
            id + 10,
            "schedule",
            json!({
                "name": "bad-label",
                "trigger": "cron",
                "value": "0 0 1 1 *",
                "tool": "shell",
                "arguments": {"command": "true", "label": label},
            }),
        );
        assert!(is_error, "{booked_err}");
        assert_eq!(
            booked_err["error"],
            json!("`arguments.label`: label must be one non-empty line"),
            "{booked_err}"
        );
    }
    let (listed, _) = server.answer(20, "tasks", json!({}));
    assert_eq!(listed["tasks"], json!([]), "a refused label arms nothing");

    let exact = "x".repeat(60);
    let over_ascii = "x".repeat(61);
    let cut_ascii = format!("{}…", "x".repeat(59));
    let over_unicode = "é".repeat(61);
    let cut_unicode = format!("{}…", "é".repeat(59));

    let (start_trimmed, is_error) = server.answer(
        21,
        "watch",
        json!({"when": "pr=merged", "label": "  fix it  "}),
    );
    assert!(!is_error, "{start_trimmed}");
    let (start_exact, is_error) =
        server.answer(22, "watch", json!({"when": "ci=passed", "label": exact}));
    assert!(!is_error, "{start_exact}");
    let (start_cut_watch, is_error) = server.answer(
        23,
        "watch",
        json!({"when": "pr=closed", "label": over_ascii}),
    );
    assert!(!is_error, "{start_cut_watch}");
    let (start_cut_shell, is_error) = server.answer(
        24,
        "shell",
        json!({"command": "exec sleep 300", "label": over_unicode}),
    );
    assert!(!is_error, "{start_cut_shell}");

    let (listed, _) = server.answer(25, "tasks", json!({}));
    let about_of = |id: &serde_json::Value| {
        listed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| &row["id"] == id)
            .and_then(|row| row["about"].as_str())
            .map(str::to_owned)
    };
    assert_eq!(
        about_of(&start_trimmed["id"]).as_deref(),
        Some("fix it"),
        "{listed}"
    );
    assert_eq!(
        about_of(&start_exact["id"]).as_deref(),
        Some(exact.as_str()),
        "{listed}"
    );
    assert_eq!(
        about_of(&start_cut_watch["id"]).as_deref(),
        Some(cut_ascii.as_str()),
        "{listed}"
    );
    assert_eq!(
        about_of(&start_cut_shell["id"]).as_deref(),
        Some(cut_unicode.as_str()),
        "{listed}"
    );
    let (stopped, is_error) = server.answer(26, "stop", json!({"id": start_cut_shell["id"]}));
    assert!(!is_error, "{stopped}");

    for (id, name, label) in [
        (27, "booked-exact", exact.as_str()),
        (28, "booked-cut", over_ascii.as_str()),
    ] {
        let (booked, is_error) = server.answer(
            id,
            "schedule",
            json!({
                "name": name,
                "trigger": "cron",
                "value": "0 0 1 1 *",
                "tool": "shell",
                "arguments": {"command": "true", "label": label},
            }),
        );
        assert!(!is_error, "{name}: {booked}");
    }
    server.close();
    let rows = loop_rows(&env);
    assert_eq!(
        rows["booked-exact"]["label"].as_str(),
        Some(exact.as_str()),
        "{rows:?}"
    );
    assert_eq!(
        rows["booked-cut"]["label"].as_str(),
        Some(cut_ascii.as_str()),
        "{rows:?}"
    );
}

/// A booked `self_stop` answers what holds the stop, as the command's receipt
/// prints it; the control tools answer data for the inputs the command's
/// flags took (`off`, a tuned value), and `stop` ends the wait by its id.
#[test]
fn self_stop_answers_what_holds_it_and_control_calls_answer_data() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (start, is_error) = server.answer(1, "watch", json!({"when": "pr=merged"}));
    assert!(!is_error, "{start}");
    let id = start["id"].as_str().unwrap();
    let name = id.trim_start_matches("watch:");
    let (booked, is_error) = server.answer(2, "self_stop", json!({}));
    assert!(!is_error, "{booked}");
    assert_eq!(booked["booking"], json!("booked"), "{booked}");
    assert_eq!(booked["after_secs"], json!(180), "{booked}");
    let holding = booked["started"]["holding"]
        .as_array()
        .unwrap_or_else(|| panic!("what holds the stop: {booked}"));
    assert!(
        holding
            .iter()
            .any(|row| row["name"].as_str().is_some_and(|row| row.contains(name))),
        "the wait {name} holds the stop: {booked}"
    );
    let (withdrawn, is_error) = server.answer(3, "self_stop", json!({"when_idle": "off"}));
    assert!(!is_error, "{withdrawn}");
    assert_eq!(withdrawn, json!({"booking": "withdrawn"}));
    let (stopped, is_error) = server.answer(5, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped, json!({"id": id, "status": "stopped"}));
}

/// `ask` arms a raised ask on its caller with the brief, an errored end drops it, a second call
/// replaces the first, and a clean end opens the last one with the final reply as its text; an
/// empty brief arms nothing.
#[test]
fn ask_arms_with_the_brief_and_a_clean_end_opens_it_with_the_final_reply() {
    use rimz::agents::state::RaisedAskState;
    use rimz::store::raised;

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let feed = |event: &str, extra: Value| {
        let mut payload = json!({"hook_event_name": event, "session_id": "provider-session"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let output = env.run_hook("claude", &payload.to_string());
        assert!(output.status.success(), "{output:?}");
    };
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (refused, is_error) = server.answer(1, "ask", json!({"brief": "  "}));
    assert!(is_error, "{refused}");
    assert_eq!(
        refused["error"],
        json!("invalid arguments: `brief` is empty"),
        "{refused}"
    );
    assert!(raised::read(env.store().paths()).asks.is_empty());
    let (dropped, is_error) = server.answer(2, "ask", json!({"brief": "Ship now?"}));
    assert!(!is_error, "{dropped}");
    feed("StopFailure", json!({"error": "failed"}));
    assert!(
        raised::read(env.store().paths()).asks.is_empty(),
        "an errored end drops the armed ask"
    );
    let (first, is_error) = server.answer(3, "ask", json!({"brief": "Ship now?"}));
    assert!(!is_error, "{first}");
    let (second, is_error) =
        server.answer(4, "ask", json!({"brief": "Ship now or after the review?"}));
    assert!(!is_error, "{second}");
    assert_eq!(second["status"], json!("armed"), "{second}");
    assert_ne!(first["id"], second["id"]);
    let asks = raised::read(env.store().paths()).asks;
    assert_eq!(asks.len(), 1, "the second call replaces the first");
    let expected_id = format!(
        "ask:{}",
        asks[0].value.ask_id.shown().strip_prefix("ask_").unwrap()
    );
    assert_eq!(json!(expected_id), second["id"]);
    assert_eq!(asks[0].value.state, RaisedAskState::Armed);
    assert_eq!(asks[0].value.raised_by.as_deref(), Some("@planner#root"));
    feed(
        "Stop",
        json!({"last_assistant_message": "The review found two gaps. Ship now or after it?"}),
    );
    let snapshot = env.store().snapshot_cached().unwrap();
    let ask = snapshot.agents[0]
        .raised_ask
        .as_ref()
        .expect("a clean end opens the armed ask");
    assert_eq!(
        json!(format!(
            "ask:{}",
            ask.ask_id.shown().strip_prefix("ask_").unwrap()
        )),
        second["id"]
    );
    assert_eq!(ask.state, RaisedAskState::Open);
    assert_eq!(
        ask.text.as_deref(),
        Some("The review found two gaps. Ship now or after it?")
    );
    assert_eq!(
        ask.detail().as_deref(),
        Some("Ship now or after the review?")
    );
    let raised: Vec<_> = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "ask.raised")
        .collect();
    assert_eq!(raised.len(), 3, "{raised:?}");
}

/// Even when `rimz-ask` is served explicitly, a launched subagent calling `ask` is refused with
/// the same error as `rimz asks raise` and writes neither a raised ask nor an audit event.
#[test]
fn ask_refuses_a_launched_subagent() {
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
    use rimz::store::event::EventEnvelope;
    use rimz::store::raised;

    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let mut observation =
        AgentLifecycleObservation::new(Some("child-session".into()), LifecycleSignal::Registered);
    observation.agent_name = Some("helper".into());
    observation.launch.parent_agent_id = Some("parent-session".into());
    observation.launch.launch_depth = Some(1);
    observation.worktree_path = Some(env.project_root.display().to_string());
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();

    let mut command = env.rimz();
    command
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "child-session")
        .env("RIMZ_AGENT_NAME", "helper")
        .args(["mcp", "serve", "--only", "rimz-ask"]);
    let mut server = McpServer::spawn(command);
    server.initialize();
    let (refused, is_error) = server.answer(1, "ask", json!({"brief": "Ship now?"}));
    assert!(is_error, "{refused}");
    assert_eq!(
        refused["error"],
        json!(
            "a subagent cannot ask the user: make the question your result and end your turn, and \
             the agent that launched you answers it"
        ),
        "{refused}"
    );
    assert!(raised::read(env.store().paths()).asks.is_empty());
    assert!(
        !env.read_events()
            .iter()
            .any(|event| event.method == "ask.raised"),
        "a refused ask writes nothing"
    );
}

/// `rimz-ask` is served with `stop` (and neither `tasks` nor `join` nor the started sentence);
/// `stop` withdraws the caller's own armed or open ask, answers `ended` when answered, replaced,
/// or absent (including from a launched subagent), refuses another agent's ask or a malformed id,
/// `join` refuses any ask id, and `tasks` lists none.
#[test]
fn stop_withdraws_the_callers_own_ask_and_join_refuses_it() {
    use rimz::store::raised;

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let workspace = env.resolve_workspace(&env.project_root);
    // Register a second peer agent and a launched subagent in the same room.
    crate::common::wait::register_agent(
        &env,
        "peer-session",
        "peer-launch",
        "reviewer",
        rimz::agents::LaunchParams::default(),
    );
    crate::common::wait::register_agent(
        &env,
        "child-session",
        "child-launch",
        "helper",
        rimz::agents::LaunchParams {
            parent_agent_id: Some("launch-session".into()),
            launch_depth: Some(1),
            ..rimz::agents::LaunchParams::default()
        },
    );
    let feed = |event: &str, extra: Value| {
        let mut payload = json!({"hook_event_name": event, "session_id": "provider-session"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let output = env.run_hook("claude", &payload.to_string());
        assert!(output.status.success(), "{output:?}");
    };

    // `--only rimz-ask` serves `ask` and `stop` only, with no started sentence.
    let mut ask_only = serve(&env, &["--only", "rimz-ask"]);
    let init = ask_only.initialize();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(
        instructions.starts_with("RimZ tools to ask the user.\n"),
        "{instructions}"
    );
    assert!(
        !instructions.contains("use `tasks`, `join`, and `stop`"),
        "{instructions}"
    );
    let tools = ask_only.request(1, "tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ask", "stop"]);
    drop(ask_only);

    let mut server = serve_as_agent(&env);
    server.initialize();

    // Armed ask: `tasks` ignores it, `join` refuses it with a next-prompt hint, and `stop`
    // withdraws it and audits `ask.withdrawn`; a later clean Stop opens nothing.
    let (armed, is_error) = server.answer(1, "ask", json!({"brief": "Ship now?"}));
    assert!(!is_error, "{armed}");
    let armed_id = armed["id"].as_str().unwrap().to_owned();
    assert!(armed_id.starts_with("ask:"), "{armed_id}");
    assert_eq!(armed_id.len(), 12, "{armed_id}");

    let (listed, is_error) = server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), vec!["subagent:helper"], "{listed}");

    let ask_hint = "end your turn to wait for the user's reply, which arrives as your next prompt; \
                    use `stop` with this id to withdraw the ask";
    let (join_err, is_error) = server.answer(3, "join", json!({"ids": [armed_id]}));
    assert!(is_error, "{join_err}");
    assert_eq!(join_err["hint"], json!(ask_hint), "{join_err}");

    let (stopped, is_error) = server.answer(4, "stop", json!({"id": armed_id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped, json!({"id": armed_id, "status": "stopped"}));
    assert!(raised::read(env.store().paths()).asks.is_empty());
    feed("Stop", json!({"last_assistant_message": "Never mind."}));
    assert!(raised::read(env.store().paths()).asks.is_empty());
    let withdrawn_events: Vec<_> = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "ask.withdrawn")
        .collect();
    assert_eq!(withdrawn_events.len(), 1, "{withdrawn_events:?}");
    let params: Value = serde_json::from_str(withdrawn_events[0].params.get()).unwrap();
    assert_eq!(params["actor"], json!("@planner#root"));

    // Open ask: `stop` withdraws it cleanly.
    let (open_ask, is_error) = server.answer(5, "ask", json!({"brief": "Proceed?"}));
    assert!(!is_error, "{open_ask}");
    let open_id = open_ask["id"].as_str().unwrap().to_owned();
    feed(
        "Stop",
        json!({"last_assistant_message": "Should I proceed?"}),
    );
    let open_asks = raised::read(env.store().paths()).asks;
    assert_eq!(open_asks.len(), 1);
    assert_eq!(
        open_asks[0].value.state,
        rimz::agents::state::RaisedAskState::Open
    );
    let (listed, is_error) = server.answer(6, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), vec!["subagent:helper"], "{listed}");
    let (stopped, is_error) = server.answer(7, "stop", json!({"id": open_id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped, json!({"id": open_id, "status": "stopped"}));
    assert!(raised::read(env.store().paths()).asks.is_empty());

    // Answered ask (user replied): `stop` answers `ended` and writes no extra `ask.withdrawn`.
    let (answered, is_error) = server.answer(8, "ask", json!({"brief": "Use option A?"}));
    assert!(!is_error, "{answered}");
    let answered_id = answered["id"].as_str().unwrap().to_owned();
    feed("Stop", json!({"last_assistant_message": "Option A or B?"}));
    feed("UserPromptSubmit", json!({"prompt": "Option A"}));
    let before_count = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "ask.withdrawn")
        .count();
    let (ended, is_error) = server.answer(9, "stop", json!({"id": answered_id}));
    assert!(!is_error, "{ended}");
    assert_eq!(ended, json!({"id": answered_id, "status": "ended"}));

    // Replaced ask: stopping the first id answers `ended` and leaves the second intact.
    let (first, _) = server.answer(10, "ask", json!({"brief": "First?"}));
    let first_id = first["id"].as_str().unwrap().to_owned();
    let (second, _) = server.answer(11, "ask", json!({"brief": "Second?"}));
    let second_id = second["id"].as_str().unwrap().to_owned();
    let (ended, is_error) = server.answer(12, "stop", json!({"id": first_id}));
    assert!(!is_error, "{ended}");
    assert_eq!(ended, json!({"id": first_id, "status": "ended"}));
    assert_eq!(raised::read(env.store().paths()).asks.len(), 1);
    assert_eq!(
        format!(
            "ask:{}",
            raised::read(env.store().paths()).asks[0]
                .value
                .ask_id
                .shown()
                .strip_prefix("ask_")
                .unwrap()
        ),
        second_id
    );

    // Another agent's raised ask: refused with an ask-specific error and hint, nothing withdrawn.
    let snapshot = env.store().snapshot_cached().unwrap();
    let peer = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "peer-session")
        .unwrap();
    let peer_ask_id = raised::raise_ask(
        &env.store(),
        &workspace.session_name,
        peer,
        false,
        Some("Peer question?".into()),
        None,
        jiff::Timestamp::now(),
    )
    .unwrap();
    let peer_id = format!("ask:{}", peer_ask_id.shown().strip_prefix("ask_").unwrap());
    let (refused, is_error) = server.answer(13, "stop", json!({"id": peer_id}));
    assert!(is_error, "{refused}");
    assert_eq!(
        refused["error"],
        json!(format!("{peer_id} was asked by another agent")),
        "{refused}"
    );
    assert_eq!(
        refused["hint"],
        json!("stop withdraws only your own ask, by the id `ask` answered"),
        "{refused}"
    );
    assert!(
        raised::read(env.store().paths())
            .asks
            .iter()
            .any(|ask| ask.value.ask_id == peer_ask_id),
        "peer's ask must stay intact"
    );

    // `join` refuses every `ask:` id (another agent's, absent, or malformed) with the same
    // next-prompt hint.
    for (req_id, ask_ref) in [
        (16, peer_id.as_str()),
        (17, "ask:0123abcd"),
        (18, "ask:bad!"),
    ] {
        let (join_err, is_error) = server.answer(req_id, "join", json!({"ids": [ask_ref]}));
        assert!(is_error, "{ask_ref}: {join_err}");
        assert_eq!(
            join_err["error"],
            json!("cannot join an ask"),
            "{ask_ref}: {join_err}"
        );
        assert_eq!(join_err["hint"], json!(ask_hint), "{ask_ref}: {join_err}");
    }

    // Malformed ask id: refused without leaking the internal `ask_` token format, nothing
    // withdrawn.
    for bad in ["ask:bad!", "ask:ask_0123abcd"] {
        let (err, is_error) = server.answer(14, "stop", json!({"id": bad}));
        assert!(is_error, "{bad}: {err}");
        assert_eq!(
            err["error"],
            json!(format!("invalid ask id `{bad}`")),
            "{bad}: {err}"
        );
        assert_eq!(
            err["hint"],
            json!("an ask id is `ask:` and the 8 characters `ask` returned"),
            "{bad}: {err}"
        );
    }

    // No extra `ask.withdrawn` events were written by ended/refused/malformed calls.
    let after_count = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "ask.withdrawn")
        .count();
    assert_eq!(after_count, before_count);

    // Launched subagent caller: no ask of its own exists, so an absent ask id answers `ended`.
    let mut child_cmd = env.rimz();
    child_cmd
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "child-session")
        .env("RIMZ_LAUNCH_ID", "child-launch")
        .env("RIMZ_AGENT_NAME", "helper")
        .args(["mcp", "serve"]);
    let mut child_server = McpServer::spawn(child_cmd);
    child_server.initialize();
    let (child_ended, is_error) = child_server.answer(1, "stop", json!({"id": "ask:0123abcd"}));
    assert!(!is_error, "{child_ended}");
    assert_eq!(
        child_ended,
        json!({"id": "ask:0123abcd", "status": "ended"})
    );
    drop(child_server);
}

#[test]
fn self_compact_owes_a_continue_by_default_and_honors_no_continue() {
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
    use rimz::store::message::{MessageBody, SoftCompactStep};

    for no_continue in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        crate::common::wait::register_calling_agent(&env);
        let workspace = env.resolve_workspace(&env.project_root);
        let mut obs = AgentLifecycleObservation::new(
            Some("provider-session".into()),
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        obs.pane_id = Some("zellij:terminal_1".parse().unwrap());
        env.store()
            .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "UserPromptSubmit",
                &obs,
            ))
            .unwrap();
        let pane = rimz::pane::PaneRef {
            pane_id: rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Zellij, "terminal_1"),
            session_name: workspace.session_name.clone(),
            view_id: Some("tab_1".to_owned()),
            view_kind: Some(rimz::ids::ViewKind::Tab),
            view_name: Some("project".to_owned()),
            title: None,
            is_floating: false,
            command: Some("claude".to_owned()),
            foreground_cmdline: None,
            spawn_command: None,
            cwd: Some(env.project_root.display().to_string()),
            pane_pid: None,
            pane_process_start: None,
            hosted_agent_kind: None,
            hosted_agent_process_start: None,
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        };
        let panes = env.write_pane_fixture(std::slice::from_ref(&pane));
        let mut command = crate::common::wait::agent_wait(&env);
        command
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args(["mcp", "serve"]);
        let mut server = McpServer::spawn(command);
        server.initialize();
        let args = if no_continue {
            json!({"no_continue": true})
        } else {
            json!({})
        };
        let (receipt, is_error) = server.answer(1, "self_compact", args);
        assert!(!is_error, "no_continue={no_continue}: {receipt}");
        assert_eq!(receipt["status"], json!("queued"), "{receipt}");
        assert_eq!(receipt["continues"], json!(!no_continue), "{receipt}");
        let messages = env.store().list_messages().unwrap();
        let expected_len = if no_continue { 1 } else { 2 };
        assert_eq!(
            messages.len(),
            expected_len,
            "no_continue={no_continue}: {messages:?}"
        );
        let command = messages
            .iter()
            .find(|m| m.body == MessageBody::Command)
            .expect("the compaction command");
        assert_eq!(
            receipt["message_id"],
            json!(command.message_id.shown()),
            "{receipt}"
        );
        assert_eq!(
            messages
                .iter()
                .any(|m| m.soft_compact == Some(SoftCompactStep::Continue)),
            !no_continue
        );
    }
}

#[cfg(unix)]
fn serve_for_molt(env: &Env, trace: &std::path::Path) -> McpServer {
    use crate::common::{path_with_front, write_env_dump_shim, write_fake_login_shell};
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};

    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(env, &env.project_root);
    crate::common::write_definition(env, "agents", "claude", "description: Base", "Base.");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();

    crate::common::wait::register_calling_agent(env);
    let workspace = env.resolve_workspace(&env.project_root);
    let mut observation = AgentLifecycleObservation::new(
        Some("provider-session".into()),
        LifecycleSignal::Registered,
    );
    observation.agent_name = Some("planner".to_owned());
    observation.pane_id = Some("zellij:terminal_1".parse().unwrap());
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            &workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        Vec::new(),
    );

    let shim = write_env_dump_shim(env, "claude");
    let shell = write_fake_login_shell(env, "molt-shell", &[]);
    let mut command = live_server(env, &[1]);
    command
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", workspace.session_name)
        .env("RIMZ_TEST_ZELLIJ_LOG", trace)
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .env("PATH", path_with_front(&shim))
        .env("SHELL", shell);
    let mut server = McpServer::spawn(command);
    server.initialize();
    server
}

#[cfg(unix)]
#[test]
fn self_molt_binds_a_successor_and_keeps_the_server_answering() {
    let env = Env::new();
    let trace = env.home_root.join("molt-mux.log");
    let mut server = serve_for_molt(&env, &trace);
    let prompt = "Read the note at /x. go on";
    let (molted, is_error) = server.answer(1, "self_molt", json!({"prompt": prompt}));
    assert!(!is_error, "{molted}");
    assert_eq!(molted["agent"], "@planner#root", "{molted}");
    assert_eq!(molted["successor_kind"], "claude", "{molted}");
    assert_eq!(molted["closes_after_secs"], 0, "{molted}");
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));

    let store = env.store();
    let rows = store.audit_rows().unwrap();
    let successor = rows
        .iter()
        .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
        .unwrap_or_else(|| panic!("no successor at epoch 1 under the caller's launch: {rows:?}"));
    assert!(
        successor
            .first_prompt
            .as_deref()
            .is_some_and(|first| first.starts_with(prompt)),
        "successor's first prompt: {:?}",
        successor.first_prompt
    );
    let trace = std::fs::read_to_string(trace).unwrap();
    assert!(trace.contains("\taction\tnew-pane\t"), "{trace}");
    assert!(!trace.contains("\taction\tclose-pane\t"), "{trace}");
    let bookings = rimz::store::idle_stop::read(store.paths());
    let [booking] = bookings.as_slice() else {
        panic!("expected one booking for the replaced session: {bookings:?}");
    };
    assert_eq!(booking.kind.as_str(), "claude");
    assert_eq!(booking.agent_id.as_str(), "provider-session");
    assert_eq!(booking.stop.after_secs, 0);
}

#[cfg(unix)]
#[test]
fn self_molt_routes_harness_model_effort_and_refuses_retired_agent_key() {
    let env = Env::new();
    env.install_agent_hooks("codex");
    crate::common::trust_codex_preflight_hooks(&env);
    crate::common::trust_codex_project(&env, &env.project_root);
    crate::common::write_env_dump_shim(&env, "codex");
    let trace = env.home_root.join("molt-mux.log");
    let mut server = serve_for_molt(&env, &trace);
    let events_before = env.read_events().len();

    let (failure, is_error) =
        server.answer(1, "self_molt", json!({"prompt": "x", "agent": "codex"}));
    assert!(is_error, "{failure}");
    let err = failure["error"].as_str().unwrap_or("");
    assert!(
        err.contains("`harness`") && err.contains("`model`"),
        "retired self_molt.agent must name harness and model: {failure}"
    );
    assert_eq!(env.read_events().len(), events_before);
    assert!(!trace.exists());

    let prompt = "Read the note at /x. go on";
    let (molted, is_error) = server.answer(
        2,
        "self_molt",
        json!({
            "prompt": prompt,
            "harness": "codex",
            "model": "gpt-5.4",
            "effort": "high",
        }),
    );
    assert!(!is_error, "{molted}");
    // D8: self_molt response keys stay `agent` and `successor_kind`.
    assert_eq!(molted["agent"], "@planner#root", "{molted}");
    assert_eq!(molted["successor_kind"], "codex", "{molted}");

    let store = env.store();
    let rows = store.audit_rows().unwrap();
    let successor = rows
        .iter()
        .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
        .unwrap_or_else(|| panic!("no successor at epoch 1 under the caller's launch: {rows:?}"));
    assert_eq!(successor.kind.as_str(), "codex", "{successor:?}");
    assert_eq!(successor.model.as_deref(), Some("gpt-5.4"), "{successor:?}");
    assert_eq!(successor.effort.as_deref(), Some("high"), "{successor:?}");
    assert_eq!(
        successor.record.as_ref().and_then(|r| r.harness.as_deref()),
        Some("codex"),
        "{successor:?}"
    );
}

#[cfg(unix)]
#[test]
fn self_molt_refuses_an_invalid_when_idle_before_doing_any_work() {
    let env = Env::new();
    let trace = env.home_root.join("molt-mux.log");
    let mut server = serve_for_molt(&env, &trace);
    let events_before = env.read_events().len();
    let (failure, is_error) =
        server.answer(1, "self_molt", json!({"prompt": "x", "when_idle": "soon"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({"error": "invalid when_idle `soon`: unknown duration unit `soon`; use s/m/h/d"})
    );
    assert!(
        !trace.exists(),
        "invalid when_idle touched the multiplexer: {:?}",
        std::fs::read_to_string(&trace)
    );
    let events = env.read_events();
    assert_eq!(events.len(), events_before, "{events:?}");
    let bookings = rimz::store::idle_stop::read(env.store().paths());
    assert!(bookings.is_empty(), "{bookings:?}");
}

#[test]
fn self_molt_refuses_a_caller_outside_an_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut server = serve(&env, &[]);
    server.initialize();
    let (failure, is_error) = server.answer(1, "self_molt", json!({"prompt": "x"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({"error": "molt runs only inside an agent: only the session holding the context can \
                         write the note. Type /rimz-molt in the agent's pane, or send it with \
                         `rimz message @<agent> '/rimz-molt'`"})
    );
}

/// A tool that reads `/dev/stdin` reads nothing of the client's requests: the
/// call answers, refusing the empty body it read, and the next request on the
/// pipe is answered.
#[test]
fn a_tool_reading_stdin_leaves_the_protocol_alone() {
    let env = Env::new();
    let mut server = serve(&env, &[]);
    server.initialize();
    server.start_call(
        1,
        "notes",
        json!({"kind": "stdin", "title": "From stdin", "file": "/dev/stdin"}),
    );
    server.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    let (failure, is_error) = tool_answer("notes", &server.reply(&json!(1)));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure["error"],
        json!("the note body is empty; write the note on stdin or name it with --file"),
        "{failure}"
    );
    assert_eq!(server.reply(&json!(2))["result"], json!({}));
}

/// `lsp show` on one target that shows no code fails the call, as `query` and
/// `check` do; several targets stay text.
#[test]
fn lsp_show_on_one_target_that_fails_is_a_failure() {
    let env = Env::new();
    std::fs::create_dir_all(env.project_root.join("src")).unwrap();
    std::fs::write(env.project_root.join("src/x.rs"), "fn x() {}\n").unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let mut server = serve(&env, &[]);
    server.initialize();
    let cwd = &env.project_root;
    let (failure, is_error) = server.answer(
        1,
        "lsp",
        json!({"verb": "show", "targets": ["src/x.rs::Missing"], "cwd": cwd}),
    );
    assert!(is_error, "{failure}");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .starts_with("src/x.rs::Missing  "),
        "{failure}"
    );
    let (missing, is_error) = server.answer(
        2,
        "lsp",
        json!({"verb": "show", "targets": ["src/none.rs:1"], "cwd": cwd}),
    );
    assert!(is_error, "{missing}");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .starts_with("src/none.rs:1  missing-path  "),
        "{missing}"
    );
    let (several, is_error) = server.answer(
        3,
        "lsp",
        json!({"verb": "show", "targets": ["src/x.rs::Missing", "src/x.rs:1"], "cwd": cwd}),
    );
    assert!(!is_error, "{several}");
    assert!(several.as_str().unwrap().contains("fn x() {}"), "{several}");
}

/// MCP `lsp` ignores non-navigating servers on implicit selection, honors explicit `server`
/// (except on `check`), turns all-server-failed batches into failures across `query`, `check`,
/// and `show`, and emits MCP field hints with no CLI `--flag`.
#[test]
fn lsp_server_selection_batch_failures_and_mcp_hints() {
    let env = Env::new();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let root = env.project_root.canonicalize().unwrap();
    let mut show_lines = String::from("// fixture\nstruct Parent;\n\nfn child() {}\n");
    for n in 5..=206 {
        show_lines.push_str(&format!("// line {n}\n"));
    }
    std::fs::write(root.join("show.rs"), &show_lines).unwrap();
    std::fs::write(root.join("refs.rs"), "fn target() {}\n").unwrap();
    std::fs::write(root.join("app.py"), "def greet():\n    return 1\n").unwrap();
    std::fs::write(root.join("notes_a.md"), "`show.rs::Parent`\n").unwrap();
    std::fs::write(root.join("notes_b.md"), "`show.rs::Parent`\n").unwrap();
    std::fs::write(root.join("notes_line.md"), "`show.rs:1`\n").unwrap();
    std::fs::write(root.join("py_notes.md"), "`app.py::greet`\n").unwrap();
    std::fs::create_dir_all(root.join("team_dir")).unwrap();
    std::fs::write(root.join("team_dir/a.md"), "`show.rs::Parent`\n").unwrap();
    std::fs::write(root.join("team_dir/b.md"), "`show.rs::Parent`\n").unwrap();
    std::fs::write(root.join("team_dir/run.json"), "{}\n").unwrap();
    std::fs::create_dir_all(root.join("empty_dir")).unwrap();

    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let stub_cmd = vec![stub.to_string_lossy().into_owned()];
    let server_cfg = |exts: &[&str], kind: Option<&str>| -> rimz::config::LspServerConfig {
        let mut value = json!({
            "command": stub_cmd,
            "extensions": exts,
            "root-markers": ["show.rs"],
            "memory-estimate": "1M",
        });
        if let Some(kind) = kind {
            value["kind"] = json!(kind);
        }
        serde_json::from_value(value).unwrap()
    };

    let mut machine = rimz::config::MachineConfig::default();
    machine
        .lsp
        .servers
        .insert("rust".into(), server_cfg(&["rs"], Some("rust-analyzer")));
    machine
        .lsp
        .servers
        .insert("ty".into(), server_cfg(&["py"], Some("generic")));
    machine
        .lsp
        .servers
        .insert("ruff".into(), server_cfg(&["py"], Some("ruff")));
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    let mut mcp = serve(&env, &[]);
    mcp.initialize();
    let cwd = &env.project_root;

    // 1. Before any broker starts, all-server-failed batches fail on query, check, and show;
    // mixed and all-verdict batches remain success text.
    let (def_batch_fail, is_error) = mcp.answer(
        1,
        "lsp",
        json!({"verb": "def", "targets": ["show.rs:1:1", "refs.rs:1:1"], "cwd": cwd}),
    );
    assert!(
        is_error,
        "all-server-failed def batch must fail: {def_batch_fail}"
    );
    let err = def_batch_fail["error"].as_str().unwrap();
    assert!(
        err.contains("==> show.rs:1:1 <==") && err.contains("==> refs.rs:1:1 <=="),
        "{err}"
    );

    let (check_batch_fail, is_error) = mcp.answer(
        2,
        "lsp",
        json!({"verb": "check", "targets": ["notes_a.md", "notes_b.md"], "cwd": cwd}),
    );
    assert!(
        is_error,
        "all-server-failed check batch must fail: {check_batch_fail}"
    );
    let err = check_batch_fail["error"].as_str().unwrap();
    assert!(
        err.contains("notes_a.md  error  ") && err.contains("notes_b.md  error  "),
        "{err}"
    );

    let (check_mixed, is_error) = mcp.answer(
        3,
        "lsp",
        json!({"verb": "check", "targets": ["notes_a.md", "notes_line.md"], "cwd": cwd}),
    );
    assert!(!is_error, "mixed check batch must stay text: {check_mixed}");

    let (show_batch_fail, is_error) = mcp.answer(
        4,
        "lsp",
        json!({"verb": "show", "targets": ["show.rs::Parent", "app.py::greet"], "cwd": cwd}),
    );
    assert!(
        is_error,
        "all-server-failed show batch must fail: {show_batch_fail}"
    );
    let err = show_batch_fail["error"].as_str().unwrap();
    assert!(
        err.contains("show.rs::Parent") && err.contains("app.py::greet"),
        "{err}"
    );

    let (show_verdicts, is_error) = mcp.answer(
        5,
        "lsp",
        json!({"verb": "show", "targets": ["missing_a.rs:1", "missing_b.rs:1"], "cwd": cwd}),
    );
    assert!(
        !is_error,
        "all-verdict show batch must stay text: {show_verdicts}"
    );

    let (check_dir_fail, is_error) = mcp.answer(
        19,
        "lsp",
        json!({"verb": "check", "targets": ["team_dir/"], "cwd": cwd}),
    );
    assert!(
        is_error,
        "all-server-failed check directory must fail: {check_dir_fail}"
    );
    let err = check_dir_fail["error"].as_str().unwrap();
    assert!(
        err.contains("team_dir/a.md  error  ") && err.contains("team_dir/b.md  error  "),
        "{err}"
    );

    let (check_empty_dir, is_error) = mcp.answer(
        20,
        "lsp",
        json!({"verb": "check", "targets": ["empty_dir/"], "cwd": cwd}),
    );
    assert!(
        !is_error,
        "empty check directory must stay text: {check_empty_dir}"
    );
    assert_eq!(check_empty_dir.as_str(), Some(""));

    // 2. Script deterministic answers for app.py, show.rs outline, and refs.rs references.
    let loc = |path: &str, line: u32| {
        json!({
            "uri": format!("file://{path}"),
            "range": {"start": {"line": line, "character": 0}, "end": {"line": line, "character": 4}}
        })
    };
    let mut ref_items: Vec<Value> = (0..51)
        .map(|line| loc(&root.join("refs.rs").display().to_string(), line))
        .collect();
    ref_items.push(loc(&root.join("tests/t.rs").display().to_string(), 0));
    ref_items.push(loc("/outside/dep.rs", 0));
    std::fs::write(
        root.join("stub-answers.json"),
        serde_json::to_vec(&json!({
            "textDocument/documentSymbol": {
                "app.py": [{
                    "name": "greet",
                    "kind": 12,
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 12}},
                    "selectionRange": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 9}},
                    "children": []
                }],
                "show.rs": [{
                    "name": "Parent",
                    "kind": 5,
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 204, "character": 1}},
                    "selectionRange": {"start": {"line": 1, "character": 7}, "end": {"line": 1, "character": 13}},
                    "children": [{
                        "name": "child",
                        "kind": 6,
                        "range": {"start": {"line": 3, "character": 0}, "end": {"line": 3, "character": 13}},
                        "selectionRange": {"start": {"line": 3, "character": 3}, "end": {"line": 3, "character": 8}},
                        "children": []
                    }]
                }]
            },
            "textDocument/definition": {
                "app.py:0:4": [loc(&root.join("app.py").display().to_string(), 0)],
                "show.rs:1:7": [loc(&root.join("show.rs").display().to_string(), 1)]
            },
            "textDocument/references": {
                "refs.rs:0:3": ref_items
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let policy = rimz::config::LspConfig {
        idle_timeout: "20m".into(),
        reserve_percent: 0,
        reserve_min: "0".into(),
        ..Default::default()
    };
    let spawn = |name: &str, cfg: rimz::config::LspServerConfig| {
        crate::lsp::spawn_test_broker(
            &env,
            &rimz::lsp::admission::ServeRequest {
                root: root.clone(),
                project: env.project_root.clone(),
                server: name.into(),
                settings_hash: rimz::lsp::history::settings_hash(&cfg),
                config: cfg,
                policy: policy.clone(),
                eager: false,
            },
        )
    };
    let mut brokers = vec![
        spawn("rust", machine.lsp.servers["rust"].clone()),
        spawn("ty", machine.lsp.servers["ty"].clone()),
        spawn("ruff", machine.lsp.servers["ruff"].clone()),
    ];

    // 3. Ruff beside ty on .py: implicit def, show, and check pick ty with no MultipleServers.
    let (py_def, is_error) = mcp.answer(
        6,
        "lsp",
        json!({"verb": "def", "targets": ["app.py:1:5"], "cwd": cwd}),
    );
    assert!(
        !is_error,
        "implicit def with ruff+ty must pick ty: {py_def}"
    );
    assert!(py_def.as_str().unwrap().contains("app.py:1:1"), "{py_def}");

    let (py_show, is_error) = mcp.answer(
        7,
        "lsp",
        json!({"verb": "show", "targets": ["app.py::greet"], "cwd": cwd}),
    );
    assert!(
        !is_error,
        "implicit show with ruff+ty must pick ty: {py_show}"
    );
    assert!(
        py_show.as_str().unwrap().contains("def greet():"),
        "{py_show}"
    );

    let (py_check, is_error) = mcp.answer(
        8,
        "lsp",
        json!({"verb": "check", "targets": ["py_notes.md"], "cwd": cwd}),
    );
    assert!(
        !is_error,
        "implicit check with ruff+ty must pick ty: {py_check}"
    );
    assert!(
        py_check
            .as_str()
            .unwrap()
            .contains("1 anchors in py_notes.md: 1 ok, 0 failed, 0 unchecked"),
        "{py_check}"
    );

    let (dir_check, is_error) = mcp.answer(
        21,
        "lsp",
        json!({"verb": "check", "targets": ["team_dir/"], "cwd": cwd}),
    );
    assert!(!is_error, "directory check must stay text: {dir_check}");
    let dir_text = dir_check.as_str().unwrap();
    assert!(
        dir_text.contains("1 anchors in team_dir/a.md: 1 ok, 0 failed, 0 unchecked")
            && dir_text.contains("1 anchors in team_dir/b.md: 1 ok, 0 failed, 0 unchecked"),
        "{dir_text}"
    );

    // 4. Explicit `server`: honors ruff on def and show, refuses unknown names, refuses check.
    let (ruff_def, is_error) = mcp.answer(
        9,
        "lsp",
        json!({"verb": "def", "targets": ["app.py:1:5"], "server": "ruff", "cwd": cwd}),
    );
    assert!(!is_error, "named ruff def must be honored: {ruff_def}");

    let (ruff_show, is_error) = mcp.answer(
        10,
        "lsp",
        json!({"verb": "show", "targets": ["app.py::greet"], "server": "ruff", "cwd": cwd}),
    );
    assert!(!is_error, "named ruff show must be honored: {ruff_show}");

    let (unknown_server, is_error) = mcp.answer(
        11,
        "lsp",
        json!({"verb": "def", "targets": ["app.py:1:5"], "server": "nope", "cwd": cwd}),
    );
    assert!(is_error, "unknown server must fail: {unknown_server}");
    assert_eq!(
        unknown_server["error"],
        json!("no language server named nope; configured: ruff, rust, ty"),
        "{unknown_server}"
    );

    let (check_with_server, is_error) = mcp.answer(
        12,
        "lsp",
        json!({"verb": "check", "targets": ["py_notes.md"], "server": "ty", "cwd": cwd}),
    );
    assert!(
        is_error,
        "check with server must be refused: {check_with_server}"
    );
    assert_eq!(
        check_with_server["error"],
        json!("invalid arguments: `check` does not take `server`"),
        "{check_with_server}"
    );

    // 5. MCP list footers and show outline zoom name MCP fields and no CLI `--flag`.
    let (refs_text, is_error) = mcp.answer(
        13,
        "lsp",
        json!({"verb": "refs", "targets": ["refs.rs:1:4"], "no_tests": true, "cwd": cwd}),
    );
    assert!(!is_error, "{refs_text}");
    let refs_str = refs_text.as_str().unwrap();
    assert!(refs_str.contains("1 more; pass all: true"), "{refs_str}");
    assert!(
        refs_str.contains("1 outside the checkout hidden; pass external: true to show them"),
        "{refs_str}"
    );
    assert!(
        refs_str.contains("1 test references hidden; omit no_tests to show them"),
        "{refs_str}"
    );
    assert!(
        !refs_str.contains("--"),
        "CLI flag leaked to MCP: {refs_str}"
    );

    let (large_show, is_error) = mcp.answer(
        14,
        "lsp",
        json!({"verb": "show", "targets": ["show.rs::Parent"], "cwd": cwd}),
    );
    assert!(!is_error, "{large_show}");
    let show_str = large_show.as_str().unwrap();
    assert!(
        show_str.contains("full: true prints the body"),
        "expected MCP full hint: {show_str}"
    );
    assert!(
        !show_str.contains("--"),
        "CLI flag leaked to MCP: {show_str}"
    );

    // 6. All-verdict def batch stays success text.
    let (def_verdicts, is_error) = mcp.answer(
        15,
        "lsp",
        json!({"verb": "def", "targets": ["NoSuchA", "NoSuchB"], "server": "rust", "cwd": cwd}),
    );
    assert!(
        !is_error,
        "all-verdict def batch must stay text: {def_verdicts}"
    );

    // 7. MultipleServers hint on MCP says `pass server: NAME` (and excludes ruff); check omits it.
    let (multi_def, is_error) = mcp.answer(
        16,
        "lsp",
        json!({"verb": "def", "targets": ["NoSuchA"], "cwd": cwd}),
    );
    assert!(is_error, "{multi_def}");
    assert_eq!(
        multi_def["error"].as_str().unwrap(),
        format!(
            "multiple language servers for {}: rust, ty; pass server: NAME",
            root.display()
        )
    );

    machine
        .lsp
        .servers
        .insert("other".into(), server_cfg(&["rs"], Some("generic")));
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    brokers.push(spawn("other", machine.lsp.servers["other"].clone()));

    let (multi_check, is_error) = mcp.answer(
        17,
        "lsp",
        json!({"verb": "check", "targets": ["notes_a.md"], "cwd": cwd}),
    );
    assert!(is_error, "{multi_check}");
    assert_eq!(
        multi_check["error"].as_str().unwrap(),
        format!(
            "multiple language servers for {}: other, rust",
            root.display()
        )
    );

    let (disambiguated, is_error) = mcp.answer(
        18,
        "lsp",
        json!({"verb": "def", "targets": ["show.rs:2:8"], "server": "rust", "cwd": cwd}),
    );
    assert!(!is_error, "explicit server disambiguates: {disambiguated}");

    for (mut broker, directory) in brokers {
        assert_eq!(
            crate::lsp::editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
            true
        );
        broker.wait().unwrap();
    }
}

/// `rimz agents explain <profile> --mcps` shows what each launch hands over:
/// RimZ's server and the load mode of each tool, the user's servers it keeps,
/// each mark it did not apply beside the load it concerns (never on stderr),
/// and the provider's own arguments.
#[test]
fn explain_mcps_shows_what_each_launch_hands_over() {
    let env = Env::new();
    let codex_config = env.home_root.join(".codex/config.toml");
    std::fs::create_dir_all(codex_config.parent().unwrap()).unwrap();
    std::fs::write(
        &codex_config,
        "[mcp_servers.github]\ncommand = 'gh'\n[mcp_servers.notion]\ncommand = 'notion'\n",
    )
    .unwrap();
    for skill in ["rimz-subagents", "rimz-lsp"] {
        let dir = env.home_root.join(".claude/skills").join(skill);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: {skill}\n---\n{skill}\n"),
        )
        .unwrap();
    }
    for (name, kind, mcps) in [
        (
            "cmark",
            "claude",
            "['*', 'rimz:deferred', 'rimz-lsp:always', 'github:always']",
        ),
        ("cflip", "claude", "['rimz:always', 'rimz-lsp:deferred']"),
        ("cnone", "claude", "[github]"),
        (
            "xmark",
            "codex",
            "['rimz:deferred', 'rimz-lsp:always', github, 'absent:always']",
        ),
        (
            "ccode",
            "claude",
            "['*', 'rimz:deferred', 'rimz-lsp:always', 'github:always']\ncode-mode: on",
        ),
        (
            "cflipcode",
            "claude",
            "['rimz:always', 'rimz-lsp:deferred']\ncode-mode: on",
        ),
        (
            "pmark",
            "pi",
            "['*', 'rimz:deferred', 'rimz-lsp:always', 'github:always']",
        ),
        ("poff", "pi", "[rimz-lsp, rimz-watch]\ncode-mode: off"),
        (
            "pgrant",
            "pi",
            "['*']\ncapabilities: [rimz-lsp]\ncode-mode: off",
        ),
        (
            "omark",
            "opencode",
            "['rimz:always', 'rimz-lsp:deferred', github]",
        ),
        (
            "ooff",
            "opencode",
            "['rimz-lsp:deferred', 'rimz-watch', 'github:always']\ncode-mode: off",
        ),
        (
            "gmark",
            "grok",
            "['rimz-lsp:always', 'rimz-watch:deferred', 'github:always']",
        ),
        (
            "cmute",
            "claude",
            "['*']\nskills: [rimz-subagents, rimz-lsp]\nsubagents: []",
        ),
    ] {
        let tools = match (kind, name) {
            ("pi" | "opencode" | "grok", _) => "",
            (_, "cmute") => "\ntools: [Bash, Skill]",
            _ => "\ntools: [Bash]",
        };
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: {name} profile\nharness: {kind}{tools}\nmcps: {mcps}"),
            "",
        );
    }
    crate::common::write_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Plan]\nroles:\n  - {role: lead, profile: cmark, owns: [Plan]}\n  - \
         {role: code, profile: cflipcode}",
        "Complete the work.",
    );
    let config = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let explain_with = |profile: &str, flag: Option<&str>| {
        let mut bins = Vec::new();
        for kind in ["claude", "codex", "pi", "opencode", "grok"] {
            bins.push(crate::common::write_failing_agent_shim(&env, kind, 0));
        }
        let shell = crate::common::write_fake_login_shell(&env, "mcps-explain-sh", &[]);
        let path = format!(
            "{}:{}",
            bins[0].display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = env
            .rimz()
            .args(["agents", "explain", profile])
            .args(flag)
            .env("SHELL", shell)
            .env("PATH", path)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(!stderr.contains(" entry `"), "{stderr}");
        String::from_utf8(output.stdout).unwrap()
    };
    let explain = |profile: &str| explain_with(profile, Some("--mcps"));
    let claude_user = "the mcps entry `github:always` is not applied: Claude takes a load mode \
                       only for RimZ's server and its capabilities";

    // A role seat of a staged team is served the board tools, loaded up front beside its
    // `rimz:deferred`; the same profile alone is served neither.
    let seat = explain("crew.lead");
    assert_eq!(tool_load(&seat, "blackboard_flip"), "always", "{seat}");
    assert_eq!(tool_load(&seat, "blackboard_record"), "always", "{seat}");
    let out = explain("cmark");
    assert!(!out.contains("Plan"), "{out}");
    assert!(
        !out.contains("rimz-blackboard") && !out.contains("blackboard_flip"),
        "{out}"
    );
    assert!(
        out.contains(
            "serves rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes"
        ),
        "{out}"
    );
    assert_eq!(tool_load(&out, "lsp"), "always", "{out}");
    assert_eq!(tool_load(&out, "watch"), "default", "{out}");
    assert_eq!(tool_load(&out, "guide"), "default", "{out}");
    assert!(
        out.contains(&format!(
            "every server the account and project configure; {claude_user}\n"
        )),
        "{out}"
    );
    assert!(!out.contains("\nNot applied\n"), "{out}");
    assert!(out.contains("--mcp-config"), "{out}");
    assert!(out.contains(r#""--always","rimz-lsp""#), "{out}");
    assert!(out.contains("claude mcp list"), "{out}");
    assert!(out.contains("/context"), "{out}");
    // A solo profile is served every group a list may name, which leaves out the board.
    let listed = rimz::mcp::catalog::serve_args(&Capability::LISTED).split_off(2);
    let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
    let mut server = serve(&env, &listed);
    let instructions = server.initialize()["result"]["instructions"].clone();
    let instructions = instructions.as_str().expect("instructions");
    assert!(out.contains(instructions), "{out}");
    let served = server.request(1, "tools/list", json!({}));
    for tool in served["result"]["tools"].as_array().expect("tools") {
        let name = tool["name"].as_str().expect("tool name");
        let schema = serde_json::to_string_pretty(&tool["inputSchema"]).unwrap();
        assert!(out.contains(&format!("\n## {name}\n")), "{out}");
        assert!(out.contains(tool["description"].as_str().unwrap()), "{out}");
        assert!(out.contains(&format!("```json\n{schema}\n```")), "{out}");
    }
    server.close();
    assert!(
        out.contains("rimz cannot see the tools of your own MCP servers"),
        "{out}"
    );

    for skill in [
        "rimz-lsp",
        "rimz-watch",
        "rimz-subagents",
        "rimz-agents",
        "rimz-teams",
        "rimz-workflow",
        "rimz-control",
        "rimz-notes",
    ] {
        assert!(
            out.contains(&format!(
                "\n  {skill}: the launch serves its MCP tools, so the model is not offered the skill\n"
            )),
            "{out}"
        );
    }

    let out = explain("cflip");
    assert_eq!(tool_load(&out, "lsp"), "deferred", "{out}");
    assert_eq!(tool_load(&out, "watch"), "always", "{out}");
    assert_eq!(tool_load(&out, "notes"), "always", "{out}");
    assert_eq!(tool_load(&out, "guide"), "always", "{out}");
    let guide_line = out
        .split("\n## guide\n")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .unwrap_or_else(|| panic!("{out}"));
    assert!(guide_line.ends_with("load always"), "{guide_line}");

    let out = explain("cnone");
    assert!(
        out.contains("not handed over: the mcps list names no RimZ capability"),
        "{out}"
    );
    assert!(!out.contains("CAPABILITY"), "{out}");
    assert!(
        !out.contains("## lsp") && !out.contains("Server instructions"),
        "{out}"
    );
    assert!(out.contains("only github (allowedMcpServers)"), "{out}");
    assert!(!out.contains("Hidden skills"), "{out}");

    let out = explain("xmark");
    assert!(
        out.contains(
            "serves rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes"
        ),
        "{out}"
    );
    assert_eq!(
        tool_load(&out, "lsp"),
        "deferred; the mcps entry `rimz-lsp:always` is not applied: Codex takes a load mode \
         per server, so rimz-lsp loads as the rimz server does",
        "{out}"
    );
    assert_eq!(tool_load(&out, "notes"), "deferred", "{out}");
    assert!(
        out.contains(
            "switched off: notion; the mcps entry `absent:always` is not applied: the account's \
             Codex config defines no MCP server `absent`\n"
        ),
        "{out}"
    );
    assert!(out.contains("mcp_servers.rimz.omit_tools_from=[]"), "{out}");
    assert!(out.contains("CODEX_ROLLOUT_TRACE_ROOT"), "{out}");

    // Claude's code mode offers the model only REPL and Poll, so no mark of RimZ's applies,
    // while the argv still carries them.
    let out = explain("ccode");
    let coded = "is not applied: Claude's code mode offers the model only REPL and Poll, so no \
                 MCP tool loads up front";
    assert_eq!(
        tool_load(&out, "lsp"),
        format!("always; the mcps entry `rimz-lsp:always` {coded}"),
        "{out}"
    );
    assert_eq!(tool_load(&out, "shell"), "default", "{out}");
    assert!(
        out.contains(&format!(
            "rimz-control, rimz-notes; the mcps entry `rimz:deferred` {coded}\n"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "every server the account and project configure; {claude_user}\n"
        )),
        "{out}"
    );
    assert!(out.contains(r#""--always","rimz-lsp""#), "{out}");
    // Nor does a staged seat's up-front board load, or a mark on `rimz`, which shows beside each
    // load it sets.
    let out = explain("crew.code");
    for tool in ["blackboard_flip", "blackboard_record"] {
        assert_eq!(
            tool_load(&out, tool),
            format!(
                "always; the `always` load a staged team's role seat gives `rimz-blackboard` \
                 {coded}"
            ),
            "{out}"
        );
    }
    for tool in ["shell", "join", "guide"] {
        assert_eq!(
            tool_load(&out, tool),
            format!("always; the mcps entry `rimz:always` {coded}"),
            "{out}"
        );
    }
    assert_eq!(
        tool_load(&out, "lsp"),
        format!("deferred; the mcps entry `rimz-lsp:deferred` {coded}"),
        "{out}"
    );

    // Pi's installed extension registers the server from the launch env, each tool at the
    // exposure Pi gives it; Pi cannot limit or mark the user's own servers.
    let out = explain("pmark");
    assert!(
        out.contains(
            "serves rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes\n"
        ),
        "{out}"
    );
    assert_eq!(tool_load(&out, "lsp"), "direct", "{out}");
    assert_eq!(tool_load(&out, "watch"), "deferred", "{out}");
    assert_eq!(tool_load(&out, "guide"), "deferred", "{out}");
    assert!(
        out.contains("\n  /mcp in the Pi session: the rimz server and each tool's exposure\n"),
        "{out}"
    );
    assert!(
        out.contains(
            "every server the account and project configure; the mcps entry `github:always` is \
             not applied: Pi takes a load mode only for RimZ's server and its capabilities\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("\n  RIMZ_MCP_SERVE=rimz-lsp:always,rimz-shell:deferred,"),
        "{out}"
    );
    assert!(out.contains("\n  RIMZ_PI_MCP_EXPOSURE={"), "{out}");
    assert!(out.contains("\n## lsp\n"), "{out}");
    let out = explain("poff");
    assert!(out.contains("serves rimz-lsp, rimz-watch\n"), "{out}");
    assert_eq!(tool_load(&out, "lsp"), "deferred", "{out}");
    assert_eq!(tool_load(&out, "tasks"), "deferred", "{out}");
    assert!(
        out.contains(r#"RIMZ_PI_MCP_EXPOSURE={"exposure":"deferred"}"#),
        "{out}"
    );
    // A capability limit that grants no Pi tool still reaches the RimZ tools it grants.
    let out = explain("pgrant");
    assert!(out.contains("serves rimz-lsp\n"), "{out}");
    let report: Value = serde_json::from_str(&explain_with("pgrant", Some("--json"))).unwrap();
    let argv: Vec<&str> = report["provider_argv"]
        .as_array()
        .unwrap_or_else(|| panic!("{report}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!argv.contains(&"--no-tools"), "{argv:?}");
    assert!(
        argv.windows(2).any(|pair| pair
            == [
                "--tools",
                "mcp__*,list_mcp_resources,list_mcp_resource_templates,read_mcp_resource,tool_search"
            ]),
        "{argv:?}"
    );

    // An installed extension that differs from the shipped one serves nothing, and the row says
    // why and how to fix it.
    let installed = env.home_root.join(".pi/agent/extensions/rimz.ts");
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, "// RimZ Pi extension — _rimz_managed\nold\n").unwrap();
    let out = explain("pmark");
    assert!(
        out.contains(&format!(
            "not handed over: the installed Pi extension {} differs from the one this rimz \
             ships, so this launch reaches RimZ through its skills: run `rimz hooks install pi`",
            installed.display()
        )),
        "{out}"
    );
    std::fs::remove_file(&installed).unwrap();

    // OpenCode carries the server in its composed inline config: `rimz:always` makes the record
    // native, a capability's own `:deferred` puts its tools back behind `execute` through the
    // plugin, and the list keeps the user's servers through policies.
    let out = explain("omark");
    assert!(
        out.contains(
            "serves rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes\n"
        ),
        "{out}"
    );
    assert_eq!(tool_load(&out, "lsp"), "code mode", "{out}");
    assert_eq!(tool_load(&out, "watch"), "native", "{out}");
    assert_eq!(tool_load(&out, "guide"), "native", "{out}");
    assert!(out.contains("only github (policies)\n"), "{out}");
    assert!(
        out.contains("\nInline config (OPENCODE_CONFIG_CONTENT)\n"),
        "{out}"
    );
    assert!(out.contains(r#""codemode":false"#), "{out}");
    assert!(
        out.contains(r#"RIMZ_LAUNCH_MCP_TOOLS={"lsp":"code"}"#),
        "{out}"
    );
    assert!(!out.contains("Hidden skills"), "{out}");
    // The Served text gives each tool the load the Tools table shows.
    let served = |tool: &str, capability: &str, load: &str| {
        out.lines()
            .skip_while(|line| *line != format!("## {tool}"))
            .nth(1)
            .is_some_and(|line| line.ends_with(&format!(" · {capability} · load {load}")))
    };
    assert!(served("lsp", "rimz-lsp", "code mode"), "{out}");
    assert!(served("watch", "rimz-watch", "native"), "{out}");
    assert!(served("guide", "-", "native"), "{out}");
    // An inherited inline value prints none of its own members, and its policies decide which of
    // the user's servers stay, in either spelling.
    let inherited = serde_json::json!({
        "mcp": {"servers": {"docs": {"type": "remote", "url": "https://docs.example", "headers": {"Authorization": "skip-secret"}}}},
        "policies": [
            {"action": "mcp.use", "resource": "github", "effect": "deny"},
        ],
    });
    let shell = crate::common::write_fake_login_shell(&env, "mcps-explain-sh", &[]);
    let output = env
        .rimz()
        .args(["agents", "explain", "omark", "--mcps"])
        .env("SHELL", shell)
        .env("OPENCODE_CONFIG_CONTENT", inherited.to_string())
        .output()
        .unwrap();
    let out = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{out}");
    assert!(
        out.contains(
            "  your servers: only none (policies)
"
        ),
        "{out}"
    );
    assert!(
        !out.contains("skip-secret") && !out.contains("mcp.use"),
        "{out}"
    );
    let out = explain("ooff");
    assert_eq!(
        tool_load(&out, "lsp"),
        "native; the mcps entry `rimz-lsp:deferred` is not applied: code-mode off sends every \
         RimZ tool native, and OpenCode has no tool search outside `execute`",
        "{out}"
    );
    assert_eq!(tool_load(&out, "watch"), "native", "{out}");
    assert!(
        out.contains(
            "only github (policies); the mcps entry `github:always` is not applied: OpenCode \
             takes a load mode only for RimZ's server and its capabilities\n"
        ),
        "{out}"
    );

    // Grok applies no load marks: Tools rows and Served text both report `default`.
    let out = explain("gmark");
    assert!(out.contains("serves rimz-lsp, rimz-watch\n"), "{out}");
    assert!(
        tool_load(&out, "lsp")
            .starts_with("default; the mcps entry `rimz-lsp:always` is not applied:"),
        "{}",
        tool_load(&out, "lsp")
    );
    assert!(
        tool_load(&out, "watch")
            .starts_with("default; the mcps entry `rimz-watch:deferred` is not applied:"),
        "{}",
        tool_load(&out, "watch")
    );
    assert_eq!(tool_load(&out, "guide"), "default", "{out}");
    let grok_served = |tool: &str, capability: &str| {
        out.lines()
            .skip_while(|line| *line != format!("## {tool}"))
            .nth(1)
            .is_some_and(|line| line.ends_with(&format!(" · {capability} · load default")))
    };
    assert!(grok_served("lsp", "rimz-lsp"), "{out}");
    assert!(grok_served("watch", "rimz-watch"), "{out}");
    assert!(grok_served("guide", "-"), "{out}");
    assert!(!out.contains("\nProvider arguments\n"), "{out}");

    // A profile that allows no subagents is served no subagent tool and offered no skill, and
    // keeps the agent and team tools, which start no child of it.
    let out = explain("cmute");
    assert!(
        out.contains(
            "serves rimz-lsp, rimz-shell, rimz-watch, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes\n"
        ),
        "{out}"
    );
    assert!(!out.contains("rimz-subagents"), "{out}");
    let out = explain_with("cmute", None);
    let callable = out
        .lines()
        .find(|line| line.starts_with("  callable: "))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(!callable.contains("rimz-subagents"), "{out}");

    std::fs::write(&config, "[agents]\nrimz-mcp-server = false\n").unwrap();
    let out = explain("cmark");
    let off = "is not applied: RimZ's MCP server is off for this launch";
    assert!(
        out.contains(&format!(
            "off: [agents] rimz-mcp-server = false; the mcps entry `rimz:deferred` {off}; the \
             mcps entry `rimz-lsp:always` {off}\n"
        )),
        "{out}"
    );
    assert!(!out.contains("CAPABILITY"), "{out}");
    assert!(!out.contains("Hidden skills"), "{out}");
    assert!(
        !out.contains("## lsp") && !out.contains("Server instructions"),
        "{out}"
    );
}

/// On Antigravity `explain --mcps` reads the planned agent file for the user's servers (the
/// ones `inheritMcp: false` keeps, and the file's two MCP lines) and the launch env for RimZ's
/// plugin server; a launch that writes no file still serves and limits nothing.
#[test]
fn explain_mcps_reads_the_antigravity_agent_file() {
    let explain = |env: &Env, target: &str, extra: &[&str]| {
        let plugin = env.home_root.join(".gemini/config/plugins/rimz");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("plugin.json"),
            r#"{"name":"rimz","author":"RimZ"}"#,
        )
        .unwrap();
        let bin = crate::common::write_failing_agent_shim(env, "agy", 0);
        let shell = crate::common::write_fake_login_shell(env, "mcps-explain-sh", &[]);
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = env
            .rimz()
            .args(["agents", "explain", target, "--mcps"])
            .args(extra)
            .env("SHELL", shell)
            .env("PATH", path)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(!stderr.contains(" entry `"), "{stderr}");
        String::from_utf8(output.stdout).unwrap()
    };
    let env = Env::new();
    for (name, mcps) in [
        ("glimit", "\nmcps: [rimz-lsp:always, github:always, notion]"),
        ("gopen", ""),
    ] {
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: {name} profile\nharness: antigravity\ntools: [Bash]{mcps}"),
            "",
        );
    }

    let out = explain(&env, "glimit", &[]);
    assert!(out.contains("serves rimz-lsp as `rimz_tools`\n"), "{out}");
    assert!(
        out.contains("\nLaunch environment\n  RIMZ_MCP_SERVE=rimz-lsp:always\n  RIMZ_MCP_CWD="),
        "{out}"
    );
    assert!(
        out.contains("only github, notion (inheritMcp: false); the mcps entry `github:always` is not applied: Antigravity takes a load mode only for RimZ's capabilities\n"),
        "{out}"
    );
    assert_eq!(tool_load(&out, "lsp"), "always", "{out}");
    assert!(!out.contains("\nNot applied\n"), "{out}");
    assert!(out.contains("\n  inheritMcp: false\n"), "{out}");
    assert!(
        out.contains(r#"{"name": "github"}, {"name": "notion"}]"#),
        "{out}"
    );

    let out = explain(&env, "gopen", &[]);
    assert!(
        out.contains(
            "serves rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes as `rimz_tools`\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("every server the account and project configure"),
        "{out}"
    );
    assert!(!out.contains("inheritMcp"), "{out}");

    // A launch that writes no agent file serves the same tools from the plugin's server.
    let bare = Env::new();
    let out = explain(&bare, "antigravity", &[]);
    assert!(
        out.contains(
            "serves rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, rimz-notes as `rimz_tools`\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("every server the account and project configure"),
        "{out}"
    );
    assert!(!out.contains("inheritMcp"), "{out}");

    // A raw `allowedMcpServers` setting is Claude's, never an Antigravity limit.
    let out = explain(
        &env,
        "gopen",
        &["--", "--settings", r#"{"allowedMcpServers":[]}"#],
    );
    assert!(
        out.contains("every server the account and project configure")
            && !out.contains("only none"),
        "{out}"
    );

    // A resumed conversation keeps the user servers it started with, whatever its profile lists
    // now; RimZ's tools follow the profile, since the launch env names them on every launch.
    env.record(&env.project_root);
    let transcript = env.home_root.join("planner.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    let launch = rimz::agents::LaunchParams {
        profile: Some("glimit".to_owned()),
        ..Default::default()
    };
    crate::common::wait::register_seat(&env, "antigravity", launch, "terminal_1", &transcript);
    let out = explain(&env, "@planner", &[]);
    let kept = "kept from the conversation's start: a resume writes no agent file";
    assert_eq!(out.matches(kept).count(), 1, "{out}");
    assert!(!out.contains("is not applied"), "{out}");
    assert!(out.contains("serves rimz-lsp as `rimz_tools`\n"), "{out}");
    assert_eq!(tool_load(&out, "lsp"), "always", "{out}");

    // A resume that serves nothing reports why, as a fresh launch does: the plugin's server
    // follows the launch env, not the conversation's start.
    let none = Env::new();
    crate::common::write_definition(
        &none,
        "agents",
        "gnone",
        "description: gnone profile\nharness: antigravity\ntools: [Bash]\nmcps: []",
        "",
    );
    none.record(&none.project_root);
    let transcript = none.home_root.join("planner.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    let launch = rimz::agents::LaunchParams {
        profile: Some("gnone".to_owned()),
        ..Default::default()
    };
    crate::common::wait::register_seat(&none, "antigravity", launch, "terminal_1", &transcript);
    let out = explain(&none, "@planner", &[]);
    assert!(
        out.contains("not handed over: the mcps list names no RimZ capability\n"),
        "{out}"
    );
    assert_eq!(out.matches(kept).count(), 1, "{out}");
}

/// A profile's own Codex overrides sit in the argv beside RimZ's, and
/// `explain --mcps` reads what Codex applies: the last `omit_tools_from` for
/// `rimz`, in either `-c` or `--config=` spelling, only the entries a
/// `mcp_servers=` table switches off, and the `rimz` server off when an override
/// sets its `enabled` to false, the dotted key or the table.
#[test]
fn explain_mcps_reads_a_profiles_own_codex_overrides_as_codex_applies_them() {
    let env = Env::new();
    crate::common::write_definition(
        &env,
        "agents",
        "codex",
        "description: Codex base\ntools: [Read]",
        "Codex base.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "xlast",
        "description: xlast\nharness: codex\nmcps: ['*', 'rimz:always']",
        "",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "xplain",
        "description: xplain\nharness: codex\nmcps: ['*']",
        "",
    );
    let granted = env.rimz().args(["trust", "grant"]).output().unwrap();
    assert!(
        granted.status.success(),
        "{}",
        String::from_utf8_lossy(&granted.stderr)
    );
    let explain = |profile: &str, passthrough: &[&str]| {
        let bin = crate::common::write_failing_agent_shim(&env, "codex", 0);
        let shell = crate::common::write_fake_login_shell(&env, "mcps-overrides-sh", &[]);
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = env
            .rimz()
            .args(["agents", "explain", profile, "--mcps", "--"])
            .args(passthrough)
            .env("SHELL", shell)
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let out = explain("xlast", &["-c", "mcp_servers.rimz.omit_tools_from=[]"]);
    let user = out
        .find("mcp_servers.rimz.omit_tools_from=[]")
        .unwrap_or_else(|| panic!("{out}"));
    let rimz = out
        .find(r#"mcp_servers.rimz.omit_tools_from=["deferred"]"#)
        .unwrap_or_else(|| panic!("{out}"));
    assert!(user < rimz, "RimZ's override follows the profile's: {out}");
    assert_eq!(tool_load(&out, "lsp"), "always", "{out}");
    assert_eq!(tool_load(&out, "guide"), "always", "{out}");

    let out = explain(
        "xplain",
        &[r#"--config=mcp_servers.rimz.omit_tools_from=["deferred"]"#],
    );
    assert_eq!(tool_load(&out, "lsp"), "always", "{out}");
    assert!(
        out.contains(r#"--config mcp_servers.rimz.omit_tools_from=["deferred"]"#),
        "{out}"
    );

    let out = explain(
        "xplain",
        &[
            "-c",
            r#"mcp_servers={notion={enabled=false},github={command="gh"}}"#,
        ],
    );
    assert!(out.contains("switched off: notion\n"), "{out}");

    for (passthrough, switch) in [
        (
            &["-c", "mcp_servers.rimz.enabled=false"][..],
            "-c mcp_servers.rimz.enabled=false",
        ),
        (
            &["-c", "mcp_servers={rimz={enabled=false}}"][..],
            "-c mcp_servers={rimz={enabled=false}}",
        ),
    ] {
        let out = explain("xplain", passthrough);
        assert!(
            out.contains(&format!("rimz:         off: {switch}\n")),
            "{out}"
        );
        assert!(!out.contains("CAPABILITY"), "{out}");
        assert!(
            !out.contains("## lsp") && !out.contains("Server instructions"),
            "{out}"
        );
        assert!(out.contains("mcp_servers.rimz.command="), "{out}");
        assert!(!out.contains("Hidden skills"), "{out}");
        let json = env
            .rimz()
            .args(["agents", "explain", "xplain", "--json", "--"])
            .args(passthrough)
            .env(
                "SHELL",
                crate::common::write_fake_login_shell(&env, "mcps-overrides-json-sh", &[]),
            )
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    crate::common::write_failing_agent_shim(&env, "codex", 0).display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&json.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&json.stderr)));
        assert_eq!(
            report["skills"]["hidden"],
            serde_json::json!([]),
            "{switch}"
        );
    }
}

/// Codex hands the server only the variables its entry's `env_vars` names, so
/// the same calls pass under an environment cleared to the names a Codex
/// launch's rendered entry lists.
#[test]
fn a_call_under_the_codex_entrys_env_vars_resolves_the_same_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let output = crate::common::wait::agent_wait(&env)
        .args(["agents", "explain", "codex", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let argv: Vec<&str> = report["provider_argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    let listed = argv
        .iter()
        .find_map(|arg| arg.strip_prefix("mcp_servers.rimz.env_vars="))
        .unwrap_or_else(|| panic!("no env_vars entry in {argv:?}"));
    let names: Vec<String> =
        toml::from_str::<toml::Table>(&format!("names = {listed}")).unwrap()["names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect();

    let mut command = crate::common::wait::agent_wait(&env);
    command.args(["mcp", "serve"]);
    let mut spawned: std::collections::BTreeMap<_, _> = std::env::vars_os().collect();
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => spawned.insert(key.to_owned(), value.to_owned()),
            None => spawned.remove(key),
        };
    }
    let kept: Vec<_> = spawned
        .into_iter()
        .filter(|(key, _)| names.iter().any(|name| key == name.as_str()))
        .collect();
    command.env_clear().envs(kept);
    let mut server = McpServer::spawn(command);
    server.initialize();
    let (start, is_error) =
        server.answer(1, "watch", json!({"when": "pr=merged", "label": "cleared"}));
    assert!(!is_error, "{start}");
    let (listed, is_error) = server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert!(listed.to_string().contains("cleared"), "{listed}");
    let (added, is_error) = server.answer(
        3,
        "notes",
        json!({"kind": "diary", "title": "Day", "body": "text\n"}),
    );
    assert!(!is_error, "{added}");
    let note = std::fs::read_to_string(added["path"].as_str().unwrap()).expect("read note");
    assert!(note.contains("author: \"planner\"\n"), "{note}");
}

/// `--parent-env` under a shell that stays the server's parent, as Codex
/// does: the shell holds the fixture's environment, while the server starts
/// from `env -i` with only `own` set.
#[cfg(unix)]
fn serve_under_parent(env: &Env, own: &[(&str, &std::path::Path)]) -> McpServer {
    let rimz = env.rimz();
    let mut shell = Command::new("/bin/sh");
    for (key, value) in rimz.get_envs() {
        match value {
            Some(value) => shell.env(key, value),
            None => shell.env_remove(key),
        };
    }
    // A server without a home falls back under `TMPDIR`: keep it in the fixture.
    let tmp = env.home_root.join("own-tmp");
    let own: Vec<String> = [("TMPDIR", tmp.as_path())]
        .iter()
        .chain(own)
        .map(|(key, value)| format!("{key}={}", value.display()))
        .collect();
    // The trailing `exit` keeps the shell from exec'ing into `env`.
    shell
        .arg("-c")
        .arg(r#"env -i XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" "$@"; exit $?"#)
        .arg("sh")
        .args(own)
        .arg(rimz.get_program())
        .args(["mcp", "serve", "--parent-env"]);
    McpServer::spawn(shell)
}

#[cfg(unix)]
fn note_home(server: &mut McpServer, id: i64) -> String {
    let (added, is_error) = server.answer(
        id,
        "notes",
        json!({"kind": "diary", "title": format!("Day {id}"), "body": "text\n"}),
    );
    assert!(!is_error, "{added}");
    added["path"].as_str().expect("the note's path").to_owned()
}

/// A call sees what only the parent's environment holds (the fixture's
/// `RIMZ_HOME`), while a name the server's own environment holds keeps the
/// server's value.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn parent_env_fills_the_names_the_servers_own_environment_lacks() {
    let env = Env::new();
    let mut server = serve_under_parent(&env, &[]);
    server.initialize();
    let path = note_home(&mut server, 1);
    assert!(
        path.starts_with(&env.rimz_home().display().to_string()),
        "{path}"
    );
    drop(server);

    let own_home = env.home_root.join("own-rimz-home");
    let mut server = serve_under_parent(&env, &[("RIMZ_HOME", &own_home)]);
    server.initialize();
    let path = note_home(&mut server, 1);
    assert!(path.starts_with(&own_home.display().to_string()), "{path}");
}

/// A server started, as Codex starts it, without the fixture's `RIMZ_HOME`
/// or `HOME` reads its wording from the home its parent names, as its
/// calls resolve it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn parent_env_names_the_home_the_wording_is_read_from() {
    let env = Env::new();
    let mcps = env.rimz_home().join("mcps/rimz-watch");
    std::fs::create_dir_all(&mcps).unwrap();
    std::fs::write(
        mcps.join("watch.md"),
        "Wait outside your turn, from the parent's home.\n",
    )
    .unwrap();
    let mut server = serve_under_parent(&env, &[]);
    server.initialize();
    let listing = server.request(1, "tools/list", json!({}));
    let described = listing["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "watch")
        .map(|tool| tool["description"].clone());
    assert_eq!(
        described,
        Some(json!("Wait outside your turn, from the parent's home."))
    );
    let path = note_home(&mut server, 2);
    assert!(
        path.starts_with(&env.rimz_home().display().to_string()),
        "{path}"
    );
}

/// The watcher a wait detached outlives the provider ending the server's
/// whole process group.
#[cfg(unix)]
#[test]
fn a_wait_armed_through_the_server_fires_after_its_group_is_terminated() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (text, is_error) = server.call(1, "shell", json!({"command": "sleep 1; printf fired"}));
    assert!(!is_error, "{text}");
    nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(server.pid() as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    assert_eq!(server.wait_exit().code(), Some(0));

    let deadline = Instant::now() + REPLY_DEADLINE;
    let record = loop {
        let records = crate::common::wait::read_loop_run_records(&env);
        if let Some(record) = records.into_iter().next() {
            break record;
        }
        assert!(Instant::now() < deadline, "the wait never fired");
        std::thread::sleep(Duration::from_millis(50));
    };
    let check = record.check.expect("a watch record");
    assert_eq!(check.code, Some(0));
    assert_eq!(
        std::fs::read_to_string(check.output_path.expect("output file")).unwrap(),
        "fired"
    );
}

/// A git checkout under the fixture holding a FIFO, `held.md`, that blocks a
/// reader until `HeldFifo::release`.
#[cfg(target_os = "linux")]
fn checkout_with_fifo(env: &Env, name: &str) -> std::path::PathBuf {
    let dir = env.home_root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    nix::unistd::mkfifo(&dir.join("held.md"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    dir
}

/// The write end of a checkout's FIFO, opened once a reader blocks in it.
#[cfg(target_os = "linux")]
struct HeldFifo(std::fs::File);

#[cfg(target_os = "linux")]
impl HeldFifo {
    /// Open the FIFO's write end as soon as a reader holds its read end, which
    /// leaves that reader blocked until `release`.
    fn when_read(checkout: &std::path::Path) -> Self {
        use std::os::unix::fs::OpenOptionsExt;
        let deadline = Instant::now() + REPLY_DEADLINE;
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(nix::libc::O_NONBLOCK)
                .open(checkout.join("held.md"))
            {
                Ok(file) => return Self(file),
                Err(err) if err.raw_os_error() == Some(nix::libc::ENXIO) => {
                    assert!(Instant::now() < deadline, "no call read the FIFO");
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(err) => panic!("open the FIFO: {err}"),
            }
        }
    }

    fn release(mut self, text: &str) {
        self.0.write_all(text.as_bytes()).unwrap();
    }
}

/// Every child process of `pid`, from each of its threads.
#[cfg(target_os = "linux")]
fn children(pid: u32) -> Vec<String> {
    std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|task| std::fs::read_to_string(task.path().join("children")).ok())
        .flat_map(|children| {
            children
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Two overlapping calls with their own `cwd` each act on their own checkout,
/// a later call answers while an earlier one still runs, and neither starts a
/// process: the first blocks reading a FIFO in its checkout while the second
/// checks a note in another.
#[cfg(target_os = "linux")]
#[test]
fn overlapping_calls_act_on_their_own_checkouts_inside_the_server() {
    let env = Env::new();
    let first = checkout_with_fifo(&env, "first-5b1e");
    let second = env.home_root.join("second-5b1e");
    std::fs::create_dir_all(&second).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&second)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(second.join("free.md"), "see `src/gone.rs::Gone`\n").unwrap();
    let mut server = serve(&env, &[]);
    server.initialize();
    server.start_call(
        1,
        "notes",
        json!({"kind": "fifo", "title": "held", "file": first.join("held.md")}),
    );
    let held = HeldFifo::when_read(&first);
    let (added, is_error) = server.answer(
        2,
        "notes",
        json!({"kind": "fifo", "title": "free", "file": second.join("free.md")}),
    );
    assert!(!is_error, "{added}");
    let free_note = std::fs::read_to_string(added["path"].as_str().unwrap()).unwrap();
    assert!(free_note.contains("see `src/gone.rs::Gone`"), "{free_note}");
    assert!(server.unclaimed.is_empty(), "{:?}", server.unclaimed);
    assert_eq!(children(server.pid()), Vec::<String>::new());

    held.release("see `src/held.rs::Held`\n");
    let (added, is_error) = tool_answer("notes", &server.reply(&json!(1)));
    assert!(!is_error, "{added}");
    let held_note = std::fs::read_to_string(added["path"].as_str().unwrap()).unwrap();
    assert!(held_note.contains("see `src/held.rs::Held`"), "{held_note}");
}

/// A cancelled call gets no reply, even once its work ends, and the server
/// keeps answering.
#[cfg(target_os = "linux")]
#[test]
fn a_cancelled_call_gets_no_reply_and_the_server_keeps_answering() {
    let env = Env::new();
    let checkout = checkout_with_fifo(&env, "cancelled-5b1e");
    let mut server = serve(&env, &[]);
    server.initialize();
    server.start_call(
        1,
        "notes",
        json!({"kind": "fifo", "title": "cancelled", "file": checkout.join("held.md")}),
    );
    let held = HeldFifo::when_read(&checkout);
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 1, "reason": "test"},
    }));
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));
    held.release("no anchors\n");
    server.assert_silent_for(Duration::from_secs(2));
    assert_eq!(server.request(3, "ping", json!({}))["result"], json!({}));
    let (status, lines) = server.close();
    assert_eq!(status.code(), Some(0));
    assert!(
        lines.iter().all(|line| !line.contains("\"id\":1,")),
        "a cancelled call is not answered: {lines:?}"
    );
}

/// The hint of a wait, schedule, or team RimZ holds no record of.
const GONE: &str = "nothing of this name runs now: it ended, or never existed, and RimZ keeps no \
     record that tells which";

/// Seed a live script run in the fixture's room, one watch step open, started by the agent whose
/// launch is `starter`, with `extra` merged into its record; returns its id.
fn seed_started_run(env: &Env, starter: &str, extra: Value) -> String {
    let state = env.state_path_for(&env.project_root);
    let now = jiff::Timestamp::now();
    let id = rimz::ids::WorkflowRunId::new();
    let mut record = json!({
        "version": rimz::store::workflow_run::VERSION, "id": id, "origin": {"name": "review"},
        "checkout": env.project_root, "engine": 1,
        "bounds": {"launches": 50, "steps": 10000, "parallel": 8}, "launches": 0, "files": 1,
        "log": {"generation": 1, "length": 0, "lines": 0}, "journal": 0,
        "open": {"1": {"number": 1, "block": "watch", "object": {"when": "pr=merged"},
            "digest": "d", "summary": "pr=merged", "opened": now, "attempt": 1,
            "work": {"kind": "watch"}}},
        "created_at": now, "report": true,
        "starter": {"by": "agent", "kind": "claude", "launch": starter},
    });
    if let (Some(record), Value::Object(extra)) = (record.as_object_mut(), extra) {
        record.extend(extra);
    }
    let paths = state.workflow_run(&id);
    std::fs::create_dir_all(&paths.home).unwrap();
    rimz::disk::atomic::write_temp_then_rename(&paths.record, &record).unwrap();
    id.to_string()
}

/// The record of run `id` and whether it ended.
fn run_record(env: &Env, id: &str) -> (Value, bool) {
    let paths = env
        .state_path_for(&env.project_root)
        .workflow_run(&id.parse().unwrap());
    let record: Value = serde_json::from_slice(&std::fs::read(&paths.record).unwrap()).unwrap();
    let ended = !record["ended"].is_null();
    (record, ended)
}

/// A wait the agent armed is a row of `tasks` by its id; `join` answers that its outcome
/// comes by message, `stop` ends it, and a second stop answers `ended` as a value. An id
/// of another shape, or of nothing RimZ holds, is refused with its fix.
#[test]
fn tasks_join_and_stop_act_on_a_wait_by_its_id() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (start, is_error) = server.answer(
        1,
        "watch",
        json!({"when": "pr=merged", "label": "nightly check"}),
    );
    assert!(!is_error, "{start}");
    let id = start["id"].as_str().unwrap().to_owned();
    let (listed, is_error) = server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    let [row] = listed["tasks"].as_array().unwrap().as_slice() else {
        panic!("one task: {listed}");
    };
    assert_eq!(
        (
            &row["id"],
            &row["kind"],
            &row["status"],
            &row["on_your_stop"],
            &row["about"]
        ),
        (
            &json!(id),
            &json!("watch"),
            &json!("running"),
            &json!("holds"),
            &json!("nightly check")
        ),
        "{listed}"
    );

    let (joined, is_error) = server.answer(4, "join", json!({"ids": [id]}));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({
            "id": id,
            "status": "running",
            "report": "its outcome comes to you as a message; join does not wait for it",
        })
    );
    let (stopped, is_error) = server.answer(5, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped, json!({"id": id, "status": "stopped"}));
    let (listed, _) = server.answer(6, "tasks", json!({}));
    assert_eq!(listed, json!({"tasks": []}), "the stopped wait is gone");
    let (again, is_error) = server.answer(7, "stop", json!({"id": id}));
    assert!(!is_error, "{again}");
    assert_eq!(again, json!({"id": id, "status": "ended", "hint": GONE}));
    let (joined, _) = server.answer(8, "join", json!({"ids": [id]}));
    assert_eq!(
        join_one(joined),
        json!({"id": id, "status": "ended", "hint": GONE})
    );

    let (failure, is_error) = server.answer(9, "stop", json!({"id": "toolu_01ABC"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({
            "error": "`toolu_01ABC` is no RimZ task or ask id",
            "hint": "an id is a kind (subagent, agent, team, workflow, schedule, shell, watch, \
                     or ask), a colon, and a name, as `tasks` or `ask` gives it; end a task or \
                     subagent your provider started with your provider's own tool",
        })
    );
    let (failure, is_error) = server.answer(11, "stop", json!({"id": "watch:../x"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({
            "error": "invalid watch name `../x`: schedule name `../x` must be non-empty and use \
                      only letters, digits, `-`, or `_`",
            "hint": "`tasks` lists what you started, by id",
        }),
        "an invalid name is refused, not read as gone"
    );
    let (failure, is_error) = server.answer(10, "join", json!({"ids": ["subagent:nobody"]}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({
            "error": "no subagent named `nobody`",
            "hint": "`tasks` lists what you started, by id; reporting starts message you when they \
                     finish, so you can keep working or end your turn instead of calling `join`",
        })
    );
}

/// `join` on a shell claims its outcome: it blocks until the command exits and answers the exit,
/// the output file and its size, and no message brings the outcome a second time.
#[test]
fn join_on_a_shell_answers_its_outcome_and_no_message_comes() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let release = env.home_root.join("release-join");
    let command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; printf joined-marker; exit 3",
        release.display()
    );
    let (start, is_error) = server.answer(1, "shell", json!({"command": command}));
    assert!(!is_error, "{start}");
    let id = start["id"].as_str().unwrap().to_owned();
    let name = id.strip_prefix("shell:").unwrap().to_owned();
    server.start_call(2, "join", json!({"ids": [id], "timeout": "60s"}));
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(&env).0[&name]
        .wait_meta
        .as_ref()
        .and_then(|meta| meta.joined_until)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "the join never claimed the shell"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    std::fs::write(&release, "").unwrap();
    let (joined, is_error) = tool_answer("join", &server.reply(&json!(2)));
    assert!(!is_error, "{joined}");
    let joined = join_one(joined);
    let output = joined["result"].as_str().expect("the output file");
    assert_eq!(std::fs::read_to_string(output).unwrap(), "joined-marker");
    let detail = joined["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("exit 3 after ") && detail.ends_with(" · <1k tokens, 1 line"),
        "{joined}"
    );
    assert_eq!(
        joined,
        json!({"id": id, "status": "done", "result": output, "detail": detail}),
        "{joined}"
    );
    assert!(
        !crate::common::wait::wait_instances(&env)
            .0
            .contains_key(&name)
    );
    let (mut messages, history) = env.store().list_messages_and_history().unwrap();
    messages.extend(history);
    assert!(messages.is_empty(), "the outcome came twice: {messages:?}");
    let (again, _) = server.answer(3, "join", json!({"ids": [id]}));
    assert_eq!(
        join_one(again),
        joined,
        "a shell that has exited answers its outcome again"
    );
    let unknown = "shell:shell-never-armed";
    let (never, _) = server.answer(4, "join", json!({"ids": [unknown]}));
    assert_eq!(
        join_one(never),
        json!({"id": unknown, "status": "ended", "hint": GONE})
    );
}

/// The two pids a command writes to `pids` (space separated), once the file names both: its
/// redirect creates the file empty before the write.
#[cfg(target_os = "linux")]
fn written_pids(pids: &std::path::Path) -> Vec<String> {
    let deadline = Instant::now() + REPLY_DEADLINE;
    loop {
        let written: Vec<String> = std::fs::read_to_string(pids)
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if written.len() == 2 {
            return written;
        }
        assert!(
            Instant::now() < deadline,
            "the command never wrote its pids to {}",
            pids.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Every process in `pids` is gone or a zombie within the reply deadline.
#[cfg(target_os = "linux")]
fn assert_processes_gone(pids: &[String]) {
    let deadline = Instant::now() + REPLY_DEADLINE;
    for pid in pids {
        let stat = format!("/proc/{pid}/stat");
        let running = || {
            std::fs::read_to_string(&stat).is_ok_and(|stat| {
                !stat
                    .rsplit_once(") ")
                    .is_some_and(|(_, rest)| rest.starts_with('Z'))
            })
        };
        while running() {
            assert!(
                Instant::now() < deadline,
                "process {pid} outlived its shell"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

/// Wait until wait row `name` is gone from the room's instances.
fn wait_for_row_gone(env: &Env, name: &str) {
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(env)
        .0
        .contains_key(name)
    {
        assert!(Instant::now() < deadline, "wait {name} kept its row");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Every message the room holds, pending or settled.
fn all_messages(env: &Env) -> Vec<rimz::store::message::MessageRecord> {
    let (mut messages, history) = env.store().list_messages_and_history().unwrap();
    messages.extend(history);
    messages
}

/// A shell given `timeout` is killed once it passes, with every process of its command, its
/// background children included: its wake reads timed out, unless `on: success` holds the wake
/// back, and `join` answers that verdict afterward.
#[cfg(target_os = "linux")]
#[test]
fn a_shell_past_its_timeout_is_killed_whole_and_reads_timed_out() {
    for on in [None, Some("success")] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        crate::common::wait::register_calling_agent(&env);
        let before_kill = crate::common::DeliveryRendezvous::new(&env, "before-kill");
        let mut serve = crate::common::wait::agent_wait(&env);
        serve
            .args(["mcp", "serve"])
            .env("RIMZ_TEST_CHECK_BEFORE_TIMEOUT_KILL", &before_kill.path);
        let mut server = McpServer::spawn(serve);
        server.initialize();
        let pids = env.home_root.join("timed-out.pids");
        let command = format!(
            "sleep 300 & printf '%s %s' $$ $! > {}; wait",
            pids.display()
        );
        let mut arguments = json!({"command": command, "timeout": "1s"});
        if let Some(on) = on {
            arguments["on"] = json!(on);
        }
        let (start, is_error) = server.answer(1, "shell", arguments);
        assert!(!is_error, "{start}");
        let id = start["id"].as_str().unwrap().to_owned();
        let name = id.strip_prefix("shell:").unwrap().to_owned();
        let mut held = before_kill
            .arrive_timeout(REPLY_DEADLINE)
            .expect("the timeout never came");
        let written = written_pids(&pids);
        held.write_all(&[0]).unwrap();
        wait_for_row_gone(&env, &name);
        assert_processes_gone(&written);
        // The fire consumes the row before it appends the history `join` answers from.
        let deadline = Instant::now() + REPLY_DEADLINE;
        let joined = loop {
            let (joined, is_error) = server.answer(2, "join", json!({"ids": [id]}));
            assert!(!is_error, "{joined}");
            let joined = join_one(joined);
            if joined["status"] != json!("ended") || Instant::now() >= deadline {
                break joined;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(joined["status"], json!("done"), "{joined}");
        let messages = all_messages(&env);
        let detail = joined["detail"].as_str().unwrap();
        assert!(detail.starts_with("timed out after "), "{joined}");
        if on.is_some() {
            assert!(messages.is_empty(), "on: success sent a wake: {messages:?}");
            continue;
        }
        let [wake] = messages.as_slice() else {
            panic!("one wake: {messages:?}");
        };
        let verdict = wake.text.lines().nth(1).unwrap_or_default();
        assert!(
            verdict.starts_with("timed out after ") && verdict.ends_with(&format!(" [{name}]")),
            "{}",
            wake.text
        );
    }
}

/// `stop` on a shell with a timeout ends its command whole with no wake of its outcome.
#[cfg(target_os = "linux")]
#[test]
fn stop_works_on_a_shell_with_a_timeout() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let pids = env.home_root.join("stopped.pids");
    let command = format!(
        "sleep 300 & printf '%s %s' $$ $! > {}; wait",
        pids.display()
    );
    let (start, is_error) = server.answer(1, "shell", json!({"command": command, "timeout": "1h"}));
    assert!(!is_error, "{start}");
    let id = start["id"].as_str().unwrap().to_owned();
    let name = id.strip_prefix("shell:").unwrap().to_owned();
    let deadline = Instant::now() + REPLY_DEADLINE;
    while !pids.is_file()
        || std::fs::read_to_string(&pids)
            .unwrap_or_default()
            .is_empty()
    {
        assert!(Instant::now() < deadline, "command never wrote pids");
        std::thread::sleep(Duration::from_millis(50));
    }
    let written = written_pids(&pids);
    let (stopped, is_error) = server.answer(2, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped, json!({"id": id, "status": "stopped"}));
    wait_for_row_gone(&env, &name);
    assert_processes_gone(&written);
    assert!(all_messages(&env).is_empty(), "no wake after stop");
}

/// A watch given `timeout` that still reads unmet when it passes wakes its agent once, naming
/// the timeout, and its row is gone.
#[test]
fn a_watch_past_its_timeout_wakes_once_naming_it() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    crate::common::wait::publish_claude_5h(&env, 90);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (start, is_error) = server.answer(
        1,
        "watch",
        json!({"when": "window.5h.left >= 40", "timeout": "1s"}),
    );
    assert!(!is_error, "{start}");
    let name = start["id"]
        .as_str()
        .unwrap()
        .strip_prefix("watch:")
        .unwrap()
        .to_owned();
    let tick = || {
        let output = crate::common::wait::agent_wait(&env)
            .args(["loop", "tick"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    tick();
    std::thread::sleep(Duration::from_millis(1100));
    tick();
    wait_for_row_gone(&env, &name);
    tick();
    let messages = all_messages(&env);
    let [wake] = messages.as_slice() else {
        panic!("one wake: {messages:?}");
    };
    let lines: Vec<_> = wake.text.lines().collect();
    assert_eq!(lines[0], "waited on window.5h.left>=40", "{}", wake.text);
    assert!(
        lines[1].starts_with("timed out after ") && lines[1].ends_with(&format!(" [{name}]")),
        "{}",
        wake.text
    );
    assert_eq!(lines[2..], ["window.5h.left: 10"], "{}", wake.text);
}

/// `rimz shell --input --timeout` arms the shell the tool's `input` and `timeout` arm: its
/// command reads the input from `$RIMZ_WORKFLOW_DIR/context.json`, and the timeout kills it whole
/// and wakes the agent once. A value that is no JSON object, or a file that cannot be read, is
/// refused before anything arms.
#[cfg(target_os = "linux")]
#[test]
fn a_cli_shell_takes_input_and_a_timeout() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let listed = env.home_root.join("input-list.json");
    std::fs::write(&listed, "[1]").unwrap();
    let listed_refusal = format!(
        "--input `{}` is not a JSON object: invalid type: sequence, expected a map",
        listed.display()
    );
    for (input, error) in [
        (
            r#"{"pr": "#,
            "--input is not a JSON object: EOF while parsing",
        ),
        (listed.to_str().unwrap(), listed_refusal.as_str()),
        (
            "/nonexistent/input.json",
            "--input `/nonexistent/input.json` cannot be read: No such file or directory (os error 2)",
        ),
    ] {
        let refused = crate::common::wait::agent_wait(&env)
            .args(["shell", "--input", input, "--", "true"])
            .output()
            .unwrap();
        assert!(!refused.status.success(), "{refused:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains(error), "{stderr}");
    }
    let pids = env.home_root.join("cli-timed-out.pids");
    let seen = env.home_root.join("cli-context.json");
    let command = format!(
        "cat \"$RIMZ_WORKFLOW_DIR/context.json\" > {}; sleep 300 & printf '%s %s' $$ $! > {}; wait",
        seen.display(),
        pids.display()
    );
    let before_kill = crate::common::DeliveryRendezvous::new(&env, "before-kill");
    let armed = crate::common::wait::agent_wait(&env)
        .args([
            "shell",
            "--input",
            r#"{"pr": 1}"#,
            "--timeout",
            "1s",
            "--json",
            "--",
        ])
        .arg(&command)
        .env("RIMZ_TEST_CHECK_BEFORE_TIMEOUT_KILL", &before_kill.path)
        .output()
        .unwrap();
    assert!(armed.status.success(), "{armed:?}");
    let receipt: Value = serde_json::from_slice(&armed.stdout).expect("the receipt");
    let name = receipt["name"]
        .as_str()
        .expect("the shell's name")
        .to_owned();
    let mut held = before_kill
        .arrive_timeout(REPLY_DEADLINE)
        .expect("the timeout never came");
    let written = written_pids(&pids);
    held.write_all(&[0]).unwrap();
    wait_for_row_gone(&env, &name);
    assert_processes_gone(&written);
    let context: Value =
        serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).expect("context.json");
    assert_eq!(context, json!({"input": {"pr": 1}}));
    let messages = all_messages(&env);
    let [wake] = messages.as_slice() else {
        panic!("one wake: {messages:?}");
    };
    let verdict = wake.text.lines().nth(1).unwrap_or_default();
    assert!(verdict.starts_with("timed out after "), "{}", wake.text);
}

/// `rimz watch --timeout` arms the watch the tool's `timeout` arms: still unmet when it passes,
/// it wakes its agent once, naming the timeout.
#[test]
fn a_cli_watch_past_its_timeout_wakes_once_naming_it() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    crate::common::wait::publish_claude_5h(&env, 90);
    let armed = crate::common::wait::agent_wait(&env)
        .args(["watch", "--timeout", "1s", "--json", "window.5h.left >= 40"])
        .output()
        .unwrap();
    assert!(armed.status.success(), "{armed:?}");
    let receipt: Value = serde_json::from_slice(&armed.stdout).expect("the receipt");
    let name = receipt["name"]
        .as_str()
        .expect("the watch's name")
        .to_owned();
    let tick = || {
        let output = crate::common::wait::agent_wait(&env)
            .args(["loop", "tick"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    tick();
    std::thread::sleep(Duration::from_millis(1100));
    tick();
    wait_for_row_gone(&env, &name);
    tick();
    let messages = all_messages(&env);
    let [wake] = messages.as_slice() else {
        panic!("one wake: {messages:?}");
    };
    let lines: Vec<_> = wake.text.lines().collect();
    let timed_out = lines.get(1).copied().unwrap_or_default();
    assert!(
        timed_out.starts_with("timed out after ") && timed_out.ends_with(&format!(" [{name}]")),
        "{}",
        wake.text
    );
    assert_eq!(lines[2..], ["window.5h.left: 10"], "{}", wake.text);
}

/// A shell canceled while a join holds its claim ends that join at once as `ended`, saying it
/// was canceled, and `rimz loop logs` shows the cancel.
#[test]
fn a_join_on_a_shell_canceled_under_it_ends_at_once() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (start, is_error) = server.answer(1, "shell", json!({"command": "sleep 300"}));
    assert!(!is_error, "{start}");
    let id = start["id"].as_str().unwrap().to_owned();
    let name = id.strip_prefix("shell:").unwrap().to_owned();
    server.start_call(2, "join", json!({"ids": [id], "timeout": "50s"}));
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(&env).0[&name]
        .wait_meta
        .as_ref()
        .and_then(|meta| meta.joined_until)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "the join never claimed the shell"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let canceled_at = Instant::now();
    let (stopped, is_error) = server.answer(3, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    let (joined, is_error) = tool_answer("join", &server.reply(&json!(2)));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({"id": id, "status": "ended", "hint": "it was canceled before its command exited"}),
    );
    assert!(
        canceled_at.elapsed() < Duration::from_secs(30),
        "the join waited out its deadline: {:?}",
        canceled_at.elapsed()
    );
    let logs = crate::common::wait::wait_ok(&env, &["loop", "logs", &name]);
    assert!(logs.contains("canceled"), "{logs}");
}

/// A join by an owner the shell's outcome does not go to (here the parent of the child that
/// armed it) claims nothing: it answers the outcome from history and the child gets its message.
#[test]
fn a_join_on_a_childs_shell_answers_and_leaves_the_childs_message() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    crate::common::wait::register_agent(
        &env,
        "kid-session",
        "launch-kid",
        "kid",
        child_of_caller(),
    );
    let mut server = serve_as_agent(&env);
    server.initialize();
    let release = env.home_root.join("release-kid");
    let command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; exit 3",
        release.display()
    );
    let (start, is_error) = server.answer(1, "shell", json!({"command": command}));
    assert!(!is_error, "{start}");
    let id = start["id"].as_str().unwrap().to_owned();
    let name = id.strip_prefix("shell:").unwrap().to_owned();
    // The shell reads as the child's: its outcome goes to the child.
    crate::common::wait::rewrite_loop_instances(&env, |rows: &mut Value| {
        rows[&name]["wait"] = json!({"kind": "claude", "session": "launch-kid", "handle": "@kid"});
    });
    server.start_call(2, "join", json!({"ids": [id], "timeout": "60s"}));
    std::thread::sleep(Duration::from_millis(500));
    let claim = crate::common::wait::wait_instances(&env).0[&name]
        .wait_meta
        .as_ref()
        .and_then(|meta| meta.joined_until);
    std::fs::write(&release, "").unwrap();
    let (joined, is_error) = tool_answer("join", &server.reply(&json!(2)));
    assert!(!is_error, "{joined}");
    let joined = join_one(joined);
    assert_eq!(claim, None, "the parent's join claimed the child's shell");
    let detail = joined["detail"].as_str().unwrap_or_default();
    assert!(
        joined["status"] == "done" && joined.get("hint").is_none() && detail.starts_with("exit 3"),
        "{joined}"
    );
    let deadline = Instant::now() + REPLY_DEADLINE;
    let messages = loop {
        let (mut messages, history) = env.store().list_messages_and_history().unwrap();
        messages.extend(history);
        if !messages.is_empty() || Instant::now() >= deadline {
            break messages;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let recipients: Vec<_> = messages
        .iter()
        .map(|message| message.agent_id.as_str())
        .collect();
    assert_eq!(recipients, ["kid-session"], "{messages:?}");
}

/// A launched child whose run is terminal reads as `done` in `tasks` while its pane lingers,
/// and a child whose run is still active reads as `running` (R7).
#[test]
fn tasks_reads_a_lingering_terminal_subagent_as_done() {
    use rimz::agents::LaunchParams;
    use rimz::ids::{AgentKind, AgentSessionId};
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let claude = AgentKind::new_unchecked("claude");
    let child_params = LaunchParams {
        parent_agent_id: Some(AgentSessionId::from("launch-session")),
        parent_agent_kind: Some(claude.clone()),
        launch_depth: Some(1),
        ..LaunchParams::default()
    };
    crate::common::wait::register_agent(
        &env,
        "lingering-session",
        "launch-lingering",
        "lingering-kid",
        child_params.clone(),
    );
    crate::common::wait::register_agent(
        &env,
        "active-session",
        "launch-active",
        "active-kid",
        child_params,
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let paths = env.store().paths().clone();
    let mut done_run = RunRecord::new(
        workspace.workspace_id.clone(),
        claude.clone(),
        rimz::agents::PermissionMode::Auto,
        "done work".into(),
        env.project_root.clone(),
    );
    done_run.subagent = true;
    done_run.launch_id = Some(AgentSessionId::from("launch-lingering"));
    done_run.agent_id = Some(AgentSessionId::from("lingering-session"));
    done_run.agent_name = Some("lingering-kid".into());
    done_run.status = RunStatus::Completed;
    done_run.joined_at = Some(jiff::Timestamp::now());
    rimz::harness::run::create(&paths, &done_run).unwrap();

    let mut active_run = RunRecord::new(
        workspace.workspace_id,
        claude,
        rimz::agents::PermissionMode::Auto,
        "active work".into(),
        env.project_root.clone(),
    );
    active_run.subagent = true;
    active_run.launch_id = Some(AgentSessionId::from("launch-active"));
    active_run.agent_id = Some(AgentSessionId::from("active-session"));
    active_run.agent_name = Some("active-kid".into());
    active_run.status = RunStatus::Running;
    rimz::harness::run::create(&paths, &active_run).unwrap();

    let mut server = serve_as_agent(&env);
    server.initialize();
    let (listed, is_error) = server.answer(1, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    let rows = listed["tasks"].as_array().unwrap();
    let status_of = |id: &str| {
        rows.iter()
            .find(|row| row["id"].as_str() == Some(id))
            .and_then(|row| row["status"].as_str())
            .unwrap_or_else(|| panic!("missing {id} in {listed}"))
    };
    assert_eq!(status_of("subagent:lingering-kid"), "done", "{listed}");
    assert_eq!(status_of("subagent:active-kid"), "running", "{listed}");
}

/// A wait the caller armed for itself is its to stop; a subscription that wakes the caller but
/// that its team armed is not, and stays booked.
#[test]
fn stop_refuses_a_subscription_another_armed_for_the_caller() {
    use crate::common::wait::{rewrite_loop_instances, seed_signal_wait, wait_instances};

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    seed_signal_wait(&env, "own-ping", "own-ping", false);
    seed_signal_wait(&env, "team-ping", "team-ping", false);
    rewrite_loop_instances(&env, |tasks: &mut rimz::config::Tasks| {
        tasks.0.get_mut("team-ping").unwrap().team = Some("forge#root".parse().unwrap());
        // A row on a signal is a team binding's, so the caller's own wait waits on a condition.
        let own = tasks.0.get_mut("own-ping").unwrap();
        own.team = None;
        own.signal = None;
        own.when = Some(vec!["ci=failed".into()]);
    });
    let mut server = serve_as_agent(&env);
    server.initialize();

    let (listed, is_error) = server.answer(3, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    let ids: Vec<&Value> = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["id"])
        .collect();
    assert_eq!(ids, [&json!("watch:own-ping")], "{listed}");
    let (failure, is_error) = server.answer(1, "stop", json!({"id": "watch:team-ping"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({
            "error": "watch:team-ping was started by another agent",
            "hint": "stop and join act on what you started, or what an agent you started \
                     started; `tasks` lists it",
        })
    );
    assert!(wait_instances(&env).0.contains_key("team-ping"));
    let (stopped, is_error) = server.answer(2, "stop", json!({"id": "watch:own-ping"}));
    assert!(!is_error, "{stopped}");
    assert_eq!(
        stopped,
        json!({"id": "watch:own-ping", "status": "stopped"})
    );
    assert!(!wait_instances(&env).0.contains_key("own-ping"));
}

/// Live children the caller launched stop through the tree stop of `rimz subagents stop` and
/// `rimz agents stop`, which cancels the subagent's run and ends each one's process, and a
/// second stop answers `ended`; a live agent another agent launched is refused and runs on.
#[test]
fn stop_ends_a_live_child_and_refuses_another_agents_live_one() {
    use rimz::store::run::RunStatus;

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut kid = live_seat(&env, "otter", 3, child_of_caller());
    let mut peer = live_seat(&env, "scout", 4, launched_by("launch-session"));
    let mut far = live_seat(&env, "rival", 5, launched_by("launch-other"));
    let run = seed_subagent_run(&env, "otter");
    let mut server = serve_live(&env, &[3, 4, 5]);
    server.initialize();

    let (listed, is_error) = server.answer(10, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    let ids = task_ids(&listed);
    for id in ["subagent:otter", "agent:scout"] {
        assert!(ids.contains(&id), "{id} is listed: {listed}");
    }
    assert!(!ids.contains(&"agent:rival"), "{listed}");
    for (seq, id, process) in [
        (1, "subagent:otter", &mut kid),
        (3, "agent:scout", &mut peer),
    ] {
        let (stopped, is_error) = server.answer(seq, "stop", json!({"id": id}));
        assert!(!is_error, "{stopped}");
        assert_eq!(stopped, json!({"id": id, "status": "stopped"}));
        assert!(
            process.try_wait().unwrap().is_some(),
            "{id}'s process is gone"
        );
        // The stop records a subagent's end itself; an agent's comes from its provider's
        // SessionEnd, which the stand-in process never sends.
        if id == "agent:scout" {
            end_session(&env, "scout-session");
        }
        let (again, is_error) = server.answer(seq + 1, "stop", json!({"id": id}));
        assert!(!is_error, "{again}");
        assert_eq!(again, json!({"id": id, "status": "ended"}));
    }
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &run)
            .unwrap()
            .status,
        RunStatus::Canceled
    );
    let (failure, is_error) = server.answer(5, "stop", json!({"id": "agent:rival"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({
            "error": "agent:rival was started by another agent",
            "hint": "stop and join act on what you started, or what an agent you started \
                     started; `tasks` lists it",
        })
    );
    assert!(
        far.try_wait().unwrap().is_none(),
        "the refused agent runs on"
    );
    far.kill().unwrap();
    far.wait().unwrap();
}

/// `join` of a live subagent answers `running` at a short deadline while its run goes, and
/// `done` with the run's last message once the run completes.
#[test]
fn join_answers_running_at_its_deadline_then_a_finished_subagents_result() {
    use rimz::store::run::RunStatus;

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut kid = live_seat(&env, "otter", 3, child_of_caller());
    let run = seed_subagent_run(&env, "otter");
    let mut server = serve_live(&env, &[3]);
    server.initialize();

    let (listed, is_error) = server.answer(10, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), ["subagent:otter"], "{listed}");
    let began = Instant::now();
    let (joined, is_error) = server.answer(
        1,
        "join",
        json!({"ids": ["subagent:otter"], "timeout": "1s"}),
    );
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({
            "id": "subagent:otter",
            "status": "running",
            "hint": "a message will reach you when it ends; you can keep working or end your turn instead of joining again",
        })
    );
    assert!(
        began.elapsed() >= Duration::from_secs(1),
        "{:?}",
        began.elapsed()
    );
    let paths = env.store().paths().clone();
    let mut record = rimz::harness::run::load(&paths, &run).unwrap();
    record.status = RunStatus::Completed;
    record.last_message = Some("all green".to_owned());
    rimz::harness::run::create(&paths, &record).unwrap();
    let (joined, is_error) = server.answer(
        2,
        "join",
        json!({"ids": ["subagent:otter"], "timeout": "10s"}),
    );
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({"id": "subagent:otter", "status": "done", "result": "all green"})
    );
    kid.kill().unwrap();
    kid.wait().unwrap();
}

/// A join cancelled once its subagent's run has settled leaves the run unclaimed, for the
/// digest to deliver; an answered join claims it.
#[test]
fn a_join_cancelled_as_its_run_settles_leaves_the_run_unclaimed() {
    use rimz::store::run::RunStatus;

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut kid = live_seat(&env, "otter", 3, child_of_caller());
    let run = seed_subagent_run(&env, "otter");
    let paths = env.store().paths().clone();
    let mut record = rimz::harness::run::load(&paths, &run).unwrap();
    record.status = RunStatus::Completed;
    record.last_message = Some("all green".to_owned());
    rimz::harness::run::create(&paths, &record).unwrap();
    let joined_at = || rimz::harness::run::load(&paths, &run).unwrap().joined_at;
    // A join claims a run only inside its caller's turn.
    session_event(
        &env,
        "provider-session",
        rimz::agents::LifecycleSignal::TurnStarted { turn_id: None },
        "UserPromptSubmit",
    );
    let gate = crate::common::DeliveryRendezvous::new(&env, "join-claim");
    let mut command = live_server(&env, &[3]);
    command.env("RIMZ_TEST_MCP_JOIN_CLAIM_GATE", &gate.path);
    let mut server = McpServer::spawn(command);
    server.initialize();

    let id = "subagent:otter";
    server.start_call(1, "join", json!({"ids": [id], "timeout": "10s"}));
    let mut held = gate.arrive();
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 1, "reason": "test"},
    }));
    // The reader handles lines in order, so the ping's reply shows it has taken the cancel.
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));
    held.write_all(&[0]).unwrap();
    let mut decided = gate.arrive();
    assert_eq!(joined_at(), None, "a cancelled join claims nothing");
    decided.write_all(&[0]).unwrap();

    server.start_call(3, "join", json!({"ids": [id], "timeout": "10s"}));
    gate.arrive().write_all(&[0]).unwrap();
    let mut decided = gate.arrive();
    assert!(joined_at().is_some(), "an answered join claims the run");
    decided.write_all(&[0]).unwrap();
    let (joined, is_error) = tool_answer("join", &server.reply(&json!(3)));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({"id": id, "status": "done", "result": "all green"})
    );
    let (_, lines) = server.close();
    assert!(
        lines.iter().all(|line| !line.contains("\"id\":1,")),
        "a cancelled join is not answered: {lines:?}"
    );
    kid.kill().unwrap();
    kid.wait().unwrap();
}

/// `stop` of a team the caller launched ends every seat, and a second stop finds no cohort.
#[test]
fn stop_ends_every_seat_of_a_team_the_caller_launched() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let seat = |role: &str| rimz::agents::LaunchParams {
        team: Some("forge".into()),
        role: Some(role.to_owned()),
        channel: Some("feature-team".to_owned()),
        ..launched_by("launch-session")
    };
    let mut seats = [
        live_seat(&env, "coder", 3, seat("coder")),
        live_seat(&env, "reviewer", 4, seat("reviewer")),
    ];
    let mut rival = live_seat(
        &env,
        "rival",
        5,
        rimz::agents::LaunchParams {
            team: Some("forge".into()),
            role: Some("coder".to_owned()),
            channel: Some("rival-team".to_owned()),
            ..launched_by("launch-other")
        },
    );
    let mut server = serve_live(&env, &[3, 4, 5]);
    server.initialize();

    let id = "team:forge#feature-team";
    let (listed, is_error) = server.answer(10, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), [id], "{listed}");
    let (joined, is_error) = server.answer(11, "join", json!({"ids": [id], "timeout": "1s"}));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({
            "id": id,
            "status": "running",
            "hint": "no message is guaranteed to reach you when it ends; check `tasks` or `join` again later",
        })
    );
    let board = env.project_root.join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "# Work\nStage: Done\n\n## Result\nshipped\n").unwrap();
    let (joined, is_error) = server.answer(12, "join", json!({"ids": [id], "timeout": "10s"}));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({"id": id, "status": "done", "result": "shipped"})
    );
    let (failure, is_error) = server.answer(13, "stop", json!({"id": "team:forge#rival-team"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({
            "error": "team:forge#rival-team was started by another agent",
            "hint": "stop and join act on what you started, or what an agent you started \
                     started; `tasks` lists it",
        })
    );
    assert!(
        rival.try_wait().unwrap().is_none(),
        "the refused team runs on"
    );
    rival.kill().unwrap();
    rival.wait().unwrap();

    let (stopped, is_error) = server.answer(1, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped, json!({"id": id, "status": "stopped"}));
    for seat in &mut seats {
        assert!(
            seat.try_wait().unwrap().is_some(),
            "every seat's process is gone"
        );
    }
    let (again, is_error) = server.answer(2, "stop", json!({"id": id}));
    assert!(!is_error, "{again}");
    assert_eq!(again, json!({"id": id, "status": "ended", "hint": GONE}));
}

/// An agent and a subagent the caller launched that have ended stop as `ended`, a value;
/// one another agent launched is refused, and left as it was.
#[test]
fn stop_answers_an_ended_child_as_a_value_and_refuses_another_agents() {
    use rimz::agents::{AgentLifecycleObservation, LaunchParams, LaunchedBy, LifecycleSignal};
    use rimz::ids::{AgentKind, AgentSessionId};
    use rimz::store::writer::AgentLifecycleIntent;

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let claude = AgentKind::new_unchecked("claude");
    let by = |launch: &str| {
        Some(Box::new(LaunchedBy {
            kind: claude.clone(),
            agent_id: AgentSessionId::from(launch),
        }))
    };
    let peer = |launch: &str| LaunchParams {
        launched_by: by(launch),
        ..LaunchParams::default()
    };
    let child = LaunchParams {
        parent_agent_id: Some(AgentSessionId::from("launch-session")),
        launch_depth: Some(1),
        ..LaunchParams::default()
    };
    let register = crate::common::wait::register_agent;
    register(
        &env,
        "peer-session",
        "launch-peer",
        "ended-peer",
        peer("launch-session"),
    );
    register(&env, "kid-session", "launch-kid", "ended-kid", child);
    register(
        &env,
        "other-session",
        "launch-other",
        "other",
        LaunchParams::default(),
    );
    register(
        &env,
        "far-session",
        "launch-far",
        "far-peer",
        peer("launch-other"),
    );
    let workspace = env.resolve_workspace(&env.project_root);
    for session in ["peer-session", "kid-session"] {
        let observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(session)),
            LifecycleSignal::Ended,
        );
        env.store()
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: claude.clone(),
                event_name: "SessionEnd",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let mut server = serve_as_agent(&env);
    server.initialize();
    for (seq, id) in [(1, "agent:ended-peer"), (2, "subagent:ended-kid")] {
        let (stopped, is_error) = server.answer(seq, "stop", json!({"id": id}));
        assert!(!is_error, "{stopped}");
        assert_eq!(stopped, json!({"id": id, "status": "ended"}));
    }
    let (listed, is_error) = server.answer(3, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert!(!task_ids(&listed).contains(&"agent:far-peer"), "{listed}");
    let refused_hint = "stop and join act on what you started, or what an agent you started \
                        started; `tasks` lists it";
    let (stop_failure, is_error) = server.answer(4, "stop", json!({"id": "agent:far-peer"}));
    assert!(is_error, "{stop_failure}");
    assert_eq!(
        stop_failure,
        json!({
            "error": "agent:far-peer was started by another agent",
            "hint": refused_hint,
        })
    );
    let (join_failure, is_error) = server.answer(5, "join", json!({"ids": ["agent:far-peer"]}));
    assert!(is_error, "{join_failure}");
    assert_eq!(
        join_failure,
        json!({
            "error": "agent:far-peer was started by another agent",
            "hint": format!(
                "{refused_hint}; reporting starts message you when they finish, so you can keep \
                 working or end your turn instead of calling `join`"
            ),
        })
    );
}

/// `message` parks a message for a live agent as `rimz message` does, its record marked for a
/// reply when asked; an address that names no agent fails with the live agents to pick from and
/// records the bounce the command records; and a message to the caller's ended child goes to its
/// resume, which refuses a child with no recorded conversation as the command refuses it.
#[test]
fn message_parks_for_a_live_agent_and_reaches_an_ended_childs_resume() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut otter = live_seat(&env, "otter", 7, rimz::agents::LaunchParams::default());
    let other_channel = rimz::agents::LaunchParams {
        channel: Some("rival-team".to_owned()),
        ..rimz::agents::LaunchParams::default()
    };
    let mut far_seat = live_seat(&env, "far-seat", 8, other_channel);
    let kid = rimz::agents::LaunchParams {
        isolation: Some(rimz::config::Isolation::Host),
        ..child_of_caller()
    };
    crate::common::wait::register_agent(&env, "kid-session", "launch-kid", "kid", kid);
    end_session(&env, "kid-session");
    let mut server = serve_live(&env, &[]);
    server.initialize();
    let (parked, is_error) = server.answer(
        1,
        "message",
        json!({"to": "@otter", "text": "--steer plan.md is ready", "reply_wanted": true}),
    );
    assert!(!is_error, "{parked}");
    let rows = parked["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{parked}");
    assert_eq!(rows[0]["status"], json!("queued"), "{parked}");
    let pending = env.store().list_pending_messages().unwrap();
    let [record] = pending.as_slice() else {
        panic!("one queued record: {pending:?}");
    };
    assert_eq!(rows[0]["message_id"], json!(record.message_id.shown()));
    assert!(record.reply_wanted, "{record:?}");
    let bounces = || {
        env.read_events()
            .into_iter()
            .filter(|event| event.method == "message.errored")
            .count()
    };
    let (unknown, is_error) =
        server.answer(2, "message", json!({"to": "@nobody-here", "text": "hi"}));
    assert!(is_error, "{unknown}");
    let error = unknown["error"].as_str().unwrap();
    assert!(
        error.starts_with("no agent matches target `@nobody-here`"),
        "{unknown}"
    );
    assert!(
        unknown["hint"]
            .as_str()
            .is_some_and(|hint| hint.starts_with("live agents: ")
                && hint.contains("@otter")
                && !hint.contains("far-seat")),
        "{unknown}"
    );
    assert_eq!(bounces(), 1);
    let (ended, is_error) = server.answer(3, "message", json!({"to": "@kid", "text": "follow up"}));
    assert!(is_error, "{ended}");
    let error = ended["error"].as_str().unwrap();
    assert!(
        error.starts_with("cannot resume @kid") && error.contains("no recorded conversation"),
        "{ended}"
    );
    assert_eq!(env.store().list_pending_messages().unwrap().len(), 1);
    for seat in [&mut otter, &mut far_seat] {
        seat.kill().ok();
        seat.wait().ok();
    }
}

/// A `message` bounce after `@me` records the resolved `@<session>` address in the unresolved
/// message event rather than raw `@me`, keeping the tool's trimmed text byte length.
#[test]
fn message_bounce_after_at_me_records_the_resolved_address() {
    use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
    use rimz::store::writer::AgentLifecycleIntent;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);

    // Seed the caller stamped on `terminal_1`, then register a live pane owner on `terminal_1`
    // so `@me` resolves to `@provider-session` while dispatch treats that shadowed row as absent.
    crate::common::wait::register_calling_agent(&env);
    let mut caller_pane = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("provider-session")),
        LifecycleSignal::Registered,
    );
    caller_pane.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_1"));
    caller_pane.worktree_path = Some(env.project_root.display().to_string());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionStart",
            observation: &caller_pane,
            spawned_subagents: &[],
        })
        .unwrap();
    let mut owner = live_seat(&env, "owner", 1, LaunchParams::default());
    let pane = rimz::pane::PaneRef {
        pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
        session_name: workspace.session_name.clone(),
        view_id: Some("tab_1".to_owned()),
        view_kind: Some(rimz::ids::ViewKind::Tab),
        view_name: Some("project".to_owned()),
        title: None,
        is_floating: false,
        command: Some("claude".to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some(env.project_root.display().to_string()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: Some(AgentSessionId::from("owner-session")),
        elevated_agent: None,
        first_seen_at_ms: None,
    };
    let panes = env.write_pane_fixture(&[pane]);

    let mut command = live_server(&env, &[1]);
    command.env("RIMZ_TEST_PANE_LIST", &panes);
    let mut server = McpServer::spawn(command);
    server.initialize();

    let (answer, is_error) = server.answer(
        1,
        "message",
        json!({"to": "@me", "text": "  ping  ", "mode": "steer"}),
    );
    owner.kill().ok();
    owner.wait().ok();

    assert!(is_error, "shadowed @me should fail: {answer}");
    let error = answer["error"].as_str().unwrap_or("");
    assert!(
        error.starts_with("no agent matches target `@provider-session`"),
        "expected resolved-target miss, got: {answer}"
    );
    let events = env.read_events();
    let bounces: Vec<_> = events
        .iter()
        .filter(|event| event.method == "message.errored")
        .collect();
    assert_eq!(bounces.len(), 1, "expected one bounce event in {events:?}");
    let params = bounces[0].params_value();
    assert_eq!(params["address"], json!("@provider-session"), "{params}");
    assert_eq!(params["status"], json!("errored"), "{params}");
    assert_eq!(params["reason"], json!("receiver not found"), "{params}");
    assert_eq!(params["text_len"], json!(4), "{params}");
}

/// When child resume returns `AlreadyBound` and the one retry dispatch fails with a `Recipient`
/// error outside the three recoverable miss variants (`TargetErr::Ambiguous`), the tool reports
/// that dispatch error and writes no unresolved-message bounce.
#[cfg(target_os = "linux")]
#[test]
fn message_retry_after_already_bound_does_not_bounce_non_miss_recipient_error() {
    use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use rimz::store::writer::AgentLifecycleIntent;

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let transcript = env.project_root.join("child.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();

    // Register the calling parent with a bound pane so child-resume preflight reaches the lock.
    crate::common::wait::register_calling_agent(&env);
    let mut parent_pane = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("provider-session")),
        LifecycleSignal::Registered,
    );
    parent_pane.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_1"));
    parent_pane.worktree_path = Some(env.project_root.display().to_string());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionStart",
            observation: &parent_pane,
            spawned_subagents: &[],
        })
        .unwrap();

    // Seed an ended launched child whose session id will collide once revived alongside a twin.
    let kid_session = "shared-kid-session";
    let kid_launch = LaunchParams {
        isolation: Some(rimz::config::Isolation::Host),
        lane: Some(rimz::worktree::own_lane(
            &env.project_root,
            &env.project_root,
        )),
        ..child_of_caller()
    };
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(kid_session),
                launch_id: Some(AgentSessionId::from("launch-kid")),
                agent_name: "kid".to_owned(),
                agent_name_explicit: true,
                launch: kid_launch,
                state: AgentLaunchState::Starting,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let mut kid_end = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(kid_session)),
        LifecycleSignal::Ended,
    );
    kid_end.agent_name = Some("kid".to_owned());
    kid_end.worktree_path = Some(env.project_root.display().to_string());
    kid_end.transcript_path = Some(transcript.display().to_string());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionEnd",
            observation: &kid_end,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "finished task".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some(AgentSessionId::from(kid_session));
    run.agent_name = Some("kid".to_owned());
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Completed;
    run.joined_at = Some(jiff::Timestamp::now());
    run.last_message = Some("previous answer".to_owned());
    rimz::harness::run::create(store.paths(), &run).unwrap();

    let shim = crate::common::write_long_lived_agent_shim(&env, "claude");
    let mut command = live_server(&env, &[1]);
    command.env("PATH", crate::common::path_with_front(&shim));
    let mut server = McpServer::spawn(command);
    server.initialize();

    let zone_path = env.runtime_paths().lock_path("subagent-zone.lock");
    let zone = rimz::disk::lock::WorkspaceLock::acquire(&zone_path).unwrap();

    server.start_call(
        1,
        "message",
        json!({"to": format!("@{kid_session}"), "text": "follow up"}),
    );
    match crate::common::wait_for_child_on_lock(&mut server.child, &zone_path, REPLY_DEADLINE) {
        Ok(None) => {}
        Ok(Some(status)) => {
            panic!("server exited before reaching subagent-zone.lock: {status}");
        }
        Err(_) => {
            panic!(
                "message call never reached subagent-zone.lock; saw {:?}",
                server.seen
            );
        }
    }

    // Revive the child so `resume_child` sees `AlreadyBound`, and register a second live kind
    // with the same session id so the retry dispatch hits `TargetErr::Ambiguous`.
    for (kind, launch_id, pane) in [
        ("claude", "launch-kid", "terminal_7"),
        ("codex", "launch-codex-twin", "terminal_8"),
    ] {
        let mut live = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(kid_session)),
            LifecycleSignal::Registered,
        );
        live.launch_id = Some(AgentSessionId::from(launch_id));
        live.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
        live.worktree_path = Some(env.project_root.display().to_string());
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: AgentKind::new_unchecked(kind),
                event_name: "SessionStart",
                observation: &live,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    drop(zone);

    let (answer, is_error) = tool_answer("message", &server.reply(&json!(1)));
    assert!(is_error, "ambiguous retry should fail: {answer}");
    let error = answer["error"].as_str().unwrap_or("");
    assert!(
        error.starts_with(&format!("target `@{kid_session}` matches ")),
        "expected TargetErr::Ambiguous on retry, got: {answer}"
    );
    assert!(
        !error.contains("cannot resume") && !error.contains("no agent matches"),
        "expected ambiguity without resume/miss wording, got: {answer}"
    );
    let events = env.read_events();
    let bounces: Vec<_> = events
        .iter()
        .filter(|event| event.method == "message.errored")
        .collect();
    assert!(
        bounces.is_empty(),
        "non-miss Recipient error on AlreadyBound retry must not bounce; events: {events:?}"
    );
}

/// A workflow run the agent started: `join` answers `running` at its deadline, `stop`
/// cancels it, and `join` and a second `stop` read it as ended, with the ending
/// `rimz workflow cancel` leaves. A run another agent started is refused.
#[test]
fn a_stopped_workflow_run_reads_as_ended_and_settles_as_a_cli_cancel_does() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let run = seed_started_run(&env, "launch-session", json!({}));
    let by_cli = seed_started_run(&env, "launch-session", json!({}));
    let foreign = seed_started_run(&env, "launch-other", json!({}));
    let id = format!("workflow:{run}");
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (listed, is_error) = server.answer(1, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    let row = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(id))
        .unwrap_or_else(|| panic!("{id} is listed: {listed}"));
    assert_eq!(row["status"], json!("running"), "{listed}");

    let began = Instant::now();
    let (joined, is_error) = server.answer(2, "join", json!({"ids": [id], "timeout": "1s"}));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({
            "id": id,
            "status": "running",
            "hint": "a message will reach you when it ends; you can keep working or end your turn instead of joining again",
        })
    );
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );

    let (stopped, is_error) = server.answer(3, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped["status"], json!("stopped"), "{stopped}");
    let (record, ended) = run_record(&env, &run);
    assert!(ended, "{record:#}");
    assert_eq!(
        record["ended"]["ending"],
        json!({"state": "canceled"}),
        "{record:#}"
    );
    let (joined, is_error) = server.answer(4, "join", json!({"ids": [id]}));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({"id": id, "status": "done", "detail": "canceled"})
    );
    let (again, _) = server.answer(5, "stop", json!({"id": id}));
    assert_eq!(again, json!({"id": id, "status": "ended"}));

    let (failure, is_error) =
        server.answer(6, "stop", json!({"id": format!("workflow:{foreign}")}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure["error"],
        json!(format!("workflow:{foreign} was started by another agent"))
    );
    assert!(!run_record(&env, &foreign).1);
    server.close();

    let output = env
        .rimz()
        .args(["workflow", "cancel", &by_cli])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let settled = |record: &Value| (record["ended"]["ending"].clone(), record["open"].clone());
    assert_eq!(
        settled(&run_record(&env, &run).0),
        settled(&run_record(&env, &by_cli).0)
    );
}

/// A script whose one watch holds the run live until it is canceled.
const HELD_WORKFLOW: &str = "export const meta = { name: 'held', description: 'holds' }\n\
    export default async function () { return await watch({ when: 'pr=merged' }) }\n";

fn deploy_workflow(env: &Env, name: &str, script: &str) {
    let dir = env.rimz_home().join("workflows").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("workflow.js"), script).unwrap();
}

fn live_run_ids(env: &Env) -> Vec<String> {
    rimz::store::workflow_run::list(&env.state_path_for(&env.project_root))
        .unwrap()
        .into_iter()
        .filter(|record| record.ended.is_none())
        .map(|record| record.id.to_string())
        .collect()
}

/// A run the tool starts is its caller's from the tool's answer on: `tasks` lists it, `join`
/// reads it running, and the returned stop call cancels it. The record names the caller and
/// holds the call's `args` and `timeout`.
#[test]
fn a_workflow_the_tool_starts_is_listed_joined_and_stopped_by_its_caller() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    deploy_workflow(&env, "held", HELD_WORKFLOW);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let args = json!({"base": "origin/main", "detail": {"checks": 3}});
    let (start, is_error) = server.answer(
        1,
        "workflow",
        json!({"name": "held", "args": args.clone(), "timeout": "8h"}),
    );
    assert!(!is_error, "{start}");
    let [run] = live_run_ids(&env).try_into().expect("one live run");
    let id = format!("workflow:{run}");
    assert_eq!(
        start,
        json!({
            "id": id,
            "status": "running",
            "stop": format!("stop({{id: \"{id}\"}})"),
            "report": "a WORKFLOW_REPORT message to you at your next turn boundary after the \
                       run ends; keep working or end your turn",
        })
    );
    let (record, _) = run_record(&env, &run);
    assert_eq!(
        record["starter"],
        json!({"by": "agent", "kind": "claude", "launch": "launch-session", "detach": false}),
        "{record:#}"
    );
    assert_eq!(record["report"], json!(true), "{record:#}");
    assert_eq!(record["args"], args, "{record:#}");
    assert!(record["bounds"]["expires"].is_string(), "{record:#}");

    let (listed, is_error) = server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{listed}");
    assert_eq!(task_ids(&listed), [id.as_str()], "{listed}");
    let (joined, is_error) = server.answer(3, "join", json!({"ids": [id], "timeout": "1s"}));
    assert!(!is_error, "{joined}");
    assert_eq!(
        join_one(joined),
        json!({
            "id": id,
            "status": "running",
            "hint": "a message will reach you when it ends; you can keep working or end your turn instead of joining again",
        })
    );
    let (stopped, is_error) = server.answer(4, "stop", json!({"id": id}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped["status"], json!("stopped"), "{stopped}");
    assert_eq!(
        run_record(&env, &run).0["ended"]["ending"],
        json!({"state": "canceled"})
    );
    server.close();
}

/// A script's `schedule` call books as its run's starter, as the `schedule` tool books: a run an
/// agent started books with the chain that agent's own booking carries, and a run started by hand
/// books with no booker. The call answers the booking's id, and the booking outlives the run.
#[test]
fn a_scripts_schedule_books_as_its_runs_starter() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    deploy_workflow(&env, "held", HELD_WORKFLOW);
    deploy_workflow(
        &env,
        "booker",
        "export const meta = { name: 'booker', description: 'books a run of held' }\n\
         export default async function () {\n\
           return await schedule({ name: args, trigger: 'at', value: '1h', tool: 'workflow', \
           arguments: { name: 'held' } })\n\
         }\n",
    );
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (direct, is_error) = server.answer(
        1,
        "schedule",
        json!({"name": "direct", "trigger": "at", "value": "1h", "tool": "workflow",
               "arguments": {"name": "held"}}),
    );
    assert!(!is_error, "{direct}");
    let (start, is_error) = server.answer(
        2,
        "workflow",
        json!({"name": "booker", "args": "scripted", "detach": true}),
    );
    assert!(!is_error, "{start}");
    let (joined, is_error) =
        server.answer(3, "join", json!({"ids": [start["id"]], "timeout": "30s"}));
    assert!(!is_error, "{joined}");
    server.close();
    let by_agent = start["id"]
        .as_str()
        .unwrap()
        .trim_start_matches("workflow:");
    let hand = env
        .rimz()
        .args(["workflow", "run", "booker", "--args", "\"by-hand\""])
        .output()
        .unwrap();
    assert!(hand.status.success(), "{hand:?}");
    let by_hand = String::from_utf8_lossy(&hand.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .expect("the receipt names the run")
        .to_owned();
    let ending = |run: &str| run_record(&env, run).0["ended"]["ending"].clone();
    let list: Value = serde_json::from_slice(
        &env.rimz()
            .args(["loop", "list", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let booker = |name: &str| {
        list["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|room| room["tasks"].as_array().unwrap())
            .find(|row| row["name"] == name)
            .map(|row| row["booked_by"].clone())
    };
    assert_eq!(
        (
            ending(by_agent),
            ending(&by_hand),
            booker("scripted"),
            booker("by-hand")
        ),
        (
            json!({"state": "done", "result": {"id": "schedule:scripted"}}),
            json!({"state": "done", "result": {"id": "schedule:by-hand"}}),
            booker("direct"),
            Some(Value::Null),
        ),
        "{list:#}"
    );
    assert!(booker("direct").unwrap().is_array(), "{list:#}");
}

/// Top-level workflow `cwd` (MCP `workflow`, MCP `schedule`, and script `schedule`) sets the new
/// run's checkout root in the starter's room, stores the checkout as the booking row's `dir`,
/// refuses subdirectories naming the checkout root, and keeps bookings from a run working in
/// another repository in the starter's room.
#[cfg(unix)]
#[test]
fn workflow_cwd_sets_the_runs_checkout_for_starts_and_bookings_and_refuses_subdirectories() {
    use crate::loop_schedule::{run_mark, wait_for_loop_report_after};
    use rimz::harness::schedule::run_log::LoopRunResult;

    let env = schedule_room();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "rimz@example.test"],
        &["config", "user.name", "RimZ Test"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        crate::common::git::git(&env.project_root, args);
    }
    let made = env
        .rimz()
        .args(["worktree", "new", "side"])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let root = std::fs::canonicalize(&env.project_root).unwrap();
    let side = std::fs::canonicalize(env.home_root.join("project-worktrees/side")).unwrap();
    let side_sub = side.join("sub");
    std::fs::create_dir(&side_sub).unwrap();
    let other = env.home_root.join("other-repo");
    std::fs::create_dir_all(&other).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "rimz@example.test"],
        &["config", "user.name", "RimZ Test"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        crate::common::git::git(&other, args);
    }
    let other = std::fs::canonicalize(&other).unwrap();
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::ids::MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "cwd",
    );

    deploy_workflow(
        &env,
        "triage",
        "export const meta = { name: 'triage', description: 'prints its checkout' }\n\
         export default async function () {\n\
           const out = await shell({ command: 'pwd -P', timeout: '5m' })\n\
           return out.stdout.trim()\n\
         }\n",
    );
    deploy_workflow(
        &env,
        "book-triage",
        "export const meta = { name: 'book-triage', description: 'books triage with cwd' }\n\
         export default async function () {\n\
           const booked = { name: 'triage' }\n\
           if (args.cwd !== undefined) booked.cwd = args.cwd\n\
           return await schedule({\n\
             name: args.booking,\n\
             trigger: 'at',\n\
             value: '1h',\n\
             tool: 'workflow',\n\
             arguments: booked,\n\
           })\n\
         }\n",
    );
    deploy_workflow(
        &env,
        "book-subdir",
        "export const meta = { name: 'book-subdir', description: 'books triage in subdir' }\n\
         export default async function () {\n\
           try {\n\
             await schedule({\n\
               name: 'bad-sub',\n\
               trigger: 'at',\n\
               value: '1h',\n\
               tool: 'workflow',\n\
               arguments: { name: 'triage', cwd: 'sub' },\n\
             })\n\
             return 'unexpected'\n\
           } catch (e) {\n\
             return { block: e.block, cause: e.cause, reason: e.reason }\n\
           }\n\
         }\n",
    );

    let mut server = serve_as_agent(&env);
    server.initialize();

    // 1. MCP `workflow` start with a relative `cwd` records that checkout in the starter's room.
    let (started, is_error) = server.answer(
        1,
        "workflow",
        json!({"name": "triage", "cwd": "../project-worktrees/side", "detach": true}),
    );
    assert!(!is_error, "{started}");
    let (joined, is_error) =
        server.answer(2, "join", json!({"ids": [started["id"]], "timeout": "30s"}));
    assert!(!is_error, "{joined}");
    let run_id = started["id"]
        .as_str()
        .unwrap()
        .trim_start_matches("workflow:");
    let (record, _) = run_record(&env, run_id);
    assert_eq!(record["checkout"], json!(side), "{record:#}");
    assert_eq!(
        record["ended"]["ending"],
        json!({"state": "done", "result": side}),
        "{record:#}"
    );

    let expected_sub_err = |field: &str| {
        format!(
            "`{field}` {} is below checkout root {}; pass that checkout root, or pass `cwd` to a \
             script's `workflow` call to work below it",
            side_sub.display(),
            side.display(),
        )
    };

    // 2. MCP `workflow` start refuses a subdirectory below a checkout root, naming that root.
    let (sub_fail, is_error) = server.answer(
        3,
        "workflow",
        json!({"name": "triage", "cwd": "../project-worktrees/side/sub", "detach": true}),
    );
    assert!(is_error, "{sub_fail}");
    assert_eq!(
        sub_fail["error"].as_str(),
        Some(expected_sub_err("cwd").as_str()),
        "{sub_fail}"
    );

    // 3. Script booking with a relative `cwd` (the `land` triage shape): a run in `side` books
    //    `triage` into `root`, stores `root` as the row's `dir`, and firing records `root`.
    let (land, is_error) = server.answer(
        4,
        "workflow",
        json!({
            "name": "book-triage",
            "cwd": "../project-worktrees/side",
            "args": {"booking": "triage-main", "cwd": "../../project"},
            "detach": true,
        }),
    );
    assert!(!is_error, "{land}");
    let (land_joined, is_error) =
        server.answer(5, "join", json!({"ids": [land["id"]], "timeout": "30s"}));
    assert!(!is_error, "{land_joined}");
    let land_id = land["id"].as_str().unwrap().trim_start_matches("workflow:");
    let (land_record, _) = run_record(&env, land_id);
    assert_eq!(land_record["checkout"], json!(side), "{land_record:#}");
    assert_eq!(
        land_record["ended"]["ending"],
        json!({"state": "done", "result": {"id": "schedule:triage-main"}}),
        "{land_record:#}"
    );

    // 4. Script booking with a subdirectory `cwd` fails `invalid`, names the root, books nothing.
    let (bad_sub, is_error) = server.answer(
        6,
        "workflow",
        json!({"name": "book-subdir", "cwd": "../project-worktrees/side", "detach": true}),
    );
    assert!(!is_error, "{bad_sub}");
    let (bad_sub_joined, is_error) =
        server.answer(7, "join", json!({"ids": [bad_sub["id"]], "timeout": "30s"}));
    assert!(!is_error, "{bad_sub_joined}");
    let bad_sub_id = bad_sub["id"]
        .as_str()
        .unwrap()
        .trim_start_matches("workflow:");
    let bad_sub_res = &run_record(&env, bad_sub_id).0["ended"]["ending"]["result"];
    assert_eq!(bad_sub_res["block"], json!("schedule"), "{bad_sub_res:#}");
    assert_eq!(bad_sub_res["cause"], json!("invalid"), "{bad_sub_res:#}");
    assert_eq!(
        bad_sub_res["reason"].as_str(),
        Some(expected_sub_err("arguments.cwd").as_str()),
        "{bad_sub_res:#}"
    );

    // 5. MCP `schedule` (`tool: "workflow"`) accepts a checkout root `cwd` and refuses a subdir.
    let (mcp_booked, is_error) = server.answer(
        8,
        "schedule",
        json!({
            "name": "triage-side",
            "trigger": "at",
            "value": "1h",
            "tool": "workflow",
            "arguments": {"name": "triage", "cwd": "../project-worktrees/side"},
        }),
    );
    assert!(!is_error, "{mcp_booked}");
    let (mcp_sub_fail, is_error) = server.answer(
        9,
        "schedule",
        json!({
            "name": "triage-bad-sub",
            "trigger": "at",
            "value": "1h",
            "tool": "workflow",
            "arguments": {"name": "triage", "cwd": "../project-worktrees/side/sub"},
        }),
    );
    assert!(is_error, "{mcp_sub_fail}");
    assert_eq!(
        mcp_sub_fail["error"].as_str(),
        Some(expected_sub_err("arguments.cwd").as_str()),
        "{mcp_sub_fail}"
    );

    // 6. A run started in another repository (with no room of its own) lives in the starter's room,
    //    and a booking from inside that run lands in the starter's room too.
    let (cross, is_error) = server.answer(
        10,
        "workflow",
        json!({
            "name": "book-triage",
            "cwd": other,
            "args": {"booking": "triage-other"},
            "detach": true,
        }),
    );
    assert!(!is_error, "{cross}");
    let (cross_joined, is_error) =
        server.answer(11, "join", json!({"ids": [cross["id"]], "timeout": "30s"}));
    assert!(!is_error, "{cross_joined}");
    let cross_id = cross["id"]
        .as_str()
        .unwrap()
        .trim_start_matches("workflow:");
    let (cross_record, _) = run_record(&env, cross_id);
    assert_eq!(cross_record["checkout"], json!(other), "{cross_record:#}");
    assert_eq!(
        cross_record["ended"]["ending"],
        json!({"state": "done", "result": {"id": "schedule:triage-other"}}),
        "{cross_record:#}"
    );
    server.close();

    let instances = loop_instances(&env).0;
    assert_eq!(instances["triage-main"].dir, Some(root.clone()));
    assert_eq!(instances["triage-side"].dir, Some(side.clone()));
    assert_eq!(instances["triage-other"].dir, Some(other.clone()));
    assert!(!instances.contains_key("bad-sub"));
    assert!(!instances.contains_key("triage-bad-sub"));

    // Fire each booked workflow and verify its run lives in `root`'s room with the booked checkout.
    for (task, expected_checkout) in [
        ("triage-main", &root),
        ("triage-side", &side),
        ("triage-other", &other),
    ] {
        let before = run_mark(&env, task);
        let fired = env.rimz().args(["loop", "run", task]).output().unwrap();
        assert!(fired.status.success(), "{task}: {fired:?}");
        let row = wait_for_loop_report_after(&env, task, before);
        assert_eq!(row.result, LoopRunResult::Completed, "{task}: {row:?}");
        let runs = rimz::store::workflow_run::list(&env.state_path_for(&env.project_root)).unwrap();
        let fired_run = runs
            .into_iter()
            .find(|run| {
                matches!(&run.starter, rimz::store::workflow_run::Starter::Task { task: name, .. } if name == task)
            })
            .unwrap_or_else(|| panic!("no workflow run recorded for task {task}"));
        assert_eq!(
            fired_run.checkout, *expected_checkout,
            "{task}: fired run checkout"
        );
        assert_eq!(
            fired_run.ended.as_ref().map(|e| &e.ending),
            Some(&rimz::store::workflow_run::Ending::Done {
                result: json!(expected_checkout),
            }),
            "{task}: fired run result"
        );
    }
}

/// A run an agent starts reads usage windows as that agent's `watch` does: on the room's
/// account of the agent's provider.
#[test]
fn a_workflow_an_agent_starts_watches_the_usage_window_of_its_provider() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    crate::common::wait::publish_claude_5h(&env, 20);
    deploy_workflow(
        &env,
        "roomy",
        "export const meta = { name: 'roomy', description: 'waits for room' }\n\
         export default async function () { return await watch({ when: 'window.5h.left>=50' }) }\n",
    );
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (start, is_error) = server.answer(1, "workflow", json!({"name": "roomy"}));
    assert!(!is_error, "{start}");
    let (joined, is_error) =
        server.answer(2, "join", json!({"ids": [start["id"]], "timeout": "30s"}));
    assert!(!is_error, "{joined}");
    let run = start["id"]
        .as_str()
        .unwrap()
        .trim_start_matches("workflow:");
    assert_eq!(
        run_record(&env, run).0["ended"]["ending"],
        json!({"state": "done", "result": {"readings": {"window.5h.left": "80"}}}),
        "{joined}"
    );
    server.close();
}

/// A step's agent, and a peer or child it launched, which carries its automation stamp but not
/// the run's pin, start a run one deeper, and a start that would sit one past
/// `[agents] max-workflow-depth` (3 by default) is refused with nothing started.
#[test]
fn an_agent_of_a_run_starts_one_deeper_and_one_past_the_depth_limit_is_refused() {
    use crate::common::workflow_run as seeded;
    use rimz::store::workflow_run::{Pin, Starter, Work};

    let mut actual = Vec::new();
    for (parent_depth, step_agent) in [(2, true), (2, false), (3, false)] {
        let env = Env::new();
        env.record(&env.project_root);
        crate::common::wait::register_calling_agent_with_launch(
            &env,
            rimz::agents::LaunchParams {
                automation: Some(rimz::agents::Automation::Workflow {
                    workflow: "outer".to_owned(),
                    step: "claude".to_owned(),
                    depth: Some(parent_depth),
                    tier: None,
                }),
                ..Default::default()
            },
        );
        deploy_workflow(&env, "held", HELD_WORKFLOW);
        let state = env.state_path_for(&env.project_root);
        let mut parent = seeded::record("outer", &env.project_root, Starter::Hand);
        parent.depth = parent_depth;
        let mut launch = rimz::store::run::RunRecord::new(
            state.workspace_id.clone(),
            rimz::ids::AgentKind::new_unchecked("claude"),
            rimz::agents::PermissionMode::Auto,
            "build".to_owned(),
            env.project_root.clone(),
        );
        launch.launch_id = Some(
            if step_agent {
                "launch-session"
            } else {
                "step-launch"
            }
            .into(),
        );
        launch.workflow_step = Some(Pin {
            run: parent.id.clone(),
            step: 1,
            attempt: 0,
        });
        seeded::open_agent_step(
            &mut parent,
            jiff::Timestamp::now(),
            Work::Launch {
                launches: vec![launch.run_id.to_string()],
                handle: None,
            },
        );
        rimz::harness::run::create(&state, &launch).unwrap();
        seeded::seed(&state, &parent);
        let mut server = serve_as_agent(&env);
        server.initialize();
        let (start, is_error) = server.answer(1, "workflow", json!({"name": "held"}));
        let started: Vec<String> = live_run_ids(&env)
            .into_iter()
            .filter(|id| *id != parent.id.to_string())
            .collect();
        let depth = started
            .first()
            .map(|run| run_record(&env, run).0["depth"].clone());
        if let Some(id) = start["id"].as_str() {
            server.answer(2, "stop", json!({"id": id}));
        }
        server.close();
        actual.push((
            parent_depth,
            step_agent,
            is_error,
            start["error"].clone(),
            started.len(),
            depth,
        ));
    }
    assert_eq!(
        actual,
        [
            (2, true, false, Value::Null, 1, Some(json!(3))),
            (2, false, false, Value::Null, 1, Some(json!(3))),
            (
                3,
                false,
                true,
                json!(
                    "this run would sit 4 deep, past [agents] max-workflow-depth = 3; nothing \
                       was started"
                ),
                0,
                None
            ),
        ]
    );
}

/// `detach` reaches the run's starter, the run owes no report, and the answer promises none.
#[test]
fn a_detached_workflow_answers_that_no_report_comes() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    deploy_workflow(&env, "held", HELD_WORKFLOW);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (start, is_error) = server.answer(1, "workflow", json!({"name": "held", "detach": true}));
    assert!(!is_error, "{start}");
    assert_eq!(
        start["report"],
        json!("no message when the run ends; `join` waits on it"),
        "{start}"
    );
    let [run] = live_run_ids(&env).try_into().expect("one live run");
    let (record, _) = run_record(&env, &run);
    assert_eq!(
        (&record["starter"]["detach"], &record["report"]),
        (&json!(true), &json!(false)),
        "{record:#}"
    );
    let (stopped, _) = server.answer(2, "stop", json!({"id": format!("workflow:{run}")}));
    assert_eq!(stopped["status"], json!("stopped"), "{stopped}");
    server.close();
}

/// Each refusal of the start reaches the caller as the tool's error, and nothing starts.
#[test]
fn the_workflow_tool_refuses_what_the_command_refuses() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    deploy_workflow(&env, "held", HELD_WORKFLOW);
    deploy_workflow(&env, "broken", "return (\n");
    let table = env.rimz_home().join("workflows/table");
    std::fs::create_dir_all(&table).unwrap();
    std::fs::write(table.join("workflow.toml"), "[workflow]\nstart = 'pr'\n").unwrap();
    let mut server = serve_as_agent(&env);
    server.initialize();
    let home = env.rimz_home().join("workflows");
    let start = |server: &mut McpServer, id: i64, arguments: Value| {
        let (failure, is_error) = server.answer(id, "workflow", arguments);
        assert!(is_error, "{failure}");
        failure["error"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        start(&mut server, 1, json!({"name": "ghost"})),
        format!(
            "ghost: no workflow of that name in .rimz/workflows/, {}, or an installed pack",
            home.display()
        )
    );
    assert_eq!(
        start(&mut server, 2, json!({"name": "./held"})),
        "invalid arguments: `name` is an installed workflow's name, not a path"
    );
    assert!(
        start(&mut server, 3, json!({"source": "path", "value": "held"}))
            .starts_with("invalid arguments: "),
        "legacy source/value fields are refused"
    );
    assert_eq!(
        start(&mut server, 4, json!({"name": "table"})),
        format!(
            "{} is a table-format workflow, a format RimZ no longer runs; write its steps as a \
             script in {} (`rimz workflow types` prints the globals a script calls)",
            table.join("workflow.toml").display(),
            table.join("workflow.js").display()
        )
    );
    assert_eq!(
        start(&mut server, 6, json!({"name": "held", "worktree": "feat"})),
        "`worktree` requires a git repository-backed room"
    );
    assert_eq!(
        start(
            &mut server,
            7,
            json!({"name": "held", "worktree": "feat", "cwd": "."})
        ),
        "invalid arguments: give at most one of `worktree` and `cwd`"
    );
    assert_eq!(
        start(&mut server, 8, json!({"name": "held", "cwd": ""})),
        "invalid arguments: `cwd` is blank"
    );
    assert!(
        start(
            &mut server,
            9,
            json!({"name": "held", "cwd": "no-such-dir"})
        )
        .starts_with("no directory "),
        "missing cwd must fail with no directory"
    );
    let plain_file = env.project_root.join("plain.txt");
    std::fs::write(&plain_file, "not a dir").unwrap();
    assert!(
        start(&mut server, 10, json!({"name": "held", "cwd": "plain.txt"}))
            .starts_with("no directory "),
        "file cwd must fail with no directory"
    );
    assert_eq!(live_run_ids(&env), Vec::<String>::new());
    assert!(
        std::fs::read_dir(env.state_path_for(&env.project_root).workflow_runs_dir())
            .map_or(true, |mut dir| dir.next().is_none()),
        "a refused start leaves no home"
    );
    // The tool starts a script without loading it, and the run's first pass ends it failed with
    // the load error the command refuses with before it makes a home.
    let (started, is_error) = server.answer(5, "workflow", json!({"name": "broken"}));
    assert!(!is_error, "{started}");
    let run = started["id"]
        .as_str()
        .and_then(|id| id.strip_prefix("workflow:"))
        .expect("the started run's id")
        .to_owned();
    let advanced = env
        .rimz()
        .args(["workflow", "advance", &run])
        .output()
        .unwrap();
    assert!(advanced.status.success(), "{advanced:?}");
    let (record, ended) = run_record(&env, &run);
    assert!(ended, "{record:#}");
    let ending = &record["ended"]["ending"];
    assert_eq!(ending["state"], json!("failed"), "{record:#}");
    assert!(
        ending["reason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("the workflow's script does not load: ")),
        "{record:#}"
    );
    let refused = env
        .rimz()
        .args(["workflow", "run", "broken"])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("the workflow's script does not load: "),
        "{stderr}"
    );
    let runs = rimz::store::workflow_run::list(&env.state_path_for(&env.project_root)).unwrap();
    assert_eq!(
        runs.len(),
        1,
        "the refused command leaves no home: {runs:?}"
    );
    server.close();
}

#[test]
fn mcp_workflow_tool_runs_trusted_repo_workflow_and_refuses_held_items() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    deploy_workflow(
        &env,
        "shared",
        "export const meta = { name: 'shared', description: 'home fixture' }\n\
         export default async function () {\n  return 'home-shared'\n}\n",
    );
    let repo_wf = |name: &str, body: &str| {
        let dir = env.project_root.join(".rimz/workflows").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("workflow.js"),
            format!(
                "export const meta = {{ name: '{name}', description: 'repo fixture' }}\n\
                 export default async function () {{\n{body}\n}}\n"
            ),
        )
        .unwrap();
    };
    repo_wf("shared", "return 'repo-shared'");
    repo_wf("repo-only", "return 'repo-only'");

    let mut server = serve_as_agent(&env);
    server.initialize();

    let (held_err, is_error) = server.answer(1, "workflow", json!({"name": "repo-only"}));
    assert!(is_error, "{held_err}");
    let err = held_err["error"].as_str().unwrap();
    assert!(
        err.contains("workflow:repo-only")
            && err.contains("held")
            && err.contains("(new)")
            && err.contains("rimz trust grant workflow:repo-only"),
        "expected held refusal from MCP workflow tool: {err}"
    );
    let (book_err, is_error) = server.answer(
        2,
        "schedule",
        json!({
            "name": "repo-job",
            "trigger": "at",
            "value": "5m",
            "tool": "workflow",
            "arguments": {"name": "repo-only"},
        }),
    );
    assert!(is_error, "{book_err}");
    assert!(
        book_err["error"]
            .as_str()
            .unwrap()
            .contains("rimz trust grant workflow:repo-only"),
        "expected held refusal from MCP schedule tool: {book_err}"
    );

    let (held_shared, is_error) = server.answer(3, "workflow", json!({"name": "shared"}));
    assert!(is_error, "{held_shared}");
    let shared_err = held_shared["error"].as_str().unwrap();
    assert!(
        shared_err.contains("workflow:shared")
            && shared_err.contains("held")
            && shared_err.contains("(new)")
            && shared_err.contains("rimz trust grant workflow:shared"),
        "expected held repo workflow to refuse rather than step aside to home: {shared_err}"
    );

    // Grant trust: agent start by name of trusted repo workflow is admitted (no warnings), and
    // booking succeeds.
    let grant = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["trust", "grant"])
        .output()
        .unwrap();
    assert!(grant.status.success(), "{grant:?}");

    let (started, is_error) = server.answer(4, "workflow", json!({"name": "repo-only"}));
    assert!(!is_error, "{started}");
    assert!(
        started.get("warnings").is_none()
            || started["warnings"].as_array().is_some_and(Vec::is_empty),
        "trusted repo start must emit no warning: {started:#}"
    );
    let run = started["id"]
        .as_str()
        .and_then(|id| id.strip_prefix("workflow:"))
        .unwrap()
        .to_owned();
    let adv = env
        .rimz()
        .args(["workflow", "advance", &run])
        .output()
        .unwrap();
    assert!(adv.status.success(), "{adv:?}");
    let (record, ended) = run_record(&env, &run);
    assert!(ended, "{record:#}");
    assert_eq!(
        record["ended"]["ending"],
        json!({"state": "done", "result": "repo-only"}),
        "{record:#}"
    );

    let (booked, is_error) = server.answer(
        5,
        "schedule",
        json!({
            "name": "repo-job",
            "trigger": "at",
            "value": "5m",
            "tool": "workflow",
            "arguments": {"name": "repo-only"},
        }),
    );
    assert!(!is_error, "{booked}");
    server.close();
}

#[test]
fn the_workflow_and_schedule_tools_check_meta_args() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    deploy_workflow(
        &env,
        "strict",
        "export const meta = {\n\
           name: 'strict',\n\
           description: 'Strict args',\n\
           args: '{ base: string, limit?: integer }',\n\
         }\n\
         export default async function () { return await watch({ when: 'pr=merged' }) }\n",
    );
    deploy_workflow(
        &env,
        "triage",
        "export const meta = {\n\
           name: 'triage',\n\
           description: 'Optional args',\n\
           args: '{ notes_dir?: string }',\n\
         }\n\
         export default async function () { return await watch({ when: 'pr=merged' }) }\n",
    );
    deploy_workflow(
        &env,
        "bad-schema",
        "export const meta = {\n\
           name: 'bad-schema',\n\
           description: 'Bad',\n\
           args: { type: 'object', additionalProperties: false },\n\
         }\n\
         export default async function () { return 1 }\n",
    );
    deploy_workflow(
        &env,
        "booker",
        "export const meta = { name: 'booker', description: 'Books strict' }\n\
         export default async function () {\n\
           return await schedule({\n\
             name: 'script-bad',\n\
             trigger: 'at',\n\
             value: '1h',\n\
             tool: 'workflow',\n\
             arguments: { name: 'strict', args: { bogus: 1 } },\n\
           }).catch(onCause('invalid', f => ({ cause: f.cause, reason: f.reason })))\n\
         }\n",
    );

    let mut server = serve_as_agent(&env);
    server.initialize();

    let refuse = |server: &mut McpServer, id: i64, tool: &str, arguments: Value| {
        let (answer, is_error) = server.answer(id, tool, arguments);
        assert!(is_error, "{tool} should refuse: {answer}");
        answer["error"].as_str().unwrap().to_owned()
    };

    // MCP `schedule` tool checks meta.args at book time (including names with a trailing slash).
    assert_eq!(
        refuse(
            &mut server,
            1,
            "schedule",
            json!({
                "name": "s-slash",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "strict/" },
            })
        ),
        "the workflow's args do not fit its schema: `args` lacks the required `base`"
    );
    assert_eq!(
        refuse(
            &mut server,
            2,
            "schedule",
            json!({
                "name": "s1",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "strict" },
            })
        ),
        "the workflow's args do not fit its schema: `args` lacks the required `base`"
    );
    assert_eq!(
        refuse(
            &mut server,
            3,
            "schedule",
            json!({
                "name": "s2",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "strict", "args": null },
            })
        ),
        "the workflow's args do not fit its schema: `args` is not `object`"
    );
    assert_eq!(
        refuse(
            &mut server,
            4,
            "schedule",
            json!({
                "name": "s2b",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "triage", "args": null },
            })
        ),
        "the workflow's args do not fit its schema: `args` is not `object`"
    );
    assert_eq!(
        refuse(
            &mut server,
            5,
            "schedule",
            json!({
                "name": "s3",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "strict", "args": { "base": "main", "extra": 1 } },
            })
        ),
        "the workflow's args do not fit its schema: `args` has unknown key `extra`; expected one of `base`, `limit`"
    );
    assert_eq!(
        refuse(
            &mut server,
            6,
            "schedule",
            json!({
                "name": "s4",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "bad-schema" },
            })
        ),
        "the workflow's script does not load: line 1: `meta`: `args`: JSON Schema is no longer accepted; write a type string such as `{ verdict: 'pass' | 'fail' }`"
    );

    // MCP `workflow` tool checks meta.args before creating a run.
    assert_eq!(
        refuse(&mut server, 7, "workflow", json!({ "name": "strict" })),
        "the workflow's args do not fit its schema: `args` lacks the required `base`"
    );
    assert_eq!(
        refuse(
            &mut server,
            8,
            "workflow",
            json!({ "name": "strict", "args": null })
        ),
        "the workflow's args do not fit its schema: `args` is not `object`"
    );
    assert_eq!(
        refuse(
            &mut server,
            9,
            "workflow",
            json!({ "name": "triage", "args": null })
        ),
        "the workflow's args do not fit its schema: `args` is not `object`"
    );
    assert_eq!(
        refuse(
            &mut server,
            10,
            "workflow",
            json!({ "name": "strict", "args": { "base": "main", "bogus": 1 } })
        ),
        "the workflow's args do not fit its schema: `args` has unknown key `bogus`; expected one of `base`, `limit`"
    );
    assert!(
        live_run_ids(&env).is_empty(),
        "refused workflow tool calls must create no run"
    );

    // Valid bookings (including trailing-slash installed names) and all-optional workflow calls
    // with absent args succeed.
    for (id, tool, arguments) in [
        (11, "workflow", json!({ "name": "triage" })),
        (
            12,
            "schedule",
            json!({
                "name": "ok-triage",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "triage" },
            }),
        ),
        (
            13,
            "schedule",
            json!({
                "name": "ok-triage-slash",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "triage/" },
            }),
        ),
        (
            14,
            "schedule",
            json!({
                "name": "ok-strict",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "strict", "args": { "base": "main" } },
            }),
        ),
        (
            15,
            "schedule",
            json!({
                "name": "ok-strict-slash",
                "trigger": "at",
                "value": "1h",
                "tool": "workflow",
                "arguments": { "name": "strict/", "args": { "base": "main" } },
            }),
        ),
    ] {
        let (answer, is_error) = server.answer(id, tool, arguments);
        assert!(!is_error, "{id} {tool}: {answer}");
    }
    server.close();

    // Script `schedule` call booking a workflow with bad args fails `invalid` at book time.
    let booked = env
        .rimz()
        .args(["workflow", "run", "booker"])
        .output()
        .unwrap();
    assert!(booked.status.success(), "{booked:?}");
    let run = String::from_utf8_lossy(&booked.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap()
        .to_owned();
    assert_eq!(
        run_record(&env, &run).0["ended"]["ending"],
        json!({
            "state": "done",
            "result": {
                "cause": "invalid",
                "reason": "the workflow's args do not fit its schema: `args` has unknown key `bogus`; expected one of `base`, `limit`"
            }
        })
    );
}

/// A caller RimZ cannot identify starts nothing.
#[test]
fn the_workflow_tool_starts_nothing_for_a_caller_it_could_not_own_it_for() {
    let env = Env::new();
    env.record(&env.project_root);
    deploy_workflow(&env, "held", HELD_WORKFLOW);
    let mut command = env.rimz();
    command.args(["mcp", "serve"]);
    let mut stranger = McpServer::spawn(command);
    stranger.initialize();
    let (failure, is_error) = stranger.answer(1, "workflow", json!({"name": "held"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure["error"],
        json!("starting a workflow is only available to an agent RimZ can identify"),
        "{failure}"
    );
    assert_eq!(live_run_ids(&env), Vec::<String>::new());
    stranger.close();
}

/// A schedule the agent booked: `join` answers that a message comes after each fire, and
/// `stop` removes the booking while the run it already started runs on, named.
#[test]
fn stopping_a_schedule_removes_its_booking_and_leaves_its_run_running() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let output = crate::common::wait::agent_wait(&env)
        .args([
            "loop",
            "add",
            "nightly",
            "--cron",
            "0 * * * *",
            "--",
            "true",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let records: rimz::harness::schedule::task_record::TaskRecords =
        serde_json::from_slice(&std::fs::read(env.rimz_home().join("loops/tasks.json")).unwrap())
            .unwrap();
    let task = records
        .named_in(&env.project_root, "nightly")
        .expect("the booking's record")
        .0
        .clone();
    let run = {
        use crate::common::workflow_run as seeded_runs;
        let starter = seeded_runs::task_starter("nightly", rimz::ids::FireId::new(&task));
        let record = seeded_runs::record("review", &env.project_root, starter);
        seeded_runs::seed(&env.state_path_for(&env.project_root), &record);
        record.id.to_string()
    };
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (listed, _) = server.answer(1, "tasks", json!({}));
    assert_eq!(
        listed["tasks"][0]["id"],
        json!("schedule:nightly"),
        "{listed}"
    );
    let (joined, _) = server.answer(2, "join", json!({"ids": ["schedule:nightly"]}));
    assert_eq!(
        join_one(joined),
        json!({
            "id": "schedule:nightly",
            "status": "running",
            "report": "a message comes after each fire; join does not wait for it",
        })
    );
    let (stopped, is_error) = server.answer(3, "stop", json!({"id": "schedule:nightly"}));
    assert!(!is_error, "{stopped}");
    assert_eq!(
        stopped,
        json!({
            "id": "schedule:nightly",
            "status": "stopped",
            "still_running": [format!("workflow:{run}")],
        })
    );
    let state = env.state_path_for(&env.project_root);
    let found = rimz::store::workflow_run::load(&state.workflow_run(&run.parse().unwrap()))
        .unwrap()
        .expect("the run's home");
    assert!(found.ended.is_none(), "the run runs on");
    // The stop's write of `loop.toml` drops the server's memo of it, so the next read is fresh.
    let (listed, _) = server.answer(4, "tasks", json!({}));
    assert_eq!(listed, json!({"tasks": []}));
    let (again, _) = server.answer(5, "stop", json!({"id": "schedule:nightly"}));
    assert_eq!(
        again,
        json!({"id": "schedule:nightly", "status": "ended", "hint": GONE})
    );

    // A switched-off schedule promises no message, and a stop that leaves nothing running
    // says so with an empty list.
    for args in [
        &["loop", "add", "weekly", "--cron", "0 0 * * 0", "--", "true"][..],
        &["loop", "disable", "weekly"],
    ] {
        let output = crate::common::wait::agent_wait(&env)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let (joined, _) = server.answer(6, "join", json!({"ids": ["schedule:weekly"]}));
    assert_eq!(
        join_one(joined),
        json!({"id": "schedule:weekly", "status": "disabled"})
    );
    let (stopped, _) = server.answer(7, "stop", json!({"id": "schedule:weekly"}));
    assert_eq!(
        stopped,
        json!({"id": "schedule:weekly", "status": "stopped", "still_running": []})
    );

    // A schedule booked from outside the caller's tree is another's.
    let output = env
        .rimz()
        .args(["loop", "add", "hourly", "--cron", "0 * * * *", "--", "true"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let (failure, is_error) = server.answer(8, "stop", json!({"id": "schedule:hourly"}));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({
            "error": "schedule:hourly was started by another agent",
            "hint": "stop and join act on what you started, or what an agent you started \
                     started; `tasks` lists it",
        })
    );
}

/// An idle server holds the parked wrapper's private-memory budget.
#[cfg(target_os = "linux")]
#[test]
fn an_idle_server_stays_inside_its_memory_budget() {
    let env = Env::new();
    let mut server = serve(&env, &[]);
    server.initialize();
    server.request(1, "tools/list", json!({}));
    std::thread::sleep(Duration::from_millis(500));
    crate::common::assert_wrapper_memory_budget(
        "idle mcp server",
        server.pid(),
        crate::common::WRAPPER_BUDGET_MIB * 1024,
    );
}

/// The server as an agent's pane in the fixture's room starts it, through
/// `bin`, with the room pin set and the room record polled every 50 ms.
#[cfg(target_os = "linux")]
fn serve_in_room_at(env: &Env, bin: &std::path::Path) -> McpServer {
    let mut command = crate::common::wait::agent_wait_at(env, bin);
    command
        .args(["mcp", "serve"])
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root)
        .env("RIMZ_TEST_SIDEBAR_RECORD_POLL_MS", "50");
    McpServer::spawn(command)
}

/// A server follows a change of its room's build in place, keeping its pid and
/// its pipes: the new image first announces a changed tool list, then answers,
/// and a wait watcher the old image armed is reaped by the new one when it ends.
#[cfg(target_os = "linux")]
#[test]
fn a_server_follows_its_rooms_build_in_place_and_announces_its_tools() {
    use crate::common::builds::{RoomBuilds, executable};

    let env = Env::new();
    if env.skip_if_sandboxed() {
        return;
    }
    let builds = RoomBuilds::new(&env);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_in_room_at(&env, &builds.first);
    server.initialize();
    let checkout = checkout_with_fifo(&env, "follow-7c2d");
    let command = format!("cat {}", checkout.join("held.md").display());
    let (start, is_error) = server.answer(1, "shell", json!({"command": command}));
    assert!(!is_error, "{start}");
    let held = HeldFifo::when_read(&checkout);
    // A read that overlaps the call thread's exit can miss the child as it moves to the main
    // thread, so the read that found it is the one kept.
    let deadline = Instant::now() + Duration::from_secs(5);
    let watchers = loop {
        let found = children(server.pid());
        if !found.is_empty() || Instant::now() >= deadline {
            break found;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        watchers.len(),
        1,
        "the wait's watcher is the server's child"
    );

    builds.record(&env, &builds.first);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(executable(server.pid()), builds.first);
    builds.record(&env, &builds.second);
    let deadline = Instant::now() + REPLY_DEADLINE;
    while executable(server.pid()) != builds.second && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        executable(server.pid()),
        builds.second,
        "the server did not follow"
    );
    server.list_changed();
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));
    assert_eq!(
        children(server.pid()),
        watchers,
        "the watcher did not outlive the swap"
    );

    held.release("");
    let deadline = Instant::now() + REPLY_DEADLINE;
    while !children(server.pid()).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        children(server.pid()),
        Vec::<String>::new(),
        "the old image's watcher {watchers:?} was left unreaped"
    );
    let (status, lines) = server.close();
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_protocol_lines(&lines);
}

/// A server never replaces itself while a call is in flight, and a request
/// written right behind the last reply is answered, by whichever image reads it.
#[cfg(target_os = "linux")]
#[test]
fn a_server_swaps_builds_only_when_quiet_and_loses_no_request() {
    use crate::common::builds::{RoomBuilds, executable};

    let env = Env::new();
    if env.skip_if_sandboxed() {
        return;
    }
    let builds = RoomBuilds::new(&env);
    let checkout = checkout_with_fifo(&env, "follow-5b1e");
    let mut server = serve_in_room_at(&env, &builds.first);
    server.initialize();
    server.start_call(
        1,
        "notes",
        json!({"kind": "fifo", "title": "follow", "file": checkout.join("held.md")}),
    );
    let held = HeldFifo::when_read(&checkout);
    builds.record(&env, &builds.second);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        executable(server.pid()),
        builds.first,
        "the server swapped with a call in flight"
    );

    held.release("no anchors\n");
    let (added, is_error) = tool_answer("notes", &server.reply(&json!(1)));
    assert!(!is_error, "{added}");
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));
    server.list_changed();
    assert_eq!(executable(server.pid()), builds.second);
    assert_eq!(server.request(3, "ping", json!({}))["result"], json!({}));
}

/// A cancelled `join` stops waiting within a poll: its call leaves the server's calls in
/// flight, so the build the room moved to is taken at once, long before the join's deadline.
#[cfg(target_os = "linux")]
#[test]
fn a_cancelled_join_frees_its_call_within_a_poll() {
    use crate::common::builds::{RoomBuilds, executable};

    let env = Env::new();
    if env.skip_if_sandboxed() {
        return;
    }
    let builds = RoomBuilds::new(&env);
    crate::common::wait::register_calling_agent(&env);
    let run = seed_started_run(&env, "launch-session", json!({}));
    let mut server = serve_in_room_at(&env, &builds.first);
    server.initialize();
    server.start_call(
        1,
        "join",
        json!({"ids": [format!("workflow:{run}")], "timeout": "9m"}),
    );
    std::thread::sleep(Duration::from_millis(200));
    builds.record(&env, &builds.second);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        executable(server.pid()),
        builds.first,
        "the server swapped with a join in flight"
    );
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 1, "reason": "test"},
    }));
    let cancelled = Instant::now();
    while executable(server.pid()) != builds.second && cancelled.elapsed() < REPLY_DEADLINE {
        std::thread::sleep(Duration::from_millis(25));
    }
    // The join reads its cancel each half-second poll and the quiet server swaps within its
    // 50 ms idle poll; the rest of the bound is slack for the exec on a loaded host.
    assert!(
        cancelled.elapsed() < Duration::from_secs(10),
        "the cancelled join held its call for {:?}",
        cancelled.elapsed()
    );
    server.list_changed();
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));
    let (_, lines) = server.close();
    assert!(
        lines.iter().all(|line| !line.contains("\"id\":1,")),
        "a cancelled join is not answered: {lines:?}"
    );
}

/// The `worker` profile, the `forge` team, and the deployed `held` workflow a schedule can name.
fn schedule_targets(env: &Env) {
    crate::common::write_definition(env, "agents", "claude", "description: Base", "Follow.");
    crate::common::write_definition(
        env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    deploy_workflow(env, "held", HELD_WORKFLOW);
}

/// A room whose caller may book: the targets are defined and the loop timer is installed, so a
/// booking answers no warning of its own.
fn schedule_room() -> Env {
    let env = timerless_schedule_room();
    install_loop_timer(&env);
    env
}

fn timerless_schedule_room() -> Env {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    schedule_targets(&env);
    env
}

/// The unit files `rimz loop timer install` writes for this platform's timer.
fn install_loop_timer(env: &Env) {
    let (dir, units) = if cfg!(target_os = "macos") {
        (
            env.home_root.join("Library/LaunchAgents"),
            &["ai.rimz.loop.plist"][..],
        )
    } else {
        (
            env.config_root().join("systemd/user"),
            &["rimz-loop.timer", "rimz-loop.service"][..],
        )
    };
    std::fs::create_dir_all(&dir).unwrap();
    for unit in units {
        std::fs::write(dir.join(unit), "").unwrap();
    }
}

/// A booking with no loop timer installed fires only while a room is open, so its answer warns
/// and names the command that installs one; once the timer is installed, booking is quiet.
#[test]
fn a_booking_warns_while_no_loop_timer_is_installed() {
    let env = timerless_schedule_room();
    let mut server = serve_as_agent(&env);
    server.initialize();
    let book = |name: &str| {
        json!({
            "name": name,
            "trigger": "at",
            "value": "10m",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check the build"},
        })
    };
    let (unarmed, is_error) = server.answer(1, "schedule", book("unarmed"));
    assert!(!is_error, "{unarmed}");
    assert_eq!(
        unarmed["warnings"],
        json!([
            "warning: no loop timer is installed, so this booking fires only while a room is \
             open; run `rimz loop timer install` to fire it without one"
        ]),
        "{unarmed}"
    );

    if !cfg!(target_os = "macos") {
        // `rimz loop timer install` writes the service first: alone it fires nothing.
        let units = env.config_root().join("systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        std::fs::write(units.join("rimz-loop.service"), "").unwrap();
        let (half, is_error) = server.answer(3, "schedule", book("half"));
        assert!(!is_error, "{half}");
        assert_eq!(half["warnings"], unarmed["warnings"], "{half}");
    }
    install_loop_timer(&env);
    let (armed, is_error) = server.answer(2, "schedule", book("armed"));
    server.close();
    assert!(!is_error, "{armed}");
    assert!(armed.get("warnings").is_none(), "{armed}");
}

fn loop_rows(env: &Env) -> toml::Table {
    let Ok(text) = std::fs::read_to_string(env.rimz_home().join("loop.toml")) else {
        return toml::Table::new();
    };
    let table = toml::from_str::<toml::Table>(&text).unwrap();
    table
        .get("tasks")
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default()
}

fn loop_instances(env: &Env) -> rimz::config::Tasks {
    let path = env
        .state_path_for(&env.project_root)
        .root
        .join("records/loop-instances.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return rimz::config::Tasks::default();
    };
    serde_json::from_str(&text).expect("loop instances")
}

/// A booking the tool makes is the caller's from the start: `tasks` lists it, and `stop` on the
/// id it answered removes it. The answer says a message follows each fire.
#[test]
fn a_schedule_the_tool_books_is_listed_and_stopped_by_its_caller() {
    let env = schedule_room();
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (booked, is_error) = server.answer(
        1,
        "schedule",
        json!({
            "name": "nightly",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check the build"},
            "overlap": "replace",
        }),
    );
    assert!(!is_error, "{booked}");
    assert_eq!(booked["id"], json!("schedule:nightly"), "{booked}");
    assert_eq!(booked["stop"], json!("stop({id: \"schedule:nightly\"})"));
    assert_eq!(
        booked["report"],
        json!("a message to you follows each fire; `tasks` lists it and `stop` removes it")
    );
    let (listed, _) = server.answer(2, "tasks", json!({}));
    assert_eq!(task_ids(&listed), ["schedule:nightly"], "{listed}");
    let (stopped, is_error) = server.answer(3, "stop", json!({"id": "schedule:nightly"}));
    assert!(!is_error, "{stopped}");
    assert_eq!(stopped["status"], json!("stopped"), "{stopped}");
    assert!(!loop_rows(&env).contains_key("nightly"));
    let (listed, _) = server.answer(4, "tasks", json!({}));
    assert_eq!(listed, json!({"tasks": []}));

    let (once, is_error) = server.answer(
        5,
        "schedule",
        json!({
            "name": "later",
            "trigger": "at",
            "value": "30m",
            "worktree": "later",
            "tool": "team",
            "arguments": {"team": "forge", "prompt": "ship it"},
        }),
    );
    assert!(!is_error, "{once}");
    let (listed, _) = server.answer(6, "tasks", json!({}));
    assert_eq!(task_ids(&listed), ["schedule:later"], "{listed}");
    let (stopped, _) = server.answer(7, "stop", json!({"id": "schedule:later"}));
    assert_eq!(stopped["status"], json!("stopped"), "{stopped}");
    server.close();
}

#[cfg(unix)]
#[test]
fn host_forwarded_tool_runs_in_run_one_child_without_forwarded_view() {
    use std::os::unix::fs::PermissionsExt as _;

    let env = schedule_room();
    let sub = env.project_root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let expected_sub = std::fs::canonicalize(&sub).unwrap();

    let log = env.home_root.join("run-one-calls.log");
    let server_stderr = env.home_root.join("server-stderr.log");
    let wrapper = env.home_root.join("rimz-run-one-wrapper");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log:?}\nprintf 'child-stderr-marker\\n' >&2\nexec {real:?} \"$@\"\n",
            log = log.display().to_string(),
            real = env.rimz_bin().display().to_string(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut command = crate::common::wait::agent_wait(&env);
    command
        .current_dir(&env.home_root)
        .env("RIMZ_BIN", &wrapper)
        .env("RIMZ_MCP_SERVE", "rimz-loop")
        .env("RIMZ_MCP_CWD", &env.project_root)
        .args(["mcp", "serve", "--launch-env"]);
    let stderr_file = std::fs::File::create(&server_stderr).unwrap();
    let mut server = McpServer::spawn_with_stderr(command, Stdio::from(stderr_file));
    server.initialize();

    let (before, is_error) = server.answer(1, "tasks", json!({}));
    assert!(!is_error, "{before}");
    assert_eq!(before, json!({"tasks": []}), "{before}");
    assert!(
        !log.exists(),
        "non-forwarded `tasks` must not spawn `rimz mcp run-one`, log={:?}",
        std::fs::read_to_string(&log)
    );

    let (booked, is_error) = server.answer(
        2,
        "schedule",
        json!({
            "name": "host-child",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check", "cwd": "sub"},
        }),
    );
    assert!(!is_error, "{booked}");
    assert_eq!(booked["id"], json!("schedule:host-child"), "{booked}");

    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        logged.lines().collect::<Vec<_>>(),
        vec!["mcp run-one"],
        "expected exactly one `mcp run-one` child invocation, got log: {logged:?}"
    );

    let rows = loop_rows(&env);
    let args = rows["host-child"]["args"]
        .as_array()
        .expect("booked args array");
    let cwd_flag = format!("--cwd={}", expected_sub.display());
    assert!(
        args.iter().any(|v| v.as_str() == Some(cwd_flag.as_str())),
        "expected host-resolved `{cwd_flag}` in {args:?}"
    );

    let (after, is_error) = server.answer(3, "tasks", json!({}));
    assert!(!is_error, "{after}");
    assert_eq!(task_ids(&after), ["schedule:host-child"], "{after}");
    server.close();
    let captured_stderr = std::fs::read_to_string(&server_stderr).unwrap_or_default();
    assert!(
        captured_stderr.contains("child-stderr-marker"),
        "expected child stderr copied to server stderr, got: {captured_stderr:?}"
    );

    let stderr_runner = env.home_root.join("rimz-stderr-fail");
    std::fs::write(
        &stderr_runner,
        "#!/bin/sh\necho 'runner boom' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&stderr_runner, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut failing = crate::common::wait::agent_wait(&env);
    failing
        .env("RIMZ_BIN", &stderr_runner)
        .args(["mcp", "serve"]);
    let mut failing_server = McpServer::spawn(failing);
    failing_server.initialize();
    let (err_answer, is_error) = failing_server.answer(
        1,
        "schedule",
        json!({
            "name": "boom",
            "trigger": "at",
            "value": "10m",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check"},
        }),
    );
    assert!(is_error, "expected runner failure, got: {err_answer}");
    assert_eq!(err_answer["error"], json!("runner boom"), "{err_answer}");
    let (still_alive, is_error) = failing_server.answer(2, "tasks", json!({}));
    assert!(!is_error, "{still_alive}");
    assert_eq!(
        task_ids(&still_alive),
        ["schedule:host-child"],
        "{still_alive}"
    );
    failing_server.close();

    let silent_runner = env.home_root.join("rimz-silent-fail");
    std::fs::write(&silent_runner, "#!/bin/sh\nexit 7\n").unwrap();
    std::fs::set_permissions(&silent_runner, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut silent = crate::common::wait::agent_wait(&env);
    silent
        .env("RIMZ_BIN", &silent_runner)
        .args(["mcp", "serve"]);
    let mut silent_server = McpServer::spawn(silent);
    silent_server.initialize();
    let (silent_answer, is_error) = silent_server.answer(
        1,
        "schedule",
        json!({
            "name": "silent-boom",
            "trigger": "at",
            "value": "10m",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check"},
        }),
    );
    assert!(
        is_error,
        "expected silent runner failure, got: {silent_answer}"
    );
    let silent_err = silent_answer["error"].as_str().unwrap_or("");
    assert!(
        silent_err.starts_with("host MCP runner failed (") && silent_err.contains('7'),
        "expected exit-status failure naming 7, got: {silent_answer}"
    );
    silent_server.close();
}

#[cfg(unix)]
fn write_gated_rimz_wrapper(
    env: &Env,
    name: &str,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let wrapper = env.home_root.join(format!("rimz-gated-{name}"));
    let started = env.home_root.join(format!("rimz-gated-{name}.started"));
    let started_tmp = env.home_root.join(format!("rimz-gated-{name}.started.tmp"));
    let release = env.home_root.join(format!("rimz-gated-{name}.release"));
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$$\" > {tmp:?} && mv {tmp:?} {started:?}\ni=0\nwhile [ ! -f {release:?} ] && [ \"$i\" -lt 1500 ]; do\n  i=$((i + 1))\n  sleep 0.02\ndone\nexec {real:?} \"$@\"\n",
            tmp = started_tmp.display().to_string(),
            started = started.display().to_string(),
            release = release.display().to_string(),
            real = env.rimz_bin().display().to_string(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    (wrapper, started, release)
}

#[cfg(unix)]
fn wait_for_path(path: &std::path::Path, label: &str) {
    let deadline = Instant::now() + REPLY_DEADLINE;
    while !path.exists() {
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn wait_for_schedule_row(env: &Env, name: &str) {
    let deadline = Instant::now() + REPLY_DEADLINE;
    loop {
        if loop_rows(env).contains_key(name) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "schedule `{name}` never landed; rows={:?}",
            loop_rows(env)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
#[test]
fn host_forwarded_call_cancelled_mid_flight_gets_no_reply_and_still_lands() {
    let env = schedule_room();
    let (wrapper, started, release) = write_gated_rimz_wrapper(&env, "cancel");

    let mut command = crate::common::wait::agent_wait(&env);
    command.env("RIMZ_BIN", &wrapper).args(["mcp", "serve"]);
    let mut server = McpServer::spawn(command);
    server.initialize();

    server.start_call(
        1,
        "schedule",
        json!({
            "name": "cancelled-host",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check"},
        }),
    );
    wait_for_path(&started, "cancelled run-one child start");

    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 1, "reason": "test"},
    }));
    assert_eq!(server.request(2, "ping", json!({}))["result"], json!({}));

    std::fs::write(&release, "go").unwrap();
    wait_for_schedule_row(&env, "cancelled-host");

    server.assert_silent_for(Duration::from_millis(300));
    assert_eq!(server.request(3, "ping", json!({}))["result"], json!({}));
    let (status, lines) = server.close();
    assert_eq!(status.code(), Some(0));
    assert!(
        lines.iter().all(|line| !line.contains("\"id\":1,")),
        "a cancelled forwarded call is not answered: {lines:?}"
    );
}

#[cfg(unix)]
#[test]
fn host_forwarded_call_survives_server_stdin_eof_and_process_group_sigterm() {
    let env = schedule_room();

    let (eof_wrapper, eof_started, eof_release) = write_gated_rimz_wrapper(&env, "eof");
    let mut eof_cmd = crate::common::wait::agent_wait(&env);
    eof_cmd.env("RIMZ_BIN", &eof_wrapper).args(["mcp", "serve"]);
    let mut eof_server = McpServer::spawn(eof_cmd);
    eof_server.initialize();
    eof_server.start_call(
        1,
        "schedule",
        json!({
            "name": "after-eof",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check"},
        }),
    );
    wait_for_path(&eof_started, "stdin-eof run-one child start");
    let (eof_status, _) = eof_server.close();
    assert_eq!(eof_status.code(), Some(0));
    std::fs::write(&eof_release, "go").unwrap();
    wait_for_schedule_row(&env, "after-eof");

    let (sig_wrapper, sig_started, sig_release) = write_gated_rimz_wrapper(&env, "sigterm");
    let mut sig_cmd = crate::common::wait::agent_wait(&env);
    sig_cmd.env("RIMZ_BIN", &sig_wrapper).args(["mcp", "serve"]);
    let mut sig_server = McpServer::spawn(sig_cmd);
    sig_server.initialize();
    sig_server.start_call(
        1,
        "schedule",
        json!({
            "name": "after-sigterm",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check"},
        }),
    );
    wait_for_path(&sig_started, "sigterm run-one child start");
    nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(sig_server.pid() as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    assert_eq!(sig_server.wait_exit().code(), Some(0));
    std::fs::write(&sig_release, "go").unwrap();
    wait_for_schedule_row(&env, "after-sigterm");
}

#[test]
fn run_one_preserves_del_byte_on_piped_stdout() {
    let env = Env::new();
    let payload = json!({
        "tool": "self_molt",
        "arguments": {"prompt": "hi", "when_idle": "bad\x7fval"},
        "start_dir": env.project_root,
        "pinned_room": null,
    });
    let mut child = env
        .rimz()
        .args(["mcp", "run-one"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rimz mcp run-one");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&payload).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "run-one failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let wire: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid wire JSON ({err}): {:?}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(wire["kind"], json!("failure"), "{wire}");
    let error = wire["error"].as_str().unwrap_or("");
    assert!(
        error.contains("bad\x7fval"),
        "expected DEL byte preserved on piped stdout, got error: {error:?}"
    );
}

/// A machine team whose layout cell resolves nowhere is refused as a schedule's team target with
/// its file's error, books nothing, and leaves a healthy agent and team bookable.
#[test]
fn a_schedule_refuses_a_machine_team_whose_layout_cell_does_not_resolve() {
    let env = schedule_room();
    let crew = crate::common::write_definition(
        &env,
        "teams",
        "crew",
        "leader: coder\nstages: [Build]\nlayout: \"coder,ghost\"\n\
         roles:\n  - {role: coder, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    let mut server = serve_as_agent(&env);
    server.initialize();
    let book = |tool: &str, arguments: serde_json::Value| {
        let mut call = json!({
            "name": "nightly",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": tool,
            "arguments": arguments,
            "overlap": "replace",
        });
        if tool == "team" {
            call["worktree"] = json!("nightly");
        }
        call
    };
    let (refused, is_error) = server.answer(
        1,
        "schedule",
        book("team", json!({"team": "crew", "prompt": "ship it"})),
    );
    assert!(is_error, "{refused}");
    assert_eq!(
        refused,
        json!({"error": format!(
            "{}: team `crew` layout token `ghost` is not a declared role or valid roleless cell",
            crew.display()
        )})
    );
    assert!(loop_rows(&env).is_empty());
    for (id, tool, arguments) in [
        (2, "agent", json!({"profile": "worker", "prompt": "check"})),
        (4, "team", json!({"team": "forge", "prompt": "ship it"})),
    ] {
        let (booked, is_error) = server.answer(id, "schedule", book(tool, arguments));
        assert!(!is_error, "{booked}");
        let (stopped, _) = server.answer(id + 1, "stop", json!({"id": "schedule:nightly"}));
        assert_eq!(stopped["status"], json!("stopped"), "{stopped}");
    }
    server.close();
}

/// While a definition-set failure stands, the schedule tool's team target refuses every team with
/// the set's error and books nothing, matching the agent target and launches.
#[test]
fn a_schedule_team_refuses_while_definition_set_has_failed() {
    let env = schedule_room();
    crate::common::write_definition(
        &env,
        "teams",
        "crew",
        "leader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    crate::common::write_definition(
        &env,
        "subagents",
        "crew",
        "description: Colliding child\nharness: claude\ntools: [Bash]",
        "Help.",
    );
    let mut server = serve_as_agent(&env);
    server.initialize();
    let expected = json!({"error": format!(
        "{}: team name `crew` is reserved for an inline profile/command cell; choose another team name",
        env.agents_home().display()
    )});
    for (id, team) in [(1, "crew"), (2, "forge")] {
        let (refused, is_error) = server.answer(
            id,
            "schedule",
            json!({
                "name": "nightly",
                "trigger": "cron",
                "value": "0 * * * *",
                "worktree": "nightly",
                "tool": "team",
                "arguments": {"team": team, "prompt": "ship it"},
                "overlap": "replace",
            }),
        );
        assert!(is_error, "{refused}");
        assert_eq!(refused, expected);
    }
    assert!(loop_rows(&env).is_empty());
    server.close();
}

/// What the tool stores for each target kind passes the check `rimz loop add` makes of a fire's
/// launch, so a booking it accepts fires.
#[test]
fn each_target_a_schedule_books_passes_the_commands_launch_check() {
    let env = schedule_room();
    let mut server = serve_as_agent(&env);
    server.initialize();
    for (id, name, trigger, value, tool, args, worktree) in [
        (
            1,
            "to-agent",
            "cron",
            "0 9 * * mon",
            "agent",
            json!({"profile": " worker ", "prompt": "- Review the changes"}),
            None,
        ),
        (
            2,
            "to-builder",
            "cron",
            "0 9 * * mon",
            "agent",
            json!({"profile": "worker", "prompt": "- Review the changes"}),
            Some("build"),
        ),
        (
            3,
            "to-builder-fresh",
            "cron",
            "0 9 * * mon",
            "agent",
            json!({"profile": "worker", "prompt": "go", "existing": true}),
            Some("build-fresh"),
        ),
        (
            4,
            "to-crew",
            "cron",
            "0 9 * * mon",
            "team",
            json!({"team": " forge ", "prompt": "- ship it", "description": "- daily crew"}),
            Some("crew"),
        ),
        (
            5,
            "to-once-team",
            "at",
            "30m",
            "team",
            json!({"team": "forge", "prompt": "ship once"}),
            Some("once"),
        ),
        (
            6,
            "to-once-seat",
            "at",
            "30m",
            "agent",
            json!({"profile": "forge.coder", "prompt": "ship once seat"}),
            None,
        ),
        (
            7,
            "to-workflow",
            "cron",
            "0 9 * * mon",
            "workflow",
            json!({
                "name": "held",
                "args": {"note": "--look at the flaky test"},
                "timeout": "8h",
                "max_launches": 4,
            }),
            None,
        ),
        (
            9,
            "to-resting",
            "cron",
            "0 9 * * mon",
            "agent",
            json!({
                "profile": "worker",
                "prompt": "go",
                "stay": "10m",
                "timeout": "4h",
            }),
            None,
        ),
        (
            10,
            "to-timed-crew",
            "cron",
            "0 9 * * mon",
            "team",
            json!({"team": "forge", "prompt": "ship", "timeout": "4h"}),
            Some("timed-crew"),
        ),
        (
            11,
            "to-flag-agent",
            "cron",
            "0 9 * * mon",
            "agent",
            json!({"profile": "worker", "prompt": "--neon -w now"}),
            None,
        ),
        (
            12,
            "to-flag-team",
            "cron",
            "0 9 * * mon",
            "team",
            json!({"team": "forge", "prompt": "--neon -w now"}),
            Some("flag-team"),
        ),
    ] {
        let mut arguments = json!({
            "name": name,
            "trigger": trigger,
            "value": value,
            "tool": tool,
            "arguments": args,
        });
        if let Some(worktree) = worktree {
            arguments["worktree"] = json!(worktree);
        }
        let (booked, is_error) = server.answer(id, "schedule", arguments);
        assert!(!is_error, "{name}: {booked}");
    }
    server.close();
    let rows = loop_rows(&env);
    let instances = loop_instances(&env).0;
    // Targets are trimmed when stored.
    assert_eq!(rows["to-agent"]["target"].as_str(), Some("worker"));
    assert_eq!(rows["to-crew"]["target"].as_str(), Some("forge"));
    // An agent or team booked in a worktree passes `--existing` (once even when `existing: true`),
    // so a fire meeting the closed worktree an earlier fire left is not refused; one booked
    // without a worktree carries no `--existing`.
    for (name, args) in [
        ("to-agent", vec!["--prompt=- Review the changes"]),
        (
            "to-builder",
            vec!["--existing", "--prompt=- Review the changes"],
        ),
        ("to-builder-fresh", vec!["--existing", "--prompt=go"]),
        (
            "to-crew",
            vec![
                "--existing",
                "--description=- daily crew",
                "--",
                "- ship it",
            ],
        ),
        (
            "to-resting",
            vec!["--stay=10m", "--timeout=4h", "--prompt=go"],
        ),
        (
            "to-timed-crew",
            vec!["--existing", "--timeout=4h", "--", "ship"],
        ),
        ("to-flag-agent", vec!["--prompt=--neon -w now"]),
        ("to-flag-team", vec!["--existing", "--", "--neon -w now"]),
    ] {
        assert_eq!(
            rows[name]["args"],
            toml::Value::from(args),
            "{name}: {:?}",
            rows[name]
        );
    }
    let once_team = &instances["to-once-team"];
    assert_eq!(once_team.target.as_deref(), Some("forge"));
    assert_eq!(once_team.args, vec!["--existing", "--", "ship once"]);
    assert_eq!(once_team.worktree.as_deref(), Some("once"));
    let once_seat = &instances["to-once-seat"];
    assert_eq!(once_seat.target.as_deref(), Some("forge.coder"));
    assert_eq!(once_seat.args, vec!["--prompt=ship once seat"]);
    assert_eq!(once_seat.worktree, None);
    for (name, flag, row) in [
        ("to-once-team", "--team", once_team),
        ("to-once-seat", "--agent", once_seat),
    ] {
        let worktree = row.worktree.as_deref().map(|name| ["-w", name]);
        let check = env
            .rimz()
            .args([
                "loop",
                "add",
                &format!("check-{name}"),
                flag,
                row.target.as_deref().unwrap(),
            ])
            .args(worktree.iter().flatten())
            .args(["--cron", "0 * * * *", "--"])
            .args(&row.args)
            .output()
            .unwrap();
        assert!(check.status.success(), "{name} {:?}: {check:?}", row.args);
    }
    for (name, flag) in [
        ("to-agent", "--agent"),
        ("to-builder", "--agent"),
        ("to-builder-fresh", "--agent"),
        ("to-crew", "--team"),
        ("to-workflow", "--workflow"),
        ("to-resting", "--agent"),
        ("to-timed-crew", "--team"),
        ("to-flag-agent", "--agent"),
        ("to-flag-team", "--team"),
    ] {
        let row = rows[name].as_table().unwrap();
        let tail: Vec<&str> = row
            .get("args")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .map(|word| word.as_str().unwrap())
            .collect();
        let check = format!("check-{name}");
        let worktree = row
            .get("worktree")
            .map(|name| ["-w", name.as_str().unwrap()]);
        let output = env
            .rimz()
            .args(["loop", "add", &check, flag, row["target"].as_str().unwrap()])
            .args(worktree.iter().flatten())
            .args(["--cron", "0 * * * *", "--"])
            .args(&tail)
            .output()
            .unwrap();
        assert!(output.status.success(), "{name} {tail:?}: {output:?}");
    }
}

/// A booking carrying `cwd`, `name`, and `description` resolves relative `cwd` at the call,
/// resolves a usage-window condition's provider lookup, stores the checkout it was booked from,
/// and stores a row `rimz loop add` accepts.
#[test]
fn a_schedule_carrying_cwd_name_and_description_stores_a_row_the_command_accepts() {
    let env = schedule_room();
    env.install_agent_hooks("claude");
    crate::common::wait::publish_claude_5h(&env, 10);
    let sub = env.project_root.join("nested-dir");
    std::fs::create_dir_all(&sub).unwrap();
    let expected_cwd = std::fs::canonicalize(&sub).unwrap();

    let mut server = serve_as_agent(&env);
    server.initialize();
    let (booked, is_error) = server.answer(
        1,
        "schedule",
        json!({
            "name": "full-agent",
            "trigger": "when",
            "value": "window.5h.left>=40",
            "tool": "agent",
            "arguments": {
                "profile": "worker",
                "prompt": "check the queue",
                "cwd": "nested-dir",
                "name": "helper",
                "description": "- nightly check",
            },
        }),
    );
    assert!(!is_error, "{booked}");
    // A repeating booking without `overlap` names `arguments.prompt` in its idle note.
    let (repeating, is_error) = server.answer(
        2,
        "schedule",
        json!({
            "name": "idle-note",
            "trigger": "cron",
            "value": "0 * * * *",
            "worktree": "crew",
            "tool": "team",
            "arguments": {"team": "forge", "prompt": "keep shipping"},
        }),
    );
    assert!(!is_error, "{repeating}");
    let warnings = repeating["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|line| line.as_str().unwrap_or("").contains("`arguments.prompt`")),
        "{repeating}"
    );
    // A `stay: false` agent closes itself, so no idle agent holds a later fire.
    let (one_task, is_error) = server.answer(
        3,
        "schedule",
        json!({
            "name": "one-task",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "check once", "stay": false},
        }),
    );
    assert!(!is_error, "{one_task}");
    assert!(
        one_task["warnings"]
            .as_array()
            .is_none_or(|warnings| warnings
                .iter()
                .all(|line| !line.as_str().unwrap_or("").contains("left idle"))),
        "{one_task}"
    );
    server.close();

    let instances = loop_instances(&env).0;
    let full = &instances["full-agent"];
    assert_eq!(
        full.provider.as_ref().map(|kind| kind.as_str()),
        Some("claude"),
        "{full:?}"
    );
    let tail: Vec<&str> = full.args.iter().map(String::as_str).collect();
    let expected_cwd_flag = format!("--cwd={}", expected_cwd.display());
    assert!(
        tail.contains(&expected_cwd_flag.as_str()),
        "expected {expected_cwd_flag} in {tail:?}"
    );
    assert!(tail.contains(&"--name=helper"), "{tail:?}");
    assert!(tail.contains(&"--description=- nightly check"), "{tail:?}");

    let output = env
        .rimz()
        .args([
            "loop",
            "add",
            "check-full",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--",
        ])
        .args(&tail)
        .output()
        .unwrap();
    assert!(output.status.success(), "{tail:?}: {output:?}");

    // From a linked worktree, a booking with no place of its own (`worktree` or `cwd`) fires in
    // that worktree, and none warns of the project root.
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "rimz@example.test"],
        &["config", "user.name", "RimZ Test"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        crate::common::git::git(&env.project_root, args);
    }
    let made = env
        .rimz()
        .args(["worktree", "new", "side"])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let side = env.home_root.join("project-worktrees/side");
    let mut command = crate::common::wait::agent_wait(&env);
    command.current_dir(&side).args(["mcp", "serve"]);
    let mut in_wt = McpServer::spawn(command);
    in_wt.initialize();
    let (placed, is_error) = in_wt.answer(
        1,
        "schedule",
        json!({
            "name": "placed-cwd",
            "trigger": "at",
            "value": "10m",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "go", "cwd": "."},
        }),
    );
    assert!(!is_error, "{placed}");
    assert!(
        placed.get("warnings").is_none(),
        "placed booking should not warn about project root: {placed}"
    );
    let (unplaced, is_error) = in_wt.answer(
        2,
        "schedule",
        json!({
            "name": "unplaced",
            "trigger": "at",
            "value": "10m",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "go"},
        }),
    );
    assert!(!is_error, "{unplaced}");
    assert!(unplaced.get("warnings").is_none(), "{unplaced}");
    in_wt.close();
    assert_eq!(
        loop_instances(&env).0["unplaced"].dir,
        Some(std::fs::canonicalize(&side).unwrap())
    );
}

/// A shell booking stores its command as `sh -c` in the checkout its `cwd` names, under its own
/// `timeout` or else `loop.default-timeout`. A fire runs it there, and a fire past its time limit
/// is killed and fails as timed out, which the loop log records.
#[cfg(unix)]
#[test]
fn a_shell_booking_runs_its_command_in_its_checkout_under_its_time_limit() {
    use crate::loop_schedule::{run_mark, wait_for_loop_report_after};
    use rimz::harness::schedule::run_log::LoopRunResult;

    let env = schedule_room();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "rimz@example.test"],
        &["config", "user.name", "RimZ Test"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        crate::common::git::git(&env.project_root, args);
    }
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::ids::MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "shell",
    );
    let set = env
        .rimz()
        .args(["config", "set", "loop.default-timeout", "45m"])
        .output()
        .unwrap();
    assert!(set.status.success(), "{set:?}");
    let checkout = env.project_root.join("sub");
    std::fs::create_dir(&checkout).unwrap();
    let seen = env.home_root.join("seen");
    let command = format!("pwd > '{}' < /dev/null", seen.display());
    let placed_seen = env.home_root.join("placed-seen");
    let placed = format!("pwd > '{}' < /dev/null", placed_seen.display());
    let mut server = serve_as_agent(&env);
    server.initialize();
    for (id, name, arguments, worktree) in [
        (
            1,
            "where",
            json!({"command": command, "cwd": "sub", "label": "check the checkout"}),
            None,
        ),
        (
            2,
            "slow",
            json!({"command": "sleep 30", "timeout": "1s"}),
            None,
        ),
        (3, "placed", json!({"command": placed}), Some("deps")),
    ] {
        let mut call = json!({"name": name, "trigger": "cron", "value": "0 0 1 1 *",
                              "tool": "shell", "arguments": arguments});
        if let Some(worktree) = worktree {
            call["worktree"] = json!(worktree);
        }
        let (booked, is_error) = server.answer(id, "schedule", call);
        assert!(!is_error, "{name}: {booked}");
    }
    server.close();
    let rows = loop_rows(&env);
    let row = |name: &str| rows[name].as_table().unwrap().clone();
    let words = |row: &toml::Table| -> Vec<String> {
        row["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|word| word.as_str().unwrap().to_owned())
            .collect()
    };
    let here = row("where");
    assert_eq!(here["kind"].as_str(), Some("shell"), "{here:?}");
    assert_eq!(words(&here), ["sh", "-c", command.as_str()], "{here:?}");
    assert_eq!(here["timeout"].as_str(), Some("45m"), "{here:?}");
    assert_eq!(
        here["label"].as_str(),
        Some("check the checkout"),
        "{here:?}"
    );
    assert_eq!(
        here["dir"].as_str().map(std::path::Path::new),
        Some(checkout.as_path()),
        "{here:?}"
    );
    let slow = row("slow");
    assert_eq!(words(&slow), ["sh", "-c", "sleep 30"], "{slow:?}");
    assert_eq!(slow["timeout"].as_str(), Some("1s"), "{slow:?}");

    let fire = |name: &str| {
        let before = run_mark(&env, name);
        let output = env.rimz().args(["loop", "run", name]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        wait_for_loop_report_after(&env, name, before)
    };
    assert_eq!(fire("where").result, LoopRunResult::Completed);
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap().trim_end(),
        checkout.to_str().unwrap()
    );
    let placed_row = row("placed");
    assert_eq!(
        placed_row["worktree"].as_str(),
        Some("deps"),
        "{placed_row:?}"
    );
    assert_eq!(
        words(&placed_row),
        ["sh", "-c", placed.as_str()],
        "{placed_row:?}"
    );
    assert_eq!(fire("placed").result, LoopRunResult::Completed);
    let owned = rimz::worktree::discover_owned(&env.project_root).unwrap();
    let tree = owned
        .iter()
        .find(|tree| tree.marker.name == "deps")
        .unwrap_or_else(|| panic!("the fire makes its worktree: {owned:?}"));
    assert_eq!(
        std::fs::canonicalize(std::fs::read_to_string(&placed_seen).unwrap().trim_end()).unwrap(),
        std::fs::canonicalize(&tree.marker.worktree_path).unwrap(),
        "the command runs in the booking's worktree"
    );
    let timed_out = fire("slow");
    assert!(
        timed_out
            .check
            .as_ref()
            .is_some_and(|check| check.timed_out),
        "{timed_out:?}"
    );
    let logs = env.rimz().args(["loop", "logs", "slow"]).output().unwrap();
    let logs = String::from_utf8_lossy(&logs.stdout);
    assert!(logs.starts_with("✗ failed (timeout) · "), "{logs}");
    assert!(
        logs.contains("│ the call ran past its timeout of 1s\n"),
        "{logs}"
    );
}

/// Each fire of a booking messages its booker once, naming the booking, with a command's outcome
/// in the `shell` tool's wording, and `on` keeps only the outcomes it names. A molted booker gets
/// the message at its successor, found by launch id; an ended one gets nothing queued, while the
/// loop log still records the fire.
#[cfg(target_os = "linux")]
#[test]
fn each_fire_of_a_booking_messages_its_booker_while_it_lives() {
    use crate::loop_schedule::{run_mark, wait_for_loop_report_after};
    use rimz::harness::schedule::run_log::LoopRunResult;

    let env = schedule_room();
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::ids::MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "shell",
    );
    let mut server = serve_as_agent(&env);
    server.initialize();
    for (id, name, command, on) in [
        (1, "passes", "true", None),
        (2, "breaks", "exit 3", None),
        (3, "passes-quietly", "true", Some("fail")),
        (4, "breaks-quietly", "exit 3", Some("success")),
    ] {
        let mut call = json!({"name": name, "trigger": "cron", "value": "0 0 1 1 *",
                              "tool": "shell", "arguments": {"command": command}});
        if let Some(on) = on {
            call["on"] = json!(on);
        }
        let (booked, is_error) = server.answer(id, "schedule", call);
        assert!(!is_error, "{name}: {booked}");
    }
    server.close();
    let reports = || -> Vec<(String, String)> {
        env.store()
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| message.text.starts_with("schedule:"))
            .map(|message| (message.agent_id.to_string(), message.text))
            .collect()
    };
    let fire = |name: &str| {
        let before = run_mark(&env, name);
        let reported = reports().len();
        env.rimz().args(["loop", "run", name]).output().unwrap();
        let row = wait_for_loop_report_after(&env, name, before);
        let run = row.run_id.as_deref().expect("a run report names its run");
        crate::common::wait::wait_for_workflow_run_to_exit(&env, run);
        (row.result, reports().split_off(reported))
    };

    let (result, sent) = fire("passes");
    assert_eq!(result, LoopRunResult::Completed);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "provider-session", "{sent:?}");
    assert!(
        sent[0].1.starts_with("schedule:passes · exit 0 after "),
        "{sent:?}"
    );
    let (result, sent) = fire("breaks");
    assert_eq!(result, LoopRunResult::Failed);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].1.starts_with("schedule:breaks · exit 3 after "),
        "{sent:?}"
    );
    for name in ["passes-quietly", "breaks-quietly"] {
        let (_, sent) = fire(name);
        assert_eq!(sent, [], "{name}");
    }

    end_session(&env, "provider-session");
    crate::common::wait::register_agent(
        &env,
        "successor-session",
        "launch-session",
        "planner",
        rimz::agents::LaunchParams::default(),
    );
    let (_, sent) = fire("passes");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "successor-session", "{sent:?}");

    end_session(&env, "successor-session");
    let (result, sent) = fire("breaks");
    assert_eq!(
        result,
        LoopRunResult::Failed,
        "the loop log records the fire"
    );
    assert_eq!(sent, [], "an ended booker is sent nothing");
}

/// A workflow fire's end reaches its booker once its run is collected, in the starter report's
/// wording under the booking's id.
#[cfg(target_os = "linux")]
#[test]
fn a_workflow_fire_messages_its_booker_when_its_run_ends() {
    use crate::loop_schedule::{run_mark, wait_for_loop_report_after};
    use rimz::harness::schedule::run_log::LoopRunResult;

    let env = schedule_room();
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::ids::MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "flow",
    );
    deploy_workflow(
        &env,
        "quick",
        "export const meta = { name: 'quick', description: 'ends' }\n\
         export default async function () {\n\
           await shell({ command: 'true', timeout: '5m' })\n\
           return 'ok'\n\
         }\n",
    );
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (booked, is_error) = server.answer(
        1,
        "schedule",
        json!({"name": "flow", "trigger": "cron", "value": "0 0 1 1 *", "tool": "workflow",
               "arguments": {"name": "quick"}}),
    );
    assert!(!is_error, "{booked}");
    server.close();
    let before = run_mark(&env, "flow");
    let fired = env.rimz().args(["loop", "run", "flow"]).output().unwrap();
    assert!(fired.status.success(), "{fired:?}");
    let row = wait_for_loop_report_after(&env, "flow", before);
    assert_eq!(row.result, LoopRunResult::Completed, "{row:?}");
    let sent = || -> Vec<(String, String)> {
        env.store()
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| message.text.starts_with("schedule:flow\n"))
            .map(|message| (message.agent_id.to_string(), message.text))
            .collect()
    };
    // The process that collects the run queues the message after its row lands.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while sent().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let sent = sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "provider-session", "{sent:?}");
}

/// A booking fires where it was booked: the same `when` booked from the project root and from a
/// linked worktree stores each checkout as its row's `dir` and reads each one; `arguments.cwd`
/// moves `dir` and the `when` scope for `workflow` and `shell` bookings while `agent` keeps the
/// booking checkout; and a booking whose checkout is gone by its fire fails that fire with no
/// fallback to the root, and its booker is told of the failure.
#[cfg(unix)]
#[test]
fn a_booking_reads_and_fires_in_the_checkout_it_was_booked_from() {
    let env = schedule_room();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "rimz@example.test"],
        &["config", "user.name", "RimZ Test"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        crate::common::git::git(&env.project_root, args);
    }
    let made = env
        .rimz()
        .args(["worktree", "new", "side"])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let side = std::fs::canonicalize(env.home_root.join("project-worktrees/side")).unwrap();
    let root = std::fs::canonicalize(&env.project_root).unwrap();
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        rimz::ids::MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "where",
    );
    std::fs::create_dir_all(runtime.lane_path("pr-state.json").parent().unwrap()).unwrap();
    let path = |dir: &std::path::Path| dir.to_string_lossy().into_owned();
    std::fs::write(
        runtime.lane_path("pr-state.json"),
        json!({
            "branch_ci": {},
            "path_repos": {path(&root): "repo", path(&side): "repo"},
            "repos": {"repo": {
                "ok": true,
                "refreshed_at_ms": jiff::Timestamp::now().as_millisecond() + 3_600_000,
            }},
            "states": {path(&root): {"state": "merged"}, path(&side): {"state": "open"}},
        })
        .to_string(),
    )
    .unwrap();
    deploy_workflow(
        &env,
        "triage",
        "export const meta = { name: 'triage', description: 'noop' }\n\
         export default async function () { return 'ok' }\n",
    );
    let gone = side.join("gone");
    std::fs::create_dir(&gone).unwrap();
    let book = |dir: &std::path::Path, name: &str, tool: &str, value: &str, arguments: Value| {
        let trigger = if value.contains('=') { "when" } else { "cron" };
        let mut command = crate::common::wait::agent_wait(&env);
        command.current_dir(dir).args(["mcp", "serve"]);
        let mut server = McpServer::spawn(command);
        server.initialize();
        let (booked, is_error) = server.answer(
            1,
            "schedule",
            json!({"name": name, "trigger": trigger, "value": value, "tool": tool,
                   "arguments": arguments}),
        );
        server.close();
        assert!(!is_error, "{name}: {booked}");
        assert!(booked.get("warnings").is_none(), "{name}: {booked}");
    };
    let worker = json!({"profile": "worker", "prompt": "go"});
    book(&root, "at-root", "agent", "pr=merged", worker.clone());
    book(&side, "at-side", "agent", "pr=merged", worker);
    book(
        &side,
        "in-gone",
        "shell",
        "0 0 1 1 *",
        json!({"command": "touch fired", "cwd": "gone"}),
    );
    // From a subdirectory, a booking reads and fires in its checkout; a shell `cwd` stays where
    // the command runs, and its `when` reads that directory's checkout.
    let pkg = side.join("pkg");
    std::fs::create_dir(&pkg).unwrap();
    let here = json!({"command": "pwd -P > here"});
    book(
        &pkg,
        "from-pkg",
        "agent",
        "pr=merged",
        json!({"profile": "worker", "prompt": "go"}),
    );
    book(&pkg, "pkg-shell", "shell", "pr=merged", here.clone());
    book(
        &side,
        "into-pkg",
        "shell",
        "pr=merged",
        json!({"command": "pwd -P > here", "cwd": "pkg"}),
    );
    // `arguments.cwd` moves `dir` and thus the `when` condition scope for `workflow` and `shell`
    // bookings (reading `root`'s merged PR), unlike `agent` (which keeps `side`'s open PR).
    book(
        &side,
        "wf-to-root",
        "workflow",
        "pr=merged",
        json!({"name": "triage", "cwd": root}),
    );
    book(
        &side,
        "shell-to-root",
        "shell",
        "pr=merged",
        json!({"command": "true", "cwd": root}),
    );
    book(
        &side,
        "agent-to-root",
        "agent",
        "pr=merged",
        json!({"profile": "worker", "prompt": "go", "cwd": root}),
    );
    let instances = loop_instances(&env).0;
    assert_eq!(instances["at-root"].dir, Some(root.clone()));
    assert_eq!(instances["at-side"].dir, Some(side.clone()));
    assert_eq!(instances["from-pkg"].dir, Some(side.clone()));
    assert_eq!(instances["pkg-shell"].dir, Some(side.clone()));
    assert_eq!(instances["into-pkg"].dir, Some(pkg.clone()));
    assert_eq!(instances["wf-to-root"].dir, Some(root.clone()));
    assert_eq!(instances["shell-to-root"].dir, Some(root.clone()));
    assert_eq!(instances["agent-to-root"].dir, Some(side.clone()));
    let rows = loop_rows(&env);
    assert_eq!(
        rows["in-gone"]["dir"].as_str().map(std::path::Path::new),
        Some(gone.as_path())
    );
    let show = |name: &str| {
        let output = env.rimz().args(["loop", "show", name]).output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    for (name, reading) in [
        ("at-root", "✓ merged"),
        ("at-side", "· open"),
        ("from-pkg", "· open"),
        ("pkg-shell", "· open"),
        ("into-pkg", "· open"),
        ("wf-to-root", "✓ merged"),
        ("shell-to-root", "✓ merged"),
        ("agent-to-root", "· open"),
    ] {
        let shown = show(name);
        assert!(
            shown.contains(&format!("\n    pr=merged   {reading}\n")),
            "{name}: {shown}"
        );
    }
    for (name, ran_in) in [("pkg-shell", &side), ("into-pkg", &pkg)] {
        let before = crate::loop_schedule::run_mark(&env, name);
        let fired = env.rimz().args(["loop", "run", name]).output().unwrap();
        assert!(fired.status.success(), "{name}: {fired:?}");
        let ran = crate::loop_schedule::wait_for_loop_report_after(&env, name, before);
        assert_eq!(
            ran.result,
            rimz::harness::schedule::run_log::LoopRunResult::Completed,
            "{name}: {ran:?}"
        );
        assert_eq!(
            std::fs::read_to_string(ran_in.join("here"))
                .unwrap()
                .trim_end(),
            ran_in.to_str().unwrap(),
            "{name}"
        );
    }

    std::fs::remove_dir(&gone).unwrap();
    let fired = env
        .rimz()
        .args(["loop", "run", "in-gone"])
        .output()
        .unwrap();
    let logs = env
        .rimz()
        .args(["loop", "logs", "in-gone"])
        .output()
        .unwrap();
    let logs = String::from_utf8_lossy(&logs.stdout);
    assert!(!fired.status.success(), "{fired:?}");
    assert!(logs.starts_with("✗ error · "), "{logs}");
    assert!(
        logs.contains(&format!(
            "│ task checkout {}: No such file or directory (os error 2)\n",
            gone.display()
        )),
        "{logs}"
    );
    assert!(!root.join("fired").exists() && !side.join("fired").exists());
    let told: Vec<String> = env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .filter(|text| text.starts_with("schedule:in-gone"))
        .collect();
    assert_eq!(
        told,
        [format!(
            "schedule:in-gone · error\ntask checkout {}: No such file or directory (os error 2)",
            gone.display()
        )]
    );
}

/// A booking from an agent whose start directory lies outside the room's repository fires in
/// the booking's room: the fire's launch runs in the booked directory under the room's pin.
#[cfg(unix)]
#[test]
fn a_fire_acts_in_the_booking_room_whatever_its_directory() {
    use std::os::unix::fs::PermissionsExt;

    let env = schedule_room();
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::ids::MuxName::Zellij,
        &workspace.session_name,
        "away",
    );
    let outside = env.home_root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let outside = std::fs::canonicalize(&outside).unwrap();
    let mut command = crate::common::wait::agent_wait(&env);
    command
        .current_dir(&outside)
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ))
        .args(["mcp", "serve"]);
    let mut server = McpServer::spawn(command);
    server.initialize();
    let (booked, is_error) = server.answer(
        1,
        "schedule",
        json!({"name": "away", "trigger": "cron", "value": "0 0 1 1 *", "tool": "agent",
               "arguments": {"profile": "worker", "prompt": "go"}}),
    );
    server.close();
    assert!(!is_error, "{booked}");
    let seen = env.home_root.join("away-seen");
    let wrapper = env.home_root.join("rimz-away");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh
case \"$1\" in agents) ;; *) exec {real:?} \"$@\";; esac
\
             echo \"$(pwd -P) ${{RIMZ_PROJECT_ROOT-unset}} ${{RIMZ_WORKSPACE_ID-unset}}\" > {seen:?}
",
            real = env.rimz_bin().display().to_string(),
            seen = seen.display().to_string(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let fired = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "run", "away"])
        .output()
        .unwrap();
    assert!(fired.status.success(), "{fired:?}");
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap().trim_end(),
        format!(
            "{} {} {}",
            outside.display(),
            workspace.project_root.display(),
            workspace.workspace_id
        )
    );
}

/// A repeating `when` booking with `for` stores a row whose trigger and launch, read back as
/// `rimz loop add` flags, pass the command's own checks.
#[test]
fn a_when_booking_stores_a_row_the_command_accepts() {
    let env = schedule_room();
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (booked, is_error) = server.answer(
        1,
        "schedule",
        json!({"name": "on-green", "trigger": "when", "value": "ci=passed",
               "repeat": true, "overlap": "replace", "tool": "agent",
               "arguments": {"profile": "worker", "prompt": "fix it"}}),
    );
    assert!(!is_error, "{booked}");
    server.close();
    let rows = loop_rows(&env);
    let text = |row: &toml::Table, key: &str| row[key].as_str().unwrap().to_owned();
    let row = rows["on-green"].as_table().unwrap();
    assert_eq!(row["when"], toml::Value::from(vec!["ci=passed"]), "{row:?}");
    assert_eq!(row["repeat"], toml::Value::from(true), "{row:?}");
    let tail: Vec<&str> = row["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|word| word.as_str().unwrap())
        .collect();
    let output = env
        .rimz()
        .args(["loop", "add", "check-on-green", "--agent"])
        .arg(row["target"].as_str().unwrap())
        .args(["--when", row["when"][0].as_str().unwrap()])
        .args(["--repeat", "--overlap", &text(row, "overlap"), "--"])
        .args(&tail)
        .output()
        .unwrap();
    assert!(output.status.success(), "{tail:?}: {output:?}");
}

/// Each refusal of `rimz loop add` and of a fire reaches the caller in the tool's own terms,
/// and nothing is booked.
#[test]
fn the_schedule_tool_refuses_what_the_command_refuses() {
    let env = schedule_room();
    let mut server = serve_as_agent(&env);
    server.initialize();
    let agent = json!({"profile": "worker", "prompt": "go"});
    let held = |extra: Value| {
        let mut workflow = json!({"name": "held"});
        workflow
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        workflow
    };
    let cases = [
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "repeat": true, "tool": "agent", "arguments": agent}),
            "invalid arguments: `repeat` takes a `when` trigger".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "at", "value": "1h", "overlap": "queue", "tool": "agent", "arguments": agent}),
            "invalid arguments: `overlap` takes a repeating trigger".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "at", "value": "0s", "tool": "agent", "arguments": agent}),
            "invalid arguments: `value`: `0s` is neither a delay above zero (`30m`, `2h`) nor a \
             clock time (`HH:MM`, `<weekday> HH:MM`, or `YYYY-MM-DD HH:MM`)"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "at", "value": "9999999999d", "tool": "agent", "arguments": agent}),
            "`at` `9999999999d` is neither a delay above zero (`30m`, `2h`) nor a clock time \
             (`HH:MM`, `YYYY-MM-DD HH:MM`, or `<weekday> HH:MM`)"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "at", "value": "soon", "tool": "agent", "arguments": agent}),
            "invalid arguments: `value`: `soon` is neither a delay above zero (`30m`, `2h`) nor \
             a clock time (`HH:MM`, `<weekday> HH:MM`, or `YYYY-MM-DD HH:MM`)"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
                   "arguments": held(json!({"detach": true}))}),
            "invalid arguments: `arguments.detach`: a fire's run owes its task a report".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "worktree": "feat",
                   "tool": "workflow", "arguments": held(json!({"cwd": "."}))}),
            "invalid arguments: `arguments` (with top-level `worktree`): give at most one of `worktree` and `cwd`"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
                   "arguments": held(json!({"cwd": ""}))}),
            "invalid arguments: `arguments`: `cwd` is blank".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
                   "arguments": held(json!({"cwd": "a\u{0}b"}))}),
            "invalid arguments: `arguments.cwd` holds a NUL character, which a fire's launch \
             cannot pass"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
                   "arguments": held(json!({"worktree": "feat"}))}),
            "invalid arguments: `arguments.worktree`: pass top-level `worktree` instead".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "worker", "prompt": "go", "worktree": "feat"}}),
            "invalid arguments: `arguments.worktree`: pass top-level `worktree` instead".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "at", "value": "5m", "tool": "team",
                   "arguments": {"team": "forge", "prompt": "go"}}),
            "invalid arguments: `arguments` (with top-level `worktree`): missing field `worktree`"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "worktree": "crew", "tool": "team",
                   "arguments": {"team": "forge#crew", "prompt": "go"}}),
            "invalid arguments: `arguments.team` cannot include `#lane`; pass top-level `worktree` instead"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "worktree": "crew", "tool": "team",
                   "arguments": {"team": "ghost", "prompt": "go"}}),
            "unknown team `ghost`".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "forge", "prompt": "go"}}),
            "`arguments.profile` `forge` is a team; book it with `tool` `team`".to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "claude,true", "prompt": "go"}}),
            "`arguments.profile` `claude,true` names more than one cell; name one agent profile"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "true", "prompt": "go"}}),
            "`arguments.profile` `true` names a command, not an agent; name an agent profile"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "worktree": "-probe",
                   "tool": "workflow", "arguments": held(json!({}))}),
            "invalid arguments: `worktree` starts with `-`, which a fire's launch reads as a flag"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
                   "arguments": {"name": "-nightly"}}),
            "invalid arguments: `arguments.name` starts with `-`, which a fire's launch reads as a flag"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "worktree": "crew", "tool": "team",
                   "arguments": {"team": "-nightly", "prompt": "ship it"}}),
            "invalid arguments: `arguments.team` starts with `-`, which a fire's launch reads as \
             a flag"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "worker", "prompt": "go\u{0}"}}),
            "invalid arguments: `arguments.prompt` holds a NUL character, which a fire's launch \
             cannot pass"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "worktree": "crew", "tool": "team",
                   "arguments": {"team": "forge", "prompt": "go\u{0}"}}),
            "invalid arguments: `arguments.prompt` holds a NUL character, which a fire's launch \
             cannot pass"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
                   "arguments": held(json!({"timeout": "1h\u{0}"}))}),
            "invalid arguments: `arguments`: `timeout`: unknown duration unit `h\u{0}`; use s/m/h/d"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "logs", "prompt": "go"}}),
            "invalid arguments: `arguments.profile` `logs` is a `rimz agents` verb, which a \
             fire's launch reads in place of a profile"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "worker", "prompt": "go", "name": "bad name"}}),
            "`arguments.name`: invalid agent name `bad name`; use ASCII letters, numbers, and `-`"
                .to_owned(),
        ),
        (
            json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
                   "arguments": {"profile": "forge.coder", "prompt": "go", "stay": false}}),
            "`arguments.profile` `forge.coder` is a seat of team `forge`; with `stay: false` a \
             fire runs one agent outside any team, so book it with `stay: true` or book the team \
             with `tool` `team`"
                .to_owned(),
        ),
    ];
    let mut mismatches = Vec::new();
    for (id, (arguments, expected)) in (1..).zip(cases) {
        let (failure, is_error) = server.answer(id, "schedule", arguments.clone());
        if !is_error {
            mismatches.push(format!("case {id} accepted: {failure}"));
        } else if failure["error"] != json!(expected) {
            mismatches.push(format!(
                "case {id}: got {:?}, wanted {expected:?}",
                failure["error"]
            ));
        }
    }
    assert_eq!(mismatches, Vec::<String>::new());

    let (failure, is_error) = server.answer(
        98,
        "schedule",
        json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
               "arguments": {"profile": "worker", "prompt": "go", "cwd": "no-such-dir"}}),
    );
    assert!(is_error, "{failure}");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .starts_with("no directory "),
        "{failure}"
    );
    let (failure, is_error) = server.answer(
        102,
        "schedule",
        json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
               "arguments": {"name": "held", "cwd": "no-such-dir"}}),
    );
    assert!(is_error, "{failure}");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .starts_with("no directory "),
        "{failure}"
    );
    let (failure, is_error) = server.answer(
        99,
        "schedule",
        json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "agent",
               "arguments": {"profile": "worker", "prompt": "go", "from_pr": "not-a-pr"}}),
    );
    assert!(is_error, "{failure}");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid arguments: `arguments`: unknown field `from_pr`"),
        "{failure}"
    );
    let (failure, is_error) = server.answer(
        100,
        "schedule",
        json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "tool": "workflow",
               "arguments": {"name": "ghost"}}),
    );
    assert!(is_error, "{failure}");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .starts_with("ghost: no workflow of that name in "),
        "{failure}"
    );
    // A team's fire reads the machine config strictly, so a config it cannot load is refused
    // at booking rather than at every fire.
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents
",
    )
    .unwrap();
    let (failure, is_error) = server.answer(
        101,
        "schedule",
        json!({"name": "bad", "trigger": "cron", "value": "0 * * * *", "worktree": "crew", "tool": "team",
               "arguments": {"team": "forge", "prompt": "go"}}),
    );
    assert!(is_error, "{failure}");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .starts_with("the machine config does not load, so a team's fire cannot launch: "),
        "{failure}"
    );
    assert!(loop_rows(&env).is_empty(), "{:?}", loop_rows(&env));
    assert!(
        loop_instances(&env).0.is_empty(),
        "{:?}",
        loop_instances(&env).0
    );
    server.close();
}

/// Padded path components (`" . "`, `" .. "`) are not trimmed into local workflow directories:
/// the checked string is looked up as a deployed name, refused when absent, and nothing is booked.
#[test]
fn a_schedule_refuses_padded_path_workflow_names() {
    let env = schedule_room();
    std::fs::write(env.project_root.join("workflow.js"), HELD_WORKFLOW).unwrap();
    std::fs::write(
        env.project_root.parent().unwrap().join("workflow.js"),
        HELD_WORKFLOW,
    )
    .unwrap();
    let mut server = serve_as_agent(&env);
    server.initialize();
    for (id, padded) in [(1, " . "), (2, " .. ")] {
        let (failure, is_error) = server.answer(
            id,
            "schedule",
            json!({
                "name": "bad-wf",
                "trigger": "cron",
                "value": "0 * * * *",
                "tool": "workflow",
                "arguments": {"name": padded},
            }),
        );
        assert!(is_error, "{padded:?} was accepted: {failure}");
        assert!(
            failure["error"]
                .as_str()
                .unwrap()
                .contains("no workflow of that name in "),
            "{padded:?}: {failure}"
        );
    }
    assert!(loop_rows(&env).is_empty(), "{:?}", loop_rows(&env));
    assert!(
        loop_instances(&env).0.is_empty(),
        "{:?}",
        loop_instances(&env).0
    );
    server.close();
}

/// A scoped caller's `arguments.cwd` under `/tmp` is stored as its host temp unit, so a fire
/// (which runs without the caller's mount view) runs in the directory the caller meant.
#[cfg(target_os = "linux")]
#[test]
fn a_scoped_callers_schedule_cwd_stores_the_host_temp_unit() {
    use crate::common::CommandTimeoutExt as _;

    if let Err(err) = rimz::sandbox::preflight() {
        crate::common::skip(&format!("bubblewrap unusable: {err}"));
        return;
    }
    let env = schedule_room();
    let cfg = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "[agents]\nisolation = \"scoped\"\n").unwrap();
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let unit = env.store().paths().temp_unit_dir(Some("planner"));
    std::fs::create_dir_all(&unit).unwrap();
    let expected_host = std::fs::canonicalize(&unit).unwrap();

    let shims = env.home_root.join("scoped-schedule-shims");
    let mcp_out = env.project_root.join("mcp.out");
    let mcp_err = env.project_root.join("mcp.err");
    let mcp_refusal = env.project_root.join("mcp-refusal.out");
    crate::common::write_path_shim(
        &shims,
        "claude",
        &format!(
            r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
{mcp_call}
mcp_call "$RIMZ_TEST_MCP_OUT" "$RIMZ_TEST_MCP_ERR" \
  '{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"schedule","arguments":{{"name":"scoped-cwd","trigger":"at","value":"10m","tool":"agent","arguments":{{"profile":"worker","prompt":"go","cwd":"/tmp"}}}}}}}}'
mcp_call "$RIMZ_TEST_MCP_REFUSAL" /dev/null \
  '{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"agent","arguments":{{"profile":"worker","prompt":"go"}}}}}}' \
  env -u RIMZ_HOST_RELAY
"#,
            mcp_call = crate::common::SHIM_MCP_CALL_FN,
        ),
    );

    let mut request = rimz::harness::launch::ExecRequest::bare_launch(
        rimz::ids::AgentKind::new_unchecked("claude"),
        vec![],
    );
    request.identity.launch_id = Some("launch-session".into());
    request.identity.name = Some("planner".into());

    let mut command = env.rimz();
    command
        .args(crate::common::exec_args(&env, &request))
        .env(
            "SHELL",
            crate::common::write_fake_login_shell(&env, "scoped-schedule-shell", &[]),
        )
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("RIMZ_TEST_MCP_OUT", &mcp_out)
        .env("RIMZ_TEST_MCP_ERR", &mcp_err)
        .env("RIMZ_TEST_MCP_REFUSAL", &mcp_refusal)
        .env(
            "SHELL",
            crate::common::write_fake_login_shell(&env, "scoped-schedule-sh", &[]),
        )
        .env(
            "PATH",
            format!(
                "{}:{}",
                shims.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
    let output = command
        .bounded_output_within(crate::common::SHIM_MCP_COMMAND_TIMEOUT)
        .unwrap();
    assert!(
        output.status.success(),
        "scoped exec wrapper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let mcp_lines = std::fs::read_to_string(&mcp_out).unwrap();
    let reply = mcp_lines
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|msg| msg["id"] == 2)
        .unwrap_or_else(|| {
            panic!(
                "missing MCP schedule response; stdout={mcp_lines} stderr={}",
                std::fs::read_to_string(&mcp_err).unwrap_or_default()
            )
        });
    assert_ne!(reply["result"]["isError"], true, "{reply}");

    let instances = loop_instances(&env).0;
    let row = &instances["scoped-cwd"];
    let expected_flag = format!("--cwd={}", expected_host.display());
    assert!(
        row.args.contains(&expected_flag),
        "expected {expected_flag} in {:?}",
        row.args
    );

    // An MCP refusal from an unrelayed view prints its error sentence once and carries the restart
    // hint.
    let refusal_lines = std::fs::read_to_string(&mcp_refusal).unwrap();
    let refusal = refusal_lines
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|msg| msg["id"] == 2)
        .unwrap_or_else(|| panic!("missing MCP refusal response: {refusal_lines}"));
    assert_eq!(refusal["result"]["isError"], true, "{refusal}");
    let body = &refusal["result"]["structuredContent"];
    let error = body["error"].as_str().unwrap_or("");
    let hint = body["hint"].as_str().unwrap_or("");
    assert!(
        error.contains("started before RimZ ran pane launches on the host"),
        "missing refusal error: {refusal}"
    );
    assert_eq!(
        error
            .matches("started before RimZ ran pane launches on the host")
            .count(),
        1,
        "MCP refusal must not double-print its error sentence: {error}"
    );
    assert!(
        hint.contains("rimz agents restart @planner"),
        "missing restart hint with handle: {refusal}"
    );
}

/// A name the caller booked is replaced; one another starter holds is refused and left as it
/// was.
#[test]
fn a_schedule_replaces_only_a_name_its_caller_booked() {
    let env = schedule_room();
    let output = env
        .rimz()
        .args([
            "loop",
            "add",
            "taken",
            "--cron",
            "0 */2 * * *",
            "--",
            "true",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut server = serve_as_agent(&env);
    server.initialize();
    let book = |name: &str, cron: &str| {
        json!({
            "name": name,
            "trigger": "cron",
            "value": cron,
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "go"},
        })
    };
    let (failure, is_error) = server.answer(1, "schedule", book("taken", "0 * * * *"));
    assert!(is_error, "{failure}");
    assert_eq!(
        failure["error"],
        json!("a schedule named `taken` exists that you did not book; choose another name")
    );
    assert_eq!(
        loop_rows(&env)["taken"]["cron"].as_str(),
        Some("0 */2 * * *")
    );
    let (_, is_error) = server.answer(2, "schedule", book("mine", "0 * * * *"));
    assert!(!is_error);
    let (again, is_error) = server.answer(3, "schedule", book("mine", "0 */3 * * *"));
    assert!(!is_error, "{again}");
    assert_eq!(
        loop_rows(&env)["mine"]["cron"].as_str(),
        Some("0 */3 * * *")
    );
    // A molt to another provider keeps the launch id, so the booking stays the caller's.
    let path = env.rimz_home().join("loop.toml");
    let mut table =
        toml::from_str::<toml::Table>(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let link = &mut table["tasks"]["mine"]["booked-by"][0];
    assert_eq!(
        link["agent_id"].as_str(),
        Some("launch-session"),
        "{link:?}"
    );
    link["kind"] = toml::Value::from("codex");
    std::fs::write(&path, toml::to_string(&table).unwrap()).unwrap();
    let (molted, is_error) = server.answer(4, "schedule", book("mine", "0 */4 * * *"));
    assert!(!is_error, "{molted}");
    assert_eq!(
        loop_rows(&env)["mine"]["cron"].as_str(),
        Some("0 */4 * * *")
    );
    server.close();
}

/// What a booking of `tool` + `arguments` in a worktree stores, launched as its fire launches it,
/// meets the worktree an earlier fire left closed and launches fresh there.
#[cfg(unix)]
fn booking_fire_launches_fresh_into_a_closed_worktree(
    kind: rimz::config::LaunchKind,
    tool: &str,
    arguments: Value,
) {
    let env = crate::agent_launch::team_worktree_launch_env();
    crate::common::wait::register_calling_agent(&env);
    let made = env
        .rimz()
        .args(["worktree", "new", "demo"])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    crate::common::trust_claude_project(&env, &env.home_root.join("project-worktrees/demo"));
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (booked, is_error) = server.answer(
        1,
        "schedule",
        json!({"name": "crew", "trigger": "cron", "value": "0 * * * *", "worktree": "demo",
               "overlap": "replace", "tool": tool, "arguments": arguments}),
    );
    assert!(!is_error, "{booked}");
    server.close();
    let row = loop_rows(&env)["crew"].as_table().unwrap().clone();
    let text = |value: &toml::Value| value.as_str().unwrap().to_owned();
    let argv = rimz::harness::schedule::TaskLaunch {
        kind,
        target: text(&row["target"]),
        worktree: row.get("worktree").map(text),
        args: row["args"].as_array().unwrap().iter().map(text).collect(),
    }
    .argv();
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let output = crate::agent_launch::launch_team_worktree(&env, &argv);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{argv:?}: {stderr}");
    assert!(!stderr.contains("work in progress"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn a_team_booking_fire_launches_fresh_into_the_worktree_an_earlier_fire_left() {
    booking_fire_launches_fresh_into_a_closed_worktree(
        rimz::config::LaunchKind::Team,
        "team",
        json!({"team": "solo", "prompt": "ship it"}),
    );
}

#[cfg(unix)]
#[test]
fn an_agent_booking_fire_launches_fresh_into_the_worktree_an_earlier_fire_left() {
    booking_fire_launches_fresh_into_a_closed_worktree(
        rimz::config::LaunchKind::Agent,
        "agent",
        json!({"profile": "worker", "prompt": "ship it"}),
    );
}

#[test]
fn an_agent_schedule_stores_harness_model_effort_and_refuses_incompatible_pair() {
    let env = schedule_room();
    crate::common::write_definition(
        &env,
        "agents",
        "opus-worker",
        "description: Opus worker\nharness: claude\nmodel: opus\ntools: []",
        "",
    );
    let mut server = serve_as_agent(&env);
    server.initialize();

    let (refused, is_error) = server.answer(
        1,
        "schedule",
        json!({
            "name": "bad-pair",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "opus-worker", "prompt": "ship it", "harness": "codex"},
        }),
    );
    assert!(is_error, "{refused}");
    let err = refused["error"].as_str().unwrap_or("");
    assert!(
        err.contains("Agent profile `opus-worker` runs `opus`, a Claude model")
            && err.contains("`harness` alone does not change the model")
            && !err.contains("--model")
            && !err.contains("--tier")
            && !err.contains("--harness"),
        "schedule must refuse harness alone at booking time in tool terms: {refused}"
    );

    let (incompatible, is_error) = server.answer(
        11,
        "schedule",
        json!({
            "name": "bad-pair-model",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {
                "profile": "opus-worker",
                "prompt": "ship it",
                "harness": "codex",
                "model": "opus",
            },
        }),
    );
    assert!(is_error, "{incompatible}");
    let err = incompatible["error"].as_str().unwrap_or("");
    assert!(
        err.contains("`opus` is a Claude model, and harness `codex` cannot run it")
            && !err.contains("--model")
            && !err.contains("--tier")
            && !err.contains("--harness"),
        "schedule must refuse incompatible harness+model at booking time in tool terms: {incompatible}"
    );

    let (booked, is_error) = server.answer(
        2,
        "schedule",
        json!({
            "name": "good-pair",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {
                "profile": "opus-worker",
                "prompt": "ship it",
                "harness": "pi",
                "model": "opus",
                "effort": "high",
            },
        }),
    );
    assert!(!is_error, "{booked}");
    server.close();

    let rows = loop_rows(&env);
    assert!(!rows.contains_key("bad-pair"), "{rows:?}");
    let args: Vec<&str> = rows["good-pair"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(args.contains(&"--harness=pi"), "{args:?}");
    assert!(args.contains(&"--model=opus"), "{args:?}");
    assert!(args.contains(&"--effort=high"), "{args:?}");
    assert!(
        !args.iter().any(|arg| arg.starts_with("--agent")),
        "booked tail must never write --agent: {args:?}"
    );
}

/// A caller at the chain limit books nothing: a fire resolves no caller, so its launch would
/// pass the limit a direct launch refuses.
#[test]
fn the_schedule_tool_refuses_a_caller_at_the_chain_limit() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent_with_launch(
        &env,
        rimz::agents::LaunchParams {
            launch_depth: Some(3),
            ..rimz::agents::LaunchParams::default()
        },
    );
    schedule_targets(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();
    let (failure, is_error) = server.answer(
        1,
        "schedule",
        json!({"name": "nightly", "trigger": "cron", "value": "0 * * * *",
               "tool": "agent", "arguments": {"profile": "worker", "prompt": "go"}}),
    );
    assert!(is_error, "{failure}");
    assert_eq!(
        failure["error"],
        json!(
            "booking refused: this agent is 3 launches deep in an agent chain, and a fire's \
             launch would exceed this workspace's maximum chain length of 3; do not retry this \
             booking"
        )
    );
    assert!(loop_rows(&env).is_empty());
    server.close();
}

/// A caller RimZ cannot identify books nothing: no one could list or stop the booking.
#[test]
fn the_schedule_tool_books_nothing_for_a_caller_it_cannot_identify() {
    let env = Env::new();
    env.record(&env.project_root);
    schedule_targets(&env);
    let mut command = env.rimz();
    command.args(["mcp", "serve"]);
    let mut stranger = McpServer::spawn(command);
    stranger.initialize();
    let (failure, is_error) = stranger.answer(
        1,
        "schedule",
        json!({"name": "nightly", "trigger": "cron", "value": "0 * * * *",
               "tool": "agent", "arguments": {"profile": "worker", "prompt": "go"}}),
    );
    assert!(is_error, "{failure}");
    assert_eq!(
        failure["error"],
        json!("booking a schedule is only available to an agent RimZ can identify")
    );
    assert!(loop_rows(&env).is_empty());
    stranger.close();
}

#[test]
fn submit_tool_stores_replaces_refuses_and_stays_scoped_to_caller() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let paths = env.state_path_for(&env.project_root);
    let now = jiff::Timestamp::now();
    let record = rimz::store::call::CallRecord {
        launch_id: "launch-session".into(),
        seats: Vec::new(),
        stay: false,
        rest_secs: None,
        rest_booked_at: None,
        answer_type: Some("{ verdict: any }".to_owned()),
        created_at: now,
        deadline: None,
        answer: None,
        asked: None,
        timed_out_at: None,
    };
    rimz::store::call::create(&paths, &record).unwrap();

    let mut server = serve_as_agent(&env);
    server.initialize();

    // Misfit fails naming the first misfit and stores nothing.
    let (misfit, is_error) = server.answer(1, "submit", json!({"answer": {"note": 1}}));
    assert!(is_error, "{misfit}");
    assert!(
        misfit["error"]
            .as_str()
            .is_some_and(|text| text.contains("lacks the required `verdict`")
                && text.contains("nothing was stored")),
        "{misfit}"
    );
    assert!(
        rimz::store::call::load(&paths, &"launch-session".into())
            .unwrap()
            .unwrap()
            .answer
            .is_none()
    );

    // First fitting answer stores with replaced: false.
    let (first, is_error) = server.answer(2, "submit", json!({"answer": {"verdict": "ok"}}));
    assert!(!is_error, "{first}");
    assert_eq!(first, json!({"stored": true, "replaced": false}));

    // Second fitting answer replaces with replaced: true.
    let (second, is_error) = server.answer(3, "submit", json!({"answer": {"verdict": "updated"}}));
    assert!(!is_error, "{second}");
    assert_eq!(second, json!({"stored": true, "replaced": true}));
    let stored = rimz::store::call::load(&paths, &"launch-session".into())
        .unwrap()
        .unwrap()
        .answer
        .expect("stored answer");
    assert_eq!(stored.value, json!({"verdict": "updated"}));
    server.close();

    // A child of that schema-carrying caller cannot submit onto its launcher's record.
    crate::common::wait::register_agent(
        &env,
        "child-provider-session",
        "child-launch",
        "helper",
        rimz::agents::LaunchParams {
            parent_agent_id: Some("provider-session".into()),
            parent_agent_kind: Some(rimz::ids::AgentKind::new_unchecked("claude")),
            launch_depth: Some(1),
            ..rimz::agents::LaunchParams::default()
        },
    );
    let mut child_cmd = env.rimz();
    child_cmd
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "child-launch")
        .env("RIMZ_AGENT_NAME", "helper")
        .args(["mcp", "serve"]);
    let mut child = McpServer::spawn(child_cmd);
    child.initialize();
    let (no_schema, is_error) = child.answer(1, "submit", json!({"answer": {"verdict": "hijack"}}));
    assert!(is_error, "{no_schema}");
    assert!(
        no_schema["error"]
            .as_str()
            .is_some_and(|text| text.contains("no `schema`") && text.contains("last message")),
        "{no_schema}"
    );
    let still = rimz::store::call::load(&paths, &"launch-session".into())
        .unwrap()
        .unwrap()
        .answer
        .expect("parent answer untouched");
    assert_eq!(still.value, json!({"verdict": "updated"}));
    child.close();

    // A caller RimZ did not launch fails with a sentence saying what to do instead.
    let mut stranger_cmd = env.rimz();
    stranger_cmd.args(["mcp", "serve"]);
    let mut stranger = McpServer::spawn(stranger_cmd);
    stranger.initialize();
    let (outside, is_error) = stranger.answer(1, "submit", json!({"answer": {"verdict": "ok"}}));
    assert!(is_error, "{outside}");
    assert!(
        outside["error"].as_str().is_some_and(
            |text| text.contains("not an agent RimZ launched") && text.contains("last message")
        ),
        "{outside}"
    );
    stranger.close();
}

/// Default `tasks` rows keep their shape while flagging trouble in `detail`, and `full: true` adds
/// open steps for workflow runs and next fire, strikes, and recent runs for schedules. Missing or
/// unreadable records fall back to the default row cleanly.
#[test]
fn tasks_default_rows_flag_trouble_and_full_adds_workflow_and_schedule_details() {
    use rimz::agents::{
        AgentContext, AgentTurnError, AskKind, LaunchParams, LifecycleSignal, TurnErrorClass,
    };
    use rimz::harness::schedule::arming::Arming;
    use rimz::harness::schedule::run_log::{
        CheckRecord, LoopRunMode, LoopRunRecord, LoopRunResult, QuietFires,
    };
    use rimz::harness::schedule::task_record::TaskRecords;
    use rimz::ids::{AgentKind, AgentSessionId};
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);

    let mark_asking = |session: &str, detail: &str| {
        session_event(
            &env,
            session,
            LifecycleSignal::AwaitingInput {
                kind: AskKind::Question,
                ask_id: Some(rimz::ids::AskId::new()),
                detail: Some(detail.to_owned()),
                extra_questions: 0,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            "Notification",
        );
    };

    struct LiveChildren(Vec<Child>);
    impl Drop for LiveChildren {
        fn drop(&mut self) {
            for child in &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    // Seed two agents attached to workflow steps: one running (first seat of a two-seat step) and
    // one waiting on the user (second seat of that two-seat step and single seat of another).
    let claude = AgentKind::new_unchecked("claude");
    crate::common::wait::register_agent(
        &env,
        "runner-session",
        "runner-launch",
        "coder-runner",
        LaunchParams::default(),
    );
    crate::common::wait::register_agent(
        &env,
        "hazel-session",
        "hazel-launch",
        "coder-hazel",
        LaunchParams::default(),
    );
    mark_asking("hazel-session", "question in pane");

    // Seed caller-owned agents (one waiting, one failed) and a team cohort with a waiting seat.
    let mut children = LiveChildren(Vec::new());
    children.0.push(live_seat(
        &env,
        "ask-agent",
        3,
        launched_by("launch-session"),
    ));
    mark_asking("ask-agent-session", "approve deploy");
    children.0.push(live_seat(
        &env,
        "fail-agent",
        4,
        launched_by("launch-session"),
    ));
    session_event(
        &env,
        "fail-agent-session",
        LifecycleSignal::TurnStarted { turn_id: None },
        "UserPromptSubmit",
    );
    {
        let snapshot = env.store().snapshot_cached().unwrap();
        let row = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "fail-agent-session")
            .unwrap();
        let at = row.last_activity + jiff::SignedDuration::from_secs(1);
        let mut context = AgentContext::new("claude", at);
        context.turn_error = Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::Failed,
            at,
            label: Some("provider error".to_owned()),
            refill_at: None,
        });
        let record = rimz::agents::context::record::AgentContextRecord::new(
            "claude",
            "fail-agent-session",
            context,
        );
        rimz::store::agent_context::write_record(&env.runtime_paths(), &record).unwrap();
    }
    children.0.push(live_seat(
        &env,
        "team-lead",
        5,
        LaunchParams {
            team: Some("forge".into()),
            role: Some("lead".into()),
            channel: Some("trouble-team".into()),
            ..launched_by("launch-session")
        },
    ));
    children.0.push(live_seat(
        &env,
        "team-worker",
        6,
        LaunchParams {
            team: Some("forge".into()),
            role: Some("worker".into()),
            channel: Some("trouble-team".into()),
            ..launched_by("launch-session")
        },
    ));
    mark_asking("team-worker-session", "pick approach");

    let workspace = env.resolve_workspace(&env.project_root);
    let paths = env.store().paths().clone();
    let mut runner_run = RunRecord::new(
        workspace.workspace_id.clone(),
        claude.clone(),
        rimz::agents::PermissionMode::Auto,
        "seat 1 work".into(),
        env.project_root.clone(),
    );
    runner_run.launch_id = Some(AgentSessionId::from("runner-launch"));
    runner_run.agent_id = Some(AgentSessionId::from("runner-session"));
    runner_run.agent_name = Some("coder-runner".into());
    runner_run.status = RunStatus::Running;
    rimz::harness::run::create(&paths, &runner_run).unwrap();

    let mut step_run = RunRecord::new(
        workspace.workspace_id,
        claude,
        rimz::agents::PermissionMode::Auto,
        "step work".into(),
        env.project_root.clone(),
    );
    step_run.launch_id = Some(AgentSessionId::from("hazel-launch"));
    step_run.agent_id = Some(AgentSessionId::from("hazel-session"));
    step_run.agent_name = Some("coder-hazel".into());
    step_run.status = RunStatus::Running;
    rimz::harness::run::create(&paths, &step_run).unwrap();

    let now = jiff::Timestamp::now();
    let troubled_run = seed_started_run(
        &env,
        "launch-session",
        json!({
            "open": {
                "1": {
                    "number": 1, "block": "agent", "object": {"profile": "coder"},
                    "digest": "d1", "summary": "wait for cap", "opened": now, "attempt": 1,
                    "work": {"kind": "held", "since": now, "hold": {"by": "room", "reason": "at launch cap"}}
                },
                "2": {
                    "number": 2, "block": "agent", "object": {"profile": "coder"},
                    "digest": "d2", "summary": "ask user", "opened": now, "attempt": 1,
                    "work": {"kind": "launch", "launches": [step_run.run_id], "handle": "@coder-hazel"}
                }
            }
        }),
    );
    // Two-seat step with no `handle`: first seat is running, second seat is waiting on the user.
    let two_seat_run = seed_started_run(
        &env,
        "launch-session",
        json!({
            "open": {
                "1": {
                    "number": 1, "block": "team", "object": {"team": "forge"},
                    "digest": "d4", "summary": "team step", "opened": now, "attempt": 1,
                    "work": {"kind": "launch", "launches": [runner_run.run_id, step_run.run_id]}
                }
            }
        }),
    );
    let held_only_run = seed_started_run(
        &env,
        "launch-session",
        json!({
            "open": {
                "1": {
                    "number": 1, "block": "agent", "object": {"profile": "coder"},
                    "digest": "d3", "summary": "queued behind cap", "opened": now, "attempt": 1,
                    "work": {"kind": "held", "since": now, "hold": {"by": "room", "reason": "at launch cap"}}
                }
            }
        }),
    );
    let plain_run = seed_started_run(&env, "launch-session", json!({}));

    // Book schedules: failing (`nightly`), disabled by strikes (`tripped`), healthy with only
    // exit-0 quiet fires (`healthy`), and failed-then-recovered (`recovered`).
    for name in ["nightly", "tripped", "healthy", "recovered"] {
        let output = crate::common::wait::agent_wait(&env)
            .args(["loop", "add", name, "--cron", "0 * * * *", "--", "true"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}: {output:?}");
    }
    let tasks_json = env.rimz_home().join("loops/tasks.json");
    let task_records: TaskRecords =
        serde_json::from_slice(&std::fs::read(&tasks_json).unwrap()).unwrap();
    let id_of = |name: &str| {
        task_records
            .named_in(&env.project_root, name)
            .unwrap_or_else(|| panic!("{name} record"))
            .0
            .clone()
    };
    let nightly_id = id_of("nightly");
    let tripped_id = id_of("tripped");
    let healthy_id = id_of("healthy");
    let recovered_id = id_of("recovered");

    let mut healthy_quiet = LoopRunRecord::new(
        "healthy",
        LoopRunResult::Completed,
        LoopRunMode::Scheduled,
        50,
    );
    healthy_quiet.task_id = Some(healthy_id.clone());
    healthy_quiet.root = Some(env.project_root.clone());
    healthy_quiet.at = now
        .checked_sub(jiff::SignedDuration::from_secs(30))
        .unwrap();

    let mut recovered_quiet = LoopRunRecord::new(
        "recovered",
        LoopRunResult::Completed,
        LoopRunMode::Scheduled,
        55,
    );
    recovered_quiet.task_id = Some(recovered_id.clone());
    recovered_quiet.root = Some(env.project_root.clone());
    recovered_quiet.at = now
        .checked_sub(jiff::SignedDuration::from_secs(15))
        .unwrap();

    let mut raw_records: Value =
        serde_json::from_slice(&std::fs::read(&tasks_json).unwrap()).unwrap();
    raw_records["tasks"][nightly_id.as_str()]["strikes"] = json!(2);
    raw_records["tasks"][tripped_id.as_str()]["strikes"] = json!(3);
    raw_records["tasks"][tripped_id.as_str()]["arming"] = serde_json::to_value(Arming {
        enabled: false,
        at: Some(now),
        pause_until: None,
        strikes: Some(3),
    })
    .unwrap();
    raw_records["tasks"][healthy_id.as_str()]["quiet"] = serde_json::to_value(QuietFires {
        count: 3,
        streak: 3,
        last: healthy_quiet,
    })
    .unwrap();
    raw_records["tasks"][recovered_id.as_str()]["quiet"] = serde_json::to_value(QuietFires {
        count: 2,
        streak: 2,
        last: recovered_quiet,
    })
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename(&tasks_json, &raw_records).unwrap();

    // Stamp `nightly`'s last fire so its cron schedule computes a next fire time.
    let fire_path = env.store().runtime_paths().lane_path("loop-fire.json");
    std::fs::create_dir_all(fire_path.parent().unwrap()).unwrap();
    let stamps = json!({
        nightly_id.as_str(): now.checked_sub(jiff::SignedDuration::from_secs(10)).unwrap()
    });
    rimz::disk::atomic::write_temp_then_rename(&fire_path, &stamps).unwrap();

    // Write loop run records: `nightly` has completed, timed-out check (bare `timeout`), and
    // failed with error; `recovered` has an older failure before its quiet recovery.
    let logs_path = crate::common::wait::loop_runs_path(&env);
    std::fs::create_dir_all(logs_path.parent().unwrap()).unwrap();
    let mut ok_rec = LoopRunRecord::new(
        "nightly",
        LoopRunResult::Completed,
        LoopRunMode::Scheduled,
        120,
    );
    ok_rec.task_id = Some(nightly_id.clone());
    ok_rec.root = Some(env.project_root.clone());
    ok_rec.at = now
        .checked_sub(jiff::SignedDuration::from_secs(120))
        .unwrap();
    let mut timeout_rec = LoopRunRecord::new(
        "nightly",
        LoopRunResult::TimedOut,
        LoopRunMode::Scheduled,
        60_000,
    );
    timeout_rec.task_id = Some(nightly_id.clone());
    timeout_rec.root = Some(env.project_root.clone());
    timeout_rec.at = now
        .checked_sub(jiff::SignedDuration::from_secs(60))
        .unwrap();
    timeout_rec.check = Some(CheckRecord {
        code: None,
        timed_out: true,
        output: String::new(),
        output_path: None,
        duration_ms: Some(60_000),
        agent: None,
    });
    let mut fail_rec =
        LoopRunRecord::new("nightly", LoopRunResult::Failed, LoopRunMode::Scheduled, 45);
    fail_rec.task_id = Some(nightly_id);
    fail_rec.root = Some(env.project_root.clone());
    fail_rec.at = now
        .checked_sub(jiff::SignedDuration::from_secs(10))
        .unwrap();
    fail_rec.error = Some("exit status 1".to_owned());

    let mut recovered_fail = LoopRunRecord::new(
        "recovered",
        LoopRunResult::Failed,
        LoopRunMode::Scheduled,
        40,
    );
    recovered_fail.task_id = Some(recovered_id);
    recovered_fail.root = Some(env.project_root.clone());
    recovered_fail.at = now
        .checked_sub(jiff::SignedDuration::from_secs(90))
        .unwrap();
    recovered_fail.check = Some(CheckRecord {
        code: Some(2),
        timed_out: false,
        output: String::new(),
        output_path: None,
        duration_ms: Some(40),
        agent: None,
    });

    let log_lines = format!(
        "{}\n{}\n{}\n{}\n",
        serde_json::to_string(&ok_rec).unwrap(),
        serde_json::to_string(&recovered_fail).unwrap(),
        serde_json::to_string(&timeout_rec).unwrap(),
        serde_json::to_string(&fail_rec).unwrap(),
    );
    std::fs::write(&logs_path, log_lines).unwrap();

    let mut server = serve_live(&env, &[3, 4, 5, 6]);
    server.initialize();

    // Default `tasks`: no extra fields, but `detail` flags trouble on agents, teams, workflows,
    // and schedules.
    let (default_res, is_error) = server.answer(1, "tasks", json!({}));
    assert!(!is_error, "{default_res}");
    let rows = default_res["tasks"].as_array().unwrap();
    for row in rows {
        let obj = row.as_object().unwrap();
        for extra in [
            "open_steps",
            "next_fire",
            "strikes",
            "strike_threshold",
            "recent_runs",
        ] {
            assert!(
                !obj.contains_key(extra),
                "default row must not include {extra}: {row}"
            );
        }
    }
    fn find_row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
        rows.iter()
            .find(|row| row["id"] == json!(id))
            .unwrap_or_else(|| panic!("missing {id} in {rows:?}"))
    }
    let waiting_row = find_row(rows, "agent:ask-agent");
    assert_eq!(
        waiting_row["detail"],
        json!("waiting: approve deploy"),
        "{waiting_row}"
    );
    let failed_row = find_row(rows, "agent:fail-agent");
    assert_eq!(
        failed_row["detail"],
        json!("failed: provider error"),
        "{failed_row}"
    );
    let team_row = find_row(rows, "team:forge#trouble-team");
    assert_eq!(
        team_row["detail"],
        json!("waiting on @team-worker: pick approach"),
        "{team_row}"
    );

    let troubled = find_row(rows, &format!("workflow:{troubled_run}"));
    let troubled_detail = troubled["detail"].as_str().unwrap();
    assert!(
        troubled_detail.contains("@coder-hazel") && troubled_detail.contains("question in pane"),
        "expected waiting detail on troubled workflow: {troubled}"
    );
    let two_seat = find_row(rows, &format!("workflow:{two_seat_run}"));
    assert_eq!(
        two_seat["detail"],
        json!("waiting on @coder-hazel: question in pane (step 1)"),
        "second seat waiting must be named with its ask: {two_seat}"
    );
    let held = find_row(rows, &format!("workflow:{held_only_run}"));
    assert!(
        held["detail"].as_str().unwrap().contains("at launch cap"),
        "expected held detail: {held}"
    );
    let plain = find_row(rows, &format!("workflow:{plain_run}"));
    assert_eq!(plain["detail"], json!("running"), "{plain}");

    let nightly = find_row(rows, "schedule:nightly");
    let nightly_detail = nightly["detail"].as_str().unwrap();
    assert!(
        nightly_detail.contains("failing") && nightly_detail.contains("2/3 strikes"),
        "expected failing detail on nightly schedule: {nightly}"
    );
    let tripped = find_row(rows, "schedule:tripped");
    assert_eq!(
        tripped["detail"],
        json!("disabled after 3 strikes"),
        "{tripped}"
    );

    // `full: true`: workflow rows add `open_steps`, schedule rows add `next_fire`, `strikes`,
    // `strike_threshold`, and `recent_runs` (including quiet exit-0 fires and shared exit words).
    let (full_res, is_error) = server.answer(2, "tasks", json!({"full": true}));
    assert!(!is_error, "{full_res}");
    let full_rows = full_res["tasks"].as_array().unwrap();
    let troubled_full = find_row(full_rows, &format!("workflow:{troubled_run}"));
    let open_steps = troubled_full["open_steps"]
        .as_array()
        .expect("workflow open_steps");
    assert_eq!(open_steps.len(), 2, "{troubled_full}");
    assert_eq!(open_steps[0]["step"], json!(1));
    assert_eq!(open_steps[0]["block"], json!("agent"));
    assert_eq!(open_steps[0]["waits_on"], json!("the room: at launch cap"));
    assert_eq!(open_steps[1]["step"], json!(2));
    assert_eq!(open_steps[1]["waits_on"], json!("agent @coder-hazel"));
    assert_eq!(open_steps[1]["waiting_on_user"], json!(true));

    let nightly_full = find_row(full_rows, "schedule:nightly");
    assert!(
        nightly_full["next_fire"]
            .as_str()
            .is_some_and(|s| s.starts_with("in ") || s == "due"),
        "{nightly_full}"
    );
    assert_eq!(nightly_full["strikes"], json!(2), "{nightly_full}");
    assert_eq!(nightly_full["strike_threshold"], json!(3), "{nightly_full}");
    let recent = nightly_full["recent_runs"]
        .as_array()
        .expect("schedule recent_runs");
    assert_eq!(recent.len(), 3, "{nightly_full}");
    assert_eq!(recent[0]["result"], json!("failed"), "{recent:?}");
    assert_eq!(recent[1]["result"], json!("timed out"), "{recent:?}");
    assert_eq!(
        recent[1]["detail"],
        json!("timeout"),
        "timeout must read bare `timeout`, not `exit timeout`: {recent:?}"
    );
    assert_eq!(recent[2]["result"], json!("completed"), "{recent:?}");

    let healthy_full = find_row(full_rows, "schedule:healthy");
    let healthy_runs = healthy_full["recent_runs"]
        .as_array()
        .expect("healthy schedule must report quiet exit-0 fires");
    assert_eq!(healthy_runs.len(), 1, "{healthy_full}");
    assert_eq!(healthy_runs[0]["result"], json!("completed"));
    assert_eq!(
        healthy_runs[0]["detail"],
        json!("3 quiet fires · 3 in a row"),
        "{healthy_runs:?}"
    );

    let recovered_full = find_row(full_rows, "schedule:recovered");
    let recovered_runs = recovered_full["recent_runs"]
        .as_array()
        .expect("recovered schedule recent_runs");
    assert_eq!(recovered_runs.len(), 2, "{recovered_full}");
    assert_eq!(recovered_runs[0]["result"], json!("completed"));
    assert_eq!(
        recovered_runs[0]["detail"],
        json!("2 quiet fires · 2 in a row"),
        "quiet recovery must appear newest: {recovered_runs:?}"
    );
    assert_eq!(recovered_runs[1]["result"], json!("failed"));
    assert_eq!(recovered_runs[1]["detail"], json!("exit 2"));

    server.close();
    drop(children);
}

/// A condition-triggered schedule's `next_fire` in `tasks` (`full: true`) observes the room the
/// same way `rimz loop show` does: when the condition is met it reports `"due"`, and when unmet
/// it omits `next_fire`.
#[test]
fn tasks_full_condition_schedule_next_fire_matches_loop_show() {
    let env = schedule_room();
    let board = env.project_root.join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "Stage: Plan\n").unwrap();

    let mut server = serve_as_agent(&env);
    server.initialize();
    let (booked, is_error) = server.answer(
        1,
        "schedule",
        json!({
            "name": "on-done",
            "trigger": "when",
            "value": "team.stage=Done",
            "tool": "shell",
            "arguments": {"command": "true"}
        }),
    );
    assert!(!is_error, "{booked}");

    // One tick arms the condition task while `Stage: Plan` holds it waiting.
    let tick = env
        .rimz()
        .args(["loop", "tick"])
        .output()
        .expect("loop tick");
    assert!(tick.status.success(), "{tick:?}");

    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::ids::MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "tasks-full",
    );

    // Flip the board so the armed condition is met: `rimz loop show` reports `due`.
    std::fs::write(&board, "Stage: Done\n").unwrap();
    let show = env
        .rimz()
        .args(["loop", "show", "on-done"])
        .output()
        .expect("run rimz loop show");
    assert!(show.status.success(), "{show:?}");
    let show_text = String::from_utf8_lossy(&show.stdout);
    assert!(
        show_text.contains(" · due"),
        "expected loop show headline to report due:\n{show_text}"
    );

    let (full, is_error) = server.answer(2, "tasks", json!({"full": true}));
    assert!(!is_error, "{full}");
    let row = full["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!("schedule:on-done"))
        .unwrap_or_else(|| panic!("missing schedule:on-done in {full}"));
    assert_eq!(
        row["next_fire"],
        json!("due"),
        "tasks full must match loop show for a met condition schedule: {row}"
    );

    // Flipping the board off `Done` makes both report waiting / no `next_fire`.
    std::fs::write(&board, "Stage: Plan\n").unwrap();
    let show_waiting = env
        .rimz()
        .args(["loop", "show", "on-done"])
        .output()
        .expect("run rimz loop show");
    assert!(show_waiting.status.success(), "{show_waiting:?}");
    let show_waiting_text = String::from_utf8_lossy(&show_waiting.stdout);
    assert!(
        show_waiting_text.contains(" · ○ waiting"),
        "expected loop show headline to report waiting:\n{show_waiting_text}"
    );

    let (full_waiting, is_error) = server.answer(3, "tasks", json!({"full": true}));
    assert!(!is_error, "{full_waiting}");
    let row_waiting = full_waiting["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!("schedule:on-done"))
        .unwrap_or_else(|| panic!("missing schedule:on-done in {full_waiting}"));
    assert!(
        row_waiting.get("next_fire").is_none(),
        "unmet condition schedule should omit next_fire: {row_waiting}"
    );

    server.close();
}

/// A `join` that returns `running` at its deadline carries one of two truthful hints: promising a
/// message only when one is certain to reach the caller however the item ends, and otherwise
/// promising none and pointing at `tasks` or `join` later.
#[cfg(unix)]
#[test]
fn join_deadline_hint_reflects_whether_a_message_will_reach_the_caller() {
    use rimz::ids::{AgentKind, AgentSessionId};
    use rimz::store::run::{ReportTo, RunRecord, RunStatus, TeamRun};

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);

    // 1. Subagent with an open reporting run -> message certain.
    let sub = live_seat(&env, "sub-kid", 3, child_of_caller());
    let _sub_run = seed_subagent_run(&env, "sub-kid");

    // 2. Agent with an open reporting run -> message certain.
    let rep_agent = live_seat(&env, "rep-agent", 4, launched_by("launch-session"));
    let mut agent_run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "agent work".into(),
        env.project_root.clone(),
    );
    agent_run.launch_id = Some(AgentSessionId::from("launch-rep-agent"));
    agent_run.agent_id = Some(AgentSessionId::from("rep-agent-session"));
    agent_run.agent_name = Some("rep-agent".into());
    agent_run.status = RunStatus::Running;
    agent_run.report_to = ReportTo::Launcher;
    rimz::harness::run::create(env.store().paths(), &agent_run).unwrap();

    // 3. Agent without a reporting run -> no message guaranteed.
    let bare_agent = live_seat(&env, "bare-agent", 5, launched_by("launch-session"));

    // 4. Team with an open reporting team run -> message certain.
    let rep_team = live_seat(
        &env,
        "team-lead",
        6,
        rimz::agents::LaunchParams {
            team: Some("forge".into()),
            role: Some("lead".into()),
            channel: Some("rep-team".into()),
            ..launched_by("launch-session")
        },
    );
    let mut team_run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "team work".into(),
        env.project_root.clone(),
    );
    team_run.launch_id = Some(AgentSessionId::from("launch-team-lead"));
    team_run.agent_id = Some(AgentSessionId::from("team-lead-session"));
    team_run.agent_name = Some("team-lead".into());
    team_run.status = RunStatus::Running;
    team_run.report_to = ReportTo::Launcher;
    team_run.team = Some(TeamRun {
        launch_id: AgentSessionId::from("team-lead-session"),
        instance: "forge#rep-team".parse().unwrap(),
    });
    rimz::harness::run::create(env.store().paths(), &team_run).unwrap();

    // 5. Team without a team run -> no message guaranteed.
    let bare_team = live_seat(
        &env,
        "bare-lead",
        7,
        rimz::agents::LaunchParams {
            team: Some("forge".into()),
            role: Some("lead".into()),
            channel: Some("bare-team".into()),
            ..launched_by("launch-session")
        },
    );

    // 6 & 7. Workflows: owed (detach: false) vs detached (detach: true).
    let wf_owed = seed_started_run(&env, "launch-session", json!({}));
    let wf_detached = seed_started_run(
        &env,
        "launch-session",
        json!({
            "report": false,
            "starter": {"by": "agent", "kind": "claude", "launch": "launch-session", "detach": true}
        }),
    );

    let mut server = serve_live(&env, &[3, 4, 5, 6, 7]);
    server.initialize();

    // 8 & 9. Shells armed through `shell`: default `on` (any) vs `on: "fail"`.
    let (sh_any, is_error) = server.answer(100, "shell", json!({"command": "sleep 30"}));
    assert!(!is_error, "{sh_any}");
    let sh_any_id = sh_any["id"].as_str().unwrap().to_owned();
    let (sh_fail, is_error) =
        server.answer(101, "shell", json!({"command": "sleep 30", "on": "fail"}));
    assert!(!is_error, "{sh_fail}");
    let sh_fail_id = sh_fail["id"].as_str().unwrap().to_owned();

    let mut seq = 1;
    let mut check = |id: &str, expects_report: bool| {
        let (joined, is_error) = server.answer(seq, "join", json!({"ids": [id], "timeout": "1s"}));
        seq += 1;
        assert!(!is_error, "{id}: {joined}");
        let joined = join_one(joined);
        assert_eq!(joined["status"], json!("running"), "{id}: {joined}");
        let hint = joined["hint"]
            .as_str()
            .unwrap_or_else(|| panic!("{id} missing deadline hint: {joined}"));
        if expects_report {
            assert!(
                hint.contains("message") && hint.contains("keep working"),
                "{id} expected will-report hint, got: {hint}"
            );
        } else {
            assert!(
                hint.contains("no message") && hint.contains("tasks") && hint.contains("join"),
                "{id} expected no-report hint, got: {hint}"
            );
        }
    };

    check("subagent:sub-kid", true);
    check("agent:rep-agent", true);
    check("agent:bare-agent", false);
    check("team:forge#rep-team", true);
    check("team:forge#bare-team", false);
    check(&format!("workflow:{wf_owed}"), true);
    check(&format!("workflow:{wf_detached}"), false);
    check(&sh_any_id, true);
    check(&sh_fail_id, false);

    let _ = server.answer(102, "stop", json!({"id": sh_any_id}));
    let _ = server.answer(103, "stop", json!({"id": sh_fail_id}));
    server.close();
    for mut seat in [sub, rep_agent, bare_agent, rep_team, bare_team] {
        seat.kill().ok();
        seat.wait().ok();
    }
}

/// Unknown `agent` profiles and `team` names share one sentence shape naming the closest match
/// when any lies within two edits and listing every valid choice, never listing teams, commands,
/// or `term` for `agent`.
#[cfg(unix)]
#[test]
fn unknown_agent_and_team_names_suggest_closest_and_list_valid_choices() {
    let room = LayoutRoom::new();
    crate::common::write_definition(
        &room.env,
        "agents",
        "reviewer",
        "description: Reviewer\nharness: claude\ntools: []",
        "",
    );
    let mut config = std::fs::read_to_string(room.env.rimz_home().join("config.toml")).unwrap();
    config.push_str("\n[commands]\nbuild = \"cargo build\"\n");
    std::fs::write(room.env.rimz_home().join("config.toml"), config).unwrap();

    let mut server = room.serve("parent-launch");

    // 1. `agent` (stay: true) with a typo near `worker`: suggests `worker`, lists valid profiles,
    //    kinds, and team roles, notes launch variants, and never lists teams, commands, or `term`.
    let (near_agent, is_error) =
        server.answer(1, "agent", json!({"profile": "workr", "prompt": "hi"}));
    assert!(is_error, "{near_agent}");
    let err = near_agent["error"].as_str().unwrap();
    assert!(
        err.starts_with("unknown profile `workr`; did you mean: worker; valid profiles: "),
        "{err}"
    );
    let suffix = ", plus `<kind>-<mode>` and `-fast` variants";
    let list = err
        .split("valid profiles: ")
        .nth(1)
        .unwrap()
        .strip_suffix(suffix)
        .unwrap_or_else(|| panic!("expected variant clause `{suffix}` in: {err}"));
    let choices: Vec<&str> = list.split(", ").collect();
    assert!(choices.contains(&"worker"), "{err}");
    assert!(choices.contains(&"reviewer"), "{err}");
    assert!(choices.contains(&"claude"), "{err}");
    assert!(choices.contains(&"solo.lead"), "{err}");
    assert!(!choices.contains(&"solo"), "must not list team: {err}");
    assert!(!choices.contains(&"peer"), "must not list team: {err}");
    assert!(!choices.contains(&"build"), "must not list command: {err}");
    assert!(!choices.contains(&"term"), "must not list term: {err}");

    // 1b. `agent` with a typo of a launch variant (`claude-yol`): suggests `claude-yolo` even
    //     though the list keeps only profiles, kinds, and roles plus the variant clause.
    let (variant_agent, is_error) =
        server.answer(5, "agent", json!({"profile": "claude-yol", "prompt": "hi"}));
    assert!(is_error, "{variant_agent}");
    let err = variant_agent["error"].as_str().unwrap();
    assert!(
        err.starts_with(
            "unknown profile `claude-yol`; did you mean: claude-yolo; valid profiles: "
        ),
        "{err}"
    );
    assert!(err.ends_with(suffix), "{err}");

    // 2. `agent` (stay: false) with no near match: omits `did you mean`, omits team roles too.
    let (far_worker, is_error) = server.answer(
        2,
        "agent",
        json!({"profile": "zzzzz", "prompt": "hi", "stay": false}),
    );
    assert!(is_error, "{far_worker}");
    let err = far_worker["error"].as_str().unwrap();
    assert!(
        err.starts_with("unknown profile `zzzzz`; valid profiles: "),
        "{err}"
    );
    assert!(!err.contains("did you mean"), "{err}");
    let list = err
        .split("valid profiles: ")
        .nth(1)
        .unwrap()
        .strip_suffix(suffix)
        .unwrap_or_else(|| panic!("expected variant clause `{suffix}` in: {err}"));
    let choices: Vec<&str> = list.split(", ").collect();
    assert!(choices.contains(&"worker"), "{err}");
    assert!(choices.contains(&"claude"), "{err}");
    assert!(
        !choices.contains(&"solo.lead"),
        "stay: false omits roles: {err}"
    );
    assert!(!choices.contains(&"solo"), "{err}");
    assert!(!choices.contains(&"build"), "{err}");
    assert!(!choices.contains(&"term"), "{err}");

    // 3. `team` with a typo near `solo`: same sentence shape with `did you mean` + full list.
    let (near_team, is_error) = server.answer(
        3,
        "team",
        json!({"team": "sol", "prompt": "hi", "worktree": "demo"}),
    );
    assert!(is_error, "{near_team}");
    assert_eq!(
        near_team["error"],
        json!("unknown team `sol`; did you mean: solo; configured teams: peer, solo"),
        "{near_team}"
    );

    // 4. `team` with no near match: omits `did you mean`, lists all configured teams.
    let (far_team, is_error) = server.answer(
        4,
        "team",
        json!({"team": "zzzzz", "prompt": "hi", "worktree": "demo"}),
    );
    assert!(is_error, "{far_team}");
    assert_eq!(
        far_team["error"],
        json!("unknown team `zzzzz`; configured teams: peer, solo"),
        "{far_team}"
    );

    server.close();
}

#[test]
fn embedded_workflow_caller_launches_embedded_subagent_and_outsider_cannot() {
    use crate::common::room::{MATERIALIZED_ROOM_PANES, bind_child_panes, seed_live_zellij_room};
    use rimz::agents::LaunchParams;
    use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let env = Env::new();
    env.install_agent_hooks("codex");
    crate::common::trust_codex_preflight_hooks(&env);
    crate::common::trust_codex_project(&env, &env.project_root);
    env.install_agent_hooks("qwen");
    let agent_bin = crate::common::write_failing_agent_shim(&env, "codex", 1);
    crate::common::write_failing_agent_shim(&env, "qwen", 1);
    let shell = crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]);

    let write_home = |rel: &str, body: &str| {
        let path = env.rimz_home().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write_home(
        "subagents/helper.md",
        "---\ndescription: Shared helper\nharness: qwen\n---\nShared helper.",
    );
    write_home(
        "subagents/reviewer.md",
        "---\ndescription: Shared reviewer\nharness: qwen\n---\nShared reviewer.",
    );
    write_home(
        "subagents/broken.md",
        "---\ndescription: Shared broken namesake\nharness: qwen\n---\nHealthy shared.",
    );
    write_home(
        "workflows/land/workflow.js",
        "export const meta = { name: 'land' }\nexport default async function () {}\n",
    );
    write_home(
        "workflows/land/agents/triager.md",
        "---\ndescription: Land triager\nharness: claude\nsubagents: [helper]\n---\nTriager.",
    );
    write_home(
        "workflows/land/agents/open_triager.md",
        "---\ndescription: Open triager\nharness: claude\n---\nOpen.",
    );
    write_home(
        "workflows/land/agents/reviewer.md",
        "---\ndescription: Land agent reviewer\nharness: codex\n---\nAgent reviewer.",
    );
    write_home(
        "workflows/land/subagents/helper.md",
        "---\ndescription: Land helper\nharness: codex\n---\nLand helper.",
    );
    write_home(
        "workflows/land/subagents/broken.md",
        "---\ndescription: Broken embedded child\nextends: nonexistent_parent\n---\nBroken.",
    );

    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).expect("record room");
    let seed =
        |launch: &str, name: &str, pane: &str, profile: Option<&str>, agent: Option<&str>| {
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    &AgentKind::new_unchecked("claude"),
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: AgentSessionId::from(format!("{name}-session")),
                        launch_id: Some(AgentSessionId::from(launch)),
                        agent_name: name.to_owned(),
                        agent_name_explicit: true,
                        launch: LaunchParams {
                            profile: profile.map(str::to_owned),
                            record: agent.map(|agent| {
                                Box::new(rimz::agents::LaunchRecord {
                                    agent: Some(agent.to_owned()),
                                    ..rimz::agents::LaunchRecord::default()
                                })
                            }),
                            ..LaunchParams::default()
                        },
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane)),
                        runtime_owner: None,
                        worktree_path: Some(env.project_root.display().to_string()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                ))
                .expect("seed caller");
        };
    seed(
        "embedded-launch",
        "triager",
        "terminal_2",
        Some("land~triager"),
        None,
    );
    seed(
        "embedded-open-launch",
        "open-triager",
        "terminal_2",
        Some("land~open_triager"),
        None,
    );
    seed(
        "embedded-override-launch",
        "override-triager",
        "terminal_2",
        Some("claude"),
        Some("land~triager"),
    );
    seed("shared-launch", "outsider", "terminal_2", None, None);
    seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").expect("write presence fixture");
    let trace = env.project_root.join("launch-trace.log");
    let serve = |launch: &str| {
        let mut command = env.rimz();
        command
            .current_dir(&env.project_root)
            .args(["mcp", "serve", "--launch-env"])
            .env("RIMZ_MCP_SERVE", "rimz-subagents")
            .env("RIMZ_MCP_CWD", &env.project_root)
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, launch)
            .env("SHELL", &shell)
            .env("PATH", crate::common::path_with_front(&agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_PRESENCE_PLUGIN", &presence)
            .env("ZELLIJ_PANE_ID", "2")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", MATERIALIZED_ROOM_PANES);
        let mut server = McpServer::spawn(command);
        server.initialize();
        server
    };

    // 1. Embedded caller's bare request passes its allowlist and launches the stored embedded name.
    let mut embedded = serve("embedded-launch");
    let binder = bind_child_panes(&store, &trace, &workspace.session_name);
    let (answer, is_error) = embedded.answer(
        1,
        "subagent",
        json!({"profile": "helper", "prompt": "audit land"}),
    );
    assert!(!is_error, "{answer}");
    drop(binder);
    let embedded_child_name = answer["id"]
        .as_str()
        .unwrap()
        .strip_prefix("subagent:")
        .unwrap()
        .to_owned();
    embedded.close();

    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let embedded_child = agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some(embedded_child_name.as_str()))
        .expect("embedded child row");
    assert_eq!(embedded_child.profile.as_deref(), Some("land~helper"));
    assert_eq!(embedded_child.kind.as_str(), "codex");

    // 2. Embedded caller naming a broken embedded subagent fails with its detail rather than
    // launching the healthy shared namesake; and naming a workflow agent-tree profile refuses
    // naming `land~reviewer` instead of launching shared subagent `reviewer`.
    let mut embedded_open = serve("embedded-open-launch");
    let (answer, is_error) = embedded_open.answer(
        1,
        "subagent",
        json!({"profile": "broken", "prompt": "should fail"}),
    );
    assert!(is_error, "{answer}");
    let err = answer["error"].as_str().unwrap();
    assert!(
        err.contains("broken.md") && err.contains("nonexistent_parent"),
        "expected broken embedded child detail: {err}"
    );
    let (answer, is_error) = embedded_open.answer(
        2,
        "subagent",
        json!({"profile": "reviewer", "prompt": "cross-tree claim"}),
    );
    assert!(is_error, "{answer}");
    let err = answer["error"].as_str().unwrap();
    assert!(
        err.contains("land~reviewer"),
        "expected cross-tree refusal naming `land~reviewer`: {err}"
    );
    embedded_open.close();

    // 2b. Caller whose launched profile is `claude` with a legacy recorded `agent: land~triager`
    // is NOT admitted to `land`'s embedded subagents (admission is judged on the launched profile
    // alone): requesting `land~helper` refuses and bare `helper` resolves the shared `helper`.
    let mut embedded_override = serve("embedded-override-launch");
    let (refused, is_error) = embedded_override.answer(
        1,
        "subagent",
        json!({"profile": "land~helper", "prompt": "legacy override must not admit"}),
    );
    assert!(is_error, "{refused}");
    let err = refused["error"].as_str().unwrap();
    assert!(
        err.contains("land~helper") && err.contains("land"),
        "expected embedded refusal for legacy record.agent caller: {err}"
    );
    let binder = bind_child_panes(&store, &trace, &workspace.session_name);
    let (answer, is_error) = embedded_override.answer(
        2,
        "subagent",
        json!({"profile": "helper", "prompt": "from legacy override caller"}),
    );
    assert!(!is_error, "{answer}");
    drop(binder);
    let override_child_name = answer["id"]
        .as_str()
        .unwrap()
        .strip_prefix("subagent:")
        .unwrap()
        .to_owned();
    embedded_override.close();

    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let override_child = agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some(override_child_name.as_str()))
        .expect("override caller child row");
    assert_eq!(override_child.profile.as_deref(), Some("helper"));
    assert_eq!(override_child.kind.as_str(), "qwen");

    // 3. Outsider with no allowlist is refused the stored embedded name and gets the shared row
    // for the bare name.
    let mut outsider = serve("shared-launch");
    let (refused, is_error) = outsider.answer(
        1,
        "subagent",
        json!({"profile": "land~helper", "prompt": "no access"}),
    );
    assert!(is_error, "{refused}");
    let err = refused["error"].as_str().unwrap();
    assert!(
        err.contains("land~helper") && err.contains("land"),
        "expected embedded refusal for outsider: {err}"
    );

    let binder = bind_child_panes(&store, &trace, &workspace.session_name);
    let (answer, is_error) = outsider.answer(
        2,
        "subagent",
        json!({"profile": "helper", "prompt": "shared helper"}),
    );
    assert!(!is_error, "{answer}");
    drop(binder);
    let shared_child_name = answer["id"]
        .as_str()
        .unwrap()
        .strip_prefix("subagent:")
        .unwrap()
        .to_owned();
    outsider.close();

    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let shared_child = agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some(shared_child_name.as_str()))
        .expect("shared child row");
    assert_eq!(shared_child.profile.as_deref(), Some("helper"));
    assert_eq!(shared_child.kind.as_str(), "qwen");
}

/// `join` parse and runtime failures carry the wait-instead reminder (appended to any fix hint),
/// while `join` on `ask:*` keeps its exact ask hint and `stop` stays free of the join reminder.
#[test]
fn join_parse_and_runtime_errors_carry_wait_reminders() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();

    let reminder = "reporting starts message you when they finish, so you can keep working or end \
                    your turn instead of calling `join`";
    let parse_hint = format!("pass `ids` from `tasks` to block on items; {reminder}");
    let bad_id_hint = "an id is a kind (subagent, agent, team, workflow, schedule, shell, watch, \
                       or ask), a colon, and a name, as `tasks` or `ask` gives it; end a task or \
                       subagent your provider started with your provider's own tool";
    let ask_hint = "end your turn to wait for the user's reply, which arrives as your next prompt; \
                    use `stop` with this id to withdraw the ask";

    let (missing_ids, is_error) = server.answer(1, "join", json!({}));
    assert!(is_error, "{missing_ids}");
    let (empty_ids, is_error) = server.answer(8, "join", json!({"ids": []}));
    assert!(is_error, "{empty_ids}");
    let (retired_id, is_error) = server.answer(9, "join", json!({"id": "subagent:x"}));
    assert!(is_error, "{retired_id}");
    let (unknown_field, is_error) =
        server.answer(2, "join", json!({"ids": ["subagent:x"], "extra": true}));
    assert!(is_error, "{unknown_field}");
    let (stop_missing_id, is_error) = server.answer(3, "stop", json!({}));
    assert!(is_error, "{stop_missing_id}");

    let (bad_timeout, is_error) = server.answer(
        4,
        "join",
        json!({"ids": ["subagent:nobody"], "timeout": "soon"}),
    );
    assert!(is_error, "{bad_timeout}");
    let (join_bad_id, is_error) = server.answer(5, "join", json!({"ids": ["toolu_01ABC"]}));
    assert!(is_error, "{join_bad_id}");
    let (stop_bad_id, is_error) = server.answer(6, "stop", json!({"id": "toolu_01ABC"}));
    assert!(is_error, "{stop_bad_id}");
    let (join_ask, is_error) = server.answer(7, "join", json!({"ids": ["ask:0123abcd"]}));
    assert!(is_error, "{join_ask}");

    fn row<'a>(
        label: &'static str,
        reply: &'a Value,
    ) -> (&'static str, Option<&'a str>, Option<&'a str>) {
        (
            label,
            reply["error"].as_str(),
            reply.get("hint").and_then(Value::as_str),
        )
    }
    let actual = vec![
        row("join missing ids", &missing_ids),
        row("join empty ids", &empty_ids),
        row("join retired id", &retired_id),
        row("join unknown field", &unknown_field),
        row("stop missing id", &stop_missing_id),
        row("join bad timeout", &bad_timeout),
        row("join bad id", &join_bad_id),
        row("stop bad id", &stop_bad_id),
        row("join ask", &join_ask),
    ];
    let join_bad_id_hint = format!("{bad_id_hint}; {reminder}");
    let expected = vec![
        (
            "join missing ids",
            Some("invalid arguments: missing field `ids`"),
            Some(parse_hint.as_str()),
        ),
        (
            "join empty ids",
            Some("invalid arguments: give at least one id"),
            Some(parse_hint.as_str()),
        ),
        (
            "join retired id",
            Some("invalid arguments: unknown field `id`, expected `ids` or `timeout`"),
            Some(parse_hint.as_str()),
        ),
        (
            "join unknown field",
            Some("invalid arguments: unknown field `extra`, expected `ids` or `timeout`"),
            Some(parse_hint.as_str()),
        ),
        (
            "stop missing id",
            Some("invalid arguments: missing field `id`"),
            None,
        ),
        (
            "join bad timeout",
            Some("invalid timeout `soon`: unknown duration unit `soon`; use s/m/h/d"),
            Some(reminder),
        ),
        (
            "join bad id",
            Some("`toolu_01ABC` is no RimZ task or ask id"),
            Some(join_bad_id_hint.as_str()),
        ),
        (
            "stop bad id",
            Some("`toolu_01ABC` is no RimZ task or ask id"),
            Some(bad_id_hint),
        ),
        ("join ask", Some("cannot join an ask"), Some(ask_hint)),
    ];
    assert_eq!(actual, expected);
    server.close();
}

/// `shell` start answers reflect `on` filtering, persist the matching `on` polarity on the armed
/// row, and cue keeping working or ending the turn.
#[test]
fn shell_start_report_reflects_on_filter() {
    use rimz::config::CheckOn;

    let cases = [
        (
            "default",
            json!({"command": "exec sleep 300"}),
            CheckOn::Any,
            "a message to you when the command exits; keep working or end your turn",
        ),
        (
            "on fail",
            json!({"command": "exec sleep 300", "on": "fail"}),
            CheckOn::Fail,
            "a message to you if the command fails (silent on success); keep working or end your turn",
        ),
        (
            "on success",
            json!({"command": "exec sleep 300", "on": "success"}),
            CheckOn::Success,
            "a message to you if the command succeeds (silent on failure); keep working or end your turn",
        ),
    ];
    let mut actual = Vec::new();
    for (label, args, _, _) in &cases {
        let env = Env::new();
        env.record(&env.project_root);
        crate::common::wait::register_calling_agent(&env);
        let mut server = serve_as_agent(&env);
        server.initialize();

        let (start, is_error) = server.answer(1, "shell", args.clone());
        assert!(!is_error, "{label}: {start}");
        let id = start["id"].as_str().expect("shell id").to_owned();
        let name = id.strip_prefix("shell:").expect("shell id prefix");
        let stored_on = crate::common::wait::wait_instances(&env)
            .0
            .remove(name)
            .unwrap_or_else(|| panic!("{label}: missing armed row `{name}`"))
            .on;
        let report = start["report"].as_str().expect("shell report").to_owned();
        let (stopped, stop_err) = server.answer(2, "stop", json!({"id": id}));
        assert!(!stop_err, "{label} stop: {stopped}");
        server.close();
        actual.push((*label, stored_on, report));
    }
    let expected: Vec<(&str, Option<CheckOn>, String)> = cases
        .iter()
        .map(|(label, _, expected_on, report)| (*label, Some(*expected_on), (*report).to_owned()))
        .collect();
    assert_eq!(actual, expected);
}

#[cfg(unix)]
#[test]
fn mcp_agent_and_schedule_launch_repo_profile_shadowing_home_team() {
    let room = LayoutRoom::new();
    std::fs::create_dir_all(room.env.project_root.join(".rimz/agents")).unwrap();
    std::fs::write(
        room.env.project_root.join(".rimz/agents/solo.md"),
        "---\ndescription: Repo solo profile\nharness: claude\ntools: []\n---\nRepo solo.\n",
    )
    .unwrap();
    let grant = room.cli(&["trust", "grant"]);
    assert!(grant.status.success(), "{grant:?}");

    let mut server = room.serve("parent-launch");
    let (answer, is_error) = server.answer(
        1,
        "agent",
        json!({"profile": "solo", "prompt": "run repo profile"}),
    );
    assert!(
        !is_error,
        "MCP agent must launch repo profile shadowing home team: {answer}"
    );
    assert_eq!(answer["status"], json!("running"), "{answer}");
    server.close();

    let mut sched_cmd = room.env.rimz();
    sched_cmd
        .args(["mcp", "serve", "--launch-env"])
        .env("RIMZ_MCP_SERVE", "rimz-loop")
        .env("RIMZ_MCP_CWD", &room.env.project_root)
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch");
    let mut sched_server = McpServer::spawn(sched_cmd);
    sched_server.initialize();
    let (scheduled, sched_err) = sched_server.answer(
        2,
        "schedule",
        json!({
            "name": "shadow-solo",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "solo", "prompt": "run repo profile"}
        }),
    );
    assert!(
        !sched_err,
        "MCP schedule(agent) must book repo profile shadowing home team: {scheduled}"
    );
    sched_server.close();
}

#[test]
fn step_agent_mcp_schedule_under_machine_workflow_writes_no_booked_tier() {
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::create_dir_all(env.project_root.join(".rimz/agents")).unwrap();
    std::fs::write(
        env.project_root.join(".rimz/agents/repo_only.md"),
        "---\ndescription: Repo only worker\nharness: claude\ntools: []\n---\nRepo only.\n",
    )
    .unwrap();
    let grant = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["trust", "grant"])
        .output()
        .unwrap();
    assert!(grant.status.success(), "{grant:?}");

    crate::common::wait::register_calling_agent_with_launch(
        &env,
        rimz::agents::LaunchParams {
            automation: Some(rimz::agents::Automation::Workflow {
                workflow: "home-outer".to_owned(),
                step: "claude".to_owned(),
                depth: Some(0),
                tier: Some(rimz::agents::WorkflowTier::Machine),
            }),
            ..Default::default()
        },
    );

    let mut server = serve_as_agent(&env);
    server.initialize();
    let (scheduled, is_error) = server.answer(
        1,
        "schedule",
        json!({
            "name": "agent-doorway-booking",
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": {"profile": "repo_only", "prompt": "run repo only"}
        }),
    );
    assert!(
        !is_error,
        "step-agent MCP schedule stays doorway and must accept granted repo-only profile: {scheduled}"
    );
    server.close();

    let loop_toml = std::fs::read_to_string(env.rimz_home().join("loop.toml")).unwrap();
    assert!(
        !loop_toml.contains("booked-tier"),
        "step-agent MCP schedule must write no booked-tier key: {loop_toml}"
    );
}

#[test]
fn join_waits_for_all_ids_in_order_collapses_duplicates_and_reports_partial_deadline() {
    use rimz::store::run::RunStatus;

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let kid_done = live_seat(&env, "done-kid", 3, child_of_caller());
    let done_run = seed_subagent_run(&env, "done-kid");
    let paths = env.store().paths().clone();
    let mut record = rimz::harness::run::load(&paths, &done_run).unwrap();
    record.status = RunStatus::Completed;
    record.last_message = Some("done-kid result".to_owned());
    rimz::harness::run::create(&paths, &record).unwrap();

    let kid_busy = live_seat(&env, "busy-kid", 4, child_of_caller());
    let _busy_run = seed_subagent_run(&env, "busy-kid");

    let wf_done = seed_started_run(
        &env,
        "launch-session",
        json!({
            "open": {},
            "ended": {
                "at": jiff::Timestamp::now(),
                "ending": {"state": "done", "result": {"ok": true}},
            },
        }),
    );
    let wf_id = format!("workflow:{wf_done}");

    let mut server = serve_live(&env, &[3, 4]);
    server.initialize();

    let (sh_done, is_error) =
        server.answer(1, "shell", json!({"command": "printf shell-ok; exit 0"}));
    assert!(!is_error, "{sh_done}");
    let sh_done_id = sh_done["id"].as_str().unwrap().to_owned();

    let (sh_busy, is_error) = server.answer(2, "shell", json!({"command": "sleep 30"}));
    assert!(!is_error, "{sh_busy}");
    let sh_busy_id = sh_busy["id"].as_str().unwrap().to_owned();
    let sh_busy_name = sh_busy_id.strip_prefix("shell:").unwrap().to_owned();

    let (watch, is_error) = server.answer(3, "watch", json!({"when": "pr=merged"}));
    assert!(!is_error, "{watch}");
    let watch_id = watch["id"].as_str().unwrap().to_owned();

    let (all_done, is_error) = server.answer(
        4,
        "join",
        json!({
            "ids": [sh_done_id, wf_id, "subagent:done-kid"],
            "timeout": "30s",
        }),
    );
    assert!(!is_error, "{all_done}");
    let rows = all_done["joined"].as_array().expect("joined array");
    assert_eq!(rows.len(), 3, "{all_done}");
    assert_eq!(rows[0]["id"], json!(sh_done_id), "{all_done}");
    assert_eq!(rows[0]["status"], json!("done"), "{all_done}");
    let out_path = rows[0]["result"].as_str().expect("shell output path");
    assert_eq!(std::fs::read_to_string(out_path).unwrap(), "shell-ok");
    assert_eq!(
        rows[1],
        json!({"id": wf_id, "status": "done", "result": "{\"ok\":true}"}),
        "{all_done}"
    );
    assert_eq!(
        rows[2],
        json!({"id": "subagent:done-kid", "status": "done", "result": "done-kid result"}),
        "{all_done}"
    );

    let (deduped, is_error) = server.answer(
        5,
        "join",
        json!({"ids": ["subagent:done-kid", watch_id, "subagent:done-kid", watch_id]}),
    );
    assert!(!is_error, "{deduped}");
    assert_eq!(
        deduped,
        json!({
            "joined": [
                {"id": "subagent:done-kid", "status": "done", "result": "done-kid result"},
                {
                    "id": watch_id,
                    "status": "running",
                    "report": "its outcome comes to you as a message; join does not wait for it",
                },
            ]
        })
    );

    let began = Instant::now();
    let (partial, is_error) = server.answer(
        6,
        "join",
        json!({
            "ids": ["subagent:busy-kid", "subagent:done-kid", sh_busy_id],
            "timeout": "1s",
        }),
    );
    assert!(!is_error, "{partial}");
    let elapsed = began.elapsed();
    assert!(
        elapsed >= Duration::from_secs(1) && elapsed < Duration::from_secs(20),
        "shared 1s deadline elapsed: {elapsed:?}"
    );
    let will_report = "a message will reach you when it ends; you can keep working or end your \
                       turn instead of joining again";
    assert_eq!(
        partial,
        json!({
            "joined": [
                {"id": "subagent:busy-kid", "status": "running", "hint": will_report},
                {"id": "subagent:done-kid", "status": "done", "result": "done-kid result"},
                {"id": sh_busy_id, "status": "running", "hint": will_report},
            ]
        })
    );
    assert_eq!(
        crate::common::wait::wait_instances(&env).0[&sh_busy_name]
            .wait_meta
            .as_ref()
            .and_then(|meta| meta.joined_until),
        None,
        "running shell must not stay claimed after join deadline"
    );

    let _ = server.answer(7, "stop", json!({"id": sh_busy_id}));
    let _ = server.answer(8, "stop", json!({"id": watch_id}));
    server.close();
    for mut seat in [kid_done, kid_busy] {
        seat.kill().ok();
        seat.wait().ok();
    }
}

#[test]
fn join_multi_id_stops_early_on_queued_message_and_preserves_done_entries() {
    use rimz::store::run::RunStatus;

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let kid_busy = live_seat(&env, "busy-kid", 3, child_of_caller());
    let _busy_run = seed_subagent_run(&env, "busy-kid");
    let kid_done = live_seat(&env, "done-kid", 4, child_of_caller());
    let done_run = seed_subagent_run(&env, "done-kid");
    let paths = env.store().paths().clone();
    let mut record = rimz::harness::run::load(&paths, &done_run).unwrap();
    record.status = RunStatus::Completed;
    record.last_message = Some("already finished".to_owned());
    rimz::harness::run::create(&paths, &record).unwrap();

    let mut server = serve_live(&env, &[3, 4]);
    server.initialize();
    let (sh_busy, is_error) = server.answer(1, "shell", json!({"command": "sleep 300"}));
    assert!(!is_error, "{sh_busy}");
    let sh_busy_id = sh_busy["id"].as_str().unwrap().to_owned();
    let sh_busy_name = sh_busy_id.strip_prefix("shell:").unwrap().to_owned();

    let caller = env
        .store()
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.launch_id.as_deref() == Some("launch-session"))
        .cloned()
        .expect("calling agent card");
    let message = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &caller,
        "stop and read me".to_owned(),
        rimz::store::message::DeliveryGate::Done,
    );
    env.store().queue_message(&message, "rimz-test").unwrap();

    let began = Instant::now();
    let (joined, is_error) = server.answer(
        2,
        "join",
        json!({
            "ids": ["subagent:busy-kid", "subagent:done-kid", sh_busy_id],
            "timeout": "50s",
        }),
    );
    assert!(!is_error, "{joined}");
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "queued message must end join early: {:?}",
        began.elapsed()
    );
    let reason = "1 message from user arrives when you end your turn";
    assert_eq!(
        joined,
        json!({
            "joined": [
                {"id": "subagent:busy-kid", "status": "running", "hint": reason},
                {"id": "subagent:done-kid", "status": "done", "result": "already finished"},
                {"id": sh_busy_id, "status": "running", "hint": reason},
            ]
        })
    );
    assert_eq!(
        crate::common::wait::wait_instances(&env).0[&sh_busy_name]
            .wait_meta
            .as_ref()
            .and_then(|meta| meta.joined_until),
        None,
        "running shell must not stay claimed after queued-message stop"
    );

    let _ = server.answer(3, "stop", json!({"id": sh_busy_id}));
    server.close();
    for mut seat in [kid_busy, kid_done] {
        seat.kill().ok();
        seat.wait().ok();
    }
}

#[test]
fn join_multi_id_claims_later_shell_before_earlier_id_wait_begins() {
    use rimz::store::run::RunStatus;

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut kid = live_seat(&env, "slow-kid", 3, child_of_caller());
    let slow_run = seed_subagent_run(&env, "slow-kid");
    let mut server = serve_live(&env, &[3]);
    server.initialize();

    let release = env.home_root.join("release-later-shell");
    let command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; printf claimed-early; exit 3",
        release.display()
    );
    let (sh, is_error) = server.answer(1, "shell", json!({"command": command}));
    assert!(!is_error, "{sh}");
    let sh_id = sh["id"].as_str().unwrap().to_owned();
    let sh_name = sh_id.strip_prefix("shell:").unwrap().to_owned();

    server.start_call(
        2,
        "join",
        json!({"ids": ["subagent:slow-kid", sh_id], "timeout": "60s"}),
    );
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(&env).0[&sh_name]
        .wait_meta
        .as_ref()
        .and_then(|meta| meta.joined_until)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "later shell was not claimed while earlier subagent waited"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    std::fs::write(&release, "").unwrap();
    wait_for_row_gone(&env, &sh_name);

    let paths = env.store().paths().clone();
    let mut record = rimz::harness::run::load(&paths, &slow_run).unwrap();
    record.status = RunStatus::Completed;
    record.last_message = Some("slow done".to_owned());
    rimz::harness::run::create(&paths, &record).unwrap();

    let (joined, is_error) = tool_answer("join", &server.reply(&json!(2)));
    assert!(!is_error, "{joined}");
    let rows = joined["joined"].as_array().expect("joined array");
    assert_eq!(rows.len(), 2, "{joined}");
    assert_eq!(
        rows[0],
        json!({"id": "subagent:slow-kid", "status": "done", "result": "slow done"}),
        "{joined}"
    );
    assert_eq!(rows[1]["id"], json!(sh_id), "{joined}");
    assert_eq!(rows[1]["status"], json!("done"), "{joined}");
    assert!(
        rows[1].get("hint").is_none(),
        "claimed shell must not carry ALSO_SENT hint: {joined}"
    );
    let output = rows[1]["result"].as_str().expect("shell output file");
    assert_eq!(std::fs::read_to_string(output).unwrap(), "claimed-early");
    assert!(
        all_messages(&env).is_empty(),
        "claimed shell must not deliver a duplicate wake message"
    );

    server.close();
    kid.kill().ok();
    kid.wait().ok();
}

#[test]
fn join_multi_id_refuses_bad_ids_up_front_before_claiming_any_shell() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut server = serve_as_agent(&env);
    server.initialize();

    let (sh, is_error) = server.answer(1, "shell", json!({"command": "sleep 30"}));
    assert!(!is_error, "{sh}");
    let sh_id = sh["id"].as_str().unwrap().to_owned();
    let sh_name = sh_id.strip_prefix("shell:").unwrap().to_owned();

    let claim = || {
        crate::common::wait::wait_instances(&env).0[&sh_name]
            .wait_meta
            .as_ref()
            .and_then(|meta| meta.joined_until)
    };
    let reminder = "reporting starts message you when they finish, so you can keep working or end \
                    your turn instead of calling `join`";
    let ask_hint = "end your turn to wait for the user's reply, which arrives as your next prompt; \
                    use `stop` with this id to withdraw the ask";

    let (mixed_good_bad, is_error) =
        server.answer(2, "join", json!({"ids": [sh_id, "subagent:nobody"]}));
    assert!(is_error, "{mixed_good_bad}");
    assert_eq!(claim(), None, "bad id must refuse before claiming shell");
    let err = mixed_good_bad["error"].as_str().unwrap();
    assert!(
        err.contains("subagent:nobody") && err.contains("no subagent named `nobody`"),
        "{mixed_good_bad}"
    );
    assert!(
        mixed_good_bad["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains(reminder)),
        "{mixed_good_bad}"
    );

    let (multi_bad, is_error) = server.answer(
        3,
        "join",
        json!({"ids": ["toolu_01ABC", "subagent:nobody", "ask:0123abcd"]}),
    );
    assert!(is_error, "{multi_bad}");
    assert_eq!(claim(), None);
    let err = multi_bad["error"].as_str().unwrap();
    let p_tool = err.find("toolu_01ABC").expect("names first bad id");
    let p_sub = err.find("subagent:nobody").expect("names second bad id");
    let p_ask = err.find("ask:0123abcd").expect("names third bad id");
    assert!(
        p_tool < p_sub && p_sub < p_ask,
        "bad ids must be named in input order: {err}"
    );
    let hint = multi_bad["hint"].as_str().unwrap();
    assert!(hint.contains(ask_hint), "{multi_bad}");
    assert!(hint.contains(reminder), "{multi_bad}");

    let (dup_bad, is_error) = server.answer(
        4,
        "join",
        json!({"ids": ["subagent:alpha", "subagent:beta"]}),
    );
    assert!(is_error, "{dup_bad}");
    let dup_hint = dup_bad["hint"].as_str().unwrap();
    assert_eq!(
        dup_hint
            .matches("`tasks` lists what you started, by id")
            .count(),
        1,
        "distinct hints must appear once: {dup_bad}"
    );

    let (all_asks, is_error) =
        server.answer(5, "join", json!({"ids": ["ask:0123abcd", "ask:deadbeef"]}));
    assert!(is_error, "{all_asks}");
    assert_eq!(
        all_asks,
        json!({
            "error": "ask:0123abcd: cannot join an ask; ask:deadbeef: cannot join an ask",
            "hint": ask_hint,
        })
    );

    let (good_and_ask, is_error) =
        server.answer(6, "join", json!({"ids": [sh_id, "ask:0123abcd"]}));
    assert!(is_error, "{good_and_ask}");
    assert_eq!(claim(), None, "ask refusal must not claim shell");
    assert_eq!(
        good_and_ask,
        json!({
            "error": "ask:0123abcd: cannot join an ask",
            "hint": ask_hint,
        })
    );

    let _ = server.answer(7, "stop", json!({"id": sh_id}));
    server.close();
}

#[test]
fn join_multi_id_reporting_peer_finishing_during_earlier_wait_answers_from_run_and_withdraws_report()
 {
    use rimz::agents::LifecycleSignal;
    use rimz::ids::{AgentKind, AgentSessionId};
    use rimz::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};
    use rimz::store::run::{PeerRun, ReportTo, RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    session_event(
        &env,
        "provider-session",
        LifecycleSignal::TurnStarted { turn_id: None },
        "UserPromptSubmit",
    );

    let mut peer = live_seat(&env, "rep-peer", 4, launched_by("launch-session"));
    session_event(
        &env,
        "rep-peer-session",
        LifecycleSignal::TurnStarted { turn_id: None },
        "UserPromptSubmit",
    );
    let mut peer_run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "peer work".into(),
        env.project_root.clone(),
    );
    peer_run.launch_id = Some(AgentSessionId::from("launch-rep-peer"));
    peer_run.agent_id = Some(AgentSessionId::from("rep-peer-session"));
    peer_run.agent_name = Some("rep-peer".into());
    peer_run.status = RunStatus::Running;
    peer_run.report_to = ReportTo::Launcher;
    peer_run.self_cleanup = false;
    peer_run.peer = Some(PeerRun {
        launch_id: AgentSessionId::from("launch-rep-peer"),
        opened_by: Vec::new(),
    });
    let paths = env.store().paths().clone();
    rimz::harness::run::create(&paths, &peer_run).unwrap();

    let mut server = serve_live(&env, &[4]);
    server.initialize();

    let release = env.home_root.join("release-peer-gate");
    let command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; printf gate-ok",
        release.display()
    );
    let (sh, is_error) = server.answer(1, "shell", json!({"command": command}));
    assert!(!is_error, "{sh}");
    let sh_id = sh["id"].as_str().unwrap().to_owned();
    let sh_name = sh_id.strip_prefix("shell:").unwrap().to_owned();

    server.start_call(
        2,
        "join",
        json!({"ids": [sh_id, "agent:rep-peer"], "timeout": "30s"}),
    );
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(&env).0[&sh_name]
        .wait_meta
        .as_ref()
        .and_then(|meta| meta.joined_until)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "gate shell was not claimed by join"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let caller = env
        .store()
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.launch_id.as_deref() == Some("launch-session"))
        .cloned()
        .expect("calling agent card");
    let digest = MessageRecord::new(
        env.workspace_id.clone(),
        &caller,
        "AGENT_REPORT for rep-peer".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::AgentReport,
    });
    let digest_id = digest.message_id.clone();
    env.store().queue_message(&digest, "rimz-test").unwrap();

    let mut finished_run = rimz::harness::run::load(&paths, &peer_run.run_id).unwrap();
    finished_run.status = RunStatus::Completed;
    finished_run.last_message = Some("peer run record answer".to_owned());
    finished_run.report_message_id = Some(digest_id);
    rimz::harness::run::create(&paths, &finished_run).unwrap();

    let stop = env.run_hook(
        "claude",
        &json!({
            "hook_event_name": "Stop",
            "session_id": "rep-peer-session",
            "last_assistant_message": "transcript text instead of run answer",
        })
        .to_string(),
    );
    assert!(stop.status.success(), "{stop:?}");

    std::fs::write(&release, "").unwrap();
    let (joined, is_error) = tool_answer("join", &server.reply(&json!(2)));
    assert!(!is_error, "{joined}");
    let rows = joined["joined"].as_array().expect("joined array");
    assert_eq!(rows.len(), 2, "{joined}");
    assert_eq!(rows[0]["id"], json!(sh_id), "{joined}");
    assert_eq!(rows[0]["status"], json!("done"), "{joined}");
    assert_eq!(
        rows[1],
        json!({
            "id": "agent:rep-peer",
            "status": "done",
            "result": "peer run record answer",
        }),
        "{joined}"
    );
    assert!(
        rimz::harness::run::load(&paths, &peer_run.run_id)
            .unwrap()
            .joined_at
            .is_some(),
        "peer run must be marked joined"
    );
    assert!(
        env.store().list_messages().unwrap().is_empty(),
        "queued AGENT_REPORT digest must be withdrawn once join answers the peer run"
    );

    server.close();
    peer.kill().ok();
    peer.wait().ok();
}

#[test]
fn join_multi_id_cancel_delivers_shell_outcome_consumed_under_claim() {
    use rimz::store::message::{DeliveryGate, HarnessNotice, MessageSender};

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut kid = live_seat(&env, "slow-kid", 3, child_of_caller());
    let _slow_run = seed_subagent_run(&env, "slow-kid");
    let mut server = serve_live(&env, &[3]);
    server.initialize();

    let release = env.home_root.join("release-cancel-shell");
    let command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; printf cancelled-outcome; exit 2",
        release.display()
    );
    let (sh, is_error) = server.answer(1, "shell", json!({"command": command}));
    assert!(!is_error, "{sh}");
    let sh_id = sh["id"].as_str().unwrap().to_owned();
    let sh_name = sh_id.strip_prefix("shell:").unwrap().to_owned();

    server.start_call(
        2,
        "join",
        json!({"ids": ["subagent:slow-kid", sh_id], "timeout": "60s"}),
    );
    let deadline = Instant::now() + REPLY_DEADLINE;
    while crate::common::wait::wait_instances(&env).0[&sh_name]
        .wait_meta
        .as_ref()
        .and_then(|meta| meta.joined_until)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "later shell was not claimed while earlier subagent waited"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    std::fs::write(&release, "").unwrap();
    wait_for_row_gone(&env, &sh_name);
    assert!(
        all_messages(&env).is_empty(),
        "fire under join claim must hold back the wake message before cancel"
    );

    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 2, "reason": "test"},
    }));
    assert_eq!(server.request(3, "ping", json!({}))["result"], json!({}));

    let delivery_deadline = Instant::now() + REPLY_DEADLINE;
    let message = loop {
        let queued = env.store().list_messages().unwrap();
        if let Some(msg) = queued.into_iter().next() {
            break msg;
        }
        assert!(
            Instant::now() < delivery_deadline,
            "cancelled join must deliver the consumed shell outcome to the caller"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(
        message.sender,
        MessageSender::Harness {
            notice: HarnessNotice::Wait,
        }
    );
    assert!(message.automated);
    assert_eq!(message.gate, DeliveryGate::Any);
    assert!(
        message.text.contains(&sh_id)
            && message.text.contains("exit 2")
            && message.text.contains("ended without answering"),
        "unexpected delivered shell message: {}",
        message.text
    );
    let output_path = env
        .store()
        .paths()
        .out_reader_dir(Some("planner"))
        .join(format!("{sh_name}.output"));
    assert!(
        message.text.contains(&output_path.display().to_string()),
        "message must carry output path {}: {}",
        output_path.display(),
        message.text
    );
    assert_eq!(
        std::fs::read_to_string(&output_path).unwrap(),
        "cancelled-outcome"
    );
    assert_eq!(env.store().list_messages().unwrap().len(), 1);

    let (_, lines) = server.close();
    assert!(
        lines.iter().all(|line| !line.contains("\"id\":2,")),
        "cancelled join must not send a JSON-RPC reply: {lines:?}"
    );
    kid.kill().ok();
    kid.wait().ok();
}

#[test]
fn join_stops_on_prompt_announced_during_target_reads() {
    use std::io::Write as _;

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    let mut kid = live_seat(&env, "busy-kid", 3, child_of_caller());
    let _busy_run = seed_subagent_run(&env, "busy-kid");

    let caller = env
        .store()
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.launch_id.as_deref() == Some("launch-session"))
        .cloned()
        .expect("calling agent card");
    let message = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &caller,
        "announced during join target reads".to_owned(),
        rimz::store::message::DeliveryGate::Done,
    );
    env.store().queue_message(&message, "rimz-test").unwrap();

    let gate = crate::common::DeliveryRendezvous::new(&env, "join-target-reads");
    let mut command = live_server(&env, &[3]);
    command.env("RIMZ_TEST_MCP_JOIN_AFTER_TARGET_READS", &gate.path);
    let mut server = McpServer::spawn(command);
    server.initialize();

    server.start_call(
        1,
        "join",
        json!({"ids": ["subagent:busy-kid"], "timeout": "1s"}),
    );
    let mut held = gate.arrive();
    let announced = env
        .store()
        .queue_announced(&caller, jiff::Timestamp::now(), "rimz-test")
        .unwrap();
    assert_eq!(announced.len(), 1);
    held.write_all(&[0]).unwrap();

    let (joined, is_error) = tool_answer("join", &server.reply(&json!(1)));
    assert!(!is_error, "{joined}");
    assert_eq!(
        joined,
        json!({
            "joined": [
                {
                    "id": "subagent:busy-kid",
                    "status": "running",
                    "hint": "1 message from user arrives when you end your turn",
                }
            ]
        })
    );

    server.close();
    kid.kill().ok();
    kid.wait().ok();
}
