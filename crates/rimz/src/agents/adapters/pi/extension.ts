// RimZ Pi extension — _rimz_managed, written by `rimz hooks install pi`.
// Re-install with `rimz hooks install pi`; remove the file (or run
// `rimz hooks uninstall pi`) to unwire. Edits are overwritten on re-install.
//
// Forwards pi's lifecycle events to `rimz hooks feed --source pi` as one JSON
// payload on the child's stdin — fire-and-forget with fresh, fully-piped
// stdio, so pi never blocks on RimZ and the child's output never reaches pi's
// UI. Two handlers await the child and read its stdout. `tool_call`, pi's
// blocking pre-tool gate, reads the decision — `{"block": true, "reason": …}`
// blocks the tool, anything else (including an absent or broken rimz) lets it
// run. `tool_result` reads hook context (a supervised run's deadline rung, the
// smart-compaction reminder) as `{"context": …}` and steers it into the
// model's context. RimZ authors this
// wire; the event mapping it feeds is docs/internals/agents/adapter_pi.md and
// the upstream surface is docs/externals/agent-adapter/pi-reference.md.
// Fast launches also request OpenAI priority serving through
// `before_provider_request`, without spawning a hook child. A launch that
// serves RimZ's MCP server has the extension register it from the launch env.
import { spawn } from "node:child_process";
// A namespace import, so a Pi without `createCodemodeExtension` still loads.
import * as piCodingAgent from "@earendil-works/pi-coding-agent";

const PI_VERSION = piCodingAgent.VERSION;

const RIMZ = process.env.RIMZ_BIN || "rimz";

const versionAtLeast = (version, floor) => {
  const parts = String(version)
    .split(".")
    .slice(0, 3)
    .map((part) => Number.parseInt(part, 10) || 0);
  for (let index = 0; index < floor.length; index += 1) {
    if ((parts[index] ?? 0) > floor[index]) return true;
    if ((parts[index] ?? 0) < floor[index]) return false;
  }
  return true;
};
const hasAgentSettled = versionAtLeast(PI_VERSION, [0, 80, 4]);
const hasBeforeProviderRequest = versionAtLeast(PI_VERSION, [0, 57, 0]);
// `registerMcpServer` arrives in 0.99.0, but until 1.0.4 a `--tools` list drops
// every MCP tool, `mcp__*` included, so RimZ's server would serve nothing.
const servesMcp = versionAtLeast(PI_VERSION, [1, 0, 4]);
// The routes a fast launch requests priority serving on, by provider, each
// with the exact model ids its own evidence covers; the evidence an addition
// needs is in docs/contributing/model-upgrades.md. openai-codex lists the
// Codex catalog's priority ids; openai lists the ids with an OpenAI Fast
// price, so gpt-6-sol, which Codex advertises but OpenAI publishes no Fast
// price for, is on openai-codex alone.
const FAST_ROUTES = new Map([
  ["openai-codex", {
    api: "openai-codex-responses",
    models: new Set([
      "gpt-6.1-sol",
      "gpt-6-astra",
      "gpt-6-sol",
      "gpt-6-luna",
      "gpt-5.6-sol",
      "gpt-5.6-terra",
      "gpt-5.6-luna",
    ]),
  }],
  ["openai", {
    api: "openai-responses",
    models: new Set([
      "gpt-6.1-sol",
      "gpt-6-astra",
      "gpt-6-luna",
      "gpt-5.6-sol",
      "gpt-5.6-terra",
      "gpt-5.6-luna",
      "gpt-5.4",
      "gpt-5.5",
      "gpt-5.3-codex",
    ]),
  }],
]);
const requestsFast = (ctx) => {
  const model = ctx?.model;
  const route = FAST_ROUTES.get(model?.provider);
  return (
    hasBeforeProviderRequest && process.env.RIMZ_LAUNCH_FAST === "1" &&
    route !== undefined && route.api === model.api && route.models.has(model.id)
  );
};
const PARENT_SESSION_ENV = "RIMZ_PI_PARENT_SESSION";
const PRIMARY_SESSION = Symbol.for("rimz.pi.primary-session");
const LAUNCH_REMINDERS_ENV = "RIMZ_LAUNCH_REMINDERS";
const LAUNCH_REMINDERS = Symbol.for("rimz.launch-reminders");

