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
        expected_native_events: "Turn opener, normal completion hook (Stop or equivalent), and any turn-end transcript or statusline reading carrying effort, idle/success state, and no open ask.",
    },
    ScenarioSpec {
        slug: "permission_waiting",
        provider_action: "Trigger a shell-command tool call requiring user permission approval and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native shell-tool permission hook (PermissionRequest for Bash/shell/exec, OpenCode permission_ask, Grok permission_prompt) or statusline tool-confirmation wait carrying the command.",
    },
    ScenarioSpec {
        slug: "question_waiting",
        provider_action: "Trigger a native blocking user-question tool call with a preceding assistant message and labeled, described options, then hold at the prompt.",
        expected_native_events: "Turn opener, preceding assistant message in transcript or payload, and a native question hook (PreToolUse AskUserQuestion, request_user_input, Pi tool_call ask_user_question or ui_prompt_start, OpenCode question_ask, Grok/DeepSeek question hook) or transcript ask_question record with options.",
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
        expected_native_events: "First turn opener plus interrupt signal (Interrupt hook, provider rest, or interrupted transcript marker), then second turn opener plus denial or refusal failure with error text.",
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
    // LiveFigures scenarios
    ScenarioSpec {
        slug: "default_window_fill",
        provider_action: "Start a turn on an adapter that declares default_context_window and capture token occupancy before the provider emits any context window size.",
        expected_native_events: "Turn opener plus a token-usage reading (lifecycle usage, statusline, or transcript row) carrying nonzero token counts with context_window_size omitted so AgentSpec::default_context_window supplies the denominator.",
    },
    // History scenarios
    ScenarioSpec {
        slug: "outside_rimz_spend",
        provider_action: "Run a standalone turn directly in the provider CLI outside RimZ (no RimZ hooks, statusline, or session registration) in a working directory other than the sample workspace and capture the saved native session transcript or store file.",
        expected_native_events: "Provider-home session transcript or storage file (JSONL, SQLite, or compressed archive) written from a working directory other than `sample.workspace` without any RimZ hook/statusline step, discoverable solely via SpendingCapability::spending_sources without binding to the synthetic pane.",
    },
    ScenarioSpec {
        slug: "spend_project_origin",
        provider_action: "Run one turn inside the target workspace/worktree and a second turn in a different workspace directory under the same provider home, capturing both native transcripts.",
        expected_native_events: "Two native session transcripts under the same provider home carrying distinct cwd/project origin metadata (in-scope vs out-of-scope) for WorkspaceSpendingCache attribution.",
    },
    // Account scenarios
    ScenarioSpec {
        slug: "account_status",
        provider_action: "Run a session on an active subscription login and capture the provider's identity, plan, and standard rate-limit telemetry (statusline, local auth/probe output, and OAuth/account usage response).",
        expected_native_events: "Statusline, auth file or CLI auth status probe, and usage response reporting login identifier, subscription plan tier/name, metered=true, 5-hour and weekly RateLimitWindow entries with reset timestamps, and a plan key matching plan_capacities where defined.",
    },
    ScenarioSpec {
        slug: "billing_mode",
        provider_action: "Authenticate the provider with an API key rather than a subscription login (or capture both modes separately) and capture its auth file, CLI auth probe, or statusline output.",
        expected_native_events: "Local auth/credentials payload (e.g. Codex auth.json OPENAI_API_KEY, Claude auth status apiKeySource, Pi/OpenCode/Grok/DeepSeek API-key config) or statusline reporting metered=false distinctly from subscription metering.",
    },
    ScenarioSpec {
        slug: "signed_out",
        provider_action: "Sign out of the provider account (leaving the provider home present) and capture the explicit logged-out auth file or CLI auth status probe alongside an active session card.",
        expected_native_events: "Explicit signed-out auth file or auth-probe output (e.g. Claude loggedIn=false, Codex unauthenticated auth.json/status, Antigravity/Grok/Pi/OpenCode/DeepSeek logged-out state) yielding AccountStatus::LoggedOut and SidebarProviderPanel::logged_in=false.",
    },
    ScenarioSpec {
        slug: "other_rate_window",
        provider_action: "Capture a statusline push or account usage response on a provider or plan exposing a timed quota window with a non-5h, non-7d duration (such as hourly, daily, or monthly).",
        expected_native_events: "Statusline rate-limit entry (e.g. Pi PiRateLimitWindow) or captured usage response carrying a timed RateLimitWindow whose duration differs from 5 hours and 7 days.",
    },
    ScenarioSpec {
        slug: "model_sub_limit",
        provider_action: "Capture a provider account usage response carrying a model-scoped quota sub-limit alongside overall quota windows.",
        expected_native_events: "Captured usage response containing a scoped model RateLimitWindow (e.g. Claude OAuth seven_day_sonnet/seven_day_opus or Codex additional_rate_limits) decoded with RateLimitWindow::scope.",
    },
    ScenarioSpec {
        slug: "extra_credits",
        provider_action: "On an account with paid extra usage or prepaid credits enabled, capture the provider's account usage response.",
        expected_native_events: "Captured usage response carrying extra-usage/credit fields (e.g. Claude extra_usage, Codex credits balance/has_credits, Antigravity/Grok/DeepSeek prepaid credit balance) projected into extra_credits.",
    },
    ScenarioSpec {
        slug: "gateway_spend_limit",
        provider_action: "Run a session against a spend-capped enterprise gateway or proxy that reports spend-limit utilization without a fixed quota duration.",
        expected_native_events: "Statusline or usage reading carrying a durationless scoped spend-limit window (e.g. Claude statusline spend_limit rate_window) separate from timed quota windows.",
    },
    ScenarioSpec {
        slug: "lapsed_subscription",
        provider_action: "While signed into an account whose paid subscription has lapsed or is not entitled, capture the provider's account usage probe response.",
        expected_native_events: "Signed-in account identity paired with a captured usage HTTP error or not-entitled response (e.g. Claude OAuth HTTP 403 NotEntitled, Codex inactive plan status) projecting Entitlement::Lapsed without reporting LoggedOut.",
    },
    ScenarioSpec {
        slug: "credential_switch",
        provider_action: "Record rate-limit telemetry under one account identity, then switch credentials to a second account (or re-authenticate after a credential-change floor) under the same login home and record new telemetry.",
        expected_native_events: "First identity's auth/credentials and dated rate-limit window, followed by a second account_key credential fixture (or post-floor timestamp) and new rate-limit window so prior-key and pre-floor readings are excluded.",
    },
    // Asks scenarios
    ScenarioSpec {
        slug: "ask_answered",
        provider_action: "Trigger a native blocking question (or permission prompt), hold at waiting, then answer it in the provider pane and let the turn resume.",
        expected_native_events: "Turn opener, blocking ask hook setting Waiting and open_ask, followed by the answer-bearing completion hook (PostToolUse with tool_response answers/result or native answer hook) clearing Waiting/open_ask and recording TranscriptEntry::answers.",
    },
    ScenarioSpec {
        slug: "edit_permission",
        provider_action: "Trigger a file-edit, write, or patch tool call requiring user permission approval and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native file-editing permission hook (PermissionRequest for Edit/Write/MultiEdit/apply_patch, OpenCode permission_ask, Grok/Antigravity edit confirmation) carrying file-edit tool evidence.",
    },
    ScenarioSpec {
        slug: "network_permission",
        provider_action: "Trigger a network-access tool call (such as URL fetch or web search) requiring user permission approval and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native network-tool permission hook (PermissionRequest for WebFetch/WebSearch/read_url or provider network confirmation) carrying URL/network tool evidence.",
    },
    ScenarioSpec {
        slug: "auto_review_permission",
        provider_action: "On an adapter that emits permission prompts before auto-review (e.g. Codex code-mode/exec policy), trigger a permission ask that auto-review settles while the turn continues running.",
        expected_native_events: "Turn opener, PermissionRequest opening a pending permission ask, followed by rollout tool-output settle records (e.g. custom_tool_call_output Script completed/failed/terminated) populating AgentContext::permission_settle without a Stop hook.",
    },
    ScenarioSpec {
        slug: "plan_approval",
        provider_action: "Enter plan mode, let the agent propose a plan, and hold at the provider's native plan-approval prompt.",
        expected_native_events: "Turn opener followed by a plan-approval wait signal (Claude PreToolUse ExitPlanMode, Codex Stop with plan proposal, OpenCode session_idle plan_proposed=true, Grok Notification Plan approval requested, DeepSeek ask_kind=plan_approval, or Pi/Antigravity plan-approval prompt).",
    },
    ScenarioSpec {
        slug: "multi_question",
        provider_action: "Trigger a single native blocking user-question prompt that asks multiple questions at once and marks at least one question as multi-select, then hold at the prompt.",
        expected_native_events: "Turn opener followed by a blocking question hook (AskUserQuestion, request_user_input, OpenCode question_ask, Pi ask_user_question, Grok/DeepSeek question hook) carrying >=2 questions with multiSelect=true on at least one.",
    },
    ScenarioSpec {
        slug: "queued_questions",
        provider_action: "Trigger a non-blocking async user-question tool call while the turn keeps running.",
        expected_native_events: "Turn opener followed by an async question hook (e.g. Codex PostToolUse request_user_input_async with accepted=true) queuing items on AgentCard::queued_asks with delivery=async while status remains Running.",
    },
    ScenarioSpec {
        slug: "unrelated_tool_wait",
        provider_action: "Open a keyed native ask (permission or question) while a separate tool call with a different tool_use_id completes in parallel.",
        expected_native_events: "Turn opener, keyed blocking ask hook setting Waiting and open_ask, followed by a PostToolUse carrying a different tool_use_id/native_key so status stays Waiting and open_ask remains intact.",
    },
    ScenarioSpec {
        slug: "error_retires_ask",
        provider_action: "Open a native blocking ask and then hit a provider API or turn error that terminates the turn before the prompt is answered.",
        expected_native_events: "Turn opener, blocking ask hook setting Waiting and open_ask, followed by an errored terminal hook (StopFailure, Stop with error) or terminal transcript error clearing open_ask and moving status to Failed or Paused.",
    },
    ScenarioSpec {
        slug: "parked_keeps_ask",
        provider_action: "Open a keyed native ask while background work is active, then let the turn emit a non-errored parked turn-end while the ask remains unanswered.",
        expected_native_events: "Turn opener, keyed blocking ask hook setting Waiting and open_ask, followed by TurnEnded with parked_on_background=true so status stays Waiting and open_ask stays open.",
    },
    ScenarioSpec {
        slug: "resume_clears_ask",
        provider_action: "Leave a session waiting on an unanswered native ask, terminate or detach it without answering, then resume that same session id before sending a new prompt.",
        expected_native_events: "Turn opener and blocking ask hook opening open_ask, followed by SessionStart (source=resume) on the same session id clearing open_ask to None and settling status to Idle.",
    },
    ScenarioSpec {
        slug: "child_permission",
        provider_action: "Spawn a native subagent whose turn triggers a tool permission prompt and hold at the prompt.",
        expected_native_events: "Parent turn opener, SubagentStart, and child-addressed PermissionRequest (or child wait signal) setting SidebarSubAgent::status to Waiting and attaching AgentCard::delegated_wait on the parent card.",
    },
    ScenarioSpec {
        slug: "child_question",
        provider_action: "Spawn a native subagent that asks a blocking user question and hold at the prompt.",
        expected_native_events: "Parent turn opener, SubagentStart, and child-addressed blocking question hook opening an ask owned by the child with a resolvable OpenAsk::id in rimz asks while bound to the parent's pane.",
    },
    ScenarioSpec {
        slug: "untrusted_folder",
        provider_action: "Stage a provider login home whose folder-trust config leaves the target workspace undecided or restricted (without launching a live session) and inspect folder trust.",
        expected_native_events: "Staged provider-home folder-trust config omitting or restricting the workspace: Claude $CLAUDE_CONFIG_DIR/.claude.json (projects.<workspace>.hasTrustDialogAccepted), Codex $CODEX_HOME/config.toml ([projects.\"<workspace>\"] trust_level or project-root marker), Antigravity settings.json (trustedWorkspaces), Grok $GROK_HOME/trusted_folders.toml ([folders.\"<workspace>\"] trusted plus config.toml/managed_config.toml [folder_trust].enabled), or Qoder $QODER_CONFIG_DIR/settings.json (security.folderTrust.enabled and permissions.{trustDirectories,additionalDirectories}).",
    },
    ScenarioSpec {
        slug: "untrusted_hooks",
        provider_action: "Stage a provider login home with installed RimZ hooks whose consent/trust record is missing or mismatched and inspect hook trust preflight.",
        expected_native_events: "Staged provider-home hook-trust config with untrusted installed hooks: Codex $CODEX_HOME/config.toml ([hooks.<Event>] entries with missing/mismatched [hooks.state] trusted_hash or enabled=false) or Hermes $HERMES_HOME/config.yaml (hooks entries absent from sibling shell-hooks-allowlist.json approvals).",
    },
    ScenarioSpec {
        slug: "detail_free_question",
        provider_action: "Trigger a native question wait whose hook or notification omits structured question text and options (such as a bare elicitation dialog or detail-free question signal).",
        expected_native_events: "Turn opener followed by a question AwaitingInput signal with no structured ask_detail (e.g. Grok Notification elicitation_dialog, bare PreToolUse question without tool_input.questions) moving AgentCard::status to Waiting with ask_detail=None.",
    },
    // Subagents scenarios
    ScenarioSpec {
        slug: "native_subagent",
        provider_action: "Spawn one typed native subagent (with a task description, model, and effort) that executes at least one tool call and finishes cleanly, capturing parent/child hooks, subagent statusline if emitted, and both transcripts.",
        expected_native_events: "Parent turn opener, SubagentStart carrying name/type, child-addressed PreToolUse/PostToolUse, subagent statusline or child transcript carrying description/model/effort/tokens/cost, and SubagentStop settling the child cleanly.",
    },
    ScenarioSpec {
        slug: "subagent_turn_dedup",
        provider_action: "After completing at least one parent turn, spawn a context-inheriting or forked native subagent whose companion transcript replays parent turn ids alongside its own child turn, then finish both.",
        expected_native_events: "Parent transcript turn with message/request id, SubagentStart/SubagentStop, and companion child transcript containing both the replayed parent turn id and a distinct child turn id so spend/effort folds deduplicate the replay.",
    },
    ScenarioSpec {
        slug: "interrupted_subagent",
        provider_action: "Spawn a native subagent and interrupt the parent/child before the provider emits a SubagentStop hook, capturing the child transcript and parent settle edge.",
        expected_native_events: "Parent turn opener, SubagentStart, child transcript recording interruption without a SubagentStop hook, and parent settle/reconciliation moving SidebarSubAgent::status out of Running.",
    },
    ScenarioSpec {
        slug: "child_lifecycle_states",
        provider_action: "Run a native subagent that transitions through working (tool use), waiting (permission/question), compacting, parked, and finished states.",
        expected_native_events: "Parent turn opener, SubagentStart, and child-addressed hooks/updates advancing SidebarSubAgent::{status, phase, compacting} across working, waiting, compacting, parked, and finished checkpoints.",
    },
    ScenarioSpec {
        slug: "child_stop_outcome",
        provider_action: "In one session, run two native subagents (or one succeeding and one failing child) where one finishes cleanly and the other terminates with an error.",
        expected_native_events: "Parent turn opener, SubagentStart for each child, SubagentStop with errored=false settling to Success, and SubagentStop with errored=true settling to Failed.",
    },
    ScenarioSpec {
        slug: "child_compaction",
        provider_action: "While a native subagent is running, trigger context compaction inside the child without compacting the parent and let the child compaction finish.",
        expected_native_events: "Parent turn opener, SubagentStart, child-addressed PreCompact (setting SidebarSubAgent::compacting=true while parent AgentCard::compacting stays false), and child-addressed PostCompact incrementing SidebarSubAgent::compaction_count.",
    },
    ScenarioSpec {
        slug: "parent_parked_child",
        provider_action: "Spawn an asynchronous background native subagent so the parent turn parks waiting for the child, then let the child finish and the parent resume or settle.",
        expected_native_events: "Parent turn opener, SubagentStart, parent TurnEnded with parked_on_background=true (AgentCard::status=Running, AgentCard::phase=Parked), followed by child completion and parent return-to-work or rest leaving Parked.",
    },
    ScenarioSpec {
        slug: "background_shells",
        provider_action: "Launch a background shell command during a turn (so it remains listed while running), then let it exit or kill it so the provider reports its completion.",
        expected_native_events: "Turn opener, background shell start hook (e.g. Claude PostToolUse Bash with backgroundTaskId or Stop background_tasks), followed by Finished notification or authoritative Snapshot removing the shell from AgentCard::background_shells.",
    },
    ScenarioSpec {
        slug: "background_script",
        provider_action: "Start a long-running code-mode script during a turn, pause it on a keyed script ask, then clear the ask and let the script finish.",
        expected_native_events: "Turn opener, script start hook (e.g. Claude PreToolUse repl) showing the script in AgentCard::shown_scripts once past its display threshold, keyed script ask suppressing the held script behind AgentCard::open_ask, and script finish hook.",
    },
    ScenarioSpec {
        slug: "child_clears_wait",
        provider_action: "Trigger a child tool call whose permission ask is raised on the parent session with a matching native_key, then approve it so the child's PostToolUse clears the parent's wait.",
        expected_native_events: "Parent turn opener, SubagentStart, keyed ask on parent setting Waiting and open_ask, followed by child-addressed PostToolUse carrying the same native_key so derive_lifecycle_events clears the parent's open_ask and moves status out of Waiting.",
    },
];
