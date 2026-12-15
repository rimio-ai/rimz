use super::*;
use rimz::agents::AskKind;
use rimz::transcript::{
    AskOption, AskQuestion, TranscriptEntry, TranscriptKind, has_recent_answer,
};

#[test]
fn has_answer_never_opens_expired_buckets() {
    let root = tempfile::tempdir().unwrap();
    let paths = rimz::StatePaths::under(
        rimz::WorkspaceId::from_project_root(root.path()),
        root.path(),
    )
    .unwrap();
    let id = AskId::parse("ask_0123456789abcdef").unwrap();
    let mut answer = TranscriptEntry::new(
        jiff::Timestamp::now(),
        rimz::ids::AgentKind::new_unchecked("claude"),
        rimz::ids::AgentSessionId::from("sess-1"),
        TranscriptKind::Answer,
        "safe".to_owned(),
    );
    answer.id = Some(id.clone());
    rimz::transcript::append(&paths, &answer).unwrap();
    std::fs::create_dir(paths.transcript_dir.join("1970-01-01.jsonl")).unwrap();
    assert!(has_recent_answer(&paths, &id).is_ok_and(|answered| answered));
}

fn question(multi_select: bool) -> AskQuestion {
    AskQuestion {
        question: "Choose?".to_owned(),
        options: vec![
            AskOption::from("safe".to_owned()),
            AskOption::from("fast".to_owned()),
        ],
        multi_select,
        has_option_previews: false,
    }
}

#[test]
fn selectors_accept_indices_labels_and_multiselect() {
    let single = question(false);
    let multi = question(true);
    fn picks<'a>(q: &'a AskQuestion, indices: &[usize]) -> Vec<OptionRef<'a>> {
        indices
            .iter()
            .map(|&index| OptionRef::from_question(q, index).unwrap())
            .collect()
    }

    assert_eq!(
        resolve_selector("1", &single).unwrap(),
        OptionRef::from_question(&single, 0).unwrap()
    );
    assert_eq!(
        resolve_selector("FAST", &single).unwrap(),
        OptionRef::from_question(&single, 1).unwrap()
    );
    assert!(
        resolve_selector("3", &single)
            .unwrap_err()
            .contains("out of range")
    );

    let reply = validate_reply(&multi, picks(&multi, &[0, 1]), None, None).unwrap();
    assert_eq!(reply.picks(), picks(&multi, &[0, 1]).as_slice());
    assert!(
        validate_reply(&single, picks(&single, &[0, 1]), None, None)
            .unwrap_err()
            .contains("single-select")
    );
    assert!(
        validate_reply(&multi, picks(&multi, &[0, 0]), None, None)
            .unwrap_err()
            .contains("only once")
    );
}

#[test]
fn structured_answers_require_one_object_per_question() {
    let questions = vec![question(false), question(true)];
    let error = normalize_json_answers(
        &[JsonAnswer {
            pick: vec![JsonPick::Label("safe".to_owned())],
            text: None,
        }],
        &questions,
        None,
    )
    .unwrap_err();
    assert!(error.contains("expected 2 JSON answer objects"));
}

#[test]
fn label_resolution_rejects_case_insensitive_ambiguity() {
    let q = AskQuestion {
        question: "Choose?".to_owned(),
        options: vec![
            AskOption::from("Safe".to_owned()),
            AskOption::from("safe".to_owned()),
        ],
        multi_select: false,
        has_option_previews: false,
    };
    assert!(
        resolve_selector("SAFE", &q)
            .unwrap_err()
            .contains("ambiguous")
    );
}

#[test]
fn ask_id_resolution_includes_waiting_subagents_in_every_scope() {
    let now = jiff::Timestamp::from_second(1_000).unwrap();
    let ask_id = AskId::parse("ask_0123456789abcdef").unwrap();
    let mut child = rimz::testkit::agent_state("codex", "child", now);
    child.status = rimz::agents::AgentStatus::Waiting;
    child.waiting_since = Some(now);
    child.parent_agent_id = Some(rimz::ids::AgentSessionId::from("parent"));
    child.open_ask = Some(rimz::agents::OpenAsk {
        extra_questions: 0,
        id: ask_id.clone(),
        kind: AskKind::Question,
        detail: None,
        native_key: Some("native-ask".to_owned()),
        since: now,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-ask")),
        vec![child],
        now,
    );

    for token in ["ask_0123456789abcdef", "ask_89abcdef"] {
        let token = rimz::ids::AskToken::parse(token).unwrap();
        let (agent, found) = crate::cli::find_open_ask(&snapshot, &token).unwrap();
        assert_eq!(agent.agent_id.as_str(), "child");
        assert_eq!(found.as_ref(), Some(&ask_id));
    }
}
