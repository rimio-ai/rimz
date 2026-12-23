# Amp adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. Binding, same-pane ownership, and supersession are in [instances.md](./instances.md). Accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md), and the raw upstream protocol is in [amp-reference.md](../../externals/agent-adapter/amp-reference.md).

Amp has no command-hook, statusline, or interactive RPC protocol, so RimZ installs an observation-only TypeScript plugin ([`plugin.ts`](../../../crates/rimz/src/agents/adapters/amp/plugin.ts)) that forwards Amp plugin events to `rimz hooks feed --source amp`. Because RimZ owns both ends of this JSON wire, a field the plugin stops emitting after an upstream API change is an adapter bug rather than wire drift.

## Hooks and lifecycle

### Delivery order and enrichment

The plugin emits `session_start` before starting async `thread.agent()` and state reads, and serializes every `rimz hooks feed` spawn on one promise chain (`send` in `plugin.ts`). This prevents a fast first turn from reaching the store ahead of registration and keeps slow metadata reads from delaying or dropping registration. As an accepted trade-off, the chain is unbounded and a failed or timed-out helper is not retried.

Because `thread.agent()` resolves asynchronously and only populates later envelopes without sending an update of its own, a turn that ends before it resolves carries no model or effort. Built-in modes report the mode name in `model` and leave `effort` empty because Amp's built-in agent definition does not expose its backing model or effort.

### Active-thread filtering and pane ownership

One Amp process can host several threads at once, so the plugin forwards events only when `amp.activeThread.current` is null or matches the event's thread. Passing null preserves delivery in hosts without a focused thread, such as execute mode or headless runners.

`crates/rimz/src/agents/adapters/amp/mod.rs::AmpAdapter::decode_hook` marks every `session_start` as `SessionOrigin::Fresh`, returning threads included, because Amp's `session.start` payload carries only a thread ID and does not distinguish a new thread from opening an existing one. Two `Fresh` roots on one pane therefore fall under the fresh-conversation rule in [supersession](./instances.md#supersession), and `crates/rimz/src/agents/adapters/amp/mod.rs::AMP_DESCRIPTOR` selects `KeepPrimary` so a concurrent turn cannot steal the card from an open turn ([same-pane ownership](./instances.md#same-pane-ownership)).

### Permission observation and tool effects

