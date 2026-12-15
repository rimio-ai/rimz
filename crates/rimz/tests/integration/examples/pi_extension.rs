//! Node-driven coverage for the embedded Pi extension. The extension is
//! TypeScript-flavored JavaScript loaded in-process by Pi, so this suite drives
//! the same exported factory through Node and captures the `rimz hooks feed`
//! envelopes it would spawn.

#[test]
#[cfg(unix)]
fn extension_tracks_settled_boundary_spend_and_child_lineage() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }

    // Pi 0.80.4 added the native `agent_settled` idle boundary. The extension
    // reads the host package's exported `VERSION` to gate on it: 0.80.4+
    // forwards `agent_end` as enrichment and waits for native `agent_settled`,
    // while older releases emit `agent_settled` themselves on `agent_end`.
    // Both paths must accumulate every upstream usage source, clear cost on
    // shutdown, and stop child rows at the same settled boundary.
    run_extension_harness("1.1.0", "agent_end", "agent_settled", false, None);
    run_extension_harness("0.80.3", "agent_settled", "agent_end", false, None);
}

#[test]
#[cfg(unix)]
fn extension_native_abort_overrides_retained_verdict() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    run_extension_harness("1.1.0", "agent_end", "agent_settled", true, None);
}

#[test]
#[cfg(unix)]
fn extension_requests_fast_only_for_supported_openai_models() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    run_extension_harness("1.4.0", "agent_end", "agent_settled", false, Some(true));
    run_extension_harness("0.57.0", "agent_settled", "agent_end", false, Some(true));
    run_extension_harness("0.56.9", "agent_settled", "agent_end", false, Some(false));
}

