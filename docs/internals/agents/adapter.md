# The adapter layer

Eighteen built-in coding agents report to RimZ through one seam. Code outside `crates/rimz/src/agents/` resolves an [`AgentDefinition`](../../../crates/rimz/src/agents/definition.rs) and calls its methods, and it never names a provider module or a concrete adapter type. This page owns that seam: what an adapter is, the contracts it implements, the provider-neutral model catalog, the path a native hook event takes from the agent's process to the durable store, where context readings come from, and how each adapter declares what it supports.

Read [model.md](./model.md) first. It defines the [`AgentLifecycleObservation`](../../../crates/rimz/src/agents/observation.rs) an adapter produces and the rollup that consumes it, and this page covers the producing side. What each native event means for one agent is on that agent's page ([adapter_claude.md](./adapter_claude.md), [adapter_codex.md](./adapter_codex.md), and sixteen siblings). Accounts and spend are in [providers.md](./providers.md), and the third-party process-plugin wire is in [plugin.md](./plugin.md).

## The one rule

An adapter is the single place one agent's protocol is normalized.

```text
native protocol            the adapter boundary              generic RimZ
─────────────────          ────────────────────              ────────────
hook JSON payload   ──►                              ──►  AgentLifecycleObservation
transcript JSONL    ──►    adapters/<kind>/          ──►  AgentContext · TranscriptMessage
auth files, APIs    ──►    (private module)          ──►  AgentAccount · RateLimitWindow
provider CLI argv   ──►                              ──►  argv · SpendParse · AccountProbe
```

Everything left of the boundary is provider knowledge, and everything right of it is agent-agnostic. Two mechanisms hold the line:

- Compiler privacy. The `adapters` module is private to `agents`, and the `ensure_private_agent_adapter_boundary` check in `cargo xtask invariants` fails a build where Rust code outside `agents` names a provider module or a concrete adapter type.
- One dispatch point. [`registry.rs`](../../../crates/rimz/src/agents/registry.rs) resolves a kind string to an `AgentDefinition`. Callers use the definition's methods and never learn which struct is behind it.

The invariant matches module paths and type names, not kind strings, so it does not see a branch on `kind == "codex"`. Such branches exist outside `agents`. The production ones that change behaviour include:

- `crates/rimz/src/sidebar/refresh/mod.rs::codex_origin_overrides` and `crates/rimz/src/sidebar/refresh/sessions.rs::codex_turn_death_retry_due` serve Codex alone.
- `crates/rimz/src/sidebar/enrich.rs::RemoteControlServerHealth::for_kind` reads server health for Claude and Codex only, and `crates/rimz/src/pane.rs::command_is_claude_host` recognizes a `claude remote-control` host command line.
- `crates/rimz/src/config/accounts.rs::AccountsConfig::named` lists the kinds that take named accounts (Claude, Codex, Pi, Antigravity, Grok).
- `crates/rimz/src/harness/budget.rs` names Claude's and Codex's extra-usage surfaces in its subscription warning.

A new adapter that needs one of those behaviours has to be added at that site. A new behaviour belongs on the spec or a trait, where every adapter answers it.

## The registry

[`registry::BUILTINS`](../../../crates/rimz/src/agents/registry.rs) holds one `AgentDefinition` per compiled-in adapter, in display order: `claude`, `codex`, `amp`, `copilot`, `kimi`, `pi`, `opencode`, `antigravity`, `droid`, `kiro`, `qwen`, `grok`, `hermes`, `qoder`, `omp`, `muse`, `minimax`, `deepseek`. `all_definitions()` chains that slice with the validated machine-tier [process plugins](./plugin.md), and every lookup goes through it:

| Function | Answers |
| --- | --- |
| `find_definition(kind)` / `definition_by_kind(kind)` | the definition for a `--source <agent>` tag, matching the spec's `kind` or one of its `aliases`. The second returns an error for an unknown kind |
| `spec_by_kind(kind)` | the same lookup for callers that need only const data (branding, tool tables) |
| `known_kinds()` | kinds in display order, for doctor, wiring probes, and coverage |
| `find_runtime(name)` | a definition and optional `Variant` for launch names: kinds, aliases, or registered variants such as `opencode-mini`. The runtime exposes its canonical kind and launch name |
| `runtime_names()` | canonical kinds plus variant names, for launch listings and completion. `find_definition` still matches kinds and aliases only |
| `command_agent_kind(command)` | which agent a pane's command line is running, after shell and launcher normalization |
| `resumed_session_id_from_cmdline(cmdline)` | the session a `<agent> --resume <id>` process reopened. Abstains when two adapters match |
| `room_env(runtime)` | the merged adapter environment a new room exports to the multiplexer as one opaque map |

`crates/rimz/src/ids.rs::AgentKind` is an open label rather than a closed enum so store replay and snapshot decode accept a kind the registry does not know and a removed adapter's events still fold and render, while CLI boundaries refuse an unknown kind through `find_definition`.

`command_agent_kind` decides whether a pane is running an agent at all. It matches the resolved program basename against each spec's `bin_names` and, when the program was not reached through a launcher, its `process_names`, accepting a target-triple release suffix: `codex-aarch64-apple-darwin` names `codex`, and so does its 15-character kernel `comm` truncation. A `process_names` entry containing `/` names the trailing components of the program path, so `claude/versions/<version>` matches the native installer's versioned binary and never a bare `comm`. A basename that a spec's `bin_identity` marks ambiguous never matches on its name alone. When the program is a launcher such as `node`, matching falls back to the launcher's script path. Without a program match it tries the process `comm`, and a `comm` two adapters claim abstains. A matched command then passes the adapter's `is_interactive_process`, which is how `codex app-server` and `codex remote-control start` stay out of the room while `codex` enters it. How a pane whose multiplexer reports only `node` gets classified is in [instances.md](./instances.md#recognizing-a-hosted-cli).

## Two halves: the spec and the traits

Each adapter is a private unit struct under [`adapters/<kind>/`](../../../crates/rimz/src/agents/adapters/mod.rs) that returns one `static` [`AgentSpec`](../../../crates/rimz/src/agents/definition.rs) and implements ten capability traits. Everything knowable at compile time is spec data. Everything that reads a file or parses a payload is a trait method.

### The spec

