# Droid adapter

> Read [model.md](./model.md) for the provider-neutral agent model, [adapter.md](./adapter.md) for the integration layer, [instances.md](./instances.md) for binding and session death, [providers.md](./providers.md) for accounts and balances, [spending.md](./spending.md) for spend and pricing, and [droid-reference.md](../../externals/agent-adapter/droid-reference.md) for the upstream protocol.

Factory Droid reports its lifecycle through native command hooks in `~/.factory/settings.json`, and RimZ enriches the card from Droid's private session files (`crates/rimz/src/agents/adapters/droid/mod.rs::DroidAdapter`). The adapter drives only the stock interactive TUI: a supervised `rimz agents droid -p` launches that TUI with a positional prompt and completes from `Stop`. RimZ does not speak the `droid exec` JSON-RPC transport, and it never writes Droid's `statusLine` or persistent autonomy settings.

## Hooks and lifecycle

`crates/rimz/src/agents/adapters/droid/mod.rs::DroidAdapter::decode_hook` maps each native event in `DROID_HOOKS` to at most one `LifecycleSignal`, tolerating missing or malformed fields (`Notification` and `SessionStart` via `crates/rimz/src/agents/payload.rs::decode_or_default`). `Stop` sends no failure or background-work field, so the stall window and displayed-status ladder surface failed turns. `SubagentStop` carries no child identity, so RimZ neither installs it nor projects child rows.

### Asks

Droid's `Notification` hook carries `notification_type` and `message` (`crates/rimz/src/agents/adapters/droid/payloads.rs::DroidNotification`) with no request id, options, or answer channel, so `crates/rimz/src/agents/adapters/droid/mod.rs::DROID_DESCRIPTOR` sets `native_ask_ui: true`: permission (`permission_prompt`) and question (`elicitation_dialog`) prompts open keyless asks ([edges](./model.md#edges)) using `notification.message` as detail, `rimz answer` stays unsupported, and the user answers in Droid's pane until the next lifecycle event transitions out of waiting. `idle_prompt` settles a user-interrupted turn that `Stop` never closes, while untyped or unrouted notifications (`auth_success`) emit no lifecycle signal yet keep `HookRouting::session`, so `crates/rimz/src/hook_drain/lifecycle/context.rs::merge_agent_context_sidecars` still refreshes that session's context sidecar. They leave its activity and active time alone, because `Notification` in `crates/rimz/src/agents/adapters/droid/mod.rs::DROID_HOOKS` records no progress. A `Notification` omitting `notification_type` raises no hook ask; the transcript refresh still projects an active `AskUser` `tool_use` leaf as a display-only native wait.

### Compaction

