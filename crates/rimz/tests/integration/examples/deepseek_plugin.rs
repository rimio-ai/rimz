//! Node-driven lifecycle, detached-fork deferral, inbox claims, disposal,
//! compaction, and waterfall coverage for DeepSeek's Cordis plugin (`plugin.mjs`).

#[test]
#[cfg(unix)]
fn plugin_handles_forks_inbox_claims_disposal_compaction_and_sync_throws() {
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
    let plugin = dir.path().join("rimz.mjs");
    std::fs::write(
        &plugin,
        include_str!("../../../src/agents/adapters/deepseek/plugin.mjs"),
    )
    .unwrap();
    let harness = dir.path().join("harness.mjs");
    std::fs::write(
        &harness,
        r#"
import assert from "node:assert/strict";
import childProcess from "node:child_process";
import { EventEmitter } from "node:events";
import { syncBuiltinESMExports } from "node:module";
import { pathToFileURL } from "node:url";

const delivered = [];
let onDelivered;
let holdTurnEnd = false;
let turnEndStarted;
let releaseTurnEnd;
const resetTurnEndGate = () => {
  holdTurnEnd = true;
  releaseTurnEnd = undefined;
  return new Promise((resolve) => {
    turnEndStarted = resolve;
  });
};
const waitFor = (count) =>
  delivered.length >= count
    ? Promise.resolve()
    : new Promise((resolve) => {
        onDelivered = () => {
          if (delivered.length >= count) resolve();
        };
      });

process.env.RIMZ_BIN = "capture";
childProcess.spawnSync = () => {
  throw new Error("plugin must not call spawnSync on disposal");
};
childProcess.spawn = (binary, args, options) => {
  assert.equal(binary, "capture");
  assert.deepEqual(args, ["hooks", "feed", "--source", "deepseek"]);
  assert.deepEqual(options.stdio, ["pipe", "ignore", "ignore"]);
  assert.equal(options.env.RIMZ_AGENT_PID, String(process.pid));
  const child = new EventEmitter();
  child.unref = () => {};
  child.kill = () => {};
  child.stdin = new EventEmitter();
  child.stdin.end = (body) => {
    const payload = JSON.parse(body);
    const finish = () => {
      delivered.push(payload);
      child.emit("close", 0);
      onDelivered?.();
    };
    if (holdTurnEnd && payload.hook_event_name === "turn_end") {
      holdTurnEnd = false;
      releaseTurnEnd = finish;
      turnEndStarted();
    } else {
      setTimeout(finish, 0);
    }
  };
  return child;
};
syncBuiltinESMExports();

const { apply } = await import(pathToFileURL(process.argv[2]));
const cwd = process.argv[3];

function makeCtx(rootState) {
  const listeners = new Map();
  const disposers = [];
  const rootFiber = { uid: 0, state: rootState };
  const ctx = {
    root: { fiber: rootFiber },
    get(service) {
      if (service === "pluginPackages") {
        return { packageOf: () => ({ version: "0.2.2-rc.5" }) };
      }
      return undefined;
    },
    on(name, handler) {
      if (!listeners.has(name)) listeners.set(name, []);
      listeners.get(name).push(handler);
    },
    effect(factory) {
      const dispose = factory();
      if (typeof dispose === "function") disposers.push(dispose);
    },
  };
  apply(ctx);
  return {
    rootFiber,
    listeners,
    emit(name, ...args) {
      for (const fn of listeners.get(name) ?? []) fn(...args);
    },
    waterfall(name, req, next) {
      const [fn] = listeners.get(name) ?? [];
      return fn(req, next);
    },
    dispose() {
      return disposers[0]?.();
    },
  };
}

const flushMicrotasks = async () => {
  await Promise.resolve();
  await Promise.resolve();
};

const h1 = makeCtx(2);
assert.equal(h1.listeners.has("agent/inbox/inserted"), false, "no inbox inserted FIFO handler");
assert.equal(h1.listeners.has("agent/inbox/discarded"), false, "no inbox discarded FIFO handler");

const rootSession = { id: "root-1", header: { cwd } };
const detachedFork = {
  id: "detached-fork",
  header: { cwd, parentSession: "root-1", delegationDepth: 0 },
};
const detachedEmptyFork = {
  id: "detached-empty-fork",
  header: { cwd },
};
const forkSession = {
  id: "fork-1",
  header: { cwd, parentSession: "root-1", delegationDepth: 0 },
};
const nestedFork = {
  id: "fork-2",
  header: { cwd, parentSession: "fork-1", delegationDepth: 1 },
};
const subSession = {
  id: "sub-1",
  header: { cwd, origin: "subagent", parentSession: "root-1", delegationDepth: 1 },
};

h1.emit("agent/created", { agent: { session: rootSession }, source: "startup" });
// Detached /fork copies (seeded and empty-session) disposed with no turn emit nothing.
h1.emit("agent/created", { agent: { session: detachedFork }, source: "startup" });
h1.emit("agent/disposed", { agent: { session: detachedFork } });
h1.emit("agent/created", { agent: { session: detachedEmptyFork }, source: "startup" });
h1.emit("agent/disposed", { agent: { session: detachedEmptyFork } });
// Active fork promotes on first live turn; resumed nested fork emits immediately (B1).
h1.emit("agent/created", { agent: { session: forkSession }, source: "startup" });
h1.emit("agent/created", { agent: { session: nestedFork }, source: "resume" });
h1.emit("agent/created", { agent: { session: subSession }, source: "subagent" });

// Fork turn must promote fork-1 (session_start with forked: true before turn_start); subagent stays suppressed.
h1.emit("session/event", forkSession, { type: "turn/start", data: { turn: 1 } });
h1.emit("agent/inbox/claimed", {
  agent: { session: forkSession },
  turn: 1,
  message: { id: "f-1", role: "user", content: "fork hello" },
});
h1.emit("session/event", subSession, { type: "turn/start", data: { turn: 1 } });
await flushMicrotasks();
h1.emit("session/event", forkSession, {
  type: "turn/end",
  data: { turn: 1, reason: { kind: "completed" } },
});

// Turn 1 claims q-1 synchronously with block-array content directly from agent/inbox/claimed;
// non-user claimed messages are ignored.
h1.emit("session/event", rootSession, { type: "turn/start", data: { turn: 1 } });
h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 1,
  message: { id: "sys-1", role: "system", content: "ignore system" },
});
h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 1,
  message: { id: "q-1", role: "user", content: [{ type: "text", text: "first queued" }] },
});
await flushMicrotasks();
h1.emit("session/event", rootSession, {
  type: "turn/end",
  data: { turn: 1, reason: { kind: "completed" } },
});

