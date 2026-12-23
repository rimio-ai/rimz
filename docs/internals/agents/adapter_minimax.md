# MiniMax Code adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. User-facing marks and launch tables are in [agent support](../../reference/agent-support.md), and upstream evidence with its release boundaries is in [minimax-reference.md](../../externals/agent-adapter/minimax-reference.md).

MiniMax Code (`minimax`, alias `mcode`) integrates through native plugin hooks alone. Root-session lifecycle, turns, tool calls, tool approvals, and compaction reach RimZ; transcripts, context gauges, spend, account probes, and child-agent cards do not. Because `mcode` scrubs its hook environment, MiniMax is the only built-in whose hooks restore the owner's launch environment before resolving RimZ paths ([Hook command and owner environment](#hook-command-and-owner-environment)).

## Data directory

`crates/rimz/src/agents/adapters/minimax/mod.rs::MiniMaxAdapter::config_home_env_keys` exports only `MINIMAX_DATA_DIR` so named RimZ account homes move credentials, sessions, configuration, and plugins together through upstream's public variable. `hook_env_keys` also captures upstream's legacy `MAVIS_DATA_DIR` into hook frames so the drainer resolves legacy homes the same way `config_home` does.

Upstream's `~/.minimax-<profile>` directories stay outside the verified launch surface: `config_home` uses one only when `MINIMAX_DATA_DIR` or `MAVIS_DATA_DIR` names it. MiniMax has no verified way to mark a skill user-only, so a profile `skills` list refuses under scoped isolation (`ManualSkill::Unsupported`, checked in `crates/rimz/src/sandbox/mod.rs::preflight_launch`). It has no host skill switch either (`HostSkills::Unsupported`), so on the host the list has no effect and the launch warns.

## Native package

`crates/rimz/src/agents/adapters/minimax/install.rs::MiniMaxIntegration` owns `<dataDir>/plugins/rimz` as a native package following the pinned source's strict manifest schema, so `mcode` discovers `rimz@local` enabled by default without an enable command. The package includes an embedded one-pixel `icon.png` because the native manifest requires a raster icon. `install` writes the manifest last, so a first install never exposes a manifest whose icon or hook file is missing.

Ownership in `crates/rimz/src/agents/adapters/minimax/install.rs::check_package` is structural, with no marker field, so manifest schema validation stays intact. A present manifest must name `rimz` by author `RimZ`, and a manifestless directory is accepted only when it contains no foreign entries, allowing an interrupted install to resume without overwriting a user plugin.

Detection cannot see `mcode`'s disabled-plugin state because that state lives in a private SQLite table that RimZ neither reads nor writes (`MiniMaxIntegration` keeps the default empty `crates/rimz/src/agents/managed_source.rs::ManagedIntegration::hooks_disabled`). A byte-correct package therefore still reports installed while disabled in `mcode`, and a reinstall does not re-enable it; recovery requires `mcode plugin enable rimz@local` under the same data-directory environment.

Two discrepancies in `MiniMaxIntegration` are known: `managed_artifacts_present` checks `path.exists()` without calling `check_package` (so a foreign package at that path is selected by `rimz hooks uninstall` and aborts uninstall), and `install` writes through symlinked package files whereas `installed` and `outdated_files` require regular files.

## Hook command and owner environment

Each handler timeout in `crates/rimz/src/agents/adapters/minimax/mod.rs::HOOKS` and `crates/rimz/src/agents/adapters/minimax/install.rs::files` leaves margin under upstream's normal and `SessionEnd` budgets, and every reply is byte-empty stdout with exit 0 so RimZ stays observation-only.

`mcode` runs hooks with an allowlisted environment that drops `RIMZ_*`, `XDG_RUNTIME_DIR`, and mux pane variables. Restoring frame identity alone would still resolve RimZ home and runtime sockets outside the room, so `crates/rimz/src/agents/adapters/minimax/mod.rs::MiniMaxAdapter::hook_inherits_env` returns `false`. `crates/rimz/src/main.rs::main` calls `crates/rimz/src/cli/mod.rs::restore_hook_environment` for every `hooks feed` before observability reads the RimZ home, and that `false` is what makes it restore the owner's environment.

`crates/rimz/src/agents/definition.rs::hook_owner_env` looks up built-ins only so process-plugin loading does not resolve the RimZ home too early. It checks the stamped `RIMZ_AGENT_PID` process `comm` against `AgentSpec::runs_as` both before and after it reads `/proc/<pid>/environ`, to reject a PID reused during the read. `RIMZ_HOOK_ENV_RESTORED=1` in the restored environment stops a second re-exec. On failure, `restore_hook_environment` warns on stderr and continues with the scrubbed environment, which can land the event outside the intended room; off Unix, no restore occurs.