// RimZ launch reminders ride the launch env. The first instance in a process
// claims them off `process.env`, so tool subprocesses and child Pi processes
// never inherit a root's reminders.
const claimLaunchReminders = () => {
  if (!(LAUNCH_REMINDERS in globalThis)) {
    globalThis[LAUNCH_REMINDERS] = process.env[LAUNCH_REMINDERS_ENV] || undefined;
    delete process.env[LAUNCH_REMINDERS_ENV];
  }
  return globalThis[LAUNCH_REMINDERS];
};

// What a launch serves from RimZ's MCP server rides the launch env, as RimZ
// computed it: the selection and cwd `rimz mcp serve --launch-env` reads, the
// registration's exposure fields, and whether codemode runs `only`. The first
// instance in a process claims them off `process.env` like the reminders, so a
// `/reload` registers the same server and a `pi` the agent starts none.
const MCP_SERVE_ENV = "RIMZ_MCP_SERVE";
const MCP_CWD_ENV = "RIMZ_MCP_CWD";
const MCP_EXPOSURE_ENV = "RIMZ_PI_MCP_EXPOSURE";
const CODEMODE_ONLY_ENV = "RIMZ_PI_CODEMODE_ONLY";
const LAUNCH_MCP = Symbol.for("rimz.launch-mcp");

const claimLaunchMcp = () => {
  if (!(LAUNCH_MCP in globalThis)) {
    const env = process.env;
    globalThis[LAUNCH_MCP] = {
      serve: env[MCP_SERVE_ENV] || undefined,
      cwd: env[MCP_CWD_ENV] || undefined,
      exposure: env[MCP_EXPOSURE_ENV] || undefined,
      codemodeOnly: env[CODEMODE_ONLY_ENV] === "1",
    };
    for (const key of [MCP_SERVE_ENV, MCP_CWD_ENV, MCP_EXPOSURE_ENV, CODEMODE_ONLY_ENV]) {
      delete env[key];
    }
  }
  return globalThis[LAUNCH_MCP];
};

// Register RimZ's server, and on a `code-mode on` launch codemode in `only`
// mode, which replaces Pi's own. A throw from the factory would discard every
// hook of this extension, so a registration Pi refuses (a configured server
// named `rimz`, a namespace clash) loses only that registration. A Pi too old
// for what the launch asks gets a notice naming the upgrade instead, which the
// caller shows in the session.
const registerLaunchMcp = (pi, launch) => {
  const notices = [];
  const tooOld = (what, floor) =>
    `RimZ cannot ${what} on Pi ${PI_VERSION}: upgrade Pi to ${floor} or later`;
  // Every serving Pi launch sets the exposure fields, so a selection without them is
  // another kind's, such as a `pi` an Antigravity agent starts.
  const serves = launch.serve && launch.exposure;
  if (serves && !servesMcp) {
    notices.push(tooOld("serve its MCP tools", "1.0.4"));
  } else if (serves) {
    // Pi reads each env value as a config template, where `$$` is a literal `$`.
    const literal = (value) => value.replaceAll("$", () => "$$");
    const env = { [MCP_SERVE_ENV]: literal(launch.serve) };
    if (launch.cwd) env[MCP_CWD_ENV] = literal(launch.cwd);
    try {
      pi.registerMcpServer("rimz", {
        command: RIMZ,
        args: ["mcp", "serve", "--launch-env"],
        // Seconds, past `join`'s longest wait; Pi's own default is 60.
        timeout: 600,
        env,
        ...JSON.parse(launch.exposure),
      });
    } catch {
      // Pi keeps the server it refused for: a user's `rimz` shows in `/mcp`.
    }
  }
  if (launch.codemodeOnly && typeof piCodingAgent.createCodemodeExtension !== "function") {
    notices.push(tooOld("switch codemode to its only mode", "0.99.0"));
  } else if (launch.codemodeOnly) {
    try {
      piCodingAgent.createCodemodeExtension({ mode: "only" })(pi);
    } catch {
      // Pi's own codemode stays.
    }
  }
  return notices;
};

const nowSec = () => Math.floor(Date.now() / 1000);
const roundMaybe = (value) =>
  value == null || !Number.isFinite(Number(value)) ? undefined : Math.round(Number(value));
const numberMaybe = (value) =>
  value == null || !Number.isFinite(Number(value)) ? undefined : Number(value);

const sessionId = (ctx) => ctx?.sessionManager?.getSessionId?.();

