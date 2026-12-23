# Hermes adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. The raw upstream protocol is in [hermes-reference.md](../../externals/agent-adapter/hermes-reference.md), pinned to Hermes Agent v0.22.2.

`crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter` supports the classic CLI (`hermes chat --cli`) of Hermes Agent 0.22.2 or later through shell hooks in the default profile's `config.yaml`. It reads no Hermes session database, so `SessionCapability`, `TranscriptCapability`, `SpendingCapability`, and `AccountCapability` are empty `impl`s.

## Launch and resume

`crates/rimz/src/agents/adapters/hermes/mod.rs::HERMES_SPEC` targets classic `hermes chat --cli` because `hermes --tui` launches a separate Ink process whose identity is unvalidated ([reference](../../externals/agent-adapter/hermes-reference.md#processes-and-transports)). Prompts use `PromptStyle::JoinedFlag("--query")` because argparse can treat a separate leading-dash value as an option ([reference](../../externals/agent-adapter/hermes-reference.md#launch-prompts-and-resume)). Reasoning levels use `StaticPresetMatcher::ValueFlag` so `render_preset` refuses unknown levels before launch rather than letting Hermes reject them.

Ask and plan pass no permission flag because Hermes's `/plan` is a prompt convention with no enforced read-only policy ([reference](../../externals/agent-adapter/hermes-reference.md#planning-and-added-system-text)). Hermes has no approval tier between ask and yolo, so `hermes-auto` is unregistered while `hermes-auto-approve` runs as `--yolo` (`AutoApproveSupport::RunsAsYolo`). Resume picker and fork are unsupported because Hermes's `/branch` is untraced.

Hermes launches carry no RimZ system text outside the user's prompt. `LaunchCapability::append_system_text_channel` stays `None` because a nonempty `HERMES_EPHEMERAL_SYSTEM_PROMPT` replaces the user's `display.personality` and `agent.system_prompt` ([reference](../../externals/agent-adapter/hermes-reference.md#planning-and-added-system-text)), and no `SystemPromptFile` matcher is declared so profile system prompts fail with `PromptComposeErr::Unsupported` (`crates/rimz/src/harness/prompt_compose.rs::read_system_prompt`).

Interactive launches enforce `crates/rimz/src/agents/adapters/hermes/install.rs::MIN_VERSION` (0.22.2, where human-input hooks appear) on the pane's `PATH` via `crates/rimz/src/agents/version.rs::check_launch_version_floor`; an unreadable version passes. `process_names` matches `hermes` (renamed via `prctl(PR_SET_NAME)`) rather than `python3`, which would claim every Python process on the host; whether the rename always precedes the first hook is unverified ([reference](../../externals/agent-adapter/hermes-reference.md#processes-and-transports)).

## Install

`crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter::config_home` accepts `HERMES_HOME` only when it is absolute, not the filesystem root, and neither `HOME` nor an ancestor of `HOME`, falling back to `$HOME/.hermes`. Install edits `<home>/config.yaml` and fails only when `config_home` resolves to `None` (no valid `HERMES_HOME` and no non-empty `HOME`). Only the default profile is wired because named profiles live under `<home>/profiles/<name>` ([reference](../../externals/agent-adapter/hermes-reference.md#home-profiles-authentication-and-skills)).

`crates/rimz/src/agents/adapters/hermes/install.rs::COMMAND` stays identical across every event and RimZ version because Hermes keys shell-hook consent on the exact `(event, command)` pair; changing the command string would re-prompt every user.

`crates/rimz/src/agents/adapters/hermes/install.rs::Config::parse` and `crates/rimz/src/agents/adapters/hermes/install.rs::Config::render` splice only the top-level `hooks` stanza around a `serde-saphyr` parse so every byte outside `hooks` stays untouched. The rewritten `hooks` value is an indented JSON flow mapping (valid YAML) so accepted values survive without adding a second YAML serializer; rewriting drops comments inside `hooks` (and on its boundary lines) and any quoting of the `hooks` key, while preserving user entries and Hermes's reserved `output_spill` and `outbound` subsections. When the merged `hooks` map equals what the file already holds, `crates/rimz/src/agents/adapters/hermes/install.rs::preview_at` keeps the original bytes verbatim because Hermes's own config writes re-emit `hooks` in their own layout. Uneditable YAML (parse error, multiple documents, non-block root, non-mapping `hooks`, non-list/null shell-hook event value, or anchors, aliases, or tags inside `hooks` or on a multiline `hooks` key) refuses without writing and names the resolved path and dry-run fix (`crates/rimz/src/agents/adapters/hermes/install.rs::config_refusal`).

`crates/rimz/src/agents/adapters/hermes/install.rs::HermesAdapter::install_blocker` delegates to `preview` so an older Hermes, unresolvable config path, unreadable `config.yaml`, or YAML refusal blocks before any write ([adapter.md](./adapter.md#hook-install)); an unreadable `hermes --version` does not block.

### Hook consent

Hermes skips unapproved shell hooks on non-terminal stdin and prompts per `(event, command)` on a terminal, persisting approvals in `$HERMES_HOME/shell-hooks-allowlist.json` ([reference](../../externals/agent-adapter/hermes-reference.md#shell-hook-wire)). RimZ never writes that file and never passes `--accept-hooks` or `HERMES_ACCEPT_HOOKS`, because blanket acceptance would also approve unseen user-configured hooks. `crates/rimz/src/agents/adapters/hermes/install.rs::untrusted_at` mirrors Hermes's exact `(event, command)` allowlist check for catalog events holding owned entries.

`crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter::hook_trust_choice` opts Hermes into watched launches that proceed with a notice, while `crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter::hook_trust_fix` supplies the refusal fix for `rimz doctor`, supervised runs, loops, and message replies (`crates/rimz/src/agents/mod.rs::hook_trust_fix`); unattended starts and rebirth print a user-run command instead (`crates/rimz/src/config/definitions/mod.rs::hook_trust_fix`). The launch-class matrix is in [adapter_codex.md](./adapter_codex.md#hook-trust) and [launch checks](../../reference/cli/agents.md#the-account-check-at-launch).

## Hooks and lifecycle

`crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter::decode_hook` emits empty stdout on every event. Key design choices across the wired events in `crates/rimz/src/agents/adapters/hermes/mod.rs::HERMES_HOOKS`:

- `on_session_start` and `on_session_reset` (`/new`) both map directly to `LifecycleSignal::Registered`. `on_session_reset` does not end the prior root; [same-pane ownership](./instances.md#same-pane-ownership) chooses which root owns the card.
- `on_session_end` is a per-turn boundary despite its name, and only `extra.failed` marks an error, so an interrupted turn folds to `Success`.
- `post_tool_call` carries the constant native key `hermes:post_tool_call`, which matches no human-input `request_id` (and `crates/rimz/src/agents/lifecycle.rs::step` also ignores keyless `ToolUsed` while a keyed wait is open), so a sibling tool never closes an open prompt.
- `on_human_input_resolved` fires in a `finally` block ([reference](../../externals/agent-adapter/hermes-reference.md#native-prompts-and-permissions)) and can arrive after `on_session_end` settles the row. Mapping it to `LifecycleSignal::AskResolved` lets `crates/rimz/src/agents/lifecycle.rs::stale_ask_close` ignore resolutions outside `Waiting` (or carrying a different key when both keys are present) instead of reopening a settled row. Human-input brackets stay lifecycle-only because Hermes has no structured answer route; answer in Hermes's pane.
- `registers_lazily` is `false` and `local_session_discovery` is `Unsupported`, so a hooked pane shows the idle row until its first hook arrives ([instances.md](./instances.md#before-a-session-binds)); a resume can continue without refiring `on_session_start`. `ended` derives from the `rimz exec` wrapper.
- `subagent_start` and `subagent_stop` follow the shared identity rules ([model.md](./model.md#subagents)). `subagent_stop` fires during result processing rather than at the child's last token ([reference](../../externals/agent-adapter/hermes-reference.md#native-subagents)).

Deliberately uninstalled events: `on_session_finalize` (its `session_boundary` reason cannot distinguish exit from `/new`), `pre_tool_call` (blocking-capable, while `post_tool_call` carries what RimZ reads), `pre_approval_request` and `post_approval_response` (redundant second correlation shape for waits already covered by `on_human_input_request`), and request/auxiliary/stream/verify hooks (each adds another consent prompt and a spawn per request for nothing RimZ reads).

## Context

`post_api_request` supplies observed context according to the `hermes` row in [adapter.md](./adapter.md#context-reading-decision-table) and [model.md](./model.md#context-readings-and-fill), with no lifecycle signal. The decoder ignores `response` and `assistant_message` on that payload, though the raw frame stays in the [hook ingress log](../store.md#hook-ingress) until the drain truncates it.

## Account, cost, and history

Hermes reports tokens without billed dollars, and usage can be subscription-included or of unknown cost status ([reference](../../externals/agent-adapter/hermes-reference.md#context-usage-and-cost)); pricing tokens through the price book would invent bills, so realtime cost and spend stay unsupported. History and account stay unsupported until `state.db` has a validated read-only query.

`supports_named_logins` is `false` even though `HERMES_HOME` is declared as `config_home_env_keys` (so scoped views pin it): Hermes can fall back to the global root's credentials, so a separate home does not isolate an account ([reference](../../externals/agent-adapter/hermes-reference.md#home-profiles-authentication-and-skills)).

## Known gaps

- Only the default profile is wired (`<home>/config.yaml`); `hermes -p NAME` runs no RimZ hook.
- The memory `write_approval` prompt emits no human-input bracket, and secret, vault, and confirmation panels are unchecked, so those waits never reach the card.
- With non-default `compression.in_place: false`, rotating compression switches `session_id` without an event; no supersession rule links the ids ([instances.md](./instances.md#supersession)), so `KeepPrimary` keeps the older open root owning the card while turn end lands on the new id.
- A profile `skills` list refuses under scoped isolation (`ManualSkill::Unsupported`, no user-only skill marker) and warns on the host (`HostSkills::Unsupported`, `--skills` preloads rather than restricts). Profile tool rules warn and are dropped (`ToolRules::Unsupported`).
- `LaunchCapability::project_skills` keeps its default `ProjectSkills::Unread` because Hermes reads project skills only under roots listed in `skills.trusted_project_dirs`, which starts empty ([reference](../../externals/agent-adapter/hermes-reference.md#project-skills)).
- Process-name matching relies on the unverified ordering of Hermes's `prctl` rename and its first hook.
- An isolated scratch-home live check must symlink `$HERMES_HOME/installs` to `~/.hermes/installs` so Hermes can start, which touches `pm-runtime` and takes `~/.hermes/hermes-agent/.git/hermes-update.lock` in real state.