`crates/rimz/src/agents/adapters/minimax/mod.rs::MINIMAX_SPEC` declares `minimax-code` and `node` in `process_names`, omitting `node-MainThread` (observed during 0.6.12 Linux startup before `mcode` sets `process.title`) because `crates/rimz/src/proc/command.rs::is_launcher` abstains on `node` but not on `node-MainThread`, so declaring it would misclassify unrelated Node processes ([adapter playbook](../../contributing/agent-adapters.md#step-5--implement-the-hook-wire-and-install)). A hook firing while the TUI still carries `node-MainThread` therefore fails owner verification; whether `SessionStart` can fire that early is unverified. Pane classification (`crates/rimz/src/agents/registry.rs::command_agent_kind_with_comm`) inspects the command line and is unaffected.

`crates/rimz/src/agents/adapters/minimax/mod.rs::MiniMaxAdapter::is_interactive_process` short-circuits `from_exec_wrapper` to `true` because `rimz agents exec minimax` launches only the interactive CLI and its own wrapper flags are not `mcode`'s. Otherwise it treats `mcode` as interactive unless the first positional token (or token after `--`) is a non-interactive subcommand. Known limits: shell-wrapped subcommands (such as `sh -c 'mcode exec ...'`) read interactive, and unclosed quotes fail `shlex::split` ahead of the exec-wrapper check and return `false`.

## Hook events

`crates/rimz/src/agents/adapters/minimax/mod.rs::MiniMaxAdapter::decode_hook` drops every payload carrying `agent_id` before reading `session_id` because native children send their own `mvs_` session id with no parent id; accepting them would register each child as a second root in the parent's pane. `SubagentStart` and `SubagentStop` are not installed, leaving the parent's `task` tool calls as the only signal of child work.

`SessionStart` can repeat inside one session because upstream reports plugin activation with source `startup`. A mid-turn activation re-registers the card and `crates/rimz/src/agents/lifecycle.rs::map_status` resets it to idle, dropping an active compaction or permission wait until the next signal; whether hot reload on package rewrite triggers this is unverified.

Automatic and manual compaction each emit both `PostCompact` and `SessionStart(source=compact)`. `decode_hook` marks the end read from `SessionStart` as an echo, so only `PostCompact` counts and retires ([the compaction bracket](./model.md#the-compaction-bracket)).

A permission wait clears on the session's next tool, turn, compaction, or session event, and has no `rimz answer` path. It is not a complete signal: some MiniMax approvals never fire `PermissionRequest`, and another hook can approve a request before any prompt shows ([lifecycle limits](../../externals/agent-adapter/minimax-reference.md#lifecycle-limits)). MiniMax supplies no permission key, so RimZ cannot tell which tool the wait belongs to, and any later tool clears it. Native questions and plan approvals have no verified hook and never mark the card waiting (`decode_hook`).

`Stop` does not close every turn: failed and cancelled turns emit no `Stop`, leaving a live card working until the next prompt or `SessionEnd` and a supervised run waiting out its deadline. A hook continuation after `Stop` reuses the same `turn_id`, so its trailing tools keep the closed verdict until another lifecycle boundary or later `Stop`. RimZ reads no private turn tables and maps no background parking or idle notification.

`MINIMAX_SPEC` sets `registers_lazily`, which lets hook ingestion recover a missing pane stamp and lets a session stamped on a dead pane be paired again ([instances.md](./instances.md)).

## Launch and resume

In `crates/rimz/src/agents/adapters/minimax/mod.rs::MINIMAX_SPEC`, prompts follow `--` so a leading dash is not parsed as an option, but `--` does not suppress Commander's subcommand dispatch (`mcode -- exec` still runs headless); a single-word prompt equal to a subcommand has no verified positional form. Forking, importing unrecorded sessions, effort, fast mode, and auto-compaction windows are unsupported, and message keys rely on the unverified default fallback ([message keys](../../reference/agent-support.md#message-keys)).

`MiniMaxAdapter::append_system_text_channel` and `MINIMAX_SPEC`'s `system_prompt_file` share the `--append-system-prompt` and `--append-system-prompt-file` inline slot, so RimZ's composed prompt appends to MiniMax's native prompt instead of replacing it (bounded by `crates/rimz/src/harness/prompt_compose.rs::TEXT_PROMPT_LIMIT`). Because `mcode` rejects both append flags together, `crates/rimz/src/harness/launch.rs::merge_appended_system_text` folds launch reminders into that single inline slot. `MiniMaxAdapter::system_prompt_arg_matchers` identifies the file-flag form for that fold and lets launch-plan prompt hashing include raw `--system-prompt` and `--system-prompt-file` passthrough arguments.

`MINIMAX_SPEC` leaves every permission mode's argv empty because the `mcode` TUI has no `--permission` or `--config` flag and RimZ does not edit global `<dataDir>/config.yaml` per launch. Users pick modes in `config.yaml` or with `/permission`, and Plan Mode has no verified launch flag. Because MiniMax has neither a launch `yolo` flag nor delayed press support, `auto-approve` resolves to `auto` (`crates/rimz/src/agents/definition.rs::LaunchPermissionArgs::resolve_mode`) and stays manual, so permission prompts can stall an unattended seat.

## Context, history, cost, and account

`crates/rimz/src/agents/adapters/minimax/mod.rs::MiniMaxAdapter` leaves transcript, context, spending, and account capabilities empty (see the `minimax` row in [adapter.md](./adapter.md#context-reading-decision-table)). Hook `transcript_path` points to a temporary projection that can be deleted or null, and durable messages live in private SQLite under an unverified nested schema.

`MINIMAX_SPEC` leaves `default_model` as `None` because every declared default needs a price (`crates/rimz/src/agents/pricing/source.rs` fails the snapshot otherwise), and none is verified for upstream's default model. Native cost fields are nullable and aggregates zero-filled, establishing neither dollar semantics nor account isolation, so no dollar figure is inferred.

## Verification boundary

The isolated 0.6.12 probe verified local package discovery and default-enabled `rimz@local` status, but logged-out `mcode` fires no hooks. Authenticated turns, the live hook parent, hot reload, child sessions, compaction, and account semantics stay source-backed or unverified ([minimax-reference.md](../../externals/agent-adapter/minimax-reference.md#remaining-verification)).
