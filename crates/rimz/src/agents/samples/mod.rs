//! Versioned upstream adapter sample corpus and test-only loader.
//!
//! Single home for the sample schema, provenance meanings, citation contract, and sanitization
//! rules. Samples live at `crates/rimz/tests/samples/<adapter>/<version>/<scenario>.json`, outside
//! the shipped crate package, and are read at runtime from `CARGO_MANIFEST_DIR`.
//! Replayed into `crates/rimz/src/agents/support_report/report.json` by
//! `cargo xtask support-report`.
//!
//! # Schema
//!
//! Each file is a JSON object (`deny_unknown_fields`):
//!
//! - `adapter`: canonical built-in kind from [`BUILTINS`] (no aliases or machine plugins), matching
//!   `<adapter>` in the path.
//! - `version`: exact tested upstream release as a `semver::Version` (no `v` prefix), matching
//!   `<version>` in the path.
//! - `scenario`: scenario slug matching `<scenario>.json`.
//! - `provenance`: `captured`, `source-derived`, or `synthetic`.
//! - `citation`: non-empty `docs/externals/agent-adapter/<kind>-reference.md` section plus the
//!   upstream tag, commit, URL, binary observation, or capture date grounding the payload (and what
//!   stays unverified at `version` for `synthetic` samples).
//! - `clock_epoch`: fixed UTC origin (RFC 3339). Inputs fire at `clock_epoch + offset_ms`.
//! - `workspace`: synthetic absolute workspace path used inside payloads (`cwd`, `workspacePaths`).
//! - `permission_mode` (optional [`PermissionMode`]): launch permission mode (`auto`,
//!   `auto-approve`, `ask`, `yolo`, `plan`) staged as capture metadata through the launch event
//!   constructor when present.
//! - `trim_stamp` (optional 16-character lowercase hex string): SHA-256 prefix over the canonical
//!   pretty-printed JSON of the sample without `trim_stamp`, written by `cargo xtask sample-trim`
//!   once delete-and-replay minimization reaches a fixed point. Every checked-in corpus sample
//!   carries a matching stamp verified in `cargo xtask gate` (`agents::support_report`).
//! - `steps`: ordered `input` (`offset_ms: u32`, `channel`) and `checkpoint` entries from a fresh
//!   agent, with at least one of each and non-decreasing `offset_ms`.
//!
//! Channels: `hook` (`event`, `payload`), `statusline` (`payload`), `mod` (`payload`),
//! `transcript` (`path`, `rows`), `session_file` (`path`, `rows`), `file` (`root` optional —
//! `provider_home` [default], `home`, or `workspace` — `path`, `content`), `sqlite` (`root`
//! optional: `provider_home` [default], `home`, or `workspace`; `path`; `tables`:
//! `{ <name>: { ddl, rows } }`), and `probe_response`
//! (`response`). `mod` carries one `rimz mod feed` envelope as the mod sends it and replays the
//! report's listed children only; the session's own readings (`ModReport::context`, the check-in)
//! are not replayed. `transcript` and `session_file` steps append JSONL `rows`
//! relative to the staged temporary provider home, creating the file when absent; `file` writes
//! one whole file relative to the chosen isolated temporary directory, replacing any earlier
//! content and stamping its modified time to the step's timestamp. `sqlite` builds a fresh SQLite
//! database at the same isolated destination with `PRAGMA foreign_keys = OFF`, removing any prior
//! database and its `-wal`/`-shm`/`-journal` sidecars, executing each table's `ddl` verbatim,
//! inserting `rows` in listed order, and stamping the resulting file's modified time to the step's
//! timestamp; `tables` may be empty (`{}`) to materialize an empty database file for presence and
//! mtime checks, while every listed table's `ddl` is still executed and validated. Each `sqlite`
//! row maps column names (including optional integer `rowid`) to SQLite values: strings to `TEXT`,
//! signed integers to `INTEGER`, finite floats to `REAL`, `null` to `NULL`, and JSON objects or
//! arrays to compact JSON `TEXT`; booleans and unsigned integers above `i64::MAX` are rejected, and
//! [`validate_sample`] builds each `sqlite` step in memory to reject shapes replay cannot
//! materialize. `file.content` is a UTF-8 JSON string (token-expanded). For an adapter that
//! declares no `config_home_env_keys` (such as OpenCode), replay sets `HOME` to the staged fake
//! home in its login environment, so provider state is staged under `root: "home"` (for OpenCode,
//! `.local/share/opencode/opencode.db`). `probe_response` stages a captured external probe answer
//! (`transport`: `subprocess` with bare `program`, `args`, `exit_code`, `stdout`, `stderr`, or
//! `http` with `url`, `status`, `body`) keyed by `(program, args)` or `url`, with later responses
//! superseding earlier ones. A staged response answers every matching request from its step onward,
//! so a read that fails after an earlier answer is staged as the failing response; a request with
//! no staged response fails as the transport does offline. Every root session lands on the one
//! synthetic pane, where a second session that starts fresh ends an earlier one holding no open
//! turn; a sample that needs both alive starts the second as a resume.
//! All JSON string keys and values across channels and checkpoint expectations, `file` content,
//! and `sqlite` row string cells and nested JSON keys and values expand
//! [`PROVIDER_HOME_TOKEN`] (`{{provider_home}}`), [`HOME_TOKEN`] (`{{home}}`), and
//! [`WORKSPACE_TOKEN`] (`{{workspace}}`) via [`resolve_sample_tokens`] and
//! [`resolve_sample_tokens_str`]. `{{workspace}}`
//! expands to the random staged workspace directory, which is not the literal `workspace` field:
//! a payload `cwd` compared against discovery, the synthetic pane, or spend scope must stay the
//! literal `workspace` path. Hook, statusline,
//! or mod provider-file fields (`transcript_path`, `transcriptPath`,
//! `agent_transcript_path`) start with [`PROVIDER_HOME_TOKEN`] (`{{provider_home}}`); literal
//! absolute paths without that prefix are rejected, and so is a suffix that is empty or leaves the
//! provider home. A `transcript_path` or `transcriptPath` must match a `transcript`,
//! `session_file`, `provider_home` `file`, or `provider_home` `sqlite` step in the same sample. An
//! `agent_transcript_path` may name a file no step stages, because a provider can name a child
//! transcript it never writes (Claude Code 2.1.345 does on `SubagentStop`). Pi
//! `transcript` and `session_file` session header rows write `parentSession` as
//! `{{provider_home}}/sessions/<file>` so row token expansion resolves it to the staged absolute
//! path `pi::account::parent_session` reads; [`validate_sample`] rejects any Pi row whose
//! top-level `parentSession` string is not under `{{provider_home}}/`, rejects Pi `file` and
//! `sqlite` steps at `root: "provider_home"` under `sessions/` (requiring `session_file` or
//! `transcript` so `parentSession` validation runs), and rejects literal absolute `parentSession`
//! paths on every adapter (adapters such as DeepSeek store a session id in `parentSession`).
//!
//! Checkpoints express expected displayed card outcomes at optional `offset_ms` (defaulting to
//! the preceding step's `offset_ms`, or `0`) via at least one optional assertion field:
//!
//! - `status` ([`AgentStatus`]): projected `AgentCard::status` on the synthetic pane (`tmux:%1`).
//! - `context_fill_pct` (`u8`, nonzero): full-window integer gauge
//!   `AgentCard::context_fill().display_percent()`, whatever the
//!   [`ContextMeterScale`](crate::config::ContextMeterScale) display setting.
//! - `card_present` (`bool`): whether the synthetic pane holds a projected `AgentCard`.
//! - `agent_row_count` (`usize`): count of agent rows across the projected `SidebarSnapshot`.
//! - `row_id` (`String`, non-empty and non-provisional): `SidebarRow::id` on the synthetic pane.
//! - `pane_id` (`String`, non-empty): bound `SidebarRow::pane.pane_id` (synthetic pane `tmux:%1`).
//! - `first_prompt` (`String`, non-empty): `AgentCard::first_prompt`.
//! - `prompt` (`String`, non-empty): `AgentCard::prompt`.
//! - `activity_description` (`String`, non-empty): `AgentCard::activity_description()`.
//! - `turn_error_label` (`String`, non-empty): `AgentCard::turn_error_label`.
//! - `phase` ([`TurnPhase`]): `AgentCard::phase`.
//! - `tool_calls` (`BTreeMap<String, u32>`): `AgentCard::tool_calls`.
//! - `tool_repeat` (`{ tool, count }`, non-empty tool and nonzero count): consecutive repeat
//!   tracker projected from `AgentCard::tool_repeat`.
//! - `current_tool` (`{ state: "absent" }` or `{ state: "present", name, target? }`, non-empty
//!   `name` and non-empty `target` when present): running tool projected from
//!   `AgentCard::current_tool()`.
//! - `permission_tool` (`{ state: "absent" }` or `{ state: "present", name, target? }`, non-empty
//!   `name` and non-empty `target` when present): permission tool projected from
//!   `AgentCard::permission_tool()`.
//! - `plan_body` (`{ state: "absent" }` or `{ state: "present", excerpt }`, non-empty bounded
//!   `excerpt` when present): plan excerpt projected from `AgentCard::plan_excerpt()`.
//! - `compacting` (`bool`): `AgentCard::compacting`.
//! - `compaction_count` (`u32`): `AgentCard::compaction_count`.
//! - `model` (`String`, non-empty): active card model (`AgentContext::model_id` falling back to
//!   `AgentCard::model`).
//! - `effort` (`String`, non-empty): active reasoning effort (`AgentContext::effort` falling back
//!   to `AgentCard::effort`).
//! - `thinking_enabled` (`bool`): `AgentContext::thinking_enabled`.
//! - `fast` (`bool`): `AgentCard::fast`.
//! - `permission_mode` ([`LivePermissionMode`](crate::agents::LivePermissionMode)):
//!   `AgentCard::live_permission_mode()`.
//! - `session_end_reason` ([`SessionEndReason`](crate::agents::SessionEndReason)):
//!   `AgentState::end_reason` of the latest ended root session on the synthetic pane.
//! - `predecessor_end_reason` ([`SessionEndReason`](crate::agents::SessionEndReason)):
//!   `AgentCard::predecessor_end_reason()` while `AgentCard::description` renders
//!   `CardDescription::PredecessorEnded`.
//! - `request_retry` ([`RequestRetry`](crate::agents::RequestRetry)): `AgentCard::request_retry()`
//!   while `AgentCard::description` renders `CardDescription::Retrying`.
//! - `last_activity_offset_ms` (`i64`): `SidebarRow::last_activity - clock_epoch` in milliseconds.
//! - `registered_at_offset_ms` (`i64`): `AgentCard::registered_at - clock_epoch` in milliseconds.
//! - `reported_context_window` (`{ size, capacity }`): adapter-reported window size from
//!   `AgentCard::context.tokens.context_window_size` paired with
//!   `SidebarRow::context_meter(Compaction).capacity` (never projected from descriptor fallback).
//! - `compaction_scale` (`{ compact_at, percent, precise_percent_bps?, window_percent,
//!   window_precise_percent_bps? }`): `SidebarRow::context_meter(Compaction)` paired with
//!   `SidebarRow::context_meter(Window)`, with basis-point precision (`percent * 100`, rounded).
//! - `post_compaction_estimate` (`{ compacted_unmeasured, total_tokens, estimated_percent_bps }`):
//!   `AgentCard::compacted_unmeasured`, `AgentCard::context_fill()` estimate tokens, and
//!   `SidebarRow::context_meter(Compaction).estimated_percent` in basis points.
//! - `latest_fresh_input_tokens` (`u64`): `AgentCard::call_split().fresh_input`.
//! - `latest_output_tokens` (`u64`): `AgentCard::call_split().output`.
//! - `latest_cache_read_tokens` (`u64`): `AgentCard::call_split().cache_read`.
//! - `latest_cache_write_tokens` (`u64`): `AgentCard::call_split().cache_write`.
//! - `session_usage` (`{ input_tokens?, output_tokens?, cache_creation_input_tokens?,
//!   cache_read_input_tokens?, thinking_tokens? }`): `AgentCard::context.tokens.session_usage`.
//! - `session_cache_hit_pct` (`u8`, `0..=100`):
//!   `AgentCard::context.tokens.session_usage.cache_hit_percent()`.
//! - `session_elapsed` (`{ total_duration_ms, total_api_duration_ms }`): session and API elapsed
//!   times from `AgentCard::context.cost`.
//! - `session_lines_changed` (`{ total_lines_added, total_lines_removed }`): cumulative diff line
//!   totals from `AgentCard::context.cost`.
//! - `cost_usd_micros` (`u64`): `AgentCard::cost_usd()` scaled to micro-dollars (`usd * 1e6`,
//!   rounded).
//! - `default_context_window` (`u64`): descriptor fallback `SidebarRow::context_window()`,
//!   projected only when neither the sidecar nor lifecycle state reported a window.
//! - `prompt_cache_clock` (`{ ceiling_secs, last_request_offset_ms? }`): prompt-cache expiry clock
//!   projected on `AgentCard::cache` via `project_cache_clocks`, with `last_request_at` expressed
//!   as `last_request_at - clock_epoch` in milliseconds. A display-only assumed clock
//!   (`CacheClock::assumed`) projects nothing.
//! - `account_id` (`String`, non-empty): active provider login identifier projected from the folded
//!   `ProviderRecord::account.account_id`.
//! - `account_plan` (`{ tier, name?, label }`, non-empty `tier` and `label`): subscription plan
//!   projected from `SidebarProviderPanel::plan` together with the adapter's formatted plan label.
//! - `account_metered` (`bool`): `SidebarProviderPanel::metered`, projected only when the folded
//!   login is signed in, the panel is decided and logged in, and `ProviderAccount::metered`
//!   explicitly matches.
//! - `account_login` (`{ status, panel_present, panel_logged_in }`): `ProviderStatus` from the
//!   folded `ProviderRecord` paired with whether a `SidebarProviderPanel` is present and its
//!   `logged_in` flag.
//! - `account_windows` (`[{ duration_mins?, scope?: { id, label }, used_percentage?,
//!   resets_at_offset_ms? }]`): non-lifted rate-limit windows projected from
//!   `SidebarProviderPanel::windows`, with reset instants expressed as `resets_at - clock_epoch` in
//!   milliseconds.
//! - `account_extra_credits` (`{ kind: "disabled" | "unlimited" | "known", used_usd_micros?,
//!   remaining_usd_micros?, limit_usd_micros? }`): provider-backed
//!   `SidebarProviderPanel::extra_credits` for metered logins, scaled to micro-dollars.
//! - `account_capacity` (`{ key, units, unit }`, non-empty `key` and `unit`): plan weekly allowance
//!   resolved through `resolve_plan_capacity` for the projected plan.
//! - `account_entitlement` (`"ok" | "lapsed"`): subscription entitlement projected from
//!   `SidebarProviderPanel::entitlement`.
//! - `account_key_ordinal` (`u32`, nonzero): 1-based first-seen ordinal across checkpoints in one
//!   replay when a panel is projected, read from `SidebarProviderPanel::account_key` (falling back
//!   to the folded record's `account_key` for non-delegated adapters whose hooks do not stamp
//!   session keys; never stores raw credential fingerprints).
//! - `history_effort` (`{ input, output, cache_write, cache_read, display_total, cost_usd_micros?,
//!   cache_write_usd_micros? }`): transcript effort fold behind `rimz agents show`
//!   (`slot_effort_breakdown_with_env` over the synthetic pane's session with the replay login env
//!   and pinned price book), with `cache_write_usd_micros` recording the priced share contributed
//!   by cache-write tokens.
//! - `history_transcript_path` (`String`, relative path under the staged provider home or fake
//!   home): existing transcript file on disk discovered through
//!   `SpendingCapability::session_transcript` with no prior path, projected relative to the
//!   temporary provider home first, else the staged fake home.
//! - `history_messages` (`[{ role, text }]`): readable `TranscriptMessage` turns returned by
//!   `TranscriptCapability::read_transcript_messages` on the session's recorded non-empty
//!   `AgentState::transcript_path` (absent when no transcript path was recorded, matching `rimz
//!   agents history`).
//! - `history_outside_rimz` (`bool`): true when the replay has no RimZ lifecycle records, no
//!   context records, and no agent row on the synthetic pane.
//! - `history_stats` (`{ sessions, input, output, cache_write, cache_read, cache_hit_pct?,
//!   usd_micros, cache_write_usd_micros?, tool_calls?, tools? }`):
//!   `SpendingWalkResult::spending.total.year` from `SpendingWalker::walk_local` over files
//!   discovered from `spending_sources` in UTC (`year` covers 364 UTC days so window contents never
//!   move with host timezone or UTC midnight), with `cache_write_usd_micros` recording the priced
//!   share contributed by cache-write tokens.
//! - `history_workspace_stats` (same shape as `history_stats`):
//!   `SpendingWalkResult::workspace.year` scoped to `sample.workspace`.
//! - `history_models` (`BTreeMap<String, { tokens, usd_micros, tokens_per_sec?, tool_calls?, tools?
//!   }>`): per-model `SpendingWalkResult::models` entries for the UTC `year` window (`tokens` is
//!   `SpendWindow::display_tokens()`, `usd_micros` is `usd * 1e6` rounded, `tokens_per_sec` is
//!   `SpendWindow::tokens_per_sec()`, `tool_calls`/`tools` are named tool counts on the model).
//! - `history_providers` (`BTreeMap<String, { sessions, tokens, usd_micros, tokens_per_sec?,
//!   tool_calls?, tools? }>`): per-provider `Spending::by_provider` entries for the UTC `year`
//!   window matching `rimz stats --json` `providers[]`.
//! - `history_fast_pricing` (`{ fast_entries, standard_entries, fast_usd_micros,
//!   fast_as_standard_usd_micros, standard_usd_micros }`): counted in-window entries partitioned by
//!   `CachedEntry::fast`, pairing fast entries' billed dollars with standard-speed pricing of the
//!   same entries re-walked through the adapter's spend parser with fast multipliers forced to
//!   `1.0x` (preserving 1-hour cache tiers and provider billing rules).
//! - `history_spend_dedup` (`{ raw_entries, counted_entries, raw_tokens, counted_tokens }`):
//!   in-window entries parsed across discovered spending files compared against the post-dedup
//!   entries counted by `SpendingWalker::walk_local`.
//! - `history_subagent_spend` (`{ stats_entries, stats_tokens, stats_usd_micros, effort_subagents,
//!   effort_tokens }`): counted in-window subagent transcript entries from `walk_local` paired with
//!   `SlotEffortBreakdown::subagents` from the effort fold.
//! - `open_ask` (`{ state: "absent" }` or `{ state: "present", kind, ordinal }`, `ordinal >= 1`):
//!   durable `AgentState::open_ask` presence, [`AskKind`], and 1-based replay ordinal on the
//!   checkpoint pane.
//! - `open_ask_event` (`"none"`, `"kept_unrelated_tool"`, `"kept_parked_turn_end"`, `"kept_other"`,
//!   `"retired_error_turn_end"`, `"retired_resume"`, `"retired_subagent_ask_answered"`, or
//!   `"retired_other"`): what the checkpointed agent's latest kept non-snapshot lifecycle input did
//!   to its own blocking `open_ask` (left a keyed ask in place on an unrelated tool completion or
//!   parked turn end, retired it via an errored turn end, a resumed `Registered` event, derived
//!   `SubagentAskAnswered`, or another clearing edge, or `none` when no blocking ask was kept or
//!   retired by that input).
//! - `retired_ask_ordinal` (`u32`, `>= 1`): replay ordinal of the blocking `open_ask` retired by
//!   the checkpointed agent's latest kept non-snapshot lifecycle input (present only when
//!   `open_ask_event` is a `retired_*` variant).
//! - `listed_asks` (`[{ owner?, ordinal, kind, delivery, detail?, context?, questions? }]`, `owner`
//!   optional `{ scope: "parent" }` [default] or `{ scope: "child", child_id }`, `ordinal >= 1`,
//!   `detail` optional, omitted when the adapter supplies none and non-empty when present,
//!   `context` optional non-empty preceding-assistant message from the RimZ transcript join,
//!   `questions` optional `[{ question, options?: [{ label, description? }], multi_select? }]`
//!   compared when asserted): actionable asks `rimz asks` lists for the checkpoint pane (parent
//!   plus its nested native children) from `AgentState::actionable_asks` (filtered by
//!   `AgentState::attention_ask` for blocking asks) resolved through
//!   [`read_open_ask_at`](crate::agents::open_ask::read_open_ask_at).
//! - `ask_detail_present` (`bool`): whether `AgentCard::ask_detail` is `Some`.
//! - `extra_questions` (`usize`): `AgentCard::extra_questions`.
//! - `queued_asks` (`[{ ordinal, detail }]`, `ordinal >= 1`, non-empty `detail`): async queued
//!   questions projected from `AgentCard::queued_asks`.
//! - `recorded_answers` (`[{ ask_ordinal, answers: [{ question?, chosen?, note? }] }]`,
//!   `ask_ordinal >= 1`): non-empty answers recorded in the RimZ transcript
//!   (`TranscriptKind::Answer`) for asks opened in this replay, bounded relative to the checkpoint
//!   clock.
//! - `permission_settled` (`bool`): whether the checkpointed agent's current open permission ask is
//!   answered by a matching `AgentContext::permission_settle` proof
//!   ([`AgentState::permission_settled`](crate::agents::state::AgentState::permission_settled)).
//! - `folder_trust` (`{ state: "absent" }`, `{ state: "decided" }`, `{ state: "restricted",
//!   answer_location }`, or `{ state: "undecided", answer_location }`): folder-trust inspection
//!   projected from `InstallationCapability::folder_trust` for the staged workspace (`absent` when
//!   the adapter has no reader or no trust file was staged; `answer_location` normalized back to
//!   `workspace`).
//! - `hook_trust` (`{ state: "absent" | "trusted" | "hooks_missing" | "hooks_disabled" }` or `{
//!   state: "hooks_untrusted", hooks, fix, choice? }`): hook-trust preflight projected from
//!   [`ProviderLogin::health`](crate::agents::ProviderLogin::health) for adapters with hook-trust
//!   consent (`absent` when the adapter has no hook-trust consent check).
//! - `sub_agents` (`[{ id, provider_native, name, description?, model?, effort?, tokens?, status,
//!   phase?, compacting?, compaction_count?, cost_micro_usd?, last_activity_offset_ms? }]`): nested
//!   children projected from `AgentCard::sub_agents` (`SidebarSubAgent`), with `tokens` as `{ kind:
//!   "window" | "total", count }` (`count > 0`), `cost_micro_usd` as integer micro-USD, and
//!   `last_activity_offset_ms` relative to `clock_epoch`. Core identity and lifecycle fields (`id`,
//!   `provider_native`, `name`, `status`, `phase`, `compacting`, `compaction_count`) compare exact;
//!   optional metadata fields compare when asserted.
//! - `subagent_heading` (`{ count, cost_micro_usd? }`): parent-card delegation heading summary
//!   projected from `AgentCard::sub_agents` (`count` = `sub_agents.len()`, `cost_micro_usd` =
//!   summed `SidebarSubAgent::cost_usd` through `sum_optional_cost` in integer micro-USD, exact
//!   comparison including `None` vs `Some`).
//! - `subagent_turn_dedup` (`{ raw_tokens, raw_usd_micros, raw_child_tokens, raw_child_usd_micros,
//!   stats_tokens, stats_usd_micros, stats_child_tokens, stats_child_usd_micros, effort_tokens,
//!   effort_usd_micros, effort_subagent_tokens?, effort_subagent_usd_micros? }`): within-chain
//!   deduplicated in-window baseline across the seat's `session_spend_transcripts` (total and
//!   companion child / sidechain subset) compared against cross-chain deduplicated
//!   `SpendingWalker::walk_local` (`rimz stats`, scoped to the same files) and
//!   `slot_effort_breakdown_with_env` (`rimz agents show` effort) totals.
//! - `child_tool_calls` (`BTreeMap<String, u32>`): named tool call totals summed across current
//!   provider-native children of the checkpoint pane's root agent (`AgentState::tool_calls`).
//! - `delegated_wait` (`{ state: "absent" }` or `{ state: "present", child_id, handle, detail? }`):
//!   `AgentCard::delegated_wait` on the parent card.
//! - `parent_left_parked` (`bool`): whether the checkpoint pane's parent agent's latest kept
//!   non-snapshot lifecycle event moved it out of `status: running, phase: parked` once its tracked
//!   running children, background shells, and background scripts had emptied, either on a
//!   `<task-notification>` `TurnStarted` or on a non-excluded leaving edge (never set by
//!   `Registered`, `Ended`, a human `TurnStarted`, `TurnInterrupted`, compaction, `AwaitingInput`,
//!   or while a child, shell, or script still runs).
//! - `background_shells` (`[{ label?, started_at_offset_ms }]`): running background commands
//!   projected from `AgentCard::background_shells`, with display label matching `waits.rs` and
//!   `started_at_offset_ms` relative to `clock_epoch`.
//! - `background_shell_removed_by_report` (`bool`): whether a `Finished` or authoritative
//!   `Snapshot` background-shell report removed an active background shell on the checkpoint pane's
//!   parent agent (cleared by a later shell start, non-report clear, or `Registered`/`Ended`).
//! - `shown_scripts` (`[{ label, started_at_offset_ms }]`): long-running scripts projected from
//!   `AgentCard::shown_scripts` evaluated at the checkpoint instant.
//! - `yielding_scripts` (`usize`): count of running scripts on `AgentState::background_scripts`
//!   past `BACKGROUND_SCRIPT_SHOWN_AFTER` that are currently held behind (yielding to) the card's
//!   open script ask.
//! - `interrupted_native_children` (`[String]`, non-empty child ids): sorted ids of provider-native
//!   children of the checkpoint pane's parent agent that were running and then stopped by an
//!   interrupt cause (an interrupted reconciliation, a child `TurnInterrupted` carrying an
//!   affirmative interrupt cause, a Grok child cancel stop carrying `user_interrupt`, a DeepSeek
//!   `subagent_end` carrying `stop_reason: "aborted"`, or a Pi `agent_settled` / `subagent_stopped`
//!   carrying `stop_reason: "aborted"`).
//! - `turn_interrupted` (`bool`): whether the checkpoint pane's current started turn was settled by
//!   `LifecycleSignal::TurnInterrupted` or `TurnSettleOutcome::Interrupted`; Grok counts only
//!   `reason: user_interrupt`. A later `Registered`, turn start, or non-interrupt event clears it.
//!
//! # Replay Pricing
//!
//! Sample replay seeds a fresh temporary SQLite price table from
//! `crates/rimz/tests/support-report/prices.json` (LiteLLM-shaped JSON) before replaying steps so
//! token-priced figures (`cost_usd_micros`, model window lookups, and transcript spend folds) stay
//! deterministic across checkouts and never depend on the build-embedded price snapshot or host
//! cache.
//!
//! A row exists in `prices.json` only when a corpus sample or a fixture replay test resolves it,
//! and its rates and limits match the downloaded price data for that model verbatim. A model the
//! downloaded price data does not carry stays unpriced and its dollar elements stay untested; a
//! new capture copies the row its model resolves to and never writes one by hand.
//!
//! A corpus sample asserts a field that only a dollar witness reads (`cost_usd_micros`,
//! `sub_agents[].cost_micro_usd`, `subagent_heading`, `subagent_turn_dedup`, or a `history_models`
//! row) only when its payload names the model the tokens are priced as. A figure priced on a
//! parser's fallback model proves no dollar element for that release.
//!
//! # Scenarios
//!
//! Valid scenario slugs, provider capture recipes, and expected native events live in the typed
//! [`SCENARIOS`] table (`crates/rimz/src/agents/samples/scenarios.rs`). Each scenario represents
//! one capture session rather than a single catalog element; which observation elements a scenario
//! checks is owned solely by [`crate::agents::support_catalog::OBSERVATION_ELEMENTS`] and rendered
//! on each element's `check` entry in `report.json`. Integrity tests enforce that every check
//! scenario and every checked-in corpus sample names a slug in [`SCENARIOS`], and every slug in
//! [`SCENARIOS`] is named by at least one catalog element.
//!
//! # Provenance
//!
//! Provenance describes the pre-trim capture evidence for a sample. Checked-in payloads are
//! minimized by `cargo xtask sample-trim`; writer-always fields survive only when replay or the
//! reader keep table requires them.
//!
//! - `captured`: derived from a sanitized dated capture at `version`.
//! - `source-derived`: constructed from an exact tagged upstream schema or source, a docs page
//!   pinned to `version`, or a binary observation of `version`, shaped as that release writes it
//!   before minimization.
//! - `synthetic`: lacks upstream evidence at `version` for the full shape (including shapes
//!   grounded only at another version or on an unversioned living docs page).
//!
//! # Sanitization
//!
//! Run `cargo xtask sample-trim [<adapter>[/<version>]]` to minimize sample payloads to what
//! replay needs and write each file's `trim_stamp`; never hand-trim payload fields. The replay
//! trace keeps every non-prose decoded adapter output, checkpoint projection, account identity,
//! and catalog witness intact, while a per-adapter keep table preserves reader ordering, type,
//! time, and join keys. Unasserted prose (assistant text, history text, and decoded tool input)
//! stays out of the trace so minimization can delete it. Strip credentials, emails, real prompts,
//! host home and scratch paths (`/home/`, `/Users/`, `C:\`, `/tmp/`), and real session ids,
//! replacing them with deterministic synthetic values while preserving cross-step joins, ordering,
//! and clock offsets.
//!
//! Every input channel carries UTF-8 text or structured JSON rather than raw binary bytes. One
//! corpus sanitization scan walks every string field of every input step (including `hook.event`,
//! `transcript.path`, `session_file.path`, `file` paths and content, `sqlite` paths, table names,
//! `ddl`, row keys, and nested JSON, and `probe_response` fields) plus the concatenation of every
//! all-string JSON array in structured payloads, transcript/session rows, and nested `sqlite` JSON
//! (JSON text inside `file.content` and `probe_response` strings is scanned as text rather than
//! parsed), rejecting:
//!
//! - any `@` outside a unified-diff hunk header (`@@ -a,b +c,d @@`);
//! - host or scratch paths (`/home/`, `/Users/`, `C:\`, `/tmp/`);
//! - credential token prefixes (`Bearer `, `ghp_`, token-start `sk-`);
//! - `ls -l` lines whose owner or group is not a sanitized placeholder (`user`, `root`).
//!
//! Replace every credential secret field (for example OpenCode `credential` rows' `access` and
//! `refresh` values) with a deterministic synthetic value, since the scan checks the listed
//! markers and cannot recognize arbitrary unprefixed secrets.
//!
//! `sqlite` steps:
//!
//! - A workspace path stored in a SQLite row (such as OpenCode `session_v2.directory`) uses the
//!   sample's literal `workspace` value (`/workspace/sample` across the corpus) when compared
//!   against spend scope or pane binding, and uses `{{provider_home}}`, `{{home}}`, or
//!   `{{workspace}}` when the adapter opens that staged path on disk.
//!
//! Pi session headers write `parentSession` as `{{provider_home}}/sessions/<file>` rather than a
//! host or scratch path (see `# Schema` above).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::fs;
use std::path::{Component, Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::context::AgentSessionUsage;
use crate::agents::definition::PermissionMode;
use crate::agents::lifecycle::{AskKind, TurnPhase};
use crate::agents::registry::BUILTINS;
use crate::agents::state::AgentStatus;
use crate::agents::transcript::TranscriptRole;
use crate::ids::AgentSessionId;

mod scenarios;

pub(crate) use scenarios::SCENARIOS;

/// Placeholder replaced with the staged temporary provider home directory during replay.
pub(crate) const PROVIDER_HOME_TOKEN: &str = "{{provider_home}}";
pub(crate) const HOME_TOKEN: &str = "{{home}}";
pub(crate) const WORKSPACE_TOKEN: &str = "{{workspace}}";
pub(crate) const TRIM_STAMP_LEN: usize = 16;

/// How a sample's native payloads were grounded at [`Sample::version`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Provenance {
    Captured,
    SourceDerived,
    Synthetic,
}

