//! Shared wire types and managed hook catalogs across agent adapters.
//!
//! All input enums use `#[serde(other)]` so unknown upstream values never break
//! parsing. All input structs use `#[serde(default)]` so sparse payloads
//! (including `{}`) always deserialize cleanly.

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, AskId};
use crate::transcript::{AskAnswer, AskQuestion, TranscriptEntry, TranscriptKind};

use super::{
    AgentHookClass, AgentLifecycleObservation, AgentTurnError, AskKind, BackgroundShell,
    ClassifiedHook, ContextObservation, LifecycleSignal,
};

// Shared with managed-hook installers without importing the stateful drainer.
pub const HOOK_ENV_NAMES: &[&str] = &[
    "RIMZ_AGENT_PID",
    "RIMZ_HOOK_OWNER_KIND",
    "RIMZ_RUN_ID",
    "RIMZ_WORKFLOW_RUN",
    "RIMZ_WORKSPACE_ID",
    "RIMZ_PROJECT_ROOT",
    "RIMZ_WORKTREE_PATH",
    "RIMZ_CHANNEL",
    "RIMZ_AGENT_KIND",
    "RIMZ_AGENT_ID",
    "RIMZ_AGENT_EPOCH",
    "RIMZ_AGENT_NAME",
    "RIMZ_AGENT_PROFILE",
    "RIMZ_AGENT_ROLE",
    "RIMZ_AGENT_MODEL",
    "RIMZ_AGENT_EFFORT",
    "RIMZ_AGENT_BUDGET",
    "RIMZ_TEAM",
    "RIMZ_LAUNCH_GROUP",
    "RIMZ_LAUNCH_ORDINAL",
    "RIMZ_RUNTIME_ENV",
    "RIMZ_LOOP_TASK",
    "RIMZ_LOOP_FIRE",
    "RIMZ_ZELLIJ_BIN",
    "RIMZ_TMUX_BIN",
    "RIMZ_MESSAGE_INTERVAL_MS",
    "RIMZ_MESSAGE_SETTLE_MS",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_ZELLIJ_LOG",
    "RIMZ_CODEX_SESSIONS",
    "RIMZ_CODEX_APP_SERVER_SOCK",
    "RIMZ_CODEX_CONFIG",
    "TMUX",
    "TMUX_TMPDIR",
    "TMUX_PANE",
    "ZELLIJ",
    "ZELLIJ_SESSION_NAME",
    "ZELLIJ_SOCKET_DIR",
    "ZELLIJ_PANE_ID",
    "CLAUDE_CODE_PROJECT_DIR_NAME",
];

/// Extra environment carried by hook frames, beyond the identity keys.
///
/// Muse derives `managed_hooks_env_vars` from both lists, so adding a name re-offers every existing
/// Muse hook install. A name Muse already passes to every hook (its base set in
/// `docs/externals/agent-adapter/muse-reference.md`, as with `SHELL`) goes in the removals of
/// Muse's `passthrough_names` instead, and re-offers nothing.
pub(crate) const HOOK_ENV_EXTRA_NAMES: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "RIMZ_HOME",
    "RIMZ_AGENTS_HOME",
    "RIMZ_SHARED",
    "RIMZ_BIN",
    crate::config::Isolation::SCOPED_HOST_PATHS_ENV,
    crate::config::Isolation::ENV,
    "RIMZ_USER_TMPDIR",
    "RIMZ_TEMP_ROOT_KEYS",
    // `proc::user_shell` reads both, so hook-woken launches keep the emitter's shell.
    "SHELL",
    "RIMZ_USER_SHELL",
];

pub(crate) const HOOK_DRAINER_ENV_NAMES: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "RIMZ_HOME",
    "RIMZ_BIN",
    "RUST_LOG",
    "RIMZ_SENTRY_DSN",
    "RIMZ_SENTRY_ENVIRONMENT",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_WORK_LOG",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_IDLE_MS",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_REPLY_RETENTION_MS",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_TIMING",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_TICKS",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_BEFORE_POLL_CLIENTS",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_BEFORE_UNLINK",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_BEFORE_FINAL_DRAIN",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_AFTER_FINAL_DRAIN",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_APPLY_RUN_CAP",
    #[cfg(feature = "testkit")]
    "RIMZ_TEST_HOOK_APPLY_TIMEOUT_MS",
];

/// The event name of the frame the statusline feed appends to hook ingress when an adapter
/// reports its agent at rest (`ContextObservation::provider_at_rest`). No provider's hook
/// carries it: the adapter of that provider decodes it into
/// [`HookOutput::reports_provider_rest`], and an adapter or a binary that does not know it reads
/// an unknown event.
pub const PROVIDER_REST_EVENT: &str = "RimzProviderRest";

pub const PROVIDER_PERMISSION_ASK_EVENT: &str = "RimzProviderPermissionAsk";