// Turn 2 claims q-2 synchronously, then receives two batched mid-turn steers and one steer flushed by tool_start.
h1.emit("session/event", rootSession, { type: "turn/start", data: { turn: 2 } });
h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 2,
  message: { id: "q-2", role: "user", content: "second queued" },
});
await flushMicrotasks();

h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 2,
  message: { id: "s-1", role: "user", content: "steer one" },
});
h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 2,
  message: { id: "s-2", role: "user", content: "steer two" },
});
await flushMicrotasks();

h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 2,
  message: { id: "s-3", role: "user", content: "steer before tool" },
});
h1.waterfall(
  "tools/pre-execute",
  { agent: { session: rootSession }, name: "bash", callId: "call-1" },
  () => "ok",
);
h1.emit("session/event", rootSession, {
  type: "turn/end",
  data: { turn: 2, reason: { kind: "completed" } },
});

// Turn 3 combines synchronous steer + queued claim into one turn_start without state_snapshot.
h1.emit("session/event", rootSession, { type: "turn/start", data: { turn: 3 } });
h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 3,
  message: { id: "s-4", role: "user", content: "open steer" },
});
h1.emit("agent/inbox/claimed", {
  agent: { session: rootSession },
  turn: 3,
  message: { id: "q-4", role: "user", content: "open queued" },
});
await flushMicrotasks();

// Compaction auto flag derived from event.data.turn (null -> false, number -> true, absent -> omitted).
h1.emit("session/event", rootSession, {
  type: "compaction/start",
  data: { compactionId: "c-manual", turn: null },
});
h1.emit("session/event", rootSession, {
  type: "compaction/end",
  data: { compactionId: "c-manual", turn: null },
});
h1.emit("session/event", rootSession, {
  type: "compaction/start",
  data: { compactionId: "c-auto", turn: 3 },
});
h1.emit("session/event", rootSession, {
  type: "compaction/end",
  data: { compactionId: "c-auto", turn: 3 },
});
h1.emit("session/event", rootSession, {
  type: "compaction/start",
  data: { compactionId: "c-unknown" },
});

// Sync throw from next() in both waterfall handlers emits *_resolved and rethrows.
const approvalBoom = new Error("approval boom");
assert.throws(
  () =>
    h1.waterfall(
      "approval/request",
      { agent: { session: rootSession }, toolName: "bash", callId: "app-sync" },
      () => {
        throw approvalBoom;
      },
    ),
  (err) => err === approvalBoom,
);
const questionBoom = new Error("question boom");
assert.throws(
  () =>
    h1.waterfall(
      "user-questions/request",
      {
        agent: { session: rootSession },
        questions: [{ id: "q-sync", question: "Continue?" }],
      },
      () => {
        throw questionBoom;
      },
    ),
  (err) => err === questionBoom,
);

