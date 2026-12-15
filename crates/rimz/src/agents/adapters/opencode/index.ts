// _rimz_managed: OpenCode plugin owned by RimZ. Do not edit by hand.
import { spawn } from "node:child_process";
import { accessSync, constants, statSync } from "node:fs";
import { delimiter, resolve } from "node:path";
import type { Context } from "@opencode/plugin/promise/plugin";

type ModelRef = { id: string; providerID: string; variant?: string };
type Gauge = {
  model?: string;
  providerID?: string;
  effort?: string;
  input?: number;
  output?: number;
  cacheRead?: number;
  cacheWrite?: number;
  total?: number;
  contextWindow?: number;
  contextCapacity?: number;
  modelDisplayName?: string;
};
type SessionInfo = { title?: string; version?: string; directory?: string };
type Envelope = Record<string, unknown> & { hook_event_name: string; session_id: string; cwd: string };
type Cleanup = () => Promise<void>;

const activations = new WeakMap<Context, Promise<Cleanup>>();
const LAUNCH_REMINDERS = Symbol.for("rimz.launch-reminders");
const LAUNCH_AUTO_APPROVE = Symbol.for("rimz.launch-auto-approve");
const MCP_TOOL_LOADS = Symbol.for("rimz.mcp-tool-loads");
const DEFAULT_SESSION_TITLE = /^(?:New session|Child session) - /;
// How long a model request waits for the deadline rung of its session's last tool feed.
const RUNG_WAIT_MS = 1500;

function claimLaunchReminders(): string | undefined {
  const claimed = globalThis as Record<symbol, string | undefined>;
  if (!(LAUNCH_REMINDERS in claimed)) {
    claimed[LAUNCH_REMINDERS] = process.env.RIMZ_LAUNCH_REMINDERS || undefined;
    delete process.env.RIMZ_LAUNCH_REMINDERS;
  }
  return claimed[LAUNCH_REMINDERS];
}

function claimLaunchAutoApprove(): boolean {
  const claimed = globalThis as Record<symbol, boolean | undefined>;
  if (!(LAUNCH_AUTO_APPROVE in claimed)) {
    claimed[LAUNCH_AUTO_APPROVE] = process.env.RIMZ_LAUNCH_AUTO_APPROVE === "1";
    delete process.env.RIMZ_LAUNCH_AUTO_APPROVE;
  }
  return claimed[LAUNCH_AUTO_APPROVE] === true;
}

type ToolLoad = "native" | "pinned" | "code";

// How the launch loads each of RimZ's MCP tools whose load differs from its server record's,
// by the tool's own name.
function claimMcpToolLoads(): Record<string, ToolLoad> | undefined {
  const claimed = globalThis as Record<symbol, Record<string, ToolLoad> | undefined>;
  if (!(MCP_TOOL_LOADS in claimed)) {
    try {
      claimed[MCP_TOOL_LOADS] = process.env.RIMZ_LAUNCH_MCP_TOOLS ? JSON.parse(process.env.RIMZ_LAUNCH_MCP_TOOLS) : undefined;
    } catch {
      claimed[MCP_TOOL_LOADS] = undefined;
    }
    delete process.env.RIMZ_LAUNCH_MCP_TOOLS;
  }
  return claimed[MCP_TOOL_LOADS];
}

function executable(): string | undefined {
  const candidates = process.env.RIMZ_BIN
    ? [process.env.RIMZ_BIN]
    : (process.env.PATH || "").split(delimiter).map((dir) => resolve(dir, "rimz"));
  return candidates.find((path) => {
    try {
      accessSync(path, constants.X_OK);
      return statSync(path).isFile();
    } catch {
      return false;
    }
  });
}