/// What a provider's rest report ([`PROVIDER_REST_EVENT`]) establishes about its
/// conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProviderRest {
    /// The foreground turn is idle with no background tasks or pending
    /// confirmation, while native subagents may still be running.
    Foreground,
    /// Nothing remains running: the foreground turn is idle with no background
    /// tasks, no pending confirmation, and no live native subagents.
    Complete,
}

impl ProviderRest {
    /// Whether this report proves no background work remains, so a parked turn
    /// can finish.
    pub(super) const fn ends_parked_turn(self) -> bool {
        matches!(self, Self::Complete)
    }
}

pub struct NativeAnswerContext<'a> {
    pub kind: AgentKind,
    pub at: Timestamp,
    pub state: Option<&'a super::AgentState>,
    pub waiting_cleared: bool,
    pub cleared_ask_id: Option<AskId>,
    pub require_ask_id: bool,
}

/// Provider-neutral result of decoding one native hook payload.
#[derive(Debug, PartialEq)]
pub struct HookOutput {
    event: CanonicalHookEvent,
    routing: HookRouting,
    reply: HookReply,
}

#[derive(Debug, PartialEq)]
struct CanonicalHookEvent {
    native_name: String,
    meaning: CanonicalHookMeaning,
    facts: Vec<CanonicalHookFact>,
}