/// One replayable, version-grounded adapter scenario.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sample {
    pub adapter: String,
    pub version: String,
    pub scenario: String,
    pub provenance: Provenance,
    pub citation: String,
    pub clock_epoch: Timestamp,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_stamp: Option<String>,
    pub steps: Vec<Step>,
}

/// One loaded sample paired with its file path on disk.
#[derive(Debug)]
pub(crate) struct LoadedSample {
    pub path: PathBuf,
    pub sample: Sample,
}

/// An ordered entry in [`Sample::steps`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    Input(InputStep),
    Checkpoint(Box<Checkpoint>),
}

/// A native input delivered at `clock_epoch + offset_ms`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputStep {
    pub offset_ms: u32,
    pub channel: ChannelInput,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileRoot {
    #[default]
    ProviderHome,
    Home,
    Workspace,
}

impl FileRoot {
    fn is_default(&self) -> bool {
        *self == Self::ProviderHome
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SqliteTable {
    pub ddl: String,
    pub rows: Vec<BTreeMap<String, Value>>,
}

/// Transport channel and native payload for one [`InputStep`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ChannelInput {
    Hook {
        event: String,
        payload: Value,
    },
    Statusline {
        payload: Value,
    },
    Mod {
        payload: Value,
    },
    Transcript {
        path: String,
        rows: Vec<Value>,
    },
    SessionFile {
        path: String,
        rows: Vec<Value>,
    },
    File {
        #[serde(default, skip_serializing_if = "FileRoot::is_default")]
        root: FileRoot,
        path: String,
        content: String,
    },
    Sqlite {
        #[serde(default, skip_serializing_if = "FileRoot::is_default")]
        root: FileRoot,
        path: String,
        tables: BTreeMap<String, SqliteTable>,
    },
    ProbeResponse {
        response: CapturedProbe,
    },
}

/// Captured external probe response delivered through [`ChannelInput::ProbeResponse`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CapturedProbe {
    Subprocess {
        program: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        exit_code: i32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stdout: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stderr: String,
    },
    Http {
        url: String,
        status: u16,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        body: String,
    },
}

