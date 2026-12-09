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

/// Every valid sample scenario slug, in canonical order (core Usable scenarios first, then State
/// scenarios).
pub(crate) const SCENARIOS: &[ScenarioSpec] = &[
    // Core Usable scenarios (existing corpus slugs)
    ScenarioSpec {
        slug: "turn_starts",
        provider_action: "Send one user prompt that opens a turn and capture before the reply finishes.",
        expected_native_events: "Prompt-submit or turn-opener hook (plus opening transcript or statusline push when the adapter reads prompts or state there).",
    },
    ScenarioSpec {
        slug: "turn_ends",
        provider_action: "Send one normal prompt (with a named reasoning effort when the provider supports it) and let the reply finish cleanly.",
        expected_native_events: "Turn opener, normal completion hook (Stop or equivalent), and any turn-end transcript or statusline reading carrying effort and idle state.",
    },
    ScenarioSpec {
        slug: "permission_waiting",
        provider_action: "Trigger a tool call requiring user permission approval and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native permission-request hook or statusline tool-confirmation wait.",
    },
    ScenarioSpec {
        slug: "question_waiting",
        provider_action: "Trigger a native blocking user-question tool call and hold at the prompt.",
        expected_native_events: "Turn opener followed by a native question hook (PreToolUse AskUserQuestion or request_user_input) or transcript ask_question record.",
    },
    ScenarioSpec {
        slug: "context_fill",
        provider_action: "Run a turn until the provider reports nonzero context window occupancy.",
        expected_native_events: "Turn opener plus statusline context_window push or local session/rollout token_count usage rows.",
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
        slug: "tool_progress",
        provider_action: "Run a turn that executes a non-editing tool (read/search/shell) before a file-editing tool (edit/write/patch).",
        expected_native_events: "Turn opener, non-editing PreToolUse and PostToolUse hooks (advancing activity in reasoning phase and incrementing tool_calls), then an editing PostToolUse hook advancing phase to acting.",
    },
    ScenarioSpec {
        slug: "tool_loop",
        provider_action: "Run a turn that executes the exact same tool name and input payload consecutively.",
        expected_native_events: "Turn opener followed by repeated identical PostToolUse hooks carrying tool name and input fields so AgentCard::tool_repeat increments.",
    },
    ScenarioSpec {
        slug: "manual_compact",
        provider_action: "While a session is running or engaged, trigger manual context compaction and let it finish.",
        expected_native_events: "Manual compaction opener (PreCompact trigger=manual or bare /compact PreInvocation) followed by manual compaction close (PostCompact trigger=manual or Stop TERMINAL_CUSTOM_HOOK).",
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
        provider_action: "Start and rest a session, then fork it in the same pane so the forked session replaces the pane card.",
        expected_native_events: "First session startup and rest followed by a forked session id with SessionOrigin::Forked (SessionStart source=fork or rollout forked_from_id).",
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
        provider_action: "Toggle fast mode on and off live within a session.",
        expected_native_events: "Statusline fast_mode or rollout thread_settings_applied service_tier updates flipping AgentCard::fast between true and false.",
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
];