#[derive(Debug, PartialEq)]
enum CanonicalHookFact {
    /// Boxed, like [`Context`](Self::Context): the observation dwarfs every
    /// other fact, so inlining it would size the whole enum — and every
    /// `Vec<CanonicalHookFact>` — to its width.
    Lifecycle(Box<AgentLifecycleObservation>),
    Ask {
        questions: Vec<AskQuestion>,
        total_questions: usize,
        detail: Option<String>,
    },
    NativeAnswers(Vec<AskAnswer>),
    FinalOutput(String),
    PlanBody(String),
    Error(AgentTurnError),
    Context(Box<ContextObservation>),
    ProviderRest(ProviderRest),
    ToolStart(crate::agent_activity::ToolUse),
    NativeSubagentOpener,
    Progress,
    SessionEnded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CanonicalHookMeaning {
    Lifecycle,
    Ask(AskKind),
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum HookReply {
    #[default]
    Silent,
    Json(Value),
}

impl CanonicalHookEvent {
    fn records_progress(&self) -> bool {
        self.facts
            .iter()
            .any(|fact| matches!(fact, CanonicalHookFact::Progress))
    }

    fn ends_session(&self) -> bool {
        self.facts
            .iter()
            .any(|fact| matches!(fact, CanonicalHookFact::SessionEnded))
    }
}

impl HookOutput {
    pub fn new(classified: ClassifiedHook) -> Self {
        let meaning = match (classified.class, classified.ask_kind) {
            (AgentHookClass::AwaitingUser, Some(kind)) => CanonicalHookMeaning::Ask(kind),
            (AgentHookClass::Lifecycle, None) => CanonicalHookMeaning::Lifecycle,
            _ => CanonicalHookMeaning::Unknown,
        };
        Self {
            event: CanonicalHookEvent {
                native_name: classified.event_name,
                meaning,
                facts: Vec::new(),
            },
            routing: HookRouting::default(),
            reply: HookReply::Silent,
        }
    }

    fn with_policy(mut self, hook: Option<&HookEventSpec>) -> Self {
        self.set_policy(
            hook.is_some_and(|hook| hook.progress),
            hook.is_some_and(|hook| hook.session_ended),
        );
        self
    }

    pub fn event_name(&self) -> &str {
        &self.event.native_name
    }

    pub const fn class(&self) -> AgentHookClass {
        match self.event.meaning {
            CanonicalHookMeaning::Lifecycle => AgentHookClass::Lifecycle,
            CanonicalHookMeaning::Ask(_) => AgentHookClass::AwaitingUser,
            CanonicalHookMeaning::Unknown => AgentHookClass::Unknown,
        }
    }

    #[cfg(test)]
    pub(super) const fn ask_kind(&self) -> Option<AskKind> {
        match self.event.meaning {
            CanonicalHookMeaning::Ask(kind) => Some(kind),
            CanonicalHookMeaning::Lifecycle | CanonicalHookMeaning::Unknown => None,
        }
    }

    pub const fn routing(&self) -> &HookRouting {
        &self.routing
    }

    pub fn records_progress(&self) -> bool {
        self.event.records_progress()
    }

    pub fn ends_session(&self) -> bool {
        self.event.ends_session()
    }

    pub fn lifecycle(&self) -> Option<&AgentLifecycleObservation> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::Lifecycle(observation) => Some(&**observation),
            _ => None,
        })
    }

    pub fn take_lifecycle(&mut self) -> Option<AgentLifecycleObservation> {
        let index = self
            .event
            .facts
            .iter()
            .position(|fact| matches!(fact, CanonicalHookFact::Lifecycle(_)))?;
        match self.event.facts.remove(index) {
            CanonicalHookFact::Lifecycle(mut observation) => {
                if let LifecycleSignal::AwaitingInput {
                    kind,
                    detail,
                    extra_questions,
                    plan_excerpt,
                    ..
                } = &mut observation.signal
                {
                    let (questions, total_questions, fallback) = self
                        .event
                        .facts
                        .iter()
                        .find_map(|fact| match fact {
                            CanonicalHookFact::Ask {
                                questions,
                                total_questions,
                                detail,
                            } => Some((questions.as_slice(), *total_questions, detail.as_deref())),
                            _ => None,
                        })
                        .unwrap_or_default();
                    (*detail, *extra_questions) = super::question::summary(
                        questions,
                        total_questions,
                        detail.as_deref(),
                        fallback,
                    );
                    if *kind == AskKind::PlanApproval && plan_excerpt.is_none() {
                        *plan_excerpt = self.plan_body().and_then(super::question::plan_excerpt);
                    }
                }
                Some(*observation)
            }
            _ => unreachable!("matched lifecycle fact"),
        }
    }

    pub fn questions(&self) -> &[AskQuestion] {
        self.event
            .facts
            .iter()
            .find_map(|fact| match fact {
                CanonicalHookFact::Ask { questions, .. } => Some(questions.as_slice()),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn ask_detail(&self) -> Option<&str> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::Ask { detail, .. } => detail.as_deref(),
            _ => None,
        })
    }

    pub fn native_answers(&self) -> Option<&[AskAnswer]> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::NativeAnswers(answers) => Some(answers.as_slice()),
            _ => None,
        })
    }

    pub fn native_answer_entry(
        &self,
        paths: &StatePaths,
        ctx: NativeAnswerContext<'_>,
        is_auto_approved: impl FnOnce(&AskId) -> bool,
    ) -> Option<TranscriptEntry> {
        let answers = self.native_answers()?;
        let answer = crate::transcript::answers_text(answers);
        if answers.is_empty() || answer.is_empty() {
            return None;
        }
        let agent_id = self.event_agent_id()?;

        let open_ask = crate::transcript::latest_open_ask_at(paths, &ctx.kind, agent_id, ctx.at)
            .ok()
            .flatten();
        let ask_id = ctx
            .cleared_ask_id
            .or_else(|| {
                ctx.state
                    .and_then(|state| state.open_ask.as_ref())
                    .map(|ask| ask.id.clone())
            })
            .or_else(|| {
                match crate::transcript::latest_ask_id_at(paths, &ctx.kind, agent_id, ctx.at) {
                    Ok(id) => id,
                    Err(err) => {
                        tracing::debug!(
                            kind = %ctx.kind,
                            agent_id = %agent_id,
                            error = %err,
                            "could not read transcript log for latest ask id"
                        );
                        None
                    }
                }
            });
        if ctx.require_ask_id && ask_id.is_none() {
            return None;
        }
        let awaiting = ctx.waiting_cleared
            || ctx.state.is_some_and(super::AgentState::is_awaiting_input)
            || open_ask.is_some();
        if !awaiting {
            return None;
        }

        let mut entry = TranscriptEntry::new(
            ctx.at,
            ctx.kind,
            agent_id.clone(),
            TranscriptKind::Answer,
            answer,
        );
        let from = if ask_id.as_ref().is_some_and(is_auto_approved) {
            crate::transcript::HARNESS_FROM
        } else {
            crate::transcript::HUMAN_FROM
        };
        entry.from = Some(from.to_owned());
        entry.answers = answers.to_vec();
        entry.id = ask_id;
        Some(entry)
    }

    pub fn final_message(&self) -> Option<&str> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::FinalOutput(message) => Some(message.as_str()),
            _ => None,
        })
    }

    pub(super) fn plan_body(&self) -> Option<&str> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::PlanBody(body) => Some(body.as_str()),
            _ => None,
        })
    }

    pub(super) fn tool_start(&self) -> Option<&crate::agent_activity::ToolUse> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::ToolStart(start) => Some(start),
            _ => None,
        })
    }

    pub(crate) fn tool_activity_change<'a>(
        &'a self,
        signal: Option<&'a LifecycleSignal>,
    ) -> crate::agent_activity::ToolActivityChange<'a> {
        if let Some(tool) = self.tool_start() {
            return crate::agent_activity::ToolActivityChange::Start(tool);
        }
        if self.ends_session() {
            return crate::agent_activity::ToolActivityChange::Clear;
        }
        match signal {
            Some(
                LifecycleSignal::TurnStarted { .. }
                | LifecycleSignal::TurnEnded { .. }
                | LifecycleSignal::TurnInterrupted { .. }
                | LifecycleSignal::Registered
                | LifecycleSignal::Ended
                | LifecycleSignal::Lost
                | LifecycleSignal::ToolUsed { .. },
            ) => crate::agent_activity::ToolActivityChange::Clear,
            _ => crate::agent_activity::ToolActivityChange::Keep,
        }
    }

    /// What this frame reports about the provider resting ([`PROVIDER_REST_EVENT`]), if anything.
    pub(super) fn provider_rest(&self) -> Option<ProviderRest> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::ProviderRest(rest) => Some(*rest),
            _ => None,
        })
    }

    /// Whether this frame is the provider's report that its agent rests ([`PROVIDER_REST_EVENT`]).
    pub fn reports_provider_rest(&self) -> bool {
        self.provider_rest().is_some()
    }

    /// Whether the payload alone shows this hook opens a provider-native subagent's first turn,
    /// though it names no parent: the hook path may then parent the child by its pane.
    pub fn opens_native_subagent(&self) -> bool {
        self.event
            .facts
            .iter()
            .any(|fact| matches!(fact, CanonicalHookFact::NativeSubagentOpener))
    }

    pub fn turn_error(&self) -> Option<&AgentTurnError> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::Error(error) => Some(error),
            _ => None,
        })
    }

    #[cfg(test)]
    pub(super) fn permission_tool(&self) -> Option<&crate::agent_activity::ToolUse> {
        match &self.lifecycle()?.signal {
            LifecycleSignal::AwaitingInput {
                permission_tool, ..
            } => permission_tool.as_ref(),
            _ => None,
        }
    }

    pub(super) fn observed_context(&self) -> Option<&ContextObservation> {
        self.event.facts.iter().find_map(|fact| match fact {
            CanonicalHookFact::Context(context) => Some(&**context),
            _ => None,
        })
    }

    pub fn take_observed_context(&mut self) -> Option<ContextObservation> {
        let index = self
            .event
            .facts
            .iter()
            .position(|fact| matches!(fact, CanonicalHookFact::Context(_)))?;
        match self.event.facts.remove(index) {
            CanonicalHookFact::Context(context) => Some(*context),
            _ => unreachable!("matched context fact"),
        }
    }

    pub const fn reply(&self) -> &HookReply {
        &self.reply
    }

    #[cfg(test)]
    pub(super) fn json_reply(&self) -> Option<&Value> {
        match &self.reply {
            HookReply::Silent => None,
            HookReply::Json(value) => Some(value),
        }
    }

    pub fn event_agent_id(&self) -> Option<&AgentSessionId> {
        self.lifecycle()
            .and_then(|observation| observation.agent_id.as_ref())
            .or_else(|| self.routing.event_agent_id())
    }

    pub fn context_agent_id(&self) -> Option<&AgentSessionId> {
        self.observed_context()
            .map(|observation| &observation.agent_id)
            .or_else(|| self.routing.context_agent_id())
    }

    pub fn worktree_path(&self) -> Option<&str> {
        self.lifecycle()
            .and_then(|observation| observation.worktree_path.as_deref())
            .or_else(|| self.routing.worktree_path())
    }

    pub(super) fn set_routing(&mut self, routing: HookRouting) {
        self.routing = routing;
    }

    pub(super) fn set_tool_start(&mut self, start: Option<crate::agent_activity::ToolUse>) {
        self.event
            .facts
            .retain(|fact| !matches!(fact, CanonicalHookFact::ToolStart(_)));
        if let Some(start) = start {
            self.event.facts.push(CanonicalHookFact::ToolStart(start));
        }
    }

    pub(super) fn set_ask(&mut self, questions: Vec<AskQuestion>, detail: Option<String>) {
        let total_questions = questions.len();
        self.set_ask_with_total(questions, total_questions, detail);
    }

    pub(super) fn set_ask_with_total(
        &mut self,
        questions: Vec<AskQuestion>,
        total_questions: usize,
        detail: Option<String>,
    ) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::Ask { .. }),
            Some(CanonicalHookFact::Ask {
                questions,
                total_questions,
                detail,
            }),
        );
    }

    pub(super) fn set_native_answers(&mut self, answers: Option<Vec<AskAnswer>>) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::NativeAnswers(_)),
            answers.map(CanonicalHookFact::NativeAnswers),
        );
    }

    pub(super) fn set_final_message(&mut self, message: Option<String>) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::FinalOutput(_)),
            message.map(CanonicalHookFact::FinalOutput),
        );
    }

    pub(super) fn set_plan_body(&mut self, body: Option<String>) {
        let normalized = body
            .as_deref()
            .and_then(super::question::normalize_plan_body);
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::PlanBody(_)),
            normalized.map(CanonicalHookFact::PlanBody),
        );
    }

    pub(super) fn set_turn_error(&mut self, error: Option<AgentTurnError>) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::Error(_)),
            error.map(CanonicalHookFact::Error),
        );
    }

    pub(super) fn set_observed_context(&mut self, context: Option<ContextObservation>) {
        let context = context.filter(|observation| {
            self.routing
                .context_agent_id()
                .is_none_or(|agent_id| agent_id == &observation.agent_id)
        });
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::Context(_)),
            context.map(|context| CanonicalHookFact::Context(Box::new(context))),
        );
    }

    pub(super) fn set_provider_rest(&mut self, rest: ProviderRest) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::ProviderRest(_)),
            Some(CanonicalHookFact::ProviderRest(rest)),
        );
    }

    pub(super) fn set_native_subagent_opener(&mut self) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::NativeSubagentOpener),
            Some(CanonicalHookFact::NativeSubagentOpener),
        );
    }

    pub(super) fn set_reply(&mut self, reply: HookReply) {
        self.reply = reply;
    }

    pub(super) fn merge_reply_object(&mut self, fields: impl IntoIterator<Item = (String, Value)>) {
        match &mut self.reply {
            HookReply::Silent => {
                self.reply = HookReply::Json(Value::Object(fields.into_iter().collect()))
            }
            HookReply::Json(Value::Object(reply)) => reply.extend(fields),
            // Context-capable adapters emit object replies, never JSON scalars or arrays.
            HookReply::Json(_) => unreachable!("hook context requires an object reply"),
        }
    }

    pub(super) fn attach_lifecycle(&mut self, observation: AgentLifecycleObservation) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::Lifecycle(_)),
            Some(CanonicalHookFact::Lifecycle(Box::new(observation))),
        );
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn update_lifecycle(&mut self, update: impl FnOnce(&mut AgentLifecycleObservation)) {
        if let Some(observation) = self.event.facts.iter_mut().find_map(|fact| match fact {
            CanonicalHookFact::Lifecycle(observation) => Some(&mut **observation),
            _ => None,
        }) {
            update(observation);
        }
    }

    pub(super) fn set_policy(&mut self, progress: bool, session_ended: bool) {
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::Progress),
            progress.then_some(CanonicalHookFact::Progress),
        );
        self.replace_fact(
            |fact| matches!(fact, CanonicalHookFact::SessionEnded),
            session_ended.then_some(CanonicalHookFact::SessionEnded),
        );
    }

    fn replace_fact(
        &mut self,
        matches: impl Fn(&CanonicalHookFact) -> bool,
        replacement: Option<CanonicalHookFact>,
    ) {
        self.event.facts.retain(|fact| !matches(fact));
        if let Some(fact) = replacement {
            self.event.facts.push(fact);
        }
    }
}