/// Drive the embedded extension through Node as if `PI_VERSION` were
/// `pi_version`, asserting the turn verdict rides `boundary_event` (carrying the
/// accumulated cost and the `turn_end` token split), the legacy `absent_event`
/// is never forwarded, native settlement and later envelopes retain standalone
/// charges, shutdown clears the running cost, only in-turn extension dialogs
/// outside a questionnaire are forwarded, and child factories report their own
/// session identity (relabelled when the child session is renamed) through the
/// process-lineage markers.
///
/// `fast_supported` `None` leaves `RIMZ_LAUNCH_FAST` unset and skips the fast
/// checks. `Some(b)` sets it to `1` and drives `before_provider_request` over
/// each route's listed ids, both OpenAI routes crossed with every id, and the
/// routes, payloads, and env values the gate refuses: the payload gains
/// `service_tier: "priority"` exactly when `b` is true and the route lists the
/// id. The envelopes then read `fast` as `b` for an admitted model, `false` for
/// an unlisted one, and absent for a session with no model.
#[cfg(unix)]
fn run_extension_harness(
    pi_version: &str,
    boundary_event: &str,
    absent_event: &str,
    aborted: bool,
    fast_supported: Option<bool>,
) {
    let dir = tempfile::tempdir().unwrap();
    let extension_path = stage_extension(dir.path(), pi_version);
    let (stub_path, capture_path, wait_helper_path) = stage_capture_harness(dir.path());

    let harness = dir.path().join("harness.mjs");
    std::fs::write(
        &harness,
        format!(
            r#"
import assert from "node:assert/strict";
import {{ waitForPayloads }} from {};

process.env.RIMZ_BIN = {};
process.env.RIMZ_CAPTURE = {};
const boundaryEvent = {};
const absentEvent = {};
const hasNativeSettled = {};
const aborted = {aborted};
const fastSupported = {};
delete process.env.RIMZ_LAUNCH_FAST;

const {{ default: rimz }} = await import({});
const makePi = () => {{
  const handlers = new Map();
  const busHandlers = new Map();
  const pi = {{
    on: (event, handler) => handlers.set(event, handler),
    events: {{
      on: (event, handler) => {{
        busHandlers.set(event, handler);
        return () => busHandlers.delete(event);
      }},
    }},
    getThinkingLevel: () => "medium",
  }};
  return {{ pi, handlers, busHandlers }};
}};
const {{ pi, handlers, busHandlers }} = makePi();
const {{
  pi: childPi,
  handlers: childHandlers,
  busHandlers: childBusHandlers,
}} = makePi();
let rootSessionId = "sess-1";
const anonymousUsage = {{ type: "usage", kind: "cache_warm", model: "gpt-5",
  usage: {{ input: 900, cost: {{ total: 0.1 }} }} }};
const rootBranch = [
  {{ ...anonymousUsage, id: "warm-1", usage: {{ cost: {{ total: 0.2 }} }} }},
  anonymousUsage,
  structuredClone(anonymousUsage),
];
const ctx = {{
  sessionManager: {{
    getSessionId: () => rootSessionId,
    getCwd: () => "/repo",
    getBranch: () => structuredClone(rootBranch),
  }},
  getContextUsage: () => ({{ percent: 45, contextWindow: 1000, tokens: 450 }}),
  model: {{ id: "gpt-5", provider: "openai-codex", api: "openai-codex-responses" }},
}};
const childCtx = {{
  sessionManager: {{
    getSessionId: () => "sess-child",
    getCwd: () => "/repo",
    getBranch: () => [{{ type: "session_info", name: "general-purpose#abc123" }}],
  }},
  getContextUsage: () => ({{ percent: 5, contextWindow: 1000, tokens: 50 }}),
  model: {{ id: "gpt-5-mini", provider: "openai", api: "openai-responses" }},
}};
const launchReminders = "<system_reminder>\nroom rules\n</system_reminder>";
process.env.RIMZ_LAUNCH_REMINDERS = launchReminders;
if (fastSupported !== null) process.env.RIMZ_LAUNCH_FAST = "1";
rimz(pi);
rimz(childPi);
const fastResults = [];
const fastExpected = [];
if (fastSupported !== null) {{
  assert.equal(process.env.RIMZ_LAUNCH_FAST, "1", "fast must remain inheritable");
  const payload = {{
    model: "kept", input: [{{ role: "user", content: "go" }}], service_tier: "flex",
  }};
  const codexModel = {{
    id: "gpt-5.6-sol", provider: "openai-codex", api: "openai-codex-responses",
  }};
  const openaiModel = {{ id: "gpt-5.4", provider: "openai", api: "openai-responses" }};
  const check = (label, model, body, admitted, hooks = handlers) => {{
    const original = structuredClone(body);
    const value = hooks.get("before_provider_request")?.({{ payload: body }}, {{ model }});
    fastResults.push([label, value ?? null, body]);
    fastExpected.push([
      label, admitted && fastSupported ? {{ ...original, service_tier: "priority" }} : null,
      original,
    ]);
  }};
  const codexIds = ["gpt-6.1-sol", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna",
    "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"];
  const openaiIds = ["gpt-6.1-sol", "gpt-6-astra", "gpt-6-luna", "gpt-5.6-sol",
    "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.4", "gpt-5.5", "gpt-5.3-codex"];
  for (const id of new Set([...codexIds, ...openaiIds])) {{
    check(`codex ${{id}}`, {{ ...codexModel, id }}, payload, codexIds.includes(id));
    check(`openai ${{id}}`, {{ ...openaiModel, id }}, payload, openaiIds.includes(id));
  }}
  check("openai", openaiModel, {{ input: "go" }}, true);
  check("child", openaiModel, payload, true, childHandlers);
  check("child unlisted", childCtx.model, payload, false, childHandlers);
  check("completions", {{ ...openaiModel, api: "openai-completions" }}, payload, false);
  check("virtual", {{ ...codexModel, api: "pi-virtual" }}, payload, false);
  check("other provider", {{ ...openaiModel, provider: "other" }}, payload, false);
  check("crossed pair", {{ ...openaiModel, api: "openai-codex-responses" }}, payload, false);
  check("unlisted", {{ ...codexModel, id: "gpt-5.6-sol-extra" }}, payload, false);
  check("no model", undefined, payload, false);
  for (const body of [null, [], "payload"]) check("malformed", codexModel, body, false);
  for (const env of [undefined, "0", "true"]) {{
    if (env === undefined) delete process.env.RIMZ_LAUNCH_FAST;
    else process.env.RIMZ_LAUNCH_FAST = env;
    check(`env ${{env}}`, codexModel, payload, false);
  }}
  process.env.RIMZ_LAUNCH_FAST = "1";
  const throwingPayload = {{ get input() {{ throw new Error("bad payload"); }} }};
  const exception = handlers.get("before_provider_request")?.(
    {{ payload: throwingPayload }}, {{ model: codexModel }},
  );
  fastResults.push(["exception", exception ?? null]);
  fastExpected.push(["exception", null]);
  ctx.model = codexModel;
}}
if ("RIMZ_LAUNCH_REMINDERS" in process.env) {{
  throw new Error("launch reminders stayed in the inheritable environment");
}}
handlers.get("session_start")({{ reason: "launch" }}, ctx);
if (fastSupported !== null) ctx.model = {{ ...ctx.model, id: "gpt-5" }};
const rootStart = await handlers.get("before_agent_start")({{ prompt: "go", systemPrompt: "base" }}, ctx);
if (rootStart?.systemPrompt !== `base\n\n${{launchReminders}}`) {{
  throw new Error(`primary system prompt lost the launch reminders: ${{JSON.stringify(rootStart)}}`);
}}

const busyUi = {{ ...ctx, hasUI: true, mode: "interactive", isIdle: () => false }};
handlers.get("ui_prompt_start")({{ reason: "open", kind: "confirm", title: " Allow deploy? " }}, busyUi);
handlers.get("ui_prompt_end")({{ reason: "close", kind: "confirm" }}, busyUi);
const idleUi = {{ ...busyUi, isIdle: () => true }};
handlers.get("ui_prompt_start")({{ reason: "open", kind: "select" }}, idleUi);
handlers.get("ui_prompt_end")({{ reason: "close", kind: "select" }}, idleUi);
handlers.get("ui_prompt_start")({{ reason: "open", kind: "select" }}, {{ ...busyUi, mode: "rpc" }});
const askCall = handlers.get("tool_call")({{
  toolCallId: "ask-call",
  toolName: "ask_user_question",
  input: {{ questions: [{{ question: "Ship?" }}] }},
}}, {{ ...ctx, hasUI: true }});
handlers.get("ui_prompt_start")({{ reason: "open", kind: "custom" }}, busyUi);
await askCall;
handlers.get("tool_execution_end")({{
  toolCallId: "sibling-call",
  toolName: "bash",
  isError: false,
}}, ctx);
rootBranch.push({{ ...anonymousUsage, id: "warm-2", usage: {{ cost: {{ total: 0.2 }} }} }});
handlers.get("turn_end")({{
  message: {{
    role: "assistant",
    usage: {{
      input: 10,
      output: 5,
      cacheRead: 3,
      cacheWrite: 2,
      totalTokens: 20,
      cost: {{ total: 0.25 }},
    }},
  }},
  toolResults: [{{
    role: "toolResult",
    usage: {{ output: 1, cost: {{ total: 0.05 }} }},
  }}],
}}, ctx);
handlers.get("session_tree")({{
  summaryEntry: {{
    type: "branch_summary",
    usage: {{ output: 2, cost: {{ total: 0.15 }} }},
  }},
}}, ctx);
handlers.get("session_compact")({{
  reason: "manual",
  willRetry: false,
  compactionEntry: {{
    type: "compaction",
    usage: {{
      input: 10,
      cost: {{ total: 0.10 }},
    }},
  }},
}}, ctx);
handlers.get("agent_end")({{
  messages: [{{
    role: "assistant",
    model: "gpt-5.5",
    stopReason: "stop",
    usage: {{ totalTokens: 20, cost: {{ total: 0.25 }} }},
  }}],
}}, ctx);
if (hasNativeSettled) {{
  rootBranch.push({{ ...anonymousUsage, id: "warm-3", usage: {{ cost: {{ total: 0.3 }} }} }});
  rootBranch.push(structuredClone(anonymousUsage));
  handlers.get("agent_settled")({{}}, ctx);
  handlers.get("before_agent_start")({{ prompt: "again", systemPrompt: "base" }}, ctx);
  handlers.get("agent_settled")({{}}, ctx);
}}
handlers.get("session_shutdown")({{ reason: "new" }}, ctx);
rootSessionId = "sess-2";
handlers.get("session_start")({{ reason: "new" }}, ctx);
if (globalThis[Symbol.for("rimz.pi.primary-session")]?.id !== "sess-2" ||
    process.env.RIMZ_PI_PARENT_SESSION !== "sess-2") {{
  throw new Error("primary markers did not follow the rotated session");
}}
childHandlers.get("session_start")({{ reason: "in-process-child" }}, childCtx);
const childStart = await childHandlers.get("before_agent_start")({{ prompt: "review", systemPrompt: "base" }}, childCtx);
if (childStart !== undefined) {{
  throw new Error(`in-process child inherited launch reminders: ${{JSON.stringify(childStart)}}`);
}}
childHandlers.get("session_info_changed")({{ name: "reviewer: fix the parser" }}, childCtx);
childHandlers.get("session_info_changed")({{ name: "reviewer: fix the parser" }}, childCtx);
childHandlers.get("agent_end")({{
  messages: [{{
    role: "assistant",
    stopReason: aborted ? "stop" : "error",
    errorMessage: aborted ? undefined : "child failed",
  }}],
}}, childCtx);
if (hasNativeSettled) childHandlers.get("agent_settled")(aborted ? {{ aborted: true }} : {{}}, childCtx);
handlers.get("session_shutdown")({{ reason: "quit" }}, ctx);
if (busHandlers.size !== 0 || childBusHandlers.size !== 0) {{
  throw new Error("extension registered plugin bus handlers");
}}

delete globalThis[Symbol.for("rimz.pi.primary-session")];
process.env.RIMZ_PI_PARENT_SESSION = "env-parent";
process.env.PI_SUBAGENT_CHILD_AGENT = "reviewer";
const {{ pi: subprocessPi, handlers: subprocessHandlers }} = makePi();
const subprocessCtx = {{
  sessionManager: {{
    getSessionId: () => "sess-subprocess",
    getCwd: () => "/repo/subprocess",
  }},
}};
rimz(subprocessPi);
subprocessHandlers.get("session_start")({{ reason: "launch" }}, subprocessCtx);
if (globalThis[Symbol.for("rimz.pi.primary-session")]?.id !== "sess-subprocess" ||
    process.env.RIMZ_PI_PARENT_SESSION !== "sess-subprocess") {{
  throw new Error("subprocess child did not claim its own process markers");
}}
subprocessHandlers.get("session_shutdown")({{ reason: "quit" }}, subprocessCtx);

if (hasNativeSettled) {{
  const {{ pi: dialogPi, handlers: dialogHandlers }} = makePi();
  const dialogCtx = {{
    sessionManager: {{ getSessionId: () => "sess-dialog", getCwd: () => "/repo" }},
    hasUI: true,
    mode: "interactive",
    isIdle: () => false,
  }};
  rimz(dialogPi);
  dialogHandlers.get("ui_prompt_start")({{ reason: "open", kind: "select" }}, dialogCtx);
  dialogHandlers.get("agent_settled")(aborted ? {{ aborted: true }} : {{}}, dialogCtx);
  dialogHandlers.get("ui_prompt_end")({{ reason: "close", kind: "select" }}, dialogCtx);
}}

delete globalThis[Symbol.for("rimz.pi.primary-session")];
delete process.env.RIMZ_PI_PARENT_SESSION;
const {{ pi: providerPi, handlers: providerHandlers }} = makePi();
const providerCtx = {{
  sessionManager: {{ getSessionId: () => "sess-providers", getCwd: () => "/repo" }},
  model: {{ id: "gpt-5", provider: "openai-codex" }},
}};
rimz(providerPi);
providerHandlers.get("session_start")({{ reason: "launch" }}, providerCtx);
providerHandlers.get("before_provider_request")({{ payload: {{}} }}, providerCtx);
providerHandlers.get("after_provider_response")({{
  headers: {{ "x-codex-primary-used-percent": "11" }},
}}, providerCtx);
providerHandlers.get("turn_end")({{
  message: {{ role: "assistant", provider: "openai-codex" }},
}}, providerCtx);
providerHandlers.get("model_select")({{
  model: {{ id: "virtual-model", provider: "virtual" }},
}}, providerCtx);
providerHandlers.get("thinking_level_select")({{ level: "high" }}, providerCtx);
providerHandlers.get("before_provider_request")({{ payload: {{}} }}, providerCtx);
providerHandlers.get("after_provider_response")({{
  headers: {{ "anthropic-ratelimit-unified-primary-used-percent": "22" }},
}}, providerCtx);
providerHandlers.get("turn_end")({{
  message: {{ role: "assistant", provider: "anthropic" }},
}}, providerCtx);
providerHandlers.get("agent_end")({{
  messages: [
    {{ role: "assistant", provider: "anthropic" }},
    {{ role: "assistant", provider: "openai-codex", stopReason: "stop" }},
  ],
}}, providerCtx);
providerHandlers.get("model_select")({{ model: {{ id: "gpt-5", provider: "" }} }}, providerCtx);

delete globalThis[Symbol.for("rimz.pi.primary-session")];
delete process.env.RIMZ_PI_PARENT_SESSION;
const {{ pi: routerPi, handlers: routerHandlers }} = makePi();
const routerCtx = {{
  sessionManager: {{ getSessionId: () => "sess-router", getCwd: () => "/repo" }},
  model: {{ id: "routed-model", provider: "router" }},
}};
const routerTurns = [
  ["anthropic", "anthropic-ratelimit-unified-primary", 31],
  ["openai-codex", "x-codex-primary", 62],
  ["anthropic", "anthropic-ratelimit-unified-primary", 33],
];
rimz(routerPi);
routerHandlers.get("session_start")({{ reason: "launch" }}, routerCtx);
for (const [index, [provider, prefix, used]] of routerTurns.entries()) {{
  routerHandlers.get("before_provider_request")({{ payload: {{}} }}, routerCtx);
  routerHandlers.get("after_provider_response")({{
    headers: {{ [`${{prefix}}-used-percent`]: String(used) }},
  }}, routerCtx);
  routerHandlers.get("turn_end")({{
    message: {{ role: "assistant", provider, usage: {{ output: index + 1 }} }},
  }}, routerCtx);
}}
routerHandlers.get("agent_end")({{
  messages: [{{
    role: "assistant",
    provider: "anthropic",
    model: "claude-sonnet-4-6",
    stopReason: "stop",
  }}],
}}, routerCtx);

delete globalThis[Symbol.for("rimz.pi.primary-session")];
delete process.env.RIMZ_PI_PARENT_SESSION;
const {{ pi: unknownPi, handlers: unknownHandlers }} = makePi();
const unknownCtx = {{
  sessionManager: {{ getSessionId: () => "sess-unknown", getCwd: () => "/repo" }},
  model: {{ provider: "" }},
}};
rimz(unknownPi);
unknownHandlers.get("session_start")({{ reason: "launch" }}, unknownCtx);
unknownHandlers.get("after_provider_response")({{
  headers: {{ "x-codex-primary-used-percent": "33" }},
}}, unknownCtx);

delete globalThis[Symbol.for("rimz.pi.primary-session")];
delete process.env.RIMZ_PI_PARENT_SESSION;
const {{ pi: cachePi, handlers: cacheHandlers }} = makePi();
const cacheMessage = (usage) => ({{ type: "message", message: {{ role: "assistant", usage }} }});
let cacheBranch = [
  cacheMessage({{ cacheWrite: 100, cacheWrite1h: 100 }}),
  cacheMessage({{ cacheWrite: 0 }}),
];
const cacheCtx = {{
  sessionManager: {{
    getSessionId: () => "sess-cache",
    getCwd: () => "/repo",
    getBranch: () => cacheBranch,
  }},
}};
rimz(cachePi);
cacheHandlers.get("session_start")({{ reason: "resume" }}, cacheCtx);
for (const usage of [
  {{ output: 1, cacheWrite: 100 }},
  {{ output: 2, cacheWrite: 100, cacheWrite1h: 100 }},
  {{ output: 3, cacheWrite: 100, cacheWrite1h: 50 }},
  {{ output: 4, cacheWrite: 0 }},
]) {{
  cacheHandlers.get("turn_end")({{ message: {{ role: "assistant", usage }} }}, cacheCtx);
}}
cacheBranch = [cacheMessage({{ cacheWrite: 100, cacheWrite1h: 100 }})];
cacheHandlers.get("session_tree")({{}}, cacheCtx);
cacheHandlers.get("session_info_changed")({{ name: "hour-branch" }}, cacheCtx);
cacheBranch = [cacheMessage({{ cacheWrite: 0 }})];
cacheHandlers.get("session_tree")({{}}, cacheCtx);
cacheHandlers.get("session_info_changed")({{ name: "read-only-branch" }}, cacheCtx);

const expectedPayloads = hasNativeSettled ? 56 : 50;
const payloads = await waitForPayloads(process.env.RIMZ_CAPTURE, expectedPayloads);
const rootPayloads = payloads.filter((payload) =>
  payload.session_id === "sess-1" && !payload.hook_event_name.startsWith("subagent_"));
const byEvent = Object.fromEntries(rootPayloads.map((payload) => [payload.hook_event_name, payload]));
const cachePayloads = payloads.filter((payload) => payload.session_id === "sess-cache");
const cacheStart = cachePayloads.find((payload) => payload.hook_event_name === "session_start");
const cacheTurns = cachePayloads.filter((payload) => payload.hook_event_name === "turn_end")
  .sort((a, b) => a.output_tokens - b.output_tokens);
const cacheNames = ["hour-branch", "read-only-branch"].map((name) =>
  cachePayloads.find((payload) => payload.session_name === name));
assert.deepEqual([
  cacheStart?.last_cache_write,
  ...cacheTurns.map((payload) => payload.last_cache_write),
  ...cacheNames.map((payload) => payload?.last_cache_write),
], ["1h", "unsplit", "1h", "5m", "5m", "1h", "1h"],
"newest active-branch cache write must survive read-only calls and branch switches");
if (fastSupported !== null) {{
  const subprocessStart = payloads.find((payload) =>
    payload.session_id === "sess-subprocess" && payload.hook_event_name === "session_start");
  fastResults.push([
    "envelopes", byEvent.session_start.fast, byEvent.before_agent_start.fast, subprocessStart?.fast,
  ]);
  fastExpected.push(["envelopes", fastSupported, false, undefined]);
  assert.deepEqual(fastResults, fastExpected, "fast requests and current-model envelopes");
}}
if (byEvent.tool_call?.tool_call_id !== "ask-call") {{
  throw new Error(`tool_call lost correlation: ${{JSON.stringify(byEvent.tool_call)}}`);
}}
const uiStarts = rootPayloads.filter((payload) => payload.hook_event_name === "ui_prompt_start");
const uiEnds = rootPayloads.filter((payload) => payload.hook_event_name === "ui_prompt_end");
if (uiStarts.length !== 1 || uiEnds.length !== 1 || uiStarts[0].ui_prompt_id !== "ui_prompt:1" ||
    uiStarts[0].ui_prompt_title !== "Allow deploy?" || uiStarts[0].has_ui !== true ||
    uiEnds[0].ui_prompt_id !== "ui_prompt:1") {{
  throw new Error(`idle, rpc, or questionnaire dialogs leaked, or the in-turn dialog lost its key: ${{JSON.stringify({{ uiStarts, uiEnds }})}}`);
}}
const dialogPayloads = payloads.filter((payload) => payload.session_id === "sess-dialog")
  .map((payload) => payload.hook_event_name).sort().join("|");
if (hasNativeSettled && dialogPayloads !== "agent_settled|ui_prompt_start") {{
  throw new Error(`a dialog closed after the settle reopened the turn: ${{dialogPayloads}}`);
}}
if (byEvent.tool_execution_end?.tool_call_id !== "sibling-call") {{
  throw new Error(`tool_execution_end lost correlation: ${{JSON.stringify(byEvent.tool_execution_end)}}`);
}}
const boundary = byEvent[boundaryEvent];
if (!boundary) {{
  throw new Error(`missing boundary ${{boundaryEvent}}: ${{JSON.stringify(payloads.map((p) => p.hook_event_name))}}`);
}}
if (!hasNativeSettled && absentEvent in byEvent) {{
  throw new Error(`unexpected ${{absentEvent}} forwarded for this pi version`);
}}
const childBoundary = payloads.find((payload) => payload.session_id === "sess-child" &&
  payload.hook_event_name === "agent_settled");
if (childBoundary?.stop_reason !== (aborted ? "aborted" : "error")) {{
  throw new Error(`child settled verdict was ${{JSON.stringify(childBoundary)}}`);
}}
if (aborted && !payloads.some((payload) => payload.session_id === "sess-dialog" &&
    payload.hook_event_name === "agent_settled" && payload.stop_reason === "aborted")) {{
  throw new Error("native abort without a retained verdict was lost");
}}
if (hasNativeSettled) {{
  const settled = rootPayloads.filter((payload) => payload.hook_event_name === "agent_settled");
  const next = rootPayloads.find((payload) => payload.hook_event_name === "before_agent_start" && payload.prompt === "again");
  if (settled.length !== 2 || settled.some((payload) => Math.abs(payload.total_cost_usd - 1.55) > 1e-9) ||
      Math.abs((next?.total_cost_usd ?? 0) - 1.55) > 1e-9) {{
    throw new Error(`standalone usage missing or counted twice across settle/next envelope: ${{JSON.stringify({{ settled, next }})}}`);
  }}
}}
if (Math.abs(byEvent.turn_end.total_cost_usd - 0.9) > 1e-9) {{
  throw new Error(`turn_end omitted new usage or recounted hydration: ${{JSON.stringify(byEvent.turn_end)}}`);
}}
if (Math.abs(boundary.total_cost_usd - 1.15) > 1e-9) {{
  throw new Error(`boundary cost was ${{boundary.total_cost_usd}}`);
}}
if (byEvent.turn_end.input_tokens !== 10 || byEvent.turn_end.cache_write_input_tokens !== 2) {{
  throw new Error(`turn_end lost token split: ${{JSON.stringify(byEvent.turn_end)}}`);
}}
if ("input_tokens" in byEvent.session_compact || "cache_write_input_tokens" in byEvent.session_compact) {{
  throw new Error(`session_compact kept pre-compaction token split: ${{JSON.stringify(byEvent.session_compact)}}`);
}}
if ("input_tokens" in boundary || "cache_write_input_tokens" in boundary) {{
  throw new Error(`post-compaction boundary kept stale token split: ${{JSON.stringify(boundary)}}`);
}}
if ("total_cost_usd" in byEvent.session_shutdown) {{
  throw new Error(`shutdown kept cost: ${{JSON.stringify(byEvent.session_shutdown)}}`);
}}
const childStarts = payloads.filter((payload) => payload.hook_event_name === "subagent_started");
const childStops = payloads.filter((payload) => payload.hook_event_name === "subagent_stopped");
if (childStarts.length !== 3 || childStops.length !== 2) {{
  throw new Error(`primary sessions self-reported or a child feed was lost: ${{JSON.stringify({{ childStarts, childStops }})}}`);
}}
for (const child of [...childStarts, ...childStops]) {{
  if (child.subagent_source !== "pi-session" || "model" in child ||
      "total_cost_usd" in child || "total_tokens" in child) {{
    throw new Error(`child payload is not lean: ${{JSON.stringify(child)}}`);
  }}
}}
const inProcessStarts = childStarts.filter((child) => child.subagent_id === "sess-child");
const inProcessLabels = inProcessStarts.map((child) => child.subagent_label).sort().join("|");
const inProcessStop = childStops.find((child) => child.subagent_id === "sess-child");
const expectedChildStopReason = aborted ? "aborted" : "error";
if (inProcessStarts.some((child) => child.session_id !== "sess-2") ||
    inProcessLabels !== "general-purpose#abc123|reviewer: fix the parser" ||
    inProcessStop?.errored !== true ||
    inProcessStop?.stop_reason !== expectedChildStopReason) {{
  throw new Error(`in-process child self-identification was ${{JSON.stringify({{ inProcessStarts, inProcessStop }})}}`);
}}
const subprocessStart = childStarts.find((child) => child.subagent_id === "sess-subprocess");
const subprocessStop = childStops.find((child) => child.subagent_id === "sess-subprocess");
if (subprocessStart?.session_id !== "env-parent" || subprocessStart.subagent_label !== "reviewer" ||
    subprocessStop?.errored !== false || "stop_reason" in subprocessStop) {{
  throw new Error(`subprocess child self-identification was ${{JSON.stringify({{ subprocessStart, subprocessStop }})}}`);
}}
const providerPayloads = payloads.filter((payload) => payload.session_id === "sess-providers");
const providerEvent = (name) => providerPayloads.find((p) => p.hook_event_name === name);
const providerErrors = [];
const expectProvider = (name, payload, provider, used) => {{
  if (payload?.provider !== provider ||
      (used == null ? "rate_limits" in (payload ?? {{}}) :
        payload?.rate_limits?.[0]?.used_percentage !== used)) {{
    providerErrors.push(`${{name}}: ${{JSON.stringify(payload)}}`);
  }}
}};
expectProvider("session start", providerEvent("session_start"), "openai-codex");
const responsePayloads = providerPayloads.filter((p) =>
  p.hook_event_name === "after_provider_response");
expectProvider("Codex response",
  responsePayloads.find((p) => p.rate_limits?.[0]?.used_percentage === 11), "openai-codex", 11);
const virtualSelection = providerPayloads.find((p) =>
  p.hook_event_name === "model_select" && p.model === "virtual-model");
expectProvider("model selection", virtualSelection, "virtual");
expectProvider("later envelope", providerEvent("thinking_level_select"), "virtual");
expectProvider("physical turn", providerPayloads.find((p) =>
  p.hook_event_name === "turn_end" && p.provider === "anthropic"), "anthropic", 22);
expectProvider("Anthropic response before the provider is named", responsePayloads.find((p) =>
  p.provider === "virtual"), "virtual");
expectProvider("assistant verdict", providerEvent(boundaryEvent), "openai-codex");
const emptySelection = providerPayloads.find((p) =>
  p.hook_event_name === "model_select" && p.model !== "virtual-model");
expectProvider("empty selection preserves provider", emptySelection, "openai-codex");
const expectModelProvider = (name, payload, modelProvider) => {{
  if (payload?.model_provider !== modelProvider) {{
    providerErrors.push(`${{name}} model_provider: ${{JSON.stringify(payload)}}`);
  }}
}};
expectModelProvider("provider session start", providerEvent("session_start"), "openai-codex");
expectModelProvider("virtual model selection", virtualSelection, "virtual");
expectModelProvider("empty selection omits model_provider", emptySelection, undefined);
const routerPayloads = payloads.filter((p) => p.session_id === "sess-router");
expectProvider("virtual router session", routerPayloads.find((p) =>
  p.hook_event_name === "session_start"), "router");
for (const payload of routerPayloads) {{
  expectModelProvider(`router ${{payload.hook_event_name}}`, payload, "router");
  if (payload.model !== "routed-model") {{
    providerErrors.push(`router payload overwrote selected model: ${{JSON.stringify(payload)}}`);
  }}
  for (const window of payload.rate_limits ?? []) {{
    const turn = routerTurns.find(([, , used]) => used === window.used_percentage);
    if (!turn || payload.provider !== turn[0]) {{
      providerErrors.push(`router window under the wrong provider: ${{JSON.stringify(payload)}}`);
    }}
  }}
}}
for (const [index, [provider, , used]] of routerTurns.entries()) {{
  expectProvider(`router turn ${{index + 1}}`, routerPayloads.find((p) =>
    p.hook_event_name === "turn_end" && p.output_tokens === index + 1), provider, used);
  const previousProvider = index === 0 ? "router" : routerTurns[index - 1][0];
  const response = routerPayloads.find((p) => p.hook_event_name === "after_provider_response" &&
    (index === 0 ? p.output_tokens === undefined : p.output_tokens === index));
  expectProvider(`router response ${{index + 1}} awaits a named provider`, response, previousProvider);
}}
const unknownPayloads = payloads.filter((payload) => payload.session_id === "sess-unknown");
if (unknownPayloads.length !== 2 ||
    unknownPayloads.some((p) => "provider" in p || "model_provider" in p || "rate_limits" in p)) {{
  providerErrors.push(`unknown provider: ${{JSON.stringify(unknownPayloads)}}`);
}}
if (providerErrors.length > 0) {{
  throw new Error(`provider wire failures:\n${{providerErrors.join("\n")}}`);
}}
"#,
            serde_json::to_string(&format!("file://{}", wait_helper_path.display())).unwrap(),
            serde_json::to_string(stub_path.to_str().unwrap()).unwrap(),
            serde_json::to_string(capture_path.to_str().unwrap()).unwrap(),
            serde_json::to_string(boundary_event).unwrap(),
            serde_json::to_string(absent_event).unwrap(),
            boundary_event == "agent_end",
            serde_json::to_string(&fast_supported).unwrap(),
            serde_json::to_string(&format!("file://{}", extension_path.display())).unwrap(),
        ),
    )
    .unwrap();

    let output = std::process::Command::new("node")
        .arg(&harness)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "node harness failed for pi {pi_version}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Write the embedded extension into `dir` beside a stand-in for the host
/// package, and return the extension's path. Pi's extension loader aliases the
/// host package so an extension can import runtime values like `VERSION`, and
/// the stand-in's `createCodemodeExtension` records the options it is given.
/// Standalone Node has no such alias, so stand up the minimal module the bare
/// import resolves to.
#[cfg(unix)]
fn stage_extension(dir: &std::path::Path, pi_version: &str) -> std::path::PathBuf {
    const EXTENSION_SOURCE: &str = include_str!("../../../src/agents/adapters/pi/extension.ts");

    let extension_path = dir.join("rimz.mjs");
    std::fs::write(&extension_path, EXTENSION_SOURCE).unwrap();
    let pkg_dir = dir.join("node_modules/@earendil-works/pi-coding-agent");
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(
        pkg_dir.join("package.json"),
        r#"{"name":"@earendil-works/pi-coding-agent","version":"0.0.0","type":"module","exports":"./index.js"}"#,
    )
    .unwrap();
    std::fs::write(
        pkg_dir.join("index.js"),
        format!(
            "export const VERSION = {};\n{}",
            serde_json::to_string(pi_version).unwrap(),
            "export const createCodemodeExtension = (options) => (pi) => {\n  \
             (globalThis.codemodeCalls ??= []).push(options);\n  \
             pi.registerTool({ name: \"codemode\" });\n};\n",
        ),
    )
    .unwrap();
    extension_path
}

/// Every session, inside a `rimz` run or not, awaits a feed on each
/// `tool_result` and steers the reply's `context` in as a custom message; an
/// empty or unparseable reply steers nothing.
#[test]
#[cfg(unix)]
fn extension_steers_deadline_context_from_the_tool_result_feed() {
    use std::os::unix::fs::PermissionsExt as _;

    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension_path = stage_extension(dir.path(), "1.6.1");
    let capture_path = dir.path().join("capture.jsonl");
    let stub_path = dir.path().join("rimz-reply");
    std::fs::write(
        &stub_path,
        "#!/bin/sh\npayload=$(cat)\nprintf '%s\\n' \"$payload\" >> \"$RIMZ_CAPTURE\"\nprintf '%s' \"$RIMZ_STUB_REPLY\"\n",
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&stub_path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&stub_path, permissions).unwrap();

    let harness = dir.path().join("harness.mjs");
    std::fs::write(
        &harness,
        format!(
            r#"
import fs from "node:fs/promises";
import assert from "node:assert/strict";

process.env.RIMZ_BIN = {};
process.env.RIMZ_CAPTURE = {};
delete process.env.RIMZ_RUN_ID;
const {{ default: rimz }} = await import({});
const handlers = new Map();
const steered = [];
rimz({{
  on: (event, handler) => handlers.set(event, handler),
  events: {{ on: () => () => {{}} }},
  getThinkingLevel: () => "medium",
  sendMessage: (message, options) => steered.push([message, options]),
}});
const ctx = {{
  sessionManager: {{
    getSessionId: () => "sess-1",
    getCwd: () => "/repo",
    getBranch: () => [],
  }},
  getContextUsage: () => undefined,
}};
const result = (id) => handlers.get("tool_result")({{
  toolCallId: id, toolName: "bash", input: {{}}, content: [], isError: false,
}}, ctx);
const reminder = "<system_reminder>\nYour context is getting high.\n</system_reminder>";
process.env.RIMZ_STUB_REPLY = JSON.stringify({{ context: reminder }});
assert.equal(await result("outside-run"), undefined);
const rung = "2m left. Wrap up now.";
process.env.RIMZ_STUB_REPLY = JSON.stringify({{ context: rung }});
process.env.RIMZ_RUN_ID = "run-1";
assert.equal(await result("rung-call"), undefined);
process.env.RIMZ_STUB_REPLY = "";
assert.equal(await result("silent-call"), undefined);
process.env.RIMZ_STUB_REPLY = "not json";
assert.equal(await result("garbled-call"), undefined);
assert.deepEqual(steered, [
  [{{ customType: "rimz-context", content: reminder, display: true }}, {{ deliverAs: "steer" }}],
  [{{ customType: "rimz-context", content: rung, display: true }}, {{ deliverAs: "steer" }}],
]);
const fed = (await fs.readFile(process.env.RIMZ_CAPTURE, "utf8")).trim().split("\n")
  .map((line) => JSON.parse(line));
assert.deepEqual(fed.map((payload) => [payload.hook_event_name, payload.tool_call_id]), [
  ["tool_result", "outside-run"], ["tool_result", "rung-call"], ["tool_result", "silent-call"],
  ["tool_result", "garbled-call"],
]);
"#,
            serde_json::to_string(stub_path.to_str().unwrap()).unwrap(),
            serde_json::to_string(capture_path.to_str().unwrap()).unwrap(),
            serde_json::to_string(&format!("file://{}", extension_path.display())).unwrap(),
        ),
    )
    .unwrap();
    let output = std::process::Command::new("node")
        .arg(&harness)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "node harness failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The extension registers RimZ's server only when the launch env carries a selection and its
/// exposure fields, with a 600-second timeout past `join`'s longest wait, running
/// `rimz mcp serve --launch-env` with the selection and cwd, each `$` escaped, in the
/// registration's own env and the exposure fields as RimZ computed them, and asks for codemode
/// `only` only when told to. It claims every launch variable off `process.env`, so a reload keeps
/// them and a process the agent starts never inherits them. A registration Pi refuses, or a Pi
/// with no `registerMcpServer`, loses only the server: every hook still loads.
#[test]
#[cfg(unix)]
fn extension_registers_the_rimz_server_from_the_launch_env() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension_path = stage_extension(dir.path(), "1.6.1");
    let harness = dir.path().join("harness.mjs");
    std::fs::write(
        &harness,
        format!(
            r#"
import assert from "node:assert/strict";

const keys = ["RIMZ_MCP_SERVE", "RIMZ_MCP_CWD", "RIMZ_PI_MCP_EXPOSURE", "RIMZ_PI_CODEMODE_ONLY"];
const launched = Object.fromEntries(keys.map((key) => [key, process.env[key]]));
const {{ default: rimz }} = await import({});
const load = (registerMcpServer) => {{
  const handlers = new Map();
  const registered = [];
  const tools = [];
  const pi = {{
    on: (event, handler) => handlers.set(event, handler),
    events: {{ on: () => () => {{}} }},
    registerTool: (tool) => tools.push(tool.name),
  }};
  if (registerMcpServer !== undefined) {{
    pi.registerMcpServer = (name, config) => {{
      registerMcpServer(name, config);
      registered.push([name, config]);
    }};
  }}
  rimz(pi);
  return {{ handlers, registered, tools }};
}};
const first = load(() => {{}});
const codemodeCalls = [...(globalThis.codemodeCalls ?? [])];
for (const key of keys) assert.equal(process.env[key], undefined, key);
if (launched.RIMZ_MCP_SERVE && launched.RIMZ_PI_MCP_EXPOSURE) {{
  const env = {{ RIMZ_MCP_SERVE: launched.RIMZ_MCP_SERVE }};
  if (launched.RIMZ_MCP_CWD) env.RIMZ_MCP_CWD = process.env.EXPECT_CWD ?? launched.RIMZ_MCP_CWD;
  const config = {{
    command: process.env.RIMZ_BIN,
    args: ["mcp", "serve", "--launch-env"],
    timeout: 600,
    env,
    ...JSON.parse(launched.RIMZ_PI_MCP_EXPOSURE),
  }};
  assert.deepEqual(first.registered, [["rimz", config]]);
  assert.deepEqual(load(() => {{}}).registered, [["rimz", config]]);
}} else {{
  assert.deepEqual(first.registered, []);
}}
const only = launched.RIMZ_PI_CODEMODE_ONLY === "1";
assert.deepEqual(first.tools, only ? ["codemode"] : []);
assert.deepEqual(codemodeCalls, only ? [{{ mode: "only" }}] : []);
const refused = load(() => {{ throw new Error("a configured server is named rimz"); }});
const bare = load(undefined);
for (const loaded of [refused, bare]) {{
  for (const event of ["session_start", "before_agent_start", "tool_call", "tool_result"]) {{
    assert.ok(loaded.handlers.has(event), event);
  }}
}}
"#,
            serde_json::to_string(&format!("file://{}", extension_path.display())).unwrap(),
        ),
    )
    .unwrap();
    let run = |vars: &[(&str, &str)]| {
        let mut command = std::process::Command::new("node");
        command.arg(&harness).env("RIMZ_BIN", "/opt/rimz/bin/rimz");
        for key in [
            "RIMZ_MCP_SERVE",
            "RIMZ_MCP_CWD",
            "RIMZ_PI_MCP_EXPOSURE",
            "RIMZ_PI_CODEMODE_ONLY",
        ] {
            command.env_remove(key);
        }
        let output = command.envs(vars.iter().copied()).output().unwrap();
        assert!(
            output.status.success(),
            "node harness failed for {vars:?}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let served = [
        ("RIMZ_MCP_SERVE", "rimz-lsp:always,rimz-watch"),
        ("RIMZ_MCP_CWD", "/work/tree"),
        (
            "RIMZ_PI_MCP_EXPOSURE",
            r#"{"exposure":"deferred","toolExposure":{"lsp":"direct"}}"#,
        ),
    ];
    run(&served);
    let mut only = served.to_vec();
    only.push(("RIMZ_PI_CODEMODE_ONLY", "1"));
    run(&only);
    run(&[]);
    // Pi reads each env value as a config template, where `$$` is a literal `$`.
    let mut dollar = served.to_vec();
    dollar[1] = ("RIMZ_MCP_CWD", "/work/$HOME/$$tree");
    dollar.push(("EXPECT_CWD", "/work/$$HOME/$$$$tree"));
    run(&dollar);
    // Every serving Pi launch sets the exposure, so a selection without one is another kind's
    // (a `pi` an Antigravity agent starts) and registers nothing.
    run(&served[..2]);
}

/// A Pi too old for what the launch asks shows a notice in the session naming its version and
/// the upgrade: below 1.0.4 its `--tools` list drops every MCP tool, so the extension registers
/// no server, and a Pi with no `createCodemodeExtension` keeps its own codemode. A Pi that has
/// both shows nothing.
#[test]
#[cfg(unix)]
fn extension_names_the_pi_upgrade_a_launch_needs() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let run = |pi_version: &str, codemode: bool, want: serde_json::Value| {
        let dir = tempfile::tempdir().unwrap();
        let extension_path = stage_extension(dir.path(), pi_version);
        if !codemode {
            std::fs::write(
                dir.path()
                    .join("node_modules/@earendil-works/pi-coding-agent/index.js"),
                format!(
                    "export const VERSION = {};\n",
                    serde_json::to_string(pi_version).unwrap()
                ),
            )
            .unwrap();
        }
        let harness = dir.path().join("harness.mjs");
        std::fs::write(
            &harness,
            format!(
                r#"
import assert from "node:assert/strict";

const {{ default: rimz }} = await import({});
const handlers = new Map();
const registered = [];
rimz({{
  on: (event, handler) => handlers.set(event, handler),
  events: {{ on: () => () => {{}} }},
  registerTool: () => {{}},
  registerMcpServer: (name) => registered.push(name),
}});
const notices = [];
const ctx = {{ ui: {{ notify: (message, type) => notices.push([message, type]) }} }};
await handlers.get("session_start")({{ reason: "startup" }}, ctx);
assert.deepEqual({{ registered, notices }}, {});
"#,
                serde_json::to_string(&format!("file://{}", extension_path.display())).unwrap(),
                want,
            ),
        )
        .unwrap();
        let output = std::process::Command::new("node")
            .arg(&harness)
            .env("RIMZ_BIN", "/bin/true")
            .env("RIMZ_MCP_SERVE", "rimz-lsp")
            .env("RIMZ_PI_MCP_EXPOSURE", "{}")
            .env("RIMZ_PI_CODEMODE_ONLY", "1")
            .env_remove("RIMZ_MCP_CWD")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "node harness failed for Pi {pi_version}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(
        "1.0.3",
        true,
        serde_json::json!({
            "registered": [],
            "notices": [[
                "RimZ cannot serve its MCP tools on Pi 1.0.3: upgrade Pi to 1.0.4 or later",
                "warning",
            ]],
        }),
    );
    run(
        "0.98.0",
        false,
        serde_json::json!({
            "registered": [],
            "notices": [
                ["RimZ cannot serve its MCP tools on Pi 0.98.0: upgrade Pi to 1.0.4 or later", "warning"],
                [
                    "RimZ cannot switch codemode to its only mode on Pi 0.98.0: upgrade Pi to 0.99.0 or later",
                    "warning",
                ],
            ],
        }),
    );
    run(
        "1.0.4",
        true,
        serde_json::json!({"registered": ["rimz"], "notices": []}),
    );
}

#[cfg(unix)]
fn stage_capture_harness(
    dir: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let capture_path = dir.join("capture.jsonl");
    let stub_path = dir.join("rimz-capture");
    std::fs::write(
        &stub_path,
        "#!/bin/sh\npayload=$(cat)\nprintf '%s\\n' \"$payload\" >> \"$RIMZ_CAPTURE\"\n",
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&stub_path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&stub_path, permissions).unwrap();

    let wait_helper_path = dir.join("capture-wait.mjs");
    std::fs::write(
        &wait_helper_path,
        r#"
import fs from "node:fs/promises";

export const readPayloads = async (capturePath) => {
  try {
    const text = await fs.readFile(capturePath, "utf8");
    const lastNewline = text.lastIndexOf("\n");
    if (lastNewline < 0) return [];
    return text
      .slice(0, lastNewline + 1)
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line));
  } catch (error) {
    if (error?.code === "ENOENT") return [];
    throw error;
  }
};

export const waitForPayloads = async (capturePath, expected) => {
  const deadline = Date.now() + 5000;
  let payloads = [];
  while (Date.now() < deadline) {
    payloads = await readPayloads(capturePath);
    if (payloads.length >= expected) break;
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  await new Promise((resolve) => setTimeout(resolve, 200));
  payloads = await readPayloads(capturePath);
  if (payloads.length < expected) {
    throw new Error(
      `expected ${expected} forwarded payloads, got ${payloads.length}: ${JSON.stringify(payloads)}`,
    );
  }
  return payloads;
};
"#,
    )
    .unwrap();

    (stub_path, capture_path, wait_helper_path)
}