/// Expected projected subscription plan and formatted label asserted by a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountPlan {
    pub tier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub label: String,
}

/// Expected projected rate-limit window scope asserted by a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountWindowScope {
    pub id: String,
    pub label: String,
}

/// Expected projected rate-limit window asserted by a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<CheckpointAccountWindowScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percentage: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_offset_ms: Option<i64>,
}

/// Expected provider account login status mirrored from `ProviderStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointAccountStatus {
    LoggedIn,
    LoggedOut,
    Unavailable,
}

/// Expected provider login status and panel login flag paired at one checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountLogin {
    pub status: CheckpointAccountStatus,
    pub panel_present: bool,
    pub panel_logged_in: bool,
}

/// Expected provider-backed extra-credit state projected from
/// `SidebarProviderPanel::extra_credits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointAccountExtraCredits {
    Disabled,
    Unlimited,
    Known {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        used_usd_micros: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remaining_usd_micros: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_usd_micros: Option<u64>,
    },
}

/// Expected subscription entitlement state projected from `SidebarProviderPanel::entitlement`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointAccountEntitlement {
    Ok,
    Lapsed,
}

/// Expected prompt-cache countdown clock projected from `AgentCard::cache`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointPromptCacheClock {
    pub ceiling_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request_offset_ms: Option<i64>,
}