/// Stable routing stamped before provider lifecycle identity is resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookRouting {
    root_agent_id: Option<AgentSessionId>,
    event: EventRouting,
    worktree_path: Option<String>,
    server_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum EventRouting {
    #[default]
    Root,
    Override(Option<AgentSessionId>),
}

impl HookRouting {
    pub(super) fn session(agent_id: Option<AgentSessionId>) -> Self {
        Self {
            root_agent_id: agent_id,
            ..Self::default()
        }
    }

    pub(super) fn split(
        event_agent_id: Option<AgentSessionId>,
        context_agent_id: Option<AgentSessionId>,
    ) -> Self {
        let event = if event_agent_id == context_agent_id {
            EventRouting::Root
        } else {
            EventRouting::Override(event_agent_id)
        };
        Self {
            root_agent_id: context_agent_id,
            event,
            ..Self::default()
        }
    }

    pub(super) fn with_worktree(mut self, worktree_path: Option<String>) -> Self {
        self.worktree_path = worktree_path;
        self
    }

    pub(super) fn with_server_url(mut self, server_url: Option<String>) -> Self {
        self.server_url = server_url;
        self
    }

    pub(super) fn event_agent_id(&self) -> Option<&AgentSessionId> {
        match &self.event {
            EventRouting::Root => self.root_agent_id.as_ref(),
            EventRouting::Override(agent_id) => agent_id.as_ref(),
        }
    }

