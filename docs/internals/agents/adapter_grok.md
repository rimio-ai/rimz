# Grok Build adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. Accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md), and the raw upstream protocol is in [grok-reference.md](../../externals/agent-adapter/grok-reference.md).

RimZ launches the stock `grok` TUI (minimum release `2.0.0`, upgrade fix ``run `grok update` ``), installs passive hooks in `${GROK_HOME:-~/.grok}/hooks/rimz.json`, and reads Grok Build 2.0.x unified session state under `${GROK_HOME:-~/.grok}/agent-host/`: per-session metadata, usage, fork lineage, sidecars, and read-only `session.sqlite` under `sessions/<id>/`, subagent markers under `grok-task-depths/<id>`, and conversation transcripts at `projects/<slug>/agent-transcripts/<id>/<id>.jsonl`. Account identity and session reads stay local; the quota probe runs `grok usage --json` only for a usable session login when `RIMZ_OAUTH_USAGE_OFFLINE` is off. Its mapping is checked against Grok Build 2.0.6 unified, the surface [grok-reference.md](../../externals/agent-adapter/grok-reference.md) records. ACP and remote control are outside the adapter.

The adapter lives in [`crates/rimz/src/agents/adapters/grok/`](../../../crates/rimz/src/agents/adapters/grok/mod.rs), one concern per file:

| File | Owns |
| --- | --- |
| [`mod.rs`](../../../crates/rimz/src/agents/adapters/grok/mod.rs) | the `AgentSpec` (`GROK_DESCRIPTOR`), the `2.0.0` launch version floor, named-account home entries and ambient `GROK_AUTH_PATH` isolation, the hook catalog (`GROK_HOOKS`), hook decoding (`decode_hook`, `lifecycle_signal`, `notification_ask`), resume discovery, local context refresh, and spending/transcript capability wiring |
| [`install.rs`](../../../crates/rimz/src/agents/adapters/grok/install.rs) | the managed hook source, the managed-hooks policy check, and the `2.0.0` CLI version floor on install and preview |
| [`paths.rs`](../../../crates/rimz/src/agents/adapters/grok/paths.rs) | the Grok home, `agent-host` roots (`sessions`, `projects`), session ID validation, auth and hooks paths, binary lookup (`locate_binary`), and unified root transcript validation and lazy resolution |
| [`payloads.rs`](../../../crates/rimz/src/agents/adapters/grok/payloads.rs) | the tolerant camelCase hook payload (`HookPayload`) |
| [`session.rs`](../../../crates/rimz/src/agents/adapters/grok/session.rs) | `meta.json`, `grok-session-model`, `grok-session-effort`, `grok-fork`, and `grok-task-depths` readers, fail-fast read-only `session.sqlite` context-window reads, the composite stat gate (`combined_stat`), and `FullScan` local-session discovery (`discover`) |
| [`transcript.rs`](../../../crates/rimz/src/agents/adapters/grok/transcript.rs) | unified `agent-transcripts` JSONL parsing (`parse_messages`, `parse_assistant_suffix`, `last_assistant_message`) and `<timestamp>` / `<user_query>` extraction |
| [`spend.rs`](../../../crates/rimz/src/agents/adapters/grok/spend.rs) | completed-turn spend and per-turn history pairing (`session_turns`) from `agent-host/sessions/<id>/usage.json`, fork ancestor exclusion, anchored rewrite-safe cursors, and dedup keys |
| [`account.rs`](../../../crates/rimz/src/agents/adapters/grok/account.rs) | the secret-free projection of `auth.json` (`probe`, `select_session`) and metadata-only inputs stamp (`inputs_stamp`) |
| [`usage.rs`](../../../crates/rimz/src/agents/adapters/grok/usage.rs) | direct account quota probe via `grok usage --json` (`probe`, `classify_output`) |

## Hooks and lifecycle

### Install

`rimz hooks install grok` writes one hook block per event in `GROK_HOOKS`, each running `rimz hooks feed --source grok` with a 4-second timeout (`crates/rimz/src/agents/adapters/grok/install.rs::SPEC`). The catalog is every event in the mapping table below. It omits `PreToolUse`, Grok's blocking decision channel, and `PermissionDenied`. Install keeps unrelated hooks in the file and reclaims any older entry whose command carries the same marker. Uninstall removes RimZ's entries and writes back the rest. A relative `GROK_HOME` refuses the install, and `RIMZ_GROK_HOOKS` overrides the hook file path for tests (`crates/rimz/src/agents/adapters/grok/paths.rs::hooks_path`).