The plugin observes `ThreadState` edges into `awaiting-approval` instead of registering a `tool.call` handler because Amp leaves `tool.call` deadlines, cancellation, and multi-plugin composition undocumented ([amp-reference.md](../../externals/agent-adapter/amp-reference.md#toolcall)). RimZ therefore stays outside Amp's tool-decision path and discards helper stdout. Because `awaiting-approval` carries no tool, question, or resolver and leaving it emits nothing, the card shows a bare permission wait until the next turn or tool event arrives.

Amp's tool set varies across modes, plugins, and MCP servers, so `crates/rimz/src/agents/adapters/amp/mod.rs::AmpAdapter::decode_hook` floors every `tool_result` at `ToolEffect::Mutating` so any completed tool counts as proof of work. Edit proof prefers Amp's `filesModifiedByToolCall` helper so in-place `sed` edits and plugin tools qualify beyond the static editing list in `AMP_DESCRIPTOR`, falling back to `AgentSpec::tool_effect` only when the helper returns null or throws.

### Install and runtime owner

`crates/rimz/src/agents/adapters/amp/mod.rs::AMP_MANAGED_SOURCE` embeds `plugin.ts` as `PLUGIN_SOURCE` and checks drift by exact byte equality (`crates/rimz/src/agents/managed_source.rs::ManagedSource::outdated_files`), so any edit to `plugin.ts`, comments included, prompts a hook refresh on existing machines.

`crates/rimz/src/agents/adapters/amp/mod.rs::amp_plugin_path` ignores the caller's `login_env` and reads process `RIMZ_AMP_PLUGIN`, `XDG_CONFIG_HOME`, and `HOME`, a known departure from the login-env rule in [agents/AGENTS.md](../../../crates/rimz/src/agents/AGENTS.md).

Amp runs system plugins in a child runtime process that reloads independently of the CLI owning the pane ([amp-reference.md, item 5](../../externals/agent-adapter/amp-reference.md#undocumented-behaviour)). The plugin therefore sets `RIMZ_AGENT_PID` to `process.ppid` so `RuntimeOwner` binds to the pane CLI rather than the replaceable runtime ([session death](./instances.md#session-death)). `crates/rimz/src/agents/adapters/amp/mod.rs::AMP_DESCRIPTOR` lists `node` beside `amp` in `process_names` to cover JavaScript-bundle installs during PID attribution.

## Launch and resume

In `crates/rimz/src/agents/adapters/amp/mod.rs::AMP_DESCRIPTOR`, supervised `-x` launches append two flags to work around execute-mode defaults ([amp-reference.md](../../externals/agent-adapter/amp-reference.md#supervised-runs-and-stream-json)). `--plugin-ready-timeout` keeps execute mode from starting a turn before plugins load and skipping `agent.start` and `agent.end`. `--no-archive-after-execute` leaves the thread unarchived because execute mode archives finished threads by default and Amp refuses `amp threads continue` on an archived thread.

The descriptor's preset matchers reflect Amp's Mode Dial: `model` passes `--mode` verbatim because Amp selects models through modes, `fast` leaves forced-off empty because a fresh thread without `--fast` is already standard, and `effort` stays unset because Amp rejects `--effort` as an unknown option and configures per-mode effort in Mode Dial settings.

`AMP_DESCRIPTOR` declares no permission flags because Amp runs tools without approval by default and exposes no CLI flag for `ask`, `plan`, or `yolo`. Because Amp has neither a `yolo` flag nor delayed press support, `auto-approve` resolves to `auto` (`crates/rimz/src/agents/definition.rs::LaunchPermissionArgs::resolve_mode`) and stays manual, so an unattended seat can stall if a plugin or `amp.permissions` rule raises a prompt.

Amp's message keys rely on the unverified default fallback and have not been checked against Amp ([message keys](../../reference/agent-support.md#message-keys)).

## Context and transcript

`crates/rimz/src/agents/adapters/amp/mod.rs::AmpAdapter` leaves the context, transcript, and spending capabilities at their empty defaults (see the `amp` row in [adapter.md](./adapter.md#context-reading-decision-table)), so live tokens, context fill, estimated cost, and history stay empty and `agent.end` supplies only the final assistant answer. Amp's plugin messages carry no usage, cost, timestamps, or local path, and Amp writes no local thread cache ([amp-reference.md](../../externals/agent-adapter/amp-reference.md#private-local-thread-cache)).

## Account and balance

`crates/rimz/src/agents/adapters/amp/account.rs::probe` checks only `AMP_API_KEY` or `secrets.json` metadata without reading the file so RimZ never touches stored secrets. A present file is therefore not a validated login, and `metered: Some(false)` marks the account unmetered ([metered and unmetered](./providers.md#metered-and-unmetered)). Like `amp_plugin_path`, `crates/rimz/src/agents/adapters/amp/mod.rs::AmpAdapter::probe_account` ignores `login_env` and reads the process environment.

## Cost

RimZ reads no Amp cost source (`crates/rimz/src/agents/adapters/amp/mod.rs::AmpAdapter` leaves `SpendingCapability` empty) because `amp usage` and thread usage print human-readable text with no documented machine schema, and Amp exposes no included-balance or usage-window source.

## Known gaps

- Supervised runs launch `-x` without `--stream-json`, so per-response `usage` and `max_tokens` available in stream JSON are unread and supervised runs report no tokens or cost.
- Context fill has no divisor: `amp plugins show-agent-options --json` lists `contextWindow` per model, but RimZ does not read it and built-in modes do not name their backing model.
- The plugin's per-thread maps (`gauges`, `states`, `subscribedThreads`, `registeredThreads`) never shrink because Amp fires no thread-closed event, leaving stale entries in long-lived `amp --no-tui` runners.
- Permission observation relies on another policy surface (`tool.call` or an `amp.permissions` `ask` rule) entering `awaiting-approval`, and whether an `amp.permissions` `ask` rule enters that state is unverified ([amp-reference.md, item 3](../../externals/agent-adapter/amp-reference.md#undocumented-behaviour)).
- Whether switching focused threads in the TUI fires `session.start` is unverified ([amp-reference.md, item 10](../../externals/agent-adapter/amp-reference.md#undocumented-behaviour)).
- Faithful `ask` and `plan` permission presets are unsupported because Amp has no CLI flag for either and RimZ does not inject a prompt transform or plugin policy.
- Supervised threads stay unarchived and accumulate in `amp threads list` until archived manually.
- Credits and workspace billing, built-in subagent identity, permission detail and resolution, compaction brackets, session-end events, and remote-control readiness are unsupported; full history would require an adapter transport paging `PluginThread.messages({ full: true })`.