    pub fn context_agent_id(&self) -> Option<&AgentSessionId> {
        self.root_agent_id.as_ref()
    }

    pub fn worktree_path(&self) -> Option<&str> {
        self.worktree_path.as_deref()
    }

    pub fn server_url(&self) -> Option<&str> {
        self.server_url.as_deref()
    }
}

/// One installed managed hook and its classification policy.
#[derive(Clone, Copy, Debug)]
pub(super) struct HookEventSpec {
    pub(crate) event: &'static str,
    pub(crate) matcher: Option<&'static str>,
    pub(crate) lifecycle_fallback: bool,
    pub(crate) synchronous: bool,
    pub(super) timeout_secs: Option<i64>,
    pub(super) required_for_preflight: bool,
    progress: bool,
    session_ended: bool,
    #[cfg(test)]
    pub(crate) test_payload: &'static str,
    #[cfg(test)]
    pub(crate) test_ask: Option<AskKind>,
}

impl HookEventSpec {
    pub(super) const fn lifecycle(event: &'static str, _test_payload: &'static str) -> Self {
        Self {
            event,
            matcher: None,
            lifecycle_fallback: true,
            synchronous: false,
            timeout_secs: None,
            required_for_preflight: true,
            progress: false,
            session_ended: false,
            #[cfg(test)]
            test_payload: _test_payload,
            #[cfg(test)]
            test_ask: None,
        }
    }