Grok requires CLI `2.0.0` or later (`crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::min_version`) with upgrade fix ``run `grok update` `` (`crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::version_upgrade_fix`). Launch checks that floor through `crates/rimz/src/agents/version.rs::check_launch_version_floor`, and `crates/rimz/src/agents/adapters/grok/install.rs::GrokManagedIntegration::install_blocker` reuses the same check via `crates/rimz/src/agents/adapters/grok/install.rs::version_blocker` (resolving `grok` from `login_env`'s `PATH`, falling back to `crates/rimz/src/agents/locate.rs::locate_binary` when `PATH` is absent, and then `$GROK_HOME/bin/grok`). A detected CLI older than `2.0.0` refuses `install`, `preview`, and `install_blocker` (and suppresses `outdated_files`), while a missing binary or unparseable output abstains. `grok --version` prints `grok 2.0.6 (945b2101f8a1, public 1.0.97) [unified]`, where `crates/rimz/src/agents/version.rs::conventional_cli_version` parses `2.0.6` ahead of the parenthetical public release. `crates/rimz/src/agents/adapters/grok/install.rs::GrokManagedIntegration::hooks_disabled` stays strictly file-only and checks only managed-hooks policy without spawning a subprocess.

`crates/rimz/src/agents/adapters/grok/install.rs::GrokManagedIntegration::wiring_input_paths` delegates directly to `crates/rimz/src/agents/adapters/grok/install.rs::MANAGED_SOURCE` (`wiring_input_paths`), which returns an empty list because Grok declares `LocalSessionDiscovery::FullScan`.

The hook command sets no `RIMZ_AGENT_PID`, so the feed finds its agent by walking up to 32 ancestors for a process in the same RimZ state world whose `comm` is in the spec's `process_names` (`crates/rimz/src/cli/hooks/proctree.rs::walk_to_agent_ancestor`, [instances.md](./instances.md#session-death)). Those names are `grok` for official installs and `xai-grok-pager` for a source build; `agent-host*` is excluded so the per-window daemon never intercepts ownership ahead of the TUI. By default each interactive TUI spawns its own `agent-host/daemon-<pid>.sock`, so hooks inherit that pane's environment and keep the `grok` TUI in their ancestor chain, and the adapter keeps default pane-owned `Agent` ingress (`daemon_hooked_sessions: false`). Opt-in shared-leader misattribution is recorded under [Known gaps](#known-gaps).

### Managed-hooks policy

Grok drops every hook that is not managed policy once a policy layer sets `allow_managed_hooks_only` (or Claude's spelling, `allowManagedHooksOnly`) to `true`. RimZ reads the same layers before it installs or launches (`crates/rimz/src/agents/adapters/grok/install.rs::policy_blocker_at`):

| Layer | Files |
| --- | --- |
| System | `/etc/grok/managed_config.toml`, `/etc/grok/requirements.toml` |
| User | `managed_config.toml` and `requirements.toml` in `GROK_HOME`, else `$HOME/.grok` |
| Claude managed settings | `/etc/claude-code/managed-settings.json` on Linux, `/Library/Application Support/ClaudeCode/managed-settings.json` on macOS |

The read follows upstream's. An unreadable or unparseable layer is skipped. A layer engages the pin when either key holds any value but `false`, or when the two spellings disagree. An engaged pin blocks RimZ unless a system layer carries a command hook whose command contains `rimz hooks feed --source grok`, since Grok keeps the `/etc/grok` files as managed policy. A handler in the user layer does not count. The user layer resolves from the login env each caller passes, so a pin in one account's Grok home blocks only the logins that use that home.

RimZ refuses a blocked login at two seams. `install_blocker` checks managed-hooks policy first (before the `2.0.0` version floor), refuses `rimz hooks install grok` and preview, makes detected installs skip Grok ([adapter.md](./adapter.md#hook-install)), and reaches `rimz doctor`. `hooks_disabled` makes `agents::preflight_hooks` refuse ahead of its hooks-missing check, which covers every launch, restart, resume, and fork, supervised runs, loop fires, and queued message delivery. Both refusals name the file that engaged the pin and the administrator's fix (`crates/rimz/src/agents/adapters/grok/install.rs::POLICY_FIX`). A shipped binary has no override. Only a `testkit` build re-roots the machine-wide paths under `RIMZ_TEST_GROK_POLICY_ROOT`, which the integration harness points at an empty per-test directory (`crates/rimz/tests/integration/common/env.rs`).

Two cases are accepted gaps. RimZ does not verify Grok's signature, so it ignores a handler in a signed user `requirements.toml`. It also does not read macOS MDM policy.

### Event names

Grok 2.0.x emits both camelCase keys (`hookEventName` in snake_case, `sessionId`, `transcriptPath`, `toolName`) and snake_case compatibility duplicates (`hook_event_name` in PascalCase, `session_id`, `transcript_path`, `tool_name`) inside the same stdin JSON object. `crates/rimz/src/agents/adapters/grok/payloads.rs::HookPayload` uses `#[serde(default, rename_all = "camelCase")]` with no `#[serde(alias = "...")]` attributes, so serde ignores the snake_case duplicates rather than rejecting the object as a duplicate field (which would make `decode_or_default` drop every field to `Default`). `crates/rimz/src/agents/adapters/grok/mod.rs::canonical_event_name` drops non-alphanumerics and folds case before matching `KNOWN_EVENTS`, so both snake_case and PascalCase event names reach shared lifecycle dispatch as the PascalCase name.

### Event mapping

A hook belongs to a child session when its payload carries `subagentType`. Every row below applies to a root session unless it names the child case.

| Native event | Signal | Detail |
| --- | --- | --- |
| `SessionStart` | `registered` on `sessionId` | `source: new` marks fresh lineage. `source: load` marks forked lineage when `$GROK_HOME/agent-host/sessions/<id>/grok-fork` holds a valid parent session id (`crates/rimz/src/agents/adapters/grok/session.rs::read_fork_parent`). Reads `$GROK_HOME/agent-host/sessions/<id>/` directly even when `transcriptPath` is absent: `meta.json` supplies title and a workspace fallback, `grok-session-model` (falling back to payload `modelId`) supplies `launch.model`, and `grok-session-effort` supplies `launch.effort` |
| `UserPromptSubmit` | `turn_started` | turn id `promptId` on root (absent inside child), with the sanitized optional prompt |
| `PostToolUse` | `tool_used` | sets `name` to trimmed non-empty `toolName` (feeding live `AgentState::tool_calls`), `native_key` to `toolUseId`, and mutating/editing effects from `GROK_DESCRIPTOR.tools` (covering both daemon snake_case names and unified PascalCase transcript names, with `editing` a subset of `mutating`) |
| `PostToolUseFailure` | `tool_used`, `Observed` (neither mutating nor editing) | sets `name` to trimmed non-empty `toolName` and `native_key` to `toolUseId`; no turn error, since the tool failure goes back to the model and the turn continues |
| `Notification` | `awaiting_input` for an exact ask, else nothing | see [Notifications](#notifications) |
| `Stop` | `turn_ended`, clean | only for `reason: end_turn`. Every other reason, such as the session-close `channel_closed` and `shutdown`, is ignored |
| `StopFailure` | `turn_ended`, errored | label `errorDetails`, else `error`, cut to 160 characters. `rate_limit` is `paused_rate_limit`, `server_error` is `paused_overloaded`, `authentication_failed`, `invalid_request`, and `max_output_tokens` fail, and any other kind is classified from the label (`TurnErrorClass::classify_label`) |
| `StopCancelled` | root: `turn_interrupted`. Child: `turn_ended` | a child's end is errored unless `cancelledBy` is `user`, because a child cannot rest idle |
| `SubagentStart` | `subagent_started` on `subagentId` | parented by `sessionId`. Task is `description`, else `subagentType`, else `agentType`. Dropped when either id is missing |
| `SubagentStop` | `turn_ended`, clean, on the child's own `sessionId` | shared subagent correlation resolves it under the spawning parent |
| `PreCompact` / `PostCompact` | `compacting` / `compaction_ended` | `source` `auto` or `automatic` is automatic, `manual` is manual |
| `SessionEnd` | `ended` | a child's `SessionEnd` is ignored, because its turn report already resolved the child |

### Turn reports

Grok 2.0.x fires at most one turn report per turn: `Stop` (`reason: end_turn`) for a clean end, `StopFailure` for an API error, or `StopCancelled` for a cancel, a turn cap, or a stalled turn (an interrupt while a `Stop` hook is already running can follow a completed `Stop` with `StopCancelled`). On exit, Grok dispatches `SessionEnd` alongside a trailing `Stop` with `reason: shutdown` (or `channel_closed`), which the adapter ignores. A child session fires its own hooks with its own `sessionId` and `subagentType`, never `Stop`. No envelope names the parent, so shared subagent correlation joins the child through the `SubagentStart` record the parent fired.

A report can arrive late. Grok dispatches a cancelled turn's report off its command loop, so the report can land after the next `UserPromptSubmit`. An interrupt that kills a slow `Stop` hook also sends `StopCancelled` after the `Stop`. Root `UserPromptSubmit`, `Stop`, `StopFailure`, and `StopCancelled` therefore carry `promptId` as the turn id. The state machine ignores a report for a turn the latest prompt superseded, and a cancel for a turn that already reported ([late turn reports](./model.md#late-turn-reports)). Child reports carry no turn id, since correlation resolves them.

A root turn report also sets a supervised run's final message from `lastAssistantMessage`. A clean `Stop` without that field falls back to the transcript (`crates/rimz/src/agents/adapters/grok/transcript.rs::last_assistant_message`).

### Notifications

An ask opens only on an exact pair of `notificationType` and label, where the label is `message`, else `title` (`crates/rimz/src/agents/adapters/grok/mod.rs::notification_ask`):

| `notificationType` | Label | Ask |
| --- | --- | --- |
| `permission_prompt` | `Tool permission requested` | Permission |
| `permission_prompt` | `Diff review requested` | Permission |
| `permission_prompt` | `Plan approval requested` | PlanApproval |
| `elicitation_dialog` | `User question requested` | Question |

A near match opens nothing. An `agent_error` notification opens no ask and records no turn error, because Grok can recover within the same turn. An unrecovered failure reaches `StopFailure`, which records the turn error. Human answers stay in Grok's native pane, and a `Notification` reply is always empty.

An ask carries `promptId` as its native key, while tools carry `toolUseId`. Those keys do not match, so a keyed ask holds until a turn boundary; a tool without a key also leaves it open ([waiting and asks](./model.md#waiting-and-asks)).

A root `idle_prompt` notification with a parseable timestamp writes an `Interrupted` context settle marker and no lifecycle report. The card rests only when that timestamp is newer than its last activity, so a delayed older notification cannot settle a newer prompt. A child notification, or one with a missing or invalid timestamp, attaches nothing. Local context refresh preserves the marker, and later hook activity clears it. The comparison holds because Grok and its feed child read the same host clock. One race remains: when Grok builds the envelope after a new prompt has already reached ingress, the card reads idle until the next hook.

### Hook stdout

Hook stdout is empty except on one path, hook context on a root `PostToolUse`: a supervised run's deadline-rung text, from the run's own session, comes back as `{"hookSpecificOutput":{"additionalContext":"..."}}`, the shape the spec's `hook_context` declares (`crates/rimz/src/cli/hooks.rs::attach_context`).

### Foreign payloads

Grok also runs hooks that other providers installed (through default `[compat.claude] hooks = true` and `[compat.cursor] hooks = true`), so a Grok envelope can reach `rimz hooks feed --source claude` or another kind. `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::recognizes_hook_payload` claims any payload carrying both `hookEventName` and `workspaceRoot` (both present on every 2.0.x dual-key envelope), and Grok is the only adapter that implements the recognizer. Under any other `--source`, `AgentDefinition::is_foreign_hook_payload` makes the feed (`crates/rimz/src/cli/hooks.rs::run_feed_inner`) exit 0 with empty stdout before it resolves the event name. Nothing is recorded: no ingress, no lifecycle event, no agent row. The user's Grok configuration stays untouched.

## Launch and resume

| Purpose | Argv |
| --- | --- |
| Interactive | `grok [flags]` |
| Supervised prompt | adds `-p <prompt> --output-format streaming-json`, never on an interactive TUI |
| Resume | `grok --resume <id>` |
| Fork | `grok --resume <id> --fork-session` |
| Model | `--model` |
| Reasoning effort | `--reasoning-effort` |
| Headless turn cap | `--max-turns` |
| Manual compaction | types `/compact`, with any guidance as trailing text |
| Launch reminders | `--rules`, alias `--append-system-prompt` |
| Ask, Auto, Yolo | `--permission-mode default`, `--permission-mode auto`, `--yolo` |
| Plan | nothing |

Launches check the `2.0.0` version floor (`crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::min_version` and `version_upgrade_fix`), refusing a detected older CLI with ``run `grok update` `` while abstaining when the binary is absent or its output does not parse.

Launch reminders merge into the last user-supplied `--rules` or `--append-system-prompt` value, joined by a blank line, so the launch carries one rules value (`crates/rimz/src/harness/launch.rs::merge_appended_system_text`).

Plan adds no argv. Grok's `/plan` is interactive, and RimZ leaves `--permission-mode plan` unmapped (see [Known gaps](#known-gaps)).

Process discovery reads a running command line whose program is `grok` for `-r <uuid>`, `--resume <uuid>`, or `--resume=<uuid>` (`crates/rimz/src/agents/adapters/grok/mod.rs::resumed_session_id`). A title instead of a UUID, a missing value, or `--fork-session` anywhere on the line leaves the session unknown, and so does a source build's `xai-grok-pager`. A loaded fork records forked lineage at `SessionStart` from `grok-fork`, so later resumes keep it without a heuristic at creation.

### Local session discovery

Grok declares `LocalSessionDiscovery::FullScan` (`crates/rimz/src/agents/adapters/grok/mod.rs::GROK_DESCRIPTOR`) and implements `SessionCapability::discover_local_sessions` via `crates/rimz/src/agents/adapters/grok/session.rs::discover`.

Discovery walks `$GROK_HOME/agent-host/sessions/` ordered newest-first by `meta.json` modification time (capping admitted active sessions at 512) behind a thread-local `IncrementalCatalog` and `StableValueCache` keyed by `(home, normalized workspaces)`. For each session directory, it skips subagent children marked by `$GROK_HOME/agent-host/grok-task-depths/<id>`, requires a valid `meta.json` whose `sessionId` matches the directory name (`crates/rimz/src/agents/adapters/grok/session.rs::read_meta`), matches `workspacePaths` lexically against the requested workspaces (ignoring sessions in other workspaces), rejects archived sessions (`isArchived: true`) as `Invalid` so they consume no `pending` catalog slots, and requires a validated regular root transcript under `$GROK_HOME/agent-host/projects/<slug>/agent-transcripts/<id>/<id>.jsonl` (`crates/rimz/src/agents/adapters/grok/paths.rs::transcript_for_session_under`, checking the matched workspace's slug before sibling slugs). Admitted sessions emit `LocalSessionProjection::IdentityOnly` with `created_at`, `fresh_binding_at: Some(created_at)`, and `last_activity` from `meta.json`'s `createdAtMs` and `updatedAtMs`.

Because Grok declares `LocalSessionDiscovery::FullScan`, `crates/rimz/src/agents/mod.rs::not_tracked_hooks` returns `None`, so an unbound Grok pane with missing or policy-blocked hooks shows no sidebar `hooks_missing` or `hooks_blocked` hint. `rimz doctor`, `rimz hooks install`, and launch/install preflight (`agents::preflight_hooks`) still report those blockers.

## Context and transcript

### Transcript resolution

Root transcripts live at `$GROK_HOME/agent-host/projects/<slug>/agent-transcripts/<session-id>/<session-id>.jsonl`. `crates/rimz/src/agents/adapters/grok/paths.rs::validate_transcript_under` requires a valid session id (`crates/rimz/src/agents/adapters/grok/paths.rs::valid_session_id` rejects empty, untrimmed, `/`, `\`, `\0`, `.`, and `..`), an absolute path with no `..` component, filename `<id>.jsonl`, parent `<id>`, and grandparent `agent-transcripts` (which excludes both `subagents/<child>/<child>.jsonl` and `subagents/<child>.jsonl` child transcripts). It then canonicalizes both the file and `projects_root`, verifies a regular file, and re-checks the 4-component relative path `<slug>/agent-transcripts/<id>/<id>.jsonl` under the canonical projects root.

`crates/rimz/src/agents/adapters/grok/paths.rs::resolve_transcript` tries the hook's `transcriptPath` (when present, since `SessionStart` `source: new`, a new session's first `UserPromptSubmit`, and child `UserPromptSubmit` omit it), then the previously recorded path, and calls `crates/rimz/src/agents/adapters/grok/paths.rs::transcript_for_session_under` over `projects_root` only when both miss, skipping any directory scan on steady-state hooks and refreshes. `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::transcript_files` enumerates every root transcript (`SpendingSource::tree(projects_root, "*/agent-transcripts/*/*.jsonl")` filtered by `crates/rimz/src/agents/adapters/grok/paths.rs::is_root_transcript_path`) for callers that need the full set. Every path resolver (`decode_hook`, `local_context_refresh`, `session_transcript`, `session_spend_transcripts`, `discover_local_sessions`, and `spending_sources`) reads `GROK_HOME` (else `$HOME/.grok`) from the caller-supplied `login_env` via `LaunchCapability::config_home`, never from the ambient process environment.

### Transcript parsing

`crates/rimz/src/agents/adapters/grok/transcript.rs::parse_messages` parses unified `agent-transcripts` JSONL lines (`role`: `"user"` or `"assistant"`, `message.content` as a string or content-block array), keeping only `type: "text"` blocks and ignoring `tool_use` blocks. For user messages, `strip_leading_timestamp` extracts a leading `<timestamp>...</timestamp>` tag into `TranscriptMessage.at` (`crates/rimz/src/agents/adapters/grok/transcript.rs::parse_user_timestamp` parses RFC 3339 / ISO-8601 first and then Grok 2.0.6's `Intl.DateTimeFormat` local date/time with `(UTC±offset)` or `(UTC)` / `(GMT...)`, normalizing NBSP/NNBSP and Unicode minus and requiring ASCII digits only in offset hours `0..=23` and minutes `0..=59`) and strips the tag before passing the remainder to `crates/rimz/src/agents/payload.rs::sanitize_user_prompt`, which unwraps `<user_query>`.

`crates/rimz/src/agents/adapters/grok/transcript.rs::parse_assistant_suffix` extracts visible assistant text from incremental lines. `crates/rimz/src/agents/adapters/grok/transcript.rs::last_assistant_message` reads the bounded tail (`read_transcript_tail`) first and falls back to the full file only when the tail contains no assistant text, remaining safe across `/rewind` in-place rewrites because it reads current file bytes.

Because Grok's `<timestamp>` tag carries minute resolution (`second = 0`), `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::session_turns` (`crates/rimz/src/agents/adapters/grok/spend.rs::session_turns`) overrides the shared timestamp-interval join for `rimz agents history`. It groups completed (`!usageIsIncomplete`), non-zero rows from `usage.json` into sequential root turns (folding `usage:` subagent child rows into their enclosing root turn), skips rewound turns whose `endedAt` precedes the next prompt's minute floor (`ended_secs < started_at.as_second()`), pairs each answered prompt (or closed-session prompt covered by remaining turns) with the next root turn in order, leaves inherited `grok-fork` turns zero-spend while advancing past them, and falls back to zero-spend transcript turns when `usage.json` is absent, unreadable, or marked as a subagent.

### Context refresh

Local context refresh (`crates/rimz/src/agents/adapters/grok/mod.rs::refresh_resolved_context`) resolves the optional transcript path and session directory (`crates/rimz/src/agents/adapters/grok/paths.rs::session_dir`), then gates on one composite stat (`crates/rimz/src/agents/adapters/grok/session.rs::combined_stat`) over the optional transcript plus six files under `agent-host/sessions/<id>/`: `meta.json`, `usage.json`, `grok-session-model`, `grok-session-effort`, `session.sqlite`, and `session.sqlite-wal`. Repeated calls over unchanged files return the same `TranscriptStat`, so `LocalContextRefreshCtx::changed_transcript` returns `None` without reading any session file or bumping `observed_at`. `GROK_DESCRIPTOR.capabilities.transcript_tail_context` stays `true` so turn-end `.jsonl` transcript growth wakes `transcript_watch` immediately to trigger `local_context_refresh`.

| Field | Source |
| --- | --- |
| Title (`session_preview`) | `meta.json` `title` (`crates/rimz/src/agents/adapters/grok/session.rs::read_meta`) |
| Model (`model_id`) | latest `primaryModelId` in `usage.json` (`crates/rimz/src/agents/adapters/grok/spend.rs::latest_model_id`), else `grok-session-model` (`crates/rimz/src/agents/adapters/grok/session.rs::read_model`), else `ctx.model_hint` |
| Reasoning effort (`effort`) | `grok-session-effort` line 2 (`crates/rimz/src/agents/adapters/grok/session.rs::read_effort_state`): `Set` when non-empty, `Clear` when the file exists with an empty line 2 (such as `grok-4.7`), `Keep` when missing or unreadable |
| Context window (`context_window_size`) | read-only `session.sqlite` `ItemTable` key `agentHost:turnModel`, parameter `id == "context"` (such as `"256k"` -> `256_000`) (`crates/rimz/src/agents/adapters/grok/session.rs::read_context_window`) |
| Session token totals (`session_usage`) | `crates/rimz/src/agents/adapters/grok/spend.rs::session_usage`: returns `None` for subagents, sums non-inherited completed non-zero `usage.turns` when `grok-fork` names a readable parent or `usage.session` is absent, and otherwise reads `usage.session`, subtracting `cachedReadTokens + cacheCreationTokens` from `inputTokens` and splitting `reasoningTokens` out of `outputTokens` |
| Live context fill (`current_context_tokens`, percentages) | unset (`None`): no disk file under `agent-host/sessions/` holds live context occupancy (`GROK_COVERAGE.context_usage` is `Unsupported`) |
| Live cost (`cost`) | `crates/rimz/src/agents/adapters/grok/spend.rs::cost_from_usage` over the already-read `usage.json` (excluding inherited fork turns and returning `None` for subagents) |

`read_context_window` opens `session.sqlite` strictly read-only via `file:<path>?mode=ro` (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI | SQLITE_OPEN_NO_MUTEX`) without `immutable=1` and sets `busy_timeout(Duration::ZERO)`, so live WAL frames are visible without contending with the daemon writer and a WAL recovery or checkpoint lock fails fast instead of stalling a root hook past Grok's 4-second timeout (`LocalTokenPatch::PreserveEstablished` keeps the prior window). It never reads `modelId` from `agentHost:turnModel` because child sessions can store an effort suffix there (such as `grok-4.7-medium`). Completed-turn `inputTokens` sums every model call in the turn, so it is not live context occupancy, and missing or malformed session files drop only their own enrichment.

## Account and balance

The probe reads `$GROK_AUTH_PATH`, else `${GROK_HOME:-~/.grok}/auth.json`, as metadata (`crates/rimz/src/agents/adapters/grok/account.rs::probe`). Those variables, the API-key variables, and `GROK_DISABLE_API_KEY_AUTH` all come from the login env, which is the env the launched Grok sees. Deserialization keeps only whether `key` and `refresh_token` exist, never their values. `crates/rimz/src/agents/adapters/grok/account.rs::inputs_stamp` hashes the resolved auth path and its `std::fs::metadata` (presence, file flag, byte length, and mtime) together with the presence of `XAI_API_KEY` and `GROK_CODE_XAI_API_KEY` and the enabled or disabled class of `GROK_DISABLE_API_KEY_AUTH`, reading no file contents and hashing no raw secrets.

The file maps record names to records. A record is usable when its `key` is nonempty, its `auth_mode` is usable, and it is unexpired (by `expires_at`, else 30 days after `create_time`) or carries a `refresh_token`:

| `auth_mode` | Usable | Local plan label | Metered |
| --- | --- | --- | --- |
| `oidc` | yes | none (tier comes from `grok usage --json`) | yes |
| `external` | yes | none (tier comes from `grok usage --json`) | yes |
| `api_key` | unless API-key login is disabled | API key | no |
| `web_login` (alias `grok`) | never | | |
| any other | never | | |

A usable `cursor::session` session record beats other session records, then other session records beat stored `api_key` records, with ties broken by newest `create_time` and then record name in sort order (`crates/rimz/src/agents/adapters/grok/account.rs::read_selected_record`). An unusable `cursor::session` record (such as expired without a refresh token) does not block the next candidate. The winner's account id is `user_id`, else `principal_id`, `team_id`, or `organization_id`, and its display label (`sub_provider`) is the team name, else the organization name, email, display name, principal type, or record name. Session logins leave `plan` unset so the tier comes only from `grok usage --json` through `merge_usage_plan`, and stamp a versioned SHA-256 `account_key` over the record name and account id (never a token) under kind-wide scope. Because `sub_provider` carries that display label on one kind-wide quota surface, `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::has_quota_surface` returns `true`.

With no usable record, a nonempty `XAI_API_KEY` or `GROK_CODE_XAI_API_KEY` reports an unmetered API-key login, and otherwise the probe reports logged out. A truthy `GROK_DISABLE_API_KEY_AUTH` disables API-key login entirely, as upstream does: stored `api_key` records stop counting and the environment key is ignored. Empty, `0`, `false`, `off`, and `no` (case-insensitive, trimmed) leave API-key login on, and every other value turns it off. An `auth.json` that cannot be read (other than missing) or parsed makes the account unavailable. Layered config authentication restrictions and team pins are not projected.

`crates/rimz/src/agents/adapters/grok/usage.rs::probe` reads account plan and quota through `grok usage --json` (`direct_account_usage: true`). Before spawning, it checks `crates/rimz/src/agents/credits.rs::oauth_usage_offline` (returning `Failed` with default identity when offline), then `crates/rimz/src/agents/adapters/grok/account.rs::select_session` (returning `NoCredentials` when logged out or API-key-only, and `Failed` when `auth.json` is unreadable or malformed, never spawning on `GROK_AUTH_PROVIDER_COMMAND` alone), and then `crates/rimz/src/agents/adapters/grok/paths.rs::locate_binary` (`login_env`'s `PATH`, else `crates/rimz/src/agents/locate.rs::locate_binary` when `PATH` is absent, then `<config_home>/bin/grok` and `$HOME/.grok/bin/grok`, the first that is a file, so a named account finds the install in the user's own Grok home). The subprocess strips ambient Grok auth variables before applying `login_env`, removes RimZ MCP launch variables (`ENV_SERVE`, `ENV_CWD`), closes stdin, and runs under a 10-second process-group deadline (`crates/rimz/src/proc/bounded.rs::run_bounded_output`). Exit 0 with `Usage limits are managed by your team.` settles as an empty `Found` snapshot. Otherwise exit 0 requires JSON `status: "ok"`, maps trimmed `plan` to `AccountUsageSnapshot.plan`, and maps `usedPercent` (through `clamp_pct`) plus `resetsAt` (RFC 3339, with `resetsAtMs` fallback) to one duration-less `WindowSource::Authoritative` window with named scope `quota` (`lim`), leaving `period`, `payAsYouGo`, and `partialFailure` unmapped in any shape. Non-zero exit whose stderr starts with `Error: Not signed in.` returns `NoCredentials`; any other non-zero exit, non-ok status, empty or invalid JSON, missing binary, or timeout returns `Failed` without storing command output. The probe stamps the same secret-free `account_key` and `auth.json` mtime `credentials_stamp` on `AccountUsageIdentity` so cached readings never cross accounts.

### Named accounts

Grok supports declared named accounts (`[accounts.grok.<name>]`, `crates/rimz/src/config/accounts.rs::AccountsConfig::named`), launching each named account with `GROK_HOME` pointed at its home (`crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::config_home_env_keys`).

Session history lives under `agent-host/` beside live daemon sockets and SQLite state, and the account-link reconciler links top-level names only, so `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::history_home_entries` stays empty. Because Grok has neither shared history directories nor mounted login files, `crates/rimz/src/agents/capabilities.rs::LaunchCapability::supports_shared_history` returns `false`, and `crates/rimz/src/config/accounts.rs::AccountHistory::effective_for` resolves every named Grok account to `AccountHistory::Standalone` regardless of its configured `history` field. Each named Grok account therefore keeps its own sessions, transcripts, spend pool, and per-account budget, and links only declared settings into the native home ([logins.md](./logins.md#the-link-set)).

- Shared (`crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::shared_home_entries`): files `config.toml`, `hooks-paths`, `trusted_folders.toml`, `keybindings.toml`, and `sandbox.toml`; directories `hooks/`, `skills/`, `commands/`, and `rules/`. RimZ installs `hooks/rimz.json` through the linked `hooks/` directory.
- Private (`crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::private_home_entries`): credentials (`auth.json`, `mcp_credentials.json`), daemon and session state (`agent-host`, `daemon`, `sessions`, `leader.sock`, `active_sessions.json`), policy files (`managed_config.toml`, `requirements.toml`, so a pin in one account never blocks another), and `worktrees.db` with explicit `worktrees.db-shm` and `worktrees.db-wal` entries (their `-` suffix does not match the reconciler's `.`-suffix rule). A link at any of these names is removed. Every other name in a Grok home (runtime, installer, cache, and log files) is unlisted, and an unlisted name never links for a standalone account.
- Ambient `GROK_AUTH_PATH`: `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::named_login_unset_env_keys` returns `["GROK_AUTH_PATH"]`. `crates/rimz/src/agents/login.rs::ProviderLogin::env` removes it for named logins before applying overrides, and `crates/rimz/src/harness/launch_plan.rs::compile` pins it `EnvPin::Unset` on named launches (protecting against shell-startup exports as well), so a named Grok account's `paths::auth_path`, `probe_account`, `account_inputs_stamp`, `probe_account_usage`, and launched `grok` process all resolve `<named_home>/auth.json` even when the ambient environment exports `GROK_AUTH_PATH`. Default logins keep honoring `GROK_AUTH_PATH`, and `XAI_API_KEY` and `GROK_CODE_XAI_API_KEY` remain shared fallbacks.

## Cost

`crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::spending_sources` declares `SpendingSource::tree(sessions_root, "*/usage.json")` under `$GROK_HOME/agent-host/sessions/`, `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::session_spend_transcripts` returns `$GROK_HOME/agent-host/sessions/<id>/usage.json` when that file exists (falling back to `session_transcript` otherwise) so `EffortParseMemo` stats `usage.json` directly, and `crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::transcript_files` overrides the default to scan `$GROK_HOME/agent-host/projects/*/agent-transcripts/*/*.jsonl` (filtered by `is_root_transcript_path`) so transcript lookups stay pointed at conversation files. `crates/rimz/src/agents/adapters/grok/spend.rs::parse` accepts either a `usage.json` path or a unified root transcript path (resolving the corresponding `agent-host/sessions/<id>/usage.json` for `session_cost_usd`, history, and supervised runs, while distinguishing a missing `usage.json` beside an existing transcript from an unreadable file). Because Grok rewrites `usage.json` whole on each turn, valid parses return `SpendUpdate::Replace` with an anchored `SpendCursor` (`anchor: Some(1)`) so `refresh_decision` supplies `resume` across same-size or shorter rewrites; a JSON decode failure (or an all-whitespace read while `resume.is_some()`) returns `SpendParse::stalled(resume)` to preserve previously cached entries across mid-rewrite or malformed reads, while a cold empty file (`resume.is_none()`) still returns an empty `SpendUpdate::Replace`.

Per-turn parsing (`crates/rimz/src/agents/adapters/grok/spend.rs::entries_for_turn`) skips turns with `usageIsIncomplete` set and all-zero turns (such as `/compact` rows). Turn timestamps come from `endedAt`, falling back to the file's `updatedAt` (else `0`). Each retained turn prices on one of two paths:

When `costIsPartial` is false and `costUsdTicks` is present and non-negative, native dollars win (`costUsdTicks / 10_000_000_000.0`). Per-model rows in `modelUsage` with trusted non-partial, non-negative ticks carry exact attribution, and any tokens or ticks left over form one residual row (`aggregate`). An untrusted model row, or model rows exceeding the turn aggregate, fall back to one aggregate row.

When `costUsdTicks` is absent, negative, or `costIsPartial` is true (while `usageIsIncomplete` is false, including Cursor-managed `grok-4.7` turns that omit native ticks), RimZ prices the turn through the shared `PriceBook`. Because `costIsPartial` flags partial native `costUsdTicks` rather than incomplete token counts, `estimated_entries` prices every `modelUsage` row through `PriceBook` whether `model_usage.cost_is_partial` is set or not: an empty `modelUsage` map falls back to `primaryModelId` over the whole turn totals, a single `modelUsage` entry prices the whole turn totals under that model, and multiple `modelUsage` entries that do not exceed the turn aggregate price each model and record leftover tokens in a zero-dollar residual row. Multi-model overflow (`attributed.exceeds(&whole)`) drops the turn. An unknown model keeps its tokens at zero dollars and enters the shared pricing refresh chase. `grok-4.5` is a long-context canary the price-source check requires (`crates/rimz/src/agents/pricing/source.rs::LONG_CONTEXT_CANARIES`), and the price book's boundary-prefix match resolves suffixed model selectors such as `grok-4.7-fast` to their base row.

In `usage.json`, `inputTokens` includes both `cachedReadTokens` and `cacheCreationTokens`, so `crates/rimz/src/agents/adapters/grok/spend.rs::token_split` subtracts both (`inputTokens.saturating_sub(cachedReadTokens).saturating_sub(cacheCreationTokens)`) for uncached input while keeping `cacheCreationTokens` and `cachedReadTokens` separate in `TokenSplit`, preventing cached tokens from being billed twice. `outputTokens` already includes `reasoningTokens` and is recorded once.

Two cases would count a turn twice, and spend guards both:

- Subagents: Grok folds child token usage into the parent's `usage.json` (under synthetic `turnId` `usage:<child-id>:...`) and writes `$GROK_HOME/agent-host/grok-task-depths/<child-id>`. `spend::parse`, `spend::cost_from_usage`, `spend::session_usage`, and `spend::session_turns` skip any session where `crates/rimz/src/agents/adapters/grok/session.rs::is_subagent` holds, with `spend::parse` returning an empty `SpendUpdate::Replace` to clear any stale cached entries.
- Forks: Forking copies the ancestor's `usage.json` and writes `$GROK_HOME/agent-host/sessions/<fork-id>/grok-fork` naming the parent session id. `crates/rimz/src/agents/adapters/grok/spend.rs::inherited_fork_turn_ids` reads `grok-fork` and excludes any `turnId` already present in the parent's `usage.json`, keeping single-session spend, live-card tokens (`session_usage`), and history turns clean of pre-fork work while the parent's `usage.json` remains on disk. In addition, when `turnId` is present and non-empty, `crates/rimz/src/agents/adapters/grok/spend.rs::entry` formats a session-free `dedup_key` (`grok:<turn_id>:<model>`, with `aggregate` for aggregate and residual rows) so `crates/rimz/src/agents/spending/aggregate.rs::SidechainDedup::insert` deduplicates fork copies across fleet spend whenever both files are present; when `turnId` is absent or blank, `entries_for_turn` scopes the fallback key to the session (`grok:<session_id>:turn-<turn_number>:<model>`) so unrelated sessions never collide.

`crates/rimz/src/agents/spending/cache.rs::SPENDING_CACHE_VERSION` (version 33) triggers a one-time cold reparse over finalized sessions for the `usage.json` schema and session-free fork dedup keys.

## Known gaps

`rimz coverage --wiring` prints the current wired, partial, and unsupported grid. These gaps have a reason worth recording:

- No live context fill reading. No disk file under `agent-host/sessions/` records live context occupancy (`current_context_tokens`), so `GROK_COVERAGE.context_usage` is `Unsupported` and Grok skips mid-turn smart-compaction reminders (`SoftCompactSkip::NoLiveContextReading`). Live fill exists only on Grok's `[ui.status_line]` stdin payload, which RimZ does not wire.
- Cost lands only at a completed turn. `usage.json` updates when a turn finishes, never mid-turn.
- The quota window has no duration. `period` (`null` on a Free login, `"weekly"` on a Premium one) is not mapped, so the `lim` row shows fill and reset without pace and stays out of 5h and 7d policy.
- Historical per-tool counts are unavailable. `PostToolUse` and `PostToolUseFailure` populate live `AgentState::tool_calls` (with Grok's snake_case wire tool names plus unmapped PascalCase names such as `GetDynamicTools`), while `usage.json` carries no historical per-tool breakdown (`GROK_COVERAGE.tool_stats` is `Partial`).
- Opt-in shared leader daemon misattribution. Default interactive TUIs run per-window daemons (`daemon-<pid>.sock`) whose hooks inherit that pane's environment and `grok` TUI ancestor, so the adapter keeps pane-owned `Agent` ingress (`daemon_hooked_sessions: false`). When a user opts into a shared leader (`--leader`, `GROK_SHARED_DAEMON=1`, `cli.use_leader`, or a remote `features.shared_daemon` rollout) and a second window joins it, hooks carry the leader starter's pane environment and ancestor chain and can be misattributed to the starter's pane.
- Folder trust, Plan launches, and additional 2.0.x launch flags (`--system-prompt-file`, `--permission-mode plan`, `--no-subagents`, `--disable-web-search`, `--disallowed-tools`, `--allow`, TUI `MessageKeys`, and MCP server handover) are unwired.
- No shared-server ownership. The adapter has no verified switch to suppress Grok's native language servers, so `LaunchCapability::configure_launch_args` keeps its no-op default, and configuring [shared servers](../lsp.md) leaves Grok's own servers running.
- Fork exclusion depends on the parent's `usage.json` remaining on disk. `crates/rimz/src/agents/adapters/grok/spend.rs::inherited_fork_turn_ids` excludes copied ancestor turns from single-session spend, live-card tokens, and history only while the parent's `usage.json` is readable; cross-file `SidechainDedup` deduplicates fleet spend whenever both files are present.
- Streaming reads across `/rewind`. `agents wait --stream` reads incremental transcript bytes through `crates/rimz/src/agents/transcript.rs::TranscriptCursor::messages`, which resets only when the file shrinks; a `/rewind` in-place rewrite that reaches or exceeds the prior byte offset is not detected by streaming reads (whole-file readers such as `last_assistant_message` and `parse_messages` read current file bytes).
- Background parking, background shells, remote control, and ACP structured answers have no native signal. Human answers stay in Grok's pane.
