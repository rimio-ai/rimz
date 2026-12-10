//! Provider-neutral materialization of an agent's current actionable ask.
//!
//! [`AgentState::actionable_asks`] supplies current identities and summaries. Structured
//! questions and the agent's ask-time message join from RimZ transcript state
//! only by exact ask ID; adapter-owned safe options supply the fallback shape.
//! Raised questions materialize directly from their attached attention record.

use crate::agents::{AgentErr, AgentState, AskDelivery, AskKind, OpenAsk, definition_by_kind};
use crate::disk::paths::StatePaths;
use crate::transcript::{
    AskQuestion, TranscriptKind, TranscriptLogErr, latest_open_ask, read_since, recent_floor,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskRoute {
    Shell,
    Pane,
    AsyncPane,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenAskDetail {
    pub open: OpenAsk,
    pub delivery: AskDelivery,
    pub context: Option<String>,
    pub raised_by: Option<String>,
    pub questions: Vec<AskQuestion>,
    pub route: AskRoute,
    pub pane_actions: Option<&'static str>,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenAskReadErr {
    #[error(transparent)]
    Adapter(#[from] AgentErr),
    #[error(transparent)]
    Transcript(#[from] TranscriptLogErr),
}

pub fn read_open_ask(
    paths: &StatePaths,
    agent: &AgentState,
    ask_id: Option<&crate::ids::AskId>,
) -> Result<Option<OpenAskDetail>, OpenAskReadErr> {
    let Some((open, delivery)) = agent
        .actionable_asks()
        .find(|(ask, _)| ask_id.is_none_or(|id| &ask.id == id))
    else {
        return Ok(None);
    };
    if delivery == AskDelivery::Raised {
        // actionable_asks yields Raised only from this attached record.
        let raised = agent
            .raised_ask
            .as_ref()
            .expect("actionable raised ask has its record");
        return Ok(Some(OpenAskDetail {
            questions: vec![AskQuestion {
                question: open.detail.clone().unwrap_or_default(),
                options: Vec::new(),
                multi_select: false,
                has_option_previews: false,
            }],
            context: raised.text.clone(),
            raised_by: raised.raised_by.clone(),
            open,
            delivery,
            route: AskRoute::Shell,
            pane_actions: None,
        }));
    }
    let adapter = definition_by_kind(agent.kind.as_str())?;
    let (questions, context) = match open.kind {
        AskKind::Question | AskKind::PlanApproval => {
            let entry = if delivery == AskDelivery::Async {
                read_since(paths, recent_floor())?
                    .entries
                    .into_iter()
                    .rev()
                    .find(|entry| {
                        entry.entry == TranscriptKind::Ask
                            && entry.kind == agent.kind
                            && entry.agent_id == agent.agent_id
                            && entry.id.as_ref() == Some(&open.id)
                    })
            } else {
                latest_open_ask(paths, &agent.kind, &agent.agent_id)?
                    .filter(|entry| entry.id.as_ref() == Some(&open.id))
            };
            entry
                .map(|entry| {
                    let context = entry.text.trim();
                    (
                        entry.questions,
                        (!context.is_empty()).then(|| context.to_owned()),
                    )
                })
                .unwrap_or_else(|| (synthetic_questions(&open, adapter), None))
        }
        AskKind::Permission | AskKind::DiffReview => (synthetic_questions(&open, adapter), None),
    };
    let (route, pane_actions) = if delivery == AskDelivery::Async {
        (AskRoute::AsyncPane, None)
    } else {
        let answers = adapter.answer_actions();
        let route = if !answers.supports(open.kind)
            || (matches!(open.kind, AskKind::Permission | AskKind::PlanApproval)
                && questions
                    .first()
                    .is_none_or(|question| question.options.is_empty()))
        {
            AskRoute::Pane
        } else {
            AskRoute::Shell
        };
        (route, answers.pane_actions(open.kind))
    };
    Ok(Some(OpenAskDetail {
        open,
        delivery,
        context,
        raised_by: None,
        questions,
        route,
        pane_actions,
    }))
}

fn synthetic_questions(
    open: &OpenAsk,
    adapter: &crate::agents::AgentDefinition,
) -> Vec<AskQuestion> {
    vec![AskQuestion {
        question: open
            .detail
            .as_deref()
            .unwrap_or_else(|| open.kind.short_label())
            .to_owned(),
        options: adapter.answer_actions().options(open.kind),
        multi_select: false,
        has_option_previews: false,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raised_asks_materialize_without_a_native_adapter_or_transcript() {
        let root = tempfile::tempdir().unwrap();
        let paths = StatePaths::under(
            crate::ids::WorkspaceId::from_project_root(root.path()),
            root.path(),
        )
        .unwrap();
        let mut agent = AgentState::stub(
            "unregistered",
            "raised",
            crate::agents::AgentStatus::Running,
        );
        let raised_at = jiff::Timestamp::UNIX_EPOCH;
        let opened_at = jiff::Timestamp::from_second(1).unwrap();
        let id = crate::ids::AskId::new();
        agent.raised_ask = Some(crate::agents::state::RaisedAsk {
            ask_id: id.clone(),
            state: crate::agents::state::RaisedAskState::Open,
            raised_at,
            basis_at: raised_at,
            opened_at: Some(opened_at),
            raised_by: Some("@lead".into()),
            text: Some("Ready. Which one?\nFull context.".into()),
            brief: Some("Ship safe? Or fast?".into()),
        });
        assert_eq!(agent.actionable_asks().count(), 1);
        assert!(!agent.is_awaiting_input());
        let detail = read_open_ask(&paths, &agent, Some(&id)).unwrap().unwrap();
        assert_eq!(detail.delivery.label(), "raised");
        assert_eq!(detail.route, AskRoute::Shell);
        assert_eq!(detail.open.kind, AskKind::Question);
        assert_eq!(detail.open.detail.as_deref(), Some("Ship safe? Or fast?"));
        assert_eq!(detail.open.since, opened_at);
        assert_eq!(
            detail.context.as_deref(),
            Some("Ready. Which one?\nFull context.")
        );
        assert!(detail.questions[0].options.is_empty());
    }

    #[test]
    fn async_ask_never_opens_expired_buckets() {
        let root = tempfile::tempdir().unwrap();
        let paths = StatePaths::under(
            crate::ids::WorkspaceId::from_project_root(root.path()),
            root.path(),
        )
        .unwrap();
        let mut agent = AgentState::stub("opencode", "session", crate::agents::AgentStatus::Idle);
        let id = crate::ids::AskId::parse("ask_0123456789abcdef").unwrap();
        agent.queued_asks.push(crate::agents::QueuedAsk {
            id: id.clone(),
            detail: "Question?".to_owned(),
            native_key: "question".to_owned(),
            since: agent.last_activity,
        });
        let mut ask = crate::transcript::TranscriptEntry::new(
            jiff::Timestamp::now(),
            agent.kind.clone(),
            agent.agent_id.clone(),
            TranscriptKind::Ask,
            "recorded context".to_owned(),
        );
        ask.id = Some(id);
        crate::transcript::append(&paths, &ask).unwrap();
        assert_eq!(
            read_open_ask(&paths, &agent, None)
                .unwrap()
                .unwrap()
                .context
                .as_deref(),
            Some("recorded context")
        );
        std::fs::create_dir(paths.transcript_dir.join("1970-01-01.jsonl")).unwrap();
        assert!(read_open_ask(&paths, &agent, None).is_ok_and(|detail| {
            detail.is_some_and(|detail| detail.context.as_deref() == Some("recorded context"))
        }));
    }

    fn detail(provider: &str, kind: AskKind, asynchronous: bool) -> OpenAskDetail {
        let root = tempfile::tempdir().unwrap();
        let workspace = crate::ids::WorkspaceId::from_project_root(root.path());
        let paths = StatePaths::under(workspace, root.path()).unwrap();
        let mut agent = AgentState::stub(provider, "session", crate::agents::AgentStatus::Waiting);
        agent.waiting_since = Some(agent.last_activity);
        agent.open_ask = Some(OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
            kind,
            detail: None,
            native_key: None,
            since: agent.last_activity,
            granted_mode: None,
        });
        if asynchronous {
            let open = agent.open_ask.take().unwrap();
            agent.queued_asks.push(crate::agents::QueuedAsk {
                id: open.id,
                detail: "Question?".to_owned(),
                native_key: "question".to_owned(),
                since: open.since,
            });
        }
        read_open_ask(&paths, &agent, None).unwrap().unwrap()
    }

    #[test]
    fn codex_permission_routes_to_pane() {
        assert_eq!(
            detail("codex", AskKind::Permission, false).route,
            AskRoute::Pane
        );
    }

    #[test]
    fn grok_diff_review_routes_to_pane_with_synthetic_label() {
        let root = tempfile::tempdir().unwrap();
        let workspace = crate::ids::WorkspaceId::from_project_root(root.path());
        let paths = StatePaths::under(workspace, root.path()).unwrap();
        let mut agent = AgentState::stub("grok", "session", crate::agents::AgentStatus::Waiting);
        agent.waiting_since = Some(agent.last_activity);
        agent.open_ask = Some(OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
            kind: AskKind::DiffReview,
            detail: Some("Diff review requested".to_owned()),
            native_key: Some("prompt-1".to_owned()),
            since: agent.last_activity,
            granted_mode: None,
        });
        let ask = read_open_ask(&paths, &agent, None).unwrap().unwrap();
        assert_eq!(ask.route, AskRoute::Pane);
        assert_eq!(ask.pane_actions, None);
        assert_eq!(ask.open.kind, AskKind::DiffReview);
        assert_eq!(ask.questions.len(), 1);
        assert_eq!(ask.questions[0].question, "Diff review requested");
        assert!(ask.questions[0].options.is_empty());
    }

    #[test]
    fn registered_adapter_without_planner_routes_to_pane() {
        assert_eq!(
            detail("qwen", AskKind::Question, false).route,
            AskRoute::Pane
        );
    }

    #[test]
    fn async_question_routes_to_async_pane() {
        assert_eq!(
            detail("codex", AskKind::Question, true).route,
            AskRoute::AsyncPane
        );
    }

    #[test]
    fn claude_permission_is_shell_answerable_with_pane_actions() {
        let ask = detail("claude", AskKind::Permission, false);
        assert_eq!(ask.route, AskRoute::Shell);
        assert_eq!(ask.pane_actions, Some("deny and persistent grants"));
    }

    #[test]
    fn codex_plan_is_shell_answerable_with_pane_actions() {
        let ask = detail("codex", AskKind::PlanApproval, false);
        assert_eq!(ask.route, AskRoute::Shell);
        assert_eq!(
            ask.pane_actions,
            Some("keep-planning, clear-context implementation, and refinement")
        );
    }

    #[test]
    fn pi_extension_dialog_routes_to_shell_with_zero_option_question() {
        let root = tempfile::tempdir().unwrap();
        let workspace = crate::ids::WorkspaceId::from_project_root(root.path());
        let paths = StatePaths::under(workspace, root.path()).unwrap();
        let mut agent = AgentState::stub("pi", "session", crate::agents::AgentStatus::Waiting);
        agent.waiting_since = Some(agent.last_activity);
        agent.open_ask = Some(OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
            kind: AskKind::Question,
            detail: Some("Allow rm -rf build?".to_owned()),
            native_key: Some("ui_prompt:1".to_owned()),
            since: agent.last_activity,
            granted_mode: None,
        });
        let ask = read_open_ask(&paths, &agent, None).unwrap().unwrap();
        assert_eq!(ask.route, AskRoute::Shell);
        assert_eq!(ask.pane_actions, None);
        assert_eq!(ask.questions.len(), 1);
        assert_eq!(ask.questions[0].question, "Allow rm -rf build?");
        assert!(ask.questions[0].options.is_empty());
    }
}
