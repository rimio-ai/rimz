# OMP adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer. Accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md), and the upstream contract in [omp-reference.md](../../externals/agent-adapter/omp-reference.md).

`crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter` shares nothing with Pi's adapter: no home key, no extension file, and no decoder. RimZ authors and installs one whole TypeScript extension (`crates/rimz/src/agents/adapters/omp/extension.ts`) through `crates/rimz/src/agents/adapters/omp/mod.rs::OMP_SOURCE`, so the envelope schema is RimZ's and drift between extension and decoder is a RimZ bug.

## The extension

Every handler is passive and returns without awaiting RimZ (`tool_call` included), because OMP treats a thrown or timed-out `tool_call` handler as a block ([upstream](../../externals/agent-adapter/omp-reference.md#lifecycle-and-blocking-decisions)). Only two handlers return a value: `before_agent_start` returns the appended `systemPrompt`, and `session_shutdown` returns the delivery promise so OMP awaits queued envelopes inside its two-second shutdown budget.

`feed` builds each envelope when its event fires and chains `send` onto one promise so helpers execute in event order; without serialization, a slow `session_start` helper could land after `before_agent_start` and reset a running card to idle. Each child runs with `RIMZ_AGENT_PID` set to OMP's own PID for [hook ingress](./adapter.md#the-feed) and resolves silently on spawn or pipe failure.

After a final `agent_end` (one without `willContinue`), the extension drops `tool_execution_end` for `ask` and every `tool_approval_resolved`: both decode to `ToolUsed`, which would reopen a settled row. The next `session_start`, `session_switch` to a new id, or `before_agent_start` clears the settled flag.

Headless runs never raise Waiting because headless OMP emits `tool_approval_requested` followed immediately by `tool_approval_resolved(false)` and `ask` throws without UI ([upstream](../../externals/agent-adapter/omp-reference.md#extension-dispatch-and-decisions)). Both the extension and `crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::decode_hook` gate asks on `has_ui`.

On `session_switch` to a different id, the extension emits `session_shutdown` for the active id (when set) followed by a `session_start` carrying only `session_id` and `cwd`. OMP restores model, effort, and context after `session_switch` fires, so blanking them avoids stamping stale values from the old session. Same-id switches, such as OMP's `reload()` resume event, feed nothing.

Launch reminders arrive through `SystemTextChannel::ExtensionEnv` (`RIMZ_LAUNCH_REMINDERS`, [fleet.md](../harness/fleet.md#launch-reminders)) rather than `--append-system-prompt`, which replaces the user's discovered `APPEND_SYSTEM.md` ([upstream](../../externals/agent-adapter/omp-reference.md#extension-dispatch-and-decisions)). The extension claims the variable once per JS realm under a global symbol (task children share the realm) and deletes it from `process.env` so spawned child processes do not inherit it.

## Hooks and lifecycle

`crates/rimz/src/agents/adapters/omp/mod.rs::OMP_HOOKS` marks `tool_call` and `tool_approval_requested` blocking because the native UI blocks OMP; every RimZ reply is empty stdout and never answers or denies a tool. An `agent_end` without `willContinue` does not prove that OMP's background work has settled. A pane uses `SamePaneSessionPolicy::FollowLatest` because OMP switches sessions in place ([instances.md](./instances.md#same-pane-ownership)).

## Install and launch

`crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::config_home` reads `HOME` alone and declares no home-override key, so named RimZ accounts are unsupported; following Pi's home key risks overwriting Pi's own `rimz.ts`, and XDG never moves OMP's extension directory. `crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::hooks_disabled` refuses any relocated profile or directory (`OMP_PROFILE`, `PI_PROFILE`, `PI_CONFIG_DIR`, `PI_CODING_AGENT_DIR`), honoring OMP's rule that an empty `OMP_PROFILE` still overrides `PI_PROFILE` ([upstream](../../externals/agent-adapter/omp-reference.md#paths-files-and-approval-flags)). Restart OMP after refreshing the extension because OMP has no built-in `/reload` command.

`crates/rimz/src/agents/adapters/omp/mod.rs::OMP_DESCRIPTOR` uses `PromptStyle::PositionalAfterDoubleDash` so `--` shields a prompt that matches a subcommand name such as `config`. Plan maps to `--approval-mode always-ask` because OMP has no plan permission mode (`--plan` selects a model role), `auto-approve` runs as yolo (`AutoApproveSupport::RunsAsYolo`), and launching without a permission mode keeps OMP's native yolo default ([upstream](../../externals/agent-adapter/omp-reference.md#executable-and-launch-arguments)). On the host, `HostSkills::Unsupported` warns and leaves all skills callable because OMP has no CLI skill-restriction switch, while scoped isolation restricts skills through `ManualSkill::Frontmatter` ([sandbox.md](../sandbox.md#profile-skill-views)).

## Context and transcript

Context projection follows the `omp` row in [adapter.md](./adapter.md#context-reading-decision-table) and the shared [author rules](./adapter.md#context-reading-author-rules) via `crates/rimz/src/agents/adapters/omp/payloads.rs::reading`. There is no transcript-tail gauge because `ctx.getContextUsage()` supplies live figures in-process, and envelopes carry no dollar figures (see [Cost](#cost)).

## Account and balance

The adapter never opens `agent.db`, OMP's SQLite store, because it holds plaintext credentials beside other agent state ([upstream](../../externals/agent-adapter/omp-reference.md#credentials-trust-and-approvals)). Login identity, plan, and direct account usage therefore stay unknown. Rate-limit windows come only from provider response headers captured in `after_provider_response` and are marked `WindowSource::BestEffort` in `crates/rimz/src/agents/adapters/omp/payloads.rs::window`, because a pane can switch backing providers without binding an account.

## Cost

`crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::spending_sources` scans `<HOME>/.omp/agent/sessions`, plus `$XDG_DATA_HOME/omp/sessions` only when `$XDG_DATA_HOME/omp` exists as a directory (matching OMP's XDG activation rule). `crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::spending_session_id` requires a trailing UUID after `_` so main-session files (`<timestamp>_<uuidv7>.jsonl`) are parsed and task child files are skipped.

`crates/rimz/src/agents/adapters/omp/spend.rs::parse` reads the first two lines for the `session` header because OMP places a mutable 256-byte `title` slot on line 1. It counts assistant `message.usage` and standalone `model_usage` records across every appended branch rather than only the active window OMP's session stats sum ([upstream](../../externals/agent-adapter/omp-reference.md#model-context-and-accounting)); `compaction` and `branch_summary` carry no usage. A header id change, file shrinkage, or truncation to zero bytes emits `SpendUpdate::Replace` because OMP can rewrite or discard history in place. A non-negative finite `usage.cost.total` is OMP's accounting figure, not an invoice; without it, the price book prices the split.

Dollars arrive at turn end through history reconciliation (`RealtimeCostReconciliation::Replace`) because `model_usage` never reaches extension handlers, so pushing assistant-only live totals would overwrite the fuller reconciled figure. That leaves realtime cost `Partial`, and excluding task child files leaves history `Partial`.

## Known gaps

- Only `~/.omp/agent` is wired: relocated profiles and homes refuse, named RimZ accounts are unsupported, and session-only relocation (`--session-dir`, `PI_CODING_AGENT_SESSION_DIR`) passes the preflight but stores history outside the scanned roots. An `omp` launched from a named-Pi pane inherits `PI_CODING_AGENT_DIR` and refuses with the fix to unset it; RimZ does not strip another provider's exported home.
- Task children return early in every extension handler and are excluded from spend. Whether parent records already include child usage is unverified, so counting both risks double-counting.
- `agent_end` without `willContinue` ends the RimZ turn, but no extension settlement event proves complete RPC quiescence, so background work can outlive the displayed end. Background parking, background shells, and idle-timeout notifications are unsupported.
- A failed manual compaction emits no closing event, so the card can stay compacting until later lifecycle activity.
- Plan review is unsupported: OMP opens a review from idle, and a keyed close folds the row to `Running` instead of `Idle`, which would reopen a settled turn.
- There is no live dollar push, credential-store identity or plan, direct account query, or `rimz answer`; answer native approvals and questions in the OMP pane.
- Only the prebuilt `omp` process name is matched; a Bun package install is not detected, and claiming generic `bun` would collide with OpenCode.
- Raw `--no-extensions`, `--trusted-extension`, or `--profile` flags can bypass the extension because `hooks_disabled` checks the environment, not argv.

## Verified against omp 18.11.1

Install (`rimz hooks install omp`), `rimz doctor` reporting, prompt shielding, prebuilt identity, and local lifecycle delivery were verified in an isolated no-credential tmux run against the 18.11.1 prebuilt ([isolated live proof](../../externals/agent-adapter/omp-reference.md#isolated-live-proof), [artifact evidence](../../externals/agent-adapter/omp-reference.md#verified-against-the-installed-18111-artifact)). Real-provider auth and billing, live native asks and compaction, and Bun package launches remain unverified.

The repeatable Node-driven guard suite lives in [`crates/rimz/tests/integration/examples/omp_extension.rs`](../../../crates/rimz/tests/integration/examples/omp_extension.rs) (`extension_orders_delivery_without_blocking_native_handlers` and its companion compaction, zero-usage, fractional-percent, and reset/tree tests), skipping when `node` is not on `PATH`.