const visibleAssistantText = (message) => {
  const content = message?.content;
  if (typeof content === "string") return content.trim() || undefined;
  if (!Array.isArray(content)) return undefined;
  const text = content
    .filter((block) => block?.type === "text" && typeof block?.text === "string")
    .map((block) => block.text.trim())
    .filter(Boolean)
    .join("\n");
  return text || undefined;
};

const headerPairs = (headers) => {
  if (!headers) return [];
  const pairs = [];
  if (typeof headers.forEach === "function") {
    headers.forEach((value, key) => pairs.push([key, value]));
    return pairs;
  }
  if (Array.isArray(headers)) return headers;
  return Object.entries(headers);
};

const headerMap = (headers) => {
  const map = new Map();
  for (const [key, value] of headerPairs(headers)) {
    if (key != null && value != null) map.set(String(key).toLowerCase(), String(value));
  }
  return map;
};

const headerNumber = (headers, name) => numberMaybe(headers.get(name));

const windowFromHeaders = (headers, prefix, defaultMins, capturedAt) => {
  const used = headerNumber(headers, `${prefix}-used-percent`);
  const mins = headerNumber(headers, `${prefix}-window-minutes`) ?? defaultMins;
  const resetAfter = headerNumber(headers, `${prefix}-reset-after-seconds`);
  if (used == null && resetAfter == null) return undefined;
  return {
    used_percentage: used == null ? undefined : Math.round(Math.max(0, Math.min(100, used))),
    duration_mins: mins == null ? undefined : Math.round(mins),
    resets_at: resetAfter == null ? undefined : capturedAt + Math.round(resetAfter),
    observed_at: capturedAt,
  };
};

