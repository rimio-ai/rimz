# Pi protocol reference

> RimZ's mapping of this surface lives in [adapter_pi.md](../../internals/agents/adapter_pi.md): the lifecycle signals, subagent lineage, context, account, and spend mapping, and the known gaps. The provider-neutral agent model is [model.md](../../internals/agents/model.md), and the account and spend model is [providers.md](../../internals/agents/providers.md).

This page mirrors the upstream surface of Pi (`@earendil-works/pi-coding-agent`) that a RimZ adapter binds to: the in-process extension API with its events, payloads, and blocking returns; the session JSONL; the headless JSON and RPC modes; the auth file; and the CLI and environment. It also records the third-party Pi extensions whose wire RimZ reads. Coverage is depth on what the adapter wires ([`extension.ts`](../../../crates/rimz/src/agents/adapters/pi/extension.ts), [`spend.rs`](../../../crates/rimz/src/agents/adapters/pi/spend.rs), [`account.rs`](../../../crates/rimz/src/agents/adapters/pi/account.rs), [`ask.rs`](../../../crates/rimz/src/agents/adapters/pi/ask.rs)) and breadth as an index for the rest.

**Baseline.** Pi [1.9.1](https://www.npmjs.com/package/@earendil-works/pi-coding-agent/v/1.9.1), tag [`v1.9.1`](https://github.com/earendil-works/pi/tree/v1.9.1) (commit `85d8aa1104042064da11f68c1f77cbd931dbb769`), released 2026-12-10, checked 2026-12-12 against the installed npm package (`CHANGELOG.md`, `docs/`, `dist/`, `examples/`) and live 1.9.1 captures. Where a source file was not re-read at 1.9.1, this page retains its earlier tag [`v1.2.0`](https://github.com/earendil-works/pi/tree/v1.2.0) (commit `06a466935536f8c9bcacb2d5efc0fc021be1bdff`, released 2026-10-12). The [third-party extensions](#third-party-extensions) section pins each package to its own release. Repository paths below are relative to `packages/coding-agent/` unless they name another package. This is an upstream reference, not a claim that RimZ already wires every surface.

## Upstream sources

Each `pi.dev/docs/latest/<page>` renders `packages/coding-agent/docs/<page>.md` from the repository. The site tracks the moving latest release, so a refresh reads the markdown at the release tag or from the installed npm package's `docs/` directory. Exact TypeScript types ship in the npm package under `dist/` (`dist/core/extensions/types.d.ts`, `dist/core/session-manager.d.ts`, `dist/core/agent-session.d.ts`) and in `@earendil-works/pi-ai` (`dist/types.d.ts`).

| Surface | Source |
| --- | --- |
| Extension API: events, payloads, returns, context, locations | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/extensions.md> |
| Sessions: storage, resume flags, tree navigation | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/sessions.md> |
| Session JSONL: header, entry types, message and usage shapes | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/session-format.md> |
| Compaction: manual, threshold, overflow recovery, model overrides | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/compaction.md> |
| Message roles, content blocks, and tool results | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/message-types.md> |
| Settings (`extensions`, `packages`, `sessionDir`, `defaultProjectTrust`) | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/settings.md> |
| Project trust and security model | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md> |
| Providers, subscriptions, and auth (`auth.json`, `/login`, key resolution) | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/providers.md>; <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/subscriptions.md> |
| Interactive usage | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/usage.md> |
| CLI option and command reference | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/cli.md> |
| Environment variables and process markers | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/environment-variables.md> |
| RPC mode, commands, and extension UI sub-protocol | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/rpc.md>; <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/rpc-commands.md>; <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/rpc-extension-ui.md> |
| JSON event-stream mode | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/json.md> |
| Pi packages (`pi install`) | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/packages.md> |
| SDK (`createAgentSession`) | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/sdk.md> |
| Built-in MCP and codemode | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/mcp.md>; <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/codemode.md> |
| Terminal program status and resume | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/terminal-setup.md#program-status> |
| Version-pinned docs and types | installed `@earendil-works/pi-coding-agent` 1.9.1 (`docs/`, `dist/`); `src/` files not re-read at 1.9.1 from <https://github.com/earendil-works/pi/tree/v1.2.0/packages/coding-agent> |
| Changelog | <https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md> |
| Structured questionnaire extension | npm [`@juicesharp/rpiv-ask-user-question` 2.16.0](https://www.npmjs.com/package/@juicesharp/rpiv-ask-user-question/v/2.16.0); [repository](https://github.com/juicesharp/rpiv-mono/tree/main/packages/rpiv-ask-user-question) |
| Subagent extension (nicobailon) | [`pi-subagents` v0.77.0](https://github.com/nicobailon/pi-subagents/tree/v0.77.0) |
| Subagent extension (tintinweb) | npm [`@tintinweb/pi-subagents` 0.26.3](https://www.npmjs.com/package/@tintinweb/pi-subagents/v/0.26.3); [repository](https://github.com/tintinweb/pi-subagents) |

## Extensions

Pi's integration surface is TypeScript extensions loaded in-process through [jiti](https://github.com/unjs/jiti), with no compile step. Pi ships no out-of-process hook protocol and no statusline command. An extension subscribes to events with `pi.on(event, handler)`; a handler that must decide something returns the decision, and a handler that must wait awaits inside itself while Pi holds the turn.

> **Divergence: the decision channel inverts.** Claude Code and Codex run a hook command as their child and read its stdout as the decision. Pi runs the extension inside its own process, so an extension that consults an external program spawns that program as *its* child, reads the child's stdout, and applies the answer through the handler's return value. Blocking is an awaited promise, and there is no installed hook config whose sync or async shape could be checked on disk.

Extensions run with the user's full permissions and can execute arbitrary code ([extensions.md → Extension Locations](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/extensions.md#extension-locations)). Pi does not ask for approval before every tool call ([security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)): built-in tools execute without per-call permission prompts, and global `~/.pi/agent/extensions/` loads without a separate hook-consent allowlist. Pi discovers extensions from these locations:

| Location | Scope |
| --- | --- |
| `~/.pi/agent/extensions/*.ts` and `~/.pi/agent/extensions/*/index.ts` | global |
| `.pi/extensions/*.ts` and `.pi/extensions/*/index.ts` | project-local; loaded only after the project is trusted |
| `settings.json` `extensions: [paths]` and `packages: ["npm:…", "git:…"]` | configured |
| `pi -e <path>` / `--extension <path>` | one run; repeatable |

Extensions in the discovered locations hot-reload with `/reload`, which fires `session_shutdown` and `session_start` with `reason: "reload"`. `--no-extensions` (`-ne`) disables discovery and built-in extensions but still loads explicit `-e` paths, including `builtin:<name>`. Project trust gates `.pi/settings.json` (except the project `sessionDir` setting, which Pi reads while selecting or creating a session before resolving project trust), `.pi/mcp.json`, `.pi/{extensions,skills,prompts,themes}`, `.pi/{SYSTEM,APPEND_SYSTEM}.md`, and `.agents/skills`, storing persistent decisions in `~/.pi/agent/trust.json` (`{"<path>": true|false}`). Beyond that initial `sessionDir` lookup, Pi loads only context files, global extensions, and `-e` extensions before project trust resolves, and only those extensions can answer the `project_trust` event ([security.md → Project Trust](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md#project-trust)). Verified live at 1.9.1: when `defaultProjectTrust` is `"ask"` and a protected project file such as `.pi/settings.json` is present in an untrusted workspace, interactive Pi blocks before `session_start` (firing zero hooks) and renders `Trust project folder?` with five choices (`Trust`, `Trust parent folder (...)`, `Trust (this session only)`, `Do not trust`, `Do not trust (this session only)`), writing `trust.json` before proceeding to `session_start`.

An extension default-exports a sync or async factory that receives `ExtensionAPI`. The package also exports `VERSION`, the running Pi version string, and `CONFIG_DIR_NAME` for building project-local paths. Node built-ins and npm dependencies from an adjacent `package.json` are importable.

| `ExtensionAPI` member | Purpose |
| --- | --- |
| `on(event, handler)` | subscribe to an [event](#extension-events); returns an unsubscribe function |
| `registerTool`, `registerCommand`, `registerShortcut`, `registerFlag` / `getFlag` | add tools, slash commands, key bindings, and CLI flags |
| `registerProvider` | add a model provider |
| `registerVirtualModel`, `unregisterVirtualModel` | register selectable routers; assistant messages record the physical model that answered |
| `registerMessageRenderer`, `registerEntryRenderer`, `registerMarkdownTransformer`, `registerToolRenderer` | TUI rendering for custom messages, entries, and tools, including tools not registered yet |
| `registerMcpServer`, `unregisterMcpServer`, `getMcpServers` | add, remove, or inspect built-in MCP server configurations |
| `sendMessage`, `sendUserMessage` | inject a custom message or a user message (`deliverAs: "steer"` or `"followUp"` while streaming) |
| `appendEntry(customType, data?)` | persist extension state as a `custom` session entry |
| `appendUsage(record)` | persist a standalone `usage` session entry for extension-owned billing (added in 1.8.0) |
| `setSessionName`, `getSessionName`, `setLabel` | session display name and `/tree` labels |
| `exec(command, args, options?)` | run a subprocess with optional `signal` and `timeout` |
| `getActiveTools`, `getAllTools`, `setActiveTools`, `getCommands` | tool and command registry |
| `getSettings()` | a copy of effective merged settings |
| `setModel`, `getThinkingLevel`, `setThinkingLevel` | model and thinking level for the current session |
| `events` | inter-extension event bus |

Every handler except `project_trust` receives `ExtensionContext` (`src/core/extensions/types.ts`, `ExtensionContext`). `project_trust` receives `ProjectTrustContext`, which carries only `cwd`, `mode`, `hasUI`, and a `ui` limited to `select`, `confirm`, `input`, and `notify`.

| `ctx` member | Carries |
| --- | --- |
| `sessionManager` | read-only session state (`ReadonlySessionManager`): `getSessionId()`, `getSessionFile()`, `getSessionDir()`, `getCwd()`, `getHeader()`, `getEntries()`, `getEntry()`, `getBranch()`, `getTree()`, `getLeafId()`, `getLeafEntry()`, `getLabel()`, `buildContextEntries()`, `getSessionName()` |
| `getContextUsage()` | `{ tokens: number \| null, contextWindow: number, percent: number \| null }` or `undefined`; `tokens` and `percent` are `null` right after compaction, before the next response |
| `model`, `modelRegistry` | the active model and the catalog; a model carries `provider`, `id`, `contextWindow`, `maxTokens`, and cost rates |
| `thinkingLevel`, `scopedModels` | the effective thinking level; the models scoped by `--models` or `enabledModels` |
| `ui` | dialogs `select`, `confirm`, `input`, `editor`, `custom`; fire-and-forget `notify`, `setStatus`, `setWidget`, `setTitle`, `setEditorText` |
| `mode`, `hasUI` | run mode and whether dialogs work; see the table below |
| `cwd`, `signal` | working directory; the active turn's abort signal, usually `undefined` outside a turn |
| `isIdle()`, `hasPendingMessages()`, `abort()`, `shutdown()` | control flow; `isIdle()` is false during run startup, a run, automatic retry, compaction retry, or queued continuation |
| `isProjectTrusted()` | effective project trust, including one-run overrides |
| `getSystemPrompt()`, `compact(options?)` | the assembled system prompt; start a compaction without awaiting it |

| Mode | `ctx.mode` | `ctx.hasUI` | Behavior |
| --- | --- | --- | --- |
| Interactive TUI | `"tui"` | `true` | full UI |
| `--mode rpc` | `"rpc"` | `true` | dialogs travel over the RPC extension UI sub-protocol; `custom()` returns `undefined` |
| `--mode json` | `"json"` | `false` | UI methods are no-ops |
| `-p` | `"print"` | `false` | extensions run but cannot prompt |

## Extension events

The lifecycle, condensed from [extension event contracts](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/extensions.md#events-and-concurrency):

```text
launch         ─► project_trust ─► session_start { reason: "startup" } ─► resources_discover
prompt         ─► input ─► before_agent_start { messageType: "user" } ─► agent_start
idle custom    ─► before_agent_start { messageType: "custom" } ─► agent_start
                   ┌─ turn (one LLM call; repeats while tools run) ──────────┐
                   │ turn_start ─► context ─► before_provider_headers        │
                   │   ─► before_provider_request ─► after_provider_response │
                   │   tool_execution_start ─► tool_call (can block)         │
                   │   ─► tool_execution_update* ─► tool_result              │
                   │   ─► tool_execution_end                                 │
                   │ turn_end { message, toolResults }                       │
                   └─────────────────────────────────────────────────────────┘
               ─► agent_end { messages } ─► retry / compaction / follow-up?
               ─► agent_before_settle ─► continuation? ─► agent_settled { aborted }
ctx.ui dialog  ─► ui_prompt_start ─► (user answers) ─► ui_prompt_end
/name          ─► session_info_changed
/compact, auto ─► session_before_compact ─┬► session_compact
                                          └► session_compact_failed
/new, /resume  ─► session_before_switch ─► session_shutdown ─► session_start { reason }
/fork, /clone  ─► session_before_fork ─► session_shutdown ─► session_start { reason: "fork" }
/model, Ctrl+P ─► thinking_level_select (when the level changes or clamps) ─► model_select
exit (Ctrl+C, Ctrl+D, SIGHUP, SIGTERM) ─► session_shutdown { reason: "quit" }
```

A Pi **turn** is one LLM call. `agent_start` and `agent_end` bracket one low-level agent run, and an `agent_end` can still be followed by an automatic retry, a compaction-and-retry, or a queued follow-up. `agent_settled` fires once none of those remains; it exists from Pi 0.80.4 (CHANGELOG 0.80.4), and earlier releases end at `agent_end`. `agent_settled` carries only `{ aborted: boolean }`, with no `turn_id` and no background-parking flag, and fires only after tool execution completes. Pi has no built-in `/btw` side-conversation event and no safety-classifier outage event.

Session identity comes from `ctx.sessionManager`, never from event payloads. `getSessionId()`, `getSessionFile()`, and `getCwd()` describe the current session. Read them again after a session switch. Checked in `dist/core/agent-session-runtime.js` and live captures at 1.9.1: in-process `/new`, `/fork`, `/resume`, and `/import` dispose the outgoing session (`session_shutdown { reason }`) and build a fresh runtime and fresh extension closure inside the same Node process before firing `session_start { reason, previousSessionFile }`. Launching `pi --session <id>` in a new process fires `session_start` with `reason: "startup"` carrying the resumed session id and hydrated context; in-process session switches (`/resume`, `/import`, and RPC `switch_session` via `runtimeHost.switchSession` in `dist/modes/rpc/rpc-mode.js`) send `reason: "resume"`. On interactive `/quit`, Pi calls `process.exit(0)` immediately after `runtimeHost.dispose()` resolves (`dist/modes/interactive/interactive-mode.js`).

### Events the adapter wires

| Event | Fires | Payload fields | Handler return |
| --- | --- | --- | --- |
| `session_start` | launch (including CLI `pi --session <id>`), `/new`, in-process `/resume`, `/import`, or RPC `switch_session`, fork or clone, `/reload` | `reason` (`startup`\|`reload`\|`new`\|`resume`\|`fork`), `previousSessionFile?` (for `new`, `resume`, `fork`) | none |
| `before_agent_start` | user prompt or idle custom-message run starts | `messageType` (`user` or `custom`), `systemPrompt`, `systemPromptOptions`. User: `prompt`, `images?`. Custom: `message` | may inject a message or replace the system prompt |
| `agent_end` | one low-level run ends | `messages`; the last assistant message carries `stopReason`, `errorMessage?`, `usage` | none |
| `agent_settled` | the run fully settles | `aborted` (boolean, added in 1.1.0) | none |
| `turn_end` | each LLM call ends | `turnIndex`, `message` (assistant, with `usage`), `toolResults` (each may carry `usage`), `messageEntryId`, `toolResultEntryIds`, [boundary state](#event-index) | may append boundary entries and request continuation |
| `after_provider_response` | provider HTTP responses received where the provider and transport report them (from 1.6.1, including 4xx/5xx error responses and retry attempts; for successful responses, before the stream body is read; not fired for in-stream SSE errors or WebSocket transports) | `status`, `headers` (`Record<string, string>`) | none |
| `message_update` | each assistant streaming delta | `message`, `assistantMessageEvent` | none |
| `session_info_changed` | `/name` or `pi.setSessionName()` | `name` (`undefined` when cleared) | none |
| `session_tree` | after `/tree` navigation | `newLeafId`, `oldLeafId`, `summaryEntry?` (a `branch_summary` entry, may carry `usage`), `fromExtension?` | none |
| `tool_call` | before a tool executes; **can block** | `toolCallId`, `toolName`, `input` (mutable) | `{ block: true, reason?, terminate? }` blocks; mutating `input` patches the call |
| `tool_execution_end` | a tool finishes | `toolCallId`, `toolName`, `result`, `isError`, `durationMs?` (execution time; absent if the tool did not run), `parentToolCallId?` (nested call) | none |
| `model_select` | `/model`, Ctrl+P cycling, session restore | `model`, `previousModel?`, `source` (`set`\|`cycle`\|`restore`) | none |
| `thinking_level_select` | thinking level changes | `level`, `previousLevel`; levels are `off`\|`minimal`\|`low`\|`medium`\|`high`\|`xhigh`\|`max` (no boolean `thinking_enabled` mode without a level) | none |
| `session_before_compact` | compaction begins, manual or automatic | `preparation`, `branchEntries`, `customInstructions?`, `reason`, `willRetry`, `signal` | may cancel or supply a custom summary |
| `session_compact` | compaction succeeds | `compactionEntry` (may carry `usage`), `fromExtension`, `reason`, `willRetry` (`reason` and `willRetry` date to `0.79.10`, [CHANGELOG.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md)) | none |
| `session_compact_failed` | compaction fails or is aborted | `reason`, `errorMessage?`, `aborted`, `willRetry`, `fromExtension` | none |
| `session_shutdown` | quit (including Ctrl+C, SIGHUP, SIGTERM), `/new`, `/resume`, fork, `/reload` | `reason` (`quit`\|`reload`\|`new`\|`resume`\|`fork`), `targetSessionFile?` | none |

From 1.2.0, `before_agent_start` also fires when idle `pi.sendMessage(..., { triggerTurn: true })` starts a run. Check `messageType === "user"` before reading `prompt` or `images`. Custom-message events carry `message` instead. Both variants accept handler messages and consume pending `deliverAs: "nextTurn"` messages. The union is `BeforeAgentStartEvent` ([event types](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/core/extensions/types.ts)).

| Idle trigger | `input` event | `before_agent_start.messageType` |
| --- | --- | --- |
| User prompt | `source: "interactive"` | `"user"` |
| RPC `prompt` | `source: "rpc"` | `"user"` |
| `pi.sendUserMessage()` | `source: "extension"` | `"user"` |
| `pi.sendMessage(..., { triggerTurn: true })` | none | `"custom"` |

`messageType` identifies the message kind, not its human or extension origin. Use `input.source` for user-message origin. The events have no shared correlation id, and queued inputs do not each start a run. An `input` handler returning `handled` stops that input before run setup, so it promises neither `before_agent_start` nor `agent_settled` ([prompt dispatch](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/core/agent-session.ts)).

The custom variant's `message` is `CustomMessage`: `role: "custom"`, `customType`, `content`, `display`, optional `details`, and a millisecond `timestamp`. `content` is text or an array of text/image blocks ([message type](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/core/messages.ts)). Both variants expose mutable `systemPromptOptions` for prompt sections, selected tools, and guidelines, plus the rendered `systemPrompt` ([prompt contract](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/docs/extensions.md#events-and-concurrency)).

`sendMessage` with `deliverAs: "nextTurn"` stores a custom message for the next run without starting one. Queued follow-ups, retries, and boundary continuations stay within the active run and do not repeat `before_agent_start`. Settlement follows the run after continuations finish. A setup failure can occur after `before_agent_start` and before settlement handling, so do not assume a guaranteed start/settle pair ([run setup](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/core/agent-session.ts)).

The session counts as busy during `before_agent_start`. During this phase, `pi.sendMessage()` queues into the starting run, and `pi.sendUserMessage()` fails without `deliverAs`. If setup completes, an abort requested during run setup takes effect at `agent_start` and settlement reports `aborted: true` ([run setup](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/core/agent-session.ts)).

Header names in `after_provider_response` arrive lowercase for fetch-based providers because Pi copies `Headers.entries()` verbatim (`packages/ai/src/utils/headers.ts`, `headersToRecord`). Pi itself does not normalize them. From 1.6.1, `after_provider_response` fires for 4xx/5xx error responses and every retry attempt as well as successful responses (verified live on HTTP 400 at 1.9.1), and at 1.9.1 Google adapters (`google-shared.js`, `google-interactions.js` in `@earendil-works/pi-ai`) pass `onResponse` through the event as well. Coverage depends on provider and transport: some providers report empty headers or only some responses, and the event does not fire for errors arriving inside an already started SSE stream or for WebSocket transports, including a WebSocket connection that fails to open ([extensions.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/extensions.md)).

Compaction is a bracket and compacts in place inside the same session file without rotating the session id ([compaction.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/compaction.md)). Auto-compaction triggers when `contextTokens > contextWindow - reserveTokens` (default `reserveTokens` 16384, configurable via `compaction.modelOverrides` and readable via `pi.getSettings()`). `reason` is `manual` (`/compact`), `threshold` (the context threshold), or `overflow` (overflow recovery), and `willRetry` is true when the aborted turn retries after a successful compaction. At 1.9.1 every `session_compact_failed` emit site passes `willRetry: false` (`dist/core/agent-session.js`, `_emitSessionCompactFailed` and its three callers). An unrecoverable overflow can emit failure before `session_before_compact`, so consumers must not require an opening extension event for every failure.

### Extension UI prompt events

`ui_prompt_start` and `ui_prompt_end` exist from Pi 0.84.4 (CHANGELOG 0.84.4, #8355). They are notification-only: Pi wraps `ctx.ui.select`, `confirm`, `input`, `editor`, and `custom` and emits the pair around the wait, delivering each through `queueMicrotask` without awaiting handlers (`src/core/extensions/runner.ts`, `ExtensionRunner.withUIPrompt`).

| Field | Value |
| --- | --- |
| `reason` | always `"ui_prompt"` |
| `kind` | `select`\|`confirm`\|`input`\|`editor`\|`custom` |
| `title?` | the prompt title; absent for `custom` |

Nested or overlapping prompts coalesce into one outer span, so only the outermost prompt emits and `ui_prompt_end` repeats its `kind` and `title`. Neither event reports how the prompt ended (answer, cancel, or timeout). The pair also fires in RPC mode; there `custom()` returns immediately, so its span has no real wait. The events stream only to extensions; the JSON and RPC event streams do not carry them.

### Event index

| Event | Carries or does |
| --- | --- |
| `project_trust` | `cwd`; global and `-e` extensions only; returns `{ trusted: "yes"\|"no"\|"undecided", remember? }`, and the first yes or no wins |
| `resources_discover` | `cwd`, `reason` (`startup`\|`reload`); returns extra `skillPaths`, `promptPaths`, `themePaths` |
| `mcp_servers_change` | `servers`: all extension-registered servers after a registration change; startup registrations are read with `getMcpServers()` on `session_start` |
| `session_before_switch` | `reason` (`new`\|`resume`), `targetSessionFile?`; can cancel |
| `session_before_fork` | `entryId`, `position` (`before`\|`at`); can cancel |
| `session_before_tree` | `preparation`, `signal`; can cancel or customize the branch summary |
| `input` | `text`, `images?`, `source` (`interactive`\|`rpc`\|`extension`), `streamingBehavior?` (`steer`\|`followUp`); returns `continue`, `transform`, or `handled` |
| `agent_start` | no fields |
| `turn_start` | `turnIndex`, `timestamp` |
| `context` | `messages` without system messages; may replace conversation messages before each LLM call, then Pi restores prompt and tools |
| `context_with_system` | full `messages` after `context`; may replace the complete transcript, taking responsibility for prompt and tool declarations |
| `provider_stream_event` | `provider`, `api`, `model`, `data`: parsed provider stream data before normalization |
| `cache_warming_decision` | `warmCost`, `missCost`, `continuationProbability`, `action` (`warm`\|`stop`); may return `{ action? }` (`src/core/cache-warmer.ts`) |
| `agent_before_settle` | boundary state before final settlement; may append entries and request one more provider call |
| `before_provider_headers` | `headers`; mutate in place, `null` deletes a header |
| `before_provider_request` | `payload`; may inspect or replace it. Dates to `0.57.0` ([CHANGELOG.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md)); Pi 1.9.1 runs handlers in order and a returned payload replaces the previous one (`dist/core/extensions/runner.js`) |
| `message_start` / `message_end` | `message`; `message_end` may return a replacement with the same `role` |
| `tool_execution_start` / `tool_execution_update` | `toolCallId`, `toolName`, `args`; the update adds `partialResult` |
| `tool_result` | `toolCallId`, `toolName`, `input`, `content`, `details`, `isError`, `usage?`, `structuredContent?`, `parentToolCallId?`; handlers chain and may patch the result |
| `user_bash` | `command`, `excludeFromContext` (`!!`), `cwd`; may handle the command |

`turn_end` and `agent_before_settle` expose `entries`, `continue`, a context preview, and `outcome` (`completed`\|`aborted`\|`error`). Their return is `{ entries?, continue? }`; drafts can be `custom`, `custom_message`, `context_edit`, or `compaction`. This is a durable context-edit/continuation surface, distinct from a `tool_call` permission decision (`src/core/extensions/types.ts`, `BoundaryState`, `BoundaryResult`).

Custom tools receive `ExtensionToolContext.executeTool()` for nested calls through Pi's tool runner, and may implement `prepareLoadout()` to control tools and prompt sections visible to the model. Tool definitions support `exposure` (`direct`, `model-only`, `codemode`, `deferred`, or `hidden` at 1.9.1; `model-only` tools are declared to the model while active and never callable from `codemode`, used for orchestrators and user-prompting tools), `namespace`, `annotations`, `outputSchema`, and `defaultActive`.

From 1.2.0, `reachesTools(input)` returns `"all"` or a string array of words that may name reachable tools or namespaces. MCP uses this metadata to wait for required servers before execution. Tool namespaces also accept `aliases`, matched by codemode namespace discovery ([tool types](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/core/extensions/types.ts)).

Active tools are model-declared tools, not the full callable set. Nested calls use ids `<parent>/<n>` and carry `parentToolCallId` on call/result/execution events; the parent's tool-result message stores bounded `nestedCalls` instead of separate nested transcript messages. A `tool_result` handler that replaces `content` without replacing `structuredContent` clears the latter (`src/core/extensions/types.ts`; `src/core/extensions/runner.ts`, `emitToolResult`).

### Blocking, dialogs, and errors

`tool_call` blocks tool execution through its return value. Pi awaits each `tool_call` handler in load order with no timeout, and the first `{ block: true }` short-circuits the handlers after it (`src/core/extensions/runner.ts`, `ExtensionRunner.emitToolCall`). An awaiting handler therefore holds the turn open indefinitely. `terminate: true` on a blocked call asks Pi to stop after the current tool batch, and takes effect only when every finalized result in the batch carries `terminate: true`.

In the default parallel tool mode, Pi preflights sibling tool calls from one assistant message sequentially and then executes them concurrently. A blocked or slow `tool_call` therefore delays its siblings, and `ctx.sessionManager` inside `tool_call` may lack sibling results from the same message.

Dialog caps belong to the extension. `select`, `confirm`, and `input` accept a `timeout` option that auto-dismisses with a countdown (on timeout `confirm` resolves `false` and `select` and `input` resolve `undefined`), plus `blockedKind: "permission" | "question" | "auth"` (added in 1.6.1) to drive OSC 7501 blocked status. `ctx.ui.custom` accepts a `blocked` option for inline widgets (1.5.0) and overlays (1.5.1).

Ordinary notification-handler errors are logged and the agent continues. `tool_call` exceptions block the tool. `user_bash` exceptions or invalid defined returns stop dispatch and local execution; return `undefined` to continue, or exactly one valid `{ operations }` or `{ result }`. Custom tools can signal failure by throwing or returning `isError: true`; the latter preserves `details` and `structuredContent` (`src/core/extensions/runner.ts`, `emitUserBash`; `packages/agent/src/types.ts`, `AgentToolResult`).

## Third-party extensions

Pi leaves tool-permission policies, plan-approval gates, structured question tools, and subagents to extensions (the package ships sample extensions such as `examples/extensions/permission-gate.ts` and `examples/extensions/plan-mode/`, none installed or enabled by default). Built-in project trust and provider/MCP login dialogs are separate surfaces. The three extensions below shape what RimZ reads, and each section is pinned to its own release.

### `rpiv-ask-user-question` questionnaire

[`@juicesharp/rpiv-ask-user-question` 2.16.0](https://www.npmjs.com/package/@juicesharp/rpiv-ask-user-question/v/2.16.0) (installed package checked 2026-12-12) registers the blocking `ask_user_question` tool with `exposure: "model-only"` (declared to the model while active, never callable from `codemode`) and draws a structured questionnaire in Pi's TUI through `ctx.ui.custom`. It exposes no non-blocking async question tool. Pi's awaited `tool_call` carries its `input`:

```jsonc
{
  "questions": [{
    "question": "Which route?",
    "header": "Route",
    "options": [
      { "label": "Safe", "description": "Stage it", "preview": "optional markdown" },
      { "label": "Fast", "description": "Apply directly" }
    ],
    "multiSelect": false
  }]
}
```

The package requires 2 to 4 options per question and up to 4 questions (`MIN_OPTIONS = 2`, `MAX_OPTIONS = 4`, `MAX_QUESTIONS = 4` in `tool/types.ts`), normalizes line terminators in `question`, `header`, and each option's `label`, `description`, and `preview` at tool entry: `\r\n` becomes `\n` and a lone `\r` is deleted (2.10.0), and decodes JSON-string arrays/objects in `questions`, individual questions, `options`, and individual options before validation (from 2.13.4; verified at 2.16.0 in `tool/normalize-params.ts`, `prepareQuestionArguments`). In headless modes where `ctx.hasUI` is `false` (`-p` and `--mode json`), `reconcile.ts` removes `ask_user_question` from the active tools on `before_agent_start`, and a direct call without UI returns `error: "no_ui"`. In RPC/ACP hosts where `ctx.hasUI` is `true` without `ctx.ui.custom`, `rpc-fallback.ts` falls back to sequential native `ctx.ui.select` and `ctx.ui.input` dialogs (`no_custom_ui` returns only when custom UI is unavailable and fallback does not run).

The tool finishes through `tool_execution_end` with `result = { content, details }`:

| `details` field | Carries |
| --- | --- |
| `answers` | one entry per answered question: `{ questionIndex, question, kind, answer, selected?, notes?, preview? }` |
| `answers[].kind` | `option` (a listed option), `custom` (single-select typed text), or `multi` (`selected` lists checked labels and `answer` carries optional custom text, or `null`) |
| `cancelled` | `true` on Esc or decline; already confirmed answers may remain in `answers` |
| `globalNote?` | a questionnaire-wide note from the Submit tab |
| `unanswered?` | question indexes left blank on a partial submit; absent when all questions are answered or the result is a decline |
| `error?` | UI errors `no_ui`, `no_custom_ui`; validation errors `no_questions`, `empty_options`, `too_many_questions`, `duplicate_question`, `duplicate_option_label`, `reserved_label`; loading errors `session_load_failed`, `stale_module_cache` |

The keyboard model follows (checked at 2.16.0 in `docs/keyboard.md`). Focus starts at option zero, Up and Down wrap across the flat rows, number keys `1`-`9` quick-select options, `Shift+Enter` inserts a newline in inline editors, `Ctrl+U` clears the line, `Ctrl+G` opens an external editor, `collapseKey` (default `ctrl+]`) collapses the view, and `notesKey` (default `n`) opens notes.

| Question shape | Rows and keys |
| --- | --- |
| every question | a final `Type something.` row; focusing it enters the inline editor |
| single-select | Enter on an option commits it immediately |
| single-select custom row | Enter commits a `custom` answer |
| multi-select | a `Next` row follows the custom row; Space or Enter toggles an option. Enter in the custom editor or on `Next` commits one `multi` answer containing both checked labels and custom text; one Down from the custom row leaves input mode and lands on `Next` |
| several questions | a final Submit tab with `Submit answers` focused above `Cancel`; `n` (configurable via `notesKey`) opens per-question notes, or the global note on that tab |

Esc cancels the dialog, except while a notes editor is open, where it closes the editor. Around the awaited UI the package writes a terminal BEL (`\x07`) on a TTY, passes `blocked: { kind: "question", message }` to `ctx.ui.custom` (driving Pi's OSC 7501 blocked status), publishes `rpiv:ask-user:prompt` (carrying `toolCallId`), `rpiv:ask-user:blocked { active, toolCallId }`, and `herdr:blocked` on `pi.events`, and accepts inbound `rpiv:ask-user:answer` (replying with `rpiv:ask-user:answer-result`; `events.ts`, `answer-channel.ts`, `ask-user-question.ts`). The dialog also triggers Pi's own [`ui_prompt_start` / `ui_prompt_end`](#extension-ui-prompt-events) with `kind: "custom"`.

### nicobailon `pi-subagents`

[`pi-subagents` v0.77.0](https://github.com/nicobailon/pi-subagents/tree/v0.77.0) (npm release 2026-10-10) runs every child as a native Pi `AgentSession` from `createAgentSession`; releases before v0.65.0 spawned `pi --mode json -p` subprocesses and set `PI_SUBAGENT_CHILD_AGENT`, which no longer exists. Paths are relative to that tag.

| | Foreground child | Background child |
| --- | --- | --- |
| Process | inside the parent Pi process (`src/runs/shared/child-session.ts`) | inside a detached runner process; one runner can host several children (`src/runs/background/async-execution.ts`, `spawnRunner`) |
| Runner launch | none | a standalone `pi` binary runs `pi --no-extensions --no-skills --no-prompt-templates --no-session --mode rpc --extension <binary-bootstrap.ts>`; otherwise Node runs JavaScript directly, TypeScript with native stripping when supported, or jiti as fallback. A configured agent `launcher` can wrap the runner argv |
| Global extensions | never loaded (`src/runs/shared/child-launch.ts`, `ambientExtensions` is false for the parent host) | loaded unless the agent declares `extensions` or a capability ceiling denies extensions |
| Extensions that load | pi-subagents runtime extensions, path-like `tools` entries, the agent's `extensions` list, and `subagentOnlyExtensions`; `subagents.defaultExtensions` in settings fills a missing list | the same set, plus global extensions when allowed |
| Module state | a fresh module instance per child; `process.env` and `globalThis` are the parent's | the runner's `process.env` and `globalThis`, shared by its children |
| Environment | the parent's | the parent's `process.env` minus `PI_SUBAGENT_EXTENSION_BINDINGS` and Git routing variables; the runner sets `PI_SUBAGENT_CHILD=1` |
| Session name | `"<agent>: <task excerpt>"` (at most 80 characters), set through `pi.setSessionName` in the child's `before_agent_start`, so absent at `session_start` | same |
| Session JSONL, fresh child | `<parent session file dir>/<parent stem>/<runId>/run-<n>/session.jsonl` | same, normally `run-0/session.jsonl` |

Attached async chains instead write Pi-generated filenames under `<parent session file dir>/<parent stem>/async-<id>/` ([`resumeAsyncRun`](https://github.com/nicobailon/pi-subagents/blob/v0.77.0/src/runs/foreground/subagent-executor.ts), [`executeAsyncChain`](https://github.com/nicobailon/pi-subagents/blob/v0.77.0/src/runs/background/async-execution.ts)). Context forks use `<parent session file dir>/<parent stem>/forks/` ([`createForkContextResolver`](https://github.com/nicobailon/pi-subagents/blob/v0.77.0/src/shared/fork-context.ts)). New child headers record the launching session's file as `parentSession` when it exists; forked and resumed files retain their headers ([`createDefaultChildSessionFactory`](https://github.com/nicobailon/pi-subagents/blob/v0.77.0/src/runs/shared/child-session.ts)).

The package now declares `@earendil-works/pi-ai >=0.86.1`; the old pinned `pi-server` dependency is gone. Child settings inherit the launching session's project-trust decision (`src/runs/shared/child-launch.ts`, `projectTrusted`; `src/runs/shared/child-session.ts`, `SettingsManager.create`), so declining project trust does not become permission to load project-local extensions in a child.

### tintinweb `@tintinweb/pi-subagents`

[`@tintinweb/pi-subagents` 0.26.3](https://www.npmjs.com/package/@tintinweb/pi-subagents/v/0.26.3) (released 2026-11-23, installed package checked 2026-12-12) requires Pi 1.1.0 or newer and creates each child in-process through `createAgentSession` (`dist/agent-runner.js`), attaching Pi's built-in `codemode`, `tool-search`, and `mcp` factories (`--no-extensions`/`-ne` disables all three; `--no-mcp` disables only `mcp`). The resource loader discovers global extensions unless `extensions` is `false`, which sets `noExtensions`; an `isolated` launch forces both `extensions` and `skills` to `false`, and the agent config's value takes precedence over the caller's. The child inherits the parent's project trust; a cross-directory child reports its own cwd as untrusted while retaining the parent project's permitted settings and extensions. The child session is named after the agent config's `name` (or its type), suffixed `#<first 8 characters of the agent id>` when one exists.

Top-level children persist by default through `SessionManager.create` (`rememberAgents = true`, since 0.17.0); nested children default to in-memory. Per-agent `persist_session` frontmatter overrides both ways. The directory precedence is frontmatter `session_dir`, then `PI_CODING_AGENT_SESSION_DIR`, then settings `sessionDir`, then Pi's per-cwd session directory. The header's `parentSession` is the spawner's session file, absent for an in-memory spawner. An `@handle` or `Agent({ resume })` call reopens the same file through `SessionManager.open` when resuming under the same parent or clones it through `SessionManager.forkFrom` under a different parent, preserving the child's model and thinking level (`dist/agent-runner.js`, `dist/index.js`).

Abort signals forward to the child via `session.abort()` (`forwardAbortSignal` in `dist/agent-runner.js`), settling the child with `agent_settled { aborted: true }` / `stopReason: "aborted"`. Turn limits (`max_turns`) steer a wrap-up and hard-abort after `graceTurns` (default 5). Children support `cache_retention` / `cacheRetention`, `ctrl+b` foreground-to-background handoff, `headlessWaitMinutes` (0.26.3: headless runs and parent subagents wait for background children before finishing), and `subagents:*` / `subagents:rpc:*` bus events (covering nested and workflow agents from 0.26.2). Children bind extensions with only `onError` (`dist/agent-runner.js`, `session.bindExtensions({ onError })`), omitting `uiContext`, so Pi 1.9.1's child `ExtensionRunner` keeps `noOpUIContext` with `hasUI() === false` (`dist/core/extensions/runner.js`), and rpiv 2.16.0 strips `ask_user_question` on `!ctx.hasUI` (`reconcile.ts`) and rejects direct calls with `no_ui` (`ask-user-question.ts`); Pi's bundled `examples/extensions/subagent/index.ts` similarly spawns headless `--mode json -p` children. Each child runs in its own `AgentSession` with its own session id and `toolCallId`s, so child waits are not relayed onto the parent session under a shared tool-call key, and Pi emits no parent `parked_on_background` turn-end state while background children run (completion delivers a follow-up message/turn to the parent).

## Session JSONL

Pi writes one session file per conversation ([session-format.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/session-format.md)):

```text
~/.pi/agent/sessions/--<cwd-with-/-as-->--/<timestamp>_<uuid>.jsonl
e.g.   sessions/--home-user-workspace-project-rimz-rimz--/2026-06-04T06-45-56-308Z_019e9161-a5d0-791d-879e-39679acd4ded.jsonl
```

The directory key removes the leading path separator and replaces `/`, `\`, and `:` with `-`, then wraps the result in `--`. The filename stem is the ISO timestamp with `:` and `.` replaced by `-`, then `_`, then the session id (a UUID by default; the SDK and `--session-id` can supply a custom id). `--session-dir` overrides the location, then `PI_CODING_AGENT_SESSION_DIR`, then settings `sessionDir`; `--no-session` writes nothing. The nicobailon subagent extension nests child sessions below the parent's directory ([nicobailon `pi-subagents`](#nicobailon-pi-subagents)); tintinweb children normally sit beside the user's sessions ([tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents)).

The first line is the header; every later line is a tree entry with an `id` (usually 8-character hex, with a full-UUID fallback), a `parentId` (`null` on a root entry), and an ISO `timestamp`:

```jsonc
{"type":"session","version":3,"id":"<session uuid>","timestamp":"2026-06-04T06:45:56.308Z","cwd":"/home/user/…","parentSession":"<parent session path, when present>"}
```

The session format is at version 3 (`CURRENT_SESSION_VERSION`): v1 was linear, v2 added the `id`/`parentId` tree, and v3 renamed the `hookMessage` role to `custom`. Pi migrates older files on load, so a reader outside Pi keys on `version`. `parentSession` is present for a fork, clone, or `newSession({ parentSession })`, and both subagent extensions above set it on new children when the spawner has a session file.

**Write order, checked at 1.9.1.** `SessionManager._persist` (`dist/core/session-manager.js`) creates the file lazily once `_hasConversation()` sees a `user` or `assistant` message. It opens the path with `openSync(path, "wx")`, then writes each buffered entry separately, header first. A reader can therefore see an empty or partially written file. Verified live at 1.9.1: startup, `/name`, `/model`, and `/new` create no file, whereas sending a prompt that fails with HTTP 400 flushes the header, `model_change`, `thinking_level_change`, leading `role: "system"` message (`sections` and `toolsAdded`), `user` message, and errored `assistant` message (`stopReason: "error"`, `errorMessage`), leaving a persisted file that `pi --session <id>` can resume. Later entries normally append; migration rewrites in place, while legacy migration can rename a file. Resuming alone appends no entry.

`createAgentSession` (`dist/core/sdk.js`) buffers the initial `model_change` only when a model is available (`if (model)`). That entry lands in the first flush, but is not guaranteed by the format or guaranteed to be line 2. Later in-session model choices append another `model_change`; a virtual selection can name a virtual provider while assistant messages name the physical provider. `SessionManager.forkFrom` (`packages/coding-agent/src/core/session-manager.ts`, called by `pi --fork` in `packages/coding-agent/src/main.ts` and when resuming a session whose cwd is gone) copies every non-header entry of the source file unmodified, entries outside its current branch included. `SessionManager.createBranchedSession` (same file, invoked by `AgentSessionRuntime.fork` in `packages/coding-agent/src/core/agent-session-runtime.ts`) copies one branch: it drops the branch's `label` entries and appends new ones, rewrites each `parentId`, and can remap a compaction's `firstKeptEntryId`. In both, every copied entry other than a label keeps its `id`, `timestamp`, and any assistant `responseId`. Compaction appends a `compaction` entry in place without rotating the session id. The file records no pre-response request-start (`api-request`) row, no `task_complete` review-completion row, no safety-classifier outage row, no cumulative lines-changed counters, and no delivered `service_tier` or fast/standard speed tier.

| Entry `type` | Carries |
| --- | --- |
| `message` | a `message` object; see below |
| `model_change` | `provider`, `modelId` |
| `thinking_level_change` | `thinkingLevel` |
| `usage` | `kind` (arbitrary string, e.g. `cache_warm`), `provider`, `model`, `usage`, `note?`; accounting only, outside LLM context |
| `compaction` | `summary`, `firstKeptEntryId`, `tokensBefore`, `details?`, `fromHook?`, `usage?`, `systemMessage?` (prompt/tool checkpoint) |
| `context_edit` | `targetId`, `replacement` (`{ content }` or `null`); branch-relative replacement or omission in future model context, without changing raw history or accounting |
| `branch_summary` | `fromId`, `summary`, `details?`, `fromHook?`, `usage?`; the summary of an abandoned branch |
| `custom` | extension state: `customType`, `data?`; outside LLM context |
| `custom_message` | extension-injected context: `customType`, `content`, `display`, `details?` |
| `label` | `targetId`, `label`; `/tree` bookmarks |
| `session_info` | `name`; the `/name` display name |

`firstKeptEntryId` is required. A compaction that keeps no prior entries stores its own id in this field. `systemMessage`, when present, is the complete prompt/tool checkpoint for compacted context and replaces system messages among retained entries (`src/core/session-manager.ts`, `CompactionEntry`).

Message roles are `system`, `user`, `assistant`, `toolResult`, `bashExecution` (`!` commands), `custom`, `branchSummary`, and `compactionSummary`. A message's own `timestamp` is Unix milliseconds, unlike the ISO entry envelope. System messages persist the prompt and tool loadout: the first request records the complete state, and subsequent messages patch named `sections` (`null` removes a section) and `toolsAdded`/`toolsRemoved`. Older sessions gain their first system message on their next request. The following illustrative assistant record follows `AssistantMessage` in `packages/ai/src/types.ts`:

```jsonc
{"type":"message","id":"a1b2c3d4","parentId":"…","timestamp":"2026-06-04T06:46:14.308Z","message":{
  "role": "assistant",
  "provider": "openai-codex", "model": "gpt-5.5", "responseModel": "gpt-5.6-sol", "api": "…", "responseId": "…",
  "content": [ {"type":"text","text":"…"} ],            // also "thinking" and "toolCall" blocks
  "stopReason": "stop",                                  // stop | length | toolUse | error | aborted
  "errorMessage": "…",                                   // optional on error or abort
  "usage": { "input": 3435, "output": 6, "cacheRead": 0, "cacheWrite": 0, "cacheWrite1h": 0, "reasoning": 4, "totalTokens": 3441,
             "cost": { "input": 0.017175, "output": 0.00018, "cacheRead": 0, "cacheWrite": 0, "total": 0.017355 } },
  "timestamp": 1780555574308
}}
```

| Assistant field | Present when |
| --- | --- |
| `responseModel?`, `responseId?` | the provider reports the serving model or response id |
| `errorMessage?` | `stopReason` is `error` or `aborted` |
| `diagnostics?` | the provider attached diagnostics |
| `rawStopReason?` | the provider's native stop reason (from 0.83.0) |
| `endTurn?` | the provider says whether the model ended its turn (from 0.84.2) |
| `providerThinkingLevel?` | the exact provider effort, set by Anthropic Messages when `supportsMidConvoEffort` is on (from 0.85.0) |
| `thinkingLevel?` | Pi's requested thinking level for the response; absent on legacy messages or outside the agent loop |
| `durationMs?` | request duration in milliseconds from request start to response end, stamped by `AssistantMessageEventStream.push` (`packages/ai/src/utils/event-stream.ts`); absent on legacy or deferred responses |

The pi-ai `StopReason` type also lists `pending` and `deferred`. `pending` marks partial streaming messages and never reaches the file ([session-format.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/session-format.md)). `deferred`, with a `deferred` handle, is available to providers that implement deferred responses. `length` marks output-token truncation (in interactive mode an early final `length` can select one compact-and-retry attempt per [compaction.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/compaction.md); in `-p` text mode it prints partial text, warns on stderr, and exits 1).

At v1.9.1, `@earendil-works/pi-ai` constructs several provider-agnostic `errorMessage` shapes directly on `AssistantMessage` before `agent_end` and `agent_settled`: `anthropic-messages.ts` (`stream` and `mapStopReason`) emits `"Request was aborted"` with `stopReason: "aborted"` on abort and `"The model refused to complete the request"` with `stopReason: "error"` on Anthropic `refusal` stop reasons; `openai-codex-responses.ts` (`parseErrorResponse`) formats HTTP 429 and `usage_limit_reached` / `rate_limit_exceeded` errors as `"You have hit your ChatGPT usage limit (<plan> plan). Try again in ~<N> min."`; and `bedrock-converse-stream.ts` (`BEDROCK_ERROR_PREFIXES` and `formatBedrockError`, pinned in `packages/ai/test/retry.test.ts`) prefixes `ServiceUnavailableException` as `"Service unavailable: <message>"`.

`usage` has four token counters (`input`, `output`, `cacheRead`, `cacheWrite`) plus `totalTokens` and a `cost` object in dollars (`@earendil-works/pi-ai` `dist/types.d.ts` at 1.9.1). Optional `imageOutput?: number` (added in 1.7.0) records image-generation output tokens, and `cost.totalFromProvider?: boolean` (added in 1.5.0) marks provider-reported totals. Two optional counters are subsets and never add to `totalTokens`: `cacheWrite1h` is the part of `cacheWrite` written with one-hour retention (populated by `anthropic-messages` and `bedrock-converse-stream` in `@earendil-works/pi-ai` 1.9.1), and `reasoning` is the part of `output` spent thinking. Context tokens split the Anthropic way, as `input + cacheRead + cacheWrite`. The file carries no context window; a gauge resolves its divisor from the model's `contextWindow` in the registry.

Usage appears in five places, and Pi's session totals include all five: the assistant message's `usage` (attributable to `responseModel ?? model`), a tool result's optional `message.usage` for LLM work the tool performed, the optional top-level `usage` on `compaction` and `branch_summary` entries, and standalone `usage` entries. Unknown `usage.kind` values remain ordinary billable usage. A selected virtual model can differ from the physical `provider`/`model` that an assistant message records ([session-format.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/session-format.md)).

Tool-result messages may also carry `durationMs` and bounded `nestedCalls`; nested calls are stored on the parent result and are not separate model-context messages (`packages/ai/src/types.ts`, `ToolResultMessage`).

The file is a tree, not a log. `/tree` moves the leaf in place; `/fork` creates a new session file with the selected branch. File order is append order, so a tail can end on an abandoned branch right after a rewind. `buildSessionContext()` walks leaf to root; a bounded tail read only approximates the active branch.

## Headless modes

Headless modes and the SDK expose `AgentSessionEvent` outside a TUI. Extension-only events have a separate contract.

| Mode | Wire |
| --- | --- |
| `-p` | print the final assistant text. From 1.2.0, output-token truncation prints partial text, warns on stderr, and exits 1 |
| `--mode json` | JSON lines on stdout: the session header first, then every `AgentSessionEvent` ([json.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/json.md)) |
| `--mode rpc` | JSONL commands on stdin, responses and events on stdout, split on LF only ([rpc.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/rpc.md), [rpc-commands.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/rpc-commands.md), [rpc-extension-ui.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/rpc-extension-ui.md)) |
| SDK | `createAgentSession({ customTools, … })` embeds the agent loop in a Node program ([sdk.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/sdk.md)) |

The truncation exit applies to text print mode. JSON mode reports the message's `stopReason` without this text-mode exit check ([print-mode source](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/modes/print-mode.ts)).

The SDK takes an async `modelRuntime` instead of the old `authStorage`/`modelRegistry` options. `ModelRuntime` owns model discovery and authentication; the extension-facing `ctx.modelRegistry` remains supported, but its `refresh()` is async and must be awaited before synchronous reads. Custom providers stream from `TranscriptContext`, which carries prompt/tool state in system messages instead of top-level context fields ([changelog](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/CHANGELOG.md); `src/core/extensions/types.ts`, `ProviderConfig`).

JSON and RPC streams write every `AgentSessionEvent` through the same `toJsonEvent` projection (`src/modes/json-event.ts`), whose `message_update` records are delta-only: they omit the cumulative `message` and `assistantMessageEvent.partial` and carry a top-level cumulative `usage`; `toolcall_start` retains `id` and `toolName`. `message_end` is the authoritative completed message. Nested tool execution events carry `parentToolCallId?`. Beyond the `AgentEvent` set (`agent_start`, `turn_*`, `message_*`, `tool_execution_*`), `AgentSessionEvent` adds these (`src/core/agent-session.ts`, `AgentSessionEvent`):

| Event | Carries |
| --- | --- |
| `agent_end` | `messages` plus `willRetry`, true when an automatic retry follows |
| `agent_settled` | `aborted`; the run fully settled |
| `queue_update` | `steering`, `followUp`: the full pending queues |
| `compaction_start` / `compaction_end` | `reason` (`manual`\|`threshold`\|`overflow`); the end adds `result` (absent on abort or failure; its `estimatedTokensAfter` is heuristic), `aborted`, `willRetry`, `errorMessage?` |
| `auto_retry_start` / `auto_retry_end` | `attempt`, `maxAttempts`, `delayMs`, `errorMessage` / `success`, `attempt`, `finalError?` |
| `summarization_retry_scheduled` / `summarization_retry_attempt_start` / `summarization_retry_finished` | retries of compaction or branch-summary summarization |
| `bash_execution_update` | `id?`, `delta`: output of an RPC `bash` command |
| `entry_appended`, `session_info_changed`, `thinking_level_changed` | `entry`, `name`, `level`; documented in [json.md → Queue and state events](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/json.md#queue-and-state-events) at 1.9.1 |

`before_agent_start` and `input` are extension events, absent from JSON/RPC event streams. Extensions still receive these events in RPC mode. Their discriminators are unavailable as JSON/RPC run-start fields ([session event union](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/core/agent-session.ts)).

RPC mode also writes `extension_error` (`extensionPath`, `event`, `error`) when an extension throws.

RPC commands correlate by an optional `id` echoed in a `type: "response"` object with `success`. `prompt` returns `data.disposition: "started"|"queued"|"handled"`; `steer` and `follow_up` return `"queued"|"handled"`. `handled` means an extension consumed the input, so no new run or `agent_settled` is promised for that input. Extension `ctx.ui` dialogs travel as an extension UI sub-protocol of requests on stdout and responses on stdin (`src/modes/rpc/rpc-types.ts`).

| RPC command group | Commands |
| --- | --- |
| Prompting | `prompt`, `steer`, `follow_up`, `abort` (waits for idle before responding), `clear_queue` (returns and removes the queued `steering` and `followUp` messages), `new_session` |
| State | `get_state`, `get_messages` |
| Model and thinking | `set_model`, `cycle_model`, `get_available_models`, `set_thinking_level`, `cycle_thinking_level`, `get_available_thinking_levels` |
| Queues, compaction, retry | `set_steering_mode`, `set_follow_up_mode`, `compact`, `set_auto_compaction`, `set_auto_retry`, `abort_retry` |
| Bash | `bash`, `abort_bash` |
| Session | `get_session_stats`, `export_html`, `switch_session`, `fork`, `clone`, `get_fork_messages`, `get_entries`, `get_tree`, `get_last_assistant_text`, `set_session_name`, `get_commands` |

`get_entries` returns entries in append order, including abandoned branches and pre-compaction history, plus the current `leafId`; its `since` entry-id cursor returns only later entries and fails when the id is unknown. `get_tree` returns `{ entry, children, label?, labelTimestamp? }` nodes. `get_session_stats` (`SessionStats` in `dist/core/agent-session.d.ts` at 1.9.1) returns message and tool counts, cumulative `tokens`, `cost`, and optional `contextUsage`; it carries no session elapsed duration, API duration, or lines-changed counters.

## Auth file

`~/.pi/agent/auth.json` maps a provider id to one credential. Pi creates it with mode `0600`, `/login` and `/logout` (and `pi auth login` / `pi auth logout` from 1.5.1) manage it, and OAuth tokens refresh automatically when expired ([providers.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/providers.md), [subscriptions.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/subscriptions.md)). Verified live at 1.9.1: starting Pi in an agent directory that never held credentials creates an empty `auth.json` (`{}`) and emits `session_start` with `"unknown"` model and provider, and `pi auth check --provider <id> --json` exits 1 with `{"status":"not_ready","provider":"<id>","reason":"credentials_not_configured"}`. The credential shape is `OAuthCredential` or an API-key credential (`packages/ai/src/auth/types.ts`):

```jsonc
{
  "anthropic":      { "type": "oauth", "access": "…", "refresh": "…", "expires": <epoch ms> },
  "openai-codex":   { "type": "oauth", "access": "…", "refresh": "…", "expires": <epoch ms>, "accountId": "…" },
  "github-copilot": { "type": "oauth", "access": "…", "refresh": "…", "expires": <epoch ms>, "enterpriseUrl": "…" },
  "openai":         { "type": "api_key", "key": "sk-…", "env": { "HTTP_PROXY": "http://proxy" } }
}
```

| OAuth provider id | Login | Extra credential fields |
| --- | --- | --- |
| `anthropic` | Claude Pro/Max; third-party usage bills per token as extra usage, outside plan limits | none |
| `openai` | Sign in with ChatGPT for the OpenAI Responses API (not the Decisions API) | `clientId`, `scopes` |
| `openai-codex` | ChatGPT Plus/Pro (Codex) | `accountId` |
| `github-copilot` | GitHub Copilot | `enterpriseUrl` |
| `xai` | xAI (Grok/X subscription) | none |
| `openrouter` | OpenRouter; mints an API key billed from OpenRouter credits | `refresh: ""`, `expires: Number.MAX_SAFE_INTEGER` |
| `radius` | Radius gateway (default `https://radius.pi.dev`); `models.json` entries with `"oauth": "radius"` add more | none |
| `kimi-coding` | Kimi For Coding | none |
| `meta` | Meta Muse subscription; device login mints a Model API key | `access` is the minted key; `refresh` is the identity token used to re-mint it |
| `google-ai-ultra` | Google AI Ultra (added in 1.9.0; `@earendil-works/pi-ai` `dist/auth/oauth/google-ai-ultra.js`) | `dpopKey` (ES256 JWK), optional `dpopNonce` |

The provider ids come from the built-in provider catalog in `packages/ai/src/providers/all.ts` and each provider's `auth.oauth` (initially inventoried at 1.1.0, plus `google-ai-ultra` at 1.9.0). `/login` enumerates those OAuth methods, including `kimi-coding` (`src/modes/interactive/interactive-mode.ts`, `getLoginProviderOptions`). Meta re-mints expiring keys automatically, but a dead identity session requires a new login (`packages/ai/src/auth/oauth/meta.ts`). The Azure API-key provider is `azure` (renamed from `azure-openai-responses` in 1.0.3); stored provider keys and model/settings references use the `azure` id.

An `api_key` credential's `key` accepts a literal, `$ENV_VAR` or `${ENV_VAR}` interpolation (also inside a larger string), or a leading `!command` whose stdout Pi caches for the process lifetime. `$$` and `$!` escape a literal `$` or `!`, and a plain uppercase string such as `MY_API_KEY` is a literal. Optional `env` values take precedence over the process environment for that provider's key interpolation, headers, and settings such as proxies and `PI_CACHE_RETENTION`.

Pi resolves a provider's credential in this order: the `--api-key` flag, then the `auth.json` entry, then the provider's environment variable (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, …), then custom-provider keys in `models.json`.

`pi auth` subcommands manage and inspect credentials (`dist/main.js`, `dist/cli/auth-login.js`, `dist/cli/auth-logout.js`, `dist/cli/auth-command.js`; [cli.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/cli.md)): `login` (interactive) and `logout` write or clear `auth.json`, while the non-interactive query subcommands `print-api-key`, `print-bearer-token`, and `check` (`parseAuthCommand`) resolve credentials and each require `--provider`, `--model`, or both. Resolution can refresh and persist stored OAuth credentials; `auth check --no-refresh` uses read-only storage. OpenAI's ChatGPT login also persists a stable `deviceId` in global settings. Anthropic supports workload identity federation through `ANTHROPIC_FEDERATION_RULE_ID`, `ANTHROPIC_ORGANIZATION_ID`, and `ANTHROPIC_IDENTITY_TOKEN_FILE` when no key or token is set ([providers.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/providers.md)).

| Command | Extra flags | Output |
| --- | --- | --- |
| `pi auth login <provider>` | `--api-key`, `--no-browser` (added in 1.5.1) | interactively signs in and writes `auth.json` |
| `pi auth logout <provider>` | none (added in 1.5.1) | removes the stored credential from `auth.json` |
| `pi auth print-api-key` | none | the resolved API key |
| `pi auth print-bearer-token` | `--min-expiry <n>(ms\|s\|m\|h)` | an OAuth bearer token, refreshed when it would expire sooner |
| `pi auth check` | `--json`, `--credentials` (include the credential), `--no-refresh` (skip refreshing expired OAuth) | provider readiness (exits 1 with `{"status":"not_ready","provider":"<id>","reason":"credentials_not_configured"}` when unconfigured) |

From 1.2.0, OpenRouter chat catalogs use the key-specific `/models/user` endpoint, including configured regional base URLs. The catalog supplies permitted models, context limits, output limits, and prices. Image and classifier models remain unfiltered. Pi caches it for offline, print, and RPC use. A key change outside `/login` takes effect after the next catalog refresh.

Rejected keys or missing endpoints fall back to the full catalog ([OpenRouter](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/providers.md#openrouter)).

OpenRouter negative placeholder prices become zero, including router models such as `openrouter/auto` ([price conversion](https://github.com/earendil-works/pi/blob/v1.2.0/packages/ai/src/providers/openrouter-api.ts)).

Pi exposes no plan tier, weekly allowance capacity, gateway USD spend-limit endpoint, quota, or usage endpoint of its own. For HTTP response metadata (such as rate-limit headers) an extension receives the `status` and `headers` of [`after_provider_response`](#events-the-adapter-wires), alongside raw parsed stream frames on [`provider_stream_event`](#event-index). How RimZ derives balance windows from those headers and the stored OAuth tokens is in [adapter_pi.md → Account and balance](../../internals/agents/adapter_pi.md#account-and-balance).

When `auth.json` holds an `openai-codex` OAuth credential (`packages/ai/src/auth/oauth/openai-codex.ts`, `credentialsFromToken`, writing `access`, `refresh`, `expires`, and `accountId`), RimZ queries the ChatGPT usage endpoint documented in [codex-reference.md → ChatGPT usage endpoints](./codex-reference.md#chatgpt-usage-endpoints). The request URL and response schema are declared in `openai/codex@rust-v0.177.1` at [`backend-client/src/client.rs`](https://github.com/openai/codex/blob/rust-v0.177.1/codex-rs/backend-client/src/client.rs) (`PathStyle::from_base_url`), [`backend-client/src/client/rate_limit_resets.rs`](https://github.com/openai/codex/blob/rust-v0.177.1/codex-rs/backend-client/src/client/rate_limit_resets.rs) (`Client::rate_limit_status_url`), [`backend-client/src/types.rs`](https://github.com/openai/codex/blob/rust-v0.177.1/codex-rs/backend-client/src/types.rs) (`RateLimitStatusWithResetCredits`), and the OpenAPI model definitions [`rate_limit_status_payload.rs`](https://github.com/openai/codex/blob/rust-v0.177.1/codex-rs/codex-backend-openapi-models/src/models/rate_limit_status_payload.rs) (`RateLimitStatusPayload`), [`rate_limit_status_details.rs`](https://github.com/openai/codex/blob/rust-v0.177.1/codex-rs/codex-backend-openapi-models/src/models/rate_limit_status_details.rs) (`RateLimitStatusDetails`), [`rate_limit_window_snapshot.rs`](https://github.com/openai/codex/blob/rust-v0.177.1/codex-rs/codex-backend-openapi-models/src/models/rate_limit_window_snapshot.rs) (`RateLimitWindowSnapshot`), and [`credit_status_details.rs`](https://github.com/openai/codex/blob/rust-v0.177.1/codex-rs/codex-backend-openapi-models/src/models/credit_status_details.rs) (`CreditStatusDetails`).

## CLI and environment

These are the flags a launch or resume plan uses; `pi --help` lists the rest.

| Flag | Meaning |
| --- | --- |
| `[messages...]`, `[@files...]` | initial prompt text and attached files; the interactive TUI submits the messages at startup |
| `--` | end option parsing; each later argument is a message, except one starting with `@`, which is a file (`src/cli/args.ts`, `parseArgs`) |
| `--version`, `-v` | print the version to stdout |
| `--continue`, `-c` / `--resume`, `-r` | continue the most recent session / browse and pick one |
| `--session <path\|id>` | open a session file or a partial session UUID |
| `--session-id <id>` | use an exact project session id, creating the session when absent |
| `--fork <path\|id>` | fork a session file or partial UUID into a new session |
| `--session-dir <dir>`, `--no-session` | session storage directory; ephemeral mode |
| `--agent-dir <dir>` | config root directory; overrides `PI_CODING_AGENT_DIR` (added in 1.7.0) |
| `--name`, `-n <name>` | session display name |
| `--provider <name>` | provider for a model pattern without one; requires `--model` |
| `--model <pattern>` | model pattern or id; accepts `provider/id` and a `:<thinking>` suffix |
| `--models <patterns>` | comma-separated patterns for Ctrl+P cycling |
| `--thinking <level>` | `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max` |
| `--system-prompt <text>`, `--append-system-prompt <text>` | replace the system prompt; append text or file contents (repeatable). Any `--append-system-prompt` replaces the discovered `APPEND_SYSTEM.md` instead of adding to it (`src/core/resource-loader.ts`, `DefaultResourceLoader.reload`) |
| `--extension`, `-e <path>`, `--no-extensions`, `-ne` | load an extension; disable discovery and built-ins. Explicit `-e builtin:<name>` still loads that built-in |
| `--tools`, `-t`, `--exclude-tools`, `-xt`, `--no-tools`, `-nt`, `--no-builtin-tools`, `-nbt` | tool allowlist, denylist, and defaults |
| `--no-mcp` | disable built-in MCP for this run |
| `--approve`, `-a` / `--no-approve`, `-na` | trust or ignore project-local files for this run; non-interactive modes never show a trust prompt |
| `--print`, `-p`, `--mode json\|rpc` | [headless modes](#headless-modes) |
| `--tui-mode fullscreen\|regular` | interactive terminal layout; defaults to fullscreen |
| `--offline` | disable startup network operations (same as `PI_OFFLINE=1`) |

`--tools` and `--exclude-tools` accept `*` patterns. A list containing only `+name`/`-name` entries adjusts default tools instead of replacing them; these take exact names and cannot mix with plain entries. `--tools` filters MCP tools only once an entry starts with `mcp__`; `mcp__*` is a pattern that matches every MCP tool (before `1.0.4`, `--tools` matched exact names only, so `mcp__*` matched nothing and a list dropped every MCP tool it did not name: `_isAllowedTool` in `dist/core/agent-session.js` at `1.0.3`, [CHANGELOG.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md) 1.0.4). Without such an entry, verified at 1.9.1, an MCP tool the list does not match is declared only when its exposure is not `direct` and `tool_search` is registered, and `codemode` calls only active `direct` tools, so a `direct` tool the list leaves out is neither declared nor callable (`AgentSession._isActivatable` and `_getCallableTools` in `dist/core/agent-session.js`, `createToolNameMatcher` in `dist/core/mcp-servers.js`). `codemode` and `tool_search` are active under a list only when it names them; at 1.9.1, `--tools` starts every tool it names that `--exclude-tools` does not (`initialActiveToolNames` in `dist/core/sdk.js`), so naming `codemode` enables it even when `autoEnableCodemode` is `false` (which governs only Pi's own activation for MCP servers). `--exclude-tools` (`-xt`) also filters MCP tools, and at 1.9.1 (`dist/cli/args.js`) takes no `=list` form and honours only the last flag when repeated. `--no-tools` disables all tools, including MCP, except those a `--tools` list beside it names (`allowedToolNames` in `dist/core/sdk.js` at 1.9.1, [cli.md → Tools](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/cli.md#tools)). Pi exposes no `--max-turns` flag, no fast-mode toggle flag or setting, no built-in `/btw` side-conversation command, and no background session daemon.

| Command | Meaning |
| --- | --- |
| `pi install <source> [-l]`, `pi remove <source> [-l]`, `pi list` | manage Pi packages (`npm:…`, `git:…`, URLs, local paths) in global settings, or project `.pi/settings.json` with `-l` |
| `pi update [source\|self\|pi]` | update Pi, packages, or model catalogs |
| `pi auth <command>` | [credential helpers](#auth-file) |
| `pi mcp add`, `remove`, `list`, `login`, `logout` | manage built-in MCP servers and their authentication without a session ([cli.md → MCP commands](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/cli.md#mcp-commands)) |

| Variable | Meaning |
| --- | --- |
| `PI_CODING_AGENT_DIR` | config root (default `~/.pi/agent`); moves `auth.json`, `extensions/`, `trust.json`, and `sessions/` (`--agent-dir` overrides it) |
| `PI_CODING_AGENT_SESSION_DIR` | session directory; `--session-dir` overrides it |
| `PI_PACKAGE_DIR` | package directory, for Nix or Guix store paths |
| `PI_OFFLINE` | disable startup network operations; implies `PI_SKIP_VERSION_CHECK` |
| `PI_SKIP_VERSION_CHECK` | skip the `pi.dev` latest-version request (read by `src/utils/version-check.ts`; absent from `pi --help`) |
| `PI_SELF_UPDATE_COMMAND` | custom command executed by `pi update self` (added in 1.5.0) |
| `PI_CODEMODE_MAX_WORKERS` | maximum live QuickJS codemode workers across all sessions in one process, default 2 (added in 1.4.0) |
| `PI_CACHE_RETENTION` | `long` requests extended provider prompt caching where supported |
| `PI_CLIPBOARD_OSC52` | `1` also sends copied text through terminal OSC 52 when Pi cannot detect a remote client |
| `PI_PROGRAM_STATUS` | `1` forces terminal program-status reports without capability negotiation; `0` disables them |
| `OSC7577_TOKEN` | OSC 7577 terminal program-resume token, read and stripped from the environment at startup (added in 1.7.0) |

Install and update telemetry, `PI_TELEMETRY`, and `enableInstallTelemetry` were removed in 1.7.0 ([CHANGELOG.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md)). Clipboard OSC 52 output is capped at 100,000 base64 characters ([clipboard source](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/src/utils/clipboard.ts)).

Pi also sets variables for the processes it starts ([environment-variables.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/environment-variables.md)). The CLI and RPC entry points set `AI_AGENT=pi` and `PI_CODING_AGENT=true`, which every child inherits. Commands run by the model's `bash` and `powershell` tools run synchronously inside the tool call (with no detached background shell tracking) and additionally receive `PI_SESSION_ID`, `PI_SESSION_FILE` (unset for ephemeral sessions), `PI_PROVIDER`, `PI_MODEL`, and `PI_REASONING_LEVEL`, resolved when each command starts; user-typed `!` commands do not.

## Project skills

Pi 1.9.1 reads `.pi/skills` in the launch directory and `.agents/skills` in the launch directory and its ancestors up to the git repository root, or the filesystem root outside a repository (excluding `~/.agents/skills`), behind Pi's own project trust (`defaultProjectTrust` ask; print and RPC modes skip project skills without a decision; `--approve`). A project skill wins, deduplicated by canonical file path, then first by precedence (`dist/core/package-manager.js`, `collectAncestorAgentsSkillDirs` and `addAutoDiscoveredResources`; first checked at `earendil-works/pi@v1.6.1:packages/coding-agent/src/core/package-manager.ts::collectAncestorAgentsSkillDirs`). Pi 1.9.1 lists skills in the system prompt only while `read` or `bash` is enabled (`dist/core/system-prompt.js`).

## Upstream scope

Configuration schemas are published at `https://pi.dev/schemas/{settings,models,keybindings,theme,mcp}.schema.json` (`settings`, `models`, `keybindings`, and `theme` from 1.2.0; `mcp.schema.json` added in 1.8.0). Set `$schema` in the corresponding configuration file for editor validation. Startup themes receive the same validation as reloads, with reusable colors under `vars` and unsupported metadata rejected ([settings](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/settings.md), [CHANGELOG.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md)).

Pi ships built-in MCP support and the optional `codemode` and `tool_search` tools. MCP connects over stdio or streamable HTTP (not legacy SSE; stateless `2026-07-28` revision supported via `protocol: "2026-07-28" | "auto"` from 1.8.0), reads global `~/.pi/agent/mcp.json` and trusted project `.pi/mcp.json`, and names tools `mcp__<server>__<tool>`. MCP OAuth state lives separately in `~/.pi/agent/mcp-auth.json`, keyed by server name and URL. Extensions can register servers through `pi.registerMcpServer()`. Provider/MCP login dialogs are native, while subagents, structured questionnaires, plan-approval gates, and tool-permission policies remain extension surfaces ([MCP](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/mcp.md), [CLI tools](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/cli.md#tools); `src/extensions/mcp/oauth.ts`, `McpOAuthCredentialStore`).

From 1.2.0, `pi mcp list --json` reports resource support as `resources: true`, replacing resource and resource-template counts, and Pi omits resource enumeration during connection. MCP `structuredContent` can be an object, array, primitive, or `null`. Without an output schema, codemode declarations type it as `unknown` ([CHANGELOG.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md)).

Verified at 1.9.1 (`pi.registerMcpServer` and `createCodemodeExtension` arrived in `0.99.0`: `dist/core/mcp-servers.d.ts` and `dist/index.d.ts` at `0.99.0`): `pi.registerMcpServer(name, config)` takes a stdio server's `command`, `args`, `env`, and `cwd`, or an HTTP server's `url`, `headers`, `oauth`, and `protocol`, beside `exposure`, `toolExposure`, `description`, and `timeout` (default 60 seconds, [mcp.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/mcp.md); shape in `dist/core/mcp-servers.d.ts`, `McpServerConfig`). A call from an extension's factory is committed when the factory returns, and the MCP extension merges registered servers at `session_start`; a stdio server starts with Pi's whole process environment plus its `env`, resolved as config templates where `$NAME` expands a variable and `$$` is a literal `$` (`resolveConfigValueOrThrow` in `dist/extensions/mcp/runtime.js`). An MCP tool's exposure is `direct`, `codemode`, `deferred`, or `hidden`, read from an exact `toolExposure` key, then the first matching `*` pattern, then `exposure`, then `codemode` (`getMcpToolExposure` in `dist/core/mcp-servers.js`; `dist/extensions/mcp/index.js`). Pi 1.9.1 counts a server's `exposure` among the server's configured exposures whether any tool takes it or not (`configuredExposures` in `dist/extensions/mcp/index.js`), using that set to enable discovery tools, emit its unreachable-tools warning, and word its `<mcp_servers>` prompt section. A throw in a factory, a `registerMcpServer` refusal included (an invalid config, a name another extension owns, a namespace clash), discards the whole extension (`initializeExtension` in `dist/core/extensions/loader.js`). `createCodemodeExtension({mode, inlineBudget})` is exported; an extension that registers a tool named `codemode` makes Pi omit its replaceable built-in codemode and report the replacement as a startup diagnostic, which interactive mode shows under its extension issues (`omitReplacedExtensions` in `dist/core/resource-loader.js`). From 1.9.0, `codemode.inlineBudget` defaults to `0` (`dist/core/settings-defaults.js`, [codemode.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/codemode.md)): scripts discover APIs via `api(...)` and the `codemode` system prompt section, where declarations are listed only within `codemode.inlineBudget` except for active `direct` tools hidden from the model by `only` mode, which are always inlined regardless of budget (`createCodemodeSection` and `prepareCodemodeLoadout` in `dist/extensions/codemode/tool.js`). `codemode` runs scripts synchronously in QuickJS workers with no background-script tracking or ask-yielding protocol (`model-only` tools such as `ask_user_question` are never callable from codemode).

From 1.1.0, interactive Pi reports terminal program status through OSC 7501 (`working`, `blocked`, `done`, `error`, or `idle`), with dialogs (`blockedKind` on `select`/`confirm`/`input`, `blocked` on `ctx.ui.custom`) and logins producing `blocked` and aborted settlement returning to `idle`. Reports include session names, dialog titles, or the first error line, never prompts or assistant output. Pi normally waits for a positive capability response; `PI_PROGRAM_STATUS` overrides it. From 1.7.0, Pi also supports OSC 7577 terminal program resume (`OSC7577_TOKEN`). Both are terminal output, not hook or JSON/RPC events ([terminal-setup.md → Program status](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/terminal-setup.md#program-status); `src/modes/interactive/program-status-reporter.ts`).

Pi 1.2.0 removed the source-only experimental `server` and `client` commands, `client` and `experimental/plugin` exports, and their supporting packages; Pi ships no background session daemon. At 1.9.1, the system prompt also carries a `model` section that updates across model switches ([CHANGELOG.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md)), and interactive first launch plays a Radius intro animation unless `radiusIntroShown: true` is set in `settings.json` (observed live at 1.9.1). Which surfaces RimZ wires, and the gaps that follow, are in [adapter_pi.md → Known gaps](../../internals/agents/adapter_pi.md#known-gaps).

## Element sources

Mapping from each catalog observation element applicable to Pi to the upstream surface section in this page (or `no upstream surface` with a cited source where Pi 1.9.1 and the wired third-party extensions expose no such surface) and its check scenario when observed in the support report, `untested: <category>` when anchored and checked but unobserved, or empty for `no upstream surface` rows and elements without a catalog check ([Element sources](../../contributing/agent-adapters.md#element-sources)).

| Element | Upstream surface | Scenario |
| --- | --- | --- |
| `state.card_before_first_prompt` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `session_startup` |
| `state.hand_started_session` | [Extensions](#extensions), [Extension events](#extension-events), [Session JSONL](#session-jsonl) | |
| `state.resumed_session_attaches` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl), [CLI and environment](#cli-and-environment) | `resume_session` |
| `state.daemon_session_tracked` | no upstream surface ([Upstream scope](#upstream-scope), [CLI and environment](#cli-and-environment)) | |
| `state.turn_starts` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires) | `turn_starts` |
| `state.prompt_shown` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires) | `turn_starts` |
| `state.mid_turn_description_updates` | [Events the adapter wires](#events-the-adapter-wires), [Event index](#event-index) | untested: reader gap (needs extension input event field for steered prompts) |
| `state.turn_ends` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `turn_ends` |
| `state.turn_error_label` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `turn_error` |
| `state.turn_limit_outcome` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl), [Headless modes](#headless-modes) | `turn_limit` |
| `state.denial_vs_interrupt` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `denial_vs_interrupt` |
| `state.pre_tool_activity` | [Events the adapter wires](#events-the-adapter-wires), [Event index](#event-index) | untested: reader gap (ordinary tool_call emits no lifecycle signal to advance last_activity) |
| `state.current_tool` | [Events the adapter wires](#events-the-adapter-wires), [Event index](#event-index) | `pre_tool_progress` |
| `state.tool_call_counted` | [Events the adapter wires](#events-the-adapter-wires) | `tool_progress` |
| `state.tool_loop_warning` | [Events the adapter wires](#events-the-adapter-wires), [Event index](#event-index) | untested: reader gap |
| `state.tool_effect_phase` | [Events the adapter wires](#events-the-adapter-wires) | `tool_progress` |
| `state.manual_compact_starts` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires) | `manual_compact` |
| `state.compaction_finishes` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `manual_compact` |
| `state.clean_session_exit` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires) | `clean_exit` |
| `state.closed_daemon_reaped` | no upstream surface ([Upstream scope](#upstream-scope), [CLI and environment](#cli-and-environment)) | |
| `state.hookless_turn_error` | [Session JSONL](#session-jsonl) | untested: reader gap (Pi has no transcript error reader) |
| `state.no_request_alert` | no upstream surface ([Session JSONL](#session-jsonl)) | |
| `state.follows_fresh_clear` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `fresh_clear` |
| `state.follows_same_pane_fork` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `same_pane_fork` |
| `state.follows_compact_rotation` | no upstream surface ([Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl)) | |
| `state.rewind_updates_card` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `conversation_rewind` |
| `state.model_live_switches` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [CLI and environment](#cli-and-environment) | `model_switch` |
| `state.reasoning_effort` | [Extensions](#extensions), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `turn_ends` |
| `state.thinking_label` | no upstream surface ([Events the adapter wires](#events-the-adapter-wires), [CLI and environment](#cli-and-environment)) | |
| `state.fast_mode_live` | no upstream surface ([CLI and environment](#cli-and-environment), [Session JSONL](#session-jsonl)) | |
| `state.session_title_description` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `session_title` |
| `state.usage_limit_pauses` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `usage_limit_pause` |
| `state.overload_pauses` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `overload_pause` |
| `state.late_tool_ignored` | no upstream surface ([Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires)) | |
| `state.editing_phase` | [Events the adapter wires](#events-the-adapter-wires) | `tool_progress` |
| `state.non_edit_progress` | [Events the adapter wires](#events-the-adapter-wires) | `tool_progress` |
| `state.hookless_review_settles` | no upstream surface ([Session JSONL](#session-jsonl)) | |
| `state.manual_compact_releases` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires) | untested: no trigger (manual compact aborts any active turn before session_before_compact) |
| `state.safety_outage_pauses` | no upstream surface ([Extension events](#extension-events), [Session JSONL](#session-jsonl)) | |
| `state.side_question_isolated` | no upstream surface ([Extension events](#extension-events), [CLI and environment](#cli-and-environment)) | |
| `state.live_permission_mode` | no upstream surface ([Extension events](#extension-events), [CLI and environment](#cli-and-environment)) | |
| `state.session_end_reason` | `session_shutdown` `reason` ([Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires)) | `clean_exit` |
| `state.request_retry` | `auto_retry_start` / `auto_retry_end` exist on RPC/JSON mode rather than extension hooks ([Headless modes](#headless-modes), [Extension events](#extension-events)) | untested: reader gap (decoder follow-up) |
| `live_figures.context_fill` | [Extensions](#extensions), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `context_fill` |
| `live_figures.context_window_size` | [Extensions](#extensions), [Events the adapter wires](#events-the-adapter-wires) | `context_fill` |
| `live_figures.compaction_point_scale` | [Extensions](#extensions), [Events the adapter wires](#events-the-adapter-wires) | untested: reader gap (Pi does not override native_compaction) |
| `live_figures.post_compaction_estimate` | [Headless modes](#headless-modes), [Events the adapter wires](#events-the-adapter-wires) | untested: reader gap (session_compact omits post-compaction estimate) |
| `live_figures.latest_fresh_input` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `context_fill` |
| `live_figures.latest_output_tokens` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `context_fill` |
| `live_figures.latest_cache_read` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `context_fill` |
| `live_figures.latest_cache_write` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `context_fill` |
| `live_figures.session_token_totals` | [Headless modes](#headless-modes), [Session JSONL](#session-jsonl) | untested: reader gap (needs extension session_usage fields) |
| `live_figures.session_cache_hit` | [Headless modes](#headless-modes), [Session JSONL](#session-jsonl) | untested: reader gap (needs extension session_usage fields) |
| `live_figures.prompt_cache_countdown` | [Session JSONL](#session-jsonl), [CLI and environment](#cli-and-environment) | `context_fill` |
| `live_figures.session_elapsed_times` | no upstream surface ([Headless modes](#headless-modes), [Extensions](#extensions)) | |
| `live_figures.session_lines_changed` | no upstream surface ([Headless modes](#headless-modes), [Session JSONL](#session-jsonl)) | |
| `live_figures.live_session_cost` | [Extensions](#extensions), [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl) | `context_fill` |
| `live_figures.default_window_fill` | no upstream surface ([Extensions](#extensions), [Session JSONL](#session-jsonl)) | |
| `history.details_effort_tokens` | [Session JSONL](#session-jsonl) | `context_fill` |
| `history.replay_finds_transcript` | [Session JSONL](#session-jsonl) | `context_fill` |
| `history.replay_readable_messages` | [Session JSONL](#session-jsonl) | untested: reader gap (needs extension transcript_path field) |
| `history.stats_outside_rimz` | [Session JSONL](#session-jsonl) | `outside_rimz_spend` |
| `history.spend_project_origin` | [Session JSONL](#session-jsonl) | `spend_project_origin` |
| `history.historical_input_output` | [Session JSONL](#session-jsonl) | `context_fill` |
| `history.historical_cache_reads` | [Session JSONL](#session-jsonl) | `context_fill` |
| `history.historical_cache_writes` | [Session JSONL](#session-jsonl) | untested: reader gap (Pi spend takes provider cost.total as is) |
| `history.model_spend_dollars` | [Session JSONL](#session-jsonl) | `context_fill` |
| `history.fast_mode_pricing` | no upstream surface ([Session JSONL](#session-jsonl)) | |
| `history.spend_dedup` | [Session JSONL](#session-jsonl) | `same_pane_fork` |
| `history.subagent_historical_spend` | [nicobailon `pi-subagents`](#nicobailon-pi-subagents), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents), [Session JSONL](#session-jsonl) | untested: reader gap (Pi does not link child session files into session_spend_transcripts or subagent_child_id) |
| `history.stats_tool_counts` | [Session JSONL](#session-jsonl) | `tool_progress` |
| `history.model_tokens_per_sec` | [Session JSONL](#session-jsonl) | `context_fill` |
| `account.provider_login_id` | [Auth file](#auth-file) | untested: reader gap (shared delegated_account credential_account never sets account_id) |
| `account.subscription_plan` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | untested: reader gap (shared account code names the credential type and never reads the usage body's plan_type) |
| `account.billing_mode` | [Auth file](#auth-file) | `billing_mode` |
| `account.signed_out_status` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | `signed_out` |
| `account.five_hour_window` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | `account_status` |
| `account.weekly_window` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | `account_status` |
| `account.other_duration_windows` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | `other_rate_window` |
| `account.model_sub_limit` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | untested: reader gap (Codex reader drops additional_rate_limits and Anthropic usage body has no tagged upstream schema) |
| `account.extra_credits` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | `extra_credits` |
| `account.gateway_spend_limit` | no upstream surface ([Auth file](#auth-file)) | |
| `account.weekly_allowance_size` | no upstream surface ([Auth file](#auth-file)) | |
| `account.lapsed_subscription` | [Auth file](#auth-file), [Events the adapter wires](#events-the-adapter-wires) | untested: reader gap (shared account code never builds Entitlement::Lapsed for Pi) |
| `account.credential_change_isolation` | [Auth file](#auth-file) | `credential_switch` |
| `asks.waiting_clears` | [Events the adapter wires](#events-the-adapter-wires), [Extension UI prompt events](#extension-ui-prompt-events), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `ask_answered` |
| `asks.permission_waiting` | no upstream surface ([Extensions](#extensions), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.shell_permission_listed` | no upstream surface ([Extensions](#extensions), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.edit_permission_listed` | no upstream surface ([Extensions](#extensions), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.network_permission_listed` | no upstream surface ([Extensions](#extensions), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.auto_review_settles` | no upstream surface ([Extensions](#extensions), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.plan_approval_waiting` | no upstream surface ([Third-party extensions](#third-party-extensions), [Upstream scope](#upstream-scope)) | |
| `asks.question_waiting` | [Events the adapter wires](#events-the-adapter-wires), [Extension UI prompt events](#extension-ui-prompt-events), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `question_waiting` |
| `asks.question_context_shown` | [Events the adapter wires](#events-the-adapter-wires), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | untested: reader gap (tool_call omits preceding assistant message and transcript_path) |
| `asks.question_options_shown` | [Events the adapter wires](#events-the-adapter-wires), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `question_waiting` |
| `asks.multi_select_marked` | [Events the adapter wires](#events-the-adapter-wires), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `multi_question` |
| `asks.extra_questions_count` | [Events the adapter wires](#events-the-adapter-wires), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `multi_question` |
| `asks.queued_questions_listed` | no upstream surface ([`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire), [Extension UI prompt events](#extension-ui-prompt-events)) | |
| `asks.plain_reply_not_ask` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires) | `turn_ends` |
| `asks.unrelated_tool_keeps_ask` | [Events the adapter wires](#events-the-adapter-wires), [Blocking, dialogs, and errors](#blocking-dialogs-and-errors), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `unrelated_tool_wait` |
| `asks.pane_answers_recorded` | [Events the adapter wires](#events-the-adapter-wires), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `ask_answered` |
| `asks.error_retires_ask` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [Extension UI prompt events](#extension-ui-prompt-events), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `error_retires_ask` |
| `asks.parked_keeps_ask` | no upstream surface ([Extension events](#extension-events), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents)) | |
| `asks.resume_clears_stale_ask` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire) | `resume_clears_ask` |
| `asks.child_permission_attributed` | no upstream surface ([Extensions](#extensions), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.child_question_ask_id` | no upstream surface ([tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents), [`rpiv-ask-user-question` questionnaire](#rpiv-ask-user-question-questionnaire)) | |
| `asks.untrusted_folder_guidance` | [Extensions](#extensions), [CLI and environment](#cli-and-environment) | untested: reader gap (Pi overrides only managed_integration of InstallationCapability) |
| `asks.hook_trust_consent` | no upstream surface ([Extensions](#extensions), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.detail_free_question_waits` | [Extension UI prompt events](#extension-ui-prompt-events), [Blocking, dialogs, and errors](#blocking-dialogs-and-errors) | `detail_free_question` |
| `asks.permission_tool` | no upstream surface ([Extensions](#extensions), [security.md](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/docs/security.md)) | |
| `asks.plan_body` | no upstream surface ([Third-party extensions](#third-party-extensions), [Upstream scope](#upstream-scope)) | |
| `subagents.child_appears_at_start` | [Extension events](#extension-events), [nicobailon `pi-subagents`](#nicobailon-pi-subagents), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `native_subagent` |
| `subagents.child_settles_on_stop` | [Extension events](#extension-events), [nicobailon `pi-subagents`](#nicobailon-pi-subagents), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `native_subagent` |
| `subagents.interrupted_child_stops` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `interrupted_subagent` |
| `subagents.child_name_or_type` | [nicobailon `pi-subagents`](#nicobailon-pi-subagents), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `native_subagent` |
| `subagents.child_task_description` | [nicobailon `pi-subagents`](#nicobailon-pi-subagents), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | untested: reader gap (Pi decoder maps subagent_label to task and never sets description) |
| `subagents.child_model` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `native_subagent` |
| `subagents.child_effort` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `native_subagent` |
| `subagents.child_own_tokens` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `native_subagent` |
| `subagents.child_lifecycle_states` | no upstream surface ([Extension events](#extension-events), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents)) | |
| `subagents.child_stop_outcome` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `child_stop_outcome` |
| `subagents.child_tool_credit` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `native_subagent` |
| `subagents.child_compacting_isolated` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `child_compaction` |
| `subagents.replayed_turn_deduped` | [Session JSONL](#session-jsonl), [nicobailon `pi-subagents`](#nicobailon-pi-subagents), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | untested: reader gap (shared spend subagent_child_id expects a subagents directory neither package uses) |
| `subagents.child_dollar_cost` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | untested: reader gap (shared view child_cost_usd reads session cost only for launched children) |
| `subagents.parent_parked_on_child` | no upstream surface ([Extension events](#extension-events), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents)) | |
| `subagents.parked_parent_settles` | no upstream surface ([Extension events](#extension-events), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents)) | |
| `subagents.background_shells_listed` | no upstream surface ([CLI and environment](#cli-and-environment)) | |
| `subagents.background_shell_removed` | no upstream surface ([CLI and environment](#cli-and-environment)) | |
| `subagents.background_script_shown` | no upstream surface ([Upstream scope](#upstream-scope), [CLI and environment](#cli-and-environment)) | |
| `subagents.heading_count_and_cost` | [Events the adapter wires](#events-the-adapter-wires), [Session JSONL](#session-jsonl), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | untested: reader gap (shared view child_cost_usd reads session cost only for launched children) |
| `subagents.child_compaction_count` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `child_compaction` |
| `subagents.child_clears_parent_wait` | no upstream surface ([tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents)) | |
| `subagents.child_reported_outcome` | [Events the adapter wires](#events-the-adapter-wires), [tintinweb `@tintinweb/pi-subagents`](#tintinweb-tintinwebpi-subagents) | `interrupted_subagent` |
| `control.interrupt_confirmed` | [Extension events](#extension-events), [Events the adapter wires](#events-the-adapter-wires) | `denial_vs_interrupt` |
