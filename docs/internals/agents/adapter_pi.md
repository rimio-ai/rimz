# Pi adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. Accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md), and the raw upstream protocol is in [pi-reference.md](../../externals/agent-adapter/pi-reference.md).

Pi's only integration surface is in-process TypeScript extensions ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#extensions)), so RimZ ships one and owns the wire. The extension forwards Pi's events to `rimz hooks feed --source pi`, and the envelope schema is RimZ's: a field the extension stops sending is a RimZ bug. The decision direction inverts. Claude and Codex run RimZ as a hook child and read its stdout, while Pi's extension spawns RimZ as its own child and applies the answer through the handler's return value. The code lives in [`agents/adapters/pi/`](../../../crates/rimz/src/agents/adapters/pi/mod.rs):

| Module | Owns |
| --- | --- |
| `mod.rs` | `PI_DESCRIPTOR` (the `static AgentSpec`), the coverage declarations, the hook catalog `PI_HOOKS`, `PiAdapter::decode_hook`, `pi_observed_context`, and the install path `pi_extension_path` |
| [`extension.ts`](../../../crates/rimz/src/agents/adapters/pi/extension.ts) | the extension RimZ installs, embedded as `EXTENSION_SOURCE` |
| `payloads.rs` | `PiHookPayload`, the typed envelope, with its tolerant `parse_payload`, `PiCompactionReason`, and `agent_end_errored` |
| `ask.rs` | questionnaire questions, native answers, and the `rimz answer` key plan |
| `account.rs` | the auth-file probes over the shared [`delegated_account.rs`](../../../crates/rimz/src/agents/delegated_account.rs) seam, and the freshest-session provider read |
| `spend.rs` | the session spend parser and the login-env path resolvers `pi_config_dir_from` and `pi_session_roots` |
| `transcript.rs` | the conversation stream for history and reply streaming |
| `tests/` | lifecycle mapping, asks, context projection, and install |

`crates/rimz/tests/integration/examples/pi_extension.rs::run_extension_harness` runs `extension.ts` under Node and asserts the payloads it feeds, so a change to the extension gets its test there.

## The extension

Every forwarded event spawns one `rimz hooks feed --source pi` child, with the envelope as JSON on stdin and `RIMZ_AGENT_PID` set to Pi's own pid. The extension runs `$RIMZ_BIN` when set, else `rimz` from `PATH`. Every event except `tool_call` and `tool_result` is fire-and-forget: the child's stdout and stderr are discarded, and a spawn error or a broken pipe is swallowed, so a missing `rimz` never surfaces inside Pi.

`tool_call` is Pi's awaited pre-tool gate. Its handler reads the child's stdout and blocks the tool only when stdout parses as JSON with `block: true`. Empty or unparseable stdout, a spawn error, or a missing binary lets the tool run. Pi's `decode_hook` sets no reply, so stdout stays empty ([Neutral output](#neutral-output)). Pi awaits the handler with no timeout ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#blocking-dialogs-and-errors)), so a slow feed child delays the tool and its siblings.

The `envelope` helper stamps these fields on every event, then adds the event's own fields ([Hooks and lifecycle](#hooks-and-lifecycle)). Each field is best-effort, and an absent value is omitted from the JSON.