/// Expected resolved plan weekly allowance asserted by a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountCapacity {
    pub key: String,
    pub units: u32,
    pub unit: String,
}

/// Expected consecutive identical-tool repeat state asserted by a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointToolRepeat {
    pub tool: String,
    pub count: u32,
}

/// Expected adapter-reported context window size paired with meter capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointReportedContextWindow {
    pub size: u64,
    pub capacity: u64,
}

/// Expected compaction-scaled context meter reading paired with the full-window reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointCompactionScale {
    pub compact_at: u64,
    pub percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precise_percent_bps: Option<u16>,
    pub window_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_precise_percent_bps: Option<u16>,
}

/// Expected post-compaction estimate state before a post-compaction usage measurement arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointPostCompactionEstimate {
    pub compacted_unmeasured: bool,
    pub total_tokens: u64,
    pub estimated_percent_bps: u16,
}

/// Expected cumulative session token totals asserted by a checkpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSessionUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_tokens: Option<u64>,
}

impl CheckpointSessionUsage {
    /// Whether every token counter is absent or zero.
    pub(crate) fn is_zero(&self) -> bool {
        self.input_tokens.unwrap_or(0) == 0
            && self.output_tokens.unwrap_or(0) == 0
            && self.cache_creation_input_tokens.unwrap_or(0) == 0
            && self.cache_read_input_tokens.unwrap_or(0) == 0
            && self.thinking_tokens.unwrap_or(0) == 0
    }
}

impl From<&AgentSessionUsage> for CheckpointSessionUsage {
    fn from(usage: &AgentSessionUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            thinking_tokens: usage.thinking_tokens,
        }
    }
}

/// Expected cumulative session and API elapsed durations in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSessionElapsed {
    pub total_duration_ms: u64,
    pub total_api_duration_ms: u64,
}

/// Expected cumulative session lines added and removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSessionLinesChanged {
    pub total_lines_added: u64,
    pub total_lines_removed: u64,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Expected transcript effort fold behind `rimz agents show` (`SlotEffortBreakdown::total`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryEffort {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub display_total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_write_usd_micros: u64,
}

/// One expected readable transcript message from `TranscriptCapability::read_transcript_messages`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryMessage {
    pub role: TranscriptRole,
    pub text: String,
}

/// Expected historical spend window projected from `SpendingWalker::walk_local` in UTC (`year`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistorySpend {
    pub sessions: u32,
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<u8>,
    pub usd_micros: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_write_usd_micros: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u64>,
}

impl CheckpointHistorySpend {
    /// Total tokens across the window (`input`, which folds cache writes, plus `output` and
    /// `cache_read`, matching `SpendWindow::display_tokens`).
    pub(crate) fn display_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
    }

    /// Whether the window counted any nonzero tokens or dollars.
    pub(crate) fn has_spend(&self) -> bool {
        self.display_tokens() > 0 || self.usd_micros > 0
    }
}

/// Expected per-model historical spend entry projected from `SpendingWalkResult::models`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryModel {
    pub tokens: u64,
    pub usd_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u64>,
}

/// Expected per-provider historical spend entry projected from `Spending::by_provider`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryProvider {
    pub sessions: u32,
    pub tokens: u64,
    pub usd_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u64>,
}

/// Expected fast-tier vs standard-tier historical pricing split over counted walk entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryFastPricing {
    pub fast_entries: usize,
    pub standard_entries: usize,
    pub fast_usd_micros: u64,
    pub fast_as_standard_usd_micros: u64,
    pub standard_usd_micros: u64,
}

/// Expected raw parsed vs post-dedup counted spend entries across discovered spending files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistorySpendDedup {
    pub raw_entries: usize,
    pub counted_entries: usize,
    pub raw_tokens: u64,
    pub counted_tokens: u64,
}

