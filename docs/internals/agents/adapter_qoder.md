# Qoder adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. Accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md). The raw upstream protocol is in [qoder-reference.md](../../externals/agent-adapter/qoder-reference.md), and the user-facing limits are in [agent-support.md](../../reference/agent-support.md#qoder).

`crates/rimz/src/agents/adapters/qoder/mod.rs::QoderAdapter` runs Qoder in its stock interactive pane with native command hooks in `settings.json` as its only signal source; `ContextCapability`, `TranscriptCapability`, `SpendingCapability`, `AccountCapability`, `RuntimeControlCapability`, and `SessionCapability` are empty `impl`s. Upstream evidence is thinner than for most adapters: Qoder CLI 1.1.72 was probed without a login plus traced from its installed bundle, so every hook mapping beyond `SessionStart`, `SessionEnd`, and `Notification` rests on the bundle trace ([evidence boundary](../../externals/agent-adapter/qoder-reference.md#evidence-boundary-and-sources)).

## Launch

`crates/rimz/src/agents/adapters/qoder/mod.rs::QODER_DESCRIPTOR` launches `qodercli`, never the `qoder` dispatcher: `qoder` spawns an inner Node process so a hook's `$PPID` points at that child instead of the pane's process ([upstream](../../externals/agent-adapter/qoder-reference.md#launch-and-configuration)). Prompts use separate arguments (`PromptStyle::Flag("-i")`) because `-i=-x` submits `=-x`.

`crates/rimz/src/agents/adapters/qoder/mod.rs::QoderAdapter::project_skills` uses `.qoder/skills` because Qoder does not read `.agents/skills` ([upstream](../../externals/agent-adapter/qoder-reference.md#project-skills)). `hook_context` stays `None` (see [Context and transcript](#context-and-transcript)), so a supervised run's deadline stop goes through the pane (`crates/rimz/src/harness/deadline.rs::stop_due_by_pane`).

`crates/rimz/src/agents/adapters/qoder/install.rs::MIN_VERSION` is 1.1.72, the only bundle probed. Its closed hook-event enum accepts `QueryEnd`, and no earlier release has been checked ([hook events](../../externals/agent-adapter/qoder-reference.md#hook-events-and-payloads)). An older readable `qodercli` refuses both launch and install (`crates/rimz/src/agents/adapters/qoder/install.rs::QoderAdapter::install_blocker`); an unreadable version abstains.

Node 26 reports kernel `comm` `node-MainThread`, which `runs_as` does not match against `node` in `process_names`. Because installed hooks stamp `$PPID` directly and never reach the ancestor-walk fallback, that gap stays unfixed in shared process matching.

### Launch preconditions and folder trust

`crates/rimz/src/agents/adapters/qoder/settings.rs::hook_blocker` refuses a launch when it sees `QODER_CLI_HOME`, `QODER_CONFIG_DIR_NAME`, or `--config-dir`, or when the highest-precedence setting `disableAllHooks` or `hooksConfig.enabled` turns hooks off. It always reads user settings, reads project and local settings only when user settings trust the folder, and reads the last `--settings` flag before `--` (inline JSONC when starting with `{`, otherwise a path resolved against `cwd`) as the highest-precedence layer.

In an untrusted folder Qoder runs none of its user or `--settings` hooks, losing `SessionStart` and stranding the card as a launch placeholder ([permissions](../../externals/agent-adapter/qoder-reference.md#permissions-and-working-modes)). `crates/rimz/src/agents/adapters/qoder/folder_trust.rs::folder_trust` mirrors Qoder's check of user settings. A folder is trusted when folder trust is off, or when its path equals or sits under an entry of `permissions.trustDirectories` or `permissions.additionalDirectories`, resolving the longest existing ancestor prefix through symlinks for the folder and absolute entries (or keeping them as written if no ancestor resolves) and canonicalizing relative entries. There is no `Restricted` arm because Qoder has no recorded saved-distrust state. Reads accept JSONC, while `crates/rimz/src/agents/adapters/qoder/folder_trust.rs::preview` parses strict JSON so a grant never rewrites a commented file. Unparseable files return a repair message instead. Grants append the launch directory (`cwd`, canonicalizing its longest existing ancestor prefix) to `permissions.trustDirectories`, never `repo_root`. Because trust keys on `cwd`, each fresh worktree needs its own grant unless an ancestor is trusted. Launch-class verdicts and grant paths follow [fleet.md](../harness/fleet.md#every-path-that-builds-a-launch-layout) and [trust.md](../harness/trust.md#provider-folder-trust).

## Hooks

Each handler stamps `RIMZ_AGENT_PID=$PPID` so default hook ingress accepts the pane pid directly without relying on process-name matching. `PermissionRequest` installs synchronous (`SyncEncoding::HandlerAsync`), and install refuses an async RimZ-marked entry for it (`crates/rimz/src/agents/managed_json_hooks.rs::ManagedJsonHookSpec::reject_async_blocking`).

RimZ installs no `PreToolUse` hook because Qoder 1.1.72 reads non-JSON stdout on `PreToolUse` as allow and malformed JSON as deny, so a stray byte would decide a tool call ([hook replies](../../externals/agent-adapter/qoder-reference.md#hook-replies-and-approval-decisions)). Every RimZ reply is empty stdout, which the bundle trace shows leaves `PermissionRequest` to Qoder's native prompt (unconfirmed under a logged-in prompt). Asks reach `rimz asks`, and the user answers them in Qoder's pane.

Key choices in `crates/rimz/src/agents/adapters/qoder/mod.rs::QoderAdapter::decode_hook` and `crates/rimz/src/agents/adapters/qoder/mod.rs::lifecycle`:

- `StopFailure` classifies by `error` when it is `rate_limit`, `server_error`, or `overloaded`, and otherwise by `last_assistant_message`. It ignores `error_type`, which 1.1.72 does not emit ([hook events](../../externals/agent-adapter/qoder-reference.md#hook-events-and-payloads)).
- Esc or Ctrl-C mid-turn emits neither `Stop`, `StopFailure`, nor `PostToolUseFailure`, so undocumented `QueryEnd` with `reason: "abort"` is the sole native interruption signal; `end_turn` maps to nothing so `Stop`'s verdict stands. Because `QueryEnd` carries no turn id, a late or mismatched abort moves a settled row to `idle` ([late-turn reports](./model.md#late-turn-reports)).
- `SubagentStop` decodes `last_assistant_message` as the final message; there are no per-child tokens or transcript replay.
- `Notification` is installed for audit only and maps to no lifecycle or ask signal.

## Context and transcript

No context, transcript, or local-session capability is declared (see the `qoder` row in [adapter.md](./adapter.md#context-reading-decision-table)). Qoder's JSONL zeroes token counts for ordinary models unless custom/BYOK or `EXPOSE_TOKEN_USAGE` is set, and no logged-in transcript schema has been captured, so Claude's parser cannot be assumed to fit ([sessions and transcripts](../../externals/agent-adapter/qoder-reference.md#sessions-and-transcripts)). Hooks inject no `additionalContext` because its model consumption and transcript origin are unverified, and `statusLine` is deferred because its stdin schema is undocumented and wrapping it would rewrite the user's setting.

## Account, cost, and history

All three are unsupported. Qoder exposes no readable local login, plan, or Credits file (the SDK's quota queries are a separate runtime contract), so managed launches resolve `Unsupported` ([account scope](./providers.md#account-scope)); named logins still work through `QODER_CONFIG_DIR`. Live and historical cost are unsupported because ordinary token counts are hidden and Credits have no dollar conversion.

## Known gaps

Unconfirmed logged-in emissions, approval neutrality, `statusLine`, transcripts, older releases, and `--settings` merge semantics are tracked in [live-validation gaps](../../externals/agent-adapter/qoder-reference.md#live-validation-gaps). Outside the adapter's scope: ACP and SDK transports, and the `TaskCreated`, `TaskCompleted`, `TeammateIdle`, and `Setup` events.
