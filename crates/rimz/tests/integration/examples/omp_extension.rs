//! Node-driven delivery and lifecycle coverage for OMP's passive extension.

#[test]
#[cfg(unix)]
fn extension_orders_delivery_without_blocking_native_handlers() {
    use crate::common::Env;
    use serde_json::Value;

    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension = dir.path().join("rimz.mjs");
    std::fs::write(
        &extension,
        include_str!("../../../src/agents/adapters/omp/extension.ts"),
    )
    .unwrap();
    let harness = dir.path().join("harness.mjs");
    std::fs::write(&harness, r#"
import assert from "node:assert/strict";
import childProcess from "node:child_process";
import {EventEmitter} from "node:events";
import {syncBuiltinESMExports} from "node:module";
import {pathToFileURL} from "node:url";
const delivered = [];
let complete;
let registrationStarted;
let finishRegistration;
const registration = new Promise(resolve => { registrationStarted = resolve; });
const waitFor = count => delivered.length >= count ? Promise.resolve() : new Promise(resolve => {
  complete = () => { if (delivered.length >= count) resolve(); };
});
process.env.RIMZ_BIN = "capture";
process.env.RIMZ_LAUNCH_REMINDERS = "remember";
childProcess.spawn = (binary, args, options) => {
  assert.equal(binary, "capture");
  assert.deepEqual(args, ["hooks", "feed", "--source", "omp"]);
  assert.deepEqual(options.stdio, ["pipe", "pipe", "pipe"]);
  assert.equal(options.env.RIMZ_AGENT_PID, String(process.pid));
  const child = new EventEmitter();
  child.stdout = {resume() {}};
  child.stderr = {resume() {}};
  child.unref = () => {};
  child.stdin = new EventEmitter();
  child.stdin.end = body => {
    const payload = JSON.parse(body);
    const deliver = () => {
      delivered.push(payload);
      child.emit("close", 0);
      complete?.();
    };
    if (payload.hook_event_name === "session_start" && payload.session_id === "main-two") {
      finishRegistration = deliver;
      registrationStarted();
    } else {
      setTimeout(deliver, payload.hook_event_name === "session_start" ? 80 : 0);
    }
  };
  return child;
};
syncBuiltinESMExports();
const {default: rimz} = await import(pathToFileURL(process.argv[2]));
const handlers = new Map();
let effort = "high";
let usage = {percent: 0, tokens: 0, contextWindow: 32768};
rimz({on: (name, handler) => handlers.set(name, handler), getThinkingLevel: () => effort});
let id = "main-one";
const ctx = {agent: {kind: "main"}, hasUI: true, model: {id: "probe"},
  sessionManager: {getSessionId: () => id, getCwd: () => process.argv[3], getBranch: () => []},
  getContextUsage: () => usage};
const fire = (name, event = {}) => handlers.get(name)(event, ctx);
assert.equal(fire("session_start"), undefined);
assert.deepEqual(fire("before_agent_start", {prompt: "hello", systemPrompt: ["original"]}),
  {systemPrompt: ["original", "remember"]});
assert.equal(process.env.RIMZ_LAUNCH_REMINDERS, undefined);
await waitFor(2);
assert.equal(fire("session_switch"), undefined);
id = "main-two";
fire("session_switch", {reason: "resume"});
ctx.model = {id: "restored", contextWindow: 65536};
effort = "low";
usage = {percent: 50, tokens: 32768, contextWindow: 65536};
fire("before_agent_start", {prompt: "again", systemPrompt: []});
assert.equal(fire("tool_call", {toolName: "ask", toolCallId: "q", input: {questions: [{question: "Which?"}]}}), undefined);
fire("agent_end", {messages: [{role: "assistant", stopReason: "stop", content: "Done"}]});
fire("tool_execution_end", {toolName: "ask", toolCallId: "q"});
fire("tool_approval_resolved", {toolCallId: "p"});
for (const handler of handlers.values()) {
  assert.equal(handler({}, {...ctx, agent: {kind: "sub"}}), undefined);
}
await registration;
const shutdown = fire("session_shutdown");
assert(shutdown instanceof Promise, "shutdown must let OMP await queued delivery");
let shutdownResolved = false;
shutdown.then(() => { shutdownResolved = true; });
await Promise.resolve();
assert.equal(shutdownResolved, false, "shutdown must wait behind the in-flight helper");
finishRegistration();
await shutdown;
assert.equal(delivered.at(-1).hook_event_name, "session_shutdown", "shutdown must resolve after its envelope is delivered");
const switched = delivered.find(event => event.hook_event_name === "session_start" && event.session_id === "main-two");
assert.deepEqual(Object.keys(switched).sort(), ["cwd", "hook_event_name", "session_id"],
  "switch registration must not publish unrestored context");
const started = delivered.find(event => event.hook_event_name === "before_agent_start" && event.session_id === "main-two");
assert.equal(started.model, "restored");
assert.equal(started.effort, "low");
assert.equal(started.context_pct, 50);
assert.equal(started.context_window, 65536);
assert.equal(started.total_tokens, 32768);
assert(delivered.every(event => !("total_cost_usd" in event)));
console.log(JSON.stringify(delivered));
"#).unwrap();
    let env = Env::new();
    env.record(&env.project_root);
    let output = std::process::Command::new("node")
        .arg(&harness)
        .arg(&extension)
        .arg(&env.project_root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        events.len(),
        8,
        "same-id switches and late closes are neutral"
    );
    for event in &events[..2] {
        let output = env.run_hook("omp", &event.to_string());
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty());
    }
    assert_eq!(
        env.snapshot_json()["agents"][0]["status"],
        "running",
        "a slow registration helper must not reset a started turn to idle"
    );
    let names = events
        .iter()
        .map(|event| {
            (
                event["hook_event_name"].as_str().unwrap(),
                event["session_id"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            ("session_start", "main-one"),
            ("before_agent_start", "main-one"),
            ("session_shutdown", "main-one"),
            ("session_start", "main-two"),
            ("before_agent_start", "main-two"),
            ("tool_call", "main-two"),
            ("agent_end", "main-two"),
            ("session_shutdown", "main-two"),
        ]
    );
    for event in &events[2..events.len() - 1] {
        assert!(env.run_hook("omp", &event.to_string()).status.success());
    }
    let settled = env.snapshot_json();
    assert!(
        settled["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent["status"] == "success"),
        "{settled}"
    );
    assert!(
        env.run_hook("omp", &events.last().unwrap().to_string())
            .status
            .success()
    );
}

#[test]
#[cfg(unix)]
fn extension_drops_stale_split_across_compaction_and_omits_fresh_zero_sentinel() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension = dir.path().join("rimz.mjs");
    std::fs::write(
        &extension,
        include_str!("../../../src/agents/adapters/omp/extension.ts"),
    )
    .unwrap();
    let harness = dir.path().join("harness.mjs");
    std::fs::write(&harness, r#"
import assert from "node:assert/strict";
import childProcess from "node:child_process";
import {EventEmitter} from "node:events";
import {syncBuiltinESMExports} from "node:module";
import {pathToFileURL} from "node:url";

const delivered = [];
process.env.RIMZ_BIN = "capture";
childProcess.spawn = () => {
  const child = new EventEmitter();
  child.stdout = {resume() {}};
  child.stderr = {resume() {}};
  child.unref = () => {};
  child.stdin = new EventEmitter();
  child.stdin.end = body => {
    delivered.push(JSON.parse(body));
    setImmediate(() => child.emit("close", 0));
  };
  return child;
};
syncBuiltinESMExports();
const {default: rimz} = await import(pathToFileURL(process.argv[2]));
const handlers = new Map();
rimz({on: (name, handler) => handlers.set(name, handler), getThinkingLevel: () => "high"});
let branch = [];
let usage = {contextWindow: 32768};
const ctx = {
  agent: {kind: "main"},
  hasUI: true,
  model: {id: "probe", contextWindow: 32768},
  sessionManager: {getSessionId: () => "main-1", getCwd: () => "/work", getBranch: () => branch},
  getContextUsage: () => usage,
};
const fire = (name, event = {}) => handlers.get(name)(event, ctx);

fire("session_start");
branch = [
  {type: "message", message: {role: "assistant", usage: {input: 100, cacheRead: 200, cacheWrite: 50, output: 10}}},
];
usage = {percent: 20, tokens: 350, contextWindow: 32768};
fire("turn_end", {message: {role: "assistant", usage: {input: 100, cacheRead: 200, cacheWrite: 50, output: 10}}});
branch.push({type: "compaction"});
usage = {percent: 5, tokens: 1200, contextWindow: 32768};
fire("session_compact");
usage = {percent: 10, tokens: 3000, contextWindow: 32768};
fire("turn_end", {message: {role: "assistant", usage: {input: 400, cacheRead: 2500, cacheWrite: 100, output: 20}}});
await fire("session_shutdown");

const start = delivered.find(ev => ev.hook_event_name === "session_start");
assert.equal(start.total_tokens, undefined, "fresh session with missing tokens must not fabricate 0");
assert.equal(start.context_pct, undefined, "fresh session with missing percent must not fabricate 0");

const compact = delivered.find(ev => ev.hook_event_name === "session_compact");
assert.equal(compact.input_tokens, undefined, "compaction must clear pre-compaction call split");
assert.equal(compact.cache_read_input_tokens, undefined);
assert.equal(compact.context_is_estimate, true, "post-compaction usage without a post-compaction call must be marked estimate");
assert.equal(compact.total_tokens, 1200);

const turns = delivered.filter(ev => ev.hook_event_name === "turn_end");
assert.equal(turns.length, 2);
assert.equal(turns[0].input_tokens, 100);
assert.equal(turns[0].context_is_estimate, undefined);
assert.equal(turns[1].input_tokens, 400);
assert.equal(turns[1].context_is_estimate, undefined, "post-compaction call must clear the estimate flag");
"#).unwrap();
    let output = std::process::Command::new("node")
        .arg(&harness)
        .arg(&extension)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(unix)]
fn extension_preserves_estimate_on_zero_usage() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension = dir.path().join("rimz.mjs");
    std::fs::write(
        &extension,
        include_str!("../../../src/agents/adapters/omp/extension.ts"),
    )
    .unwrap();
    let harness = dir.path().join("harness.mjs");
    std::fs::write(&harness, r#"
import assert from "node:assert/strict";
import childProcess from "node:child_process";
import {EventEmitter} from "node:events";
import {syncBuiltinESMExports} from "node:module";
import {pathToFileURL} from "node:url";

const delivered = [];
process.env.RIMZ_BIN = "capture";
childProcess.spawn = () => {
  const child = new EventEmitter();
  child.stdout = {resume() {}};
  child.stderr = {resume() {}};
  child.unref = () => {};
  child.stdin = new EventEmitter();
  child.stdin.end = body => {
    delivered.push(JSON.parse(body));
    setImmediate(() => child.emit("close", 0));
  };
  return child;
};
syncBuiltinESMExports();
const {default: rimz} = await import(pathToFileURL(process.argv[2]));
const handlers = new Map();
rimz({on: (name, handler) => handlers.set(name, handler), getThinkingLevel: () => "high"});
const branch = [
  {type: "message", message: {role: "assistant", usage: {input: 100, cacheRead: 200, cacheWrite: 50, output: 10}}},
  {type: "compaction"},
  {type: "message", message: {role: "assistant", usage: {input: 0, cacheRead: 0, cacheWrite: 0, output: 0}}},
];
let usage = {percent: 12, tokens: 1200, contextWindow: 32768};
const ctx = {
  agent: {kind: "main"},
  hasUI: true,
  model: {id: "probe", contextWindow: 32768},
  sessionManager: {getSessionId: () => "main-1", getCwd: () => "/work", getBranch: () => branch},
  getContextUsage: () => usage,
};
const fire = (name, event = {}) => handlers.get(name)(event, ctx);

fire("session_start");
const zeroUsage = {input: 0, output: 0, cacheRead: 0, cacheWrite: 0};
fire("message_update", {message: {role: "assistant", usage: zeroUsage}});
fire("turn_end", {message: {role: "assistant", usage: zeroUsage}});
fire("agent_end", {messages: [{role: "assistant", usage: zeroUsage}]});

usage = {percent: 25, tokens: 8000, contextWindow: 32768};
fire("turn_end", {message: {role: "assistant", usage: {input: 5000, cacheRead: 2500, cacheWrite: 500, output: 40}}});
await fire("session_shutdown");

const start = delivered.find(ev => ev.hook_event_name === "session_start");
assert.equal(start.context_is_estimate, true, "hydrate must ignore zero-input assistant after compaction");
assert.equal(start.input_tokens, undefined, "hydrate must not attach zero-input assistant usage");

const update = delivered.find(ev => ev.hook_event_name === "message_update");
assert.equal(update.context_is_estimate, true, "zero-usage message_update must not clear postCompactionEstimate");
assert.equal(update.input_tokens, undefined, "zero-usage message_update must not set lastUsage");

const turns = delivered.filter(ev => ev.hook_event_name === "turn_end");
assert.equal(turns[0].context_is_estimate, true, "zero-usage turn_end must not clear postCompactionEstimate");
assert.equal(turns[0].input_tokens, undefined);
assert.equal(turns[1].context_is_estimate, undefined, "measured turn_end clears postCompactionEstimate");
assert.equal(turns[1].input_tokens, 5000);

const agentEnd = delivered.find(ev => ev.hook_event_name === "agent_end");
assert.equal(agentEnd.context_is_estimate, true, "zero-usage agent_end must not clear postCompactionEstimate");
assert.equal(agentEnd.input_tokens, undefined);
"#).unwrap();
    let output = std::process::Command::new("node")
        .arg(&harness)
        .arg(&extension)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(unix)]
fn extension_sends_fractional_context_pct() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension = dir.path().join("rimz.mjs");
    std::fs::write(
        &extension,
        include_str!("../../../src/agents/adapters/omp/extension.ts"),
    )
    .unwrap();
    let harness = dir.path().join("harness.mjs");
    std::fs::write(
        &harness,
        r#"
import assert from "node:assert/strict";
import childProcess from "node:child_process";
import {EventEmitter} from "node:events";
import {syncBuiltinESMExports} from "node:module";
import {pathToFileURL} from "node:url";

const delivered = [];
process.env.RIMZ_BIN = "capture";
childProcess.spawn = () => {
  const child = new EventEmitter();
  child.stdout = {resume() {}};
  child.stderr = {resume() {}};
  child.unref = () => {};
  child.stdin = new EventEmitter();
  child.stdin.end = body => {
    delivered.push(JSON.parse(body));
    setImmediate(() => child.emit("close", 0));
  };
  return child;
};
syncBuiltinESMExports();
const {default: rimz} = await import(pathToFileURL(process.argv[2]));
const handlers = new Map();
rimz({on: (name, handler) => handlers.set(name, handler), getThinkingLevel: () => "high"});
const ctx = {
  agent: {kind: "main"},
  hasUI: true,
  model: {id: "probe", contextWindow: 32768},
  sessionManager: {getSessionId: () => "main-1", getCwd: () => "/work", getBranch: () => []},
  getContextUsage: () => ({percent: 12.5, tokens: 4096, contextWindow: 32768}),
};
handlers.get("session_start")({}, ctx);
await handlers.get("session_shutdown")({}, ctx);
const start = delivered.find(ev => ev.hook_event_name === "session_start");
assert.equal(start.context_pct, 12.5, "usage.percent must be sent unrounded");
"#,
    )
    .unwrap();
    let output = std::process::Command::new("node")
        .arg(&harness)
        .arg(&extension)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(unix)]
fn extension_clears_on_reset_boundary_and_rehydrates_on_session_tree() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension = dir.path().join("rimz.mjs");
    std::fs::write(
        &extension,
        include_str!("../../../src/agents/adapters/omp/extension.ts"),
    )
    .unwrap();
    let harness = dir.path().join("harness.mjs");
    std::fs::write(&harness, r#"
import assert from "node:assert/strict";
import childProcess from "node:child_process";
import {EventEmitter} from "node:events";
import {syncBuiltinESMExports} from "node:module";
import {pathToFileURL} from "node:url";

const delivered = [];
process.env.RIMZ_BIN = "capture";
childProcess.spawn = () => {
  const child = new EventEmitter();
  child.stdout = {resume() {}};
  child.stderr = {resume() {}};
  child.unref = () => {};
  child.stdin = new EventEmitter();
  child.stdin.end = body => {
    delivered.push(JSON.parse(body));
    setImmediate(() => child.emit("close", 0));
  };
  return child;
};
syncBuiltinESMExports();
const {default: rimz} = await import(pathToFileURL(process.argv[2]));
const handlers = new Map();
rimz({on: (name, handler) => handlers.set(name, handler), getThinkingLevel: () => "high"});
let branch = [
  {type: "message", message: {role: "assistant", usage: {input: 5000, cacheRead: 2500, cacheWrite: 500, output: 40}}},
  {type: "reset_boundary"},
];
let usage = {percent: 0, tokens: 0, contextWindow: 32768};
const ctx = {
  agent: {kind: "main"},
  hasUI: true,
  model: {id: "probe", contextWindow: 32768},
  sessionManager: {getSessionId: () => "main-1", getCwd: () => "/work", getBranch: () => branch},
  getContextUsage: () => usage,
};
const fire = (name, event = {}) => {
  const handler = handlers.get(name);
  assert.equal(typeof handler, "function", `missing handler for ${name}`);
  return handler(event, ctx);
};

fire("session_start");

branch = [
  {type: "message", message: {role: "assistant", usage: {input: 700, cacheRead: 300, cacheWrite: 0, output: 15}}},
];
usage = {percent: 3, tokens: 1000, contextWindow: 32768};
fire("session_tree");
fire("before_agent_start", {prompt: "on older branch", systemPrompt: []});
await fire("session_shutdown");

const start = delivered.find(ev => ev.hook_event_name === "session_start");
assert.equal(start.input_tokens, undefined, "reset_boundary must clear pre-clear lastUsage on hydrate");
assert.equal(start.context_is_estimate, undefined, "reset_boundary must not mark cleared context as compaction estimate");

const prompt = delivered.find(ev => ev.hook_event_name === "before_agent_start");
assert.equal(prompt.input_tokens, 700, "session_tree must rehydrate usage from the target branch");
assert.equal(prompt.cache_read_input_tokens, 300);
"#).unwrap();
    let output = std::process::Command::new("node")
        .arg(&harness)
        .arg(&extension)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
