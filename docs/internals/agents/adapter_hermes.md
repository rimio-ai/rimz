# Hermes adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. The raw upstream protocol is in [hermes-reference.md](../../externals/agent-adapter/hermes-reference.md), pinned to Hermes Agent v0.22.2.

`crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter` supports the classic CLI (`hermes chat --cli`) of Hermes Agent 0.22.2 or later through shell hooks in the default profile's `config.yaml`. It reads no Hermes session database, so `SessionCapability`, `TranscriptCapability`, `SpendingCapability`, and `AccountCapability` are empty `impl`s.

## Launch and resume

`crates/rimz/src/agents/adapters/hermes/mod.rs::HERMES_SPEC` targets classic `hermes chat --cli` because `hermes --tui` launches a separate Ink process whose identity is unvalidated ([reference](../../externals/agent-adapter/hermes-reference.md#processes-and-transports)). Prompts use `PromptStyle::JoinedFlag("--query")` because argparse can treat a separate leading-dash value as an option ([reference](../../externals/agent-adapter/hermes-reference.md#launch-prompts-and-resume)).

Ask passes no flag, so Hermes follows the user's `approvals.mode`. Plan passes none because `/plan` is a prompt convention with no enforced read-only policy ([reference](../../externals/agent-adapter/hermes-reference.md#planning-and-added-system-text)). Hermes has a middle approval tier (`approvals.mode: smart`) but no launch flag for it, so `hermes-auto` is unregistered and `hermes-auto-approve` runs as `--yolo` (`AutoApproveSupport::RunsAsYolo`). The resume picker is unsupported, and fork is unsupported because Hermes's `/branch` is untraced.

Hermes launches carry no RimZ system text outside the user's prompt. `LaunchCapability::append_system_text_channel` stays `None` because a nonempty `HERMES_EPHEMERAL_SYSTEM_PROMPT` replaces the user's `display.personality` and `agent.system_prompt` ([reference](../../externals/agent-adapter/hermes-reference.md#planning-and-added-system-text)). No `SystemPromptFile` matcher is declared, so profile system prompts fail (`crates/rimz/src/harness/prompt_compose.rs::read_system_prompt`).

`crates/rimz/src/cli/agents_cmd/session_step.rs::run` enforces `crates/rimz/src/agents/adapters/hermes/install.rs::MIN_VERSION` against `hermes` on the pane's `PATH`; an unreadable version passes. The floor is the release the [reference](../../externals/agent-adapter/hermes-reference.md) was checked against, not the first one with the hooks RimZ reads. `process_names` lists `hermes`, the name Hermes sets with `prctl(PR_SET_NAME)`, because `python3` would claim every Python process on the host. Whether the rename always precedes the first hook is unverified ([reference](../../externals/agent-adapter/hermes-reference.md#processes-and-transports)).

## Install

Install edits only the `config.yaml` of the home that `crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter::config_home` resolves. A profile selected with `hermes -p NAME` has its own home, so it runs no RimZ hook unless `HERMES_HOME` named that home at install ([reference](../../externals/agent-adapter/hermes-reference.md#home-profiles-authentication-and-skills)).

`crates/rimz/src/agents/adapters/hermes/install.rs::COMMAND` stays identical across every event and RimZ version because Hermes keys shell-hook consent on the exact `(event, command)` pair; changing the command string would re-prompt every user.

`crates/rimz/src/agents/adapters/hermes/install.rs::Config::parse` and `crates/rimz/src/agents/adapters/hermes/install.rs::Config::render` splice only the top-level `hooks` stanza around a `serde-saphyr` parse so every byte outside `hooks` stays untouched. The rewritten `hooks` value is JSON, which is valid YAML, so no second YAML serializer is needed. Rewriting drops comments inside `hooks` and on its boundary lines, and strips quoting from the `hooks` key, while keeping user entries and Hermes's reserved `output_spill` and `outbound` subsections. When the merged `hooks` map equals what the file already holds, `crates/rimz/src/agents/adapters/hermes/install.rs::preview_at` keeps the original bytes verbatim because Hermes's own config writes re-emit `hooks` in their own layout. `crates/rimz/src/agents/adapters/hermes/install.rs::Config::parse` refuses any YAML whose `hooks` stanza it cannot splice without changing the meaning of the rest, such as anchors, aliases, tags, or a multiline or repeated `hooks` key. The refusal writes nothing and names the resolved file and dry-run fix (`crates/rimz/src/agents/adapters/hermes/install.rs::config_refusal`).

`crates/rimz/src/agents/adapters/hermes/install.rs::HermesAdapter::install_blocker` delegates to `preview`, so every install refusal blocks before a write ([adapter.md](./adapter.md#hook-install)); an unreadable `hermes --version` does not block.

### Hook consent

Hermes skips unapproved shell hooks on non-terminal stdin and prompts per `(event, command)` on a terminal, persisting approvals in `$HERMES_HOME/shell-hooks-allowlist.json` ([reference](../../externals/agent-adapter/hermes-reference.md#shell-hook-wire)). RimZ never writes that file and never passes `--accept-hooks` or `HERMES_ACCEPT_HOOKS`, because blanket acceptance would also approve unseen user-configured hooks.

`crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter::hook_trust_choice` lets a watched launch proceed with a notice, because only the user can answer the prompt. Refusals name either Hermes's own text (`crates/rimz/src/agents/mod.rs::hook_trust_fix`) or a command for the user to run (`crates/rimz/src/config/definitions/mod.rs::hook_trust_fix`). The launch-class matrix is in [adapter_codex.md](./adapter_codex.md#hook-trust) and [launch checks](../../reference/cli/agents.md#the-account-check-at-launch).

## Hooks and lifecycle

`crates/rimz/src/agents/adapters/hermes/mod.rs::HermesAdapter::decode_hook` emits empty stdout on every event. Key design choices across the wired events in `crates/rimz/src/agents/adapters/hermes/mod.rs::HERMES_HOOKS`:

- `on_session_start` and `on_session_reset` (`/new`) both map directly to `LifecycleSignal::Registered`. `on_session_reset` does not end the prior root; [same-pane ownership](./instances.md#same-pane-ownership) chooses which root owns the card.
- `on_session_end` is a per-turn boundary despite its name, and only `extra.failed` marks an error, so an interrupted turn folds to `Success`.
- `post_tool_call` carries the constant native key `hermes:post_tool_call`, which matches no human-input `request_id`, so a sibling tool cannot close a prompt that carries one. An ask without a `request_id` closes on the next tool.
- `on_human_input_resolved` fires in a `finally` block ([reference](../../externals/agent-adapter/hermes-reference.md#native-prompts-and-permissions)) and can arrive after `on_session_end` settles the row. Mapping it to `LifecycleSignal::AskResolved` lets `crates/rimz/src/agents/lifecycle.rs::step` ignore resolutions outside `Waiting`, so a late resolution never reopens a settled row. Human-input brackets stay lifecycle-only because Hermes has no structured answer route; answer in Hermes's pane.
- `registers_lazily` is `false` and `local_session_discovery` is `Unsupported`, so a hooked pane shows the idle row until its first hook arrives ([instances.md](./instances.md#before-a-session-binds)); a resume can continue without refiring `on_session_start`. No wired Hermes hook reports session exit. The `rimz exec` wrapper records `ended` on a deliberate close (`crates/rimz/src/cli/agents_cmd/exec.rs::resolve_deliberate_end`), and the [reaper](./instances.md#session-death) infers every other end.
- `subagent_start` and `subagent_stop` follow the shared identity rules ([model.md](./model.md#subagents)). `subagent_stop` fires during result processing rather than at the child's last token ([reference](../../externals/agent-adapter/hermes-reference.md#native-subagents)).

Hermes events outside `crates/rimz/src/agents/adapters/hermes/mod.rs::HERMES_HOOKS` stay uninstalled. `on_session_finalize` fires on `/new` as well as at exit, so it does not mark an end. `pre_tool_call` can block tools while `post_tool_call` already carries what RimZ reads. `pre_approval_request` and `post_approval_response` repeat waits that `on_human_input_request` already covers. Every other unread hook, such as `pre_api_request` or `post_llm_call`, would add a consent prompt and extra spawns.

## Context

`post_api_request` supplies observed context according to the `hermes` row in [adapter.md](./adapter.md#context-reading-decision-table) and [model.md](./model.md#context-readings-and-fill), with no lifecycle signal. The decoder ignores `response` and `assistant_message` on that payload, though the raw frame stays in the [hook ingress log](../store.md#hook-ingress) until the drain truncates it.

## Account, cost, and history

The hook payload carries tokens without billed dollars, and usage can be subscription-included or of unknown cost status ([reference](../../externals/agent-adapter/hermes-reference.md#context-usage-and-cost)). Pricing those tokens would invent bills, so realtime cost and spend stay unsupported. History and account stay unsupported until `state.db` has a validated read-only query.

`supports_named_logins` is `false` even though `HERMES_HOME` is declared as `config_home_env_keys` (so scoped views pin it): Hermes can fall back to the global root's credentials, so a separate home does not isolate an account ([reference](../../externals/agent-adapter/hermes-reference.md#home-profiles-authentication-and-skills)).

## Known gaps

- The memory `write_approval` prompt emits no human-input bracket, so that wait never reaches the card. Whether secret, vault, and confirmation panels emit one is unchecked.
- With non-default `compression.in_place: false`, compression can switch `session_id` mid-turn without an event. No supersession rule links the two ids ([instances.md](./instances.md#supersession)), so when the turn end carries the new id, `KeepPrimary` leaves the older open root owning the card.
- A profile `skills` list refuses under scoped isolation (`ManualSkill::Unsupported`, no user-only skill marker) and warns on the host (`HostSkills::Unsupported`, `--skills` preloads rather than restricts), where a listed skill that exists only in the checkout's `.agents/skills` refuses the launch instead. Profile tool rules warn and are dropped (`ToolRules::Unsupported`).
- `LaunchCapability::project_skills` keeps its default `ProjectSkills::Unread` because Hermes reads project skills only under roots listed in `skills.trusted_project_dirs`, which starts empty ([reference](../../externals/agent-adapter/hermes-reference.md#project-skills)).