export default function rimz(pi) {
  const launchReminders = claimLaunchReminders();
  const launchMcpNotices = registerLaunchMcp(pi, claimLaunchMcp());
  const usageBySession = new Map();
  const lastCacheWriteBySession = new Map();
  const costBySession = new Map();
  const standaloneCostBySession = new Map();
  const verdictBySession = new Map();
  const nameBySession = new Map();
  const messagePushBySession = new Map();
  const uiPromptBySession = new Map();
  const openQuestionnaires = new Set();
  let uiPromptSeq = 0;
  let isPrimary = false;
  let childParentId;
  let childStopFed = false;
  let childFedLabel;
  let latestProvider;
  let latestWindows = [];
  let latestWindowsProvider;

  const recordCacheWrite = (id, usage) => {
    const write = numberMaybe(usage?.cacheWrite);
    if (!id || write == null || write <= 0) return;
    const hour = numberMaybe(usage.cacheWrite1h);
    lastCacheWriteBySession.set(id, hour == null ? "unsplit" : hour >= write ? "1h" : "5m");
  };

  const recordUsage = (id, usage) => {
    if (!id || usage == null) return;
    recordCacheWrite(id, usage);
    const gauge = {
      input: roundMaybe(usage.input),
      output: roundMaybe(usage.output),
      cacheRead: roundMaybe(usage.cacheRead),
      cacheWrite: roundMaybe(usage.cacheWrite),
    };
    if (Object.values(gauge).some((value) => value != null)) {
      usageBySession.set(id, gauge);
    }
  };

  const addSessionCost = (id, usage) => {
    const cost = numberMaybe(usage?.cost?.total);
    if (id && cost != null && cost > 0) {
      costBySession.set(id, (costBySession.get(id) ?? 0) + cost);
    }
  };

  const usageFields = (id) => {
    const gauge = usageBySession.get(id);
    if (!gauge) return {};
    return {
      input_tokens: gauge.input,
      output_tokens: gauge.output,
      cache_read_input_tokens: gauge.cacheRead,
      cache_write_input_tokens: gauge.cacheWrite,
    };
  };

  const totalSessionCost = (id) => {
    const cost = costBySession.get(id);
    const standalone = standaloneCostBySession.get(id);
    return cost == null && standalone == null ? undefined : (cost ?? 0) + (standalone ?? 0);
  };

  const refreshSessionCosts = (ctx, hydrate = false) => {
    const id = sessionId(ctx);
    if (!id || (hydrate && costBySession.has(id))) return;
    try {
      const branch = ctx?.sessionManager?.getBranch?.();
      if (!Array.isArray(branch)) return;
      let cost = 0;
      let standaloneCost = 0;
      let lastUsage;
      let name;
      for (const entry of branch) {
        if (!hydrate && entry?.type !== "usage") continue;
        if (entry?.type === "session_info" && typeof entry?.name === "string") {
          name = entry.name;
        }
        if (entry?.type === "compaction") {
          lastUsage = undefined;
        }
        const message = entry?.message;
        if (message?.role === "assistant") {
          lastUsage = message.usage ?? lastUsage;
          recordCacheWrite(id, message.usage);
        }
        const usage =
          entry?.type === "message" && ["assistant", "toolResult"].includes(message?.role)
            ? message?.usage
            : ["compaction", "branch_summary", "usage"].includes(entry?.type)
              ? entry?.usage
              : undefined;
        const entryCost = numberMaybe(usage?.cost?.total);
        if (entryCost != null && entryCost > 0) {
          if (entry?.type === "usage") standaloneCost += entryCost;
          else cost += entryCost;
        }
      }
      if (hydrate && cost + standaloneCost > 0) costBySession.set(id, cost);
      if (standaloneCost > 0 || standaloneCostBySession.has(id)) {
        standaloneCostBySession.set(id, standaloneCost);
      }
      if (lastUsage) recordUsage(id, lastUsage);
      if (name) nameBySession.set(id, name);
    } catch {
      // Older pi releases may not expose getBranch; enrichment stays sparse.
    }
  };

  const updateWindows = (headers) => {
    const map = headerMap(headers);
    const capturedAt = nowSec();
    const codexWindows = [
      windowFromHeaders(map, "x-codex-primary", 300, capturedAt),
      windowFromHeaders(map, "x-codex-secondary", 10080, capturedAt),
    ].filter(Boolean);
    const anthropicWindows = [
      windowFromHeaders(map, "anthropic-ratelimit-unified-primary", 300, capturedAt),
      windowFromHeaders(map, "anthropic-ratelimit-unified-secondary", 10080, capturedAt),
      windowFromHeaders(map, "anthropic-ratelimit-unified-5h", 300, capturedAt),
      windowFromHeaders(map, "anthropic-ratelimit-unified-7d", 10080, capturedAt),
      windowFromHeaders(map, "anthropic-ratelimit-unified-five-hour", 300, capturedAt),
      windowFromHeaders(map, "anthropic-ratelimit-unified-seven-day", 10080, capturedAt),
    ].filter(Boolean);
    const candidates = codexWindows.length > 0 ? codexWindows : anthropicWindows;
    if (candidates.length > 0) {
      latestWindows = candidates;
      latestWindowsProvider = codexWindows.length > 0 ? "openai-codex" : "anthropic";
    }
  };

  const thinkingLevel = () => {
    try {
      return pi.getThinkingLevel?.();
    } catch {
      return undefined; // throwing stub before the runner binds — omit.
    }
  };

  // The common payload envelope. Every field is best-effort: a missing value
  // is omitted (JSON.stringify drops undefined) and the Rust adapter treats
  // absence as "the agent didn't report it". The context gauge rides every
  // event so the sidebar's bar stays current without a transcript read; the
  // counts are rounded because the adapter parses them as integers.
  const envelope = (event, ctx, fields) => {
    const usage = ctx?.getContextUsage?.();
    const id = sessionId(ctx);
    if (id) {
      if (isPrimary && globalThis[PRIMARY_SESSION]?.id !== id) {
        globalThis[PRIMARY_SESSION] = { id };
      }
      if (isPrimary && process.env[PARENT_SESSION_ENV] !== id) {
        process.env[PARENT_SESSION_ENV] = id;
      }
    }
    return {
      hook_event_name: event,
      session_id: id,
      cwd: ctx?.sessionManager?.getCwd?.() ?? ctx?.cwd,
      model: ctx?.model?.id,
      model_provider: text(ctx?.model?.provider),
      fast: ctx?.model == null ? undefined : requestsFast(ctx),
      provider: latestProvider,
      effort: thinkingLevel(),
      session_name: nameBySession.get(id),
      context_pct: usage?.percent == null ? undefined : Math.round(usage.percent),
      context_window: usage?.contextWindow,
      total_tokens: usage?.tokens == null ? undefined : Math.round(usage.tokens),
      total_cost_usd: totalSessionCost(id),
      last_cache_write: lastCacheWriteBySession.get(id),
      ...usageFields(id),
      rate_limits: latestProvider && latestProvider === latestWindowsProvider &&
        latestWindows.length > 0 ? latestWindows : undefined,
      ...fields,
    };
  };

  const spawnRimz = (stdout) => {
    const child = spawn(RIMZ, ["hooks", "feed", "--source", "pi"], {
      env: { ...process.env, RIMZ_AGENT_PID: String(process.pid) },
      stdio: ["pipe", stdout, "ignore"],
    });
    // Both swallowed: a missing rimz binary or a child that exits before the
    // payload lands (EPIPE on stdin) must never surface inside pi.
    child.on("error", () => {});
    child.stdin.on("error", () => {});
    return child;
  };

  const feed = (event, ctx, fields) => {
    try {
      const child = spawnRimz("ignore");
      child.stdin.end(JSON.stringify(envelope(event, ctx, fields)));
    } catch {
      // Enrichment, never correctness: a missing rimz binary must not break pi.
    }
  };

  const feedSubagent = (event, session, cwd, fields) => {
    try {
      const child = spawnRimz("ignore");
      child.stdin.end(
        JSON.stringify({
          hook_event_name: event,
          session_id: session,
          cwd: cwd ?? process.cwd(),
          ...fields,
        }),
      );
    } catch {
      // Enrichment, never correctness: a missing rimz binary must not break pi.
    }
  };

  const text = (value) =>
    typeof value === "string" && value.trim() ? value.trim() : undefined;
  const label = (...candidates) => candidates.map(text).find(Boolean)?.slice(0, 80);

  // pi-subagents before 0.65 ran children as subprocesses carrying
  // PI_SUBAGENT_CHILD_AGENT; later releases name the child session instead.
  const childLabel = (ctx) =>
    label(nameBySession.get(sessionId(ctx)), process.env.PI_SUBAGENT_CHILD_AGENT);
  const feedChildStart = (ctx) => {
    const id = sessionId(ctx);
    if (!childParentId || !id) return;
    childFedLabel = childLabel(ctx);
    feedSubagent("subagent_started", childParentId, ctx?.sessionManager?.getCwd?.() ?? ctx?.cwd, {
      subagent_id: id,
      subagent_label: childFedLabel,
      subagent_source: "pi-session",
    });
  };
  const feedChildStop = (ctx, verdict) => {
    const id = sessionId(ctx);
    if (!childParentId || childStopFed || !id) return;
    childStopFed = true;
    feedSubagent("subagent_stopped", childParentId, ctx?.sessionManager?.getCwd?.() ?? ctx?.cwd, {
      subagent_id: id,
      subagent_label: childLabel(ctx),
      subagent_source: "pi-session",
      errored: verdict?.stop_reason === "error" || verdict?.stop_reason === "aborted" ||
        text(verdict?.error_message) != null,
      stop_reason: text(verdict?.stop_reason),
    });
  };

  const messageSignature = (ctx) => {
    const id = sessionId(ctx);
    const usage = ctx?.getContextUsage?.();
    return JSON.stringify({
      context_pct: roundMaybe(usage?.percent),
      context_window: roundMaybe(usage?.contextWindow),
      total_tokens: roundMaybe(usage?.tokens),
      total_cost_usd: totalSessionCost(id),
    });
  };

  const pushMessageUpdate = (ctx) => {
    const id = sessionId(ctx);
    if (!id) return;
    const signature = messageSignature(ctx);
    const state = messagePushBySession.get(id) ?? {};
    if (signature === state.signature || signature === state.pending?.signature) return;
    const elapsed = Date.now() - (state.pushedAt ?? 0);
    if (elapsed >= 1000) {
      if (state.timer) clearTimeout(state.timer);
      feed("message_update", ctx, {});
      messagePushBySession.set(id, { signature, pushedAt: Date.now() });
      return;
    }
    state.pending = { ctx, signature };
    if (!state.timer) {
      state.timer = setTimeout(() => {
        const latest = messagePushBySession.get(id);
        const pending = latest?.pending;
        if (!pending || pending.signature === latest.signature) return;
        feed("message_update", pending.ctx, {});
        messagePushBySession.set(id, {
          signature: pending.signature,
          pushedAt: Date.now(),
        });
      }, 1000 - elapsed);
    }
    messagePushBySession.set(id, state);
  };

  pi.on("session_start", (ev, ctx) => {
    for (const notice of launchMcpNotices) ctx?.ui?.notify?.(notice, "warning");
    latestProvider = text(ctx?.model?.provider) ?? latestProvider;
    refreshSessionCosts(ctx, true);
    const id = sessionId(ctx);
    const parentId = text(globalThis[PRIMARY_SESSION]?.id) ??
      text(process.env[PARENT_SESSION_ENV]);
    if (!isPrimary && id && parentId && parentId !== id && !childParentId) {
      childParentId = parentId;
      feedChildStart(ctx);
    }
    if (id && (isPrimary || !globalThis[PRIMARY_SESSION] || globalThis[PRIMARY_SESSION]?.id === id)) {
      globalThis[PRIMARY_SESSION] = { id };
      process.env[PARENT_SESSION_ENV] = id;
      isPrimary = true;
    }
    feed("session_start", ctx, { reason: ev?.reason });
  });
  pi.on("before_agent_start", (ev, ctx) => {
    verdictBySession.delete(sessionId(ctx));
    if (childParentId && childStopFed) {
      childStopFed = false;
      feedChildStart(ctx);
    }
    feed("before_agent_start", ctx, { prompt: ev?.prompt });
    // Pi rebuilds the base prompt every turn and chains extension results, so
    // appending here adds to APPEND_SYSTEM.md instead of replacing it. Only the
    // primary session carries them; in-process children stay unreminded.
    if (isPrimary && launchReminders && typeof ev?.systemPrompt === "string") {
      return { systemPrompt: `${ev.systemPrompt}\n\n${launchReminders}` };
    }
  });
  pi.on("agent_end", (ev, ctx) => {
    // The prompt's last assistant message carries the turn verdict and usage.
    const messages = Array.isArray(ev?.messages) ? ev.messages : [];
    const last = messages.filter((m) => m?.role === "assistant").at(-1);
    for (const message of messages) {
      if (message?.role === "assistant") {
        latestProvider = text(message.provider) ?? latestProvider;
      }
    }
    recordUsage(sessionId(ctx), last?.usage);
    const fields = {
      stop_reason: last?.stopReason,
      error_message: last?.errorMessage,
      last_assistant_message: visibleAssistantText(last),
    };
    // Only override the envelope's model/tokens when the message carries
    // them — an explicit undefined would drop the envelope value from the
    // JSON. Keep the selected router model when the assistant reply reports a
    // different physical provider than the active selection.
    const selectedProvider = text(ctx?.model?.provider);
    const messageProvider = text(last?.provider);
    if (
      last?.model &&
      (!ctx?.model?.id ||
        !selectedProvider ||
        !messageProvider ||
        messageProvider === selectedProvider)
    ) {
      fields.model = last.model;
    }
    if (last?.usage?.totalTokens != null) fields.total_tokens = Math.round(last.usage.totalTokens);
    verdictBySession.set(sessionId(ctx), fields);
    if (hasAgentSettled) {
      feed("agent_end", ctx, fields);
    } else {
      // Pi before 0.80.4 has no automatic-work-aware settled event. Preserve
      // its historical agent_end boundary while new releases wait for the
      // native final-idle signal.
      refreshSessionCosts(ctx);
      feed("agent_settled", ctx, fields);
      feedChildStop(ctx, fields);
      verdictBySession.delete(sessionId(ctx));
    }
  });
  pi.on("agent_settled", (ev, ctx) => {
    const id = sessionId(ctx);
    const verdict = verdictBySession.get(id) ?? {};
    if (ev?.aborted === true) verdict.stop_reason = "aborted";
    openQuestionnaires.clear();
    // The settle already ended the wait; a dialog closed after it must not
    // reopen the turn as out-of-turn tool activity.
    uiPromptBySession.delete(id);
    refreshSessionCosts(ctx);
    feed("agent_settled", ctx, verdict);
    feedChildStop(ctx, verdict);
    verdictBySession.delete(id);
  });
  pi.on("turn_end", (ev, ctx) => {
    latestProvider = text(ev?.message?.provider) ?? latestProvider;
    const id = sessionId(ctx);
    const usage = ev?.message?.usage;
    recordUsage(id, usage);
    addSessionCost(id, usage);
    for (const toolResult of Array.isArray(ev?.toolResults) ? ev.toolResults : []) {
      addSessionCost(id, toolResult?.usage);
    }
    refreshSessionCosts(ctx);
    feed("turn_end", ctx, {});
  });
  pi.on("before_provider_request", (ev, ctx) => {
    try {
      if (!requestsFast(ctx)) return;
      const payload = ev?.payload;
      if (payload == null || typeof payload !== "object" || Array.isArray(payload)) return;
      return { ...payload, service_tier: "priority" };
    } catch {
      return undefined;
    }
  });
  pi.on("after_provider_response", (ev, ctx) => {
    updateWindows(ev?.headers);
    feed("after_provider_response", ctx, {});
  });
  pi.on("message_update", (_ev, ctx) => pushMessageUpdate(ctx));
  pi.on("session_tree", (ev, ctx) => {
    const id = sessionId(ctx);
    addSessionCost(id, ev?.summaryEntry?.usage);
    try {
      const branch = ctx?.sessionManager?.getBranch?.();
      if (!Array.isArray(branch)) return;
      let lastUsage;
      for (const entry of branch) {
        if (entry?.type === "compaction") lastUsage = undefined;
        if (entry?.message?.role === "assistant") {
          lastUsage = entry.message.usage ?? lastUsage;
          recordCacheWrite(id, entry.message.usage);
        }
      }
      if (id) {
        usageBySession.delete(id);
        if (lastUsage) recordUsage(id, lastUsage);
      }
    } catch {
      // Older pi releases may not expose getBranch; keep the last observation.
    }
  });
  pi.on("session_info_changed", (ev, ctx) => {
    const id = sessionId(ctx);
    if (id) {
      if (typeof ev?.name === "string" && ev.name.length > 0) nameBySession.set(id, ev.name);
      else nameBySession.delete(id);
    }
    feed("session_info_changed", ctx, {});
    // Subagent extensions name a child after its row already started; carry
    // the new label onto that row.
    if (childParentId && !childStopFed && childLabel(ctx) !== childFedLabel) {
      feedChildStart(ctx);
    }
  });
  pi.on("tool_execution_end", (ev, ctx) => {
    openQuestionnaires.delete(ev?.toolCallId);
    feed("tool_execution_end", ctx, {
      tool_call_id: ev?.toolCallId,
      tool_name: ev?.toolName,
      is_error: ev?.isError === true,
      tool_details: ev?.toolName === "ask_user_question" ? ev?.result?.details : undefined,
    });
  });
  // Pi 0.84.4+ brackets every ctx.ui dialog. Only a dialog inside a run is an
  // attention wait: an idle slash-command dialog is answered by the user who
  // just typed it, and a wait opened outside a turn would have no boundary to
  // close it. The questionnaire's own dialog is already the tool_call ask.
  pi.on("ui_prompt_start", (ev, ctx) => {
    try {
      const id = sessionId(ctx);
      if (!id || ctx?.hasUI !== true || ctx?.mode === "rpc" || ctx?.isIdle?.() === true) return;
      if (openQuestionnaires.size > 0) return;
      uiPromptSeq += 1;
      const key = `ui_prompt:${uiPromptSeq}`;
      uiPromptBySession.set(id, key);
      feed("ui_prompt_start", ctx, {
        ui_prompt_id: key,
        ui_prompt_kind: ev?.kind,
        ui_prompt_title: text(ev?.title),
        has_ui: true,
      });
    } catch {
      // A prompt that outlives its runner has no row left to mark waiting.
    }
  });
  pi.on("ui_prompt_end", (_ev, ctx) => {
    try {
      const id = sessionId(ctx);
      const key = uiPromptBySession.get(id);
      if (!key) return;
      uiPromptBySession.delete(id);
      feed("ui_prompt_end", ctx, { ui_prompt_id: key });
    } catch {
      // See ui_prompt_start.
    }
  });
  pi.on("model_select", (ev, ctx) => {
    const selectedProvider = text(ev?.model?.provider);
    latestProvider = selectedProvider ?? latestProvider;
    feed("model_select", ctx, {
      model: ev?.model?.id,
      model_provider: selectedProvider,
    });
  });
  pi.on("thinking_level_select", (ev, ctx) =>
    feed("thinking_level_select", ctx, { effort: ev?.level }),
  );
  pi.on("session_before_compact", (ev, ctx) =>
    feed("session_before_compact", ctx, {
      compaction_reason: ev?.reason,
      compaction_will_retry: ev?.willRetry,
    }),
  );
  pi.on("session_compact", (ev, ctx) => {
    const id = sessionId(ctx);
    usageBySession.delete(id);
    addSessionCost(id, ev?.compactionEntry?.usage);
    feed("session_compact", ctx, {
      compaction_reason: ev?.reason,
      compaction_will_retry: ev?.willRetry,
    });
  });
  pi.on("session_compact_failed", (ev, ctx) =>
    feed("session_compact_failed", ctx, {
      compaction_reason: ev?.reason,
      compaction_will_retry: ev?.willRetry,
    }),
  );
  pi.on("session_shutdown", (ev, ctx) => {
    // A /reload tears down and re-registers the SAME session id. The feeds are
    // fire-and-forget, so an end signal racing the re-register could hide the
    // fresh row. Skip the end signal — the reloaded
    // extension's session_start re-registers in place. quit/new/resume/fork
    // genuinely end this session.
    if (ev?.reason === "reload") return;
    feedChildStop(ctx, verdictBySession.get(sessionId(ctx)) ?? {});
    const id = sessionId(ctx);
    usageBySession.delete(id);
    lastCacheWriteBySession.delete(id);
    costBySession.delete(id);
    standaloneCostBySession.delete(id);
    verdictBySession.delete(id);
    nameBySession.delete(id);
    uiPromptBySession.delete(id);
    openQuestionnaires.clear();
    const messagePush = messagePushBySession.get(id);
    if (messagePush?.timer) clearTimeout(messagePush.timer);
    messagePushBySession.delete(id);
    latestWindows = [];
    latestWindowsProvider = undefined;
    feed("session_shutdown", ctx, { reason: ev?.reason });
    if (isPrimary && globalThis[PRIMARY_SESSION]?.id === id) {
      delete globalThis[PRIMARY_SESSION];
    }
    if (isPrimary && process.env[PARENT_SESSION_ENV] === id) {
      if (childParentId) process.env[PARENT_SESSION_ENV] = childParentId;
      else delete process.env[PARENT_SESSION_ENV];
    }
    latestProvider = undefined;
  });

  // An awaited feed: resolves to the child's stdout parsed as JSON, or to
  // undefined on empty or unparseable stdout, a spawn error, or a missing binary.
  const ask = (event, ctx, fields) =>
    new Promise((resolve) => {
      const none = () => resolve(undefined);
      try {
        const child = spawnRimz("pipe");
        let out = "";
        // Decode as a stream, not per-chunk: a multi-byte character in the
        // reply must never split across chunk boundaries.
        child.stdout.setEncoding("utf8");
        child.stdout.on("data", (chunk) => {
          out += chunk;
        });
        child.on("error", none);
        child.on("close", () => {
          try {
            resolve(JSON.parse(out));
          } catch {
            none();
          }
        });
        child.stdin.end(JSON.stringify(envelope(event, ctx, fields)));
      } catch {
        none();
      }
    });

  // The blocking pre-tool gate. Pi awaits this handler, so rimz returns the
  // neutral no-op immediately. The ask_user_question tool is classified as a
  // native question before the rpiv extension opens its UI; every other tool
  // stays neutral. Every non-deny outcome — empty stdout, a parse failure, a
  // spawn error, a missing binary — resolves to "let the tool run".
  pi.on("tool_call", async (ev, ctx) => {
    if (ev?.toolName === "ask_user_question") openQuestionnaires.add(ev?.toolCallId);
    const decision = await ask("tool_call", ctx, {
      tool_call_id: ev?.toolCallId,
      tool_name: ev?.toolName,
      tool_input: ev?.input,
      has_ui: ctx?.hasUI === true,
    });
    if (decision?.block !== true) return undefined;
    return {
      block: true,
      reason: typeof decision.reason === "string" ? decision.reason : undefined,
    };
  });

  // The hook-context carrier (a deadline rung, the smart-compaction reminder),
  // post-tool like other agents' PostToolUse, in every session. A reply's
  // `context` is steered in as a custom message: Pi sends it to the model
  // before its next call and renders it as extension text, never as the user.
  // The tool result stays untouched.
  pi.on("tool_result", async (ev, ctx) => {
    const reply = await ask("tool_result", ctx, {
      tool_call_id: ev?.toolCallId,
      tool_name: ev?.toolName,
    });
    const context = text(reply?.context);
    if (!context) return undefined;
    try {
      pi.sendMessage(
        { customType: "rimz-context", content: context, display: true },
        { deliverAs: "steer" },
      );
    } catch {
      // A failed steer loses this context; the host stop and the kill remain.
    }
    return undefined;
  });
}