// Hot-reload / plugin disable (root fiber still ACTIVE = 2): drains in-flight turn_end, emits NO session_end.
const hotReloadGate = resetTurnEndGate();
h1.emit("session/event", rootSession, {
  type: "turn/end",
  data: { turn: 3, reason: { kind: "completed" } },
});
await hotReloadGate;
const hotDispose = h1.dispose();
assert(hotDispose instanceof Promise, "dispose must return a Promise while draining");
let hotDone = false;
hotDispose.then(() => {
  hotDone = true;
});
await flushMicrotasks();
assert.equal(hotDone, false, "hot-reload dispose must await queued delivery");
releaseTurnEnd();
await hotDispose;
assert(
  delivered.every((event) => event.hook_event_name !== "session_end"),
  `hot-reload dispose must not emit session_end: ${JSON.stringify(delivered.map((e) => e.hook_event_name))}`,
);

const beforeExitCount = delivered.length;

// Real shutdown (root fiber UNLOADING = 5): awaits slow turn_end BEFORE sending session_end.
const h2 = makeCtx(2);
const exitSession = { id: "exit-1", header: { cwd } };
h2.emit("agent/created", { agent: { session: exitSession }, source: "startup" });
h2.emit("session/event", exitSession, { type: "turn/start", data: { turn: 1 } });
await flushMicrotasks();
const exitGate = resetTurnEndGate();
h2.emit("session/event", exitSession, {
  type: "turn/end",
  data: { turn: 1, reason: { kind: "completed" } },
});
await exitGate;
h2.rootFiber.state = 5;
const exitDispose = h2.dispose();
assert(exitDispose instanceof Promise, "shutdown dispose must return a Promise");
let exitDone = false;
exitDispose.then(() => {
  exitDone = true;
});
await flushMicrotasks();
assert.equal(exitDone, false, "shutdown dispose must wait behind in-flight turn_end");
releaseTurnEnd();
await exitDispose;
await waitFor(beforeExitCount + 4);

const exitEvents = delivered
  .slice(beforeExitCount)
  .map((event) => [event.hook_event_name, event.session_id]);
assert.deepEqual(exitEvents, [
  ["session_start", "exit-1"],
  ["turn_start", "exit-1"],
  ["turn_end", "exit-1"],
  ["session_end", "exit-1"],
]);

// /new and /rewind promote pending replacement immediately on predecessor agent/disposed;
// an unpromoted pending agent is dropped silently on root-unloading dispose.
const beforeSwitchCount = delivered.length;
const h3 = makeCtx(2);
const oldSession = { id: "old-1", header: { cwd } };
const newSession = { id: "new-1", header: { cwd } };
const rewindSession = { id: "rewind-1", header: { cwd, parentSession: "new-1" } };
const lingeringPending = { id: "pending-drop", header: { cwd, parentSession: "rewind-1" } };
h3.emit("agent/created", { agent: { session: oldSession }, source: "startup" });
h3.emit("agent/created", { agent: { session: newSession }, source: "startup" });
h3.emit("agent/disposed", { agent: { session: oldSession } });
h3.emit("agent/created", { agent: { session: rewindSession }, source: "startup" });
h3.emit("agent/disposed", { agent: { session: newSession } });
h3.emit("agent/created", { agent: { session: lingeringPending }, source: "startup" });
h3.rootFiber.state = 5;
await h3.dispose();
await waitFor(beforeSwitchCount + 6);
assert.deepEqual(
  delivered.slice(beforeSwitchCount).map((e) => [e.hook_event_name, e.session_id, e.forked ?? false]),
  [
    ["session_start", "old-1", false],
    ["session_end", "old-1", false],
    ["session_start", "new-1", false],
    ["session_end", "new-1", false],
    ["session_start", "rewind-1", true],
    ["session_end", "rewind-1", false],
  ],
);

// Detached /fork copies, unpromoted pending agents, and subagents never emit events.
assert(delivered.every((event) => event.session_id !== "sub-1"));
assert(delivered.every((event) => event.session_id !== "detached-fork"));
assert(delivered.every((event) => event.session_id !== "detached-empty-fork"));
assert(delivered.every((event) => event.session_id !== "pending-drop"));

// Active fork-1 promotes session_start (with forked: true) strictly before turn_start;
// resumed nested fork-2 emits session_start with forked: true immediately.
const fork1Events = delivered.filter((event) => event.session_id === "fork-1");
assert.deepEqual(
  fork1Events.map((e) => [e.hook_event_name, e.forked ?? false]),
  [
    ["session_start", true],
    ["turn_start", false],
    ["turn_end", false],
  ],
);
const fork2Start = delivered.find(
  (event) => event.session_id === "fork-2" && event.hook_event_name === "session_start",
);
assert.equal(fork2Start?.forked, true, "resumed nested fork must stamp forked: true");