| Field | Source |
| --- | --- |
| `hook_event_name` | the event name |
| `session_id` | `ctx.sessionManager.getSessionId()` |
| `cwd` | `ctx.sessionManager.getCwd()`, else `ctx.cwd` |
| `model` | `ctx.model.id` |
| `model_provider` | `ctx.model.provider` (overridden by `ev.model.provider` on `model_select`); the selected model's provider, separate from the physical answering provider |
| `fast` | whether the extension would request priority for `ctx.model` now; absent without a model ([Fast mode](#fast-mode)) |
| `provider` | the latest non-empty provider named by `session_start` (`ctx.model.provider`), `model_select` (`ev.model.provider`), or a turn's assistant message (`provider`); an id in the `auth.json` key space |
| `effort` | `pi.getThinkingLevel()`, `off` through `max` |
| `session_name` | the latest `/name` title, from `session_info_changed` or hydration |
| `context_pct`, `context_window`, `total_tokens` | `ctx.getContextUsage()`, with the percentage and the token count rounded |
| `input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_write_input_tokens` | the latest assistant call's usage |
| `last_cache_write` | newest active-branch assistant cache write: `5m`, `1h`, or `unsplit` ([Prompt-cache retention](#prompt-cache-retention)) |
| `total_cost_usd` | the extension's running session cost ([Cost accrual](#cost-accrual)) |
| `rate_limits` | the windows captured from the latest `after_provider_response`, only while the envelope's `provider` matches their header family's provider ([Account and balance](#account-and-balance)) |

The synthetic `subagent_started` and `subagent_stopped` events skip this set. `feedSubagent` sends only `hook_event_name`, the parent `session_id`, `cwd`, and the lineage fields.

The extension reads Pi's exported `VERSION` once. From 0.80.4 it waits for Pi's native `agent_settled`, and on an older Pi it feeds `agent_settled` itself at `agent_end` ([Turn boundaries](#turn-boundaries)). `ui_prompt_start` and `ui_prompt_end` exist only from Pi 0.84.4, so an older Pi raises no wait for extension dialogs. When `ctx.sessionManager.getBranch()` is missing or throws, the extension skips hydration and the standalone-usage refresh.

### Install

Install, preview, and uninstall own one whole file. `pi_extension_path` resolves it in this order:

1. `RIMZ_PI_EXTENSION` in the login environment, when non-empty, overrides the whole path.
2. `<config_home(login_env)>/extensions/rimz.ts`: a non-empty `PI_CODING_AGENT_DIR`, else `$HOME/.pi/agent`. Without either home variable, install fails with a typed install error naming both.

The path is Pi's global discovery directory. Install never writes Pi's project-local `.pi/extensions/`, so it leaves repository trust items untouched. `PI_CODING_AGENT_DIR` moves Pi's whole config root, extensions included ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#cli-and-environment)). Older RimZ installs ignored that variable and wrote an extension Pi never loaded. With an exported override, hooks report missing until `rimz hooks install pi` installs at the correct path. The old file stays: uninstall resolves the new path too.

The file's first line carries the `_rimz_managed` marker. A marked file is RimZ's, however edited since, and install rewrites it whole. Install and preview refuse an unmarked file at the path, and uninstall leaves one untouched: it is the user's own extension. `ManagedSource::outdated_files_at` lists a marked file that differs byte for byte from `EXTENSION_SOURCE`, and `rimz setup` offers a consented refresh. The older file stays installed until the user accepts, so an extension fix reaches a user only after that refresh.

Pi hot-reloads discovered extensions on `/reload`, which fires `session_shutdown` and `session_start` with `reason: "reload"` for the same session id. The extension skips that shutdown, because its fire-and-forget end signal could land after the re-registration and end the fresh row. Every `session_shutdown` that reaches RimZ is therefore a real end.

### RimZ's MCP server

A launch hands Pi [RimZ's MCP server](../../reference/cli/mcp.md#launch-registration) through the extension, the way the rimz plugin does for Antigravity: `PiAdapter` answers `LaunchCapability::serves_mcp_from_launch_env`, so the launch carries the selection in its environment and argv gains no server entry. `crates/rimz/src/harness/launch.rs::compile_agent_process_with_extra_env` sets or clears these together on every Pi launch, so a child Pi never runs on its parent's:

| Variable | Value |
| --- | --- |
| `RIMZ_MCP_SERVE`, `RIMZ_MCP_CWD` | the served capabilities with their marks, and the launch directory (`crates/rimz/src/mcp/launch_env.rs`) |
| `RIMZ_PI_MCP_EXPOSURE` | the registration's `exposure` and `toolExposure` fields as JSON, `exposure` omitted when it is Pi's default `codemode` and `toolExposure` when no tool takes another (`crates/rimz/src/agents/adapters/pi/mod.rs::mcp_registration`) |

`RIMZ_PI_CODEMODE_ONLY` is a code-mode variable, not one of these: it is the `env` of Pi's `CodeModeSwitch::Supported` in `crates/rimz/src/agents/adapters/pi/mod.rs::PI_DESCRIPTOR`, so the code-mode stamp sets it to `1` on every `code-mode on` launch, served or not, and releases it on every other.

The exposures are computed in Rust from the served selection (`crates/rimz/src/agents/adapters/pi/mod.rs::tool_exposures`), and the extension forwards them unchanged. A served tool marked `always` is `direct` and one marked `deferred` is `deferred`, the capability's own mark winning over the server's. An unmarked tool takes the mark on `rimz` the same way (`crates/rimz/src/config/mcps.rs::server_mark` reads it from the list `ExecRequest::mcp_list` hands the provider, the grant's entries included), as Claude's server-level `alwaysLoad` does. Without one it is `deferred` under code mode `off`, since no `codemode` tool is there to reach a `codemode` tool, and otherwise Pi's default `codemode`. `guide`, `tasks`, `join`, and `stop` belong to no capability and take the unmarked exposure. Pi 1.9.1 reads an exact `toolExposure` entry, then a pattern, then `exposure`, then `codemode`, and counts the server-level `exposure` among the server's configured exposures whether a tool takes it or not; those exposures turn the discovery tools on, raise its unreachable-tools warning, and word its `<mcp_servers>` prompt section. So `mcp_registration` sets `exposure` to the exposure most served tools take (a tie goes to `codemode`, then `direct`), omits it when that is `codemode`, and lists in `toolExposure` only the tools that take another: with every tool marked `always` the fields are `{"exposure":"direct"}`. `keep_mcp_tools` reads the same `tool_exposures`, and `LaunchCapability::mcp_tool_load` reads the JSON back for the `LOAD` column of `rimz agents explain --mcps`.

At load, `claimLaunchMcp` reads the three variables and `RIMZ_PI_CODEMODE_ONLY` once per process and deletes them from `process.env`, so Pi's `bash` tool and the `rimz hooks feed` children see none of them, and a `/reload` registers from the claimed copy. When `RIMZ_MCP_SERVE` and `RIMZ_PI_MCP_EXPOSURE` are both set and Pi is 1.0.4 or later, `registerLaunchMcp` registers the server `rimz` with the command `$RIMZ_BIN` or `rimz`, the arguments `mcp serve --launch-env`, a `timeout` of 600 seconds (matching `crates/rimz/src/mcp/catalog.rs::SERVER_CALL_TIMEOUT_SECS`, past `join`'s longest wait `crates/rimz/src/mcp_tools/join.rs::TIMEOUT_MAX`, where Pi's default is 60), the two `RIMZ_MCP_*` values as its `env` with each `$` written `$$`, and the parsed exposure fields. Pi 1.9.1 reads each stdio `env` value as a config template (`resolveConfigValueOrThrow`), where `$NAME` is a variable and `$$` a literal `$`, so a checkout path holding a `$` reaches the server as written. Every serving Pi launch sets the exposure (`{}` at least), so a selection without it is another kind's, such as a `pi` an Antigravity agent starts from its shell, and registers nothing. With `RIMZ_PI_CODEMODE_ONLY` set, it registers `createCodemodeExtension({mode: "only"})`. That registers a tool named `codemode`, so Pi omits its replaceable built-in codemode and lists the replacement under its startup extension issues (`omitReplacedExtensions`, [pi-reference.md](../../externals/agent-adapter/pi-reference.md#upstream-scope)). Each registration sits in a `try` whose `catch` is silent, since Pi discards an extension whose factory throws: a refused `rimz` server (a user server of that name) loses only the server and keeps every hook. The serving floor is 1.0.4, not the 0.99.0 that first ships `registerMcpServer` and `createCodemodeExtension`: until 1.0.4 a `--tools` list dropped every MCP tool, `mcp__*` included. Below the floor, or with no `createCodemodeExtension` when `only` is asked, the extension registers nothing for that request and, on `session_start`, shows a warning through `ctx.ui.notify` naming `PI_VERSION` and the Pi to upgrade to. RimZ reads no Pi version at launch, since a version floor there would refuse the whole launch rather than the server.

A launch runs only on an extension that can read these variables. `LaunchCapability::launch_env_server_stale` names the first marked `rimz.ts` that differs from `EXTENSION_SOURCE` (`ManagedSource::outdated_files`), and `crates/rimz/src/harness/launch_plan.rs::compile` then warns with `rimz hooks install pi` as the fix and serves nothing, so the launch keeps its `rimz-*` skills. The reason rides `LaunchPlan::mcp_stale` to the `rimz` row of `rimz agents explain --mcps`. A missing extension is not stale: it already reads as missing hooks. `--no-mcp`, `--no-extensions`, or `-ne` in `--` passthrough arguments switches the server off (`LaunchCapability::rimz_server_switched_off`), so the launch serves nothing and keeps its skills. Without an explicit `-e`, `--no-extensions` loads neither `rimz.ts` nor Pi's built-in MCP extension, which Pi enables through settings (`DefaultResourceLoader::reload`, Pi 1.9.1), so neither hooks nor any server start.

Pi cannot limit its own servers per launch, so `mcp_server_args` warns for a `mcps` list without `*` and reports a mark on a user's server as an `UnappliedMark`. With a rendered tools list and the server not switched off, `keep_mcp_tools` appends `mcp__*`, `list_mcp_resources`, `list_mcp_resource_templates`, and `read_mcp_resource` to RimZ's rendered flag, the first `--tools` or `--no-tools` on the argv (a later `--tools` is the user's own and stays as written), each once, then `codemode` when a served tool resolves to `codemode` (none does under code mode `off`), and `tool_search` when one resolves to `deferred`. Under code mode `auto` and with no mark on `rimz`, an unmarked tool resolves to `codemode`, so the list names it, and Pi 1.9.1 starts every tool `--tools` names (`initialActiveToolNames` in `dist/core/sdk.js`), so codemode is on even where Pi's `autoEnableCodemode` is `false`, a setting that governs only Pi's own activation of it for MCP servers. Without that entry the list would name no tool that reaches the unmarked ones, so code mode `off` is the way to keep codemode off. A rendered `--no-tools` disables MCP too, so it becomes a `--tools` list of these entries alone, and a profile granted only RimZ's tools still reaches them. At Pi 1.9.1 a plain list that names no `mcp__` entry keeps registered `codemode` and `deferred` MCP tools callable (`_getCallableTools`) and lets them be declared only while `tool_search` is registered (`_isActivatable`), while leaving a `direct` tool unmatched by the list neither declared nor callable ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#cli-and-environment)), so without these entries the list would hide the user's `direct` servers.

## Hooks and lifecycle

`decode_hook` maps each wire event to at most one [`LifecycleSignal`](../../../crates/rimz/src/agents/lifecycle.rs). The wire names are Pi's native event names, except the two `subagent_*` events, which the extension synthesizes. The upstream events and payloads are in [pi-reference.md](../../externals/agent-adapter/pi-reference.md#events-the-adapter-wires).

| Wire event | Signal | Fields the adapter reads beyond the envelope |
| --- | --- | --- |
| `session_start` | `Registered` | `reason` (`startup` and `new` set `SessionOrigin::Fresh`, `fork` sets `SessionOrigin::Forked`), and the worktree from `cwd` |
| `before_agent_start` | `TurnStarted` | `prompt`, sanitized into the task and the prompt |
| `agent_end` | none | `stop_reason`, `error_message`, `last_assistant_message`, plus `model` and `total_tokens` from the last assistant message |
| `agent_settled` | `TurnEnded { errored }`, or `TurnInterrupted` for `stop_reason: "aborted"` | the retained `agent_end` fields |
| `turn_end` | none | envelope only: publishes call usage and cost |
| `after_provider_response` | none | envelope only: publishes new rate-limit windows |
| `message_update` | none | envelope only, throttled ([Context and transcript](#context-and-transcript)) |
| `session_info_changed` | none | envelope only: publishes the new `session_name` |
| `model_select`, `thinking_level_select` | none | `model`, `effort` |
| `tool_execution_end` | `ToolUsed { effect, name, native_key }` | `tool_name`, `tool_call_id`, `is_error`, plus `tool_details` for `ask_user_question` |
| `tool_call` | `AwaitingInput { Question }` for `ask_user_question` with UI, else none | `tool_name`, `tool_input`, `tool_call_id`, `has_ui` |
| `tool_result` | none; forwarded in every session, to carry [hook context](#hook-context) | `tool_name`, `tool_call_id` |
| `ui_prompt_start` | `AwaitingInput { Question, detail }` | `ui_prompt_id`, `ui_prompt_kind`, `ui_prompt_title`, `has_ui` |
| `ui_prompt_end` | `ToolUsed` with no name | `ui_prompt_id` |
| `subagent_started` | `SubagentStarted` on the child | `subagent_id`, `subagent_label`, `subagent_source`, `cwd` |
| `subagent_stopped` | `SubagentStopped { errored }` on the child | as above, plus `errored` and optional `stop_reason` (maps to `subagent_outcome`: `Cancelled` on `aborted`, `Failed` on `error` or `length`, `Succeeded` on `stop` or `toolUse` when `errored` is false, and `None` when `stop_reason` is absent or unknown, with `errored` agreeing with any reported outcome; bare `total_tokens` is ignored and unsent by the extension) |
| `session_before_compact` | `Compacting` | `compaction_reason`, `compaction_will_retry` |
| `session_compact` | `CompactionEnded { auto, failed: false }` | `compaction_reason` |
| `session_compact_failed` | `CompactionEnded { auto, failed: true }` | `compaction_reason` |
| `session_shutdown` | `Ended` | `reason` (`quit` to `UserExit`, `new` to `Cleared`; `resume`, `fork`, unknown, or absent to `None`) |

Root identity is direct. The extension runs inside the pane's Pi process and the session id exists from launch, so the descriptor declares `registers_lazily: false`. `parse_payload` degrades a payload that fails to deserialize to the empty default, keeping only `session_id` and any valid rate-limit windows.

The catalog marks `session_start`, `before_agent_start`, `agent_end`, `turn_end`, `message_update`, `tool_execution_end`, and `ui_prompt_end` as progress, so they touch the activity heartbeat ([model.md](./model.md#activity-clocks)). `tool_call` is not progress, so creating an ask never counts as work that un-blocks the row (`crates/rimz/src/agents/adapters/pi/tests/mod.rs::pi_activity_filter_excludes_the_blocking_gate`).

### Turn boundaries

RimZ's turn runs from `before_agent_start` to `agent_settled`. A Pi turn is one LLM call, and `agent_start`/`agent_end` bracket one low-level run that an automatic retry, an overflow compaction-and-retry, or a queued follow-up can still extend. `agent_settled` fires once none remains ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#extension-events)), so mapping the turn end there keeps those continuations from flashing the row idle.

The verdict travels from `agent_end` to `agent_settled` inside the extension. At `agent_end` the extension takes the last assistant message's `stopReason`, `errorMessage`, visible text, model, and `usage.totalTokens`, forwards them, and retains them per session. At `agent_settled` it feeds the retained fields again, then drops them:

| Retained verdict | Signal |
| --- | --- |
| native `aborted: true`, which overrides the retained `stop_reason` to `aborted` | `TurnInterrupted`, which closes the turn at `idle` ([model.md](./model.md#turn-endings-and-parked-turns)) and records no turn error even when `error_message` is present |
| `stop_reason` `error` or `length`, or a non-empty `error_message` | `TurnEnded { errored: true }`, which resolves the row to `paused` when a classified `error_message` names a rate, spend, or overload condition and to `failed` otherwise |
| anything else | `TurnEnded { errored: false }` |

`decode_hook` sets `last_assistant_message` as the hook's final message on `agent_settled` only, which feeds the transcript and a supervised run's result without a transcript read. On non-aborted `agent_settled`, it also records a non-empty trimmed `error_message` (capped via `cap_turn_error_label`) as an `AgentTurnError` classified by `TurnErrorClass::of_provider_error`; `agent_end` records neither final message nor turn error because Pi may still retry or compact before settling. `before_agent_start` clears any retained verdict, and `agent_settled` also clears the open questionnaire set and the session's dialog key ([Asks](#asks)).

On a Pi before 0.80.4 the extension's `agent_end` handler does the settle work itself: it refreshes the standalone cost, feeds `agent_settled` with the verdict, and feeds the child stop. A Pi 1.9.1 run started by a custom message (`messageType: "custom"`) carries a `message` and no `prompt`, so its turn starts without a task label.

### Tools

Every `tool_execution_end` produces `ToolUsed` with the tool name and Pi's `toolCallId` as the native key. The descriptor's `tools` lists decide the two flags: `bash`, `edit`, `write`, and `powershell` mutate, and only `edit` and `write` edit files. A read-only tool still produces `ToolUsed`, with both flags false, so its name reaches the live tool map. `ask_user_question` is always non-mutating, and its key closes the questionnaire wait.

### Compaction

Pi's compaction is a bracket: `session_before_compact` opens it, and either `session_compact` or `session_compact_failed` closes it ([model.md](./model.md#the-compaction-bracket)). `PiCompactionReason::auto_flag` maps `manual` to `auto: false`, `threshold` and `overflow` to `auto: true`, and a missing or unknown reason to `None`. A failed close never records a context reset or opens a resumed turn. An unrecoverable overflow can emit `session_compact_failed` with no opening event ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#extension-events)), and for the running turn that close is a no-op: status and turn timestamps stay, and no compaction is counted. `session_compact` drops the cached per-call split so pre-compaction tokens do not ride later envelopes, emits an explicit reading clear on both context and lifecycle rails when no post-compaction call exists yet, and adds the compaction entry's cost to the running total. Branch hydration in `refreshSessionCosts` also resets the hydrated split at every `compaction` entry.

### Session end

`session_shutdown` maps to `Ended`, and its catalog entry ends the session, so the row's end is observed ([model.md](./model.md#observed-ends-and-reaped-ends)). Pi fires it on quit (Ctrl+C, Ctrl+D, SIGHUP, SIGTERM) and when `/new`, `/resume`, or a fork replaces the session, so the old row ends and the new session id registers. Before feeding it the extension feeds the child stop and clears every per-session map and the captured windows. A lost multiplexer session is derived by the `rimz exec` wrapper, since Pi reports none.

## Asks

Pi runs ordinary tools unasked and has no native question or permission prompt. Both ask sources are extension surfaces, and both raise a `Question`.

### The questionnaire

[`@juicesharp/rpiv-ask-user-question`](../../externals/agent-adapter/pi-reference.md#rpiv-ask-user-question-questionnaire), when the user installs it, registers the `ask_user_question` tool and draws its questionnaire in Pi's pane. RimZ's extension sees the awaited `tool_call`, adds the call id to its open-questionnaire set, and forwards the input with `has_ui` and the call id. `decode_hook` classifies the call through the descriptor's `blocking` list and records `AwaitingInput { Question }` keyed by `tool_call_id` only when `has_ui` is not false. An absent `has_ui` counts as true, for an extension that predates the field. `ask::question_detail` parses the Claude-compatible `questions` input through the shared question decoder, which also accepts JSON-string arrays and objects, as rpiv does.

The questionnaire's waiting card shows the first line of its first question, then ` +N` for N more questions in that questionnaire. It does not show options. Extension dialogs have no structured questions and keep their trimmed title instead.

The matching `tool_execution_end` carries the same key, so a sibling tool's completion leaves the questionnaire open. It also carries rpiv's `result.details` as `tool_details`, which `ask::answer_detail` turns into structured answers:

| `details.answers[].kind` | Recorded `AskAnswer.chosen` |
| --- | --- |
| `option`, `custom` | the trimmed `answer` |
| `multi` | the checked `selected` labels, then the typed `answer` when non-empty |
| `cancelled: true`, or no usable answer | nothing: the completion only clears the wait |

Each answer keeps its `notes` as the note. The questionnaire-wide `globalNote` is not recorded, since it already reaches the model in the tool result.

### Extension dialogs

From Pi 0.84.4, every extension `ctx.ui` dialog (`select`, `confirm`, `input`, `editor`, `custom`) is bracketed by `ui_prompt_start` and `ui_prompt_end` ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#extension-ui-prompt-events)). The extension forwards a start only while a run is active and a UI exists. It skips these dialogs:

- a dialog while `ctx.isIdle()` is true, opened by a slash command the user just typed
- a dialog in RPC mode, or without a UI
- a dialog while an `ask_user_question` call is open, since the questionnaire is already the ask

A dialog outside a run would raise a wait that no boundary closes. Each forwarded dialog gets an extension-minted `ui_prompt:<n>` key, held per session. `ui_prompt_end` sends the same key as a `ToolUsed` with no name, which clears only that wait and never counts as a tool call. `agent_settled` drops the session's key, so a dialog still open at the settle closes silently and does not reopen the turn as out-of-turn tool activity.

The extension cannot tell a dialog that a slash command opened from one a tool opened, so a dialog the user opens with a command during a run raises a wait too. Pi's payload carries no dialog body or options, and `confirm` is not reliably a permission prompt, so every dialog is a generic `Question` whose detail is the trimmed title.

### Answering

`ask::ANSWER_ACTIONS` declares `Question` support via `ask::plan_questions` and leaves `Permission` and `PlanApproval` unsupported (`AnswerErr::Unsupported`, routed to `AskRoute::Pane`). Focus starts on option zero, and every questionnaire question ends with a `Type something.` row ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#rpiv-ask-user-question-questionnaire)):

| Answer | Keys |
| --- | --- |
| single-select pick `n` | Down `n` times, Enter |
| multi-select picks | Down to each pick and Space, then Down past the custom row to `Next`, Enter |
| typed text, any shape | Down once per option to the custom row, paste, Enter |
| several questions | each question's keys, then Enter on the Submit tab |

An extension dialog (`ui_prompt_start`) writes no transcript `Ask` entry, so `agents::read_open_ask` synthesizes one zero-option `Question` with the dialog's title and routes it to `AskRoute::Shell`; `rimz answer` hints `--text "<answer>"`, and `ask::plan_questions` emits `Paste` and `Enter` with zero `Down` presses. An `OptionRef` names only an option of its own question, and `QuestionAnswers` and `QuestionAnswer` reject an empty question list, an answer count mismatch, repeated picks, blank text, empty answers, and more than one pick on a single-select question before planning; `ask::plan_questions` refuses picks combined with text in one answer (`AnswerErr::Invalid`).

### Neutral output

Pi's `decode_hook` returns no reply on any event, so the `tool_call` child's stdout is empty (`crates/rimz/src/agents/adapters/pi/tests/mod.rs::neutral_decision_shape_is_pinned`). Empty stdout lets an ordinary tool run and lets `ask_user_question` open rpiv's own UI.

### Hook context

Pi's post-tool hook, `tool_result`, which Pi awaits before it finalizes the tool, carries hook context: a `rimz subagents` child's [deadline ladder](../harness/subagents.md#the-deadline-ladder) warning and stop rungs, and the [smart-compaction reminder](../harness/messaging.md#mid-turn-reminder) for any root session. The extension feeds it in every session. The spec's `hook_context` is `HookContextReply::TopLevel { event: "tool_result", key: "context" }`, so claimed context comes back as `{"context":"..."}` (`crates/rimz/src/agents/adapters/pi/tests/mod.rs::deadline_context_reply_rides_the_post_tool_result`). The extension passes that text to `pi.sendMessage` as a `rimz-context` custom message with `deliverAs: "steer"`, and leaves the tool result untouched. Pi delivers a steer once the current tool batch finishes, before the next model call, stores it as a `custom_message` session entry, and shows it under a header naming its custom type, never as the user (Pi 1.6.1, live probe of the same message under its earlier `rimz-deadline` type). The transcript reader reads only `message` entries, so the context never shows up as a user turn there either. The context is claimed when the feed answers, so a run aborted between the steer and the next model call loses it. For a deadline rung, the host stop and the kill still bound the run.

The rung rides the post-tool event, not the pre-tool `tool_call`, because a steer waits for the tool batch to finish. A stop rung claimed before a long command would reach the model only after that command ends, and the claim would keep the host from typing the stop itself (`crates/rimz/src/harness/deadline.rs::stop_due_by_pane`).

## Subagents

Pi has no built-in subagent lifecycle. Children come from extensions such as [nicobailon's `pi-subagents`](../../externals/agent-adapter/pi-reference.md#nicobailon-pi-subagents) and [tintinweb's](../../externals/agent-adapter/pi-reference.md#tintinweb-tintinwebpi-subagents), and RimZ depends on neither one's event bus or registry. Each RimZ extension instance instead finds its own place in the process lineage at `session_start`:

1. Primary. The first instance in a process writes its session id to `globalThis[Symbol.for("rimz.pi.primary-session")]` and to `RIMZ_PI_PARENT_SESSION`, keeping both current on every envelope. On a non-reload `session_shutdown` whose markers still name that session, it deletes `globalThis[Symbol.for("rimz.pi.primary-session")]` and restores `RIMZ_PI_PARENT_SESSION` to the inherited parent id when one was recorded, deleting the variable only when none was. A root session switch (`/new`, `/fork`, `/resume` in Pi 1.9.1) therefore leaves the fresh extension closure primary and unparented, while a subprocess child or shared background runner that inherited `RIMZ_PI_PARENT_SESSION` keeps its parent link for the next session in that process.
2. Child. An instance whose session id differs from the marker (the global first, then the environment variable) records that id as its parent and feeds `subagent_started`, with the parent as `session_id`, its own session id as `subagent_id`, its label, and `subagent_source: "pi-session"`.

In-process children share the parent's `globalThis`. A child Pi subprocess inherits the environment marker, feeds its start, and then becomes the primary of its own process for its descendants. The child's ordinary events carry its own session id, so its model, effort, context, usage, and cost enrich the same nested row.

`decode_hook` resolves the pair through `resolve_subagent_identity` and quarantines drift. The store accepts either order between the child's registration and its `subagent_started`, setting the parent on an existing row through a `SubagentAdopted` event ([model.md](./model.md#the-rollup)), and flattens nested descendants onto the root row. Once a row has a parent, `crates/rimz/src/agents/observation.rs::normalize_correlated_subagent_signal` (called through `crates/rimz/src/agents/observation.rs::AgentLifecycleObservation::correlate_subagent`) turns the child's own `TurnStarted` into `SubagentStarted` and its non-parked `TurnEnded` into `SubagentStopped { errored }`.

The label is the child's Pi session name, else `PI_SUBAGENT_CHILD_AGENT` (set by nicobailon releases before v0.65.0), trimmed and cut to 80 characters, and absent when neither exists. Current nicobailon releases name the child session in its `before_agent_start`, after the row started unlabelled, so a `session_info_changed` that changes the label re-feeds `subagent_started` and the row takes the new task.

The child feeds `subagent_stopped` once, at its own `agent_settled` (or the pre-0.80.4 `agent_end` settle), with `errored` true for an `error` or `aborted` stop reason or any error message and `stop_reason` carrying the last assistant stop reason so `decode_hook` stamps `subagent_outcome` (`Cancelled` for `aborted`, `Failed` for `error` or `length`, `Succeeded` for `stop` or `toolUse` when `errored` is false, and `None` when absent or unknown, aligning `errored` with any reported outcome). A non-reload `session_shutdown` is the backstop for a subprocess that exits. A hard-killed subprocess can leave a running row through the current parent turn, and the parent's next prompt retires it. A later `before_agent_start` re-feeds the start, but the store ignores `SubagentStarted` after a terminal stop (`crates/rimz/src/agents/lifecycle.rs::map_status`), so a reused child row keeps its first verdict.

A child that does not load the RimZ extension stays invisible, as a root launched with `pi --no-extensions` does. nicobailon foreground children (v0.65.0 and later) run inside the parent process and never load global extensions, so they appear only when `subagents.defaultExtensions` or the agent's `extensions` lists the extension's absolute path (`~/.pi/agent/extensions/rimz.ts`). nicobailon's background runner loads global extensions unless the agent declares `extensions`. tintinweb's `extensions: false` and an allowlist that omits RimZ are deliberate opt-outs.

## Launch and resume

The descriptor declares these launch forms, pinned by `crates/rimz/src/agents/adapters/pi/tests/mod.rs::launch_resume_and_fork_argv_match_pi`:

| Form | argv |
| --- | --- |
| interactive | `pi`, then the preset args |
| with a prompt | `pi`, the preset args, `--`, then the prompt |
| resume | `pi --session <id>`, which restores a rollup-recorded session (a partial UUID also matches) |
| fork | `pi --fork <id>` |
| bare `--resume` | the native picker, `pi --resume` ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#cli-and-environment)) |
| manual compaction | `/compact`, with no instruction argument |
| permission mode, turn cap | none |

Pi takes text into a running turn with Enter and queues it behind the turn with Alt+Enter, sent as its CSI-u form so Pi under Zellij does not read it as a newline; Escape interrupts ([message keys](../../reference/agent-support.md#message-keys)).

Pi has no permission system: Ask, Auto (the default), Plan, and Yolo map to Yolo without flags, while Auto-approve joins the Yolo group (`AutoApproveSupport::RunsAsYolo`), keeping recorded mode `auto-approve` with no flags and warning that auto-approve runs as yolo on `pi`. A Pi seat recorded `auto-approve` caps its children at `auto-approve`, and a Pi child under an `auto-approve` parent clamps to `auto-approve` (while still launching without flags); under any other parent mode RimZ cannot restrict a Pi child through permission-mode ceilings ([permission modes](../../reference/agent-support.md#permission-modes)).

Profile presets render through `PresetMatchers`, pinned in `crates/rimz/src/agents/conformance.rs`:

| Preset | Rendered as |
| --- | --- |
| `model` | `--model <value>` |
| `effort` | `--thinking <value>` |
| `fast` | `RIMZ_LAUNCH_FAST=1`, no argv ([Fast mode](#fast-mode)); forced off removes the key like auto, silently |
| `system-prompt-file` | `--system-prompt <text>`, the file's contents as one argument |
| `auto-compact` | skipped with a warning at launch |

The full replacement prompt is visible in the process argv, so RimZ refuses a text over 120 KiB before exec (`crates/rimz/src/harness/prompt_compose.rs::TEXT_PROMPT_LIMIT`). A Markdown agent definition that names no effort launches Pi at `xhigh` (`DEFINITIONS`).

A definition's typed tools list resolves from the launched chain, then the final kind's base, and renders once for Pi through `DefinitionTools::Optional`. The [tool mapping](../../reference/definitions.md#tools-to-provider-arguments) emits one ordered, deduplicated `--tools` list, warns for dropped names and unenforced restrictions, and uses `--no-tools` for an empty or all-dropped list. `Skill` is never a `--tools` name: `render_definition_tools` keeps it, flagless, only beside `Read` or `Bash`, since Pi lists skills in the system prompt only while `read` or `bash` is enabled (`dist/core/system-prompt.js`, Pi 1.9.1), and drops it otherwise. A supplied list without `Skill` appends `--no-skills`. An absent list adds no flag. With [code mode](../../reference/agent-support.md#code-mode) on, `codemode` ends the mapped list, a list that maps to no Pi tool renders `--tools codemode` instead of `--no-tools`, and an absent list renders `--tools +codemode`. With code mode forced off, `codemode` joins the last exclusion list on the final argv, spelled `--exclude-tools` or `-xt`, `--` passthrough included, or renders `--exclude-tools codemode` when there is none (`crates/rimz/src/agents/definition.rs::CodeModeSwitch::exclude_off`, run by the process compiler after the passthrough joins the args). Pi takes no `--exclude-tools=list` form. This is needed since settings `defaultTools`, MCP activation, and session restore can turn it on with nothing on argv. RimZ adds Pi's MCP entries to a rendered list, and turns a rendered `--no-tools`, which disables MCP too, into a list of those entries alone, unless the arguments switch the server off with `--no-mcp`, `--no-extensions`, or `-ne` ([RimZ's MCP server](#rimzs-mcp-server)). A supplied list without `AskUserQuestion` or `ask_user_question` removes the rpiv question tool.

A plain resume or fork passes neither `--model` nor its dependent `--provider` flag: Pi restores the session's provider and model instead of resolving the launch's requested name again. The launch reminder makes no model claim and `RIMZ_AGENT_MODEL` stays unset, while the launch record keeps the requested name. An explicit model override still takes precedence.

### Launch reminders

Launch reminders ride the extension, because Pi's additive flag drops the user's file: any `--append-system-prompt` replaces the discovered `APPEND_SYSTEM.md` instead of adding to it ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#cli-and-environment)). `append_system_text_channel` returns `SystemTextChannel::ExtensionEnv`, and the launch exports the rendered text as `RIMZ_LAUNCH_REMINDERS` (`crates/rimz/src/harness/launch.rs`). It is always exported for Pi, empty when there is no reminder, so a parent's value never reaches a child launch.

The first extension instance in a process moves the text into a `globalThis` marker and deletes it from `process.env`, so tool subprocesses and child Pi processes never inherit it. The primary session's `before_agent_start` handler returns `systemPrompt` with the reminders appended to the prompt Pi built, `APPEND_SYSTEM.md` included. In-process children get none. A Pi that passes no `systemPrompt` to the event, or an extension that predates the channel, launches without reminders.

### Fast mode

`PI_DESCRIPTOR` uses `FastSwitch::ExtensionEnv`: `LaunchSpec::fast_args` succeeds with no argv, so finalization and relaunch retain fast in the launch record without a skip warning. `crates/rimz/src/harness/launch.rs::compile_agent_process_with_extra_env` sets `RIMZ_LAUNCH_FAST=1` only for this switch with effective fast on. Every other launch of every kind removes the key and lists it in `unset`, so a nested RimZ launch never inherits its caller's policy. Records written before Pi supported fast remain off until a launch explicitly requests it.

The extension's `before_provider_request` handler returns a shallow copy of a non-null, non-array object payload with `service_tier: "priority"` when `RIMZ_LAUNCH_FAST` is exactly `"1"`, Pi is at least 0.57.0, and `FAST_ROUTES` admits the current model: its provider is `openai` with api `openai-responses`, or `openai-codex` with api `openai-codex-responses`, and its exact id is in that route's own list. It leaves other routes, including `pi-virtual` and OpenAI Completions, untouched. An admitted request overwrites an existing `service_tier`; otherwise the handler returns `undefined`, including on an exception. Pi runs handlers in order and a returned payload replaces the previous one (`dist/core/extensions/runner.js`, Pi 1.9.1); the hook dates to [0.57.0](https://github.com/earendil-works/pi/blob/v1.9.1/packages/coding-agent/CHANGELOG.md).

Unlike launch reminders, fast stays in `process.env`: each in-process session and each child Pi process that loads the extension applies the gate to its own current model, on every request. Cache warming goes through the same hook and carries the tier too. The envelope reports `fast` alongside `model`, including `false` on an unsupported model or Pi below 0.57.0. `PiHookPayload` and `pi_observed_context` project it to `AgentContext.fast`, overriding the launch-record badge; an older extension's absent field leaves the fallback intact. This is requested policy, not evidence of the delivered tier. Native child rows retain the reading but do not draw a fast badge.

`FAST_ROUTES` lives beside the gate in `extension.ts`, and each route lists only the ids its own evidence covers; [model upgrades](../../contributing/model-upgrades.md#pi-fast-capable-models) names that evidence. `openai-codex` lists the ids the Codex catalog advertises with priority. `openai` lists the ids with an OpenAI Fast price, so it leaves out `gpt-6-sol`, which Codex advertises but OpenAI publishes no Fast price for, and adds `gpt-5.4`, `gpt-5.5`, and `gpt-5.3-codex`, which neither Codex's catalog nor Pi's `openai-codex` models carry.

### Long prompt cache

Pi's `LaunchSpec::long_cache_env` declares `PI_CACHE_RETENTION=long`. `crates/rimz/src/harness/launch_plan.rs::compile` requests it when `harness.cache_keepalive` is on and the seat's declared keep-warm horizon resolves through `crates/rimz/src/config/effective.rs::ConfiguredSeat::declared_horizon`, excluding launched children. A `while`-only rule uses the ping cap; the current board stage and observed TTL are deliberately not launch gates, since the stage can reopen and the long write is what meets the usual TTL floor. Nothing new is stored, and a policy change takes effect on the next launch or restart.

The process compiler sets the pair only if the key is absent or RimZ-owned, and stamps `RIMZ_LONG_CACHE_ENV=PI_CACHE_RETENTION=long`. A key set in granted project `[[agents]]` env or home definition `env` is always user-owned, even when an inherited marker matches its value. Otherwise, ownership requires both a marker naming the key and its current value matching the marker's value, split at the first `=`. Every launch, of any kind, removes an inherited RimZ-owned pair it does not request; user-owned values are untouched. A launch that does not set the marker removes it and lists it in `unset`.

The compiler sees ambient, account, trusted `[[agents]]`, and home definition environment, not shell-rc-only exports; its assignments run after rc. Pi's `auth.json` credential `env` can override process env. Native Pi children inherit the retention, including in-process subagents and shell-tool launches; on an Anthropic API key, one-hour writes cost about 2× base input rather than 1.25× for five minutes ([user configuration](../../guide/configuration.md#keep-warm)). The extension does not mutate or strip either variable.

### Modes the extension cannot see

`--no-extensions` disables discovered extensions, so a session started with it feeds RimZ nothing. An explicit `-e` path still loads ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#extensions)). `-p` and `--mode json` run extensions without a UI: the extension stamps `has_ui: false`, so the questionnaire raises no ask, and rpiv 2.16.0 removes `ask_user_question` in `before_agent_start` (returning `no_ui` on a direct call). RPC mode forwards no dialog waits.

## Context and transcript

Pi's live context needs no transcript read (`transcript_tail_context: false`). `decode_hook` and `pi_observed_context` project the `Call` reading declared in the `pi` row of [adapter.md](./adapter.md#context-reading-decision-table) and the shared [author rules](./adapter.md#context-reading-author-rules) from the latest non-zero-input call split (`input_tokens`, `cache_write_input_tokens`, `cache_read_input_tokens`, `output_tokens`) alongside `context_window`, ignoring Pi's output-inclusive `total_tokens` and `context_pct` wire fields. `pi_observed_context`, which `observe_context` also calls, builds an `AgentContext` from the same envelope: `session_name`, `model_id`, `model_provider` (the envelope's `model_provider`), `sub_provider` (the envelope's `provider`), `effort`, `tokens` (window and the marked `Call` reading or `session_compact` clear), `cost`, the rate-limit windows, and `last_cache_write`. It sets `cost` only for a total above zero, and returns nothing for an envelope that carries none of these fields. A provider-only envelope is context evidence. A changed `sub_provider` clears the sidecar's old rate-limit windows unless the same observation supplies replacements; an unchanged or absent provider alone leaves them intact. A model change whose observation omits `model_provider` clears the prior `model_provider`. `PiAdapter::inherit_model` reads `model_provider` alone (never `sub_provider`), joins `provider/id`, and refuses when a model is held without a selected provider. A virtual model selection can therefore be reported before an assistant message names the physical provider, and children inherit the selected router rather than the last physical provider.

The extension pushes a value change immediately on `model_select`, `thinking_level_select`, `session_info_changed`, `turn_end`, and `after_provider_response`. `message_update` fires per streaming delta, so `pushMessageUpdate` feeds it at most once per second per session, and only when the rounded gauge or the running cost differs from the last push. A change inside the second is sent by a trailing timer.

### Prompt-cache retention

An unoverridden keep-warm launch requests the one-hour cache through `PI_CACHE_RETENTION=long`, making its Anthropic cache writes report `1h`; an ordinary launch leaves Pi's default retention unchanged. Observation, not the requested environment, still decides the live lifetime.

The extension hydrates the newest write while walking `getBranch()` at session start, updates it on `turn_end`, and recomputes it on `session_tree`. Only assistant usage with `cacheWrite > 0` counts: missing `cacheWrite1h` is `unsplit`, a count at least as large as `cacheWrite` is `1h`, and anything smaller (including a mixed write) is `5m`. Pi's Anthropic Messages route turns a missing split into zero, so that case conservatively reads as five minutes. Read-only requests keep the last write.

The value rides every subsequent envelope; a value-only envelope is context evidence. An absent or unknown wire value leaves the stored observation unchanged. An older installed extension sends no key, so the agent uses settings, defaults and the fallback until its hooks are updated with `rimz hooks install pi` or the managed-source upgrade flow. Switching to a branch with no write, or away from an Anthropic model, deliberately keeps the prior observation until another write arrives ([lifetime resolution](../../guide/configuration.md#idle-compaction)).

### Cost accrual

The extension keeps two cost buckets per session, and `total_cost_usd` is their sum:

| Bucket | Adds | When |
| --- | --- | --- |
| call cost | assistant and tool-result `usage.cost.total` | each `turn_end` |
| | the compaction entry's cost | `session_compact` |
| | the branch-summary entry's cost | `session_tree`, a subscription the extension does not forward |
| standalone cost | every `type: "usage"` entry on the branch, recomputed from `getBranch()` | before each `turn_end` and settle feed |

Only positive costs count. The standalone bucket is recomputed, never added to, so repeat scans do not recount an entry. Hydration runs at `session_start`, once per session id regardless of `reason`: it walks `getBranch()` for every cost-bearing entry, the latest post-compaction assistant usage split, and the session name; `session_tree` rehydrates the branch's latest post-compaction usage split (dropping cached usage when the new branch ends on a `compaction` or has no post-compaction assistant usage). Both CLI `pi --session <id>` (which fires `session_start` with `reason: "startup"` at Pi 1.9.1) and in-process `/resume` (`reason: "resume"`) therefore start the resumed row with the session's full cost.

The settled transcript walk can only raise the row's cost. On a turn end, `crates/rimz/src/hook_drain/lifecycle/context.rs::supplement_realtime_cost` resolves the session file by its UUID and prices it through `parse_spend`. It skips the walk when the file's stat is unchanged and the row already has a total, and it keeps the live total when the transcript sum is not higher. `AgentContextRecord::merge_observed` accepts a pushed total only when it is not lower than the stored one. The row therefore shows the higher of the two figures. They differ when an entry has no direct cost: the transcript walk prices it from the price book, and the extension counts nothing for it.

### The conversation stream

`transcript::parse_messages` keeps `message` entries with role `user` or `assistant`. It takes their text from a string or from `text` blocks joined by newlines, and passes user text through `sanitize_user_prompt`. It unwraps a `<user_query>` wrapper and balanced `<pasted_content id=…>` envelopes, peels RimZ's `<system_reminder>` and `<previous-attempt-failure>` blocks, and drops a message left empty or still carrying a control tag. A RimZ message's `Type:` header stays in the text, which is where `agents history` reads each turn's sender and finds the keepalive turns it folds. Thinking, tool calls, tool results, summaries, and extension records stay out. `agents history`, reply streaming, and every transcript-backed consumer read this stream.

## Account and balance

`PiAdapter::probe_account` and `probe_account_usage` read `auth.json` under `config_home(login_env)`: the login environment's non-empty `PI_CODING_AGENT_DIR`, else `$HOME/.pi/agent` ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#auth-file)). Without either home variable, there are no credentials or inputs stamp. The arms and their cache times are in [providers.md](./providers.md#the-out-of-band-probe).

| Condition | `probe_account` result |
| --- | --- |
| `auth.json` missing, or an empty map | `LoggedOut` |
| any other read error | `Unavailable(ReadFailed)` |
| the file does not parse | `Unavailable(UnparseableOutput)` |
| selected credential `type: "oauth"` | `Found`, `metered: Some(true)` |
| selected credential `type: "api_key"` | `Found`, `metered: Some(false)` |
| any other type | `Found`, `metered: None` |

The probe selects one credential. It takes the newest session candidate (`crates/rimz/src/agents/adapters/pi/account.rs::resolve_provider_from`): a `.jsonl` file directly inside a session root or one directory below it, ordered by `(mtime, path)` with the greater path winning a tie. When its first line names a non-empty string `parentSession` that is an absolute path to a regular file (following symlinks), the parent's tail decides the provider; otherwise its own tail does. Header parsing is capped at 1 MiB. The read is one hop: the parent's header is never read. The depth limit excludes [nicobailon's nested runs](../../externals/agent-adapter/pi-reference.md#nicobailon-pi-subagents), including older releases without parent headers; reading [tintinweb's sibling children](../../externals/agent-adapter/pi-reference.md#tintinweb-tintinwebpi-subagents) through their parent keeps the child from selecting its own provider. Forks and clones carry the same header and follow the same rule.

The deciding file's provider is the last non-empty nested `message.provider` in its 64 KiB tail, or, only when that tail has none, the last non-empty top-level `provider` on a `model_change` entry. An assistant's provider wins even over a later `model_change`, so once a session has an assistant row, a virtual model's selection does not replace its physical provider (a probe before that row is a limit below). A `usage` entry's top-level provider never counts. The resolver returns `Named` for that provider. If the newest candidate names nothing and has no usable parent, it walks older candidates, each through its own usable parent, returning `Fallback` for the first provider found. At most 32 candidates, including the newest, are read. Exhausting the bound, finding no candidate, or reading a provider-less usable parent of the newest gives `Silent`. It never reads a child's own tail after a usable parent. An empty, torn, or non-JSON first line names no parent, so the candidate's own tail decides.

A listed provider selects its credential; a named but unlisted provider is an unlabeled, unmetered API key. `Silent` selects the sole credential when there is one, otherwise it leaves plan, metering, and provider unknown. `Fallback` is provisional when two or more credentials exist, as is that undecided `Silent` answer. The dashboard draws an undecided panel's header and stats without a plan label or bar. The plan names a listed credential (`Anthropic OAuth`, `OpenAI API Key`), the raw provider id rides `sub_provider`, and `auth.json`'s mtime is `credentials_updated_at_ms`. The account also carries each listed credential's classification in `credentials`, without nested alternates. Only two OAuth providers carry a quota scope: `anthropic` (`anthropic/oauth`) and `openai-codex` (`openai/oauth`). Pi's `openai` OAuth login stays `OpenAI OAuth` and metered, with no scope.

Scoped panels retain these credential labels rather than replacing them with the backing provider's cached tier; the usage cache only fills an empty plan ([plan precedence](./providers.md#producer-aggregation)).

Because the answer follows the newest candidate, Pi reports an inputs stamp (`AccountCapability::account_inputs_stamp`, `crates/rimz/src/agents/adapters/pi/account.rs::inputs_stamp_from`), and a cached record whose stamp moved re-probes behind the 10-second retry floor instead of waiting out the 10-minute TTL ([providers.md](./providers.md#the-out-of-band-probe)). The stamp is a SHA-256, truncated to 64 bits, over `auth.json`'s presence and mtime, each session root's mtime (`pi_session_roots(login_env)`: the login's `PI_AGENT_DIR`, else `PI_CODING_AGENT_SESSION_DIR`, else `sessions/` under `config_home(login_env)`), and the name and mtime of each directory directly inside a root. Pi creates a session file at the session's first message, which moves its directory's mtime, while an append moves only the file, which the stamp leaves out. So a new session, a login, a logout, and an OAuth token refresh re-probe within seconds. A child spawn can still move the stamp; the re-probe reads the child through its parent. A provisional answer re-probes after the same 10-second floor even when the stamp is unchanged, until the deciding session names a provider. A settled answer still waits for the TTL or the next stamp move after an append-only model switch, resume, or concurrent-session change. Each probe reads the deciding file's entries present at that instant. Seven accepted limits:

- A new session on a virtual model records the provider its `model_change` lists, treating an unlisted name as an unlabeled API key, even when the model answers on another provider.
- A fork, clone, `rimz agents fork` (`pi --fork`), or `/new` carrying a usable parent reports its parent's provider, so a provider switch made inside a fork is not seen.
- A persisted tintinweb child of an in-memory parent (`pi --no-session`) has no `parentSession` and speaks for itself.
- A session whose parent file is gone, relative, or not a regular file speaks for itself.
- A persisted nested tintinweb child (`persist_session: true`, opt-in) speaks for the outer child, one hop up, not the original user session.
- A user session two or more directories below a root, such as `--session-dir ~/.pi/agent/sessions/a/b/`, is not a candidate. One directory down (`sessions/work/`) still counts. Pi's own `/resume` does not list the deeper session either.
- Two directory changes inside one filesystem timestamp tick can read as one.

The usage probe selects the same way unless its caller names an exact credential through `AccountCapability::probe_account_usage_for`. An undecided login reads nothing. A read requires an OAuth credential with a non-empty, unexpired access token. It hands an `anthropic` token to Claude's usage fetcher and an `openai-codex` token, with its `accountId`, to Codex's, so each backing provider's normalization applies ([providers.md](./providers.md#per-provider-mapping)). An API key, an expired token, or any other provider (Pi's `openai` OAuth login included) settles as a no-credentials result, not as a failure to retry. The usage identity's account key is the `accountId` for the `openai/oauth` scope, else a SHA-256 of the refresh token (or the access token) under the domain `rimz/pi-oauth-account-key/v1`. Unmetered API-key logins get the API spend row ([providers.md](./providers.md#paid-and-api-rows)).

The extension also captures windows from `after_provider_response` headers. For each prefix it reads `-used-percent`, `-window-minutes`, and `-reset-after-seconds`, and keeps a window that has a used percentage or a reset:

| Header prefix | Default duration |
| --- | --- |
| `x-codex-primary`, `anthropic-ratelimit-unified-primary`, `-5h`, `-five-hour` | 300 minutes |
| `x-codex-secondary`, `anthropic-ratelimit-unified-secondary`, `-7d`, `-seven-day` | 10080 minutes |

A response with any such window replaces the captured set, tagged by its header family: `x-codex-*` is `openai-codex`, and `anthropic-ratelimit-unified-*` is `anthropic`. Headers do not change the envelope's `provider`; only events that name a provider do. Windows ride only on envelopes whose provider matches that tag. When a router switches providers, its new windows wait until an assistant message names the matching physical provider at `turn_end`. `PiRateLimitWindow::to_domain` publishes each window as `WindowSource::BestEffort`.

## Cost

Full-history spend rides the shared spend pass ([spending.md](./spending.md#cost-history)). `pi_session_roots` picks the roots from the login environment: `PI_AGENT_DIR` (RimZ's comma-separated test override, not a Pi variable), else `PI_CODING_AGENT_SESSION_DIR`, else `config_home(login_env)/sessions`. Without a home or a session-root override, the roots are empty. `spending_sources` walks `**/*.jsonl` under each root. Pi writes one `<ISO-timestamp>_<uuid>.jsonl` per session under `--<cwd-with-dashes>--/`, and `spending_session_id` takes the UUID after the last `_`. The walk is recursive, so nicobailon child sessions, which Pi writes below the parent's session directory, are counted, as are tintinweb children that persist their session (top-level children persist by default since 0.17.0). The [account lookup](#account-and-balance) reads a top-level child through its parent and excludes nested nicobailon runs as candidates; the spend walk deliberately includes both. `hook_env_keys` carries both root variables into the hook apply worker, so the settled walk reads the same files.

`spend::parse` takes the session header's `cwd` from the first line as the entries' origin, and the resume cursor keeps it for appended lines. It counts five shapes:

| Entry | Usage read from | Model for price-book fallback |
| --- | --- | --- |
| `message`, role `assistant` | `message.usage` | `responseModel`, else `model` |
| `message`, role `toolResult` | `message.usage` | none |
| `compaction`, `branch_summary` | top-level `usage` | none |
| `usage`, every kind (cache warming included) | top-level `usage` | top-level `model` |

A present non-negative `usage.cost.total` is authoritative, zero included, which is the usual figure under a subscription login. Without one, a token-bearing entry with a model is priced from the price book. An unpriced model contributes its tokens at zero and joins the price chase, and an entry with no model contributes tokens only. Any excess of `totalTokens` over the itemized parts is folded into output. Token and cost fields accept JSON numbers or numeric strings, and a malformed nested value reads as absent instead of dropping the entry. `spend::parse` sets a provider-namespaced `dedup_key` (`pi:<id_len>:<id>:<timestamp>`) on every usage-bearing entry carrying a non-empty `id`, so copied entries in files created by Pi 1.9.1 `SessionManager.forkFrom` or `createBranchedSession` ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#session-jsonl)) count once across files while entries without an `id` stay unkeyed and keep counting. A source entry that compacts into the day rollups before its session is forked leaves no key behind, so its copy counts again ([spending.md](./spending.md)). On `assistant` message entries it also passes `usage.output` and `message.durationMs` through `response_timing` for the per-model `tok/s` figure ([spending.md](./spending.md#response-timing)); `toolResult` `durationMs` measures tool execution and is ignored.

Historical tool statistics count the `toolCall` blocks inside the assistant entry that owns the usage. The extension's `tool_call` traffic is not a durable record and is never counted. Live, every `tool_execution_end` name feeds the session's tool map.

## Known gaps

`rimz coverage --wiring` prints the declared concern grid ([adapter.md](./adapter.md#declared-coverage)). The gaps below have a reason worth recording.

- Shared accounts read the same sessions through the `sessions/` link, so the newest session drives backing-provider selection for every shared account. Another account's session can change the displayed provider, and a new session moves all their inputs stamps. Pi sessions do not record which account wrote them.
- An exported `PI_CODING_AGENT_SESSION_DIR` overrides every account's session root regardless of history mode. Spend discovery deduplicates identical paths with named logins first, so those sessions can be attributed to a standalone pool instead of the default pool. Pi's `settings.json` can also set `sessionDir`, but RimZ does not read that setting for spend discovery.
- Pi has no native tool-permission policy or questionnaire. A permission-gate extension's dialog raises a generic question wait on Pi 0.84.4 and later, with no permission kind. `rimz answer --text` types the text and presses Enter in the dialog ([Answering](#answering)); no run against a live `select` or `confirm` dialog confirms what that does.
- Subagents stay partial: nicobailon foreground children stay invisible until the user lists the extension path for them, and a reused child row keeps its first verdict.
- Launch reminders and fast each need an extension that implements them: `pi --no-extensions` runs without either, and an older extension can lack one or both. Fast also needs Pi 0.57.0 or newer; missing or stale extensions never refuse a launch, and `rimz start` offers to refresh a changed managed extension.
- A project not allowed the requested tier gets OpenAI's 400 on each request. RimZ does not retry without the tier; relaunch with `--no-fast` to drop the request.
- Pi prices fast usage only when the response reports the tier; an omitted tier or `default` stays at the standard price. Pi stores no delivered tier on assistant messages, so RimZ's token-fallback pricing and per-turn fast marks in `rimz agents attribution` do not count Pi turns as fast.
- Idle stays partial because the shared concern also covers an idle-timeout notification nudge, which Pi does not expose. Pi's own `agent_settled` boundary is wired.
- A run whose setup fails after `before_agent_start` may never fire `agent_settled` ([pi-reference.md](../../externals/agent-adapter/pi-reference.md#extension-events)), and RimZ then receives no turn end for it.
- Background tasks, background shells, and remote control are unsupported. Pi has no native background-task signal and no remote-control surface.
- Older Pi releases lose features instead of failing. Without `getBranch()` there is no resume hydration, before 0.80.4 the turn ends at `agent_end`, and before 0.84.4 extension dialogs raise no wait.
