# OMP adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer. Accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md), and the upstream contract in [omp-reference.md](../../externals/agent-adapter/omp-reference.md).

`crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter` shares nothing with Pi's adapter: no home key, no extension file, and no decoder. RimZ authors and installs one whole TypeScript extension (`crates/rimz/src/agents/adapters/omp/extension.ts`) through `crates/rimz/src/agents/adapters/omp/mod.rs::OMP_SOURCE`, so the envelope schema is RimZ's and drift between extension and decoder is a RimZ bug.

## The extension

No handler makes OMP wait for RimZ except `session_shutdown`. This matters most for `tool_call`, because OMP treats a thrown or timed-out `tool_call` handler as a block ([upstream](../../externals/agent-adapter/omp-reference.md#lifecycle-and-blocking-decisions)). `session_shutdown` returns the delivery promise so OMP awaits queued envelopes inside its two-second shutdown budget.

`feed` builds each envelope when its event fires and chains `send` onto one promise so helpers execute in event order; without serialization, a slow `session_start` helper could land after `before_agent_start` and reset a running card to idle.

After a final `agent_end` (one without `willContinue`), the extension drops `tool_execution_end` for `ask` and every `tool_approval_resolved`, because both decode to `ToolUsed` and would reopen a row resting at `Success` or `Idle`. Late `tool_execution_end` events for other tools still fire and can reopen it.

Both the extension and `crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::decode_hook` raise an ask only when `has_ui` is true. A headless OMP has nobody to answer: it follows `tool_approval_requested` at once with `tool_approval_resolved(false)`, and `ask` throws ([upstream](../../externals/agent-adapter/omp-reference.md#extension-dispatch-and-decisions)).

On `session_switch` to a different id, the extension ends the old session and registers the new one by id and directory only, so the old session's model, effort, and context are not stamped onto it. The cached rate-limit windows are not cleared, so later envelopes repeat them until a provider response with recognized rate-limit headers replaces them. Same-id switches, such as OMP's `reload()` resume event, feed nothing.

Launch reminders arrive through `SystemTextChannel::ExtensionEnv` (`RIMZ_LAUNCH_REMINDERS`, [fleet.md](../harness/fleet.md#launch-reminders)) rather than `--append-system-prompt`, which replaces the user's discovered `APPEND_SYSTEM.md` ([upstream](../../externals/agent-adapter/omp-reference.md#extension-dispatch-and-decisions)). The extension claims the variable once per JS realm under a global symbol (task children share the realm) and deletes it from `process.env` so spawned child processes do not inherit it.

## Hooks and lifecycle

`crates/rimz/src/agents/adapters/omp/mod.rs::OMP_HOOKS` marks `tool_call` and `tool_approval_requested` blocking because the native UI blocks OMP; every RimZ reply is empty stdout and never answers or denies a tool. A pane uses `SamePaneSessionPolicy::FollowLatest` because OMP switches sessions in place ([instances.md](./instances.md#same-pane-ownership)).

## Install and launch

`crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::config_home` reads `HOME` alone. Following Pi's home key risks overwriting Pi's own `rimz.ts`, and XDG never moves OMP's extension directory. With no home-override key, named RimZ accounts are unsupported. `crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::hooks_disabled` refuses a non-default profile and any nonempty `PI_CONFIG_DIR` or `PI_CODING_AGENT_DIR`, because the extension is installed only at `~/.omp/agent` ([accepted values](../../reference/agent-support.md#omp)). Restart OMP after refreshing the extension because OMP has no built-in `/reload` command.

`crates/rimz/src/agents/adapters/omp/mod.rs::OMP_DESCRIPTOR` uses `PromptStyle::PositionalAfterDoubleDash` so `--` shields a prompt that matches a subcommand name such as `config`. Plan maps to `--approval-mode always-ask` because no OMP launch flag enters plan mode with approvals kept: `--plan` selects a model role, and `--plan-yolo` approves execution by itself ([upstream](../../externals/agent-adapter/omp-reference.md#executable-and-launch-arguments)). On the host, a profile `skills` list warns and leaves every skill callable (`HostSkills::Unsupported`), because RimZ does not use OMP's `--skills` glob filter. Scoped isolation restricts skills through `ManualSkill::Frontmatter` ([sandbox.md](../sandbox.md#profile-skill-views)).

## Context and transcript

Context projection follows the `omp` row in [adapter.md](./adapter.md#context-reading-decision-table) and the shared [author rules](./adapter.md#context-reading-author-rules) via `crates/rimz/src/agents/adapters/omp/payloads.rs::reading`. There is no transcript-tail gauge because `ctx.getContextUsage()` supplies live figures in-process, and envelopes carry no dollar figures (see [Cost](#cost)).

## Account and balance

The adapter never opens `agent.db`, OMP's SQLite store, because it holds plaintext credentials beside other agent state ([upstream](../../externals/agent-adapter/omp-reference.md#credentials-trust-and-approvals)). Login identity, plan, and direct account usage therefore stay unknown. Rate-limit windows come only from provider response headers captured in `after_provider_response` and are marked `WindowSource::BestEffort` in `crates/rimz/src/agents/adapters/omp/payloads.rs::window`, because a pane can switch backing providers without binding an account.

## Cost

`crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::spending_sources` scans `<HOME>/.omp/agent/sessions`, plus `$XDG_DATA_HOME/omp/sessions` only when `$XDG_DATA_HOME/omp` exists as a directory (matching OMP's XDG activation rule). `crates/rimz/src/agents/adapters/omp/mod.rs::OmpAdapter::spending_session_id` requires a trailing UUID after `_` so main-session files (`<timestamp>_<uuidv7>.jsonl`) are parsed and task child files are skipped.

`crates/rimz/src/agents/adapters/omp/spend.rs::parse` reads the first two lines for the `session` header because OMP places a mutable 256-byte `title` slot on line 1. It counts assistant `message.usage` and standalone `model_usage` records across every appended branch rather than only the active window OMP's session stats sum ([upstream](../../externals/agent-adapter/omp-reference.md#model-context-and-accounting)); `compaction` and `branch_summary` carry no usage. It recounts the file (`SpendUpdate::Replace`) when the header id changes or the file is shorter than the cursor, because OMP can rewrite or discard history in place; an in-place rewrite that keeps the id and does not shrink below the cursor goes undetected. A non-negative finite `usage.cost.total` is OMP's accounting figure, not an invoice; without it, the price book prices the split.

Dollars arrive at turn end through history reconciliation (`RealtimeCostReconciliation::Replace`) because `model_usage` never reaches extension handlers, so pushing assistant-only live totals would overwrite the fuller reconciled figure.

## Known gaps

- `--session-dir` and `PI_CODING_AGENT_SESSION_DIR` pass launch preflight but store history outside the scanned roots, so that spend is missed. An `omp` launched from a named-Pi pane inherits `PI_CODING_AGENT_DIR` and refuses with the fix to unset it; RimZ does not strip another provider's exported home.
- Task children return early in every extension handler and are excluded from spend. Whether parent records already include child usage is unverified, so counting both risks double-counting.
- `agent_end` without `willContinue` ends the RimZ turn, but no extension settlement event proves complete RPC quiescence, so background work can outlive the displayed end. Background parking, background shells, and idle-timeout notifications are unsupported.
- A failed manual compaction emits no closing event, so the card can stay compacting until later lifecycle activity.
- Plan review is unsupported: OMP opens a review from idle, and a keyed close folds the row to `Running` instead of `Idle`, which would reopen a settled turn.
- `rimz answer` is unsupported; answer native approvals and questions in the OMP pane.
- Only the prebuilt `omp` process name is matched; a Bun package install is not detected, and claiming generic `bun` would collide with OpenCode.
- Raw `--no-extensions`, `--trusted-extension`, or `--profile` flags can bypass the extension because `hooks_disabled` checks the environment, not argv.

## Verified against omp 18.11.1

Install (`rimz hooks install omp`), `rimz doctor` reporting, prompt shielding, prebuilt identity, and local lifecycle delivery were verified in an isolated no-credential tmux run against the 18.11.1 prebuilt ([isolated live proof](../../externals/agent-adapter/omp-reference.md#isolated-live-proof), [artifact evidence](../../externals/agent-adapter/omp-reference.md#verified-against-the-installed-18111-artifact)). Real-provider auth and billing, live native asks and compaction, and Bun package launches remain unverified.
