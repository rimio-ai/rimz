//! Typed registry of adapter sample scenario slugs and capture recipes.
//!
//! Single home for valid scenario slugs, what the operator does in the provider to capture each
//! scenario, and the native events a capture is expected to record. Which catalog elements each
//! scenario checks lives solely on [`crate::agents::support_catalog::OBSERVATION_ELEMENTS`].

/// Capture recipe for one named adapter sample scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScenarioSpec {
    pub slug: &'static str,
    pub provider_action: &'static str,
    pub expected_native_events: &'static str,
}

/// Every valid sample scenario slug, in canonical order (core Usable scenarios first, then area
/// scenarios in catalog order).
pub(crate) const SCENARIOS: &[ScenarioSpec] = &[
    // Core Usable scenarios (existing corpus slugs)
    ScenarioSpec {
        slug: "turn_starts",
        provider_action: "Send one user prompt that opens a turn and capture before the reply finishes.",
        expected_native_events: "Prompt-submit or turn-opener hook (plus opening transcript or statusline push when the adapter reads prompts or state there).",
    },
    ScenarioSpec {
        slug: "turn_ends",
        provider_action: "Send one normal prompt (with a named reasoning effort when the provider supports it) and let a plain final reply finish cleanly without asking a question.",
        expected_native_events: "Turn opener, normal completion hook (Stop or equivalent), and any turn-end transcript or statusline reading carrying effort, idle/success state, and no open ask, checkpointed at turn end asserting status=success and open_ask=absent.",
    },
    ScenarioSpec {
        slug: "permission_waiting",
        provider_action: "Trigger a shell-command tool call requiring user permission approval and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native shell-tool permission hook (PermissionRequest for Bash/shell/exec, OpenCode permission_ask, Grok permission_prompt) or statusline tool-confirmation wait carrying the command, checkpointed while held at the prompt asserting status=waiting, open_ask=present (kind=permission), and listed_asks containing the blocking permission ask (with detail asserted when the adapter supplies one).",
    },
    ScenarioSpec {
        slug: "question_waiting",
        provider_action: "Trigger a native blocking user-question tool call with a preceding assistant message and labeled, described options, then hold at the prompt.",
        expected_native_events: "Turn opener, preceding assistant message in a staged transcript or hook payload (when the adapter reads ask-time context), and a native question hook (PreToolUse AskUserQuestion, request_user_input, Pi tool_call ask_user_question or ui_prompt_start, OpenCode question_ask, Grok/DeepSeek question hook) or transcript ask_question record with labeled and described options; checkpoint while waiting asserting status=waiting and listed_asks containing the blocking question with its questions/options (plus context when supplied).",
    },
    ScenarioSpec {
        slug: "context_fill",
        provider_action: "Run two turns in one session so the first creates prompt cache and the second hits it, capturing mid-turn context/cost telemetry while running and the saved session transcript at turn end.",
        expected_native_events: "Turn openers, statusline context_window/cost pushes or local session/rollout token_count and timed response records carrying window size, input/output/cache split, session totals, elapsed durations, live cost, and model pricing rows.",
    },
    // State scenarios
    ScenarioSpec {
        slug: "session_startup",
        provider_action: "Start a fresh interactive session and wait before typing the first prompt.",
        expected_native_events: "Native pre-prompt SessionStart (source=startup) hook carrying a real provider session id.",
    },
    ScenarioSpec {
        slug: "resume_session",
        provider_action: "End a session, then resume that existing session id in the pane and wait before typing a new prompt.",
        expected_native_events: "SessionStart (source=resume) hook naming the resumed session id so the card attaches at idle before a new prompt.",
    },
    ScenarioSpec {
        slug: "mid_turn_steer",
        provider_action: "Start a turn and send a follow-up steering message while the turn is still running.",
        expected_native_events: "Initial turn opener followed by a mid-turn prompt signal (second UserPromptSubmit or PostInvocation with a taken-in user transcript row) before Stop.",
    },
    ScenarioSpec {
        slug: "turn_error",
        provider_action: "Trigger a non-rate-limit provider API or model error that ends a turn with an error message.",
        expected_native_events: "Turn opener followed by a failed turn-end hook (StopFailure, Stop with error text, or Stop over a transcript error).",
    },
    ScenarioSpec {
        slug: "turn_limit",
        provider_action: "Run a turn until it hits a provider turn, step, or token budget limit.",
        expected_native_events: "Turn opener followed by a limit-ending Stop hook (error_max_turns, MAX_INVOCATIONS, MAX_TOKEN_BUDGET_EXCEEDED) or terminal budget-exceeded transcript record.",
    },
    ScenarioSpec {
        slug: "denial_vs_interrupt",
        provider_action: "In one session, interrupt a running turn with Escape, then start a second turn that ends on a provider denial or refusal.",
        expected_native_events: "First turn opener (checkpointed while running asserting status=running) plus interrupt signal (Interrupt hook, provider rest, or interrupted transcript marker, checkpointed asserting status=idle and turn_interrupted=true), then second turn opener plus denial or refusal failure with error text (checkpointed asserting status=failed and turn_error_label).",
    },
    ScenarioSpec {
        slug: "pre_tool_progress",
        provider_action: "Start a turn that invokes a non-editing tool (read/search/shell) and end the capture after the tool's start signal and before the tool completes.",
        expected_native_events: "Turn opener followed by a non-editing pre-tool signal (PreToolUse, tool_start, or pre-completion transcript tool_call record) with no completion hook or result yet, checkpointed after the start signal asserting running status and advanced last_activity.",
    },
    ScenarioSpec {
        slug: "tool_progress",
        provider_action: "Run a turn that executes a non-editing tool (read/search/shell) before a file-editing tool (edit/write/patch) that modifies tracked file lines, then let the turn finish.",
        expected_native_events: "Turn opener, non-editing PostToolUse hook (advancing activity in reasoning phase and incrementing tool_calls), editing PostToolUse advancing phase to acting, statusline lines-changed counts when reported, and transcript rows recording named tools alongside readable user/assistant messages.",
    },
    ScenarioSpec {
        slug: "tool_loop",
        provider_action: "Run a turn that executes the exact same tool name and input payload consecutively.",
        expected_native_events: "Turn opener followed by repeated identical PostToolUse hooks carrying tool name and input fields so AgentCard::tool_repeat increments.",
    },
    ScenarioSpec {
        slug: "manual_compact",
        provider_action: "In a session with nonzero context usage already recorded, trigger manual context compaction and let it finish before sending another prompt.",
        expected_native_events: "Prior context usage reading, manual compaction opener (PreCompact trigger=manual or bare /compact PreInvocation), compaction boundary transcript row carrying post-compaction token estimate when written (e.g. compact_boundary compactMetadata.postTokens), and manual compaction close (PostCompact trigger=manual or Stop TERMINAL_CUSTOM_HOOK).",
    },
    ScenarioSpec {
        slug: "clean_exit",
        provider_action: "Start a session and exit it cleanly so the provider emits its session-end event.",
        expected_native_events: "Registration or turn opener followed by a clean SessionEnd hook.",
    },
    ScenarioSpec {
        slug: "hookless_turn_error",
        provider_action: "Trigger a turn error whose error marker lands in the transcript or statusline while no Stop hook arrives.",
        expected_native_events: "Turn opener followed by a timestamped transcript error row or statusline turn_error reading without any Stop hook.",
    },
    ScenarioSpec {
        slug: "no_request_alert",
        provider_action: "Start a turn on a request-start-recording provider version with no api-request record written, then evaluate past the default 60s alert window.",
        expected_native_events: "Turn opener plus version-bearing statusline or transcript without an api-request row, checkpointed past the 60s no-request window.",
    },
    ScenarioSpec {
        slug: "fresh_clear",
        provider_action: "Start and rest a session, then run /clear in the same pane so a fresh session replaces it.",
        expected_native_events: "First session startup and rest followed by a new session id with SessionOrigin::Fresh (SessionStart source=clear or un-forked rollout).",
    },
    ScenarioSpec {
        slug: "same_pane_fork",
        provider_action: "Run and finish a turn in one session, fork it in the same pane so the forked session replaces the pane card, then run one new turn in the fork and capture both session transcripts.",
        expected_native_events: "First session turn and transcript, SessionOrigin::Forked replacement (SessionStart source=fork or rollout forked_from_id), and forked transcript sharing the prior turn's message/request/dedup identity plus a distinct follow-up turn.",
    },
    ScenarioSpec {
        slug: "compact_rotation",
        provider_action: "Trigger compaction that rotates to a successor session id linked via compacted_from back to the predecessor.",
        expected_native_events: "Predecessor session startup and rest followed by successor SessionStart source=compact with rollout forked_from_id naming the predecessor.",
    },
    ScenarioSpec {
        slug: "conversation_rewind",
        provider_action: "Rewind a conversation to an earlier turn and send a replacement prompt in the same session.",
        expected_native_events: "Initial turn, append-only rewind transcript record (subtype=rewind or file-history-snapshot), and a replacement prompt on the same session id.",
    },
    ScenarioSpec {
        slug: "model_switch",
        provider_action: "Start a session on one model, then switch models live and observe both before and after the switch.",
        expected_native_events: "Initial active model via statusline, transcript, or hook, followed by a live update carrying the switched model id.",
    },
    ScenarioSpec {
        slug: "thinking_mode",
        provider_action: "Enable extended thinking without choosing a named reasoning effort level.",
        expected_native_events: "Statusline or context reading reporting thinking_enabled=true (or a (Thinking) model qualifier) with no named effort.",
    },
    ScenarioSpec {
        slug: "fast_mode_toggle",
        provider_action: "Enable fast mode, complete a turn, toggle fast mode off live in the same session, and complete a standard-tier turn on the same model.",
        expected_native_events: "Statusline fast_mode or rollout thread_settings_applied service_tier updates flipping AgentCard::fast between true and false, plus transcript spend rows carrying distinct fast/standard speed tiers.",
    },
    ScenarioSpec {
        slug: "session_title",
        provider_action: "Give the session an explicit title distinct from its prompt.",
        expected_native_events: "Session or turn start plus statusline session_name or local session_index.jsonl thread_name record.",
    },
    ScenarioSpec {
        slug: "usage_limit_pause",
        provider_action: "Hit a provider usage or rate limit that pauses the turn with an explanatory label.",
        expected_native_events: "Turn opener followed by a rate-limit or usage-limit turn_error via hook (StopFailure or Stop.error) or transcript/statusline.",
    },
    ScenarioSpec {
        slug: "overload_pause",
        provider_action: "Hit a provider overload or 5xx server error that pauses the turn.",
        expected_native_events: "Turn opener followed by an overload or server_error turn_error via hook or transcript/statusline.",
    },
    ScenarioSpec {
        slug: "late_tool_after_stop",
        provider_action: "Finish a turn cleanly with a turn_id, then deliver a delayed PostToolUse carrying that ended turn's turn_id.",
        expected_native_events: "Turn opener, Stop with turn_id settling the card to success, then PostToolUse carrying the same closed turn_id.",
    },
    ScenarioSpec {
        slug: "hookless_review",
        provider_action: "Run a turn whose completion lands as a transcript TurnSettleOutcome::Complete record without a Stop hook.",
        expected_native_events: "Turn opener followed by a rollout task_complete event carrying a nonblank final message and no Stop hook.",
    },
    ScenarioSpec {
        slug: "safety_outage_pause",
        provider_action: "Hit a provider safety-classifier outage that pauses the turn with an outage label.",
        expected_native_events: "Turn opener followed by a transcript toolDenialEndsTurn safety-classifier no-verdict record or outage turn_error.",
    },
    ScenarioSpec {
        slug: "side_question",
        provider_action: "Run an ephemeral side conversation (e.g. /btw) beside an active main-pane session.",
        expected_native_events: "Main session prompt followed by a SessionOrigin::SideConversation fork and prompt with no persistent rollout path, leaving the main pane row unchanged.",
    },
    ScenarioSpec {
        slug: "request_retry",
        provider_action: "Return a retryable overload error (e.g. HTTP 503 with Retry-After) for the first model request so the provider schedules a retry, then succeed on the retried request.",
        expected_native_events: "Turn opener followed by a provider retry schedule event (e.g. OpenCode session_retry carrying retry_attempt and retry_wait_ms) surfacing AgentCard::request_retry and CardDescription::Retrying while running without a turn error, then retry clear and clean turn completion settling to status=success.",
    },
    // LiveFigures scenarios
    ScenarioSpec {
        slug: "default_window_fill",
        provider_action: "Start a turn on an adapter that declares default_context_window and capture token occupancy before the provider emits any context window size.",
        expected_native_events: "Turn opener plus a token-usage reading (lifecycle usage, statusline, or transcript row) carrying nonzero token counts with context_window_size omitted so AgentSpec::default_context_window supplies the denominator.",
    },
    // History scenarios
    ScenarioSpec {
        slug: "outside_rimz_spend",
        provider_action: "Run a standalone turn directly in the provider CLI outside RimZ (no RimZ hooks, statusline, mod, or session registration) in a working directory other than the sample workspace and capture the saved native session transcript or store file.",
        expected_native_events: "Provider-home session transcript or storage file (JSONL, SQLite, or compressed archive) written from a working directory other than `sample.workspace` without any RimZ hook, statusline, or mod step, discoverable solely via SpendingCapability::spending_sources without binding to the synthetic pane.",
    },
    ScenarioSpec {
        slug: "spend_project_origin",
        provider_action: "Run one turn inside the target workspace/worktree and a second turn in a different workspace directory under the same provider home, capturing both native transcripts.",
        expected_native_events: "Two native session transcripts under the same provider home carrying distinct cwd/project origin metadata (in-scope vs out-of-scope) for WorkspaceSpendingCache attribution.",
    },
    // Account scenarios
    ScenarioSpec {
        slug: "account_status",
        provider_action: "Run a session on an active subscription login and record the provider's local auth/credentials files, CLI auth status or account-usage probe responses, and statusline telemetry.",
        expected_native_events: "Staged `file` auth/credentials fixtures, `probe_response` CLI auth status or account-usage HTTP/subprocess answers (e.g. `claude auth status` + `oauth/usage`, Codex `auth.json` + `wham/usage`, Antigravity `antigravity-oauth-token` + `agy -p /usage`), and optional `statusline` reporting login identifier, subscription plan tier/name, metered=true, 5-hour and weekly RateLimitWindow entries with reset timestamps, and a plan key matching plan_capacities where defined.",
    },
    ScenarioSpec {
        slug: "billing_mode",
        provider_action: "Capture both an API-key login and a subscription login for the provider so checkpoints observe metered=false and metered=true distinctly.",
        expected_native_events: "Staged `file` credentials and `probe_response` auth outputs covering both API-key billing (`metered=false`, e.g. Codex `auth.json` `auth_mode=apikey`, `claude auth status` `authMethod` `apiKey`/`api_key`/`api_key_helper` or Console `oauth_token`, Pi/Grok/DeepSeek API-key config) and subscription metering (`metered=true`, e.g. Codex `auth_mode=chatgpt`, `claude auth status` `authMethod=claude.ai`) with signed-in, decided panels.",
    },
    ScenarioSpec {
        slug: "signed_out",
        provider_action: "Start signed into the provider account alongside an active session card, then sign out (leaving the provider home present) and record the explicit logged-out auth file or CLI auth status probe response.",
        expected_native_events: "Earlier signed-in `file` credentials or `probe_response` auth-probe output yielding ProviderStatus::LoggedIn and SidebarProviderPanel::logged_in=true, followed by explicit signed-out `file` credentials or `probe_response` output (e.g. `claude auth status` `loggedIn=false`, Codex unauthenticated `auth.json`, Antigravity/Grok/Pi/DeepSeek logged-out state) yielding ProviderStatus::LoggedOut and a SidebarProviderPanel with logged_in=false.",
    },
    ScenarioSpec {
        slug: "other_rate_window",
        provider_action: "Record a provider account-usage probe response or statusline push exposing an unscoped timed quota window whose duration differs from 5 hours and 7 days (such as hourly, daily, or monthly).",
        expected_native_events: "Staged `file` credentials plus `probe_response` usage answer (e.g. Codex `wham/usage` with non-18000s/604800s `limit_window_seconds`) or `statusline` rate-limit entry carrying an unscoped timed RateLimitWindow with positive duration_mins other than 300 or 10080, usage percentage, and reset timestamp.",
    },
    ScenarioSpec {
        slug: "model_sub_limit",
        provider_action: "Record a provider account-usage probe response carrying a model-scoped quota sub-limit alongside overall quota windows.",
        expected_native_events: "Staged `file` credentials plus `probe_response` usage answer containing a model-scoped RateLimitWindow (e.g. Claude `oauth/usage` `limits[]` entry with `kind=\"weekly_scoped\"` and `scope.model.display_name`) decoded with `RateLimitWindow::scope` (`id=\"model:<name>\"`, non-empty `label`), usage percentage, and reset timestamp.",
    },
    ScenarioSpec {
        slug: "extra_credits",
        provider_action: "On a metered subscription account with paid extra usage or prepaid credits enabled, record the provider's credentials and account-usage probe response.",
        expected_native_events: "Staged `file` credentials plus `probe_response` usage answer carrying provider extra-usage/credit fields (e.g. Claude `oauth/usage` `extra_usage`, Codex `wham/usage` `credits`) projected into `SidebarProviderPanel::extra_credits` as `Unlimited` or `Known` with a used or remaining USD amount.",
    },
    ScenarioSpec {
        slug: "gateway_spend_limit",
        provider_action: "Run a session against a spend-capped gateway or proxy that reports spend-limit utilization without a fixed quota duration and record its statusline or usage telemetry.",
        expected_native_events: "Staged `file`/auth context plus `statusline` push (e.g. Claude `rate_limits.spend_limit` carrying `used_percentage`) or `probe_response` decoding a durationless scoped spend-limit RateLimitWindow (`duration_mins=None`, `scope={id:\"spend\", label:\"$\"}`) apart from timed quota windows.",
    },
    ScenarioSpec {
        slug: "lapsed_subscription",
        provider_action: "While signed into an account whose subscription is not entitled, record the signed-in auth probe/files alongside the not-entitled account-usage probe response.",
        expected_native_events: "Signed-in `file` credentials and `probe_response` auth probe paired with a not-entitled `probe_response` usage HTTP 403 (e.g. Claude `oauth/usage` `oauth_not_allowed_for_organization`) projecting `Entitlement::Lapsed` while `ProviderStatus` remains `LoggedIn` and `SidebarProviderPanel::logged_in=true`.",
    },
    ScenarioSpec {
        slug: "credential_switch",
        provider_action: "Record credentials and unexpired rate-limit telemetry under one account identity, then replace the credentials with a second account identity under the same login home, checkpointing before any fresh usage probe succeeds and confirming any late stale old-key reading after a new probe stays excluded.",
        expected_native_events: "Earlier checkpoint from first identity's `file` credentials and `probe_response` (or `statusline`) carrying unexpired RateLimitWindow readings, followed by replacement `file` credentials and auth `probe_response` for a distinct `account_key` at a checkpoint with no fresh usage probe where at least one earlier window's `(duration_mins, scope)` slot is empty, and no distinct-key later checkpoint carrying any unexpired reading from an earlier identity.",
    },
    // Asks scenarios
    ScenarioSpec {
        slug: "ask_answered",
        provider_action: "Trigger a native blocking question (or permission prompt), hold at waiting, then answer it in the provider pane and let the turn resume.",
        expected_native_events: "Turn opener, blocking ask hook setting Waiting and open_ask, followed by the answer-bearing completion hook (PostToolUse with tool_response answers/result, native answer hook, or human UserPromptSubmit clearing the open ask) clearing Waiting/open_ask and recording TranscriptEntry::answers; checkpoint twice, first while held at waiting asserting status=waiting and open_ask=present (ordinal>=1), then right after the answer hook asserting non-waiting status, open_ask=absent, open_ask_event retired, retired_ask_ordinal matching the waited ask ordinal, and recorded_answers for that ordinal.",
    },
    ScenarioSpec {
        slug: "edit_permission",
        provider_action: "Trigger a file-edit, write, or patch tool call requiring user permission approval and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native file-editing permission hook (PermissionRequest for Edit/Write/MultiEdit/apply_patch, OpenCode permission_ask, Grok/Antigravity edit confirmation) carrying file-edit tool evidence, checkpointed while waiting asserting status=waiting and listed_asks containing the blocking permission ask (with file-edit detail asserted when the adapter supplies one).",
    },
    ScenarioSpec {
        slug: "network_permission",
        provider_action: "Trigger a network-access tool call (such as URL fetch or web search) requiring user permission approval and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native network-tool permission hook (PermissionRequest for WebFetch/WebSearch/read_url or provider network confirmation) carrying URL/network tool evidence, checkpointed while waiting asserting status=waiting and listed_asks containing the blocking permission ask (with network/URL detail asserted when the adapter supplies one).",
    },
    ScenarioSpec {
        slug: "auto_review_permission",
        provider_action: "Launch in auto mode (`permission_mode: \"auto\"`) on an adapter that emits permission prompts before auto-review (e.g. Codex code-mode/exec policy) and trigger a permission ask that auto-review settles while the turn continues running.",
        expected_native_events: "Sample metadata `permission_mode: \"auto\"`, turn opener, keyless PermissionRequest opening a pending permission ask, and rollout tool-call/output settle records (e.g. custom_tool_call exec plus custom_tool_call_output Script completed/failed/terminated after the ask) matching the open ask in AgentContext::permission_settle without a Stop hook; checkpoint past the review window asserting status=running and permission_settled=true.",
    },
    ScenarioSpec {
        slug: "plan_approval",
        provider_action: "Enter plan mode, let the agent propose a plan, and hold at the provider's native plan-approval prompt.",
        expected_native_events: "Turn opener followed by a plan-approval wait signal (Claude PreToolUse ExitPlanMode, Codex Stop with plan proposal, OpenCode session_idle plan_proposed=true, Grok Notification Plan approval requested, DeepSeek ask_kind=plan_approval, or Pi/Antigravity plan-approval prompt), checkpointed while waiting asserting status=waiting and listed_asks containing the blocking plan_approval ask (with detail asserted when the adapter supplies one).",
    },
    ScenarioSpec {
        slug: "multi_question",
        provider_action: "Trigger a single native blocking user-question prompt that asks multiple questions at once and marks at least one question as multi-select, then hold at the prompt.",
        expected_native_events: "Turn opener followed by a blocking question hook (AskUserQuestion, request_user_input, OpenCode question_ask, Pi ask_user_question, Grok/DeepSeek question hook) carrying >=2 questions with multiSelect=true on at least one, checkpointed while waiting asserting status=waiting, open_ask=present (kind=question), extra_questions>=1, and listed_asks with questions carrying multi_select=true.",
    },
    ScenarioSpec {
        slug: "queued_questions",
        provider_action: "Trigger a non-blocking async user-question tool call while the turn keeps running.",
        expected_native_events: "Turn opener followed by an async question hook (e.g. Codex PostToolUse request_user_input_async with accepted=true) queuing items on AgentCard::queued_asks with delivery=async while status remains Running, checkpointed while running asserting status=running, non-empty queued_asks, and matching listed_asks entries with delivery=async.",
    },
    ScenarioSpec {
        slug: "unrelated_tool_wait",
        provider_action: "Open a keyed native ask (permission or question) while a separate tool call with a different tool_use_id completes in parallel.",
        expected_native_events: "Turn opener, keyed blocking ask hook setting Waiting and open_ask, followed by a PostToolUse carrying a different tool_use_id/native_key so status stays Waiting and open_ask remains intact, checkpointed right after the unrelated tool completes asserting status=waiting, the same open_ask ordinal present, and open_ask_event=kept_unrelated_tool.",
    },
    ScenarioSpec {
        slug: "error_retires_ask",
        provider_action: "Open a native blocking ask and then hit a provider API or turn error that terminates the turn before the prompt is answered.",
        expected_native_events: "Turn opener, blocking ask hook setting Waiting and open_ask, followed by an errored terminal hook (StopFailure, Stop with error) clearing open_ask and moving status to Failed or Paused, checkpointed right after the errored turn end asserting status=failed or paused, open_ask=absent, and open_ask_event=retired_error_turn_end.",
    },
    ScenarioSpec {
        slug: "parked_keeps_ask",
        provider_action: "Open a keyed native ask while background work is active, then let the turn emit a non-errored parked turn-end while the ask remains unanswered.",
        expected_native_events: "Turn opener, keyed blocking ask hook setting Waiting and open_ask, followed by TurnEnded with parked_on_background=true so status stays Waiting and open_ask stays open, checkpointed right after the parked turn end asserting status=waiting, the same open_ask ordinal present, and open_ask_event=kept_parked_turn_end.",
    },
    ScenarioSpec {
        slug: "resume_clears_ask",
        provider_action: "Leave a session waiting on an unanswered native ask, terminate or detach it without answering, then resume that same session id before sending a new prompt.",
        expected_native_events: "Turn opener and blocking ask hook opening open_ask, followed by a resume start hook (SessionStart with source=resume or Grok source=load without fork, or Pi session_start with reason=resume) on the same session id clearing open_ask to None and settling status to Idle, checkpointed right after the resume hook asserting status=idle, open_ask=absent, and open_ask_event=retired_resume.",
    },
    ScenarioSpec {
        slug: "child_permission",
        provider_action: "Spawn a native subagent whose turn triggers a tool permission prompt and hold at the prompt.",
        expected_native_events: "Parent turn opener, SubagentStart, and child-addressed PermissionRequest (or child wait signal) setting SidebarSubAgent::status to Waiting, listing a child-owned permission ask in rimz asks, and attaching AgentCard::delegated_wait on the parent card, checkpointed while waiting asserting status=waiting, the waiting native child in sub_agents, delegated_wait=present naming that child, and listed_asks containing the child-owned permission (owner={scope:\"child\", child_id}, kind=permission, ordinal>=1).",
    },
    ScenarioSpec {
        slug: "child_question",
        provider_action: "Spawn a native subagent that asks a blocking user question and hold at the prompt.",
        expected_native_events: "Parent turn opener, SubagentStart, and child-addressed blocking question hook opening an ask owned by the child with a resolvable OpenAsk::id in rimz asks while bound to the parent's pane, checkpointed while waiting asserting listed_asks containing the child-owned question (owner={scope:\"child\", child_id}, kind=question, ordinal>=1).",
    },
    ScenarioSpec {
        slug: "untrusted_folder",
        provider_action: "Stage a provider login home whose folder-trust config leaves the target workspace undecided or restricted (without launching a live session) and inspect folder trust.",
        expected_native_events: "Whole-file (`file` channel) staged provider-home trust config omitting or restricting `{{workspace}}`: Claude `.claude.json` (projects.<workspace>.hasTrustDialogAccepted), Codex staged provider-home `config.toml` ([projects.\"{{workspace}}\"] trust_level=\"untrusted\", or omitting the entry alongside a staged workspace `.git/HEAD` project-root marker), Antigravity `settings.json` (trustedWorkspaces), Grok `trusted_folders.toml` ([folders.\"{{workspace}}\"] trusted plus config.toml/managed_config.toml [folder_trust].enabled), or Qoder `settings.json` (security.folderTrust.enabled and permissions.{trustDirectories,additionalDirectories}); checkpoint asserting folder_trust state=undecided or restricted with answer_location equal to the sample workspace.",
    },
    ScenarioSpec {
        slug: "untrusted_hooks",
        provider_action: "Stage a provider login home with installed RimZ hooks whose consent/trust record is missing or mismatched and inspect hook trust preflight.",
        expected_native_events: "Whole-file (`file` channel) staged provider-home hook config with untrusted installed hooks: Codex `config.toml` ([[hooks.<Event>]] RimZ entries with missing/mismatched [hooks.state] trusted_hash or enabled=false) or Hermes `config.yaml` (hooks entries absent from sibling `shell-hooks-allowlist.json` approvals); checkpoint asserting hook_trust state=hooks_untrusted with hooks, fix, and choice.",
    },
    ScenarioSpec {
        slug: "detail_free_question",
        provider_action: "Trigger a native question wait whose hook or notification omits structured question text and options (such as a bare elicitation dialog or detail-free question signal).",
        expected_native_events: "Turn opener followed by a question AwaitingInput signal with no structured ask_detail (e.g. Grok Notification elicitation_dialog, bare PreToolUse question without tool_input.questions) moving AgentCard::status to Waiting with ask_detail=None, checkpointed while waiting asserting status=waiting, open_ask=present (kind=question), and ask_detail_present=false.",
    },
    // Subagents scenarios
    ScenarioSpec {
        slug: "native_subagent",
        provider_action: "Spawn one typed native subagent (with a task description, model, and effort) that executes at least one tool call distinct from any parent tool and finishes cleanly, capturing parent/child hooks, mod reports if emitted, and both transcripts.",
        expected_native_events: "Parent turn opener, SubagentStart carrying name/type, child-addressed PreToolUse/PostToolUse (running a tool the parent did not run), staged parent and companion child transcripts naming the billed model, mod input carrying transcript_path (or child hook/transcript carrying description/model/effort/tokens/cost), and SubagentStop settling the child cleanly; checkpoint twice, first after the child tool event and mod push while running asserting sub_agents (provider_native=true, non-degraded name, non-empty description when emitted, model, effort, tokens, nonzero cost_micro_usd when billed, phase, advanced last_activity_offset_ms), subagent_heading (count>=1 and summed nonzero cost_micro_usd when billed), child_tool_calls, and parent tool_calls without the child's tool, then after SubagentStop asserting the child settled to success or failed.",
    },
    ScenarioSpec {
        slug: "subagent_turn_dedup",
        provider_action: "After completing at least one parent turn, spawn a context-inheriting or forked native subagent whose companion transcript replays parent turn ids alongside its own child turn, then finish both.",
        expected_native_events: "Parent turn opener, staged parent transcript turn with a priced model and message/request or dedup id, SubagentStart/SubagentStop, and staged companion child transcript naming the priced model with both the replayed parent turn id and a distinct child turn id; checkpoint asserting subagent_turn_dedup showing strict token and dollar reduction from raw totals in both rimz stats and rimz agents show effort while keeping positive parent and child own spend.",
    },
    ScenarioSpec {
        slug: "interrupted_subagent",
        provider_action: "Spawn a native subagent and interrupt the parent/child before the provider emits a SubagentStop hook, capturing the child interrupt or reconciliation edge.",
        expected_native_events: "Parent turn opener, SubagentStart (checkpointed while running asserting the running native child in sub_agents), then interruption without a normal SubagentStop hook (Claude interrupted child transcript plus parent PostToolUse/Stop reconciling via spawned_subagents, Codex child-addressed Interrupt, DeepSeek subagent_end with stop_reason=aborted, or a Grok child-own StopCancelled with reason=user_interrupt; on Grok a parent user_interrupt does not fire child StopCancelled, while the child's own max_turns, no_progress, or declined permission does); checkpoint after recovery asserting interrupted_native_children naming that child id and the child in sub_agents with status neither running nor waiting.",
    },
    ScenarioSpec {
        slug: "child_lifecycle_states",
        provider_action: "Run a native subagent that transitions through working (tool use), waiting (permission/question), compacting, parked, and finished states.",
        expected_native_events: "Parent turn opener, SubagentStart, and child-addressed hooks/updates advancing SidebarSubAgent::{status, phase, compacting} across working, waiting, compacting, parked, and finished, with one checkpoint per state asserting the native child in sub_agents.",
    },
    ScenarioSpec {
        slug: "child_stop_outcome",
        provider_action: "In one session, run two native subagents (or one succeeding and one failing child) where one finishes cleanly and the other terminates with an error.",
        expected_native_events: "Parent turn opener, SubagentStart for each child, SubagentStop with errored=false settling to Success, and SubagentStop with errored=true settling to Failed, checkpointed asserting one native child with status=success and one with status=failed in sub_agents.",
    },
    ScenarioSpec {
        slug: "child_compaction",
        provider_action: "While a native subagent is running, trigger context compaction inside the child without compacting the parent and let the child compaction finish.",
        expected_native_events: "Parent turn opener, SubagentStart, child-addressed PreCompact (checkpointed asserting parent compacting=false and child compacting=true in sub_agents), and child-addressed PostCompact (checkpointed while the child is still running asserting child compacting=false and compaction_count>=1).",
    },
    ScenarioSpec {
        slug: "parent_parked_child",
        provider_action: "Spawn an asynchronous background native subagent so the parent turn parks waiting for the child, then let the child finish and the parent resume or settle.",
        expected_native_events: "Parent turn opener, SubagentStart, parent TurnEnded with parked_on_background=true (checkpointed asserting status=running, phase=parked, parent_left_parked=false), followed by background work completion (emptying tracked running children, background shells, and background scripts) and parent return-to-work or rest leaving Parked (e.g. Claude <task-notification> UserPromptSubmit, REPL PostToolUse, or final Stop, never AwaitingInput or a human prompt; checkpointed right after that leaving edge asserting phase!=parked and parent_left_parked=true).",
    },
    ScenarioSpec {
        slug: "background_shells",
        provider_action: "Launch a background shell command during a turn (so it remains listed while running), then let it exit or kill it so the provider reports its completion.",
        expected_native_events: "Turn opener, background shell start hook (e.g. Claude PostToolUse Bash with backgroundTaskId or Stop background_tasks, checkpointed asserting background_shells carrying label and started_at_offset_ms), followed by Finished notification or authoritative empty Snapshot (checkpointed asserting background_shells=[] and background_shell_removed_by_report=true).",
    },
    ScenarioSpec {
        slug: "background_script",
        provider_action: "Start a long-running code-mode script during a turn, pause it on a keyed script ask, then clear the ask and let the script finish.",
        expected_native_events: "Turn opener, script start hook (e.g. Claude PreToolUse REPL, checkpointed past the 30s display threshold asserting shown_scripts carrying label and started_at_offset_ms), keyed script ask (e.g. repl_* AskUserQuestion, checkpointed while waiting asserting status=waiting, open_ask=present, shown_scripts=[], and yielding_scripts>=1), and script finish hook.",
    },
    ScenarioSpec {
        slug: "child_clears_wait",
        provider_action: "Trigger a child tool call whose permission or question ask is raised on the parent session with a matching native_key, then approve or answer it so the child's PostToolUse clears the parent's wait.",
        expected_native_events: "Parent turn opener, keyed ask on parent setting Waiting and open_ask, SubagentStart (checkpointed while waiting asserting status=waiting and open_ask=present), followed by child-addressed PostToolUse carrying the same native_key so derive_lifecycle_events clears the parent's open_ask via SubagentAskAnswered and moves status out of Waiting (checkpointed right after asserting status!=waiting, open_ask=absent, open_ask_event=retired_subagent_ask_answered, and the native child present in sub_agents).",
    },
];