| Group | Fields |
| --- | --- |
| Identity | `kind`, `aliases`, `display_name` |
| Presentation | `brand` (emblem, 256-color index, RGB), `plan_label`, `expected_windows` |
| Process | `process_names` (kernel `comm` candidates including launchers, and trailing program-path suffixes), `bin_names` (`$PATH` probe order), `bin_identity` (the check that keeps an ambiguous binary name from resolving to another provider's install. No built-in claims such a name), `extra_bin_dirs` |
| Vocabulary | `tools.input_key` (the payload key holding tool arguments), `tools.mutating`, `tools.editing` (a validated subset of mutating), `tools.blocking` (tool name paired with its [`AskKind`](../../../crates/rimz/src/agents/lifecycle.rs)) |
| Policy | `capabilities` (below) |
| Claims | `coverage`, `user_coverage`, `lifecycle_hooks` ([declared coverage](#declared-coverage)) |
| Accounts and spend | `sub_providers` (the subscription providers whose budget the agent meters), `plan_capacities` (optional [weekly capacity table](./plans.md)), `thread_key` (fallback session grouping when neither a row nor its path supplies a native id: per file or immediate parent directory) |
| Defaults | `default_model`, `default_context_window` |
| Skills | `host_skills` (the provider's host-mode skill switch, or `Unsupported`), `tool_rules` (how a definition's tool rules render into provider settings, or `Unsupported`) |
| Launch | `launch`: program, fixed args, prompt style, resume, picker, and fork argv, per-mode permission args or env transport (`PermissionEnv`) and the default mode, max-turn flag, `native_auto_compact` (unconfigurable built-in auto-compaction), preset matchers, named launch variants (what `find_runtime` matches) |
| Actions | `actions` (`ActionRecipes`, module-private to `agents`): per-family static recipes read through pure planners on `AgentDefinition`. `deliver` (`Option<DeliverRecipes>`) holds timed `KeyStep` slices for `DeliverRequest::{SendNow, Queue, SlashCommand, Interrupt}` (`None` on a variant plans `ActionPlan::Unsupported`; `None` on `deliver` plans `ActionPlan::UnverifiedFallback` with Enter, Enter, Enter, Escape). A verified `Interrupt` plan (`ActionPlan::Available`) admits a kind without a native window switch, with `native_auto_compact` false, and with `soft_compact_skip` returning `None` to RimZ's `auto-compact` enforcement (`agents::auto_compact_enforcer`). `compact` (`Option<CompactRecipe>`) holds the manual command `token` (a slash token for built-ins, the plugin manifest's `launch.compact-command` verbatim), `guidance` (`CompactGuidance::{Trailing, Bare}`), `continuation` (`CompactContinuation::{SeparatePrompt, InlineNextPrompt}`), and `mid_turn` (`CompactMidTurn::{Steer, InterruptThenCommand}`); `plan_compact` plans `ActionPlan::Available(recipe)` or `ActionPlan::Unsupported` (never `UnverifiedFallback`), returning `Unsupported` when `compact` is `None` or for `CompactRequest::Guided` on `CompactGuidance::Bare` |

The launch block is data, so one registry entry is enough to render `rimz agents restart`, resolved profiles, and the permission presets for a new agent. `<kind>-ask` and `<kind>-plan` always resolve. `<kind>-auto` and `<kind>-yolo` resolve only when the spec declares argv or an env transport (`PermissionEnv`) for that mode (after `resolve_mode`) or declares a default permission mode (`crates/rimz/src/harness/spec.rs::supported_virtual_agent_args`), so a provider with no switch, env transport, or default mode for auto has no `-auto` preset.

The typed action report ([`action_report.rs`](../../../crates/rimz/src/agents/action_report.rs), re-exported as `agents::{action_report, ActionFamily, ActionVariant, ActionSupport, UnsupportedReason}`) grades any `AgentDefinition` (built-ins and loaded plugins) across all nine RimZ-to-agent action families in `ActionFamily::ALL`, returning one `(ActionVariant, ActionSupport)` entry per `ActionVariant::ALL` member in order. `ActionVariant` is the inventory's one home, and each member names the typed planner or pure fact `action_report` reads. `ActionSupport::Available` means the adapter has an implemented transport for that request, read by a production path through the cited fact; it does not grade per-launch conditions (such as an agent file written only on certain launches, or a model carried by a session step) or runtime eligibility (such as smart-compaction participation or hook install state). `ActionSupport::Unsupported` carries one of three `UnsupportedReason` values: `unverified_fallback` (an executable default key sequence RimZ still presses that has not been verified against the agent), `adapter_unsupported` (the adapter's typed fact reports no recipe, channel, switch, or implementation), or `no_request_path` (RimZ has no request path for that variant on any adapter, covering `NativeChild` and `BackgroundTask`). `action_report` is total and pure: it reads only static recipes and argument-free typed facts on the given `AgentDefinition`, performs no registry lookup by kind, I/O, environment, or store read, and invokes no capability (`configure_launch_settings`, reset-credit redeemers, `preview_hook_install`, and `session_step` never run). It is for reporting only, never an input to runtime decisions, which read the underlying typed planners and facts directly.

Launch and setup selections without an argument-free typed fact stay outside the inventory rather than reporting `Unsupported`: fresh launch (`LaunchCapability::launch_command` overrides), per-mode permission posture and ask enforcement (`LaunchCapability::ask_unenforced` reads provider settings), override-only settings inside `configure_launch_settings` or `configure_launch_args` (Claude, Antigravity, and Grok settings branches, native-question and native-subagent suppression, Muse's nested-sandbox disable), scoped skill views (`LaunchCapability::skills_home` takes a login env map), restricting a provider's own MCP servers, headless runs, named logins and login isolation, statusline and MCP registration inside the hook install transaction, remote-control host and consent, and provider maintenance.

The checked-in support report ([`crates/rimz/src/agents/support_report/report.json`](../../../crates/rimz/src/agents/support_report/report.json)) and its hand-owned accepted baseline ([`crates/rimz/tests/support-report/accepted.txt`](../../../crates/rimz/tests/support-report/accepted.txt)) join the test-only element catalog ([`support_catalog.rs`](../../../crates/rimz/src/agents/support_catalog.rs)), `action_report` across all built-ins, and a deterministic replay of the versioned sample corpus ([`support_report/mod.rs`](../../../crates/rimz/src/agents/support_report/mod.rs)) across the eight sample input channels (`hook`, `statusline`, `mod`, `transcript`, `session_file`, staged `file`, `sqlite`, and `probe_response`, plus optional launch `permission_mode` metadata), driven through store-writer lifecycle planning (`plan_lifecycle_events`), RimZ transcript mirroring, and `SidebarSnapshot`. In schema version 3, each catalog observation entry carries `check` (scenario slug plus its non-empty `witnesses` array, where every slug is registered in [`SCENARIOS`](../../../crates/rimz/src/agents/samples/scenarios.rs)) or `not_replay_provable` (a typed `NotReplayProvableReason` id when replay channels cannot stage what the predicate requires, never both). Observation outcomes live per `(adapter, tested version)` with precedence `not_applicable` (from catalog `Applicability::Except`), then `unsupported` with a typed `ObservationUnsupportedReason` id (only where a runtime-read typed capability fact on `AgentSpec`, version-aware where applicable, proves the adapter cannot provide the element), then `observed` (when `check` has non-empty `witnesses`, its bound scenario exists in the corpus at that version, every checkpoint matches the replay projection across card, live-figures, history, account, ask, transcript, subagent, background-work, and trust fields, and every witness in `witnesses` is satisfied by the sample's checkpoints) or `untested` (including elements with `not_replay_provable`). Sample-less adapters keep `versions` empty, and a sample observation that contradicts an `Except` entry or typed unsupported fact fails the report build. Action elements carry `available` or `unsupported` with `action_report::UnsupportedReason`. Each adapter entry also carries its tested version (newest by `semver::Version`, or `null` when sample-less), computed level (`not_yet_usable`, `usable`, or `full`), ordered `missing` Usable elements (`untested` or `unsupported`), and per-area `supplied`/`applicable` `progress` across `Area::ALL` (excluding only `not_applicable` from `applicable`, and counting `unverified_fallback` actions as `untested`). Hook-trust projection runs only for adapters with a hook-trust consent flow (`InstallationCapability::hook_trust_choice`) so replay does not invoke `ManagedIntegration::installed` on adapters that read the host `$HOME`. Accepted replay gap: sample captures stage no message-delivery records, so replay passes empty delivery queues to `crates/rimz/src/store/message.rs::classify_submitted_prompt` and cannot tell a headerless human message RimZ delivered (`MessageRecord::ships_headerless`) from one typed in the pane, which over-reads `asks.pane_answers_recorded` (A47) on captures whose answer arrived via `rimz message`. The production module [`support_levels.rs`](../../../crates/rimz/src/agents/support_levels.rs) embeds `report.json` via `include_str!` and shares the level and progress types with the builder; only `rimz coverage` reads it. The catalog, collector, report, embedded summary, and baseline are for reporting only and never feed production runtime decisions.

`capabilities` holds the static operational policy and runtime capability facts each adapter declares:

| Field | What it governs |
| --- | --- |
| `turn_lifecycle` | whether the adapter reports session start and turn boundaries (`TurnLifecycleReadiness::Ready`, or `Unavailable { reason }` carrying the user-facing gap). Drives `agents::preflight_hooks`, `store::workflow_run::TimeoutAgent::from_agent`, and plugin `user_coverage.state`. Every built-in declares `Ready` |
| `native_signals` | which of the five runtime-read lifecycle signals (`turn_started`, `turn_ended`, `tool_used`, `awaiting_input`, `compaction_ended`) arrive from a native provider hook (`NativeLifecycleSignals`). Drives message acknowledgement (`message::dispatch::drop_unacknowledged_targets`), manual and soft compaction gates (`message::compact::compact_agent`, `cli::palette::model::Roster::identity`, `agents::state::AgentState::has_native_turn_started`, `agents::registry::soft_compact_skip`), peer reporting (`harness::run::peer::peer_can_report`), local-log fallback lag (`store::snapshot::view::live::kind_owns_native_lifecycle`), compaction usage retirement (`store::snapshot::project::compaction_retires_usage`), and git hot-path polling (`sidebar::refresh::git_stats::hot_worktree_paths`) |
| `observes_compaction` | RimZ observes the agent's compactions, natively or derived (`agents::registry::soft_compact_skip`). False for Amp, Hermes, Kiro, and Muse |
| `reads_live_context` | RimZ reads the agent's live context fill (`agents::registry::soft_compact_skip`, and context and token field reachability in `sidebar::scenario::parser::reachable`). False for Amp, MiniMax, Muse, and Qoder |
| `context_reading` | declared context-reading shape per adapter (`ContextReadingShape`: `None`, `Uniform(ChannelReadingShape)`, or `PerChannel { push, hook_observed, mod_report, local, lifecycle }`), validated in `AgentDefinition::validate` (`reads_live_context` requires a token-reporting shape, while a wire shape without `reads_live_context` is allowed) and checked against replay in `crates/rimz/src/agents/support_report/tests.rs::context_reading_conformance_replays_occupancy_and_call_split` ([model.md](./model.md#context-readings-and-fill)) |
| `hook_install` | whether RimZ installs and manages the adapter's hooks (`HookInstallSupport::Managed`), or hook wiring is self-managed with a user-facing reason (`HookInstallSupport::SelfManaged { reason }`). Read through `AgentSpec::has_wired_hook_install` and `AgentSpec::hook_install_failure_detail` by `agents::not_tracked_hooks`, `agents::preflight_hooks`, `ManagedSource::wiring_input_paths`, `sidebar::agent_projection::probe_adapters`, `InstallationCapability` defaults, `cli::hooks::hook_install::detected_installable_adapters`, `cli::setup::detect_agents`, and `cli::doctor::agents::collect_hooks`. Every built-in declares `Managed` |
| `authoritative_account_spend` | whether the adapter publishes authoritative account-level dollars safe to enforce a provider-account budget, read through `AgentSpec::has_authoritative_account_spend` by `config::accounts::validate_budget_descriptor` and `harness::budget::DailyBudgetScope::standing_cap`. True for Claude, Codex, Grok, OpenCode, and Pi |
| `realtime_cost_reconciliation` | turn-end realtime-cost reconciliation policy when the hook delivered no live dollar total (`RealtimeCostReconciliation::None`, `Replace`, or `Supplement`). Drives `hook_drain::lifecycle::context::supplement_realtime_cost` and `cost` reachability in `sidebar::scenario::parser::reachable`. `Supplement` for Antigravity, Claude, Codex, DeepSeek, Kimi, OpenCode, and Pi; `Replace` for Copilot, Droid, Grok, OMP, and Qwen; `None` for Amp, Hermes, Kiro, MiniMax, Muse, and Qoder |
| `account_login_surface` | whether RimZ reads the adapter's login state for account rows (`cli::accounts::report::AccountRow::read`, `AccountRow::state`, and `plan_cell`), showing logged-out status, login remediation, and plan labels instead of `NoLoginCheck`. False for Droid, Hermes, Kiro, MiniMax, Muse, and Qoder |
| `hook_context` | the reply shape (`HookSpecificOutput` on `PostToolUse`, a `TopLevel` key on the post-tool event it names, or an `InjectedSystemMessage` step on the pre-model-call event it names) in which a native hook reply carries additive model context such as a deadline rung or the smart-compaction reminder. `AgentDefinition::attach_hook_context` is its one writer. `InjectedSystemMessage` carries warnings and the reminder and leaves the deadline stop rung to the host's pane stop. `None` carries no deadline warning or mid-turn reminder (`agents::reminder_skip`) and leaves the deadline stop rung to the host's pane stop (`crates/rimz/src/cli/agents_cmd/run_timeout.rs::run_timeout`) |
| `prompt_context` | a native prompt-submit reply can carry additive model context ([below](#hook-stdout-is-the-decision-channel)). Claude and Codex declare it |
| `native_ask_ui` | the agent draws its own permission and question prompts, so RimZ can mark the row waiting and route you to the pane. Every built-in declares it, and a process plugin may not |
| `permission_before_auto_review` | permission hooks precede an automatic reviewer. Codex alone declares it. Recorded Auto and Auto-approve launches hide permission attention for 60 seconds without releasing pane input, unless the rollout proves the asking Code Mode cell finished and closes the ask ([waiting and asks](./model.md#waiting-and-asks)) |
| `transcript_tail_context` | a local transcript tail is a live context source, refreshable on a producer tick |
| `context_lags_compaction` | the provider's context sidecar keeps its pre-compaction reading across a compaction until a later turn updates it, so an unbracketed non-auto usage-retiring close falls back to sampling that sidecar onto `compaction_evidence` for two-fact retirement by occupancy and full 4-field call split when no opener captured it ([the compaction bracket](./model.md#the-compaction-bracket)). Antigravity alone declares it |
| `lifecycle_reports_fill` | lifecycle hook events report context fill during the turn, so the smart-compaction reminder's repeat guard requires a fold-observed low-water reading strictly under the seat's line in addition to a moved compaction count ([model.md](./model.md#fail-soft-never-silent)). Claude, Codex, Pi, OMP, and OpenCode declare it |
| `registers_lazily` | a session can exist before its pane stamp does, so binding goes through the [recovery ladder](./instances.md#binding-a-session), and a stamp whose pane is absent from the frame may still pair by cwd |
| `reports_start_on_resume` | a resume fires the provider's start hook under the resumed session id before its first prompt, so a resume follow-up waits for that report instead of one delivery window, and fails at its deadline without it ([messaging.md](../harness/messaging.md#ended-receivers)). Claude, Amp, Grok, Kimi, Pi, and DeepSeek declare it |
| `local_session_discovery` | `Unsupported` reads no provider-local sessions, `FullScan` scans admitted workspaces, and `PerPane` reads only what `PaneSessionDemand` names (each pane's `own` and `named` sessions, unsettled-window candidates, and `PaneSessionDemand::recorded` live workspace rows when `awaiting_input` is false so transcript-only waits stay visible). Observations may supply identity alone or lifecycle |
| `daemon_hooked_sessions` | hooks fire from a per-user daemon that outlives any one conversation |
| `direct_account_usage` | an authoritative identity-bearing account-usage probe exists ([providers.md](./providers.md#refresh-cadences)) |
| `same_pane_session` | how co-resident roots are ordered: with on-screen evidence, `FollowLatest` prefers open asks, then the later claim. Without that evidence, open turns use earliest registration for `KeepPrimary` and latest for `FollowLatest`. Rested roots follow latest activity ([ownership](./instances.md#same-pane-ownership)) |
| `remote_control` | which remote-control surfaces the provider hosts (pane sessions, background sessions) |
| `request_start_record` | the provider records each turn's model request as it starts (`AgentContext::recorded_request_at`), from an optional version floor on, so the sidebar's [no-request rung](./model.md#the-sidebar-ladder) can read a turn that never reached the model. `RequestStartRecord::covers` holds only for a reported version that parses and meets the floor. Claude alone declares it, from 2.1.300 |

### The traits

[`capabilities.rs`](../../../crates/rimz/src/agents/capabilities.rs) declares ten traits, bundled into one `AgentIntegration` blanket. Every method except `CoreCapability::spec` carries a default, and that default is the single home for "this agent does not do that". An adapter writes an empty `impl` for a trait it has no behaviour for, callers read the default answer, and no dispatch layer restates the gap.

The table names each trait's central methods. The trait file is the full list.

| Trait | Central methods | The default means |
| --- | --- | --- |
| `CoreCapability` | `spec()`, plus the test-only `conformance()` fixtures | `spec()` has no default. `conformance()` defaults to empty fixtures |
| `HookCapability` | `decode_hook`, `hook_ingress`, `payload_hook_reply`, `waits_for_hook_reply`, `queued_hook_payload`, `sampled_hook_class`, `recognizes_hook_payload`, `answer_actions`, subagent correlation and provider-evidenced child recovery, `attach_prompt_context` | every event classifies unknown and records nothing, the reply is silent, the feed nudges without waiting for the drainer's reply, the feed queues the payload as received, no hook is sampled, every ask kind is unsupported for shell answers, and no reply takes context |
| `InstallationCapability` | `managed_integration`, which backs install, preview, uninstall, detection, statusline wrapping, and installed-hook trust. `untracked_mode_fix` identifies command-line modes RimZ cannot follow. `folder_trust` returns a decision and an exact grant preview for [Codex](./adapter_codex.md#directory-trust-preflight), [Claude](./adapter_claude.md#folder-trust), [Qoder](./adapter_qoder.md#launch-preconditions-and-folder-trust), [Antigravity](./adapter_antigravity.md#folder-trust), and [Grok](./adapter_grok.md#folder-trust) | hook installation is unavailable, no mode fix is reported, and folder trust is not modeled |
| `LaunchCapability` | `is_interactive_process`, `launch_command`, `resume_command`, `launch_env`, `append_system_text_channel`, `configure_launch_args` (native LSP, delegation, question, and sandbox switches, room-root grants, and argv-level added dirs before the host-skill view), `configure_launch_settings` (permission-mode pins, listed skills, tool rules, routine RimZ grants, saved-settings bridging, notes, added dirs, sandbox settings, idle compaction, auto-continue, and fast mode after the host-skill view), `finalize_launch_env` for final overrides on every managed launch (one config edit with the delegation decision, the optional system-prompt artifact, the code mode, and the MCP launch), `mcp_server_args`, `room_env`, `config_home`, `model_config_path`, `cached_model_catalog`, `skills_home`, version probing | argv renders from the spec, no provider-native launch argv switch, settings merge, or final env override applies, no cached provider model catalog is read, and a provider command sandbox stays as configured |
| `SessionCapability` | `discover_local_sessions`, `discover_pane_sessions`, `resumed_session_id_from_cmdline`, `local_conversation_present`, daemon evidence, turn-death refinement | no provider-owned session store to read, and per-pane discovery returns `None` |
| `TranscriptCapability` | `parse_transcript_messages`, `read_transcript_messages`, `session_turns`, streaming pages, source positions | no transcript surface. JSONL adapters inherit the byte-cursor reads and `agents::turns::session_turns` |
| `ContextCapability` | `observe_context`, `local_context_refresh`, `context_refresh_spawn`, `refresh_session_context`, `merge_session_context`, subagent context, `native_compaction` for a nonzero usable window | no context source ([context sources](#context-sources)) and no provider-native compaction point (`None`; RimZ-enforced kinds supply their recorded line, when above 0 and below the window, through `agents::registry::native_compaction`) |
| `AccountCapability` | `probe_account`, `account_inputs_stamp` for metadata-driven refresh, `probe_account_usage`, `has_quota_surface` for a backing sub-provider, `account_label` for a bound account's name in a budget refusal, `resolve_managed_launch`, realtime usage, reset credits, `remote_control_status` | logged out, no inputs stamp (`None`), no account-usage surface, no sub-provider quota surface (`false`), and a label from the kind and the scope's raw parts (`None`) |
| `SpendingCapability` | `spending_sources`, `parse_spend`, `transcript_files`, `session_transcript`, `session_spend_transcripts` | no historical spend enters fleet aggregation |
| `RuntimeControlCapability` | remote-control readiness, preparation, liveness, and reconciliation | remote control is disabled |

`LaunchCapability::config_home` resolves a login's provider home from the env keys the adapter lists in `config_home_env_keys`. Any adapter can resolve a home this way, but only the kinds `AccountsConfig::named` lists (Claude, Codex, Pi, Antigravity, and Grok) can be configured as named accounts ([providers.md](./providers.md)).

`InstallationCapability::untracked_mode_fix(command_line) -> Option<String>` is an optional, pure per-pane check: no file reads, subprocesses, or other I/O. It receives `PaneRef::foreground_cmdline`, falling back to `PaneRef::command`, and returns a fix only when that invocation provably bypasses RimZ reporting. The default is `None`, and no built-in overrides it. Fix text is non-empty, leads with the action, command and arguments first, aims for about 40 cells, and says "then restart" when a running agent will not pick up the change. The sidebar retains the full fix and the renderer may shorten it.

Kind-wide hook reasons come from `crates/rimz/src/agents/mod.rs::not_tracked_hooks`, which runs `preflight_hooks` with no lifecycle requirement, only for kinds with a wired hook install and no local-session discovery. Missing hooks yield `hooks_missing`, and disabled or untrusted hooks yield `hooks_blocked`. Either fix ends in ", then restart". Disabled hooks win over missing hooks, and hook reasons win over a pane's `mode_not_followed` reason. Discovery kinds and self-managed process plugins get no inferred hook reason. File-driven kind-wide blockers belong in managed `hooks_disabled` or `untrusted_preflight_hooks`, not the pure mode check. `wiring_input_paths` lists every file read by hook detection, those managed checks, and the default launch model, so the shared stamp memo invalidates when any reason changes.

`LaunchCapability::model_config_path` resolves the account's model-settings file without reading it, and its default returns no path. Codex delegates to its installer's config resolver, including `RIMZ_CODEX_CONFIG`. Doctor uses it for the compaction remedy. An unresolved path keeps the warning and names the account's `config.toml` instead.

`LaunchCapability::skills_home` is the root for host-mode skill links. `agents::skill_links` plans and applies them, and uninstall resolves the same root for every native and declared login. A link is RimZ's when its target, resolved against the root and normalized lexically without canonicalizing, lies under the RimZ skill library or packs directory. Pack links point through `<agents_home>/packs/<entry>/<pack path>/skills/<name>`, so even a dangling link after pack removal remains owned. Every other entry is the user's and stays, and skill discovery skips owned links so they cannot change `skills::SkillChain` precedence. `crates/rimz/src/agents/login.rs::provider_home_logins` supplies the shared home inventory for hooks, uninstall, and pack mutations.

`crates/rimz/src/agents/skill_links.rs::plan` takes the shared `SkillChain`: host launches request the full chain, uninstall and account-link reconciliation request none, and `rimz packs install`, `update`, `remove`, `exclude`, `include`, `customize`, and `reset` prune obsolete owned links without adding new ones. Overlap between the provider root and either the library or packs directory disables reconciliation to avoid self-links. [Configuration](../../guide/configuration.md#skills) owns precedence and user-visible cleanup rules.

An adapter therefore reads top to bottom as a list of `impl` blocks. Grok is a compact example ([`adapters/grok/mod.rs`](../../../crates/rimz/src/agents/adapters/grok/mod.rs)): a spec, a `decode_hook`, a managed install integration, a transcript parser, a statusline observer and local context refresh, an account probe, a spend parser, short launch and session impls, and an empty `RuntimeControlCapability`.

## The model catalog

`crates/rimz/src/agents/model_catalog.rs::ModelCatalog` (re-exported from `crates/rimz/src/agents/mod.rs`) builds one owned, thread-safe inventory of every model RimZ knows through `ModelCatalog::build` from a loaded `MachineConfig` (`crates/rimz/src/config/tiers.rs::TierConfig`, `[models.<kind>]` pins, concrete profiles), `RuntimePaths`, and a caller-supplied per-provider login lookup.

- **No network, spawns, or locks.** Building the catalog never contacts a network, spawns a provider binary, or acquires a file lock. Each definition in `crates/rimz/src/agents/registry.rs::all_definitions` is asked once through the neutral `crates/rimz/src/agents/capabilities.rs::LaunchCapability::cached_model_catalog` seam when the caller returns a `LoginKey` for that kind; `crates/rimz/src/agents/capabilities.rs::LaunchCapability::known_catalog_model` derives its default membership check from `cached_model_catalog`. Only Codex overrides `cached_model_catalog` (`crates/rimz/src/agents/adapters/codex/model_alias.rs::cached_catalog`), reading its per-login cache file directly without locking or refreshing. Missing logins, absent files, and unfetched (`fetched_at == 0`) caches return `None`.
- **Sources and deduplication.** Entries join in order: every `DefinitionModel` of every definition (`ModelSource::Builtin`), cache `targets` retargeting existing entries of that kind, `[tiers]` routing rows via `TierConfig::entries(ModelTier::Intern)` (`ModelSource::TiersConfig`), `[models.<kind>]` pins (retargeting an existing entry of that kind or a providerless one, or adding `ModelSource::AliasPin`), concrete profile models where `model_tier` is `None` (`ModelSource::Profile`), uncovered non-hidden IDs from cached provider catalogs (`ModelSource::ProviderCatalog`), and any unlisted `[tiers.display]` keys (`ModelSource::TiersConfig`). Tier-resolved profiles (`model_tier.is_some()`) never add entries. A routing row joins an existing entry only when it equals that entry's `name`, so a routed full ID is its own entry beside its alias and each carries its own row's tier, as `TierConfig::walk` hands launch the row as written. Every other source joins an existing entry by `name`, then `id`, then `aliases`. Retargeting sets the entry's `id` and removes the ID it replaces from `aliases`, because `crates/rimz/src/harness/launch_plan.rs::resolve_model` resolves aliases only and runs a full ID as written; the replaced ID is listed again only when another source names it. A cached catalog ID that matches a providerless entry gives that entry its provider.
- **Display-tier precedence and shadowing.** Routing rows beat `[tiers.display]`, which beats built-in display assignments (`DefinitionModel::display_tier` on non-routed built-ins, falling back to `TierConfig::default()` for built-ins removed from `[tiers]`), which beat variant inheritance (`DisplayTierSource::Inherited` for trailing `[...]` spellings such as `opus[1m]`), leaving everything else untiered. When a `[tiers.display]` key matches a routed entry, the routing tier wins and the conflict is recorded in `ModelCatalog::shadowed_display` as a `ShadowedDisplayTier`. `[tiers.display]` never affects `TierConfig::walk`, `TierConfig::entries`, or `TierConfig::tier_for_model`.
- **Ordering.** Groups appear in order `Principal`, `Senior`, `Junior`, `Intern`, then untiered (`None`). Within a group, routed entries stay in `[tiers]` list order, followed by display-only entries ordered by provider (`claude`, `codex`, `antigravity`, `opencode`, other providers alphabetically, then providerless entries), then adapter-table order within a provider followed by the cached provider catalog's order, then name. Unrouted variants whose base sits in the same display group attach immediately after their base, sorted by name, and a variant of a variant follows the variant it extends.
- **Effort authority, fast support, and lookups.** Effort reads typed adapter specs only (never `support_levels.rs`). `DefinitionModel::takes_effort == false` yields `EffortAuthority::None`. `EffortAuthority::Authoritative` means the level list is known, either from a `StaticPresetMatcher::ValueFlag` list RimZ checks at launch (cut through `crates/rimz/src/agents/definition.rs::LaunchSpec::effort_ceiling`, with `max_runs_as` from `crates/rimz/src/agents/definition.rs::LaunchSpec::max_effort_runs_as`, shared with launch lowering; `ModelEffort::unlisted_levels_pass_through` is `true` whenever a per-model ceiling narrows the kind's wider checked list) or from a provider's cached account catalog entry with non-empty efforts (checked for `Flag` and `ConfigKey` matchers by resolving machine pin, then cache `targets`, then baked `DefinitionModel::id`, then `id` or `name`; `unlisted_levels_pass_through` is `true` because launch does not enforce cached catalog lists). `ModelEffort::may_refuse` flags a level outside `levels` when `unlisted_levels_pass_through` is set. Cache `targets` holds only the aliases a launch under that login has resolved (`crates/rimz/src/agents/adapters/codex/model_alias.rs::resolve` records the alias it resolved), so an alias never launched under the login reads its baked ID and reports `Unchecked` when the cached catalog omits that ID, even where a launch would pick a newer release. Without a matching cached entry, `Flag` and `ConfigKey` matchers, kinds with `model_session_step: true` (OpenCode), and providerless models report `EffortAuthority::Unchecked` with the usual five levels (`low` through `max`); all other kinds without an effort matcher report `EffortAuthority::None`. Model defaults come from `crates/rimz/src/agents/tools.rs::pinned_definition_defaults` (when pinned) or `crates/rimz/src/agents/tools.rs::definition_defaults`, both peeling every trailing `[...]` variant qualifier before lookup. `ModelEntry::fast` is `true` iff `FastSwitch` is `Args` or `ExtensionEnv`. `ModelCatalog::entry_for` matches by `name`, then `id`, then `aliases`; `ModelCatalog::describe` returns a `ModelEntry` (the listed entry cloned, or a synthesized `ModelSource::Unlisted` entry with no id, routing tier, or aliases, peeling every trailing `[...]` variant qualifier to inherit tier and effort from a listed base); `ModelCatalog::effort_for` evaluates effort authority for one `(kind, model)` pair without building the whole catalog; `ModelCatalog::switches_provider` delegates directly to `crates/rimz/src/agents/registry.rs::Runtime::runs_model` and returns the destination kind from `crates/rimz/src/agents/tools.rs::definition_model_kind` (which strips trailing `[...]` variant qualifiers through `crates/rimz/src/agents/tools.rs::split_variant`, shared with `ModelCatalog`).

## The hook path

Hooks are how an agent reports itself. An installed hook runs `rimz hooks feed --source <agent>`. That frontend samples high-rate tool edges classified by `sampled_hook_class`, appends each admitted payload to the room's ingress log cut of the tool output RimZ does not read for a Claude or Codex `PostToolUse` ([what is queued](../store.md#hook-ingress)), and returns the agent's reply. The elected per-room drainer later applies the frame in its resident apply worker, where the adapter decodes it and the store records the result ([runtime shape](../../../ARCHITECTURE.md#runtime-shape)).

```text
agent fires a hook
  │  RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source claude
  ▼
rimz hooks feed            ingress policy, room, payload, append, reply      (fast, on the agent's turn)
  │
  ▼  ingress frame
hook drainer               frames in order, through one resident rimz hooks apply --stream worker
  │  decode_hook(event, json, login_env) with the frame's captured environment
  ├── lifecycle ─────────► bind identity, record agent.lifecycle, run enrichment
  ├── awaiting-user ─────► record the ask when the agent has its own UI
  └── unknown ───────────► record nothing
```

### The feed

[`run_feed_inner`](../../../crates/rimz/src/cli/hooks.rs) runs these steps in order:

1. Ingress policy. `hook_ingress` reads `RIMZ_AGENT_PID` and decides whether the emitter is this adapter's agent, its daemon, or something to ignore. `Ignore` exits 0 before stdin is read. A `--source` that names a process plugin which failed to load warns and exits 0 as well.
2. Room. The feed resolves the room the agent's pane belongs to ([below](#hooks-resolve-the-room-they-live-in)).
3. Payload. The feed reads stdin as JSON. A payload that another adapter's `recognizes_hook_payload` claims exits 0 with nothing recorded and no reply, because Grok also runs hooks installed for other providers ([adapter_grok.md](./adapter_grok.md)). The event name comes from `--event` when the installed command passes one, then from the payload's `hook_event_name` or `hookEventName`, and is `unknown` when neither names it.
4. Reply. `payload_hook_reply` computes the reply from the payload alone. It is silent for every built-in except Antigravity, whose contract requires JSON.
5. Sample and append. The feed claims any armed smart-compaction reminder on the root hook-context event ([Mid-turn reminder](../harness/messaging.md#mid-turn-reminder)), then asks `sampled_hook_class` with the received payload. When the adapter returns a class and the payload names a non-empty session id, a frame that holds a reminder claim records its class timestamp and queues, while a frame with no reminder claim is admitted (recording its class timestamp before queueing) only when no frame of that class was queued for that session within the one-second window (`HOOK_SAMPLE_WINDOW`) since the last classless frame of the session. A shed frame skips ingress append, inline sandbox apply, drainer nudge, and reply wait, runs `attach_context` with no reminder over the payload reply of step 4, and exits 0. Every admitted frame is appended carrying the payload `queued_hook_payload` returns (else the stdin bytes as received), the working directory, the captured emitter environment, the room pin, and any claimed reminder; a classless frame clears the session's sampler entries after queueing (at both the ingress append and the sandbox inline apply). The reply of step 4, the reminder claim, `sampled_hook_class`, and the hook context of step 6 read the payload as received.
6. Hand off. After appending the frame, on a `SessionStart` whose payload passes `may_start_side_conversation` (only a Codex `fork` start with a null or empty `transcript_path`) and decodes to `SessionOrigin::SideConversation`, the feed spends that session's first-prompt Environment claim. On an eligible root `UserPromptSubmit` whose adapter declares `prompt_context`, whose launch carries `RIMZ_RUNTIME_ENV=1`, and whose once-marker is unspent, the feed nudges the drainer without waiting for a receipt, samples the Environment block itself, spends the marker immediately before printing, and writes the reply directly when that spend wins. For every other event where `waits_for_hook_reply` returns true (every Antigravity event, and any other Claude or Codex `UserPromptSubmit`, such as a later prompt carrying a delivered stage notice, an unstamped launch, a prompt whose marker is already spent, a native child, or a daemon-owned hook), the feed waits up to 1.2 s (`REPLY_WAIT`) for the drainer's reply to that frame and prints it, falling back to the payload reply on a miss; an Antigravity `PreInvocation` may then gain a deadline warning and the claimed reminder (`attach_context`). Every other event nudges the drainer and prints the payload reply at once, and the post-tool event the kind's `hook_context` names (`PostToolUse`, `postToolUse`, OpenCode's `tool_after`, or Pi's `tool_result`) may first gain a deadline rung and the claimed reminder (`attach_context`).

A hook inside a scoped sandbox view connects to the host drainer before it appends. When the host drainer is unreachable, the hook applies its frame inline in its own view and appends nothing. The statusline's synthetic provider reports (`crates/rimz/src/cli/statusline.rs::append_provider_event`, carrying `RimzProviderRest` and `RimzProviderPermissionAsk`) connect the same way but never apply inline: in a scoped view with no reachable host drainer they are dropped, and on the host they are appended and nudged, which spawns a drainer when none answers ([adapter_antigravity.md](./adapter_antigravity.md#interrupt)).

The drainer applies frames serially. Each attempt at a frame has its own 30-second deadline (`APPLY_TIMEOUT` in `crates/rimz/src/hook_drain/apply.rs`), timed from the attempt's start. Each frame keeps its own claim, store transaction, applied cursor write, and reply. `crates/rimz/src/hook_drain/apply.rs::ApplyWorker` owns one resident `rimz hooks apply --stream` worker across drain calls inside `crates/rimz/src/hook_drain.rs::run` (and for the life of an inline `drain_through`'s `Drainer`). Both the drainer (`crates/rimz/src/hook_drain.rs::spawn`) and the worker (`crates/rimz/src/hook_drain/apply.rs::apply_command`) clear their environment via `child_process::clear_env_preserving_coverage` and start from one room allowlist (`HOOK_DRAINER_ENV_NAMES` in `crates/rimz/src/agents/hook_types.rs`), so no caller identity, pane, session, or provider-account variable enters either process. The worker stays anchored in the project root with `RIMZ_HOST_MNT_NS` stamped to the host mount namespace, and never mutates its process environment or working directory per frame: `child_frame` maps sandbox paths, falls back to the project root if the frame's cwd vanished, and absolutizes relative payload paths, then the worker applies each frame inside `utils::env::with_frame` so library env/cwd reads and `child_process::command` helper spawns see only that frame's environment and working directory. Because frames run on one main thread, later frames across every agent and worktree in the room reuse the fold, run listings, and input-keyed process memos the worker already holds and fold only the log suffix written since. While waiting for the worker's reply, the drainer polls the worker stream beside its listener and client sockets in one `nix::poll::poll` call on the same thread, so lease and control requests keep answering mid-frame. The worker closes and is reaped after `APPLY_RUN_CAP` (256) frames or after `DRAINER_IDLE` (60 s) without frames even while held leases keep the drainer open; the next frame spawns a fresh worker. On every return path of `run`, the drainer unlinks its socket and closes its listener before reaping the worker, and releases its lifetime lock last; the worker holds a dup of the lifetime lock and exits promptly when its stream closes. A recovering frame first closes any resident worker and applies alone in a one-shot `--recover-from` child spawned from the same room allowlist. A worker that ends its stream or returns a garbled reply without naming the frame is closed or killed and reaped (a worker that closed its stream gets the apply timeout to exit so its own error reaches the drainer log; a garbled or timed-out worker is killed), and the frame gets one final attempt in a `--recover-from` child. A timed-out apply or a failed final attempt logs a warning and a `HookApplyFailed` diagnostic, and the cursor advances without retrying the frame again, so a hung frame cannot stall later hooks in the room. A frame the drainer claims more than 10 seconds after the feed stamped it also records a `HookDrainLag` diagnostic with the bytes still pending ([Hook drain evidence](../diagnostics.md#hook-drain-evidence)). An inline drain's caller deadline only stops the next frame from starting: a started apply keeps its own timeout and writes its cursor even after the caller deadline. Election, the drainer socket, and crash recovery of a claimed frame are in [ARCHITECTURE.md](../../../ARCHITECTURE.md#runtime-shape).

The apply worker and the one-shot recovery child keep the drainer's durable room paths but select live paths from the frame's `XDG_RUNTIME_DIR`. Several runtime domains can share the same durable room, so a frame's context sidecars belong to its runtime domain, not necessarily the drainer's ([runtime tier](../store.md#the-per-room-runtime-tier)).

### What a decoded event carries

`decode_hook` returns a [`HookOutput`](../../../crates/rimz/src/agents/hook_types.rs): one canonical event carrying a class (lifecycle, an ask of some `AskKind`, or unknown), a list of typed facts, routing, and an explicit `HookReply`. The facts are what the generic path consumes:

| Fact | Carries |
| --- | --- |
| `Lifecycle` | the [`AgentLifecycleObservation`](../../../crates/rimz/src/agents/observation.rs): one signal plus its enrichment |
| `Ask` | the question list and detail text for a blocking prompt |
| `NativeAnswers` | answers the agent recorded in its own UI |
| `FinalOutput` | final turn text, for transcripts and supervised runs |
| `Error` | a typed turn-death or park certificate |
| `Context` | a normalized [`AgentContext`](../../../crates/rimz/src/agents/context.rs) observation |
| `Progress` | the event proves work happened, so it touches the activity heartbeat |
| `SessionEnded` | the session is over |

An event with no `Lifecycle` fact is not a transition, which is how high-frequency events stay silent. The adapter never decides a status: it emits the signal, and [`step`](./model.md#the-state-machine) derives the status from it.

Every built-in classifies through [`decode_catalog_hook`](../../../crates/rimz/src/agents/hook_types.rs) instead of by hand. It takes any iterator of `HookEventSpec` references, the event name, and an optional `AskKind`, and returns a `HookOutput` carrying the matching entry's progress and session-ended policy. A supplied `AskKind` classifies the event as awaiting-user. Without one, a catalog entry marked `lifecycle_fallback` classifies as lifecycle, and any other event, named or not, classifies unknown. The iterator parameter lets a catalog whose rows wrap the spec with install data use the same entry point: Antigravity pairs each spec with its config event, matcher, and installed command, and decodes through `ANTIGRAVITY_HOOKS.iter().map(|entry| &entry.hook)`.

`SessionStart` is decided once, by [`SessionSource::session_start_signal`](../../../crates/rimz/src/agents/hook_types.rs): `compact` closes a compaction with `CompactionEnded`, and every other source, including `new` and an unrecognized one, is `Registered`. Claude, Codex, Droid, Qwen, Qoder, MiniMax, and Muse map the payload's `source` field through it. Kiro and Hermes, whose start events carry no source, map them through it with a fixed source.

Claude, Qwen, and Qoder take a permission ask's detail text from the shared `crates/rimz/src/agents/question.rs::permission_detail`, the line the sidebar card, `rimz agents show`, and `rimz asks` print. It is the tool name, then the first input field in `PERMISSION_TARGETS` that holds a nonblank string: a shell command, a file path, a URL, a search pattern or query, then a bare path. A path inside the payload's `cwd` prints relative to it. An input with no such field prints as compact JSON, so a tool RimZ does not know still names its arguments. The summary after the tool name stops at 160 characters and ends in `…` when cut. The other adapters pass their provider's own prompt text or no detail.

### Two channels

`decode_hook` sorts each native event into the lifecycle channel or the awaiting-user channel, or classifies it unknown, which records nothing. The two channels differ in whether the hook reports a native-input request.

Lifecycle hooks are fast and non-blocking. They drive status, turn phase, task, and enrichment, and they return the neutral reply.

Awaiting-user hooks queue their payload and return neutral before the deferred state write. When the agent's spec declares `native_ask_ui`, the drainer turns a permission request, diff review, plan approval, or user question into an `awaiting_input` signal: the row goes `waiting` and the question text lands as a transcript `Ask` entry. Native prompts stay in the agent's pane. Codex automatic review can emit a permission hook before a human prompt exists, so its attention projection initially stays Running ([waiting and asks](./model.md#waiting-and-asks)). Without `native_ask_ui` the drainer records no ask, because there is no native prompt a waiting row could route you to. Every built-in declares the flag, and a process plugin can declare it off.

Blocking decision hooks install synchronous, because an async hook ignores the reply printed on stdout. The adapter's hook catalog marks which events must block, and the JSON-merge installer refuses, as a hard error, a config whose RimZ-owned entry for such an event is async (`crates/rimz/src/agents/managed_json_hooks.rs::ManagedJsonHookSpec::reject_async_blocking`).

### Hook stdout is the decision channel

A hook's stdout carries the agent-native neutral reply and nothing else, and the agent's own UI stays responsible for every decision. Three rules follow:

- Logs go to stderr or to RimZ runtime state logs such as `binding.log.jsonl`. The `print_stdout` lint gates this ([rust-conventions.md](../../contributing/rust-conventions.md)), and `emit_reply` is the one allowed print.
- Hook helper children get fresh, fully piped stdio, so a wrapped statusline's stderr or a notification helper's output never reaches the decision channel. The `ensure_hook_stdio` invariant rejects `Stdio::inherit` in every tracked file outside `xtask/` and Markdown.
- Each adapter's tests pin its neutral shapes, as inline `insta` goldens for most adapters and as plain assertions for Antigravity.

What neutral looks like depends on the agent, so verify it for each one. `HookReply::Silent` prints nothing. For every built-in except Antigravity that hands the prompt back to the native UI, and for Pi it lets the tools run and its `ask_user_question` extension open its questionnaire. Antigravity returns `HookReply::Json` on every wired event because its hook contract requires JSON.

Additive model context is the one thing RimZ puts on that channel beyond neutral, and it decides nothing. An adapter that declares `prompt_context` answers a root prompt submit with the native context reply (`hookSpecificOutput.additionalContext`), which carries the [prompt-submit Environment block](../harness/fleet.md#environment-at-prompt-submit), and the prompt proceeds as typed. `conformance.rs` holds the flag to the adapter's replies, and each supporting adapter goldens the exact line. The frontend first-prompt path checks `prompt_context` directly (`runtime_env_launch`), and an adapter that declares `prompt_context` also overrides `HookCapability::waits_for_hook_reply` for its prompt-submit event so the feed waits for the drainer's reply on later stage-notice context. A deadline rung or smart-compaction reminder rides the reply shape `hook_context` declares.

### Hooks resolve the room they live in

A hook fires deep inside an agent's process tree, and it has to find the room that agent's pane belongs to. It resolves as a participant ([`WorkspaceResolver`](../../../crates/rimz/src/workspace.rs)): the session's identity pin (`RIMZ_WORKSPACE_ID` and `RIMZ_PROJECT_ROOT`, stamped into the multiplexer environment at room birth) wins over re-deriving identity from the current directory, so an agent working inside a nested repo still writes to the room its pane lives in. The pin is hash-verified. A pin that fails verification falls to sibling-pin recovery and then to the static ladder (git root, marker file, directory), because a hook on the agent's critical path degrades on identity rather than failing. The `ensure_participant_identity` invariant keeps the create-mode resolver out of participant surfaces. Room-choosing commands resolve statically, so a deliberate per-repo room can still be created from inside a parent room.

A daemon-routed hook cannot trust its environment. Codex fires hooks from the shared app-server, which inherits the environment of whichever room launched the daemon, so an ambient workspace or pane pin can name the wrong room. When `hook_ingress` classifies the emitter as a daemon, `rimz hooks feed` ignores the env pin and recovers the pin from a sibling agent process instead: the daemon spawns hooks in the session's working directory, and the in-pane agent process sharing that directory carries the right room identity. Only sibling processes in the hook's RimZ state world (`crates/rimz/src/hook_drain/proctree.rs::sibling_agent_pins`, `crates/rimz/src/mux/domain.rs::ProcessDomain::same_world_as_process`) enter the scan. Each candidate is verified like an env pin and adopted only when every candidate names one root. A split scan falls to the static ladder.

| Owner | Resolution order |
| --- | --- |
| Pane-owned (`resolve_participant_with_pin_recovery`) | `--root`, env pin, recovered sibling pin, static ladder |
| Daemon-owned (`resolve_daemon_participant_with_pin_recovery`) | `--root`, recovered sibling pin, static ladder |

A hook outside a recorded room creates nothing. `rimz hooks feed` prints the adapter's payload-only reply without decoding the event, warns on stderr with the resolved root and `rimz start` as the fix, and exits 0. A drainer that cannot be nudged after the frame is appended is also a stderr warning: the feed drains inline, warns again if that fails, prints its reply, and exits 0. Missing RimZ state must not break the agent's turn or put diagnostics on its decision channel.

That resolution is also the trap in driving a hook by hand. Feeding a payload to `rimz hooks feed` from a pane inside a live room writes into that room whatever `HOME` says: the identity pin and the multiplexer detection come from the environment and the process tree, not from `HOME`, so the fake session registers as a real agent row beside the ones you are working with. Clear the `RIMZ_*` pin and the `ZELLIJ*` / `TMUX*` detection variables along with the home and runtime directories. The integration harness is the worked example (`crates/rimz/tests/integration/common`, `ScrubSessionEnvExt`, which every `Env` applies before it spawns `rimz`).

## Hook install

Installing hooks edits the agent's own config, so it is a visible security step. `rimz hooks install --dry-run` prints a per-agent summary and a unified diff without writing, and the commands are in [hooks-trust.md](../../reference/cli/hooks-trust.md#agent-hooks). `rimz start` checks every detected agent on each run and asks once for all agents whose hooks are missing or have an upgrade available: Enter installs or refreshes every listed agent, and `n` or EOF changes nothing. An unattended start prints a notice and installs nothing ([`ensure_detected_agent_hooks`](../../../crates/rimz/src/cli/hooks/hook_install.rs)).

Every managed integration implements `outdated_files(login_env, options) -> Vec<PathBuf>`. It reads files without spawning or writing and lists provider files whose RimZ-owned content differs from the install candidate, including owned artifacts the options create or remove. Whole-file sources compare bytes. Merge backends compare owned projections so user formatting, key order, and interleaved user hooks are not drift. Unreadable, unparsable, or refused files are not refresh candidates. A nonempty list need not imply `installed`: callers check readiness separately. The start offer, setup report, and install disposition share this predicate.

An adapter declares one `managed_integration`, and that single interface drives install, preview, uninstall, detection, partial-artifact cleanup, upgrades, wiring inputs, wrapped statuslines, and provider-native installed-hook trust. The shared [`ManagedSource`](../../../crates/rimz/src/agents/managed_source.rs) does a JSON merge or writes a whole file RimZ authors, and the adapters build on it in three ways:

| Integration | Adapters |
| --- | --- |
| A `ManagedSource` is the integration | Claude, Droid, Qwen, Amp, Pi |
| A thin wrapper around a `ManagedSource` adds an install blocker, a version floor, or a hooks-disabled check | Qoder, Kiro, OMP |
| The adapter owns a TOML or YAML rewrite, a multi-file transaction, or a native plugin package, using a `ManagedSource` for one file where it fits | Codex, Copilot, Grok, Kimi, Antigravity, Hermes, Muse, MiniMax, OpenCode, DeepSeek |

Copilot, Antigravity, and Grok report their per-file rows in order through the shared [`install_report.rs`](../../../crates/rimz/src/agents/adapters/install_report.rs). Kiro's wrapper refuses a Kiro CLI older than 2.31.0 and reclaims an unmarked file from an older RimZ install. MiniMax owns one real native package directory and publishes its manifest last, and detection compares all embedded file bytes. Its hook runner scrubs the launch environment, so the feed restores the verified owner's environment before resolving RimZ paths ([adapter_minimax.md](./adapter_minimax.md)).

An adapter whose install is refused on this machine or in the login's provider home reports it through `install_blocker` before any file is touched: OpenCode, Grok (its managed-hooks policy and 2.0.0 version floor), Hermes, Kimi, Qoder, Kiro, Muse, and DeepSeek (delegating to `preview` for its `@deepseek-ai/dsh` 0.2.2-rc.5 floor, invalid `DSH_HOME`, unmarked `rimz.mjs`, and uneditable `cordis.patch.yml`) implement one. Detected installs (`rimz start`, `rimz setup`, bare `rimz hooks install`) skip a blocked adapter, while an install that names it still refuses. A successful version probe behind a blocker is reused per binary file per process, so detection, preview, and install cost one spawn unless the binary changes. A failed probe stays retryable.

Install wires every event the state machine needs (the turn-boundary signals) plus the high-frequency per-tool events that keep enrichment current, and each adapter's hook catalog constant is the source of truth for that set. For the JSON-merge adapters, detection walks the whole catalog, so an under-wired config reports not installed and `rimz start` offers the idempotent merge again. Before hooks land, a recognized pane gets an idle agent row only when its adapter declares `FullScan` or `PerPane` local-session discovery and there is no known mode gap. Provider-local observations can then bind a session ([instances.md](./instances.md#before-a-session-binds)). A known hook or mode gap instead keeps a process row with its reason and fix, and a bound session takes precedence. `rimz doctor` reports the install state.

Inside whatever shape the agent's config takes, the installed form stays minimal:

- One feed command for every event, commonly `RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source <agent>`, with `--event <event>` appended when the agent omits the event name from its payload. Muse uses a shell-neutral `rimz hooks feed --source muse` and managed env passthrough ([adapter_muse.md](./adapter_muse.md#hook-environment-and-owner)).
- Install reclaims every RimZ-owned entry before rewriting the canonical set, so duplicate or stale blocks never accumulate and user-authored hooks stay untouched. JSON-merge entries are owned by a `_rimz_managed` marker key ([`managed_json_hooks.rs`](../../../crates/rimz/src/agents/managed_json_hooks.rs)), and an unmarked entry counts as RimZ's when its command contains the hook command substring.
- Claude, Codex, Droid, Qwen, Qoder, and Grok have no wildcard event key, so install writes one block per wired event. Copilot, Amp, Pi, and OMP instead get one whole integration file that RimZ authors, DeepSeek gets one marked Cordis ESM plugin plus a YAML `insert` entry in `cordis.patch.yml`, and OpenCode gets a two-file server/client bundle. Their payload schemas are RimZ's by design ([adapter_copilot.md](./adapter_copilot.md), [adapter_amp.md](./adapter_amp.md), [adapter_pi.md](./adapter_pi.md), [adapter_omp.md](./adapter_omp.md), [adapter_deepseek.md](./adapter_deepseek.md), [adapter_opencode.md](./adapter_opencode.md)).

Installed provider hooks are outside RimZ's project-config executable-surface hash. Project `[[hooks]]` is removed and ignored (`crates/rimz/src/trust.rs::ExecutableSurface`'s `hooks` slot stays an empty array for hash compatibility), and installation diffs expose provider-file changes for consent ([trust.md](../harness/trust.md)). Hook payloads can carry prompts, tool inputs, and file paths. No config filters that content, and the hook path forwards none of it off the machine ([security.md](../../guide/security.md#what-leaves-your-machine)).

## Context sources

A session's context gauge says how full the window is and what the turn cost. An adapter fills it from none, one, or several sources (Amp, MiniMax, Qoder, and Muse have none), declares the shape each channel emits in `Capabilities::context_reading`, and normalizes every source onto [`AgentContext`](../../../crates/rimz/src/agents/context.rs) and `ContextReading` so nothing downstream depends on which transport fed the row ([Context readings and fill](./model.md#context-readings-and-fill)). While existing adapter producers still emit legacy `AgentTokenUsage` and `AgentUsageSummary` fields, two temporary shims (`crates/rimz/src/agents/context/reading.rs::legacy_reading_shim` on the sidecar rail and `crates/rimz/src/agents/context/reading.rs::shim_usage_with_policy` on the durable rail) translate those fields onto the declared `ContextReading` shape; both shims are temporary until adapters construct `ContextReading` directly. A failed read leaves a field unset and never fails a hook. Live context readings feed compaction policies as well as display, and the turn-error, turn-settle, permission-settle, and attention markers feed displayed status ([model.md](./model.md#rich-context)).

Four `ContextCapability` methods feed the gauge:

| Method | Runs | Implemented by |
| --- | --- | --- |
| `observe_context(source, payload)` | inline, on a payload pushed to RimZ: a statusline's stdin (`rimz statusline`) or a hook envelope | Claude, Antigravity, Qwen, Copilot, Grok, Pi, OMP, OpenCode, and the plugin adapter |
| `local_context_refresh(trigger, ctx)` | inline, on a hook (`RefreshTrigger::Hook`), a producer tick (`Tick`), or transcript growth (`Watch`), for a cheap local read | Antigravity, Claude, Codex, Copilot, DeepSeek, Droid, Grok, Kimi, Kiro |
| `context_refresh_spawn` with `refresh_session_context` | in the detached `rimz agents refresh-context` helper, for a source that needs network, a subprocess, or a broker connection | Codex (its app-server) |
| `merge_session_context` | under the sidecar record lock, folding a rich reading from that helper onto the stored record | Codex |

A pushed payload carries what a local read cannot derive (rate-limit windows, account plan, PR info, model display name, version) on the provider's own cadence. Claude pushes statusline JSON. Pi's and OMP's extensions stamp their in-process context APIs onto every envelope. OpenCode's plugin keeps its gauge from paired `session.step.started` and `session.step.ended` or `session.step.failed` events and stamps the latest split plus the model's window onto each lifecycle envelope. Hermes's native `post_api_request` hook carries the request's prompt tokens, window, and model, so its adapter stamps the gauge from that payload and reads no tail.

A local refresh returns explicit keep, set, clear, and token-merge patches. The store applies each patch under the sidecar record lock and owns persistence only. The merge rules live in `agents::context`: the adapter picks the `LocalTokenPatch` variant its token reading merges by, and `crates/rimz/src/agents/context/record.rs::AgentContextRecord::apply_local_refresh` raises cumulative `session_usage` to the totals of any stored `spend_fold`, field by field and never downward, so every folding adapter (Claude, Codex, Antigravity, DeepSeek) publishes session totals through one path. Claude's statusline and RimZ mod own the live reading ([which write wins](./adapter_claude.md#rich-context)), and its stat-gated local refresh reads the tail for the fast reading and for the estimate between compaction and the next model call. For Codex the rollout tail is the live token, cost, and effort source: progress hooks and the host fetch worker run a stat-gated refresh. On a turn-ended hook whose refresh produced no dollar total, the shared hook path reconciles session cost through `session_transcript` and the spend parser according to `Capabilities::realtime_cost_reconciliation` (`Replace` reconciles unconditionally, `Supplement` reconciles upward when the transcript changes, and `None` skips; `supplement_realtime_cost` in [`hook_drain/lifecycle/context.rs`](../../../crates/rimz/src/hook_drain/lifecycle/context.rs)).

The detached helper keeps network and subprocess work off the agent's turn. `context_refresh_spawn` returns argv for `rimz agents refresh-context`, the caller spawns it with nulled stdio and never waits, and `refresh_session_context` is the body of that helper. Codex's app-server builds its observation directly, without `observe_context`.

The unchanged-source gate on a local refresh is shared. The adapter resolves its source path and the stat that stands for it: usually `TranscriptStat::from_path`, and for Grok one composite stat over the optional transcript and its `agent-host/sessions/<id>/` companions (`meta.json`, `usage.json`, `grok-session-model`, `grok-session-effort`, `session.sqlite`, and `session.sqlite-wal`). It passes that stat to [`LocalContextRefreshCtx::changed_transcript`](../../../crates/rimz/src/agents/mod.rs), which returns it only when it differs from the stat the sidecar recorded and otherwise ends the refresh before any read. Copilot, Grok, Kimi, and Kiro gate there alone. Five adapters widen or keep their own gate because they sometimes must re-read a file whose stat is unchanged: Antigravity gates through `changed_transcript` while its path matches the sidecar's and its fold holds no unpriced rows, but passes the gate when its stored fold holds unpriced rows so a changed price book replays from byte zero; Claude when its spend fold resets (a truncated file, or a stored fold older than the dedup window); Codex when a live fold still needs token-counter backfill, holds unpriced rows under an older price book fingerprint, or an open permission has no stored settle that answers it; DeepSeek attaches a companion stat over known subagent child logs (`crates/rimz/src/agents/adapters/deepseek/spend.rs::companion_stat`), backfills once when no prior fold is stored, and runs a reprice-only pass when its stored fold holds unpriced rows under a changed price book fingerprint; and Droid, whose telemetry read compares a composite settings-plus-transcript stat.

### Reading rules

A transcript tail is read through the provider-agnostic [`read_transcript_tail`](../../../crates/rimz/src/agents/transcript_fs.rs) or `read_transcript_tail_with_status`, and a parser on top of it follows these rules:

- Bounded. The reader defaults to the trailing 64 KiB, and a parser may request a larger budget, as [Claude does after compaction](./adapter_claude.md#context-and-transcript). When the newest record is larger than that window, the read extends back to the record's start and returns it whole.
- Whole records only. The reader drops a partial leading line cut by the seek and a torn final record still being written, so parsers see only complete JSONL lines.
- Newest first. Scan lines in reverse, take the most recent usage record, and stop as soon as the needed records are in hand.
- Forgiving. Decode as lossy UTF-8. Any IO or parse failure yields empty fields.
- Zero is not unknown. Report an explicit zero for a fresh session only when the whole file was read and holds no usage. A bounded tail with no usage, or a transcript that cannot be read, stays `None`: no reading, so the fold carries the last known value rather than resetting it.

Three adapters depart from the transcript-tail read. Grok refreshes context from its `agent-host/sessions/<id>/` sidecars, `usage.json`, and read-only `session.sqlite` behind its composite stat gate (`crates/rimz/src/agents/adapters/grok/session.rs::combined_stat`), Copilot picks the newest telemetry record by timestamp rather than by scan order (`crates/rimz/src/agents/adapters/copilot/otel.rs::latest_chat_usage`), and DeepSeek decodes its multi-frame Zstandard v4 session log through its own reader (`crates/rimz/src/agents/adapters/deepseek/log.rs::read_session_log`) rather than raw byte seeks in `transcript_fs.rs`.

## Declared coverage

Every adapter declares what it supports for display and matrices in three records on its spec. Runtime policy reads `capabilities` instead, and [`conformance.rs`](../../../crates/rimz/src/agents/conformance.rs) cross-checks the claims against the adapter's capabilities, installed hook events, classification corpus, and spend fixture.

| Record | One field per | Arms |
| --- | --- | --- |
| `user_coverage` ([`UserCoverage`](../../../crates/rimz/src/agents/definition.rs)) | `UserCapability`: what the person watching the sidebar gets (6) | `Full { note }`, `Partial { shows, limit }`, `Unsupported { reason }` |
| `coverage` ([`CoverageAnnotations`](../../../crates/rimz/src/agents/definition.rs)) | `IntegrationConcern`: what the adapter reads from the agent (19) | `Wired { via }`, `Partial { via, gap }`, `Unsupported { reason }` |
| `lifecycle_hooks` (`LifecycleAnnotations`) | `LifecycleSignalKind`: the native event behind each signal (11) | `Native { event }`, `Derived { via, gap }`, `Absent { reason }` |

`rimz coverage` leads with built-in support levels, area progress, and missing Usable elements from the embedded support report, followed by the capability grid with a detail table under it. `--wiring` adds the concern grid and the lifecycle-hook grid, each with its own detail table. Every detail cell carries its text, and a partial cell prints both halves (`via` with `gap`, `shows` with `limit`).

```console
$ rimz coverage --wiring
RimZ coverage

SUPPORT LEVELS
AGENT        VERSION  LEVEL           state  live_figures  history  account   asks  subagents  control  launch
claude       2.1.345  Usable          28/39         13/15    13/14     2/14  21/25      19/22    10/10   19/20
codex        0.163.0  Usable           3/39          8/15     4/14     1/14   7/27       0/22     8/10   17/20
amp          none     not yet Usable   0/39          0/15     0/14     0/14   0/27       0/22     0/10    4/20
...
antigravity  1.5.29   Usable          17/38          5/15     8/14     0/14   8/25      11/22     7/10   12/20
...

MISSING FOR USABLE
AGENT     MISSING
amp       state.turn_starts (untested), state.turn_ends (untested), asks.permission_waiting (untested), asks.question_waiting (untested), live_figures.context_fill (untested), deliver.interrupt (untested), deliver.send_now (untested), deliver.queue (untested)
...

WHAT EACH AGENT GIVES YOU
AGENT        state  live  history  account  ask  subagents
claude       ✓      ✓     ✓        ✓        ✓    ✓
codex        ✓      ✓     ✓        ✓        ✓    ✓
...
kiro         !      !     !        ✗        !    ✗
...
qoder        ✓      ✗     ✗        ✗        ✓    !
  legend ✓ full   ! partial   ✗ unsupported

DETAIL
...

WIRING — INTEGRATION CONCERNS
AGENT        turn  perm  plan  ask  answer  compact  sub  remind  bg  bgsh  end  idle  usage  live$  rich  install  spend  tools  remote
claude       ✓     ✓     ✓     ✓    ✓       ✓        ✓    ✓       ✓   ✓     ✓    ✓     ✓      ✓      ✓     ✓        ✓      ✓      ✓
codex        ✓     ✓     ✓     ✓    ✓       ✓        ✓    ✓       ✗   ✗     !    !     ✓      ✓      ✓     ✓        ✓      !      ✓
...
kiro         ✓     !     ✗     !    ✗       ✗        ✗    ✗       ✗   ✗     ✓    !     !      ✗      !     ✓        ✗      ✗      ✗
...
qoder        ✓     ✓     ✓     ✓    ✗       ✓        ✓    ✓       ✗   ✗     ✓    ✓     ✗      ✗      ✗     ✓        ✗      ✗      ✗
  legend ✓ wired   ! partial   ✗ unsupported
...
WIRING — LIFECYCLE HOOKS
AGENT        registered  turn_started  turn_ended  tool_used  awaiting_input  subagent_started  subagent_stopped  compacting  compaction_ended  ended  lost
...
qoder        ✓           ✓             ✓           ✓          ✓               ✓                 ✓                 ✓           ✓                 ✓      !
  legend ✓ native   ! derived   ✗ absent
```

The meaning of each concern, and the published matrices, are in [agent-support.md](../../reference/agent-support.md#the-wiring-matrix).

### Concern claims

A concern is `Wired` when it reaches a user-complete state, `Partial` when native coverage is incomplete and RimZ reconstructs the rest, and `Unsupported` when no inference reaches it from the current protocol surface. Reserve `Partial` for a surface the user can still see is missing something. A value RimZ reconciles to its authoritative figure at every turn boundary is `Wired` even without a continuous native push, which is why Pi and OpenCode claim `live$` wired. Pi's extension pushes the running cost on the hook wire, OpenCode's plugin pushes none, and for both the turn-end signal raises the card to the session's spend when that is higher ([adapter_opencode.md](./adapter_opencode.md#cost)). Codex claims `end` and `idle` partial because no per-session end or idle hook exists: pane liveness plus the reaper reconstruct end, and turn boundaries, the ask path, and the stall window cover the attention part of idle.

Conformance grounds some concerns in the adapter's own methods. `remind` must be `Wired` exactly when `append_system_text_channel` returns a channel, meaning RimZ-composed launch reminders can reach the agent's system or developer prompt, and it can never be `Partial`.

### The user-capability declaration

`user_coverage` states what the user gets, and these are the marks the [compatibility matrix](../../reference/agent-support.md#the-compatibility-matrix) prints. `Full` means complete and live, reading the way it does on Claude Code. `Partial` is a working version with a stated limit: part of the detail, or all of it late. `Unsupported` means there is nothing to render.

How RimZ obtains a figure does not affect its mark. A value folded from a transcript tail and a value pushed by a native hook both read `Full` when the surface is complete and current, and a native signal carrying half the story reads `Partial`. The strings print verbatim to users through `rimz coverage`, so they are product language: lowercase, no trailing period, roughly six to fourteen words, phrased as what the card shows. The rubric that fixes each mark per capability is [agent-support.md](../../reference/agent-support.md#what-the-marks-mean). Write against its ladders rather than inventing a rung.

`user_capabilities_are_complete_and_grounded` in [`conformance.rs`](../../../crates/rimz/src/agents/conformance.rs) links the two records in one direction, through the concerns behind each capability:

| Capability | Backing concerns |
| --- | --- |
| `state` | `turn_lifecycle` |
| `live` | `context_usage`, `realtime_cost` |
| `history` | `account_spend` |
| `ask` | `permission`, `plan_approval`, `user_question` (any one suffices) |
| `subagents` | `subagents` |

A `Full` mark needs every backing concern wired, except `ask`, which needs one: a single blocking path reaching `rimz asks` is the whole user-visible claim. An `Unsupported` mark needs every backing concern unsupported. Between those bounds the roll-up is the adapter's judgement: mark `Partial` when the user-visible result is still incomplete or late, and say which in `limit`. `account` has no concern mapping, because its truth is the provider probe the account fixtures cover ([providers.md](./providers.md)). Every arm carries non-empty text, and a `Partial` names what does land as well as what is missing.

A declared absence reads as one wherever it surfaces: `rimz coverage` prints every reason, and `rimz doctor`'s hook row prints a self-managed hook install with its `Capabilities::hook_install` reason (`AgentSpec::hook_install_failure_detail`, read in `crates/rimz/src/cli/doctor/agents.rs`). Nobody has to debug it as an accidental gap.

## Adding an agent

A third-party agent normally ships as a [process plugin](../../reference/agent-plugins.md): one machine-tier manifest, an agent-side shim speaking the canonical envelope, optional probes, and no RimZ source change. A built-in is warranted when RimZ must own a native config migration (a hook installer that writes the agent's own config) or a protocol surface the canonical wire cannot express (an out-of-band rich-context transport, a bespoke ask-answer path).

A built-in lands as one private directory under [`adapters/`](../../../crates/rimz/src/agents/adapters/mod.rs), one `registry::BUILTINS` entry, conformance coverage, and its own adapter page. The directory layout is consistent across kinds:

| File | Holds |
| --- | --- |
| `mod.rs` | the unit-struct adapter, its `static AgentSpec`, and every capability `impl` |
| `payloads.rs` | typed structs for the native wire, parsed structurally rather than by digging through `Value` |
| `install.rs` | the managed integration, or the `ManagedSource` it declares |
| `hooks.json`, `plugin.ts`, `extension.ts`, `index.ts` | the integration file RimZ embeds and writes whole, for the adapters that author one |
| `account.rs`, `oauth_usage.rs` | the login probe and the account-usage query ([providers.md](./providers.md)) |
| `spend.rs` (or a `spend/` directory beside it) | the read-only full-history cost parser |
| `transcript.rs` | native transcript normalization |
| `tests.rs` or `tests/` | the conformance corpus and the stdout goldens |

`spend.rs` is sidebar-safe by construction: the `ensure_spend_parser_boundaries` invariant rejects store-write, run-wake, and broker imports in any spend path.

The adapter-boundary invariant names each provider module and adapter type in two lists in `xtask/src/invariants.rs::ensure_private_agent_adapter_boundary`, so a new built-in adds its module name and its `<Kind>Adapter` type there, or code outside `agents` can name it unchecked.

Because the observation an adapter emits is agent-agnostic, a new kind inherits the state machine, ranking, liveness, attention routing, messaging, supervised runs, and the sidebar row. The exceptions are the kind-string branches listed under [the one rule](#the-one-rule). The sequenced playbook, from protocol reference to landed adapter with its deliverables checklist, is [agent-adapters.md](../../contributing/agent-adapters.md). The authoring contract is [`crates/rimz/src/agents/AGENTS.md`](../../../crates/rimz/src/agents/AGENTS.md).

### Extending the signal vocabulary

Adding a [`LifecycleSignal`](../../../crates/rimz/src/agents/lifecycle.rs) variant is deliberately harder than adding an adapter, because every variant costs an edge in one shared transition table. A new provider-observed variant needs both a concrete native event on a shipping provider that no existing variant plus enrichment expresses, and a distinct `(status, phase)` edge in `step`, landed with its edge test and the totality test extended. Anything short of both is enrichment on an existing signal.

`CompactionEnded` and `TurnInterrupted` are the worked examples. `TurnInterrupted` lands a canceled turn at idle without a false success or failure. Amp, Codex, Droid, Grok, Muse, OMP, Pi, and Qoder emit it, among them Codex's interrupt hook and Pi's aborted settled outcome. A variant need not add a `LifecycleSignalKind`: `TurnInterrupted` declares coverage under `turn_ended`.

## See also

- [model.md](./model.md): what happens to an observation: the rollup, the state machine, and the displayed-status projection.
- [instances.md](./instances.md): how a session binds to its pane, including lazy registration.
- [providers.md](./providers.md): the account and balance half of an integration.
- [spending.md](./spending.md): the spend parser's consumer and the price book.
- [plugin.md](./plugin.md): the third-party process-plugin manifest, wire, and probes.
- [agent-adapters.md](../../contributing/agent-adapters.md): the step-by-step integration playbook and deliverables checklist.
- [agent-support.md](../../reference/agent-support.md): the published capability, wiring, and lifecycle-hook matrices.
- [adapter_claude.md](./adapter_claude.md) and its seventeen siblings: per-kind native mappings.
- [claude-reference.md](../../externals/agent-adapter/claude-reference.md) and its siblings: the raw upstream protocols adapters read, pinned to source URLs.