    pub(super) const fn blocking(
        event: &'static str,
        _test_payload: &'static str,
        _test_ask: AskKind,
    ) -> Self {
        Self {
            event,
            matcher: None,
            lifecycle_fallback: false,
            synchronous: false,
            timeout_secs: None,
            required_for_preflight: true,
            progress: false,
            session_ended: false,
            #[cfg(test)]
            test_payload: _test_payload,
            #[cfg(test)]
            test_ask: Some(_test_ask),
        }
    }

    pub(super) const fn with_matcher(mut self, matcher: &'static str) -> Self {
        self.matcher = Some(matcher);
        self
    }

    pub(super) const fn synchronous(mut self) -> Self {
        self.synchronous = true;
        self
    }

    pub(super) const fn with_timeout(mut self, timeout_secs: i64) -> Self {
        self.timeout_secs = Some(timeout_secs);
        self
    }

    pub(super) const fn optional_for_preflight(mut self) -> Self {
        self.required_for_preflight = false;
        self
    }

    pub(super) const fn with_lifecycle_fallback(mut self) -> Self {
        self.lifecycle_fallback = true;
        self
    }

    pub(super) const fn progress(mut self) -> Self {
        self.progress = true;
        self
    }

    pub(super) const fn session_ended(mut self) -> Self {
        self.session_ended = true;
        self
    }

    #[cfg(test)]
    fn expected_class(self) -> AgentHookClass {
        if self.test_ask.is_some() {
            AgentHookClass::AwaitingUser
        } else if self.lifecycle_fallback {
            AgentHookClass::Lifecycle
        } else {
            AgentHookClass::Unknown
        }
    }
}

#[cfg(test)]
pub(super) const fn catalog_event_name_array<const N: usize>(
    hooks: &[HookEventSpec; N],
) -> [&'static str; N] {
    let mut names = [""; N];
    let mut index = 0;
    while index < N {
        names[index] = hooks[index].event;
        index += 1;
    }
    names
}

#[cfg(test)]
pub(super) fn catalog_classification_corpus(
    hooks: &[HookEventSpec],
) -> Vec<super::ClassificationSample> {
    hooks.iter().map(classification_sample).collect()
}

#[cfg(test)]
pub(super) fn classification_sample(hook: &HookEventSpec) -> super::ClassificationSample {
    super::ClassificationSample::new(
        hook.event,
        serde_json::from_str(hook.test_payload).expect("valid catalog payload"),
        hook.expected_class(),
        hook.test_ask,
    )
}

pub(super) fn decode_catalog_hook<'a>(
    hooks: impl IntoIterator<Item = &'a HookEventSpec>,
    event_name: &str,
    ask_kind: Option<AskKind>,
) -> HookOutput {
    let hook = hooks.into_iter().find(|hook| hook.event == event_name);
    HookOutput::new(classify_catalog_entry(hook, event_name, ask_kind)).with_policy(hook)
}

fn classify_catalog_entry(
    hook: Option<&HookEventSpec>,
    event_name: &str,
    ask_kind: Option<AskKind>,
) -> ClassifiedHook {
    let class = if ask_kind.is_some() {
        AgentHookClass::AwaitingUser
    } else if hook.is_some_and(|hook| hook.lifecycle_fallback) {
        AgentHookClass::Lifecycle
    } else {
        AgentHookClass::Unknown
    };
    ClassifiedHook {
        class,
        ask_kind,
        event_name: event_name.to_owned(),
    }
}

/// `source` field on `SessionStart` events, shared by both adapters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub(super) enum SessionSource {
    #[default]
    Startup,
    Resume,
    Clear,
    New,
    Compact,
    Fork,
    #[serde(other)]
    Unknown,
}

impl SessionSource {
    /// Map a `SessionStart` source to its lifecycle signal when `compact` is
    /// the provider's only compaction-end signal (or never emitted).
    pub(super) fn session_start_signal(&self) -> LifecycleSignal {
        self.session_start_signal_inner(false)
    }

    /// Map a `SessionStart` source when the provider also emits a dedicated
    /// `PostCompact` completion hook: `compact` marks `echo: true` so it lowers
    /// an open head and seeds a continuation row without counting or retiring.
    pub(super) fn session_start_compaction_echo(&self) -> LifecycleSignal {
        self.session_start_signal_inner(true)
    }