// Verify claimed prompts, batched mid-turn snapshots, pre-tool flush ordering, and combined open.
const rootEvents = delivered.filter((event) => event.session_id === "root-1");
const rootTurnStarts = rootEvents.filter((event) => event.hook_event_name === "turn_start");
assert.deepEqual(
  rootTurnStarts.map((event) => ({
    turn: event.turn,
    prompt: event.prompt,
    state_snapshot: event.state_snapshot ?? null,
  })),
  [
    { turn: 1, prompt: "first queued", state_snapshot: null },
    { turn: 2, prompt: "second queued", state_snapshot: null },
    { turn: 2, prompt: "steer one\n\nsteer two", state_snapshot: true },
    { turn: 2, prompt: "steer before tool", state_snapshot: true },
    { turn: 3, prompt: "open steer\n\nopen queued", state_snapshot: null },
  ],
);
const steerIdx = rootEvents.findIndex((e) => e.prompt === "steer before tool");
const toolIdx = rootEvents.findIndex((e) => e.hook_event_name === "tool_start");
assert(steerIdx !== -1 && toolIdx !== -1 && steerIdx < toolIdx, "steer must flush before tool_start");

// Compaction auto assertions.
const compactions = rootEvents.filter(
  (e) => e.hook_event_name === "compaction_start" || e.hook_event_name === "compaction_end",
);
assert.deepEqual(
  compactions.map((e) => [e.hook_event_name, e.compaction_id, "auto" in e ? e.auto : "omitted"]),
  [
    ["compaction_start", "c-manual", false],
    ["compaction_end", "c-manual", false],
    ["compaction_start", "c-auto", true],
    ["compaction_end", "c-auto", true],
    ["compaction_start", "c-unknown", "omitted"],
  ],
);

// Sync-throw resolution assertions.
assert.equal(
  rootEvents.filter((e) => e.hook_event_name === "approval_resolved" && e.call_id === "app-sync").length,
  1,
);
assert.equal(
  rootEvents.filter(
    (e) => e.hook_event_name === "user_questions_resolved" && e.request_id === "q-sync",
  ).length,
  1,
);

console.log(JSON.stringify(delivered));
"#,
    )
    .unwrap();

    let env = Env::new();
    env.record(&env.project_root);
    let output = std::process::Command::new("node")
        .arg(&harness)
        .arg(&plugin)
        .arg(&env.project_root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "node harness failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let events: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let mut root_turn_2_started_at: Option<Value> = None;
    let mut saw_fork_1_on_card = false;
    let mut saw_fork_2_on_card = false;
    for event in &events {
        let hook_out = env.run_hook("deepseek", &event.to_string());
        assert!(hook_out.status.success(), "{event}: {hook_out:?}");
        assert!(hook_out.stdout.is_empty(), "{event}: stdout must be empty");

        let sid = event["session_id"].as_str();
        let kind = event["hook_event_name"].as_str();
        if matches!(sid, Some("fork-1" | "fork-2")) && kind == Some("session_start") {
            let snap = env.snapshot_json();
            let agents = snap["agents"].as_array().unwrap();
            if sid == Some("fork-1") {
                saw_fork_1_on_card |= agents.iter().any(|agent| agent["agent_id"] == "fork-1");
            } else {
                saw_fork_2_on_card |= agents.iter().any(|agent| agent["agent_id"] == "fork-2");
            }
        }
        if sid == Some("root-1") && kind == Some("turn_start") && event["turn"] == 2 {
            let snap = env.snapshot_json();
            let root = snap["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|agent| agent["agent_id"] == "root-1")
                .expect("root-1 row");
            if event.get("state_snapshot").and_then(Value::as_bool) == Some(true) {
                assert_eq!(
                    Some(root["turn_started_at"].clone()),
                    root_turn_2_started_at,
                    "mid-turn state_snapshot must not reset turn_started_at"
                );
            } else {
                root_turn_2_started_at = Some(root["turn_started_at"].clone());
            }
        }
    }

    assert!(saw_fork_1_on_card, "fork-1 must register on the card");
    assert!(
        saw_fork_2_on_card,
        "fork-2 (nested fork without origin=subagent) must register"
    );
    let final_snap = env.snapshot_json();
    let agents = final_snap["agents"].as_array().unwrap();
    for absent in [
        "sub-1",
        "detached-fork",
        "detached-empty-fork",
        "pending-drop",
    ] {
        assert!(
            !agents.iter().any(|agent| agent["agent_id"] == absent),
            "{absent} must stay filtered out: {final_snap:#}"
        );
    }
}