function setup(ctx: Context): Promise<Cleanup> | undefined {
  if (!process.env.RIMZ_WORKSPACE_ID) return;
  // The machine-wide service serves every client, but kept the environment of the pane that
  // happened to spawn it.
  if (process.argv.includes("--service")) return;
  const rimz = executable();
  if (!rimz) return;
  const existing = activations.get(ctx);
  if (existing) return existing;
  const activation = activate(ctx, resolve(rimz)).catch((error) => {
    activations.delete(ctx);
    throw error;
  });
  activations.set(ctx, activation);
  return activation;
}

async function activate(ctx: Context, rimz: string): Promise<Cleanup> {
  const reminders = claimLaunchReminders();
  const autoApprove = claimLaunchAutoApprove();
  const toolLoads = claimMcpToolLoads();
  // Request ids stay deduplicated until this activation is disposed.
  const autoReplies = new Set<string>();
  const controller = new AbortController();
  const children = new Map<string, string>();
  const childModels = new Map<string, string>();
  const roots = new Set<string>();
  const sessions = new Map<string, SessionInfo>();
  const agents = new Map<string, string>();
  const gauges = new Map<string, Gauge>();
  const steps = new Map<string, { sessionID: string; model: ModelRef }>();
  const forms = new Map<string, string[]>();
  // Hook context (a supervised run's deadline rung, the smart-compaction reminder): the feed
  // claims it on a tool end, and the newest claimed context rides every later model request of
  // that turn.
  const rungFeeds = new Map<string, Promise<void>>();
  const rungs = new Map<string, string>();
  const retrying = new Set<string>();
  const turnEnds = new Map<string, number>();
  let feeds = Promise.resolve();
  const replies = new Set<Promise<void>>();
  const registrations: Array<{ dispose(): Promise<void> }> = [];
  let disposed = false;
  let catalog: Promise<Map<string, { contextWindow?: number; contextCapacity?: number; modelDisplayName?: string }>> | undefined;

  function base(name: string, sessionID: string, extra: Record<string, unknown> = {}): Envelope {
    const gauge = gauges.get(sessionID);
    const info = sessions.get(sessionID);
    const directory = info?.directory || ctx.location.directory;
    return {
      hook_event_name: name, session_id: sessionID, cwd: directory, worktree_path: directory,
      session_name: info?.title, agent_version: info?.version,
      model: gauge?.model, provider_id: gauge?.providerID, effort: gauge?.effort,
      model_display_name: gauge?.modelDisplayName, context_window: gauge?.contextWindow,
      context_capacity: gauge?.contextCapacity,
      input_tokens: gauge?.input, output_tokens: gauge?.output,
      cache_read_input_tokens: gauge?.cacheRead, cache_write_input_tokens: gauge?.cacheWrite,
      total_tokens: gauge?.total, ...extra,
    };
  }

  // Ingress order is commit order, so each feed waits for the one before it: a reply
  // must never commit ahead of its own ask. Only a feed that asks for its reply reads stdout.
  function send(payload: Envelope, reply = false): Promise<string> {
    const done = feeds.then(() => new Promise<string>((finish) => {
      const child = spawn(rimz, ["hooks", "feed", "--source", "opencode"], {
        cwd: payload.cwd,
        env: { ...process.env, RIMZ_AGENT_PID: String(process.ppid) },
        stdio: ["pipe", reply ? "pipe" : "ignore", "ignore"],
      });
      let stdout = "";
      child.stdout?.setEncoding("utf8").on("data", (chunk: string) => { stdout += chunk; });
      child.on("error", () => finish(""));
      child.on("close", () => finish(stdout));
      child.stdin.on("error", () => {});
      child.stdin.end(JSON.stringify(payload) + "\n");
    }));
    feeds = done.then(() => {}, () => {});
    return done;
  }

  function claimRung(sessionID: string, stdout: string): void {
    try {
      const text = JSON.parse(stdout).additional_context;
      if (typeof text === "string" && text) rungs.set(sessionID, text);
    } catch {
      // A feed with no reply prints nothing.
    }
  }

  function rememberTitle(sessionID: string, title: unknown): boolean {
    if (typeof title !== "string" || DEFAULT_SESSION_TITLE.test(title)) return false;
    const prior = sessions.get(sessionID) || {};
    if (prior.title === title) return false;
    sessions.set(sessionID, { ...prior, title });
    return true;
  }

  async function rememberModel(sessionID: string, model: ModelRef): Promise<void> {
    const prior = gauges.get(sessionID) || {};
    const same = prior.model === model.id && prior.providerID === model.providerID;
    gauges.set(sessionID, {
      ...prior, model: model.id, providerID: model.providerID, effort: model.variant,
      contextWindow: same ? prior.contextWindow : undefined,
      contextCapacity: same ? prior.contextCapacity : undefined,
      modelDisplayName: same ? prior.modelDisplayName : undefined,
    });
    if (!catalog) {
      catalog = ctx.model.list().then((result) => {
        const entries = new Map<string, { contextWindow?: number; contextCapacity?: number; modelDisplayName?: string }>();
        for (const item of result.data) {
          const windows = [item.limit.input, item.limit.context].filter((limit): limit is number => limit !== undefined && limit > 0);
          const contextWindow = windows.length ? Math.min(...windows) : undefined;
          const contextCapacity = item.limit.context !== undefined && item.limit.context > 0 ? item.limit.context : undefined;
          const entry = { contextWindow, contextCapacity, modelDisplayName: item.name };
          entries.set(item.providerID + "/" + item.id, entry);
          entries.set(item.id, entry);
        }
        if (!entries.size) catalog = undefined;
        return entries;
      }).catch(() => {
        catalog = undefined;
        return new Map();
      });
    }
    const entries = await catalog;
    const entry = entries?.get(model.providerID + "/" + model.id) ?? entries?.get(model.id);
    const current = gauges.get(sessionID);
    if (!disposed && current?.model === model.id && current.providerID === model.providerID && entry) {
      gauges.set(sessionID, { ...current, ...entry });
    }
  }

  // Metadata is enrichment: a stalled lookup must not hold a terminal event.
  function refreshSession(sessionID: string): void {
    void ctx.session.get({ sessionID }).then(async (info) => {
      if (disposed || !roots.has(sessionID)) return;
      const changed = rememberTitle(sessionID, info.title);
      if (info.agent) agents.set(sessionID, info.agent);
      if (info.model) await rememberModel(sessionID, info.model);
      if (changed && !disposed && roots.has(sessionID)) void send(base("session_updated", sessionID));
    }).catch(() => {});
  }

  function announceChildModel(sessionID: string): void {
    const parent = children.get(sessionID);
    const model = gauges.get(sessionID)?.model;
    if (!parent || !model || childModels.get(sessionID) === model) return;
    childModels.set(sessionID, model);
    void send(base("SubagentStart", sessionID, { parent_session_id: parent }));
  }

  function clearGaugeUsage(sessionID: string): void {
    const prior = gauges.get(sessionID);
    if (!prior) return;
    gauges.set(sessionID, {
      ...prior,
      input: undefined, output: undefined, cacheRead: undefined, cacheWrite: undefined, total: undefined,
    });
  }

  function retryWaitMs(event: any): number | undefined {
    const at = event.data?.at;
    const created = typeof event.created === "number" ? event.created : Date.now();
    if (typeof at === "number" && Number.isFinite(at)) {
      const delta = Math.round(at - created);
      if (delta > 0) return delta;
    }
    const retryAfter = event.data?.error?.retryAfterMs;
    if (typeof retryAfter === "number" && Number.isFinite(retryAfter) && retryAfter > 0) {
      return Math.round(retryAfter);
    }
    return undefined;
  }

  function clearRetry(sessionID: string, notify = false): void {
    if (!retrying.delete(sessionID)) return;
    if (notify && !children.has(sessionID) && !disposed) {
      void send(base("session_retry_cleared", sessionID));
    }
  }

  function forget(sessionID: string): void {
    roots.delete(sessionID);
    children.delete(sessionID);
    childModels.delete(sessionID);
    sessions.delete(sessionID);
    agents.delete(sessionID);
    gauges.delete(sessionID);
    rungFeeds.delete(sessionID);
    rungs.delete(sessionID);
    retrying.delete(sessionID);
    turnEnds.delete(sessionID);
    for (const [id, step] of steps) if (step.sessionID === sessionID) steps.delete(id);
  }

  async function classifySession(sessionID: string): Promise<void> {
    if (disposed || roots.has(sessionID) || children.has(sessionID)) return;
    try {
      const info = await ctx.session.get({ sessionID });
      if (disposed) return;
      if (info.parentID) children.set(sessionID, info.parentID);
      else roots.add(sessionID);
    } catch {
      // Do not attribute an unknown child to the root when lookup fails.
    }
  }

  function endRoot(sessionID: string, reason: string): Promise<string> {
    const payload = base("session_ended", sessionID, { reason });
    forget(sessionID);
    return send(payload);
  }

  async function onEvent(event: any): Promise<void> {
    if (event.location?.directory && event.location.directory !== ctx.location.directory) return;
    const data = event.data;
    if (event.type === "form.created") {
      const form = data.form;
      if (form.sessionID === "global") return;
      await classifySession(form.sessionID);
      if (disposed || !roots.has(form.sessionID)) return;
      retrying.delete(form.sessionID);
      forms.set(form.id, form.fields.map((field: any) => field.key));
      void send(base("question_ask", form.sessionID, {
        request_id: form.id, title: form.title,
        questions: form.fields.map((field: any) => ({
          question: field.description || field.title || field.key,
          header: field.title || undefined, options: field.options || [],
          multiple: field.type === "multiselect", custom: field.custom === true,
        })),
      }));
      return;
    }
    const sessionID = data?.sessionID;
    if (typeof sessionID !== "string") return;
    if (event.type === "session.created") {
      sessions.set(sessionID, { version: data.version, directory: data.location.directory });
      rememberTitle(sessionID, data.title);
      if (data.agent) agents.set(sessionID, data.agent);
      if (data.parentID) children.set(sessionID, data.parentID);
      else roots.add(sessionID);
      if (data.model) await rememberModel(sessionID, data.model);
      if (disposed) return;
      if (data.parentID) {
        if (data.model) childModels.set(sessionID, data.model.id);
        void send(base("SubagentStart", sessionID, {
          parent_session_id: data.parentID,
          prompt: typeof data.title === "string" ? data.title.replace(/[\u0000-\u001f\u007f]/g, " ").trim() : undefined,
        }));
      } else {
        void send(base("session_created", sessionID));
        refreshSession(sessionID);
      }
      return;
    }
    if (sessionID === "global") return;
    await classifySession(sessionID);
    if (disposed || (!roots.has(sessionID) && !children.has(sessionID))) return;
    if (event.type === "session.step.started") {
      clearRetry(sessionID, true);
      steps.set(data.assistantMessageID, { sessionID, model: data.model });
      agents.set(sessionID, data.agent);
      return;
    }
    if (event.type === "session.step.first-token") {
      clearRetry(sessionID, true);
      return;
    }
    if (event.type === "session.step.ended" || event.type === "session.step.failed") {
      clearRetry(sessionID, true);
      const step = steps.get(data.assistantMessageID);
      steps.delete(data.assistantMessageID);
      const tokens = data.tokens || {};
      const input = tokens.input || 0, output = (tokens.output || 0) + (tokens.reasoning || 0);
      const cacheRead = tokens.cache?.read || 0, cacheWrite = tokens.cache?.write || 0;
      const total = input + output + cacheRead + cacheWrite;
      if (total > 0) gauges.set(sessionID, { ...gauges.get(sessionID), input, output, cacheRead, cacheWrite, total });
      if (step) await rememberModel(sessionID, step.model);
      if (disposed) return;
      announceChildModel(sessionID);
      return;
    }
    if (event.type === "session.model.selected") {
      await rememberModel(sessionID, data.model);
      if (disposed) return;
      announceChildModel(sessionID);
      return;
    }
    if (event.type === "session.agent.selected") {
      agents.set(sessionID, data.agent);
      return;
    }
    if (event.type === "session.deleted") {
      if (children.has(sessionID)) forget(sessionID);
      else void endRoot(sessionID, "deleted");
      return;
    }
    if (event.type === "session.execution.started") {
      if (!children.has(sessionID)) {
        roots.add(sessionID);
        refreshSession(sessionID);
      }
      return;
    }
    if (["session.execution.succeeded", "session.execution.interrupted", "session.execution.failed"].includes(event.type)) {
      const parent = children.get(sessionID);
      const failed = event.type === "session.execution.failed";
      const interrupted = event.type === "session.execution.interrupted";
      if (!parent) roots.add(sessionID);
      rungs.delete(sessionID);
      retrying.delete(sessionID);
      turnEnds.set(sessionID, (turnEnds.get(sessionID) ?? 0) + 1);
      void send(base(parent ? "SubagentStop" : failed ? "session_error" : "session_idle", sessionID, {
        parent_session_id: parent, is_error: failed,
        interrupted: parent && interrupted ? true : undefined,
        error_class: data.error?.type, error_message: data.error?.message,
        plan_proposed: !parent && !failed && agents.get(sessionID) === "plan" ? true : undefined,
      }));
      if (!parent) refreshSession(sessionID);
      return;
    }
    if (event.type === "session.compaction.ended") {
      retrying.delete(sessionID);
      clearGaugeUsage(sessionID);
      if (!children.has(sessionID)) {
        void send(base("session_compacted", sessionID, { is_error: false }));
      }
      return;
    }
    if (event.type === "session.revert.staged" || event.type === "session.revert.committed") {
      clearGaugeUsage(sessionID);
      return;
    }
    if (children.has(sessionID) || sessionID === "global") return;
    switch (event.type) {
      case "session.renamed":
        if (rememberTitle(sessionID, data.title)) void send(base("session_updated", sessionID));
        break;
      case "session.retry.scheduled": {
        retrying.add(sessionID);
        const attempt = typeof data.attempt === "number" && Number.isInteger(data.attempt) && data.attempt > 0
          ? data.attempt : undefined;
        void send(base("session_retry", sessionID, {
          retry_attempt: attempt,
          retry_wait_ms: retryWaitMs(event),
        }));
        break;
      }
      case "session.compaction.started":
        retrying.delete(sessionID);
        void send(base("session_compacting", sessionID));
        break;
      case "session.compaction.failed":
        retrying.delete(sessionID);
        void send(base("session_compacted", sessionID, { is_error: true }));
        break;
      case "permission.asked": {
        retrying.delete(sessionID);
        const feed = send(base("permission_ask", sessionID, {
          request_id: data.id, tool_name: data.action, patterns: data.resources,
          title: data.message || data.action,
        }));
        if (autoApprove) await feed;
        break;
      }
      case "permission.replied":
        void send(base("permission_replied", sessionID, { request_id: data.requestID, reply: data.reply }));
        break;
      case "form.replied": {
        const answers = (forms.get(data.id) || []).map((key) => {
          const value = data.answer[key];
          return value === undefined ? [] : (Array.isArray(value) ? value : [value]).map(String);
        });
        forms.delete(data.id);
        void send(base("question_replied", sessionID, { request_id: data.id, answers }));
        break;
      }
      case "form.cancelled":
        forms.delete(data.id);
        void send(base("question_rejected", sessionID, { request_id: data.id }));
        break;
    }
  }

  async function permissionAsked(event: any): Promise<void> {
    const { sessionID, id } = event.data;
    const first = !autoReplies.has(id);
    autoReplies.add(id);
    try {
      await onEvent(event);
    } catch {
      // A failed feed must not prevent the native permission decision.
    }
    if (!first || disposed) return;
    try {
      await ctx.permission.reply({ sessionID, requestID: id, decision: "once" });
    } catch (error) {
      if (typeof error === "object" && error !== null
        && "_tag" in error && error._tag === "PermissionNotFoundError") return;
      console.error("rimz: OpenCode permission reply failed:", error);
    }
  }

  registrations.push(await ctx.session.hook("prompt", async (input) => {
    await classifySession(input.sessionID);
    if (disposed || !roots.has(input.sessionID)) return;
    retrying.delete(input.sessionID);
    void send(base("chat_message", input.sessionID, { prompt: input.prompt.text }));
    refreshSession(input.sessionID);
  }));
  registrations.push(await ctx.session.hook("context", async (input) => {
    await classifySession(input.sessionID);
    if (disposed) return;
    if (!roots.has(input.sessionID)) return;
    if (reminders) input.system.push({ type: "text", text: reminders });
    const pending = rungFeeds.get(input.sessionID);
    if (pending) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      await Promise.race([pending, new Promise<void>((finish) => { timer = setTimeout(finish, RUNG_WAIT_MS); })]);
      if (timer) clearTimeout(timer);
    }
    const rung = rungs.get(input.sessionID);
    if (rung && !disposed) input.system.push({ type: "text", text: rung });
  }));
  registrations.push(await ctx.tool.hook("execute.after", async (input) => {
    await classifySession(input.sessionID);
    if (disposed) return;
    if (!roots.has(input.sessionID)) return;
    const sessionID = input.sessionID;
    retrying.delete(sessionID);
    const feed = send(base("tool_after", sessionID, { tool_name: input.tool, is_error: input.status === "error", reads_reply: true }), true);
    // A rung that lands after its turn ended belongs to no request.
    const turn = turnEnds.get(sessionID);
    rungFeeds.set(sessionID, feed.then((stdout) => {
      if (turnEnds.get(sessionID) === turn) claimRung(sessionID, stdout);
    }));
  }));
  // OpenCode replays every transform on each tool registry rebuild, in registration order, so
  // this lands only after the MCP producer's: registered last, it won that order on v2.4.2.
  if (toolLoads) registrations.push(await ctx.tool.transform((editor) => {
    for (const tool of editor.list()) {
      if (tool.options?.namespace !== "rimz") continue;
      const load = toolLoads[tool.name];
      if (!load) continue;
      editor.update(tool.id, (draft) => {
        // OpenCode 2.4 reads `codemode.pinned`, and earlier releases the `pinned` it deprecates.
        const pin = load === "pinned" ? { codemode: { pinned: true }, pinned: true } : { codemode: load !== "native" };
        draft.options = { ...draft.options, ...pin };
      });
    }
  }));
  void (async () => {
    try {
      for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
        if (disposed) break;
        try {
          if (autoApprove && event.type === "permission.asked") {
            const done = permissionAsked(event);
            replies.add(done);
            void done.then(() => replies.delete(done));
          } else {
            await onEvent(event);
          }
        } catch {
          // A failed enrichment or handler must not end event delivery.
        }
      }
    } catch {
      // The subscription ends when OpenCode tears down this activation.
    }
  })();

  return async () => {
    if (disposed) return;
    disposed = true;
    activations.delete(ctx);
    controller.abort();
    for (const sessionID of [...roots]) void endRoot(sessionID, "dispose");
    let timer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      Promise.allSettled([feeds, ...replies, ...registrations.map((registration) => registration.dispose())]),
      new Promise<void>((finish) => { timer = setTimeout(finish, 1500); }),
    ]);
    if (timer) clearTimeout(timer);
  };
}

export default { id: "rimz", setup };