    fn session_start_signal_inner(&self, echo: bool) -> LifecycleSignal {
        match self {
            Self::Compact => LifecycleSignal::CompactionEnded {
                auto: None,
                failed: false,
                echo,
            },
            _ => LifecycleSignal::Registered,
        }
    }
}

/// `trigger` field on `PreCompact` and `PostCompact` events.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub(super) enum CompactTrigger {
    Manual,
    Auto,
    #[default]
    #[serde(other)]
    Unknown,
}

impl CompactTrigger {
    pub(super) const fn auto_flag(&self) -> Option<bool> {
        match self {
            Self::Manual => Some(false),
            Self::Auto => Some(true),
            Self::Unknown => None,
        }
    }
}

/// Universal fields present on every hook event from both adapters. Embedded
/// via `#[serde(flatten)]` in each adapter's per-event common struct.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct HookEventCommon {
    pub session_id: Option<String>,
}

/// One entry in the `background_tasks` (`backgroundTasks` on Grok) array on a
/// Claude, Qwen, or Grok `Stop` payload (Claude Code v2.1.145+, Grok Build
/// 2.0.x). An entry whose `status` is not `completed` or `failed` is
/// considered in-flight, which keeps the turn alive.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct BackgroundTask {
    pub id: Option<String>,
    /// `shell`, `subagent`, `monitor`, ...; absent on older builds.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub command: Option<String>,
}

impl BackgroundTask {
    pub(in crate::agents) fn is_pending(&self) -> bool {
        self.status
            .as_deref()
            .is_none_or(|status| !matches!(status, "completed" | "failed"))
    }