`PreCompact` opens the [compaction bracket](./model.md#the-compaction-bracket), and closing depends on how Droid compacted:

- `/compress` compacts in place with the same session id and fires no closing hook. Any next non-ignored, non-`Compacting` signal lowers the compacting head in `crates/rimz/src/agents/lifecycle.rs::step`; because `DROID_DESCRIPTOR` sets `native_signals.compaction_ended` false, `crates/rimz/src/store/snapshot/project.rs::compaction_retires_usage` counts that implicit close and retires prior occupancy, and `crates/rimz/src/agents/state.rs::AgentState::is_compacting` expires an unclosed head after `COMPACTING_WINDOW_SECS`.
- `/handoff` creates a successor session that fires `SessionStart` with `source: compact` and `previous_session_id`. `crates/rimz/src/agents/adapters/droid/payloads.rs::DroidSessionStart::compacted_session_id` routes the close to the replaced session and `decode_hook` withholds `transcript_path` so the compacted row keeps its own transcript; the successor registers on its next lifecycle event. A `compact` payload without `previous_session_id` closes on the reported `session_id`.

### Hook replies and install

Neutral hook output is empty stdout with exit 0 so Droid's UI keeps control; only a root `PostToolUse` carrying a deadline rung or smart-compaction reminder emits `{"hookSpecificOutput":{"additionalContext":"..."}}` (`crates/rimz/src/cli/hooks.rs::attach_context`). `crates/rimz/src/agents/adapters/droid/mod.rs::MANAGED_SOURCE` merges one un-matched command block per event into `~/.factory/settings.json` (overridable via `RIMZ_DROID_SETTINGS` in `login_env`), invoking `rimz` via `PATH` with `RIMZ_AGENT_PID=$PPID` so `hook_ingress` can classify the emitter. RimZ neither reads nor writes `~/.factory/hooks.json` ([Known gaps](#known-gaps)).

### Runtime owner

The stock TUI spawns an internal `droid exec --input-format stream-jsonrpc --output-format stream-jsonrpc` worker, and both processes inherit hooks ([processes](../../externals/agent-adapter/droid-reference.md#processes)). `crates/rimz/src/agents/adapters/droid/mod.rs::DroidAdapter::hook_ingress` takes the emitter pid from `crates/rimz/src/hook_drain/owner.rs::hook_agent_pid` and classifies it through `crates/rimz/src/agents/adapters/droid/process.rs::hook_process_disposition`:

- A non-`exec` `droid` process returns `None`, which `hook_ingress` maps to `Ignore(DroidStockTui)` so `rimz hooks feed` exits 0 before reading stdin or opening the store.
- A stream-JSON-RPC `droid exec` worker with a non-`exec` `droid` ancestor within `MAX_ANCESTOR_DEPTH` returns that ancestor's pid as the session's [`RuntimeOwner`](./instances.md#session-death).
- A standalone `droid exec`, any other process, or unreadable, cyclic, or over-depth ancestry returns the emitter's own pid (fail-open), and a missing pid is accepted with no owner pid.

The worker stream is therefore the sole canonical source while liveness follows the pane's TUI, and unreadable process metadata never suppresses a hook.

## Launch and resume

Interactive Droid accepts unknown options and can fold their values into the positional prompt ([argument parsing](../../externals/agent-adapter/droid-reference.md#argument-parsing)), so `DROID_DESCRIPTOR.launch` emits only verified interactive flags and guards prompts with `--`:

- `model` presets fail fast because interactive Droid has no `--model` flag; `effort`, `auto-compact`, and `fast` presets skip with a launch warning in `crates/rimz/src/agents/definition.rs::LaunchSpec::normalize_preset` (`fast` points the user to `/fast`).
- `--system-prompt-file` and `--append-system-prompt-file` fail in `crates/rimz/src/harness/plan.rs::validate_system_prompt_support` because Droid only appends to its system prompt; users wanting append-only file input pass `--append-system-prompt-file <path>` after `--`, while launch reminders use `--append-system-prompt`.
- Interactive Droid has no Yolo flag (`--skip-permissions-unsafe` is `droid exec` only) and RimZ does not edit persistent autonomy settings, so `yolo` passes no flag and `auto-approve` remaps to `auto` (`--auto medium`) and stays manual, where permission prompts can stall an unattended seat.

## Context, transcript, and custom models

Factory publishes no schema for `<session-id>.jsonl` or `<session-id>.settings.json` ([session files](../../externals/agent-adapter/droid-reference.md#session-files)), so `crates/rimz/src/agents/adapters/droid/transcript.rs` pins JSONL reads to `session_start` version 2 and abstains on missing headers, unknown versions, or malformed parent graphs.

- Complete history (`crates/rimz/src/agents/adapters/droid/transcript.rs::parse_messages`) walks the `parentId` chain backwards from the latest visible message because rewinds and branches form a tree; suffix streaming (`parse_assistant_suffix`) reads appended visible assistant records in physical order because a suffix lacks ancestors. Records with `visibility` or `hookEventName`, and non-`text` blocks, stay out of history.
- `crates/rimz/src/agents/adapters/droid/transcript.rs::telemetry` reads `<session-id>.settings.json` and the JSONL header via `settings_snapshot` before checking `prior_stat` (settings stat plus JSONL `TranscriptCompanionStat`), so only the tail projection and patch emission sit behind the stat gate. The turn-end cost fallback (`crates/rimz/src/hook_drain/lifecycle/context.rs::supplement_realtime_cost`) publishes the settings path with a settings-only stat; the next refresh accepts either path and restores the JSONL path.
- Root cumulative `tokenUsage` feeds session usage (`inclusiveTokenUsage` and `factoryCredits` are ignored), while `lastCallTokenUsage` feeds the `Call` reading in [adapter.md](./adapter.md#context-reading-decision-table). When a `compaction_state` record sits after the latest visible assistant message in physical tail order (`tail_projection`), `local_context_refresh` drops stale `lastCallTokenUsage` and emits `AgentTokenUsage::cleared` until a post-compaction assistant message lands.
- When the latest visible `message` tail record is an assistant `AskUser` `tool_use` with a parseable timestamp, `local_context_refresh` emits a `NativeWait` settle cleared by any later visible `message` record.

For `custom:` selectors, `crates/rimz/src/agents/adapters/droid/config.rs::resolve_model` mirrors Droid 0.218.2's catalogue filter, folder precedence, and four-step lookup ([custom models](../../externals/agent-adapter/droid-reference.md#custom-models)) and returns only a model id, display name, and context limit, so credentials and endpoints never leave `config.rs`. The user folder follows `droid_settings_path` (`RIMZ_DROID_SETTINGS` moves it), a malformed or unreadable present `settings.json` or `settings.local.json` or an unsupported wire protocol on a kept entry abstains (a rejected or unreadable legacy `config.json` is skipped), and an unresolved selector yields no `model_id`, capacity, or cost, using `crates/rimz/src/agents/model_display.rs::strip_factory_custom_selector` for `-<number>` display fallback.

## Account and cost

`AccountCapability` stays empty because Droid exposes no published plan, quota, or rate-limit API (`droid doctor --json --auth` is not called).

Droid writes no USD figure, so `crates/rimz/src/agents/adapters/droid/spend.rs::price_exact_model` prices root cumulative counters at linear base rates (`Pricing::session_cost`, never guessing per-request long-context tiers from cumulative totals) only against an exact price-book row for a built-in id or resolved custom model (never fuzzy family matching, and never a zero-cost unknown row so cumulative totals never land unpriced). Thinking tokens price as output, cache creation as cache write, and cache reads as cache read; context capacity prefers a positive custom `maxContextLimit`, else the exact price row's `max_input_tokens`. A refresh without an exact price clears card cost; a price-book update alone does not trip the stat gate, so repricing waits for the next file write or `Stop` (`supplement_realtime_cost`, which calls `spend::parse` where built-in pricing needs no sibling JSONL header while custom identity requires a validated v2 `cwd`).

Card cost carries `Session` coverage for cockpit spend and live budgets. `DroidAdapter` keeps the empty default `spending_sources`, so Droid stays out of fleet historical walks, `rimz stats`, provider and account totals, and account-day caps ([spending.md](./spending.md)).

## Known gaps

`rimz coverage --wiring` prints the support grids ([support grids](./adapter.md#support-grids)). These gaps have a reason worth recording:

- The adapter stays on the stock interactive pane rather than the worker's JSON-RPC transport. A direct supervised `droid exec` integration could add keyed permission and question answers, structured model and effort updates, failed turn outcomes, and identified mission workers, which requires a process-lifecycle and ask-answer path larger than this adapter.
- Launch-time model and effort selection waits on a typed, multi-field provider settings-file contract on `AgentDefinition` for interactive `--settings <path>`.
- In-place `/compress` has no closing hook, so the bracket closes only on the next lifecycle signal or after `COMPACTING_WINDOW_SECS`; Droid's `compaction_state` record has no published durability contract.
- A `/handoff` close cannot also register the successor because `decode_hook` emits one observation per event; registering both needs a kind-agnostic multi-observation or session-replacement abstraction.
- Hook commands resolve `rimz` through `PATH` rather than an absolute path, matching the shared built-in installer so trust hashing, drift detection, and upgrades stay uniform.
- `~/.factory/hooks.json` is outside the managed install: how Droid merges it with `settings.json` hooks or moves user edits between them is undocumented, and owning both files needs a multi-file install source.
- Whether `/compress` on an idle session prompts for confirmation is unverified; if it does, RimZ's compaction verb waits on the user.
- No logged-in live-pane check covers `/handoff` session replacement, typed notifications from the internal worker, or the first-turn posture of each permission suffix.
