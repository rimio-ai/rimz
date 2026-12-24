# Qwen Code adapter

> Read [model.md](./model.md) for the provider-neutral agent model, [adapter.md](./adapter.md) for the integration layer every adapter implements, [providers.md](./providers.md) for accounts and balances, and [spending.md](./spending.md) for spend and pricing. The raw upstream protocol is in [qwen-reference.md](../../externals/agent-adapter/qwen-reference.md).

`crates/rimz/src/agents/adapters/qwen/mod.rs::QwenAdapter` integrates Qwen Code through native hooks in Qwen's `settings.json`, a wrapped command-mode statusline, and the session JSONL Qwen writes under its runtime tree. Effective provider selection, the Alibaba quota probe, payloads, statusline projection, installation, and spend parsing stay inside `crates/rimz/src/agents/adapters/qwen/`, and other code reads them through provider-neutral capabilities.

## Hooks

### Install

Install writes the JSONC settings file resolved from caller `login_env` by `crates/rimz/src/agents/adapters/qwen/install.rs::qwen_settings_path`: non-empty `RIMZ_QWEN_SETTINGS`, else `$QWEN_HOME/settings.json`, else `$HOME/.qwen/settings.json`; every account, quota, and credential read uses the same file. An entry is RimZ's when it carries `_rimz_managed` or every handler's command contains `RIMZ_HOOK_MARKER` (`rimz hooks feed --source qwen`). `QwenAdapter::hook_env_keys` captures `QWEN_RUNTIME_DIR` so the apply worker matches the hook's runtime tree.

Two traps sit in `crates/rimz/src/agents/managed_json_hooks.rs`:

- Install refuses an existing `async: true` handler only on a `_rimz_managed` entry whose matcher matches a synchronous catalog event (`reject_async_blocking`); entries owned only by the command marker are replaced without that check.
- `crates/rimz/src/agents/managed_json_hooks.rs::ManagedJsonHookSpec::installed_at` checks matcher, ownership, a `type: "command"` handler carrying the marker, absence of `async: true` on synchronous events (`HandlerAsync`), and the statusline (`crates/rimz/src/agents/managed_statusline.rs::install_satisfied`, since Qwen sets `required_for_install`), never the timeout. An entry with another timeout still reads as installed, though `ManagedJsonHookSpec::outdated_at` reports it so room entry, `rimz setup`, and `rimz doctor` flag or offer a refresh until rewritten.

### Event mapping and asks

`crates/rimz/src/agents/adapters/qwen/mod.rs::QwenAdapter::decode_hook` maps events via `lifecycle_signal` and `qwen_lifecycle` with empty hook stdout on the neutral path. Beyond standard `QWEN_HOOKS` mappings (`PostToolUse`, `PostToolUseFailure`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `SessionEnd`, and no-signal `Notification`), six events carry conditions:

| Native event | RimZ signal |
| --- | --- |
| `SessionStart` | `Registered`; source `compact` emits a compaction echo (`CompactionEnded { auto: None, echo: true }`), and `startup` and `clear` mark `SessionOrigin::Fresh` |
| `UserPromptSubmit` | `TurnStarted`, preferring `submitted_prompt` over `prompt` (which is expanded on the core send path; [event catalog](../../externals/agent-adapter/qwen-reference.md#event-catalog)). A present but blank `prompt` starts no turn |
| `PreToolUse` (`ask_user_question\|exit_plan_mode`) | question or plan-approval wait, keyed by `tool_use_id` |
| `PermissionRequest` | permission wait; the two gate tools classify as question and plan-approval waits |
| `Stop` | `TurnEnded`; a pending `background_tasks` entry or a cron whose status is absent or not `completed` or `failed` keeps the parent parked (Qwen crons omit `status`, so any listed cron parks), leaving an open keyed wait open ([model.md](./model.md#waiting-and-asks)) |
| `StopFailure` | errored `TurnEnded`; `rate_limit` maps to `PausedRateLimit`, `server_error` to `PausedOverloaded`, `loop_detected` to `Failed`, and any other error classifies by its label (`TurnErrorClass::classify_label`) |

A question or plan approval arrives via synchronous `PreToolUse` on `ask_user_question|exit_plan_mode`, which Qwen fires before its approval checks, and again via `PermissionRequest` before Qwen shows its dialog (a stage an auto-allowed call skips). The `PreToolUse` wait keys on `tool_use_id` and closes on the matching `PostToolUse` or `PostToolUseFailure`; because Qwen sends no `tool_use_id` on `PermissionRequest`, that wait replaces the keyed one with a keyless one that any completed tool closes. Neither close opens a prompt boundary.

### Subagents

`SubagentStart` and `SubagentStop` populate child id `agent_id`, parent root `session_id`, and task `agent_type`; at both ends `qwen_lifecycle` reads `<project>/subagents/<session-id>/agent-<agent-id>.meta.json` best-effort via `crates/rimz/src/agents/adapters/qwen/payloads.rs::read_subagent_meta` for description, plus model (`persistedCliFlags.model`) when the payload has none and task (`agentType`, else `subagentName`) when the payload omits `agent_type`. Every child parents to the root session ([Known gaps](#known-gaps)).

### The hook owner process

Installed commands export `RIMZ_AGENT_PID=$PPID`. Qwen runs `StopFailure`, `MessageDisplay`, and `SessionDelete` hooks under a detached Node supervisor, so for `StopFailure` (the only one RimZ installs) that pid is the supervisor, not Qwen ([output and exit codes](../../externals/agent-adapter/qwen-reference.md#output-and-exit-codes)). `crates/rimz/src/agents/adapters/qwen/process.rs::hook_owner_pid` recognizes `qwen` or `node` carrying `--input-type=commonjs --eval` and substitutes its `qwen` or `node` parent if not also a supervisor; any Node parent passes by program name, while a supervisor reparented to pid 1 reports no owner so the session keeps its prior runtime owner.

## Launch

### Preflight and settings layers

`QwenAdapter::min_version` enforces Qwen `0.25.1` or newer so hook timeouts use seconds (an unreadable version abstains). Because RimZ tracks Qwen only through hooks, `crates/rimz/src/agents/adapters/qwen/settings.rs::hook_blocker` refuses a launch whose configuration disables them, naming the setting, source, and fix:

| Source | Refuses when |
| --- | --- |
| `tools.executionSandbox` | an object in the system-defaults, user, or system layer; a workspace value does not count |
| `disableAllHooks` | `true` in the highest layer that sets it, workspace included (RimZ reads the workspace layer even where Qwen would not trust the folder) |
| `--safe-mode` | on in its last setting in launch argv (before `--`); `--no-safe-mode`, `--safe-mode=false`, and `--safe-mode false` turn it off |
| `--bare` | on in its last setting in launch argv (before `--`); `--no-bare`, `--bare=false`, and `--bare false` turn it off |
| `QWEN_CODE_SAFE_MODE` | truthy (`1`, `true`, `yes`, `on`), unless the last safe-mode setting in launch argv (before `--`) turns it off |
| `QWEN_CODE_SIMPLE` | truthy; `--no-bare` does not override it |

`crates/rimz/src/agents/adapters/qwen/settings.rs::layers` loads system defaults, user (`QwenAdapter::config_home`), workspace (`<cwd>/.qwen/settings.json`, skipped when cwd equals home or is absent), and system settings lowest-to-highest for launch refusals and spend discovery, skipping missing, unreadable, or malformed files so Qwen reports its own errors.

### Argv and system prompt

`default_model` stays `None` because Qwen's `security.auth.selectedType` can route to a provider with its own model catalog, where a RimZ default could name a model that provider lacks; a Markdown definition's model preset passes `--model` explicitly.

`system-prompt-file` travels as a path in `QWEN_SYSTEM_MD` rather than argv ([fleet.md](../harness/fleet.md#system-prompt-composition)) because Qwen's `--system-prompt` takes text: the file's contents never enter process argv, though launch reminders do through `--append-system-prompt`. Because `PresetArgMatcher::EnvPathVar` matches no argv flag, a `--system-prompt` passed after `--` stays in argv beside `QWEN_SYSTEM_MD`, and `--system-prompt` takes precedence ([CLI and environment reference](../../externals/agent-adapter/qwen-reference.md#cli-and-environment-reference)).

## Context and transcript

### Hook-boundary usage

At `SessionStart` and `Stop`, `crates/rimz/src/agents/adapters/qwen/mod.rs::usage_from_transcript` reads the whole transcript (tool hooks skip it). `crates/rimz/src/agents/adapters/qwen/payloads.rs::fold_transcript` indexes by `uuid` (last write wins), starts at the newest non-sidechain record (`!record.is_sidechain()`), and walks `parentUuid` links (stopping at missing parents or cycles) so rewinds drop abandoned branches; transcripts without a usable root `uuid` keep physical order.

`crates/rimz/src/agents/adapters/qwen/payloads.rs::FoldedTranscript::latest_active_usage` fences at the latest `system/chat_compression` (keeping history and `custom_title` intact) and selects the newest post-fence active-root `assistant` `usageMetadata` for the `Call` reading ([adapter.md](./adapter.md#context-reading-decision-table)). At `Stop`, `qwen_lifecycle` accepts that split only when it matches the stopped turn against the call's nearest earlier active-root `user` opener other than `mid_turn_user_message` (cron and notification openers included): when both `prompt_id` values exist, they must match (a trailing `tool_result` withholds the opener's id via `awaits_final_call` because the turn's final call is not yet on disk); otherwise `promptTokenCount` must equal payload `input_tokens` when present. On rejection, `Stop` falls back to scalar `input_tokens` or `context_usage` (`OccupancyOnly(ProviderFigure)`), else emits `crates/rimz/src/agents/observation.rs::AgentUsageSummary::cleared` so a prior turn's call never joins a later statusline count. Output-inclusive `totalTokenCount` never supplies occupancy, and malformed optional usage fields stay absent without discarding the record. Unless `Stop` carries scalar `input_tokens` or `context_usage`, which wins, a readable transcript ending at `chat_compression` with no newer assistant call emits an explicit clear, an uncompressed readable transcript with no usage emits explicit zero (`OccupancyOnly(ProviderFigure, 0)`), and an unreadable transcript stays unknown. The latest active `system/custom_title` sets card description until superseded; before one exists, the shared rollup keeps the first usable prompt.

### Statusline and replay

Install wraps a command-mode `ui.statusLine` (or adds one when absent) to feed `rimz statusline feed --source qwen` while preserving the user's command under `_rimz_wrapped`; `managed_statusline::wrap_allowed` leaves non-command statuslines untouched so context comes from hooks alone. `crates/rimz/src/agents/adapters/qwen/statusline.rs::StatuslinePayload::into_context` publishes readings per [adapter.md](./adapter.md#context-reading-decision-table), keeping `used_percentage` as a companion beside `current_usage` only without a positive window and stripping leading `[provider]` prefixes from model display names; explicit zero clears occupancy after compaction. Cumulative `metrics.models` counters feed only `StatuslinePayload::cost`, never card token categories.

`crates/rimz/src/agents/adapters/qwen/mod.rs::parse_messages` replays active-root history (`user` without subtype, absent or `real_user` provenance, and no `backgroundTurn` as human turns; `user` with `mid_turn_user_message` as steering; `assistant` as replies), omitting other user subtypes, system, unknown, and sidechain records (system and unknown still link ancestry) and joining only non-thought `text` parts. Streaming (`rimz agents wait --stream`, `-p --stream`) uses `parse_physical_assistant_messages` over physical root `assistant` records because an appended page can reference a parent before the byte cursor.

## Account and balance

### Effective selection

`crates/rimz/src/agents/adapters/qwen/selection.rs::resolve` reads Qwen's JSONC settings file from [Install](#install) and joins `security.auth.selectedType`, `model.name`, `baseUrl`, `modelProviders`, `providerProtocol`, and declared `envKey` because transport protocol alone never identifies the biller. Under either OpenAI bucket (including `providerProtocol` aliases), `wireApi` (`responses` or `chat-completions`) overrides the bucket's protocol; `wireApi` under any other protocol makes the model unusable, and an explicit `model.provider` does not bypass effective route classification:

- Exact official Alibaba Coding Plan endpoint (International or China) with the credential its `envKey` declares, or the protocol's default key when it declares none, resolves metered `SubProvider` Alibaba with region.
- Direct OpenAI (`openai`, `openai-responses`), Anthropic, or Gemini API key on its official endpoint resolves unmetered `"API key"`.
- Missing settings file, missing `selectedType`, or missing credential resolves `LoggedOut`.
- Custom endpoints, ADC or external credential managers, a model without exactly one match in a non-empty `modelProviders`, an unreadable or malformed settings file, no resolvable home, or a credential that cannot be read or evaluated resolve `Unavailable`.

Credentials resolve from login env, then `.env` beside the settings file, then settings `env` (staying in memory). `Selection::account_key` computes a domain-separated SHA-256 over provider, region or `direct`, variable name, and secret, giving one identity regardless of source and rotating on key change without exposing credential or key text.

### Alibaba quota

The Alibaba quota read is experimental. `crates/rimz/src/agents/adapters/qwen/alibaba_usage.rs::probe` posts the API key to the region's fixed Alibaba console host with no cookies, endpoint override, redirect, or cross-region fallback. `crates/rimz/src/agents/adapters/qwen/alibaba_usage.rs::push_window` sets `fixed_period: true` on the 30-day window so its countdown runs at zero usage while 5-hour and 7-day windows keep sliding-window detection ([not-started windows](./providers.md#not-started-windows)), retains integer `WindowAmount` counts so the dashboard can mark a tighter longer allowance with a ceiling tick ([sidebar.md](../../interface/sidebar.md)), and floors percentages so `99.5%` does not block a launch. `select_instance` takes the first explicitly active instance or a sole non-inactive one, returns `None` for a list that holds no instance, and fails any other; `parse_response` falls back to top-level quota only with no instance list or when a list of at most one entry yields no quota. Cache entries key on login and exact scope and store the account key: switching region or provider uses another entry, and switching key within a scope replaces it, so old windows neither paint nor gate the new account.

### Managed launches

Qwen is the one adapter that binds a fresh supervised launch to an exact account ([account scope](./providers.md#account-scope)). Fresh supervised launches (`-p`, subagents, or loop-task agent fires) start in `PendingResolution`; once cwd, launch env, model, and argv are final, `crates/rimz/src/agents/adapters/qwen/selection.rs::resolve_managed_launch` returns `Bound` for a proven Alibaba account or `Unresolved`, and a matching exhausted 5-hour, 7-day, or 30-day window with a known future reset blocks launch with exit `125` before any run record or pane exists. Interactive and team launches carry no binding, so no window gates them. It returns `Unresolved` when:

- `QWEN_CODE_SYSTEM_DEFAULTS_PATH` or `QWEN_CODE_SYSTEM_SETTINGS_PATH` is set to a non-blank value.
- A `.qwen/settings.json` other than the user settings file exists in cwd or any ancestor.
- `OPENAI_BASE_URL` or `ANTHROPIC_BASE_URL` resolves from env, `.env`, or settings `env`.
- Argv carries `--continue`, `--resume`, `--fork-session`, `--openai-api-key`, `--api-key`, `--provider`, `--base-url`, or `--auth-type`.
- Definition model, argv `--model` values, `QWEN_MODEL`, and `OPENAI_MODEL` disagree.
- Selection is not an Alibaba Coding Plan account or cannot be resolved.

The guard misses default system settings files, reads `--model` but not `-m`, and does not refuse `-c`, `-r`, `--openai-base-url`, or `--worktree`, so those overrides can bind to the settings file's account while Qwen runs on another ([Known gaps](#known-gaps)).

The binding gates one fresh launch only, never a session identity, because Qwen exposes no session-bound provider identity and an interactive pane can switch providers; hand-launched panes, `--wait` delivery, resumed sessions, displayed status, and reset-timed auto-continue stay unbound.

## Cost

### Discovery

Spend reads only direct `.jsonl` children of `<runtime-base>/projects/<project>/chats/`, excluding child logs and sidecars. `crates/rimz/src/agents/adapters/qwen/spend.rs::runtime_base` resolves `<runtime-base>` from `login_env`: non-empty `$QWEN_RUNTIME_DIR`, else `advanced.runtimeOutputDir` from the highest of system, user, and system-defaults layers with a non-null value (absolute or `~/...` against `HOME`; no cwd, so workspace never counts; an invalid or non-string value falls to Qwen home rather than a lower layer), else `QwenAdapter::config_home`.

### Pricing a transcript

`crates/rimz/src/agents/adapters/qwen/spend.rs::parse_qwen_spend` cold-folds each readable changed file and atomically replaces cached entries (`SpendUpdate::Replace`) so root rewinds retract abandoned branches; it prices active-root `assistant` records plus every physical sidechain `assistant` record (sidechains cannot be rewind-pruned), marking `agentId` and `isSidechain` entries so copied fork and child records dedup downstream. Unpriced models keep tokens at zero dollars and enter pricing refresh; dollars are price-book estimates, not Alibaba quota or provider billing. Because `cachedContentTokenCount` mixes explicit and implicit hits, `crates/rimz/src/agents/pricing/overrides.rs::cache_ratios_for` prices `qwen3-coder-plus` and `qwen3-coder-flash` families at one-fifth of input (implicit rate) when no cache-read rate is published ([spending.md](./spending.md#rates-the-sources-leave-unpublished)), which can overcount explicit hits.

### Live cost

`StatuslinePayload::cost` strips leading `[provider]` prefixes from `metrics.models`, prices each nonzero bucket through `PriceBook`, and suppresses the whole live figure if any nonzero bucket is unpriced rather than publishing a partial subtotal.

## Known gaps

Run `rimz coverage --wiring` for the support grids. These are the gaps with a reason worth recording:

- **Managed-launch guard holes.** The overrides [Managed launches](#managed-launches) names as missed can gate a launch on another account's windows.
- **The runtime sidecar and live registry are unread.** Hooks bind sessions through `RIMZ_AGENT_PID`, leaving no binding before the first hook or across hook gaps; `<session>.runtime.json` or `qwen sessions ps` could supply it, but reading either waits on a shared adapter-owned attribution seam with descendant-process and pid-reuse checks rather than a Qwen-only binding path.
- **`SessionDelete` and nested subagent lineage are unmapped.** RimZ has no provider-neutral signal for a deleted session, and the store and sidebar tree are not proven for parenting a subagent under another subagent via `parentAgentId`.
- **A child's errored close is not typed.** `SubagentStop` fires before Qwen patches the sidecar's `status` ([Subagents](../../externals/agent-adapter/qwen-reference.md#subagents)) and carries no status field, so every child stops clean.
- **Dual output is unused.** `--json-file` with `--input-file` could improve prompt and permission coverage, but changes pane launch ownership and adds control-channel races, so hooks and the native pane stay the decision path.
- **Cost covers token rates only.** Multi-provider endpoints, subscription metering, and provider-specific off-book pricing are unmodeled.
- **Concurrent subagent delivery is unproven.** Qwen scopes hooks per invocation since `0.24.7`, but no live fixture pins concurrent delivery and parent correlation.
- **Some behaviour needs a live check:** native dialog cancellation, runtime-sidecar transitions, and provider-specific billing.