/// Expected historical subagent spend counted by both `walk_local` and `slot_effort_breakdown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistorySubagentSpend {
    pub stats_entries: usize,
    pub stats_tokens: u64,
    pub stats_usd_micros: u64,
    pub effort_subagents: usize,
    pub effort_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointOpenAsk {
    Absent,
    Present { kind: AskKind, ordinal: u32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointOpenAskEvent {
    #[default]
    None,
    KeptUnrelatedTool,
    KeptParkedTurnEnd,
    KeptOther,
    RetiredErrorTurnEnd,
    RetiredResume,
    RetiredSubagentAskAnswered,
    RetiredOther,
}

impl CheckpointOpenAskEvent {
    pub(crate) const fn is_retired(self) -> bool {
        matches!(
            self,
            Self::RetiredErrorTurnEnd
                | Self::RetiredResume
                | Self::RetiredSubagentAskAnswered
                | Self::RetiredOther
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointAskDelivery {
    Blocking,
    Async,
    Raised,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAskOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAskQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<CheckpointAskOption>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointAskOwner {
    #[default]
    Parent,
    Child {
        child_id: String,
    },
}

impl CheckpointAskOwner {
    pub(crate) fn is_parent(&self) -> bool {
        matches!(self, Self::Parent)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointListedAsk {
    #[serde(default, skip_serializing_if = "CheckpointAskOwner::is_parent")]
    pub owner: CheckpointAskOwner,
    pub ordinal: u32,
    pub kind: AskKind,
    pub delivery: CheckpointAskDelivery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<CheckpointAskQuestion>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointQueuedAsk {
    pub ordinal: u32,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAskAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chosen: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointRecordedAnswer {
    pub ask_ordinal: u32,
    pub answers: Vec<CheckpointAskAnswer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointFolderTrust {
    Absent,
    Decided,
    Restricted { answer_location: String },
    Undecided { answer_location: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointHookTrust {
    Absent,
    Trusted,
    HooksMissing,
    HooksDisabled,
    HooksUntrusted {
        hooks: String,
        fix: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
    },
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn turn_phase_is_idle(phase: &TurnPhase) -> bool {
    *phase == TurnPhase::Idle
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    content = "count",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum CheckpointSubAgentTokens {
    Window(u64),
    Total(u64),
}

impl CheckpointSubAgentTokens {
    pub(crate) const fn count(self) -> u64 {
        match self {
            Self::Window(count) | Self::Total(count) => count,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSubAgent {
    pub id: String,
    pub provider_native: bool,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<CheckpointSubAgentTokens>,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<crate::agents::SubagentOutcome>,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_offset_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSubAgentHeading {
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSubagentTurnDedup {
    pub raw_tokens: u64,
    pub raw_usd_micros: u64,
    pub raw_child_tokens: u64,
    pub raw_child_usd_micros: u64,
    pub stats_tokens: u64,
    pub stats_usd_micros: u64,
    pub stats_child_tokens: u64,
    pub stats_child_usd_micros: u64,
    pub effort_tokens: u64,
    pub effort_usd_micros: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub effort_subagent_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub effort_subagent_usd_micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum CheckpointTool {
    Absent,
    Present {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
}

impl CheckpointTool {
    pub(super) fn from_tool(tool: Option<&crate::agent_activity::ToolUse>) -> Self {
        match tool {
            Some(tool) => Self::Present {
                name: tool.name.clone(),
                target: tool.target.clone(),
            },
            None => Self::Absent,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum CheckpointPlanBody {
    Absent,
    Present { excerpt: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointDelegatedWait {
    Absent,
    Present {
        child_id: String,
        handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointBackgroundShell {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub started_at_offset_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointShownScript {
    pub label: String,
    pub started_at_offset_ms: i64,
}

/// Expected projected card outcome after applying all preceding inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Checkpoint {
    /// Optional replay clock offset for evaluating time-windowed checks; defaults to the
    /// preceding step's `offset_ms` (or `0`). Not itself an assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AgentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_fill_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_row_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<TurnPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<BTreeMap<String, u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_repeat: Option<CheckpointToolRepeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) current_tool: Option<CheckpointTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) permission_tool: Option<CheckpointTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) plan_body: Option<CheckpointPlanBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::agents::LivePermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_end_reason: Option<crate::agents::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_end_reason: Option<crate::agents::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_retry: Option<crate::agents::RequestRetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_offset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at_offset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_context_window: Option<CheckpointReportedContextWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_scale: Option<CheckpointCompactionScale>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_compaction_estimate: Option<CheckpointPostCompactionEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_fresh_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_usage: Option<CheckpointSessionUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cache_hit_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_elapsed: Option<CheckpointSessionElapsed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_lines_changed: Option<CheckpointSessionLinesChanged>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_clock: Option<CheckpointPromptCacheClock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_plan: Option<CheckpointAccountPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_metered: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_login: Option<CheckpointAccountLogin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_windows: Option<Vec<CheckpointAccountWindow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_extra_credits: Option<CheckpointAccountExtraCredits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_capacity: Option<CheckpointAccountCapacity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_entitlement: Option<CheckpointAccountEntitlement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_effort: Option<CheckpointHistoryEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_messages: Option<Vec<CheckpointHistoryMessage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_outside_rimz: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_stats: Option<CheckpointHistorySpend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_workspace_stats: Option<CheckpointHistorySpend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_models: Option<BTreeMap<String, CheckpointHistoryModel>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_providers: Option<BTreeMap<String, CheckpointHistoryProvider>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_fast_pricing: Option<CheckpointHistoryFastPricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_spend_dedup: Option<CheckpointHistorySpendDedup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_subagent_spend: Option<CheckpointHistorySubagentSpend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_ask: Option<CheckpointOpenAsk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_ask_event: Option<CheckpointOpenAskEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_ask_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed_asks: Option<Vec<CheckpointListedAsk>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_detail_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_questions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_asks: Option<Vec<CheckpointQueuedAsk>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_answers: Option<Vec<CheckpointRecordedAnswer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_settled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_trust: Option<CheckpointFolderTrust>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_trust: Option<CheckpointHookTrust>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_agents: Option<Vec<CheckpointSubAgent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_heading: Option<CheckpointSubAgentHeading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_turn_dedup: Option<CheckpointSubagentTurnDedup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_tool_calls: Option<BTreeMap<String, u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_wait: Option<CheckpointDelegatedWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_left_parked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_shells: Option<Vec<CheckpointBackgroundShell>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_shell_removed_by_report: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_scripts: Option<Vec<CheckpointShownScript>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yielding_scripts: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_native_children: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_interrupted: Option<bool>,
}

impl Checkpoint {
    /// Whether this checkpoint asserts at least one projected field (ignoring `offset_ms`).
    pub(crate) fn has_assertion(&self) -> bool {
        *self
            != Self {
                offset_ms: self.offset_ms,
                ..Self::default()
            }
    }

    /// Whether this checkpoint asserts any account-panel or account-report field.
    pub(crate) fn has_account_assertion(&self) -> bool {
        self.account_id.is_some()
            || self.account_plan.is_some()
            || self.account_metered.is_some()
            || self.account_login.is_some()
            || self.account_windows.is_some()
            || self.account_extra_credits.is_some()
            || self.account_capacity.is_some()
            || self.account_entitlement.is_some()
            || self.account_key_ordinal.is_some()
    }

    /// Whether this checkpoint asserts the projected prompt-cache countdown clock.
    pub(crate) fn has_cache_clock_assertion(&self) -> bool {
        self.prompt_cache_clock.is_some()
    }

    /// Whether this checkpoint asserts any historical spend, effort, or transcript field.
    pub(crate) fn has_history_assertion(&self) -> bool {
        self.history_effort.is_some()
            || self.history_transcript_path.is_some()
            || self.history_messages.is_some()
            || self.has_history_walk_assertion()
    }

    /// Whether this checkpoint asserts a field requiring `SpendingWalker::walk_local` over
    /// `spending_sources`.
    pub(crate) fn has_history_walk_assertion(&self) -> bool {
        self.history_outside_rimz.is_some()
            || self.history_stats.is_some()
            || self.history_workspace_stats.is_some()
            || self.history_models.is_some()
            || self.history_providers.is_some()
            || self.history_fast_pricing.is_some()
            || self.history_spend_dedup.is_some()
            || self.history_subagent_spend.is_some()
            || self.subagent_turn_dedup.is_some()
    }
}

/// Failure loading or validating a scenario sample.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SampleErr {
    #[error("invalid sample: {0}")]
    Invalid(String),
    #[error("{path}: {reason}")]
    File { path: PathBuf, reason: String },
}

impl Sample {
    /// Timestamp of an input step relative to [`Self::clock_epoch`].
    pub(crate) fn step_timestamp(&self, offset_ms: u32) -> Timestamp {
        self.clock_epoch + SignedDuration::from_millis(i64::from(offset_ms))
    }

    /// Payload of the statusline input step at `offset_ms`, or `None` when no statusline push
    /// fires there.
    #[cfg(test)]
    pub(crate) fn statusline_at(&self, offset_ms: u32) -> Option<&Value> {
        self.steps.iter().find_map(|step| match step {
            Step::Input(InputStep {
                offset_ms: at,
                channel: ChannelInput::Statusline { payload },
            }) if *at == offset_ms => Some(payload),
            _ => None,
        })
    }
}

/// Root directory holding the checked-in sample corpus.
pub(crate) fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples")
}

/// Path to the pinned LiteLLM-shaped price book seeded into every sample replay.
pub(crate) fn replay_prices_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support-report/prices.json")
}

pub(super) fn newest_by_semver<T>(
    items: impl IntoIterator<Item = T>,
    mut version_of: impl FnMut(&T) -> &str,
) -> Option<T> {
    items.into_iter().max_by_key(|item| {
        // `validate_sample` admits only semver versions, so the parse cannot fail.
        semver::Version::parse(version_of(item)).expect("sample versions are semver")
    })
}

/// Parse and validate one sample JSON document.
pub(crate) fn parse_sample(raw: &str) -> Result<Sample, SampleErr> {
    let sample: Sample =
        serde_json::from_str(raw).map_err(|err| SampleErr::Invalid(err.to_string()))?;
    validate_sample(&sample)?;
    Ok(sample)
}

/// Read, parse, and validate one sample JSON file, reporting `path` on failure.
pub(crate) fn load_sample(path: &Path) -> Result<Sample, SampleErr> {
    let raw = fs::read_to_string(path).map_err(|err| file_err(path, err))?;
    parse_sample(&raw).map_err(|err| file_err(path, err))
}

/// Load every sample in the checked-in corpus, failing with the file path on an invalid entry.
pub(crate) fn corpus() -> Result<Vec<LoadedSample>, SampleErr> {
    corpus_from(&corpus_dir())
}

/// Load every sample under `root` laid out as `<adapter>/<version>/<scenario>.json`.
pub(crate) fn corpus_from(root: &Path) -> Result<Vec<LoadedSample>, SampleErr> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    load_checked_files(root, files)
}

pub(crate) fn corpus_adapter_from(
    root: &Path,
    adapter: &str,
) -> Result<Vec<LoadedSample>, SampleErr> {
    let adapter_dir = root.join(adapter);
    match fs::metadata(&adapter_dir) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(file_err(&adapter_dir, err)),
    }
    let mut files = Vec::new();
    collect_files(&adapter_dir, &mut files)?;
    load_checked_files(root, files)
}

fn load_checked_files(
    root: &Path,
    mut files: Vec<PathBuf>,
) -> Result<Vec<LoadedSample>, SampleErr> {
    files.sort();

    let mut loaded = Vec::with_capacity(files.len());
    for path in files {
        let (dir_adapter, dir_version, file_scenario) = expected_key(root, &path)?;
        let sample = load_sample(&path)?;
        if (
            sample.adapter.as_str(),
            sample.version.as_str(),
            sample.scenario.as_str(),
        ) != (
            dir_adapter.as_str(),
            dir_version.as_str(),
            file_scenario.as_str(),
        ) {
            return Err(file_err(
                &path,
                format!(
                    "metadata ({}/{}/{}) does not match path ({dir_adapter}/{dir_version}/{file_scenario})",
                    sample.adapter, sample.version, sample.scenario
                ),
            ));
        }
        loaded.push(LoadedSample { path, sample });
    }
    Ok(loaded)
}

pub(crate) fn resolve_sample_tokens_str(
    text: &str,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> String {
    let pairs = sample_token_roots(provider_home, fake_home, workspace);
    replace_sample_tokens_str(text, &pairs)
}

fn sample_token_roots(
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> [(String, &'static str); 3] {
    let clean = |path: &Path| path.to_string_lossy().trim_end_matches('/').to_owned();
    [
        (clean(provider_home), PROVIDER_HOME_TOKEN),
        (clean(fake_home), HOME_TOKEN),
        (clean(workspace), WORKSPACE_TOKEN),
    ]
}

fn restore_token_pairs(
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Vec<(String, &'static str)> {
    let mut pairs = Vec::new();
    for (path, token) in [
        (provider_home, PROVIDER_HOME_TOKEN),
        (fake_home, HOME_TOKEN),
        (workspace, WORKSPACE_TOKEN),
    ] {
        let raw = path.to_string_lossy().trim_end_matches('/').to_owned();
        if !raw.is_empty() {
            pairs.push((raw.clone(), token));
        }
        if let Ok(canon) = fs::canonicalize(path) {
            let canon = canon.to_string_lossy().trim_end_matches('/').to_owned();
            if !canon.is_empty() && canon != raw {
                pairs.push((canon, token));
            }
        }
    }
    pairs.sort_by_key(|(root, _)| std::cmp::Reverse(root.len()));
    pairs
}

fn replace_sample_tokens_str(text: &str, pairs: &[(String, &'static str)]) -> String {
    if !pairs.iter().any(|(_, token)| text.contains(token)) {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    for (root, token) in pairs {
        out = out.replace(token, root);
    }
    out
}

fn restore_sample_tokens_str(text: &str, pairs: &[(String, &'static str)]) -> String {
    if !pairs.iter().any(|(root, _)| text.contains(root.as_str())) {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    for (root, token) in pairs {
        out = out.replace(root.as_str(), token);
    }
    out
}

pub(crate) fn resolve_sample_tokens(
    value: &Value,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Value {
    let pairs = sample_token_roots(provider_home, fake_home, workspace);
    map_json_strings(value, &|text| replace_sample_tokens_str(text, &pairs))
}

pub(crate) fn restore_sample_tokens(
    value: &Value,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Value {
    let pairs = restore_token_pairs(provider_home, fake_home, workspace);
    map_json_strings(value, &|text| restore_sample_tokens_str(text, &pairs))
}

fn map_json_strings(value: &Value, transform: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(transform(text)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| map_json_strings(item, transform))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (transform(k), map_json_strings(v, transform)))
                .collect(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

fn path_is_under_dir(rel: &Path, dir: &str) -> bool {
    let mut normal = rel.components().filter_map(|component| match component {
        Component::Normal(part) => Some(part),
        _ => None,
    });
    normal.next() == Some(std::ffi::OsStr::new(dir)) && normal.next().is_some()
}

pub(in crate::agents) fn populate_sqlite_connection(
    conn: &rusqlite::Connection,
    tables: &BTreeMap<String, SqliteTable>,
    roots: Option<(&Path, &Path, &Path)>,
) -> Result<(), String> {
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .map_err(|err| format!("disabling sqlite foreign keys: {err}"))?;
    let tx = conn
        .unchecked_transaction()
        .map_err(|err| format!("starting sqlite build transaction: {err}"))?;
    for (table_name, table) in tables {
        if table_name.trim().is_empty() || table_name.contains('\0') {
            return Err(format!("invalid sqlite table name `{table_name}`"));
        }
        if table.ddl.trim().is_empty() || table.ddl.contains('\0') {
            return Err(format!("sqlite table `{table_name}` ddl must not be empty"));
        }
        let existed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table_name.as_str()],
                |row| row.get(0),
            )
            .map_err(|err| format!("checking sqlite table `{table_name}`: {err}"))?;
        if existed {
            return Err(format!(
                "sqlite table `{table_name}` already exists before its ddl"
            ));
        }
        tx.execute(&table.ddl, [])
            .map_err(|err| format!("executing sqlite ddl for table `{table_name}`: {err}"))?;
        let created: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table_name.as_str()],
                |row| row.get(0),
            )
            .map_err(|err| format!("verifying sqlite table `{table_name}`: {err}"))?;
        if !created {
            return Err(format!(
                "sqlite ddl for `{table_name}` did not create table `{table_name}`"
            ));
        }
        let quoted_table = quote_sqlite_ident(table_name);
        for (row_index, row) in table.rows.iter().enumerate() {
            if row.is_empty() {
                let sql = format!("INSERT INTO {quoted_table} DEFAULT VALUES");
                tx.execute(&sql, []).map_err(|err| {
                    format!(
                        "inserting empty row {row_index} into sqlite table `{table_name}`: {err}"
                    )
                })?;
                continue;
            }
            let mut columns = Vec::with_capacity(row.len());
            let mut values = Vec::with_capacity(row.len());
            for (col, val) in row {
                if col.trim().is_empty() || col.contains('\0') {
                    return Err(format!(
                        "sqlite table `{table_name}` row {row_index}: invalid column name `{col}`"
                    ));
                }
                let sql_val = json_value_to_sql(val, roots).map_err(|reason| {
                    format!("sqlite table `{table_name}` row {row_index} column `{col}`: {reason}")
                })?;
                if col.eq_ignore_ascii_case("rowid")
                    && !matches!(sql_val, rusqlite::types::Value::Integer(_))
                {
                    return Err(format!(
                        "sqlite table `{table_name}` row {row_index}: `rowid` must be a signed 64-bit integer"
                    ));
                }
                columns.push(quote_sqlite_ident(col));
                values.push(sql_val);
            }
            let placeholders = (1..=columns.len())
                .map(|idx| format!("?{idx}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "INSERT INTO {quoted_table} ({}) VALUES ({placeholders})",
                columns.join(", ")
            );
            let mut stmt = tx.prepare_cached(&sql).map_err(|err| {
                format!("preparing insert for sqlite table `{table_name}` row {row_index}: {err}")
            })?;
            stmt.execute(rusqlite::params_from_iter(values.iter()))
                .map_err(|err| {
                    format!("inserting row {row_index} into sqlite table `{table_name}`: {err}")
                })?;
        }
    }
    tx.commit()
        .map_err(|err| format!("committing sqlite build transaction: {err}"))
}

fn quote_sqlite_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn json_value_to_sql(
    value: &Value,
    roots: Option<(&Path, &Path, &Path)>,
) -> Result<rusqlite::types::Value, String> {
    match value {
        Value::Null => Ok(rusqlite::types::Value::Null),
        Value::Bool(flag) => Err(format!(
            "boolean value `{flag}` is not supported in sqlite rows; use integer `0` or `1`"
        )),
        Value::Number(num) => {
            if let Some(int) = num.as_i64() {
                Ok(rusqlite::types::Value::Integer(int))
            } else if let Some(uint) = num.as_u64() {
                Err(format!(
                    "unsigned integer `{uint}` exceeds SQLite signed 64-bit integer range"
                ))
            } else if let Some(float) = num.as_f64().filter(|value| value.is_finite()) {
                Ok(rusqlite::types::Value::Real(float))
            } else {
                Err(format!("unsupported numeric value `{num}` in sqlite row"))
            }
        }
        Value::String(text) => {
            let resolved = match roots {
                Some((provider_home, fake_home, workspace)) => {
                    resolve_sample_tokens_str(text, provider_home, fake_home, workspace)
                }
                None => text.clone(),
            };
            Ok(rusqlite::types::Value::Text(resolved))
        }
        Value::Array(_) | Value::Object(_) => {
            let compact = match roots {
                Some((provider_home, fake_home, workspace)) => {
                    let resolved =
                        resolve_sample_tokens(value, provider_home, fake_home, workspace);
                    serde_json::to_string(&resolved)
                }
                None => serde_json::to_string(value),
            }
            .map_err(|err| format!("serializing nested JSON sqlite cell: {err}"))?;
            Ok(rusqlite::types::Value::Text(compact))
        }
    }
}

pub(crate) fn validate_relative_provider_path(relative_path: &str) -> Result<&Path, String> {
    let rel = Path::new(relative_path);
    let mut has_normal = false;
    if relative_path.trim().is_empty()
        || rel.is_absolute()
        || rel.components().any(|component| match component {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => true,
            Component::Normal(_) => {
                has_normal = true;
                false
            }
            Component::CurDir => false,
        })
        || !has_normal
    {
        return Err(format!(
            "staged file path `{relative_path}` must stay relative to provider home"
        ));
    }
    Ok(rel)
}

/// Payload fields that adapter decoders read as provider-owned file paths.
const PROVIDER_FILE_PATH_FIELDS: [&str; 3] =
    ["transcript_path", "transcriptPath", MAY_NAME_UNSTAGED_FILE];

const MAY_NAME_UNSTAGED_FILE: &str = "agent_transcript_path";

pub(super) fn validate_sample(sample: &Sample) -> Result<(), SampleErr> {
    for (field, value) in [
        ("adapter", sample.adapter.as_str()),
        ("version", sample.version.as_str()),
        ("scenario", sample.scenario.as_str()),
        ("citation", sample.citation.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(SampleErr::Invalid(format!("`{field}` must not be empty")));
        }
    }
    if semver::Version::parse(&sample.version).is_err() {
        return Err(SampleErr::Invalid(format!(
            "`version` must be a semver release such as `1.5.14`, got `{}`",
            sample.version
        )));
    }
    if !Path::new(&sample.workspace).is_absolute() {
        return Err(SampleErr::Invalid(format!(
            "`workspace` must be an absolute path, got `{}`",
            sample.workspace
        )));
    }
    if !BUILTINS.iter().any(|def| def.spec().kind == sample.adapter) {
        return Err(SampleErr::Invalid(format!(
            "unknown built-in adapter kind `{}`",
            sample.adapter
        )));
    }
    if let Some(stamp) = &sample.trim_stamp
        && (stamp.len() != TRIM_STAMP_LEN
            || !stamp
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
    {
        return Err(SampleErr::Invalid(format!(
            "trim_stamp must be {TRIM_STAMP_LEN} lowercase hex characters, got `{stamp}`"
        )));
    }

    let mut materialized = BTreeSet::new();
    let mut referenced = Vec::new();
    let mut prev_offset: Option<u32> = None;
    let mut has_input = false;
    let mut has_checkpoint = false;

    for (index, step) in sample.steps.iter().enumerate() {
        match step {
            Step::Input(input) => {
                has_input = true;
                if let Some(prev) = prev_offset
                    && input.offset_ms < prev
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: offset_ms ({}) must be >= previous ({prev})",
                        input.offset_ms
                    )));
                }
                prev_offset = Some(input.offset_ms);
                match &input.channel {
                    ChannelInput::Hook { payload, .. }
                    | ChannelInput::Statusline { payload }
                    | ChannelInput::Mod { payload } => {
                        for field in PROVIDER_FILE_PATH_FIELDS {
                            let Some(raw) = payload.get(field).and_then(Value::as_str) else {
                                continue;
                            };
                            if let Some(rest) = raw.strip_prefix(PROVIDER_HOME_TOKEN) {
                                let rel = rest.strip_prefix('/').ok_or_else(|| {
                                    SampleErr::Invalid(format!(
                                        "step {index}: `{field}` placeholder must be followed by `/`"
                                    ))
                                })?;
                                validate_relative_provider_path(rel).map_err(|reason| {
                                    SampleErr::Invalid(format!("step {index}: `{field}` {reason}"))
                                })?;
                                if field != MAY_NAME_UNSTAGED_FILE {
                                    referenced.push((index, field, rel));
                                }
                            } else if Path::new(raw.trim()).is_absolute() {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: `{field}` must use `{PROVIDER_HOME_TOKEN}/` instead of an absolute path"
                                )));
                            }
                        }
                    }
                    ChannelInput::Transcript { path, rows }
                    | ChannelInput::SessionFile { path, rows } => {
                        validate_relative_provider_path(path).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                        for (row_index, row) in rows.iter().enumerate() {
                            let Some(raw) = row.get("parentSession").and_then(Value::as_str) else {
                                continue;
                            };
                            if let Some(rest) = raw.strip_prefix(PROVIDER_HOME_TOKEN) {
                                let rel = rest.strip_prefix('/').ok_or_else(|| {
                                    SampleErr::Invalid(format!(
                                        "step {index}: row {row_index}: `parentSession` placeholder must be followed by `/`"
                                    ))
                                })?;
                                validate_relative_provider_path(rel).map_err(|reason| {
                                    SampleErr::Invalid(format!(
                                        "step {index}: row {row_index}: `parentSession` {reason}"
                                    ))
                                })?;
                            } else if sample.adapter == "pi" {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: row {row_index}: `parentSession` must be under `{PROVIDER_HOME_TOKEN}/`, got `{raw}`"
                                )));
                            } else if Path::new(raw.trim()).is_absolute() {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: row {row_index}: `parentSession` must use `{PROVIDER_HOME_TOKEN}/` instead of an absolute path"
                                )));
                            }
                        }
                        materialized.insert(path.as_str());
                    }
                    ChannelInput::File { root, path, .. } => {
                        let rel = validate_relative_provider_path(path).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                        if *root == FileRoot::ProviderHome {
                            if sample.adapter == "pi" && path_is_under_dir(rel, "sessions") {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: Pi `file` step `{path}` under `sessions/` is rejected; use `session_file` or `transcript` so `parentSession` validation runs"
                                )));
                            }
                            materialized.insert(path.as_str());
                        }
                    }
                    ChannelInput::Sqlite { root, path, tables } => {
                        let rel = validate_relative_provider_path(path).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                        if *root == FileRoot::ProviderHome {
                            if sample.adapter == "pi" && path_is_under_dir(rel, "sessions") {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: Pi `sqlite` step `{path}` under `sessions/` is rejected; use `session_file` or `transcript` so `parentSession` validation runs"
                                )));
                            }
                            materialized.insert(path.as_str());
                        }
                        let conn = rusqlite::Connection::open_in_memory().map_err(|err| {
                            SampleErr::Invalid(format!(
                                "step {index}: opening in-memory sqlite validator: {err}"
                            ))
                        })?;
                        populate_sqlite_connection(&conn, tables, None).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                    }
                    ChannelInput::ProbeResponse { response } => match response {
                        CapturedProbe::Subprocess {
                            program, exit_code, ..
                        } => {
                            if program.trim().is_empty() {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `program` must not be empty"
                                )));
                            }
                            if program.contains('/') || program.contains('\\') {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `program` must be a bare executable name, got `{program}`"
                                )));
                            }
                            if !(0..=255).contains(exit_code) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `exit_code` must be in 0..=255, got {exit_code}"
                                )));
                            }
                        }
                        CapturedProbe::Http { url, status, .. } => {
                            let valid_url = url::Url::parse(url).is_ok_and(|parsed| {
                                matches!(parsed.scheme(), "http" | "https") && parsed.has_host()
                            });
                            if !valid_url {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `url` must be a valid http(s) URL, got `{url}`"
                                )));
                            }
                            if !(100..=599).contains(status) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `status` must be in 100..=599, got {status}"
                                )));
                            }
                        }
                    },
                }
            }
            Step::Checkpoint(checkpoint) => {
                has_checkpoint = true;
                if let Some(offset_ms) = checkpoint.offset_ms {
                    if let Some(prev) = prev_offset
                        && offset_ms < prev
                    {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: offset_ms ({offset_ms}) must be >= previous ({prev})"
                        )));
                    }
                    prev_offset = Some(offset_ms);
                }
                if !checkpoint.has_assertion() {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint must assert at least one field"
                    )));
                }
                if let Some(pct) = checkpoint.context_fill_pct {
                    if pct == 0 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `context_fill_pct` must be nonzero (0% is reachable without a usage report)"
                        )));
                    }
                    if pct > 100 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `context_fill_pct` must be <= 100, got {pct}"
                        )));
                    }
                }
                if let Some(scale) = &checkpoint.compaction_scale {
                    if scale.percent > 100 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.percent` must be <= 100, got {}",
                            scale.percent
                        )));
                    }
                    if scale.window_percent > 100 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.window_percent` must be <= 100, got {}",
                            scale.window_percent
                        )));
                    }
                    if let Some(bps) = scale.precise_percent_bps
                        && bps > 10_000
                    {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.precise_percent_bps` must be <= 10000, got {bps}"
                        )));
                    }
                    if let Some(bps) = scale.window_precise_percent_bps
                        && bps > 10_000
                    {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.window_precise_percent_bps` must be <= 10000, got {bps}"
                        )));
                    }
                }
                if let Some(estimate) = &checkpoint.post_compaction_estimate
                    && estimate.estimated_percent_bps > 10_000
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `post_compaction_estimate.estimated_percent_bps` must be <= 10000, got {}",
                        estimate.estimated_percent_bps
                    )));
                }
                if let Some(pct) = checkpoint.session_cache_hit_pct
                    && pct > 100
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `session_cache_hit_pct` must be <= 100, got {pct}"
                    )));
                }
                if let Some(row_id) = checkpoint.row_id.as_deref() {
                    if row_id.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `row_id` must not be empty"
                        )));
                    }
                    if AgentSessionId::from(row_id).is_provisional() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `row_id` must be non-provisional, got `{row_id}`"
                        )));
                    }
                }
                for (field, value) in [
                    ("pane_id", checkpoint.pane_id.as_deref()),
                    ("first_prompt", checkpoint.first_prompt.as_deref()),
                    ("prompt", checkpoint.prompt.as_deref()),
                    (
                        "activity_description",
                        checkpoint.activity_description.as_deref(),
                    ),
                    ("turn_error_label", checkpoint.turn_error_label.as_deref()),
                    ("model", checkpoint.model.as_deref()),
                    ("effort", checkpoint.effort.as_deref()),
                    ("account_id", checkpoint.account_id.as_deref()),
                ] {
                    if value.is_some_and(|text| text.trim().is_empty()) {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `{field}` must not be empty"
                        )));
                    }
                }
                if let Some(plan) = &checkpoint.account_plan {
                    for (field, value) in [
                        ("account_plan.tier", Some(plan.tier.as_str())),
                        ("account_plan.label", Some(plan.label.as_str())),
                        ("account_plan.name", plan.name.as_deref()),
                    ] {
                        if value.is_some_and(|text| text.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(windows) = &checkpoint.account_windows {
                    let mut selectors = BTreeSet::new();
                    for (window_index, window) in windows.iter().enumerate() {
                        if let Some(pct) = window.used_percentage
                            && pct > 100
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `account_windows[{window_index}].used_percentage` must be <= 100, got {pct}"
                            )));
                        }
                        if window
                            .scope
                            .as_ref()
                            .is_some_and(|scope| scope.id.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `account_windows[{window_index}].scope.id` must not be empty"
                            )));
                        }
                        if window
                            .scope
                            .as_ref()
                            .is_some_and(|scope| scope.label.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `account_windows[{window_index}].scope.label` must not be empty"
                            )));
                        }
                        if !selectors.insert((
                            window.duration_mins,
                            window.scope.as_ref().map(|scope| scope.id.as_str()),
                        )) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: duplicate `account_windows` selector ({:?}, {:?})",
                                window.duration_mins,
                                window.scope.as_ref().map(|scope| scope.id.as_str())
                            )));
                        }
                    }
                }
                if let Some(capacity) = &checkpoint.account_capacity {
                    for (field, value) in [
                        ("account_capacity.key", capacity.key.as_str()),
                        ("account_capacity.unit", capacity.unit.as_str()),
                    ] {
                        if value.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}` must not be empty"
                            )));
                        }
                    }
                }
                if checkpoint.account_key_ordinal == Some(0) {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `account_key_ordinal` must be >= 1"
                    )));
                }
                if let Some(repeat) = &checkpoint.tool_repeat {
                    if repeat.tool.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `tool_repeat.tool` must not be empty"
                        )));
                    }
                    if repeat.count == 0 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `tool_repeat.count` must be nonzero"
                        )));
                    }
                }
                for (field, tool) in [
                    ("current_tool", &checkpoint.current_tool),
                    ("permission_tool", &checkpoint.permission_tool),
                ] {
                    if let Some(CheckpointTool::Present { name, target }) = tool {
                        if name.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.name` must not be empty"
                            )));
                        }
                        if target
                            .as_deref()
                            .is_some_and(|value| value.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.target` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(CheckpointPlanBody::Present { excerpt }) = &checkpoint.plan_body {
                    if excerpt.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `plan_body.excerpt` must not be empty"
                        )));
                    }
                    if excerpt.chars().count() > crate::agents::question::PLAN_EXCERPT_CHARS {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `plan_body.excerpt` exceeds {} chars",
                            crate::agents::question::PLAN_EXCERPT_CHARS
                        )));
                    }
                }
                if let Some(path) = checkpoint.history_transcript_path.as_deref() {
                    validate_relative_provider_path(path).map_err(|reason| {
                        SampleErr::Invalid(format!(
                            "step {index}: checkpoint `history_transcript_path`: {reason}"
                        ))
                    })?;
                }
                for (field, spend) in [
                    ("history_stats", checkpoint.history_stats.as_ref()),
                    (
                        "history_workspace_stats",
                        checkpoint.history_workspace_stats.as_ref(),
                    ),
                ] {
                    if let Some(spend) = spend {
                        if let Some(pct) = spend.cache_hit_pct
                            && pct > 100
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.cache_hit_pct` must be <= 100, got {pct}"
                            )));
                        }
                        if spend.tools.keys().any(|tool| tool.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.tools` must not contain an empty tool name"
                            )));
                        }
                    }
                }
                if let Some(models) = &checkpoint.history_models {
                    for (model, row) in models {
                        if row.tools.keys().any(|tool| tool.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `history_models[{model}].tools` must not contain an empty tool name"
                            )));
                        }
                    }
                }
                if let Some(providers) = &checkpoint.history_providers {
                    for (kind, row) in providers {
                        if kind.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `history_providers` must not contain an empty provider kind"
                            )));
                        }
                        if row.tools.keys().any(|tool| tool.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `history_providers[{kind}].tools` must not contain an empty tool name"
                            )));
                        }
                    }
                }
                if let Some(CheckpointOpenAsk::Present { ordinal: 0, .. }) = &checkpoint.open_ask {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `open_ask.ordinal` must be >= 1"
                    )));
                }
                if checkpoint.retired_ask_ordinal == Some(0) {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `retired_ask_ordinal` must be >= 1"
                    )));
                }
                if let Some(listed) = &checkpoint.listed_asks {
                    for ask in listed {
                        if let CheckpointAskOwner::Child { child_id } = &ask.owner
                            && child_id.trim().is_empty()
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].owner.child_id` must not be empty"
                            )));
                        }
                        if ask.ordinal == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].ordinal` must be >= 1"
                            )));
                        }
                        if ask
                            .detail
                            .as_deref()
                            .is_some_and(|text| text.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].detail` must not be empty"
                            )));
                        }
                        if ask
                            .context
                            .as_deref()
                            .is_some_and(|text| text.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].context` must not be empty"
                            )));
                        }
                        if let Some(questions) = &ask.questions {
                            for question in questions {
                                if question.question.trim().is_empty() {
                                    return Err(SampleErr::Invalid(format!(
                                        "step {index}: checkpoint `listed_asks[].questions[].question` must not be empty"
                                    )));
                                }
                                for option in &question.options {
                                    if option.label.trim().is_empty() {
                                        return Err(SampleErr::Invalid(format!(
                                            "step {index}: checkpoint `listed_asks[].questions[].options[].label` must not be empty"
                                        )));
                                    }
                                    if option
                                        .description
                                        .as_deref()
                                        .is_some_and(|text| text.trim().is_empty())
                                    {
                                        return Err(SampleErr::Invalid(format!(
                                            "step {index}: checkpoint `listed_asks[].questions[].options[].description` must not be empty"
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(queued) = &checkpoint.queued_asks {
                    for ask in queued {
                        if ask.ordinal == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `queued_asks[].ordinal` must be >= 1"
                            )));
                        }
                        if ask.detail.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `queued_asks[].detail` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(recorded) = &checkpoint.recorded_answers {
                    for entry in recorded {
                        if entry.ask_ordinal == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `recorded_answers[].ask_ordinal` must be >= 1"
                            )));
                        }
                        if entry.answers.is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `recorded_answers[].answers` must not be empty"
                            )));
                        }
                        for answer in &entry.answers {
                            if answer
                                .question
                                .as_deref()
                                .is_some_and(|text| text.trim().is_empty())
                            {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `recorded_answers[].answers[].question` must not be empty"
                                )));
                            }
                            if answer.chosen.iter().any(|choice| choice.trim().is_empty()) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `recorded_answers[].answers[].chosen[]` must not be empty"
                                )));
                            }
                            if answer
                                .note
                                .as_deref()
                                .is_some_and(|text| text.trim().is_empty())
                            {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `recorded_answers[].answers[].note` must not be empty"
                                )));
                            }
                        }
                    }
                }
                if let Some(
                    CheckpointFolderTrust::Restricted { answer_location }
                    | CheckpointFolderTrust::Undecided { answer_location },
                ) = &checkpoint.folder_trust
                    && answer_location.trim().is_empty()
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `folder_trust.answer_location` must not be empty"
                    )));
                }
                if let Some(CheckpointHookTrust::HooksUntrusted { hooks, fix, choice }) =
                    &checkpoint.hook_trust
                {
                    if hooks.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `hook_trust.hooks` must not be empty"
                        )));
                    }
                    if fix.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `hook_trust.fix` must not be empty"
                        )));
                    }
                    if choice.as_deref().is_some_and(|text| text.trim().is_empty()) {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `hook_trust.choice` must not be empty"
                        )));
                    }
                }
                if let Some(sub_agents) = &checkpoint.sub_agents {
                    for child in sub_agents {
                        if child.id.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `sub_agents[].id` must not be empty"
                            )));
                        }
                        if child.name.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `sub_agents[].name` must not be empty"
                            )));
                        }
                        for (field, value) in [
                            ("sub_agents[].description", child.description.as_deref()),
                            ("sub_agents[].model", child.model.as_deref()),
                            ("sub_agents[].effort", child.effort.as_deref()),
                        ] {
                            if value.is_some_and(|text| text.trim().is_empty()) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `{field}` must not be empty"
                                )));
                            }
                        }
                        if child.tokens.is_some_and(|tokens| tokens.count() == 0) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `sub_agents[].tokens.count` must be nonzero"
                            )));
                        }
                    }
                }
                if let Some(calls) = &checkpoint.child_tool_calls {
                    for (tool, &count) in calls {
                        if tool.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `child_tool_calls` tool name must not be empty"
                            )));
                        }
                        if count == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `child_tool_calls[{tool}]` must be nonzero"
                            )));
                        }
                    }
                }
                if let Some(CheckpointDelegatedWait::Present {
                    child_id,
                    handle,
                    detail,
                }) = &checkpoint.delegated_wait
                {
                    if child_id.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `delegated_wait.child_id` must not be empty"
                        )));
                    }
                    if handle.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `delegated_wait.handle` must not be empty"
                        )));
                    }
                    if detail.as_deref().is_some_and(|text| text.trim().is_empty()) {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `delegated_wait.detail` must not be empty"
                        )));
                    }
                }
                if let Some(shells) = &checkpoint.background_shells {
                    for shell in shells {
                        if shell
                            .label
                            .as_deref()
                            .is_some_and(|text| text.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `background_shells[].label` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(scripts) = &checkpoint.shown_scripts {
                    for script in scripts {
                        if script.label.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `shown_scripts[].label` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(children) = &checkpoint.interrupted_native_children {
                    for child_id in children {
                        if child_id.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `interrupted_native_children[]` must not be empty"
                            )));
                        }
                    }
                }
            }
        }
    }

    if !has_input {
        return Err(SampleErr::Invalid(
            "`steps` must contain at least one input".to_owned(),
        ));
    }
    if !has_checkpoint {
        return Err(SampleErr::Invalid(
            "`steps` must contain at least one checkpoint".to_owned(),
        ));
    }
    for (index, field, rel) in referenced {
        if !materialized.contains(rel) {
            return Err(SampleErr::Invalid(format!(
                "step {index}: `{field}` references `{rel}`, which no file step materializes"
            )));
        }
    }
    if sample.adapter == "antigravity" && sample.provenance == Provenance::Captured {
        let mismatches = antigravity_step_count_mismatches(sample);
        let exempt = sample.version == "1.5.29"
            && ANTIGRAVITY_STEP_COUNT_EXEMPTIONS
                .iter()
                .any(|(scenario, _)| *scenario == sample.scenario);
        if exempt {
            if mismatches.is_empty() {
                return Err(SampleErr::Invalid(format!(
                    "exempt as {} but every PreInvocation matches; drop the exemption",
                    sample.scenario
                )));
            }
        } else if !mismatches.is_empty() {
            return Err(SampleErr::Invalid(mismatches.join("; ")));
        }
    }
    Ok(())
}

pub(super) const ANTIGRAVITY_STEP_COUNT_EXEMPTIONS: [(&str, &str); 3] = [
    (
        "conversation_rewind",
        "a rewind truncates the transcript, so the count drops below the rows already staged",
    ),
    (
        "same_pane_fork",
        "a fork counts the parent's steps while its own transcript starts empty",
    ),
    (
        "side_question",
        "a side conversation counts the main conversation's steps",
    ),
];

pub(super) fn antigravity_step_count_mismatches(sample: &Sample) -> Vec<String> {
    let mut staged: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    let mut mismatches = Vec::new();
    for (index, step) in sample.steps.iter().enumerate() {
        let Step::Input(input) = step else {
            continue;
        };
        match &input.channel {
            ChannelInput::Transcript { path, rows } => {
                let indexes = staged.entry(path.as_str()).or_default();
                indexes.extend(rows.iter().map(|row| {
                    row.get("step_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(u64::MAX)
                }));
            }
            ChannelInput::Hook { event, payload } if event == "PreInvocation" => {
                let transcript = payload
                    .get("transcriptPath")
                    .and_then(Value::as_str)
                    .and_then(|path| path.strip_prefix(PROVIDER_HOME_TOKEN))
                    .map(|path| path.trim_start_matches('/'));
                let expected = payload.get("initialNumSteps").and_then(Value::as_u64);
                let (Some(transcript), Some(expected)) = (transcript, expected) else {
                    mismatches.push(format!(
                        "step {index}: PreInvocation lacks a provider-home transcriptPath or initialNumSteps"
                    ));
                    continue;
                };
                let indexes = staged
                    .get(transcript)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if !indexes.iter().copied().eq(0..expected) {
                    mismatches.push(format!(
                        "step {index}: initialNumSteps {expected}, staged step_index {indexes:?} in {transcript}"
                    ));
                }
            }
            _ => {}
        }
    }
    mismatches
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), SampleErr> {
    let entries = fs::read_dir(dir).map_err(|err| file_err(dir, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| file_err(dir, err))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| file_err(&path, err))?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn expected_key(root: &Path, path: &Path) -> Result<(String, String, String), SampleErr> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    if let [adapter, version, filename] = parts.as_slice()
        && let Some(scenario) = filename.strip_suffix(".json")
    {
        return Ok((
            adapter.as_ref().to_owned(),
            version.as_ref().to_owned(),
            scenario.to_owned(),
        ));
    }
    Err(file_err(
        path,
        "expected layout `<adapter>/<version>/<scenario>.json`",
    ))
}

fn file_err(path: &Path, reason: impl Display) -> SampleErr {
    SampleErr::File {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
}

pub(in crate::agents) mod tests;