#[cfg(unix)]
fn run_lineage_harness(inherited_parent: Option<&str>, scenario: &str) {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        crate::common::skip("node not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let extension_path = stage_extension(dir.path(), "1.9.1");
    let (stub_path, capture_path, wait_helper_path) = stage_capture_harness(dir.path());
    let harness = dir.path().join("harness.mjs");
    std::fs::write(
        &harness,
        format!(
            r#"
import assert from "node:assert/strict";
import {{ waitForPayloads }} from {};

const {{ default: rimz }} = await import({});
const makeInstance = () => {{
  const handlers = new Map();
  rimz({{
    on: (event, handler) => handlers.set(event, handler),
    events: {{ on: () => () => {{}} }},
    registerTool: () => {{}},
    registerMcpServer: () => {{}},
  }});
  return handlers;
}};
const makeCtx = (id) => ({{
  sessionManager: {{ getSessionId: () => id, getCwd: () => "/work/tree" }},
  model: {{ id: "claude-haiku-4-5", provider: "anthropic" }},
}});

{scenario}"#,
            serde_json::to_string(&format!("file://{}", wait_helper_path.display())).unwrap(),
            serde_json::to_string(&format!("file://{}", extension_path.display())).unwrap(),
        ),
    )
    .unwrap();

    let mut command = std::process::Command::new("node");
    command
        .arg(&harness)
        .env("RIMZ_BIN", &stub_path)
        .env("RIMZ_CAPTURE", &capture_path)
        .env_remove("RIMZ_MCP_SERVE")
        .env_remove("RIMZ_PI_MCP_EXPOSURE")
        .env_remove("RIMZ_PI_CODEMODE_ONLY");
    match inherited_parent {
        Some(parent) => command.env("RIMZ_PI_PARENT_SESSION", parent),
        None => command.env_remove("RIMZ_PI_PARENT_SESSION"),
    };
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "node harness failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(unix)]
fn pi_1_9_1_session_switch_fresh_extension_instance_stays_primary() {
    run_lineage_harness(
        None,
        r#"const first = makeInstance();
first.get("session_start")({ reason: "startup" }, makeCtx("sess-1"));
first.get("session_shutdown")({ reason: "new" }, makeCtx("sess-1"));

const second = makeInstance();
second.get("session_start")({ reason: "new" }, makeCtx("sess-2"));
assert.equal(globalThis[Symbol.for("rimz.pi.primary-session")]?.id, "sess-2");
assert.equal(process.env.RIMZ_PI_PARENT_SESSION, "sess-2");

const child = makeInstance();
child.get("session_start")({ reason: "startup" }, makeCtx("child-1"));
child.get("session_shutdown")({ reason: "quit" }, makeCtx("child-1"));
assert.equal(globalThis[Symbol.for("rimz.pi.primary-session")]?.id, "sess-2");
assert.equal(process.env.RIMZ_PI_PARENT_SESSION, "sess-2");

second.get("session_shutdown")({ reason: "quit" }, makeCtx("sess-2"));
assert.equal(globalThis[Symbol.for("rimz.pi.primary-session")], undefined);
assert.equal(process.env.RIMZ_PI_PARENT_SESSION, undefined);

const payloads = await waitForPayloads(process.env.RIMZ_CAPTURE, 8);
assert.equal(
  payloads.length,
  8,
  `unexpected extra feeds after root /new switch: ${JSON.stringify(payloads)}`,
);
assert.equal(
  payloads.some(
    (ev) =>
      (ev.hook_event_name === "subagent_started" || ev.hook_event_name === "subagent_stopped") &&
      ev.subagent_id === "sess-2",
  ),
  false,
  `fresh /new instance must not register as a subagent of the prior session: ${JSON.stringify(payloads)}`,
);
assert.equal(
  payloads.some(
    (ev) =>
      ev.hook_event_name === "subagent_started" &&
      ev.session_id === "sess-2" &&
      ev.subagent_id === "child-1",
  ),
  true,
  `real in-process child must still attach to the replacement primary sess-2: ${JSON.stringify(payloads)}`,
);
assert.equal(
  payloads.some(
    (ev) =>
      ev.hook_event_name === "subagent_stopped" &&
      ev.session_id === "sess-2" &&
      ev.subagent_id === "child-1",
  ),
  true,
  `real in-process child stop must attach to sess-2: ${JSON.stringify(payloads)}`,
);
"#,
    );
}

#[test]
#[cfg(unix)]
fn pi_1_9_1_subprocess_child_shutdown_preserves_inherited_parent_session() {
    run_lineage_harness(
        Some("parent-1"),
        r#"const first = makeInstance();
first.get("session_start")({ reason: "startup" }, makeCtx("child-1"));
assert.equal(globalThis[Symbol.for("rimz.pi.primary-session")]?.id, "child-1");
assert.equal(process.env.RIMZ_PI_PARENT_SESSION, "child-1");
first.get("session_shutdown")({ reason: "quit" }, makeCtx("child-1"));
const globalAfterFirst = globalThis[Symbol.for("rimz.pi.primary-session")];
const envAfterFirst = process.env.RIMZ_PI_PARENT_SESSION;

const second = makeInstance();
second.get("session_start")({ reason: "startup" }, makeCtx("child-2"));
assert.equal(globalThis[Symbol.for("rimz.pi.primary-session")]?.id, "child-2");
assert.equal(process.env.RIMZ_PI_PARENT_SESSION, "child-2");
second.get("session_shutdown")({ reason: "quit" }, makeCtx("child-2"));
const globalAfterSecond = globalThis[Symbol.for("rimz.pi.primary-session")];
const envAfterSecond = process.env.RIMZ_PI_PARENT_SESSION;

const payloads = await waitForPayloads(process.env.RIMZ_CAPTURE, 8);
assert.equal(globalAfterFirst, undefined, "primary global must clear after child-1 shutdown");
assert.equal(
  envAfterFirst,
  "parent-1",
  "inherited RIMZ_PI_PARENT_SESSION must be restored after child-1 shutdown",
);
assert.equal(globalAfterSecond, undefined, "primary global must clear after child-2 shutdown");
assert.equal(
  envAfterSecond,
  "parent-1",
  "inherited RIMZ_PI_PARENT_SESSION must be restored after child-2 shutdown",
);
assert.equal(
  payloads.length,
  8,
  `expected 8 feeds for two sequential subprocess children: ${JSON.stringify(payloads)}`,
);
for (const childId of ["child-1", "child-2"]) {
  for (const eventName of ["subagent_started", "subagent_stopped"]) {
    assert.equal(
      payloads.some(
        (ev) =>
          ev.hook_event_name === eventName &&
          ev.session_id === "parent-1" &&
          ev.subagent_id === childId,
      ),
      true,
      `missing ${eventName} under parent-1 for ${childId}: ${JSON.stringify(payloads)}`,
    );
  }
}
"#,
    );
}

#[test]
#[cfg(unix)]
fn pi_compaction_clears_hydrated_and_live_call_splits() {
    run_lineage_harness(
        None,
        r#"const handlers = makeInstance();
const branch = [
  {
    type: "message",
    message: {
      role: "assistant",
      usage: { input: 500, output: 20, cacheRead: 1000, cacheWrite: 50, cost: { total: 0.4 } },
    },
  },
  { type: "compaction", usage: { cost: { total: 0.1 } } },
];
const ctx = {
  sessionManager: {
    getSessionId: () => "sess-compact-hydrate",
    getCwd: () => "/work/tree",
    getBranch: () => branch,
  },
  model: { id: "claude-haiku-4-5", provider: "anthropic" },
};
handlers.get("session_start")({ reason: "resume" }, ctx);
handlers.get("turn_end")({
  message: {
    role: "assistant",
    usage: { input: 70, output: 5, cacheRead: 30, cacheWrite: 10, cost: { total: 0.05 } },
  },
}, ctx);
handlers.get("session_compact")({
  reason: "manual",
  willRetry: false,
  compactionEntry: { type: "compaction", usage: { cost: { total: 0.02 } } },
}, ctx);
handlers.get("turn_end")({
  message: {
    role: "assistant",
    usage: { input: 25, output: 4, cacheRead: 15, cacheWrite: 0, cost: { total: 0.03 } },
  },
}, ctx);

const payloads = await waitForPayloads(process.env.RIMZ_CAPTURE, 4);
const started = payloads.find((ev) => ev.hook_event_name === "session_start");
const compacted = payloads.find((ev) => ev.hook_event_name === "session_compact");
const turns = payloads.filter((ev) => ev.hook_event_name === "turn_end");
assert.equal(started.input_tokens, undefined, "compaction entry must stop branch hydration from resurrecting a pre-compaction split");
assert.equal(started.cache_read_input_tokens, undefined);
assert.equal(compacted.input_tokens, undefined, "session_compact must drop the pre-compaction split");
assert.equal(compacted.cache_read_input_tokens, undefined);
assert.equal(turns.some((ev) => ev.input_tokens === 70), true);
assert.equal(turns.some((ev) => ev.input_tokens === 25), true);
"#,
    );
}

#[test]
#[cfg(unix)]
fn pi_session_tree_rehydrates_usage_from_new_branch_stopping_at_compaction() {
    run_lineage_harness(
        None,
        r#"const handlers = makeInstance();
let branch = [
  {
    type: "message",
    message: {
      role: "assistant",
      usage: { input: 900, output: 20, cacheRead: 1000, cacheWrite: 50, cost: { total: 0.4 } },
    },
  },
];
const ctx = {
  sessionManager: {
    getSessionId: () => "sess-tree-rewind",
    getCwd: () => "/work/tree",
    getBranch: () => branch,
  },
  model: { id: "claude-haiku-4-5", provider: "anthropic" },
};
handlers.get("session_start")({ reason: "startup" }, ctx);
handlers.get("turn_end")({
  message: {
    role: "assistant",
    usage: { input: 900, output: 20, cacheRead: 1000, cacheWrite: 50, cost: { total: 0.4 } },
  },
}, ctx);

branch = [
  {
    type: "message",
    message: {
      role: "assistant",
      usage: { input: 500, output: 10, cacheRead: 400, cacheWrite: 0 },
    },
  },
  { type: "compaction" },
];
handlers.get("session_tree")({}, ctx);
handlers.get("model_select")({ model: { id: "claude-haiku-4-5", provider: "anthropic" } }, ctx);

branch = [
  {
    type: "message",
    message: {
      role: "assistant",
      usage: { input: 500, output: 10, cacheRead: 400, cacheWrite: 0 },
    },
  },
  { type: "compaction" },
  {
    type: "message",
    message: {
      role: "assistant",
      usage: { input: 120, output: 5, cacheRead: 80, cacheWrite: 10 },
    },
  },
];
handlers.get("session_tree")({}, ctx);
handlers.get("thinking_level_select")({ level: "medium" }, ctx);

const payloads = await waitForPayloads(process.env.RIMZ_CAPTURE, 4);
const afterCompactedTree = payloads.find((ev) => ev.hook_event_name === "model_select");
assert.equal(afterCompactedTree.input_tokens, undefined, "session_tree to compacted branch must drop abandoned branch call");
assert.equal(afterCompactedTree.cache_read_input_tokens, undefined);

const afterPostCompactionTree = payloads.find((ev) => ev.hook_event_name === "thinking_level_select");
assert.equal(afterPostCompactionTree.input_tokens, 120, "session_tree must rehydrate latest post-compaction assistant usage on new branch");
assert.equal(afterPostCompactionTree.cache_read_input_tokens, 80);
assert.equal(afterPostCompactionTree.cache_write_input_tokens, 10);
"#,
    );
}
