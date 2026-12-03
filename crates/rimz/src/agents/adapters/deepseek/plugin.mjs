// _rimz_managed: DeepSeek plugin owned by RimZ. Do not edit by hand.
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";

const RIMZ = process.env.RIMZ_BIN || "rimz";
const RIMZ_ARGS = ["hooks", "feed", "--source", "deepseek"];
const SEND_TIMEOUT_MS = 10_000;
const DISPOSE_SEND_TIMEOUT_MS = 1_500;
const DISPOSE_DRAIN_TIMEOUT_MS = 3_000;
// @deepseek-ai/cordis FiberState values for shutdown detection.
const FIBER_STATE_DISPOSED = 4;
const FIBER_STATE_UNLOADING = 5;

export const name = "rimz-deepseek";
export const reusable = false;

function nonEmptyString(value) {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

function extractText(value) {
  if (typeof value === "string") return nonEmptyString(value);
  if (!Array.isArray(value)) return undefined;
  const parts = [];
  for (const block of value) {
    if (typeof block === "string") {
      const trimmed = block.trim();
      if (trimmed) parts.push(trimmed);
      continue;
    }
    if (block && typeof block === "object" && block.type === "text") {
      const text = nonEmptyString(block.text);
      if (text) parts.push(text);
    }
  }
  return parts.length > 0 ? parts.join("\n") : undefined;
}

function isSubagentSession(session) {
  return session?.header?.origin === "subagent";
}

function isUserInboxMessage(message) {
  if (!message || typeof message !== "object") return false;
  if (message.role !== undefined && message.role !== "user") return false;
  const sourceKind = nonEmptyString(message?.source?.kind);
  return !sourceKind || sourceKind === "user";
}

function compactionAuto(data) {
  if (typeof data?.turn === "number") return true;
  if (data?.turn === null || nonEmptyString(data?.sourceCommandId) !== undefined) return false;
  return undefined;
}

function isRootUnloading(ctx) {
  const state = ctx?.root?.fiber?.state;
  return state === FIBER_STATE_DISPOSED || state === FIBER_STATE_UNLOADING;
}

function sessionCwd(session) {
  return nonEmptyString(session?.header?.cwd) ?? process.cwd();
}

function normalizeQuestion(raw) {
  if (!raw || typeof raw !== "object") return undefined;
  const question = nonEmptyString(raw.question) ?? nonEmptyString(raw.prompt);
  if (!question) return undefined;
  const options = [];
  if (Array.isArray(raw.options)) {
    for (const option of raw.options) {
      if (typeof option === "string") {
        const label = nonEmptyString(option);
        if (label) options.push({ label });
      } else if (option && typeof option === "object") {
        const label = nonEmptyString(option.label) ?? nonEmptyString(option.title);
        if (label) {
          const description = nonEmptyString(option.description);
          options.push(description ? { label, description } : { label });
        }
      }
    }
  }
  return {
    question,
    ...(nonEmptyString(raw.header) ? { header: nonEmptyString(raw.header) } : {}),
    ...(options.length > 0 ? { options } : {}),
    ...(raw.multiSelect === true ? { multi_select: true } : {}),
  };
}

function classifyQuestionIntent(rawQuestions) {
  if (!Array.isArray(rawQuestions)) return "question";
  for (const question of rawQuestions) {
    const kind = nonEmptyString(question?.intent?.kind);
    if (kind === "plan-review") return "plan_approval";
    if (kind === "approval") return "permission";
  }
  return "question";
}

export function apply(ctx) {
  let sendQueue = Promise.resolve();
  let disposing = false;
  let cachedEngineVersion;
  let askSeq = 0;

  const registeredSessions = new Map();
  const pendingAgents = new Map();
  const inTurn = new Set();
  const pendingTurnStart = new Map();
  const pendingMidTurn = new Map();
  const preTurnClaimed = new Map();
  const lastAssistantTexts = new Map();

  function readEngineVersion() {
    if (cachedEngineVersion !== undefined) return cachedEngineVersion;
    try {
      const version = nonEmptyString(
        ctx.get?.("pluginPackages")?.packageOf?.("@deepseek-ai/dsh", import.meta.url)?.version,
      );
      if (version) {
        cachedEngineVersion = version;
        return version;
      }
    } catch {}
    try {
      const anchor = nonEmptyString(ctx.get?.("profileContext")?.installAnchor);
      if (anchor) {
        const parsed = JSON.parse(readFileSync(anchor, "utf8"));
        const version = nonEmptyString(parsed?.version);
        if (version) {
          cachedEngineVersion = version;
          return version;
        }
      }
    } catch {}
    return undefined;
  }

  function envelope(hookEventName, session, extra = {}) {
    const sessionId = nonEmptyString(session?.id);
    const agentVersion = readEngineVersion();
    return {
      hook_event_name: hookEventName,
      ...(sessionId ? { session_id: sessionId } : {}),
      cwd: sessionCwd(session),
      ...(agentVersion ? { agent_version: agentVersion } : {}),
      ...extra,
    };
  }

  function sendNow(payload) {
    return new Promise((resolve) => {
      let settled = false;
      let child;
      let timeout;
      const finish = () => {
        if (settled) return;
        settled = true;
        if (timeout !== undefined) clearTimeout(timeout);
        resolve();
      };
      try {
        child = spawn(RIMZ, RIMZ_ARGS, {
          cwd: nonEmptyString(payload.cwd) ?? process.cwd(),
          env: {
            ...process.env,
            // This Cordis plugin runs in-process inside the screen-owning
            // dsh-tui / dsh process itself.
            RIMZ_AGENT_PID: String(process.pid),
          },
          stdio: ["pipe", "ignore", "ignore"],
        });
      } catch {
        finish();
        return;
      }
      timeout = setTimeout(() => {
        try {
          child.kill();
        } catch {}
        finish();
      }, disposing ? DISPOSE_SEND_TIMEOUT_MS : SEND_TIMEOUT_MS);
      timeout.unref?.();
      child.unref?.();
      child.once("error", finish);
      child.once("close", finish);
      child.stdin?.on("error", () => {});
      try {
        child.stdin?.end(`${JSON.stringify(payload)}\n`);
      } catch {
        finish();
      }
    });
  }

  function send(payload) {
    // Serialize hook spawns without blocking dsh so registration precedes the
    // first turn and ask opens precede their resolution.
    sendQueue = sendQueue.then(
      () => sendNow(payload),
      () => sendNow(payload),
    );
  }

  function flushPendingTurnStart(sessionId) {
    const pending = pendingTurnStart.get(sessionId);
    if (!pending) return;
    pendingTurnStart.delete(sessionId);
    const prompt = pending.prompts.length > 0 ? pending.prompts.join("\n\n") : undefined;
    send(
      envelope("turn_start", pending.session, {
        ...(pending.turn !== undefined ? { turn: pending.turn } : {}),
        ...(prompt ? { prompt } : {}),
      }),
    );
  }

  function flushPendingMidTurn(sessionId) {
    const pending = pendingMidTurn.get(sessionId);
    if (!pending) return;
    pendingMidTurn.delete(sessionId);
    if (pending.prompts.length === 0) return;
    send(
      envelope("turn_start", pending.session, {
        ...(pending.turn !== undefined ? { turn: pending.turn } : {}),
        prompt: pending.prompts.join("\n\n"),
        state_snapshot: true,
      }),
    );
  }

  function flushPendingPrompts(sessionId) {
    flushPendingTurnStart(sessionId);
    flushPendingMidTurn(sessionId);
  }

  function clearSessionState(sessionId) {
    inTurn.delete(sessionId);
    pendingTurnStart.delete(sessionId);
    pendingMidTurn.delete(sessionId);
    preTurnClaimed.delete(sessionId);
    lastAssistantTexts.delete(sessionId);
  }

  function commitRootAgent(session, source) {
    const sessionId = nonEmptyString(session?.id);
    if (!sessionId || registeredSessions.has(sessionId)) return;
    registeredSessions.set(sessionId, session);
    const normalizedSource = nonEmptyString(source);
    const forked = nonEmptyString(session?.header?.parentSession) !== undefined;
    send(
      envelope("session_start", session, {
        ...(normalizedSource ? { source: normalizedSource } : {}),
        ...(forked ? { forked: true } : {}),
      }),
    );
  }

  function promotePendingAgent(sessionId) {
    const pending = pendingAgents.get(sessionId);
    if (!pending) return;
    pendingAgents.delete(sessionId);
    commitRootAgent(pending.session, pending.source);
  }

  function promoteAllPendingAgents() {
    for (const sessionId of [...pendingAgents.keys()]) {
      promotePendingAgent(sessionId);
    }
  }

  function registerRootAgent(agent, source, allowDefer = false) {
    const session = agent?.session;
    if (!session || isSubagentSession(session)) return;
    const sessionId = nonEmptyString(session.id);
    if (!sessionId || registeredSessions.has(sessionId) || pendingAgents.has(sessionId)) return;
    // Defer non-resume agents created while another root is live so detached
    // /fork copies (created and disposed in ~70 ms with no turn) emit nothing,
    // while /new and /rewind promote on predecessor disposal and active
    // concurrent sessions promote on their first live event.
    if (allowDefer && registeredSessions.size > 0 && nonEmptyString(source) !== "resume") {
      pendingAgents.set(sessionId, { session, source });
      return;
    }
    commitRootAgent(session, source);
  }

  // Register any root agents already live before this plugin activated.
  try {
    const liveAgents = ctx.get?.("agents")?.list?.();
    if (Array.isArray(liveAgents)) {
      for (const agent of liveAgents) registerRootAgent(agent, "startup");
    }
  } catch {}

  ctx.on("agent/created", (payload) => {
    try {
      registerRootAgent(payload?.agent, payload?.source, true);
    } catch {}
  });

  ctx.on("agent/disposed", (payload) => {
    try {
      const session = payload?.agent?.session;
      if (!session || isSubagentSession(session)) return;
      const sessionId = nonEmptyString(session.id);
      if (!sessionId) return;
      if (pendingAgents.delete(sessionId)) {
        clearSessionState(sessionId);
        return;
      }
      flushPendingPrompts(sessionId);
      const wasRegistered = registeredSessions.delete(sessionId);
      clearSessionState(sessionId);
      if (wasRegistered) {
        send(envelope("session_end", session));
        promoteAllPendingAgents();
      }
    } catch {}
  });

  // Drain queued hook deliveries through the same FIFO promise chain on fiber
  // disposal. Emit session_end only when the root Cordis fiber is unloading
  // (e.g. /exit or signal), not during in-process plugin disable or hot reload.
  const flushOnDispose = () => {
    disposing = true;
    try {
      for (const sessionId of [...pendingTurnStart.keys()]) flushPendingTurnStart(sessionId);
      for (const sessionId of [...pendingMidTurn.keys()]) flushPendingMidTurn(sessionId);
      const sessions = [...registeredSessions.values()];
      registeredSessions.clear();
      pendingAgents.clear();
      inTurn.clear();
      pendingTurnStart.clear();
      pendingMidTurn.clear();
      preTurnClaimed.clear();
      lastAssistantTexts.clear();
      if (isRootUnloading(ctx)) {
        for (const session of sessions) {
          send(envelope("session_end", session));
        }
      }
    } catch {}
    let timer;
    return Promise.race([
      sendQueue.finally(() => {
        if (timer !== undefined) clearTimeout(timer);
      }),
      new Promise((resolve) => {
        timer = setTimeout(resolve, DISPOSE_DRAIN_TIMEOUT_MS);
        timer.unref?.();
      }),
    ]);
  };
  if (typeof ctx.effect === "function") {
    ctx.effect(() => flushOnDispose, "rimz-deepseek.session_end");
  } else {
    ctx.on?.("dispose", flushOnDispose);
  }

  ctx.on("agent/inbox/claimed", (payload) => {
    try {
      const session = payload?.agent?.session;
      if (!session || isSubagentSession(session)) return;
      const sessionId = nonEmptyString(session.id);
      if (!sessionId) return;
      const message = payload?.message;
      if (!isUserInboxMessage(message)) return;
      const text = extractText(message?.content);
      if (!text) return;
      promotePendingAgent(sessionId);

      // dsh-agent-loop emits turn/start and claims step 1 synchronously in the
      // same tick; attach step-1 claims onto the pending turn_start microtask.
      const opening = pendingTurnStart.get(sessionId);
      if (opening) {
        opening.prompts.push(text);
        return;
      }
      if (inTurn.has(sessionId)) {
        const turn = typeof payload?.turn === "number" ? payload.turn : undefined;
        let mid = pendingMidTurn.get(sessionId);
        if (!mid) {
          mid = { session, turn, prompts: [] };
          pendingMidTurn.set(sessionId, mid);
          queueMicrotask(() => {
            try {
              flushPendingMidTurn(sessionId);
            } catch {}
          });
        }
        mid.prompts.push(text);
        return;
      }
      let carried = preTurnClaimed.get(sessionId);
      if (!carried) {
        carried = [];
        preTurnClaimed.set(sessionId, carried);
      }
      carried.push(text);
    } catch {}
  });

  ctx.on("session/event", (session, event) => {
    try {
      if (!session || isSubagentSession(session)) return;
      const sessionId = nonEmptyString(session.id);
      if (!sessionId || !event || typeof event !== "object") return;
      switch (event.type) {
        case "assistant/message": {
          const text = extractText(event.data?.message?.content);
          if (text) lastAssistantTexts.set(sessionId, text);
          break;
        }
        case "turn/start": {
          promotePendingAgent(sessionId);
          flushPendingPrompts(sessionId);
          inTurn.add(sessionId);
          lastAssistantTexts.delete(sessionId);
          const turn = typeof event.data?.turn === "number" ? event.data.turn : undefined;
          const carried = preTurnClaimed.get(sessionId);
          if (carried) preTurnClaimed.delete(sessionId);
          pendingTurnStart.set(sessionId, {
            session,
            turn,
            prompts: carried ?? [],
          });
          queueMicrotask(() => {
            try {
              flushPendingTurnStart(sessionId);
            } catch {}
          });
          break;
        }
        case "turn/end": {
          promotePendingAgent(sessionId);
          flushPendingPrompts(sessionId);
          inTurn.delete(sessionId);
          const lastAssistantMessage = lastAssistantTexts.get(sessionId);
          lastAssistantTexts.delete(sessionId);
          const turn = typeof event.data?.turn === "number" ? event.data.turn : undefined;
          send(
            envelope("turn_end", session, {
              ...(turn !== undefined ? { turn } : {}),
              ...(event.data?.reason ? { reason: event.data.reason } : {}),
              ...(lastAssistantMessage ? { last_assistant_message: lastAssistantMessage } : {}),
            }),
          );
          break;
        }
        case "compaction/start": {
          promotePendingAgent(sessionId);
          flushPendingPrompts(sessionId);
          const compactionId = nonEmptyString(event.data?.compactionId);
          const auto = compactionAuto(event.data);
          send(
            envelope("compaction_start", session, {
              ...(compactionId ? { compaction_id: compactionId } : {}),
              ...(auto !== undefined ? { auto } : {}),
            }),
          );
          break;
        }
        case "compaction/end": {
          promotePendingAgent(sessionId);
          flushPendingPrompts(sessionId);
          const compactionId = nonEmptyString(event.data?.compactionId);
          const auto = compactionAuto(event.data);
          const error = nonEmptyString(event.data?.error);
          send(
            envelope("compaction_end", session, {
              ...(compactionId ? { compaction_id: compactionId } : {}),
              ...(auto !== undefined ? { auto } : {}),
              failed: error !== undefined,
              ...(error ? { error } : {}),
            }),
          );
          break;
        }
        default:
          break;
      }
    } catch {}
  });

  ctx.on(
    "tools/pre-execute",
    (exec, next) => {
      try {
        const session = exec?.agent?.session;
        if (session && !isSubagentSession(session) && exec?.parent === undefined) {
          const sessionId = nonEmptyString(session.id);
          const toolName = nonEmptyString(exec?.name);
          const callId = nonEmptyString(exec?.callId);
          if (sessionId && toolName) {
            promotePendingAgent(sessionId);
            flushPendingPrompts(sessionId);
            send(
              envelope("tool_start", session, {
                tool_name: toolName,
                ...(callId ? { call_id: callId } : {}),
              }),
            );
          }
        }
      } catch {}
      return next();
    },
    { prepend: true },
  );

  ctx.on(
    "tools/post-execute",
    (exec, result, next) => {
      try {
        const session = exec?.agent?.session;
        if (session && !isSubagentSession(session) && exec?.parent === undefined) {
          const sessionId = nonEmptyString(session.id);
          const toolName = nonEmptyString(exec?.name);
          const callId = nonEmptyString(exec?.callId);
          if (sessionId && toolName) {
            promotePendingAgent(sessionId);
            flushPendingPrompts(sessionId);
            send(
              envelope("tool_end", session, {
                tool_name: toolName,
                ...(callId ? { call_id: callId } : {}),
                is_error: result?.isError === true,
              }),
            );
          }
        }
      } catch {}
      return next();
    },
    { prepend: true },
  );

  ctx.on(
    "approval/request",
    (req, next) => {
      let session;
      let sessionId;
      let toolName;
      let callId;
      try {
        const candidate = req?.agent?.session;
        const candidateId = nonEmptyString(candidate?.id);
        if (candidate && !isSubagentSession(candidate) && candidateId) {
          session = candidate;
          sessionId = candidateId;
          toolName = nonEmptyString(req?.toolName);
          callId = nonEmptyString(req?.callId) ?? nonEmptyString(req?.id) ?? `approval-${++askSeq}`;
          const reason = nonEmptyString(req?.displayReason) ?? nonEmptyString(req?.reason);
          promotePendingAgent(sessionId);
          flushPendingPrompts(sessionId);
          send(
            envelope("approval_request", session, {
              ...(toolName ? { tool_name: toolName } : {}),
              call_id: callId,
              ...(reason ? { reason } : {}),
            }),
          );
        }
      } catch {}
      let resolved = false;
      const emitResolved = () => {
        if (resolved || session === undefined) return;
        resolved = true;
        try {
          flushPendingPrompts(sessionId);
          send(
            envelope("approval_resolved", session, {
              ...(toolName ? { tool_name: toolName } : {}),
              call_id: callId,
            }),
          );
        } catch {}
      };
      let outcome;
      try {
        outcome = next();
      } catch (error) {
        emitResolved();
        throw error;
      }
      if (session !== undefined) {
        try {
          Promise.resolve(outcome).then(emitResolved, emitResolved);
        } catch {
          emitResolved();
        }
      }
      return outcome;
    },
    { prepend: true },
  );

  ctx.on(
    "user-questions/request",
    (req, next) => {
      let session;
      let sessionId;
      let askKind;
      let requestId;
      try {
        const candidate = req?.agent?.session;
        const candidateId = nonEmptyString(candidate?.id);
        if (candidate && !isSubagentSession(candidate) && candidateId) {
          session = candidate;
          sessionId = candidateId;
          const rawQuestions = Array.isArray(req?.questions) ? req.questions : [];
          askKind = classifyQuestionIntent(rawQuestions);
          const questions = rawQuestions.map(normalizeQuestion).filter(Boolean);
          const firstRaw = rawQuestions[0];
          requestId = nonEmptyString(firstRaw?.id) ?? `question-${++askSeq}`;
          const detail =
            questions[0]?.question ??
            nonEmptyString(firstRaw?.detail) ??
            (askKind === "plan_approval" ? "Plan review" : undefined);
          promotePendingAgent(sessionId);
          flushPendingPrompts(sessionId);
          send(
            envelope("user_questions_request", session, {
              ask_kind: askKind,
              request_id: requestId,
              ...(detail ? { detail } : {}),
              ...(questions.length > 0 ? { questions } : {}),
            }),
          );
        }
      } catch {}
      let resolved = false;
      const emitResolved = () => {
        if (resolved || session === undefined) return;
        resolved = true;
        try {
          flushPendingPrompts(sessionId);
          send(
            envelope("user_questions_resolved", session, {
              ask_kind: askKind,
              request_id: requestId,
            }),
          );
        } catch {}
      };
      let outcome;
      try {
        outcome = next();
      } catch (error) {
        emitResolved();
        throw error;
      }
      if (session !== undefined) {
        try {
          Promise.resolve(outcome).then(emitResolved, emitResolved);
        } catch {
          emitResolved();
        }
      }
      return outcome;
    },
    { prepend: true },
  );

  function subagentPayload(hookEventName, info, extra = {}) {
    const childId = nonEmptyString(info?.id);
    const parentSessionId = nonEmptyString(info?.parentSessionId);
    if (!childId || !parentSessionId) return undefined;
    const parentSession =
      ctx.get?.("sessions")?.get?.(parentSessionId) ??
      ctx.get?.("agents")?.get?.(parentSessionId)?.session;
    const agentVersion = readEngineVersion();
    return {
      hook_event_name: hookEventName,
      session_id: parentSessionId,
      child_id: childId,
      parent_session_id: parentSessionId,
      cwd: sessionCwd(parentSession),
      ...(agentVersion ? { agent_version: agentVersion } : {}),
      ...(nonEmptyString(info?.provider) ? { provider: nonEmptyString(info.provider) } : {}),
      ...(nonEmptyString(info?.runId) ? { run_id: nonEmptyString(info.runId) } : {}),
      ...(typeof info?.local === "boolean" ? { local: info.local } : {}),
      ...extra,
    };
  }

  ctx.on("subagent/start", (info) => {
    try {
      const payload = subagentPayload("subagent_start", info);
      if (payload) {
        promotePendingAgent(payload.parent_session_id);
        send(payload);
      }
    } catch {}
  });

  ctx.on("subagent/end", (info) => {
    try {
      const stopReason = nonEmptyString(info?.stopReason);
      const lastAssistantMessage = extractText(info?.lastAssistantMessage);
      const payload = subagentPayload("subagent_end", info, {
        ...(stopReason ? { stop_reason: stopReason } : {}),
        ...(lastAssistantMessage ? { last_assistant_message: lastAssistantMessage } : {}),
      });
      if (payload) send(payload);
    } catch {}
  });
}
