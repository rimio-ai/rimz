# OpenCode adapter

This page maps OpenCode 2 onto RimZ's types: the plugins RimZ installs, the events they forward, launch and resume, the context gauge, the transcript, the account, and cost. The provider-neutral agent model is in [model.md](./model.md) and the integration layer in [adapter.md](./adapter.md). Accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md). The upstream protocol, based on OpenCode 2.5.1 with retained earlier version pins, is in [opencode-reference.md](../../externals/agent-adapter/opencode-reference.md).

RimZ supports OpenCode 2 only. `crates/rimz/src/agents/adapters/opencode/mod.rs::OpencodeAdapter` declares a 2.0.0 floor through `min_version`. RimZ authors the whole wire: an in-process TypeScript plugin flattens OpenCode's hooks and bus events into a snake_case envelope that RimZ owns. A payload drift is therefore a RimZ bug in the plugin, never an upstream one.

## Files

| File | Owns |
| --- | --- |
| `crates/rimz/src/agents/adapters/opencode/mod.rs` | The `static AgentSpec` (`OPENCODE_DESCRIPTOR`), the declared coverage, the hook catalog (`OPENCODE_HOOKS`), `decode_hook`, the managed install, system-prompt delivery and native delegation denial in one env hook, and `context_window_for` |
| `crates/rimz/src/agents/adapters/opencode/index.ts` | The server half: activation, root and child classification, the event mapping, the gauge, launch reminders, serialized feeds, and cleanup |
| `crates/rimz/src/agents/adapters/opencode/tui.ts` | The shared-service client half: route and tab sampling, snapshots, native events and asks, usage hydration, and serialized feeds |
| `crates/rimz/src/agents/adapters/opencode/payloads.rs` | `OpencodeHookPayload`, the typed envelope, and its tolerant parse |
| `crates/rimz/src/agents/adapters/opencode/database.rs` | Database discovery, the logical stat, read-only SQLite access, and credential loading |
| `crates/rimz/src/agents/adapters/opencode/account.rs` | The OpenCode `Config` for the shared delegated-account probes |
| `crates/rimz/src/agents/adapters/opencode/go_usage.rs` | The [Go usage](#go-usage) read: the URL override's trust check, percentage-only 5h, 7d, and month windows, and best-effort tier enrichment |
| `crates/rimz/src/agents/adapters/opencode/transcript.rs` | Transcript reads, the assistant-page cursor, and the final message |
| `crates/rimz/src/agents/adapters/opencode/spend.rs` | The spend parser |
| `crates/rimz/src/agents/adapters/opencode/session_step.rs` | Strict model matching, the private helper lease, and session create or switch |

Only the registry reaches `OpencodeAdapter`. The modules above stay private to the adapter directory, except `go_usage`: it is visible to `crate::agents` so that `crates/rimz/src/agents/delegated_account.rs::probe_account_usage` can call it.

## The plugin

### Install

The bundle contains `index.ts` and `tui.ts`, with no package manifest. `RIMZ_OPENCODE_PLUGIN`, when nonempty, names the bundle directory, otherwise `<config>/opencode/plugins/rimz`, where `<config>` is `XDG_CONFIG_HOME` or `~/.config`. Paths resolve from the process environment, not the login environment. Each file's first line carries `_rimz_managed`; ownership follows that marker:

- Install preflights both targets and the legacy path before writing changed files atomically. Unmarked files and symlinked targets or bundle directories refuse with their paths.
- With no override, install removes a marked legacy `<config>/opencode/plugin/rimz.ts`, which otherwise shadows the new server half. An unmarked legacy file refuses with a move-aside fix. Preview shows both sources and the legacy removal.
- Installed means both files are marked and no legacy file shadows them. A stale, partial, or legacy-only owned install offers a refresh; doctor reports a partial or legacy-only install as missing.
- Uninstall removes only marked files and removes the bundle directory only if empty. Foreign siblings survive. The override never modifies the default install.
- Wiring inputs include both files, the legacy path when applicable, and the bundle directory, so admission notices creation, deletion, and replacement.

`OpencodeManagedIntegration::install_blocker` refuses install and preview when the located `opencode` reports a version below the floor (see [Launch and resume](#launch-and-resume)).

### Server activation

OpenCode calls the plugin's `setup(ctx)` from its default export, `{ id: "rimz", setup }`. Setup does nothing unless `RIMZ_WORKSPACE_ID` is nonempty, the process argv carries no `--service` (see [Process identity](#process-identity)), and an executable `rimz` resolves (`RIMZ_BIN`, otherwise the first `rimz` on `PATH`). A second setup on the same context returns the same activation, from a `WeakMap` keyed by context. Each activation keeps its own session, child, model, agent, form, gauge, and hook-context maps. It registers the session `prompt` and `context` hooks and the tool `execute.after` hook, and it consumes `ctx.event.subscribe`.

The plugin classifies each session as a root or a child. `session.created` classifies by its `parentID`. A session first seen through another event or hook is classified through `ctx.session.get({sessionID}).parentID`, which covers a plugin reload and events that arrive before the creation event. A failed lookup leaves the session unclassified, and the plugin drops its events instead of crediting them to the root. The plugin also drops events from another `location.directory` and events for the `global` session.

Each envelope goes to RimZ as one `rimz hooks feed --source opencode` child, which reads the JSON line on stdin. Each child starts only after the previous one exits, because the envelope carries no timestamp and ingress order is the order children commit: unchained, a reply could commit ahead of its own ask, and the late keyed ask would then hold until a turn boundary. The plugin discards the child's stderr, and its stdout everywhere but a root `tool_after` ([Hook context](#hook-context)). Every envelope carries the session id, the session directory as `cwd` and `worktree_path`, and the remembered title, version, model, effort, display name, window, and token split. The decode into `crates/rimz/src/agents/adapters/opencode/payloads.rs::OpencodeHookPayload` (through `crates/rimz/src/agents/payload.rs::decode_or_default`) is tolerant: a field of the wrong type degrades the whole envelope to an empty record.

An active plugin claims `RIMZ_LAUNCH_AUTO_APPROVE` once per process into its own `globalThis` symbol and deletes the environment key; only the value `1` enables it. While enabled, every `permission.asked` gets one `ctx.permission.reply({sessionID, requestID, decision: "once"})`, deduplicated by request id for the activation. This includes child sessions and other directories, ahead of the forwarding filters. A forwarded ask waits for its feed child to close before replying, without holding up event delivery; ingress append order therefore puts `permission_ask` before `permission_replied`. Unforwarded asks reply immediately. A not-found reply means another client already answered; other failures log only to stderr and leave the native prompt available. The reply API and not-found tag follow [OpenCode 2.2.5](https://github.com/anomalyco/opencode/blob/v2.2.5/packages/plugin/src/promise/permission.ts).

Inert setup paths leave the marker untouched and answer nothing. An older marked plugin still counts as installed but does not auto-reply; `rimz hooks install opencode` refreshes it. Without an executable RimZ, the native frontend keeps its permission prompt instead.

Cleanup runs when OpenCode disposes the activation. It aborts the subscription, sends `session_ended` with reason `dispose` for every root, disposes the hook registrations, and waits at most 1.5 seconds for the feed chain, the pending permission replies, and the disposals to settle. Every handler checks for disposal again after each `await`. A handler that throws does not end the subscription. Pane liveness and the reaper cover a crash, where no cleanup runs ([instances.md](./instances.md#session-death)).

### Process identity

RimZ launches OpenCode with `--standalone`, so the TUI starts a private `opencode serve` child that inherits the pane environment, and the plugin runs in that child ([reference](../../externals/agent-adapter/opencode-reference.md#opencode-2-plugins-and-runtime)). The plugin sets `RIMZ_AGENT_PID` to its own `process.ppid` in each feed child, which names the TUI. `crates/rimz/src/hook_drain/owner.rs::attach_agent_owner` stamps that pid, with its process-start token, as the session's `RuntimeOwner`, which feeds the reaper and every same-instance proof ([instances.md](./instances.md#session-death)). Before the first hook, a fresh RimZ launch records the exec wrapper as the owner (`crates/rimz/src/cli/agents_cmd/exec.rs::attach_own_launch_pane`), and the first hook replaces it with the TUI. A resume attaches the provider pid it spawned before any hook fires ([instances.md](./instances.md#binding-a-session), step 2).

The server half stands down in OpenCode's shared background service, `opencode serve --service`. The first client to find no service spawns it with that client's environment ([reference](../../externals/agent-adapter/opencode-reference.md#opencode-2-plugins-and-runtime)). That environment cannot identify subsequent clients, so only the client half reports their conversations. The private `serve --stdio --port 0` child of a standalone TUI keeps the server half. Process detection recognizes both `opencode` and `bun` (`process_names`).

### Client activation

`crates/rimz/src/agents/adapters/opencode/tui.ts` activates only with `RIMZ_WORKSPACE_ID`, an executable RimZ, and `service.restart` in `ctx.keymap.commands()`, read after app initialization. Explicit `--standalone` is inert. Until that command appears, the client subscribes to no events and reads no session data. A 200 ms sampler follows `ui.router.current()` and exact session IDs from `ui.tabs.list()`. Session maps are evicted when a session is neither selected, tabbed, nor holding a forwarded ask; per-step maps clear on departure and step completion.

Each feed carries the TUI's own `process.pid`, its pane and room environment, and empty inherited launch-identity values: every `RIMZ_AGENT_*` except the overwritten PID, hook owner kind, run, workflow, team, launch group/ordinal, runtime environment, and loop task. Feeds are awaited one at a time. After waiting for an earlier feed, the client rechecks the route before stamping; a stale queued snapshot is dropped. A deletion end keeps the stamp of the session last reported on screen even after the route has left it.

Activation, session selection, and reconnect synchronize the selected session and its permission and form lists. A failed state read sends nothing and retries on the next sample. After bounded usage hydration, a bounded `client.session.active()` read gets the server's status rather than the asynchronously hydrated cache. The route is checked again: an unseen pending ask sends its stamped ask, an already-forwarded ask sends nothing, otherwise current status sends `client_idle` or `client_running`. These are state snapshots, not lifecycle edges ([model.md](./model.md)).

Background tabs forward asks and replies, unstamped. A forwarded request remains tracked after its tab closes, and its reply needs no cached session info. Replies normalize form answers in field order and forward the next pending ask. At activation and on `server.connected`, a sweep covers every tab and forwarded session except the one arrival covers. Each session gets a bounded sync of permissions and forms; the first pending unforwarded ask goes out unstamped. The sweep sends no snapshot except to clear a vanished forwarded background ask, preserving reconnect reconciliation without inventing a reply.

Deletion is handled before cache lookup, because upstream has already evicted the session. Deleting the session last reported on screen sends a stamped `session_ended`; deleting a session with a forwarded ask sends an unstamped end. Other deletions stay silent. Navigation, the home route, tab close, and cleanup alone send no end. Cleanup unsubscribes and drains feeds for at most 1.5 seconds; process liveness hides a dead client's rows.

## Events

The following table describes the server half. The client uses the same wire for the selected conversation, stamping `on_screen: true`, with these differences:

| Client event | Wire |
| --- | --- |
| Arrival or reconnect, no pending ask | `client_idle` or `client_running`, with `state_snapshot` set by decode |
| Activation or reconnect, unseen pending background ask | `permission_ask` or `question_ask`, unstamped; already-forwarded asks are not repeated |
| `session.inbox.enqueued`, user item only | `chat_message`, with `item.payload.text` |
| `session.execution.started` | `client_running`, only with no pending permission or form ask |
| `session.tool.success` or `failed` | `tool_after`; name joined from `session.tool.input.started` by message/tool ID, else cached tool content; unresolved names omitted |
| `session.deleted`, session last reported on screen or holding a forwarded ask | `session_ended`, stamped for the former and unstamped for a background asker; other deletions send nothing |
| Navigation or cleanup | None |

The client remembers step usage, model and agent selections without an envelope, forwards renames, execution terminals and compaction as below, and forwards permissions/forms and replies for the selected conversation or exact background tabs. It never emits child lineage; a child first seen on screen reports under its own native ID as a root.

| OpenCode event or hook | Wire event | RimZ effect |
| --- | --- | --- |
| `session.created`, root | `session_created` | `Registered`, then a metadata refresh |
| `session.created`, child | `SubagentStart`, with `parent_session_id` and the title as `prompt` | `SubagentStarted` |
| `prompt` hook, root | `chat_message`, with `prompt.text` | `TurnStarted` |
| `session.execution.started`, root | none | marks the root and refreshes metadata |
| `session.execution.succeeded` or `interrupted`, root | `session_idle`, with `plan_proposed` under the `plan` agent | `TurnEnded`, or `AwaitingInput` for `PlanApproval` |
| `session.execution.failed`, root | `session_error`, with `error_class` and `error_message` | `TurnEnded`, errored |
| `session.execution.*` terminal, child | `SubagentStop`, `is_error` on failure and `interrupted: true` on `session.execution.interrupted` | `SubagentStopped`, setting `subagent_outcome` to `Failed` on `is_error`, `Cancelled` on `interrupted`, else `Succeeded` |
| `session.step.started`, `ended`, `failed` | none | the gauge (see [Context gauge](#context-gauge)) |
| `session.model.selected` | none | the remembered model |
| `session.agent.selected` | none | the remembered agent |
| `session.renamed`, metadata refresh | `session_updated`, when the title changes | the session name, no lifecycle signal |
| `execute.after` tool hook, root | `tool_after`, with `tool_name` and `is_error` | `ToolUsed` |
| `session.compaction.started` | `session_compacting` | `Compacting` |
| `session.compaction.ended` or `failed` | `session_compacted`, `is_error` on failure | `CompactionEnded` |
| `permission.asked` | `permission_ask`, with `request_id`, the action as `tool_name`, the resources as `patterns` | `AwaitingInput` for `Permission` |
| `permission.replied` | `permission_replied`, with `request_id` and `reply` | a native answer and `AskResolved` |
| `form.created` | `question_ask`, with `request_id` and one question per field | `AwaitingInput` for `Question` |
| `form.replied` | `question_replied`, with `request_id` and answers in the form's field order | native answers and `AskResolved` |
| `form.cancelled` | `question_rejected`, with `request_id` | the native answer `(rejected)` and `AskResolved` |
| `session.deleted`, root | `session_ended`, reason `deleted` | `Ended` with `end_reason` `Deleted` |
| activation cleanup | `session_ended` per root, reason `dispose` | `Ended` with `end_reason` `Shutdown` |

`decode_hook` in `mod.rs` maps the wire event to the signal. The tool tables in `OPENCODE_DESCRIPTOR` count `shell`, `bash`, `edit`, `write`, `apply_patch`, and `patch` as mutating, and all of them except `shell` and `bash` as editing. On `session_idle` and `session_error`, `decode_hook` reads the session's last assistant message from the database as the final message (`crates/rimz/src/agents/adapters/opencode/transcript.rs::last_assistant_message`). The plugin sends no transcript path, so the observation names the newest database (`database::newest_file`).

### Hook context

Hook context reaches the model through the system text of its requests: a supervised run's warning and stop rungs ([deadline ladder](../harness/subagents.md#the-deadline-ladder)) and the [smart-compaction reminder](../harness/messaging.md#mid-turn-reminder). Every activation pipes a feed's stdout for a root `tool_after` and marks that envelope `reads_reply: true`. The shared-service client (`tui.ts`) discards the feed's stdout and never sets the field, so the feed claims nothing from it (`OpencodeAdapter::reads_hook_reply`), and a session on the shared service gets no mid-turn smart-compaction reminder. The feed claims due context on that event and prints it as `{"additional_context":"..."}`, the `HookContextReply::TopLevel` shape the spec's `hook_context` declares. The plugin keeps the newest context per session, and the `context` hook pushes it into `system` after the launch reminders on every primary request until a `session.execution.*` terminal event ends the turn. OpenCode rebuilds `system` for each request ([the context hook](../../externals/agent-adapter/opencode-reference.md#server-plugin-api)), so the context recurs instead of accumulating. Before it pushes, the hook waits up to 1.5 s (`RUNG_WAIT_MS`) for the session's last tool feed, which is chained behind every earlier feed; a reply later than that reaches the next request. A Code Mode call that backgrounds or times out runs its `execute.after` inside the job after the step has moved on, so its context is late the same way. Context that lands after its turn ended is dropped. Native child sessions send no `tool_after`, so they take none. The context does not ride the tool result: `execute.after` can replace it, but OpenCode truncates the output after the hook, and an error or a Code Mode inner call carries no text the model reads, so claimed context would be lost there.

### Sessions

Registration is lazy (`registers_lazily`). Without a requested model, a fresh OpenCode TUI creates its session at the first prompt, so `session.created` and `session_created` arrive only then ([reference](../../externals/agent-adapter/opencode-reference.md#opencode-2-cli-and-environment)). With a requested model, the [session step](#model-selection) creates the session before the TUI starts; its first `chat_message` adopts the card, since the TUI did not create that session and emits no creation event for it. Until the first prompt the pane renders as the idle row of [instances.md](./instances.md#before-a-session-binds). Restarting before that prompt starts fresh again, leaving an empty OpenCode session behind.

The adapter declares `SamePaneSessionPolicy::FollowLatest`. A plain full-TUI client's card follows the on-screen conversation, even when the previous conversation is still running. A background ask takes ownership until answered, then the on-screen row takes it back without another envelope ([instances.md](./instances.md#same-pane-ownership)). Managed standalone launches retain unstamped latest-root succession. The fresh-conversation rule never applies, because the wire does not say how a root was created and RimZ records no `Fresh` origin for it.

### Subagents

A child session reports only its start, its model, and its terminal execution. When a child's model first resolves or later changes, through a step or `session.model.selected`, the plugin sends `SubagentStart` again. The repeat sends no prompt, so the card keeps the original task and start time. The plugin clears a child's cached gauge on `session.compaction.ended`, `session.revert.staged`, and `session.revert.committed` before dropping the event, drops a child's prompt, tool, permission, form, and rename events, and gives it no launch reminder, so a child cannot move the parent's state or replay stale pre-compaction or pre-revert tokens on its terminal envelope. A deleted child is forgotten without a `SubagentStop`.

### Asks and plan approval

Permission and form asks raise waiting cards that keep their structured questions. `decode_hook` takes at most four questions from a form, retaining the total number of non-blank questions before that cap. Each question's text comes from the field's description, then its title, then its key, and its header from the field's title. The shared ask summary uses the first line of the first question, and the card adds ` +N` for all the other questions in the form, even beyond the cap. The form title is only a fallback when there are no structured questions. The adapter declares `native_ask_ui`, so attention goes to OpenCode's own dialog. Both asks carry `request_id` as their native key. A reply or cancellation records the native answer and emits `AskResolved` with that key. A parallel `tool_after` remains keyless and cannot clear the keyed wait, so attention, `rimz asks`, and parked-message holds last until its own reply or a turn boundary ([model.md](./model.md#waiting-and-asks)). An older payload without `request_id` produces a keyless ask or close. `rimz answer` is unsupported: RimZ has no mapped transport to answer OpenCode.

Plan approval is derived from the agent the plugin remembers. A root execution that succeeds or is interrupted while that agent is `plan` sends `session_idle` with `plan_proposed`, and `decode_hook` raises `PlanApproval`. The next prompt clears it. A Plan launch request maps to Auto and selects no agent (see [Launch and resume](#launch-and-resume)), so only a plan agent the user picks in the TUI raises the gate.

## Launch and resume

`OPENCODE_DESCRIPTOR.launch` supplies the base argv; the process compiler places a selected frontend after the program:

| Action | Argv |
| --- | --- |
| launch | `opencode --standalone [--auto] [--prompt <text>]` |
| resume | `opencode --session <id> --standalone` |
| mini launch | `opencode mini --standalone [args…] [--prompt <text>]` |
| mini resume | `opencode mini --session <id> --standalone [args…]` |
| compact | `/compact`, typed into the pane |

| Permission mode | Arguments |
| --- | --- |
| Ask, Auto, Plan | mapped to Auto, no flags: OpenCode's own permission rules; no agent is selected |
| Auto-approve, Yolo | `--auto` (`Auto-approve` records `auto-approve` and warns that auto-approve runs as yolo on `opencode`) |

An unset mode defaults to Auto through the common [permission settlement](../../reference/agent-support.md#permission-modes). The recorded mode is the mapped request, not a reading of OpenCode's configuration or an in-session switch.

Select mini with `harness: opencode-mini`, `rimz agents opencode-mini`, `rimz subagents opencode-mini`, or `--harness opencode-mini` (paired with `--model` or `--tier` on a fresh launch, or alone on resume). The registered variant belongs to kind `opencode`, uses `agents/opencode.md`, and contributes leading `mini` args before presets, permissions, tools, and raw args. Definitions retain its typed variant beside the canonical kind. Relaunch derives it from the current definition, the bare runtime's stamped profile name, `LaunchRecord.harness`, or a same-kind runtime in legacy `LaunchRecord.agent`; no separate stored variant field is needed. An explicit `--harness opencode` pin clears it, including on the same kind (paired with `--model` or `--tier` on a fresh launch, or alone on resume).

`crates/rimz/src/agents/capabilities.rs::LaunchCapability::take_frontend` runs after every other extra-argument mutation in `crates/rimz/src/harness/launch.rs::compile_agent_process_with_extra_env`. OpenCode takes `mini` only when it is the first extra argument after skipping the descriptor's exact permission-flag spellings, then removes those flags and returns frontend placement plus extension auto-approval. Leading `-- mini` passthrough still works; option values and later words stay untouched. Passthrough lasts for that launch only: `rimz agents opencode -- mini` comes back in the full TUI on the same session after [restart](../../reference/cli/agents.md#restart). Naming `opencode-mini` instead survives relaunch. The compiler inserts the subcommand at argv index 1 for every action and stamps `RIMZ_LAUNCH_AUTO_APPROVE=1` when a native permission flag was removed (including `auto-approve`'s `--auto`, while keeping the recorded mode `auto-approve`); otherwise it clears and unsets the key, even when inherited. Permission settlement and its recorded grant happen before this rewrite; non-mini argv is unchanged. The [server activation](#server-activation) claim, feed ordering, and inert paths govern the replies.

For a model-selected fresh launch, `crates/rimz/src/agents/adapters/opencode/session_step.rs::prepare` inserts `--session <new id>` after `mini`, before `--standalone`, keeping the prompt. An explicit resume-model override retains its existing argv and session flag. Launch, restart, rebirth, and lane resume all apply the same compiler rule to the args they compile. Mini support targets OpenCode 2.2.5 without raising the adapter's general version floor.

Detection searches `PATH`, then `~/.opencode/bin`. Launch, install, setup, and `rimz doctor` refuse a binary whose readable version is below 2.0.0, with the fix "run `opencode upgrade --major`" (`crates/rimz/src/agents/version.rs::check_launch_version_floor`). A version RimZ cannot read does not refuse. Model and effort selection is verified on 2.2.0, without raising the 2.0.0 floor. Fork is unsupported; unsupported fast and auto-compact settings warn and launch without the setting.

Other launch text limits:

- An automatic compaction brief is dropped without notice because `CompactGuidance::Bare` renders only `/compact`, and an explicit caller instruction is refused (`CompactRequest::Guided` plans `ActionPlan::Unsupported`).

`crates/rimz/src/agents/adapters/opencode/mod.rs::OPENCODE_DESCRIPTOR` declares `SystemPromptFile` as `PresetArgMatcher::EnvConfigMember`, naming `OPENCODE_CONFIG_CONTENT` and `agents.build.system`. Every OpenCode definition therefore runs on a harness base, `agents/opencode.md` or the built-in one, even without a craft body. A bare `rimz agents opencode` with no home or pack base launches without a replacement, as does a launch on the built-in base with nothing composed onto it ([harness bases](../../reference/definitions.md#harness-bases)).

The [shared composition order](../harness/fleet.md#system-prompt-composition) applies to harness bases, crafts, profile bodies, CLI prompt files, and team layers. `crates/rimz/src/harness/prompt_compose.rs::materialize_system_prompt` always plans a content-addressed `live/prompt/sys.<digest32>.md` artifact for this matcher, including a lone file base. Its materialized value adds no argv or env directly: `MaterializedSystemPrompt.hook_path` travels through `LaunchReminders.system_prompt_file` to the final env hook. `crates/rimz/src/harness/launch_plan.rs::compile` carries it for every launch action, resume included, and `crates/rimz/src/harness/launch_plan.rs::apply` writes the artifact before the provider starts. `rimz agents explain opencode` shows `OPENCODE_CONFIG_CONTENT agents.build.system` and the planned artifact without writing it.

`crates/rimz/src/harness/prompt_compose.rs::render` refuses a non-UTF-8 artifact path or one containing `{`, `}`, `"`, `\`, or a control character, before the provider starts. A `{` would let OpenCode's `{env:}` substitution, which runs before `{file:}`, consume the reference. The refusal is:

```text
opencode system prompt artifact `<path>` cannot be carried by a {file:} reference: its path must be UTF-8 and contain no `{`, `}`, `"`, `\`, or control characters; set XDG_RUNTIME_DIR to a directory whose path has none of them
```

Launch reminders arrive through `SystemTextChannel::ExtensionEnv`, which sets `RIMZ_LAUNCH_REMINDERS` ([fleet.md](../harness/fleet.md#launch-reminders) owns the text). The first activation in the process claims the value into a `globalThis` symbol and deletes the variable, so tool children never inherit it. The `context` hook then appends `{type: "text", text}` to the mutable `system` array for root sessions only. The hook checks the session and nothing else: it has no request-kind check.

Every managed OpenCode launch calls `crates/rimz/src/agents/adapters/opencode/mod.rs::OpencodeAdapter::finalize_launch_env` once from `crates/rimz/src/harness/launch.rs::compile_agent_process_with_extra_env`. The hook receives the effective login env (composed launch env over inherited login env), the mutable final env, the native-delegation decision, the optional composed prompt path, the launch's effective code mode (on, off, or auto), whether to take back the Full Code Mode member an outer launch wrote (an auto launch whose inherited `RIMZ_CODE_MODE_CONFIG` holds OpenCode's marker), and the launch's `crates/rimz/src/agents/capabilities.rs::McpLaunch` when it hands RimZ's server over, all in one `crates/rimz/src/agents/capabilities.rs::LaunchEnvEdit`. The compiler calls it beside `mcp_server_args`, after the server is built, so RimZ's MCP members join the same parse; OpenCode's `mcp_server_args` adds no argument and returns only the marks it cannot apply. All edits to one variable share one JSONC parse, so prompt delivery cannot erase delegation denial or vice versa. A value exported only by shell startup files is not an input to this merge; the final override wins over it ([env precedence](../harness/trust.md#env-application)).

When native delegation is not switched off, no prompt is delivered, code mode is auto, no outer Full Code Mode member is taken back, the launch writes no MCP member, and no outer MCP member is taken back, the hook leaves `OPENCODE_CONFIG_CONTENT` untouched, even if malformed; an absent value stays absent. Otherwise it parses the effective value as a JSONC object (absent means `{}`), keeps every valid user key, and writes strict JSON after these edits:

- With [native delegation switched off](../harness/subagents.md#native-delegation-policy), append `"-opencode.tool.subagent"` last in `plugins`, creating the array when absent and not doubling a selector already last. This removes the built-in tool rather than denying a permission, so neither `--auto` nor an agent-specific allow restores it ([reference](../../externals/agent-adapter/opencode-reference.md#opencode-2-native-requests)).
- With a prompt, write `agents.build.system = "{file:<absolute artifact path>}"`, creating absent containers and preserving siblings in `agents` and `agents.build`. Leave `plugins` alone unless delegation is also switched off. OpenCode substitutes the file contents without re-scanning them for `{env:...}` or `{file:...}` ([upstream rules](../../externals/agent-adapter/opencode-reference.md#system-prompts-and-config-substitution)).
- With [code mode](../../reference/agent-support.md#code-mode) on, write `experimental.full_codemode = true`, and with code mode off, write `false`, preserving siblings in `experimental`; a prior value other than the written one is replaced with a warning. Either launch makes the compiler record `RIMZ_CODE_MODE_CONFIG=OPENCODE_CONFIG_CONTENT:experimental.full_codemode`, which a launch of another kind passes through, and an auto OpenCode launch that takes the member back unsets it. Tool calls a cell makes run through OpenCode's own tool path (OpenCode v2.3.2 `packages/core/src/tool.ts`, the `run` closure passed to `CodeModeTool.create`), so the plugin's `execute.after` hook reports each under its own tool name, after which `execute` reports once more, and a permission a cell asks publishes the same `permission.asked` event, with only its `source` row moved to the `execute` call.
- On an auto launch that inherits that marker, remove `experimental.full_codemode` when the inherited value holds `true` or `false` and the launch env does not set the variable itself (trusted `[[agents]] env` and home definition `env` are the user's). Without the marker the member is the user's and passes through.
- With RimZ's server handed over, write `mcp.servers.rimz` (`type: "local"`, `command` the server's program and arguments, and `codemode: false` when code mode is off or the list marks `rimz:always` under auto), replacing any `rimz` entry and keeping sibling servers. With the routine grant, append one `{"action":"rimz_<tool>","resource":"*","effect":"allow"}` per tool `crates/rimz/src/mcp/catalog.rs::tools_for` serves to `permissions`. OpenCode's action for an MCP tool is the server name with `.` made `_`, then `_<tool>`, so a `rimz_*` wildcard would also grant a user server named `rimz_docs` or `rimz.dev`; a user server whose name and tool join to a served action, such as `rimz_self` with a tool `stop`, still matches. With an `mcps` list without `*`, put at the head of `policies` an `integration.use` deny on `mcp:*`, an allow on `mcp:rimz` when the server is handed over, and an allow on `mcp:<name>` per user server the list names, the spelling `crates/rimz/src/agents/adapters/opencode/session_step.rs::helper_env` writes. OpenCode reads top-level `policies` from v2.0.29 and folds `mcp:<name>` into `mcp.use` from v2.2.3. v2.0.25 through v2.0.28 read `integration.use` only under `experimental.policies`, v2.0.0 through v2.0.24 have no `integration.use`, and every v2 release ignores an unknown top-level key, so before v2.0.29 the list keeps every user server and the rest of the inline value still applies. Within one document OpenCode applies the last matching statement, so a statement of the user's own in the inherited inline value's top-level `policies`, which follows RimZ's, still decides: an inherited deny on `mcp:<name>` keeps that server off even when the list names it. OpenCode places `experimental.policies` ahead of `policies` within one document (`anomalyco/opencode@v2.4.2:packages/core/src/config/normalize.ts::normalizePolicies`), so an inherited deny there comes before RimZ's allow and does not decide. Each member's write is recorded as JSON in `RIMZ_OPENCODE_MCP_CONFIG` (`server`, `policies`, `permissions`), unset on a launch that writes none.
- When the inherited value holds members `RIMZ_OPENCODE_MCP_CONFIG` records and the launch env does not set the variable itself, remove them first: the `rimz` entry when it equals the recorded one, the first run of `policies` equal to the recorded rules, and the last run of `permissions` equal to them, where the launch wrote each. A nested launch then writes its own members over the user's, never its parent's.
- The per-tool loads that differ from the `rimz` entry's go to `RIMZ_LAUNCH_MCP_TOOLS` as `{"<tool>":"native"|"pinned"|"code"}`, unset when there are none. The [server plugin](#the-plugin) claims the variable at its first activation, deletes it, and registers one `ctx.tool.transform` that sets `options.codemode` to `false` for a native tool and `true` for one behind `execute` on each listed tool whose `options.namespace` is `rimz`, and for a pinned tool both `codemode: {pinned: true}`, which OpenCode reads from v2.4, and `pinned: true`, which releases before it read and v2.4.2 deprecates. The transform registers after the plugin's hooks and before its event subscription. OpenCode replays every transform, in registration order, on each rebuild of its tool registry, so the loads apply only when the transform that adds the MCP tools registered first. It did in every v2.4.2 run observed, but OpenCode's source fixes no order between the two, and a plugin transform registered first would miss the MCP tools on every rebuild. Without the plugin the `rimz` entry's load applies to every tool.

Invalid JSONC, a non-object root, non-array `plugins` when delegation edits it, non-object `agents` or `agents.build` when prompt delivery edits them, non-object `experimental` when code mode edits it, non-object `mcp` or `mcp.servers` when the server is written or taken back, or non-array `policies` or `permissions` when rules are written or taken back discards the entire configured value before applying all requested edits to `{}`. `crates/rimz/src/agents/adapters/opencode/mod.rs::parse_inline_config` checks `plugins` first, then `agents`, then `agents.build`, then `experimental`, then `mcp`, `mcp.servers`, `policies`, and `permissions`, only when needed. It returns one warning naming the first offending member and its required shape (for a parse or root error, the first required member):

```text
OPENCODE_CONFIG_CONTENT <problem>; this launch ignored the configured value; set it to a JSON object whose <member> is <shape>, or unset it
```

When delivering a prompt, a pre-existing `agents.build.system` in valid effective inline content, any value including an empty string, is replaced with exactly this warning:

```text
OPENCODE_CONFIG_CONTENT set agents.build.system; RimZ's composed system prompt replaced it for this launch; move that prompt into agents/opencode.md or a profile's Markdown body, or remove it from the variable
```

The same hook always edits `OPENCODE_CLI_CONFIG_CONTENT`, regardless of delegation or prompt delivery. It reads the effective value from the same env snapshot and writes strict JSON with `tabs.mode = "off"`:

| Effective CLI config content | Final CLI config content | Warning |
| --- | --- | --- |
| Unset or exactly `""` | `{"tabs":{"mode":"off"}}` | None |
| JSONC object with absent or object-valued `tabs` | Same object with `tabs.mode = "off"`; every other key survives, including sibling tab settings and legacy `tabs.enabled` | None |
| Invalid JSONC (including whitespace-only), non-object root, or non-object `tabs` | `{"tabs":{"mode":"off"}}` | One `LaunchPlanWarning::LaunchEnv`, naming the variable and problem, saying this launch ignored the configured value, and giving the fix: set a JSON object whose `tabs` is an object, or unset it |

This hides the native session tab strip from OpenCode 2.0.13 onward; 2.0.0 through 2.0.12 keep their tabs, and the minimum supported version remains 2.0.0. Manual OpenCode launches, including from a room shell, are unchanged. RimZ validates only the root and `tabs` container shapes, not OpenCode's versioned settings schema: another invalid setting such as `{"theme":42}` or `{"tabs":{"scope":42}}` makes OpenCode drop the whole inline value, including RimZ's mode, and fall back to `cli.json`. The [upstream CLI config reference](../../externals/agent-adapter/opencode-reference.md#opencode-2-cli-and-environment) owns parsing, precedence, version support, and legacy-tab normalization.

Warnings return in order, core config before CLI config, at most one per variable. Each becomes `crates/rimz/src/harness/launch_plan.rs::LaunchPlanWarning::LaunchEnv`; the exec wrapper prints and records it with the other launch warnings.

### Replacement limits

- RimZ writes only `agents.build.system`; it does not pin `default_agent`. A different configured primary agent or a resumed session persisted under another agent uses that agent's own prompt. For `build`, OpenCode reads the configured system text per request, so a resume gets the replacement again without extra argv. [Upstream source](../../externals/agent-adapter/opencode-reference.md#system-prompts-and-config-substitution) shows this, and a live `rimz agents resume` on OpenCode 2.1.4 confirmed it: a prompt changed between stop and resume took effect in the resumed session.
- Project instructions and RimZ's plugin reminder still follow the replaced built-in prompt. Managed settings load after inline content and can override `agents.build.system`; RimZ does not discover them and cannot warn about that override.
- The artifact freezes the launched text, but runtime GC can sweep it by mtime after `gc.older_than` (default 7 days), even while a session remains open ([runtime retention](../store.md#garbage-collection)). A later OpenCode config reload then re-reads a missing file. On 2.0.30 and later, OpenCode warns and substitutes empty, restoring its built-in prompt until restart. On 2.0.0 through 2.0.29, the reload fails and keeps the previous config; a missing reference at startup instead fails the load ([versioned behavior](../../externals/agent-adapter/opencode-reference.md#system-prompts-and-config-substitution)).

## Model selection

`LaunchSpec::model_session_step` declares model and effort support without argv matchers. The OpenCode `LaunchCapability::session_step` implementation prepares a native session before the TUI runs. Every launch runs the [session step](../harness/fleet.md#the-launch-plan); it prepares a session only when it carries `--model`, as `rimz agents session-step opencode --model <name> [--effort <level>] [--session <id>] [--run-id <id>] -- <provider argv…>`. A fresh launch with a model creates a session; a resume with an explicit model or tier override switches that session. Model-less launches, plain resume, `--harness`-only resume (which switches the interface without running a session step), and native-session restart prepare nothing. Fresh-session restart and molt do. The provider argv stays OpenCode's command for binary and version checks; the step runs inside the login shell, scoped view, and hibernation scope.

The step launches the provider argv's program as `serve --stdio --hostname 127.0.0.1 --port 0`, in its own process group. One 30-second deadline covers readiness, every HTTP request, and shutdown. The helper advertises its loopback URL on one stdout JSON line and is bound to the step by its stdin pipe. Killing the step closes that lease. Success closes stdin and waits for the helper's own exit. Every path then kills the helper's process group, so no worker it started outlives the step, and failure or expiry does so before returning a refusal. There is no retry inside the step.

The helper inherits the step's environment except `RIMZ` and every `RIMZ_*` key, making RimZ's installed plugin inert. Its `OPENCODE_CONFIG_CONTENT` is parsed as JSONC, preserving authored keys and policies and appending `integration.use` denies for `plugin:*` and `mcp:*`. Malformed content becomes a deny-only document. The helper sets `OPENCODE_DISABLE_MODELS_FETCH=1`, `OPENCODE_FILEWATCHER_DISABLE=1`, `OPENCODE_DISABLE_FFF=1`, and a fresh random `OPENCODE_PASSWORD`. None of these changes reaches the final TUI: its environment, including launch reminders, is unchanged.

Requests use Basic auth as `opencode:<password>`. `GET /api/model?location[directory]=<cwd>` reads the configured model list in the directory the agent sees. A `#variant` suffix refuses with the fix to set `effort` instead. Matching tries an exact full `providerID/id` first, then an exact ID (which may itself contain `/`), then the nearest full name or ID within two edits. Multiple exact IDs and nearest-name ties pick the first full name in byte order. This approximates `opencode models`' locale order for lowercase letters, digits, `-`, `.`, and `/`; uppercase and `_` can differ. Exact full names, and exact IDs without `/` that one provider offers, are silent. A first-match notice lists the matching full names and the chosen one. A provider notice goes out when a name holding `/` resolves as the model ID of one provider (`openai/gpt-5` running `openrouter/openai/gpt-5`): it names the written and chosen names and says the name was read as a model ID. A near-miss notice names the replacement. All three point at writing the full name for another choice. Names beyond two edits refuse and point at `opencode models`. The list is not a credential check and is not cached by RimZ.

Create posts `{"id":<minted>,"location":{"directory":<cwd>},"model":{"providerID":…,"id":…}}` to `/api/session`; switch posts `{"model":{"providerID":…,"id":…}}` to `/api/session/<id>/model`. With effort, the chosen catalog model's `variants[].id` must contain that exact, case-sensitive level, and both bodies add `"variant":<effort>` inside `model`; catalog `variants` never travels in a body. An unavailable level refuses with the offered levels in catalog order; an empty list says to remove effort. `default` is not special: omit effort for the model's default. Only a successful model and effort check can reach either POST. IDs follow OpenCode's descending `ses_` shape. After closing stdin and waiting for the helper to exit, the step execs the provider command with the same PID. Create inserts `--session <minted>` immediately after the program; switch keeps argv unchanged. The [upstream reference](../../externals/agent-adapter/opencode-reference.md#model-selection-server-v220) pins these surfaces.

The adapter returns the prepared argv and notice lines as values. The CLI prints each notice as `rimz: <line>` on stderr and appends it to the card's launch warnings, after the wrapper's warnings: the fresh launch's `$RIMZ_AGENT_ID` row, or the resumed `--session` row. Store failures log at debug and do not stop launch. The wrapper clears old warnings before every launch, so a later silent pick removes the notice. Refusals record no pick notice, and picks add no assist record. The launch record retains the requested model, not the resolved full name; a fresh-session relaunch picks again against the live catalog. `agents explain` shows the step argv without running it or predicting its pick.

Effort without a final model warns before any pane opens and launches without effort, recording none. A resume with only `--effort` also warns, but keeps the session's saved level on the card and launch record: RimZ does not reapply the launch model over a model selected in OpenCode's TUI. Plain resume and native-session restart stay quiet and keep recorded effort. A model or tier override prepares the session in the step and applies any retained effort to the selected model; a `--harness`-only resume switches the interface without preparing the session. A loop task stores its launch as a command, so the warning or live variant check runs when a fire runs that launch.

A refusal fails the launch's supervised run (when `--run-id` is set) with the cleaned reason, writes one final `rimz: OpenCode model check refused …` stderr line, and exits 78. An HTTP error whose body carries OpenCode's own `message` quotes it. A failed model list keeps the verified-version note and the adapter's upgrade fix beside that message, since an OpenCode older than the verified version can lack the route. A failed switch onto a session OpenCode no longer has (404 `Session not found: <id>`) quotes the message alone. Every other helper or API failure adds the note and the fix. The exec wrapper does not retry exit 78 or record a provider-startup incident. Its pane hint points at the reason above and names the command to rerun: the fresh launch, or for a refused model switch on resume, the resume of that conversation. A failed subagent's stored failure reason carries the refusal to its caller without reading the pane. Explicit subagent `--retries` still retries failed runs.

During this short step, hibernation finds no provider child and a Zellij pane-PID match can miss; the helper itself matches OpenCode's process names. These transients write no lasting identity. Exec preserves the spawned PID, and the TUI plugin then names that PID as its parent.

## Context gauge

The plugin's gauge is a per-session record of the model, its window, and the latest token split, stamped onto every envelope. `session.step.started` stores the step's model and agent under its `assistantMessageID`. `session.step.ended` or `failed` removes that pair and reads the step's tokens:

- Output is OpenCode's output plus its reasoning.
- The total is input, output, cache read, and cache write.
- A positive total replaces the whole split, zero-valued fields included. An all-zero split keeps the last measurement.
- `session.compaction.ended`, `session.revert.staged`, and `session.revert.committed` clear the cached token split while keeping the model, window, and published capacity for root, child, and unfocused sessions, so `session_compacted` and later envelopes do not replay pre-compaction or pre-revert tokens; `session.compaction.failed` keeps the cached split, and TUI server pagination reads all message types so hydration stops at completed `compaction` records. `OpencodeAdapter::decode_hook` projects non-zero-input splits under the `opencode` row in [adapter.md](./adapter.md#context-reading-decision-table) and the shared [author rules](./adapter.md#context-reading-author-rules) (ignoring output-inclusive `total_tokens`) and clears the reading on a successful splitless `session_compacted`.

`ctx.model.list()` gives the display name and effective model limits, after configuration overrides and provider transforms. The usable `context_window` is min(input, context) when both limits are positive, otherwise whichever is positive, otherwise absent. The same entry's positive `limit.context` travels as `context_capacity`, the published total used only for the size label, never thresholds or window fill. A model change clears both together; a new envelope window replaces its paired capacity even when the capacity is absent. An envelope without a window preserves the prior pair. One server activation reads the catalog once, and reads it again after an empty or failed result. When an envelope carries no window, `crates/rimz/src/agents/adapters/opencode/mod.rs::context_window_for` supplies 1M for an id containing `[1m]` or a Claude id containing `1m`, 200k for any other Claude id, and nothing for other models; that fallback supplies no published capacity. The gauge follows the shared call-input rule ([adapter.md](./adapter.md#context-reading-author-rules), [model.md](./model.md#context-readings-and-fill)).

The default native compaction prediction follows OpenCode v2.2.5: for usable window W, the point is W minus max(floor(0.15 × W), W ≥ 32,000 ? 16,000 : 0). For HY4, window 983,010 and published total 1,048,576 yield `835k/1M`. RimZ does not read OpenCode's `compaction.buffer` or `compaction.auto`, so a custom buffer or disabled automatic compaction makes this default prediction inaccurate. OpenCode also estimates unmeasured prompt content, so compaction can fire before the meter reaches 100%. Reinstall reporting hooks to send the published total from an older installed plugin; until then its label falls back to the usable window (`835k/983k` for HY4).

`ctx.session.get` refreshes the title, agent, and model at registration, at each prompt, and at each root execution boundary. The refresh runs in the background, so a slow lookup never holds a terminal envelope. The plugin never stores OpenCode's placeholder titles, `New session - ...` and `Child session - ...`. The version comes from `session.created` alone, because session lookup returns none.

The client hydrates arrival usage from the newest nonzero assistant in the synced cache, stopping at a completed `compaction` entry so pre-compaction usage is never resurrected, and otherwise `client.message.list` pages newest-first with limit 200. A short page is not terminal while it has a cursor; an empty page or absent next cursor is. Zero usage never wipes a measurement. Catalog matching uses provider plus model and the session's location; the numerator and input-window rule stay the same as the server half. Usage/catalog hydration gets about one second before status goes out without it; late enrichment rides the next envelope. No gauge-only lifecycle event is added.

## Transcript

`crates/rimz/src/agents/adapters/opencode/transcript.rs::read_messages` reads `session_message` rows for one session id only, since every OpenCode agent on the machine shares the database. It takes a user row's `data.text`, and for an assistant row both `read_messages` and `crates/rimz/src/agents/adapters/opencode/transcript.rs::read_assistant_page` chain trimmed `text` rows from `session_part` (ordered by `ordinal` when the table exists, via `crates/rimz/src/agents/adapters/opencode/transcript.rs::load_session_text_parts`, bounded to messages past the page cursor's `rowid`) ahead of any inline `text` entries in `data.content[]`. Reasoning, tool content, and other record types stay out. Full reads order by `time_created`, then `rowid`.

The assistant-page cursor follows `rowid` over completed assistant rows only: `time.completed`, `finish`, or `error` marks completion. The cursor never advances over a message that is still streaming, so the in-place update that completes it is still read. An imported row with an older timestamp but a higher `rowid` still counts as new. The cursor's identity includes the database path and the session id.

`rimz agents history` joins these messages with the session's spend rows. Spend timestamps have second precision, so turn attribution compares boundaries at that precision while displayed timestamps keep theirs. When two turns open in the same second, the later boundary owns that second.

## Account and balance

Both account probes run through `crates/rimz/src/agents/delegated_account.rs`, which OpenCode shares with Pi. `crates/rimz/src/agents/adapters/opencode/account.rs::config` supplies the OpenCode inputs from the passed login environment: `database::load_credentials`, the used provider from `database::latest_message_provider`, `key` as the API-key type, and the account-key domain `rimz/opencode-oauth-account-key/v1`. Both probes discover the database from that login environment rather than the process environment ([providers.md](./providers.md#logins)).

`crates/rimz/src/agents/adapters/opencode/database.rs::credentials_in_file` reads the newest database's `credential` table, ordered by `active DESC, time_created DESC, id DESC`, and keeps the first row that parses for each `integration_id`. The credential stamp is the largest `time_updated`, in milliseconds, of the rows kept. Session writes therefore never invalidate the OAuth usage cache. A missing database or `credential` table reads as logged out. A database that exists but fails to read is unavailable.

The account probe and the unnamed usage probe share credential resolution:

| Step | Account probe (`select_display`) | Usage probe (`select_usage_entries`) |
| --- | --- | --- |
| 1 | the exact provider key of the latest assistant row, across databases | the same |
| 2 | for `opencode-go` without an exact credential, the `opencode` Console credential | the same |
| 3 | a named but unlisted provider is an unlabeled, unmetered API key | no credentials |
| 4 | no provider and one credential selects that credential | the same |
| 5 | no provider and several credentials leaves plan and metering unknown, provisionally | no credentials |
| a non-OAuth pick | shown, with its metering | refused as API-key only |

The account probe maps `oauth` to metered, `key` to unmetered, and `external` to unknown metering. It labels the plan `<Provider> OAuth`, `API Key`, or `External`, except for the Console `opencode` OAuth credential, whose plan comes from the best-effort Console tier read ([Go usage](#go-usage)). The selected credential's raw provider key becomes `sub_provider`. A caller can name an exact usage credential through `AccountCapability::probe_account_usage_for`, keeping the `opencode-go` alias above. The usage probe also refuses an empty access token and an expired or undated one. For the `openai` scope, the account key is the credential's top-level `accountId`, then `metadata.accountID`. An empty top-level value masks the metadata. Every other case hashes the refresh token, or the access token, under the account-key domain. Console credentials also hash a non-empty `metadata.orgID` into that key, so an organization switch changes the cache owner without recording the organization id.

Scoped panels retain credential-label plans rather than replacing them with the backing provider's cached tier. The usage cache only fills an empty plan, including a Console tier absent from the probe ([plan precedence](./providers.md#producer-aggregation)).

| OpenCode provider | Quota surface | Account scope |
| --- | --- | --- |
| `anthropic` | Claude OAuth usage | `anthropic` OAuth |
| `openai`, `openai-codex` | Codex OAuth usage | `openai` OAuth |
| `opencode` | Go usage | `opencode` OAuth |
| any other | none | none |

`crates/rimz/src/agents/delegated_account.rs::quota_surface` owns the table. An API-key, external, or unsupported credential carries no OAuth scope ([providers.md](./providers.md#account-scope)). The plugin wires no response-header enrichment, so the out-of-band usage probe is the only source of the bars ([providers.md](./providers.md#the-out-of-band-probe)).

### Go usage

`crates/rimz/src/agents/adapters/opencode/go_usage.rs::fetch_usage_with_token` reads `GET https://opencode.ai/zen/go/v1/usage` with the Console bearer token and, when present and non-empty, `metadata.orgID` as `x-opencode-org-id`, never `x-org-id`. The shared bounded OAuth transport retries transient failures. RimZ never refreshes or writes credentials. `RIMZ_OPENCODE_GO_USAGE_URL`, read from the passed login environment, overrides the full usage URL only on loopback or the official HTTPS origin on its default port. The reader uses the Zen usage endpoint because OpenCode's own client pins that schema ([upstream contract](../../externals/agent-adapter/opencode-reference.md#go-usage-and-console-budgets)).

Only after the usage reply parses, one best-effort `GET /console/api/go/status` on the usage URL's origin reads the tier with the same bearer and non-empty organization id as `x-org-id`. It does not retry. Only the top-level `product`, trimmed and non-empty, is retained: `go` renders as `Go`, `go-plus` as `Go Plus`, and an unknown product is title-cased without being mapped to Go. Any tier failure, including a missing or invalid product, publishes `plan: None` without warning or failing the windows. The cache keeps the same account's prior tier; a login whose tier has never been read has no plan label.

`usage.rolling`, `weekly`, and `monthly` each require `status` (`ok` or `rate-limited`), a numeric `percent`, and an RFC 3339 `resetsAt`. Unknown keys are ignored. The stable durations are 300, 10,080, and 43,200 minutes, independent of the subscription month's calendar length. Week and month carry `fixed_period: true`, so their countdowns run even with no usage. All windows are authoritative, stamped before usage I/O, and carry no amounts. `rate-limited` maps to 100%; otherwise the percentage is clamped to `0..=100`, floored, and capped at 99, so only a refusal reads spent. The sidebar normally draws `5h` and `7d`; a spent month shows alone as `mo` ([budget bars](../../interface/sidebar.md#budget-bars)).

The reader clears a 5h window to 0% with no reset when its reset is at or before the post-I/O clock, or when `RateLimitWindow::not_started` judges it idle at the pre-I/O observation ([not-started windows](./providers.md#not-started-windows)). Clearing the reset keeps idle readings from acquiring a countdown as the cache ages. A window started less than two minutes before the read can look idle until the next read. Missing meters, unknown statuses, and invalid reset timestamps fail the reading, leaving the cache's last truth. Schema errors say `OpenCode Go usage schema drift at <location>: <problem>`, using only schema-owned dotted paths (or `body`) and `not JSON`, `wrong type`, `missing`, `null`, or `invalid value`. Display and Debug never include response values or keys, tokens, or organization ids.

401 and 403, including a workspace without Go, and a refused URL are settled `NoCredentials` outcomes, not a lapsed-plan alarm. A usage 404 means a missing route and is `Transient`, like other HTTP, transport, and schema failures; these become `Failed` probes. This assumes Zen continues using 403 for no Go, as its client expects. Without a prior cached Go reading, a Console login without Go has no usage-sourced plan or known windows and may read `never read` in `rimz accounts`; an unchanged owner's last reading follows the shared cache retention rules.

Go readings, including their cached entries, use `ProviderAccountScope::sub_provider("opencode", "oauth")`. They are display-only: kind-wide capacity reads do not expose them to auto-continue, auto-redeem, launch gates, or loop budget policy. Pi gains no Go quota surface. A stored `opencode-go` credential still wins over the Console alias, including an API-key credential, whose Go quota is unsupported.

## Cost

`crates/rimz/src/agents/adapters/opencode/database.rs::files` finds one database per data directory. The data directory is `RIMZ_OPENCODE_DATA_DIR` (a comma-separated list) when set, otherwise `XDG_DATA_HOME/opencode`, otherwise `~/.local/share/opencode`. A directory's candidates are `opencode.db` and every `opencode-<channel>.db` whose channel holds only ASCII letters, digits, `_`, and `-`. The candidate with the newest logical stat wins, where the logical stat is the main file plus its optional WAL (`database::logical_stat`). Ties go to `opencode.db`, then to channel names in lexical order. Credentials and the hook's transcript path take the newest database across directories (`database::newest_file`). Every access is read-only. A WAL change invalidates the spend and live-cost caches, and a shared-memory file change does not.

`crates/rimz/src/agents/adapters/opencode/spend.rs::parse` reads `assistant` and `compaction` rows from `session_message`, joined to `session_v2.directory` for the origin. OpenCode updates rows in place, so every parse cold-folds the whole table and returns `SpendUpdate::Replace` for that database's cache set ([spending.md](./spending.md#the-incremental-cache)). Each row keeps its `session_id`. A row's figures follow these rules:

- An assistant row needs `model.id`, `model.providerID`, and a token object with a nonzero split, or it is dropped, whatever its cost.
- A compaction row needs tokens or a positive cost. It takes its own model, otherwise the session's latest assistant model, and the row's `time_created`. Compaction rows never reach the transcript or the used-provider choice.
- Output adds reasoning. A reported `total` above the itemized sum adds the difference to output.
- A positive stored `cost` is authoritative. A zero cost is priced from tokens, with reasoning at the output rate and both cache rates. Candidates are the model id and its aliases scoped to the session provider, then the bare id and aliases (`crates/rimz/src/agents/adapters/opencode/spend.rs::model_candidates`). Lookup tries every candidate exactly before trying boundary-aware fuzzy matches in that same order (`crates/rimz/src/agents/adapters/opencode/spend.rs::price_tokens`), so an exact bare row beats a scoped fuzzy hit. A listed $0 rate wins too; provider ids replace hyphens with underscores in scoped keys, and `unknown` adds no scoped candidates.
- An unknown model keeps its tokens at zero dollars until a pricing refresh. It records every attempted candidate for the chase, so a scoped or bare price landing causes the history walk to re-parse the database and clear those unknown names.
- Token, time, and cost fields accept numeric strings.
- Tool counts merge each assistant row's inline `data.content` `tool` entries with any `session_part` `type = 'tool'` rows for that `message_id` (when the table exists, via `crates/rimz/src/agents/adapters/opencode/spend.rs::load_part_tools`), keyed by `name`. Live tool counts come from `tool_after`.

The live card's dollar figure comes from the database alone, since the plugin pushes no cost. At each turn end, `crates/rimz/src/hook_drain/lifecycle/context.rs::supplement_realtime_cost` sums the session's spend rows. It writes the sum only when it exceeds the card's stored cost, and it skips the read when the database's logical stat is unchanged. A correction downward in the database therefore leaves the card overstated.

The spend cache stamps one origin per database file, either an origin override from a live agent or the first parsed row's directory. One OpenCode database holds the sessions of every project, so workspace-scoped spend attributes all of them to that one directory.

## Known gaps

`rimz coverage --wiring` prints the declared integration grid.

- Plain full-TUI shared-service clients need OpenCode's 2.1.4 TUI API and `service.restart` command. Explicit `--server` clients remain silent; a renamed command makes the client half inert. A disabled service uses the server half instead.
- Mini on the shared service has no client integration and stays a process row. Use `opencode mini --standalone`, or OpenCode's machine-wide `opencode service set disabled true` (undo: `opencode service unset disabled`); RimZ never sets that preference. On a private server, Yolo may show mini's permission footer for a frame before `permission.replied` clears it, unlike the full TUI's autoaccept. Its footer keys differ; attention routing takes the user to that native pane, and `rimz answer` remains unsupported for all OpenCode sessions.
- The idle-row branches use `crates/rimz/src/agents/capabilities.rs::SessionCapability::is_untracked_frontend` through `crates/rimz/src/store/snapshot/panes/lazy.rs::pane_has_untracked_frontend`, reading `foreground_cmdline`, falling back to `command`. Verified pulls resolve real bindings before this check. A missing tmux command line can leave the idle card, and the normal RimZ exec-wrapper command keeps the no-prompt-yet placeholder. Command overlays retain the old foreground command line, so leaving mini for the full TUI can keep a process row until reconcile. As before, a realtime command change rebuilds a fallback row even for a bound card; the next verified pull restores its binding.
- The home route keeps the last conversation's card until that conversation is deleted, another is selected, or the process exits. One conversation open in two panes may hop between them.
- A child already recorded with parent lineage cannot take the card; a child first seen through the plain client can.
- A conversation left mid-turn is reaped and rests at Idle. Session-bound waits retire at the next real hook event. Plain clients have no messaging, adoption, wait, service-hibernation, or sidebar tab-switching promise; use managed launches for advanced workflows.
- Off-screen turn cost lags until that conversation's next on-screen turn end. Equal focus stamps fall back to ordinary ownership order; a backward wall-clock step can delay takeover.

- Native answering, background parking, background shells, and remote control are unsupported.
- Idle attention is partial: OpenCode has no idle notification, so RimZ reconstructs it from turn boundaries, native asks, and the stall window.
- Plan mode at launch and fork is unsupported. Effort requires a model-selection step; missing-model launches and effort-only resumes warn as [above](#model-selection). System-prompt replacement has the [agent-selection, managed-settings, and artifact-retention limits](#replacement-limits) above.
- RimZ does not read `OPENCODE_DB`, and it skips channel databases whose names contain a `.`, which OpenCode allows ([reference](../../externals/agent-adapter/opencode-reference.md#opencode-2-storage-and-credentials)).
- Workspace-scoped spend reads one origin for the whole shared database.
- The reference does not record whether OpenCode runs the `context` hook for title or generate requests, so whether those requests carry the launch reminder is unverified.
- No shared language-server suppression is verified for OpenCode, so [shared servers](../lsp.md) run beside OpenCode's own.