    /// The shell this task is, when it is one. A typeless entry from an older
    /// build counts as a shell only when it carries a command.
    pub(in crate::agents) fn as_shell(&self, started_at: Timestamp) -> Option<BackgroundShell> {
        let is_shell = match self.kind.as_deref() {
            Some(kind) => kind == "shell",
            None => self.command.is_some(),
        };
        let id = self.id.as_deref().filter(|id| !id.is_empty())?;
        is_shell.then(|| BackgroundShell {
            id: id.to_owned(),
            command: self.command.clone(),
            description: self.description.clone(),
            started_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn hook_payloads_parse_unknown_values_and_sparse_objects() {
        // Enums fall back to Unknown for unrecognised upstream values.
        let compact: SessionSource = serde_json::from_str(r#""compact""#).unwrap();
        assert_eq!(compact, SessionSource::Compact);
        let fork: SessionSource = serde_json::from_str(r#""fork""#).unwrap();
        assert_eq!(fork, SessionSource::Fork);
        let unknown: SessionSource = serde_json::from_str(r#""brandNewSource""#).unwrap();
        assert_eq!(unknown, SessionSource::Unknown);
        let auto: CompactTrigger = serde_json::from_str(r#""auto""#).unwrap();
        assert_eq!(auto, CompactTrigger::Auto);
        let unknown: CompactTrigger = serde_json::from_str(r#""future""#).unwrap();
        assert_eq!(unknown, CompactTrigger::Unknown);
        assert_eq!(CompactTrigger::default(), CompactTrigger::Unknown);

        // Structs deserialize sparse payloads — including unknown fields — cleanly.
        let c: HookEventCommon = serde_json::from_value(json!({})).unwrap();
        assert!(c.session_id.is_none());
        let c: HookEventCommon = serde_json::from_value(json!({
            "session_id": "s1",
            "future_field": {"nested": 1}
        }))
        .unwrap();
        assert_eq!(c.session_id.as_deref(), Some("s1"));
        let t: BackgroundTask = serde_json::from_value(json!({})).unwrap();
        assert!(t.id.is_none());
        assert!(t.status.is_none());
    }

    #[test]
    fn session_start_source_maps_to_one_lifecycle_rule() {
        let new: SessionSource = serde_json::from_str(r#""new""#).unwrap();
        assert_ne!(new, SessionSource::Unknown);
        for (source, signal, echo_signal) in [
            (
                new,
                LifecycleSignal::Registered,
                LifecycleSignal::Registered,
            ),
            (
                SessionSource::Startup,
                LifecycleSignal::Registered,
                LifecycleSignal::Registered,
            ),
            (
                SessionSource::Resume,
                LifecycleSignal::Registered,
                LifecycleSignal::Registered,
            ),
            (
                SessionSource::Clear,
                LifecycleSignal::Registered,
                LifecycleSignal::Registered,
            ),
            (
                SessionSource::Compact,
                LifecycleSignal::CompactionEnded {
                    auto: None,
                    failed: false,
                    echo: false,
                },
                LifecycleSignal::CompactionEnded {
                    auto: None,
                    failed: false,
                    echo: true,
                },
            ),
            (
                SessionSource::Fork,
                LifecycleSignal::Registered,
                LifecycleSignal::Registered,
            ),
            (
                SessionSource::Unknown,
                LifecycleSignal::Registered,
                LifecycleSignal::Registered,
            ),
        ] {
            assert_eq!(source.session_start_signal(), signal);
            assert_eq!(source.session_start_compaction_echo(), echo_signal);
        }
    }

    #[test]
    fn hook_catalog_records_derive_policy_and_event_names() {
        const HOOKS: [HookEventSpec; 4] = [
            HookEventSpec::lifecycle("Start", r#"{}"#).progress(),
            HookEventSpec::blocking("Ask", r#"{}"#, AskKind::Question).synchronous(),
            HookEventSpec::blocking("Permission", r#"{}"#, AskKind::Permission)
                .with_matcher("shell")
                .synchronous()
                .with_lifecycle_fallback(),
            HookEventSpec::lifecycle("Stop", r#"{}"#)
                .with_matcher("done")
                .session_ended(),
        ];
        const NAMES: [&str; 4] = catalog_event_name_array(&HOOKS);

        assert_eq!(NAMES, ["Start", "Ask", "Permission", "Stop"]);
        assert_eq!(HOOKS[1].matcher, None);
        assert!(HOOKS[1].synchronous);
        assert_eq!(HOOKS[2].matcher, Some("shell"));
        assert!(HOOKS[2].lifecycle_fallback);
        assert_eq!(HOOKS[3].matcher, Some("done"));

        let samples = catalog_classification_corpus(&HOOKS);
        assert_eq!(samples[0].expected.class, AgentHookClass::Lifecycle);
        assert_eq!(samples[1].expected.class, AgentHookClass::AwaitingUser);
        assert_eq!(samples[2].expected.class, AgentHookClass::AwaitingUser);
        assert_eq!(samples[2].expected.ask_kind, Some(AskKind::Permission));

        let start = decode_catalog_hook(&HOOKS, "Start", None);
        assert!(start.records_progress());
        assert!(!start.ends_session());
        let stop = decode_catalog_hook(&HOOKS, "Stop", None);
        assert!(!stop.records_progress());
        assert!(stop.ends_session());
        assert_eq!(
            decode_catalog_hook(&HOOKS, "Unknown", None).class(),
            AgentHookClass::Unknown
        );
    }

    #[test]
    fn lifecycle_attachment_preserves_root_routing_and_promotes_event_identity() {
        let mut decoded = HookOutput::new(ClassifiedHook {
            class: AgentHookClass::Lifecycle,
            ask_kind: None,
            event_name: "SubagentStop".to_owned(),
        });
        decoded.set_routing(
            HookRouting::split(Some("root-event".into()), Some("root-context".into()))
                .with_worktree(Some("/root/worktree".to_owned()))
                .with_server_url(Some("http://localhost".to_owned())),
        );
        let mut observation = AgentLifecycleObservation::new(
            Some(crate::ids::AgentSessionId::from("child")),
            super::super::LifecycleSignal::SubagentStopped { errored: false },
        );
        observation.parent_agent_id = Some(crate::ids::AgentSessionId::from("root"));
        observation.worktree_path = Some("/child/worktree".to_owned());
        decoded.attach_lifecycle(observation);

        assert_eq!(
            decoded.event_agent_id().map(AgentSessionId::as_str),
            Some("child")
        );
        assert_eq!(
            decoded.context_agent_id().map(AgentSessionId::as_str),
            Some("root-context")
        );
        assert_eq!(decoded.worktree_path(), Some("/child/worktree"));
        assert_eq!(decoded.routing().server_url(), Some("http://localhost"));
    }

    #[test]
    fn lifecycle_attachment_keeps_routing_fallbacks_and_lifecycle_less_routing() {
        let classified = ClassifiedHook {
            class: AgentHookClass::Lifecycle,
            ask_kind: None,
            event_name: "Context".to_owned(),
        };
        let mut decoded = HookOutput::new(classified.clone());
        decoded.set_routing(
            HookRouting::split(Some("root".into()), Some("context".into()))
                .with_worktree(Some("/fallback".to_owned())),
        );
        assert!(decoded.lifecycle().is_none());
        assert_eq!(
            decoded.event_agent_id().map(AgentSessionId::as_str),
            Some("root")
        );
        assert_eq!(
            decoded.context_agent_id().map(AgentSessionId::as_str),
            Some("context")
        );

        let mut attached = HookOutput::new(classified);
        attached.set_routing(decoded.routing().clone());
        attached.attach_lifecycle(AgentLifecycleObservation::new(
            None,
            super::super::LifecycleSignal::TurnStarted { turn_id: None },
        ));
        assert_eq!(
            attached.event_agent_id().map(AgentSessionId::as_str),
            Some("root")
        );
        assert_eq!(attached.worktree_path(), Some("/fallback"));
    }
}
