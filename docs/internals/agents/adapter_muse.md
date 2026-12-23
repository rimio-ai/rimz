# Muse adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. The upstream protocol and 1.4.9 captures are in [muse-reference.md](../../externals/agent-adapter/muse-reference.md#149-capture), and user-facing limits are in [agent-support.md](../../reference/agent-support.md#muse).

Managed command hooks are Muse's only signal source. Muse Code 1.4.9 is both the version floor and the only captured release, and every capture ran Muse's offline `echo` provider, which calls no tools. Model tool calls, native approvals, `StopFailure`, model-spawned children, compaction, and real usage have not been observed, so their mappings rest on documented payload shapes ([1.4.9 capture](../../externals/agent-adapter/muse-reference.md#149-capture)).

## Hooks

`crates/rimz/src/agents/adapters/muse/install.rs::render_hooks` omits a `RIMZ_AGENT_PID=$PPID` stamp so the hook command stays shell-neutral; owner discovery walks process ancestors instead ([Hook environment and owner](#hook-environment-and-owner)). Every reply is silent because empty stdout with exit 0 is Muse's documented neutral reply. Only `Interrupt` installs async because Muse 1.4.9 skips a synchronous `Interrupt` handler with an error, while `PermissionRequest` installs synchronous so its Waiting state cannot arrive after the tool finishes.

In `crates/rimz/src/agents/adapters/muse/mod.rs::MuseAdapter::decode_hook`, both `Interrupt` and `Stop` record Muse's native `turn_id` because Muse emits no `Stop` for an interrupted turn; closing the turn stops a late tool report from reopening Running. Tool ids starting with `user_shell_` mark explicit `!` shell input typed by the user, which has no model turn around it, so `decode_hook` drops the lifecycle signal to keep resting cards idle.

Tool approvals route to Muse's pane and have no `rimz answer` path because `PermissionRequest` exposes no question text or options that RimZ extracts. Clarifying questions have no captured hook and do not raise Waiting (`MuseAdapter::decode_hook`). Three approval properties remain unverified: whether the silent reply preserves Muse's native approval UI, whether `PermissionRequest` fires before or after Muse's approval judge decides, and hook latency before the prompt renders.

Muse runs internal reminder children (`skill-reminder`, `goal-reminder`, `verify-reminder`) on ordinary turns, and their hook payloads put the child id in `session_id` while `MUSE_SESSION_ID` stays the root. `crates/rimz/src/agents/adapters/muse/mod.rs::MuseAdapter::hook_ingress` therefore drops hooks before store work whenever `MUSE_SESSION_ID` and `MUSE_THREAD_ID` are both set and differ. Model-spawned children have not been captured, so RimZ projects no child cards.

`crates/rimz/src/agents/adapters/muse/mod.rs::MUSE_HOOKS` omits `SubagentStart` and `SubagentStop` (which would report only internal reminder children) as well as per-LLM-call hooks, `PostToolBatch`, compaction hooks, and delayed `Notification`, because each lacks a capture or a RimZ consumer.

## Install

Ownership in `crates/rimz/src/agents/adapters/muse/install.rs::MuseManagedIntegration` is structural (`owns_settings` checks that `managed_hooks_path` points to RimZ's `rimz-hooks.json`), with no `_rimz_managed` or `_rimz_sync` marker, because Muse 1.4.9 skips any hook group or handler carrying either key. Muse therefore cannot use the marker-based shared JSON installer. [The hook command reference](../../reference/cli/hooks-trust.md#what-install-writes) lists the user-visible edits.

`crates/rimz/src/agents/adapters/muse/install.rs::refuse_old_cli` enforces the 1.4.9 floor because 1.4.9 is the oldest captured release. `settings_candidate` refuses an existing `settings.json` whose `schema_version` is not `1` because Muse refuses to start on it and RimZ does not repair broken settings, and refuses when `managed_hooks_path` names another file so RimZ does not displace another managed hook source. Because `install_blocker` delegates to `preview`, detected installs skip a blocked Muse install while `rimz hooks install muse` reports the refusal ([adapter.md](./adapter.md#hook-install)).

Two discrepancies in `MuseManagedIntegration` are known: `installed` checks whether `managed_hooks_env_vars` is a superset of `passthrough_names`, while `outdated_files` compares the array for exact equality; `uninstall_at` keys `removed_events` solely on whether `rimz-hooks.json` existed, even when `settings.json` alone was cleaned up.

Install reads only user `settings.json` and never reads Muse's enterprise policy planes (`MuseManagedIntegration::installed`), so a passing detection does not prove hooks run under an enterprise policy. Whether a policy can override `managed_hooks_path` or `managed_hooks_env_vars` is unestablished upstream; `muse config status` is Muse's own policy inspection command.

### Hook environment and owner

Muse strips every hook's environment down to a small allowlist, dropping room and pane identity, and passes extra inherited variables only through `managed_hooks_env_vars` on managed hooks. `crates/rimz/src/agents/adapters/muse/install.rs::passthrough_names` exports RimZ's shared hook-env sets plus `MUSE_SESSION_ID` and `MUSE_THREAD_ID`, removing `RIMZ_AGENT_PID` and `RIMZ_HOOK_OWNER_KIND` (stamped by `crates/rimz/src/hook_drain.rs::capture_ingress_env`) and `SHELL` (already passed by Muse). `HookCapability::hook_env_keys` returns the same list so `crates/rimz/src/hook_drain.rs::capture_env` copies both Muse ids into the hook frame.

Adding a name to `HOOK_ENV_NAMES` or `HOOK_ENV_EXTRA_NAMES` in `crates/rimz/src/agents/hook_types.rs` changes `passthrough_names`, causing existing Muse installs to fail detection and re-offer an upgrade. Any variable Muse already passes belongs in `passthrough_names`'s exclusions instead so existing installs do not needlessly re-offer.

Without a PID stamp, `crates/rimz/src/hook_drain/owner.rs::hook_agent_pid` walks hook ancestors for a process matching `crates/rimz/src/agents/adapters/muse/mod.rs::MUSE_DESCRIPTOR`. The `muse` launcher execs a versioned binary (`muse-bin-<version>`) whose Linux `comm` truncates to 15 bytes (`muse-bin-1.4.9-`), so `process_names` declares `muse-bin-<version>` to match the binary without claiming the launcher, while `bin_names` keeps `muse` for pane recognition.

## Launch

In `crates/rimz/src/agents/adapters/muse/mod.rs::MUSE_DESCRIPTOR`, `Auto` passes `--permission-profile :auto-review` explicitly so a launch never inherits the user's default profile, and `Yolo` passes only `--yolo` because Muse refuses `--permission-profile` alongside `--approval-mode` or `--yolo`. Because Muse has no separate `auto-approve` mode, `AutoApproveSupport::RunsAsYolo` runs `auto-approve` as `--yolo` with a warning.

Prompts follow `--` so a leading hyphen is not parsed as an option, but a single-word prompt equal to a Muse subcommand (such as `muse -- resume`) still runs that subcommand; multi-word prompts avoid the collision.

`crates/rimz/src/agents/adapters/muse/mod.rs::MuseAdapter::configure_launch_args` appends `--disable-sandbox` under RimZ scoped isolation, and Muse is the only adapter acting on `LaunchArgsRequest::disable_native_sandbox`. On Linux, Muse confines shell commands with bubblewrap and refuses shell execution when it cannot verify confinement, which nested bubblewrap inside RimZ's scoped view does not reliably provide ([sandbox.md](../sandbox.md)).

`MUSE_DESCRIPTOR` leaves `tool_rules` and `host_skills` unsupported, and `MuseAdapter` keeps the `LaunchCapability` defaults (`has_native_sandbox` false, `ManualSkill::Unsupported`), because Muse has no verified RimZ-managed sandbox preset, tool-rule channel, host skill filter, or user-only skill marker. `MUSE_DESCRIPTOR` sets `registers_lazily` because Muse 1.4.9 fires no `SessionStart` on CLI resume or `/fork`, leaving the first `UserPromptSubmit` to register a resumed or forked row. Every captured `SessionEnd` carried `reason: "other"`, so RimZ cannot tell `/quit` apart from `/clear` or `/new` resets.

## Context, account, and cost

`crates/rimz/src/agents/adapters/muse/mod.rs::MuseAdapter` leaves transcript, context, account, and spending capabilities empty (see the `muse` row in [adapter.md](./adapter.md#context-reading-decision-table)). Every 1.4.9 capture carried a null `transcript_path`, `model: "unknown"`, and zero usage; Muse's on-disk `session.jsonl` uses unpublished framed records, its documented model has no verified PriceBook entry, and none of the usage, USD cost, or context-window fields from its exported JSON schemas have been observed against a real provider.

Named accounts are unsupported because Muse exposes no config-home override of its own and moving `XDG_CONFIG_HOME` would relocate unrelated tools.

## Known gaps

- Model tool calls, native approvals, `StopFailure`, and model-spawned children map from documented shapes only, and `:read-only` enforcement at a real tool call is untested.
- `/compact` was unavailable under `echo`, so whether Muse fires `SessionStart(source=compact)` is unverified and no compaction hook is installed.
- Native approval UI preservation under silent hook replies, `PermissionRequest` ordering relative to Muse's approval judge, and enterprise policy overrides over managed-hook settings are unverified.
- A one-word prompt matching a Muse subcommand runs that subcommand even after `--`.
