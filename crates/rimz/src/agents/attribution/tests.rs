use serde_json::json;
use std::io::Write as _;

use super::*;

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).expect("test timestamp")
}

fn agent(path: &Path, id: &str, kind: &str, registered: i64) -> AgentState {
    serde_json::from_value(json!({
        "agent_id": id,
        "kind": kind,
        "status": "idle",
        "phase": "idle",
        "pane": null,
        "worktree_path": path,
        "worktree_branch": "feature",
        "task": null,
        "model": "model",
        "effort": "high",
        "last_seen": at(registered + 10),
        "last_activity": at(registered + 10),
        "registered_at": at(registered),
    }))
    .map(|mut agent: AgentState| {
        let home = if path == Path::new("/repo") {
            crate::ids::LaneHome::Trunk
        } else {
            crate::ids::LaneHome::Worktree
        };
        agent.lane = Some(crate::ids::Lane::own(home, path.to_string_lossy()));
        agent
    })
    .expect("test agent")
}

fn unbounded_lifetimes<'a>(records: impl IntoIterator<Item = &'a AgentState>) -> LaneLifetimes {
    LaneLifetimes::new(
        records
            .into_iter()
            .filter_map(|record| record.worktree_path.as_deref())
            .map(|path| (PathBuf::from(path), LaneLifetime::Unbounded))
            .collect(),
    )
}

#[test]
fn lane_lifetimes_admit_registration_at_or_after_marker_birth() {
    let lane = Path::new("/repo/lane");
    let mut agents = [
        agent(lane, "old", "claude", 19),
        agent(lane, "boundary", "claude", 20),
        agent(lane, "new", "claude", 21),
        agent(lane, "unknown", "claude", 22),
    ];
    for record in &mut agents {
        record.team = Some("forge".to_owned());
        record.role = Some("coder".to_owned());
        record.tool_calls.insert("exec".to_owned(), 1);
    }
    agents[3].registered_at = None;
    let refs = agents.iter().collect::<Vec<_>>();
    let lifetimes = LaneLifetimes::new(HashMap::from([(
        lane.to_owned(),
        LaneLifetime::Since(at(20)),
    )]));

    let groups = slot_groups(&refs, &lifetimes);

    assert_eq!(groups.len(), 1);
    assert_eq!(
        groups[0]
            .iter()
            .map(|record| &record.agent_id)
            .collect::<Vec<_>>(),
        [&agents[1].agent_id, &agents[2].agent_id]
    );
    let report = build_scoped(&agents, &[], &[], &lifetimes);
    assert_eq!(report.groups[0].members[0].sessions, 2);
    assert_eq!(report.totals.tool_calls, 2);
}

#[test]
fn lane_lifetimes_exclude_removed_unreadable_and_unresolved_paths() {
    let record = agent(Path::new("/repo/lane"), "current", "claude", 21);
    for by_path in [
        HashMap::from([(PathBuf::from("/repo/lane"), LaneLifetime::Removed)]),
        HashMap::from([(
            PathBuf::from("/repo/lane"),
            LaneLifetime::Unreadable {
                reason: "invalid marker".to_owned(),
            },
        )]),
        HashMap::new(),
    ] {
        let lifetimes = LaneLifetimes::new(by_path);
        assert!(slot_groups(&[&record], &lifetimes).is_empty());
        assert_eq!(lifetimes.common_since(&[&record]), None);
    }
}

#[test]
fn lane_lifetimes_admit_unbounded_and_unstamped_records_without_registration() {
    let mut unbounded = agent(Path::new("/repo/lane"), "unbounded", "claude", 1);
    unbounded.registered_at = None;
    let mut unstamped = unbounded.clone();
    unstamped.agent_id = AgentSessionId::from("unstamped");
    unstamped.worktree_path = None;
    let lifetimes = LaneLifetimes::new(HashMap::from([(
        PathBuf::from("/repo/lane"),
        LaneLifetime::Unbounded,
    )]));

    assert_eq!(slot_groups(&[&unbounded, &unstamped], &lifetimes).len(), 2);
}

#[test]
fn slot_groups_admit_roots_and_children_by_their_own_lifetime() {
    let lane = PathBuf::from("/repo/lane");
    let sibling = PathBuf::from("/repo/sibling");
    let mut old = agent(&lane, "old", "claude", 19);
    old.team = Some("forge".to_owned());
    old.role = Some("coder".to_owned());
    old.tool_calls.insert("exec".to_owned(), 100);
    let mut current = agent(&lane, "current", "claude", 20);
    current.team = old.team.clone();
    current.role = old.role.clone();
    current.tool_calls.insert("exec".to_owned(), 1);
    let child = |path: &Path, id, registered, parent: &AgentState| {
        let mut child = agent(path, id, "claude", registered);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child
    };
    let old_child = child(&lane, "old-child", 19, &old);
    let stale_child = child(&lane, "stale-child", 19, &current);
    let current_child = child(&lane, "current-child", 21, &current);
    let sibling_child = child(&sibling, "sibling-child", 15, &current);
    let orphan = child(&sibling, "orphan", 15, &old);
    let agents = [
        old,
        current,
        old_child,
        stale_child,
        current_child,
        sibling_child,
        orphan,
    ];
    let refs = agents.iter().collect::<Vec<_>>();
    let lifetimes = LaneLifetimes::new(HashMap::from([
        (lane, LaneLifetime::Since(at(20))),
        (sibling, LaneLifetime::Since(at(10))),
    ]));

    let groups = slot_groups(&refs, &lifetimes);
    let current_group = groups
        .iter()
        .find(|group| {
            group
                .iter()
                .any(|record| record.agent_id == agents[1].agent_id)
        })
        .expect("current seat");
    assert_eq!(current_group.len(), 3);
    for index in [1, 4, 5] {
        assert!(
            current_group
                .iter()
                .any(|record| record.agent_id == agents[index].agent_id)
        );
    }
    assert_eq!(groups.len(), 2);
    let orphan_group = groups
        .iter()
        .find(|group| {
            group
                .iter()
                .any(|record| record.agent_id == agents[6].agent_id)
        })
        .expect("eligible orphan slot");
    assert_eq!(orphan_group.len(), 1);
    let report = build_scoped(&agents, &[], &[], &lifetimes);
    assert_eq!(report.totals.agents, 1);
    assert_eq!(report.totals.tool_calls, 1);
    assert_eq!(report.groups[0].members[0].sessions, 1);
}

#[test]
fn common_since_requires_one_managed_lane() {
    let lane = PathBuf::from("/repo/lane");
    let sibling = PathBuf::from("/repo/sibling");
    let first = agent(&lane, "first", "claude", 19);
    let second = agent(&lane, "second", "claude", 21);
    let other = agent(&sibling, "other", "claude", 21);
    let unmarked = agent(Path::new("/repo/unmarked"), "unmarked", "claude", 1);
    let mut unstamped = first.clone();
    unstamped.worktree_path = None;
    unstamped.lane = None;
    let removed = agent(Path::new("/repo/removed"), "removed", "claude", 21);
    let lifetimes = LaneLifetimes::new(HashMap::from([
        (lane, LaneLifetime::Since(at(20))),
        (sibling, LaneLifetime::Since(at(20))),
        (PathBuf::from("/repo/unmarked"), LaneLifetime::Unbounded),
        (PathBuf::from("/repo/removed"), LaneLifetime::Removed),
    ]));

    assert_eq!(lifetimes.common_since(&[&first]), Some(at(20)));
    assert_eq!(lifetimes.common_since(&[&first, &second]), Some(at(20)));
    assert_eq!(lifetimes.common_since(&[&first, &other]), None);
    assert_eq!(lifetimes.common_since(&[&first, &unmarked]), None);
    assert_eq!(lifetimes.common_since(&[&first, &unstamped]), None);
    assert_eq!(lifetimes.common_since(&[&unmarked]), None);
    assert_eq!(lifetimes.common_since(&[&unstamped]), None);
    assert_eq!(lifetimes.common_since(&[&removed]), None);
    assert_eq!(lifetimes.common_since(&[]), None);
}

fn build_for(agents: &[AgentState]) -> Attribution {
    build_with(agents, &[], &[])
}

fn build_with(
    agents: &[AgentState],
    subagents: &[AgentState],
    transcript: &[TranscriptEntry],
) -> Attribution {
    let lifetimes = unbounded_lifetimes(agents.iter().chain(subagents));
    build_scoped(agents, subagents, transcript, &lifetimes)
}

fn build_scoped(
    agents: &[AgentState],
    subagents: &[AgentState],
    transcript: &[TranscriptEntry],
    lifetimes: &LaneLifetimes,
) -> Attribution {
    build_branch_scoped(agents, subagents, transcript, lifetimes, None)
}

fn build_branch_scoped(
    agents: &[AgentState],
    subagents: &[AgentState],
    transcript: &[TranscriptEntry],
    lifetimes: &LaneLifetimes,
    branch: Option<&str>,
) -> Attribution {
    let dir = tempfile::tempdir().expect("tempdir");
    let refs = agents.iter().collect::<Vec<_>>();
    let subagent_refs = subagents.iter().collect::<Vec<_>>();
    let active_secs = BTreeMap::new();
    let pricing_cache_path = dir.path().join("prices.json");
    build(AttributionRequest {
        agents: &refs,
        lifetimes,
        peers: &refs,
        subagents: &subagent_refs,
        transcript,
        me: None,
        active_secs: &active_secs,
        pricing_cache_path: &pricing_cache_path,
        require_contribution: false,
        scope: AttributionScope {
            branch: branch.map(ToOwned::to_owned),
            ..AttributionScope::default()
        },
        now: at(100),
    })
}

#[test]
fn branch_scope_admits_roots_seen_on_the_branch() {
    let lane = Path::new("/repo/lane");
    let mut agents = [
        agent(lane, "on-a", "claude", 10),
        agent(lane, "on-b", "claude", 20),
        agent(lane, "unknown", "claude", 30),
        agent(lane, "old-a", "claude", 1),
    ];
    for (record, branches) in agents
        .iter_mut()
        .zip([vec!["a", "b"], vec!["b"], vec![], vec!["a"]])
    {
        record.worktree_branches = branches.into_iter().map(ToOwned::to_owned).collect();
        record.worktree_branch = Some("b".to_owned());
        record.tool_calls.insert("exec".to_owned(), 1);
        record.team = Some("forge".to_owned());
        record.role = Some("coder".to_owned());
    }
    let lifetimes = LaneLifetimes::new(HashMap::from([(
        lane.to_owned(),
        LaneLifetime::Since(at(10)),
    )]));

    let report = build_branch_scoped(&agents, &[], &[], &lifetimes, Some("a"));
    assert_eq!(report.totals.agents, 1);
    assert_eq!(report.totals.tool_calls, 1);
    assert_eq!(report.groups[0].members[0].sessions, 1);
    let report = build_branch_scoped(&agents, &[], &[], &lifetimes, None);
    assert_eq!(report.totals.tool_calls, 3);
    assert_eq!(report.groups[0].members[0].sessions, 3);
    assert!(
        build_branch_scoped(&agents, &[], &[], &lifetimes, Some("missing"))
            .groups
            .is_empty()
    );
    assert_eq!(
        slot_groups(&agents.iter().collect::<Vec<_>>(), &lifetimes)[0].len(),
        3
    );
}

#[test]
fn orphaned_launched_child_does_not_join_a_recycled_pane_seat() {
    let lane = Path::new("/repo/lane");
    let mut excluded = agent(lane, "excluded", "claude", 10);
    excluded.worktree_branches.insert("b".to_owned());
    let mut child = agent(lane, "child", "claude", 20);
    child.parent_agent_id = Some(excluded.agent_id.clone());
    child.parent_agent_kind = Some(excluded.kind.clone());
    child.launch_depth = Some(1);
    child.pane = Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        "%3",
    )));
    let mut unrelated = agent(lane, "unrelated", "claude", 30);
    unrelated.worktree_branches.insert("a".to_owned());
    unrelated.pane = child.pane.clone();
    unrelated.tool_calls.insert("exec".to_owned(), 1);
    let agents = [excluded, child, unrelated];
    let refs = agents.iter().collect::<Vec<_>>();

    for (branch, lifetime) in [
        (Some("a"), LaneLifetime::Unbounded),
        (None, LaneLifetime::Since(at(20))),
    ] {
        let lifetimes = LaneLifetimes::new(HashMap::from([(lane.to_owned(), lifetime)]));
        let folded = fold_seats(&refs, &lifetimes, branch);
        assert_eq!(folded.len(), 2);
        let (key, records) = folded
            .iter()
            .find(|(_, records)| {
                records
                    .iter()
                    .any(|record| record.agent_id == agents[1].agent_id)
            })
            .expect("retained orphan slot");
        assert_eq!(key.slot, Slot::Orphan(Box::new(slot(&agents[1]).slot)));
        assert_eq!(records.len(), 1);
        if branch.is_none() {
            let groups = slot_groups(&refs, &lifetimes);
            assert_eq!(groups.len(), 2);
            assert!(groups.iter().all(|records| records.len() == 1));
        }

        let report = build_branch_scoped(&agents, &[], &[], &lifetimes, branch);
        assert_eq!(report.totals.agents, 1);
        assert_eq!(report.totals.tool_calls, 1);
        let member = &report.groups[0].members[0];
        assert_eq!(member.sessions, 1);
        assert!(member.subagents.is_empty());
    }
}

#[test]
fn branch_scope_children_follow_admitted_parents() {
    let lane = Path::new("/repo/lane");
    let mut parent = agent(lane, "parent", "claude", 10);
    parent.worktree_branches.insert("a".to_owned());
    parent.tool_calls.insert("exec".to_owned(), 1);
    let mut excluded = agent(lane, "excluded", "claude", 10);
    excluded.worktree_branches.insert("b".to_owned());
    excluded.tool_calls.insert("exec".to_owned(), 10);
    let child = |id, parent: &AgentState, registered| {
        let mut child = agent(lane, id, "claude", registered);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child
    };
    let mut elsewhere = child("elsewhere", &parent, 20);
    elsewhere.worktree_branches.insert("b".to_owned());
    let unknown = child("unknown", &parent, 20);
    let mut orphan = child("orphan", &excluded, 20);
    orphan.worktree_branches.insert("a".to_owned());
    let stale = child("stale", &parent, 1);
    let agents = [parent, excluded, elsewhere, unknown, orphan, stale];
    let lifetimes = LaneLifetimes::new(HashMap::from([(
        lane.to_owned(),
        LaneLifetime::Since(at(10)),
    )]));

    let report = build_branch_scoped(&agents, &[], &[], &lifetimes, Some("a"));
    assert_eq!(report.totals.agents, 1);
    assert_eq!(report.totals.tool_calls, 1);
    let member = &report.groups[0].members[0];
    assert_eq!(member.sessions, 1);
    assert_eq!(
        member.subagents.iter().map(|stat| stat.count).sum::<u32>(),
        2
    );
}

fn mixed_origin_report(fast_source: Option<&str>) -> Attribution {
    let dir = tempfile::tempdir().expect("tempdir");
    let transcript = dir.path().join("parent.jsonl");
    let subagent_dir = dir.path().join("parent/subagents");
    let launched_transcript = dir.path().join("launched.jsonl");
    std::fs::create_dir_all(&subagent_dir).expect("mkdir subagent dir");
    std::fs::write(
        &transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:00.000Z","costUSD":1.0,"requestId":"parent","message":{"id":"parent","model":"parent-model","usage":{"input_tokens":10,"output_tokens":1,"cache_creation_input_tokens":4,"cache_read_input_tokens":5}}}"#,
            "\n"
        ),
    )
    .expect("write parent transcript");
    std::fs::write(
        subagent_dir.join("agent-native.jsonl"),
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:01.000Z","costUSD":2.0,"requestId":"native","isSidechain":true,"message":{"id":"native","model":"child-model","usage":{"input_tokens":20,"output_tokens":2,"cache_creation_input_tokens":6,"cache_read_input_tokens":7}}}"#,
            "\n"
        ),
    )
    .expect("write native transcript");
    std::fs::write(
        &launched_transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:02.000Z","costUSD":3.0,"requestId":"launched","message":{"id":"launched","model":"child-model","usage":{"input_tokens":30,"output_tokens":3,"cache_creation_input_tokens":8,"cache_read_input_tokens":9}}}"#,
            "\n"
        ),
    )
    .expect("write launched transcript");

    for (source, path) in [
        ("parent", transcript.clone()),
        ("native", subagent_dir.join("agent-native.jsonl")),
        ("launched", launched_transcript.clone()),
    ] {
        if fast_source != Some(source) {
            continue;
        }
        let mut entry: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        entry["message"]["usage"]["speed"] = json!("fast");
        std::fs::write(path, serde_json::to_vec(&entry).unwrap()).unwrap();
    }

    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    parent.record = Some(Box::new(crate::agents::LaunchRecord {
        fast: Some(true),
        ..Default::default()
    }));
    parent.team = Some("forge".to_owned());
    parent.role = Some("planner".to_owned());
    parent.transcript_path = Some(transcript.to_string_lossy().into_owned());
    let mut native = agent(Path::new("/repo/lane"), "native", "claude", 20);
    native.parent_agent_id = Some(parent.agent_id.clone());
    native.parent_agent_kind = Some(parent.kind.clone());
    native.task = Some("Explorer".to_owned());
    let mut launched = agent(Path::new("/repo/lane"), "launched", "claude", 30);
    launched.parent_agent_id = Some(parent.agent_id.clone());
    launched.parent_agent_kind = Some(parent.kind.clone());
    launched.launch_depth = Some(1);
    launched.profile = Some("explorer".to_owned());
    launched.transcript_path = Some(launched_transcript.to_string_lossy().into_owned());

    let agents = [parent, launched];
    let refs = agents.iter().collect::<Vec<_>>();
    build(AttributionRequest {
        agents: &refs,
        lifetimes: &unbounded_lifetimes(agents.iter()),
        peers: &refs,
        subagents: &[&native],
        transcript: &[],
        me: None,
        active_secs: &ActiveSecs::from([(
            (agents[1].kind.clone(), agents[1].agent_id.clone()),
            20,
        )]),
        pricing_cache_path: &dir.path().join("prices.json"),
        require_contribution: false,
        scope: AttributionScope::default(),
        now: at(100),
    })
}

#[test]
fn folds_compaction_continuations_and_sums_rollup_effort() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first_transcript = dir.path().join("one.jsonl");
    let second_transcript = dir.path().join("two.jsonl");
    std::fs::write(
        &first_transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:00.000Z","costUSD":1.0,"requestId":"one","message":{"id":"one","usage":{"input_tokens":10,"output_tokens":1}}}"#,
            "\n"
        ),
    )
    .unwrap();
    std::fs::write(
        &second_transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:01.000Z","costUSD":2.0,"requestId":"two","message":{"id":"two","usage":{"input_tokens":20,"output_tokens":2}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let pane = crate::pane::PaneRef::from_id(crate::ids::PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        "%3",
    ));
    let mut first = agent(Path::new("/repo/lane"), "one", "claude", 10);
    first.team = Some("forge".to_owned());
    first.role = Some("coder".to_owned());
    first.launch_ordinal = Some(1);
    first.ended_at = Some(at(20));
    first.tool_calls.insert("exec".to_owned(), 2);
    first.compaction_count = 1;
    first.launch_id = Some(AgentSessionId::from("launch_coder"));
    first.pane = Some(pane.clone());
    first.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "one",
        42,
        Some("agent-start".to_owned()),
    ));
    first.transcript_path = Some(first_transcript.to_string_lossy().into_owned());
    let mut second = agent(Path::new("/repo/lane"), "two", "claude", 30);
    second.team = Some("forge".to_owned());
    second.role = Some("coder".to_owned());
    second.launch_ordinal = Some(1);
    second.tool_calls.insert("exec".to_owned(), 3);
    second.compaction_count = 2;
    second.launch_id = Some(AgentSessionId::from("launch_coder"));
    second.pane = Some(pane);
    second.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "two",
        42,
        Some("agent-start".to_owned()),
    ));
    second.transcript_path = Some(second_transcript.to_string_lossy().into_owned());

    let report = build_for(&[first, second]);
    let member = &report.groups[0].members[0];
    assert_eq!(member.handle, "@coder");
    assert_eq!(member.sessions, 2);
    assert_eq!(member.tool_calls, 5);
    assert_eq!(member.compactions, 3);
    assert_eq!(member.tokens.input, 30);
    assert_eq!(member.tokens.output, 3);
    assert_eq!(member.cost_usd, Some(3.0));
    assert_eq!(member.presence, Presence::Live);
}

#[test]
fn resumed_slot_deduplicates_replayed_transcript_effort() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agents = Vec::new();
    for (id, filename) in [("one", "one.jsonl"), ("two", "two.jsonl")] {
        let path = dir.path().join(filename);
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            r#"{{"type":"session_meta","payload":{{"id":"{id}"}}}}"#
        )
        .unwrap();
        writeln!(
            file,
            r#"{{"model":"gpt-5.6-sol","timestamp":"2026-01-01T10:00:00.000Z","usage":{{"input_tokens":100,"output_tokens":20}}}}"#
        )
        .unwrap();
        let mut state = agent(
            Path::new("/repo/lane"),
            id,
            "codex",
            if id == "one" { 10 } else { 30 },
        );
        state.team = Some("forge".to_owned());
        state.role = Some("coder".to_owned());
        state.transcript_path = Some(path.to_string_lossy().into_owned());
        agents.push(state);
    }

    let report = build_for(&agents);
    let member = &report.groups[0].members[0];

    assert_eq!(member.sessions, 2);
    assert_eq!(member.tokens.input, 100);
    assert_eq!(member.tokens.output, 20);
}

#[test]
fn launched_child_attribution_corroborates_missing_parent_kind() {
    let wrong = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    let mut parent = agent(Path::new("/repo/lane"), "current", "codex", 20);
    parent.launch_id = Some(AgentSessionId::from("parent"));
    let mut child = agent(Path::new("/repo/lane"), "child", "codex", 30);
    child.parent_agent_id = Some(AgentSessionId::from("parent"));
    child.launch_depth = Some(1);

    let refs = [&wrong, &parent, &child];
    let lifetimes = unbounded_lifetimes(refs);
    let groups = slot_groups(&refs, &lifetimes);
    let group = groups
        .iter()
        .find(|records| {
            records
                .iter()
                .any(|record| record.agent_id == child.agent_id)
        })
        .unwrap();
    assert_eq!(group.len(), 2);
    assert!(
        group
            .iter()
            .any(|record| record.agent_id == parent.agent_id)
    );
    assert!(!group.iter().any(|record| record.kind == wrong.kind));
}

#[test]
fn launched_child_continuations_deduplicate_as_one_subagent_seat() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 5);
    parent.team = Some("forge".to_owned());
    parent.role = Some("planner".to_owned());
    parent.tool_calls.insert("exec".to_owned(), 1);
    let pane = crate::pane::PaneRef::from_id(crate::ids::PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        "%3",
    ));
    let mut children = Vec::new();
    for (id, filename, registered) in [
        ("child-one", "child-one.jsonl", 10),
        ("child-two", "child-two.jsonl", 30),
    ] {
        let path = dir.path().join(filename);
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            r#"{{"timestamp":"2026-01-01T10:00:00.000Z","costUSD":2.0,"requestId":"request","message":{{"id":"message","usage":{{"input_tokens":20,"output_tokens":2}}}}}}"#
        )
        .unwrap();
        let mut child = agent(Path::new("/repo/lane"), id, "claude", registered);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child.profile = Some("explorer".to_owned());
        child.pane = Some(pane.clone());
        child.transcript_path = Some(path.to_string_lossy().into_owned());
        children.push(child);
    }
    let agents = [parent, children.remove(0), children.remove(0)];

    let refs = agents.iter().collect::<Vec<_>>();
    let report = build(AttributionRequest {
        agents: &refs,
        lifetimes: &unbounded_lifetimes(agents.iter()),
        peers: &refs,
        subagents: &[],
        transcript: &[],
        me: None,
        active_secs: &ActiveSecs::from([
            ((agents[1].kind.clone(), agents[1].agent_id.clone()), 20),
            ((agents[2].kind.clone(), agents[2].agent_id.clone()), 30),
        ]),
        pricing_cache_path: &dir.path().join("prices.json"),
        require_contribution: false,
        scope: AttributionScope::default(),
        now: at(100),
    });
    let member = &report.groups[0].members[0];

    assert_eq!(member.tokens.input, 20);
    assert_eq!(member.tokens.output, 2);
    assert_eq!(member.cost_usd, Some(2.0));
    assert_eq!(member.sessions, 1);
    assert_eq!(
        member.subagents,
        vec![SubagentStat {
            active_secs: Some(50),
            task: Some("explorer".to_owned()),
            count: 1,
            fast: false,
            cost_usd: Some(2.0),
        }]
    );
}

#[test]
fn claude_slot_credits_subagent_transcript_effort() {
    let dir = tempfile::tempdir().expect("tempdir");
    let transcript = dir.path().join("claude-session.jsonl");
    let subagents = dir.path().join("claude-session/subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    std::fs::write(
        &transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:00.000Z","costUSD":1.0,"requestId":"main","message":{"id":"main","usage":{"input_tokens":10,"output_tokens":1}}}"#,
            "\n"
        ),
    )
    .unwrap();
    std::fs::write(
        subagents.join("agent-child.jsonl"),
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:01.000Z","costUSD":2.0,"requestId":"child","isSidechain":true,"message":{"id":"child","model":"child-model","usage":{"input_tokens":20,"output_tokens":2}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let mut state = agent(Path::new("/repo/lane"), "claude-session", "claude", 10);
    state.team = Some("forge".to_owned());
    state.role = Some("planner".to_owned());
    state.transcript_path = Some(transcript.to_string_lossy().into_owned());

    let report = build_for(&[state]);
    let member = &report.groups[0].members[0];

    assert_eq!(member.tokens.input, 30);
    assert_eq!(member.tokens.output, 3);
    assert_eq!(member.cost_usd, Some(3.0));
    assert_eq!(
        member.models,
        [
            ModelStat {
                tokens_per_sec: None,
                model: Some("child-model".to_owned()),
                tokens: EffortTokens {
                    input: 20,
                    output: 2,
                    ..EffortTokens::default()
                },
                cost_usd: Some(2.0),
            },
            ModelStat {
                tokens_per_sec: None,
                model: None,
                tokens: EffortTokens {
                    input: 10,
                    output: 1,
                    ..EffortTokens::default()
                },
                cost_usd: Some(1.0),
            },
        ]
    );
    assert_eq!(report.models, member.models);
}

#[test]
fn launched_child_effort_folds_into_the_parent_seat() {
    let dir = tempfile::tempdir().expect("tempdir");
    let parent_transcript = dir.path().join("parent.jsonl");
    let child_transcript = dir.path().join("child.jsonl");
    std::fs::write(
        &parent_transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:00.000Z","costUSD":1.0,"requestId":"parent","message":{"id":"parent","model":"parent-model","usage":{"input_tokens":10,"output_tokens":1}}}"#,
            "\n"
        ),
    )
    .unwrap();
    std::fs::write(
        &child_transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:01.000Z","costUSD":2.0,"requestId":"child","message":{"id":"child","model":"child-model","usage":{"input_tokens":20,"output_tokens":2}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    parent.team = Some("forge".to_owned());
    parent.role = Some("planner".to_owned());
    parent.transcript_path = Some(parent_transcript.to_string_lossy().into_owned());
    parent.tool_calls.insert("exec".to_owned(), 1);
    let mut child = agent(Path::new("/repo/lane"), "child", "claude", 30);
    child.name = Some("helper".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.profile = Some("explorer".to_owned());
    child.transcript_path = Some(child_transcript.to_string_lossy().into_owned());
    child.tool_calls.insert("exec".to_owned(), 5);
    child.compaction_count = 1;

    let parent_last_activity = parent.last_activity;
    let transcript_entries = [
        TranscriptEntry::new(
            at(50),
            child.kind.clone(),
            child.agent_id.clone(),
            TranscriptKind::Prompt,
            String::new(),
        ),
        TranscriptEntry::new(
            at(51),
            child.kind.clone(),
            child.agent_id.clone(),
            TranscriptKind::Message,
            String::new(),
        ),
        TranscriptEntry::new(
            at(52),
            child.kind.clone(),
            child.agent_id.clone(),
            TranscriptKind::Ask,
            String::new(),
        ),
    ];
    let agents = [parent, child];
    let refs = agents.iter().collect::<Vec<_>>();
    let lifetimes = unbounded_lifetimes(agents.iter());
    let active_secs = BTreeMap::from([
        ((agents[0].kind.clone(), agents[0].agent_id.clone()), 10),
        ((agents[1].kind.clone(), agents[1].agent_id.clone()), 20),
    ]);
    let pricing_cache_path = dir.path().join("prices.json");
    let report = build(AttributionRequest {
        agents: &refs,
        lifetimes: &lifetimes,
        peers: &refs,
        subagents: &[],
        transcript: &transcript_entries,
        me: None,
        active_secs: &active_secs,
        pricing_cache_path: &pricing_cache_path,
        require_contribution: false,
        scope: AttributionScope::default(),
        now: at(100),
    });
    let member = &report.groups[0].members[0];

    assert_eq!(report.totals.agents, 1);
    assert_eq!(member.handle, "@planner");
    assert_eq!(member.sessions, 1);
    assert_eq!(member.cost_usd, Some(3.0));
    assert_eq!(member.tokens.input, 30);
    assert_eq!(member.tokens.output, 3);
    assert_eq!(member.tool_calls, 1);
    assert_eq!(member.compactions, 0);
    assert_eq!(member.last_activity, parent_last_activity);
    assert_eq!(member.active_secs, Some(30));
    assert_eq!(member.asks, 0);
    assert_eq!(member.messages, MessageCounts::default());
    assert_eq!(
        member.subagents,
        vec![SubagentStat {
            active_secs: Some(20),
            task: Some("explorer".to_owned()),
            count: 1,
            fast: false,
            cost_usd: Some(2.0),
        }]
    );
    assert_eq!(report.totals.cost_usd, Some(3.0));
    assert_eq!(report.totals.tokens.input, 30);
    assert_eq!(report.totals.tokens.output, 3);
    assert_eq!(report.groups[0].totals.tool_calls, 1);
    assert_eq!(report.totals.active_secs, Some(30));
    assert_eq!(report.totals.asks, 0);
    assert_eq!(report.totals.messages, MessageCounts::default());
    assert_eq!(
        member.models,
        [
            ModelStat {
                tokens_per_sec: None,
                model: Some("child-model".to_owned()),
                tokens: EffortTokens {
                    input: 20,
                    output: 2,
                    ..EffortTokens::default()
                },
                cost_usd: Some(2.0),
            },
            ModelStat {
                tokens_per_sec: None,
                model: Some("parent-model".to_owned()),
                tokens: EffortTokens {
                    input: 10,
                    output: 1,
                    ..EffortTokens::default()
                },
                cost_usd: Some(1.0),
            },
        ]
    );
    assert_eq!(report.models, member.models);
}

#[test]
fn seat_active_secs_sums_retained_identity_and_child_records() {
    let parent = agent(Path::new("/repo"), "parent", "claude", 10);
    let mut child = agent(Path::new("/repo"), "child", "claude", 20);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    let missing = agent(Path::new("/repo"), "missing", "claude", 30);
    let active = ActiveSecs::from([
        ((parent.kind.clone(), parent.agent_id.clone()), 10),
        ((child.kind.clone(), child.agent_id.clone()), 20),
    ]);
    assert_eq!(seat_active_secs([&parent, &child], &active), Some(30));
    assert_eq!(
        seat_active_secs([&parent, &child, &missing], &active),
        Some(30)
    );
    assert_eq!(seat_active_secs([&missing], &active), None);
    assert_eq!(seat_active_secs([&parent], &ActiveSecs::new()), None);
}

#[test]
fn subagents_with_one_label_merge_across_origins() {
    let report = mixed_origin_report(None);
    let group = &report.groups[0];
    let member = &group.members[0];

    assert_eq!(member.cost_usd, Some(6.0));
    assert_eq!(member.tokens.input, 60);
    assert_eq!(member.tokens.output, 6);
    assert_eq!(
        member.subagents,
        [SubagentStat {
            active_secs: Some(20),
            task: Some("explorer".to_owned()),
            count: 2,
            fast: false,
            cost_usd: Some(5.0),
        }]
    );
    assert_eq!(group.totals.cost_usd, Some(6.0));
    assert_eq!(report.totals.cost_usd, Some(6.0));
}

#[test]
fn schema_ten_serializes_one_cost_and_task_grouped_subagents() {
    let report = serde_json::to_value(mixed_origin_report(None)).expect("serialize attribution");
    let member = &report["groups"][0]["members"][0];
    let subagent = &member["subagents"][0];

    assert_eq!(report["schema"], 10);
    assert_eq!(member["fast"], false);
    assert_eq!(report["scope"].get("since"), Some(&serde_json::Value::Null));
    assert_eq!(member["cost_usd"], 6.0);
    assert_eq!(member.as_object().map(serde_json::Map::len), Some(24));
    assert_eq!(
        report["models"],
        json!([
            {
                "model": "child-model",
                "tokens": {"input": 50, "output": 5, "cache_write": 14, "cache_read": 16},
                "cost_usd": 5.0,
                "tokens_per_sec": null,
            },
            {
                "model": "parent-model",
                "tokens": {"input": 10, "output": 1, "cache_write": 4, "cache_read": 5},
                "cost_usd": 1.0,
                "tokens_per_sec": null,
            },
        ])
    );
    assert_eq!(member["models"], report["models"]);
    for (models, totals) in [
        (&member["models"], member),
        (&report["models"], &report["totals"]),
    ] {
        let models = models.as_array().expect("model rows");
        assert_eq!(
            models
                .iter()
                .map(|row| row["cost_usd"].as_f64().expect("model cost"))
                .sum::<f64>(),
            totals["cost_usd"].as_f64().expect("total cost")
        );
        for component in ["input", "output", "cache_write", "cache_read"] {
            assert_eq!(
                models
                    .iter()
                    .map(|row| row["tokens"][component].as_u64().expect("model tokens"))
                    .sum::<u64>(),
                totals["tokens"][component].as_u64().expect("total tokens")
            );
        }
    }
    assert_eq!(
        subagent,
        &json!({
            "task": "explorer",
            "count": 2,
            "fast": false,
            "cost_usd": 5.0,
            "active_secs": 20,
        })
    );
    assert_eq!(
        report["totals"].as_object().map(serde_json::Map::len),
        Some(10)
    );
}

#[test]
fn member_fast_tracks_only_own_counted_turns_without_launch_fallback() {
    let baseline = mixed_origin_report(None);
    let flags = [Some("parent"), Some("native"), Some("launched"), None].map(|source| {
        let report = mixed_origin_report(source);
        let member = &report.groups[0].members[0];
        assert_eq!(report.totals, baseline.totals);
        assert_eq!(report.models, baseline.models);
        assert_eq!(member.cost_usd, Some(6.0));
        assert_eq!(member.tokens, baseline.groups[0].members[0].tokens);
        assert_eq!(member.models, baseline.models);
        assert_eq!(member.subagents.len(), 1);
        let child = &member.subagents[0];
        assert_eq!(child.task.as_deref(), Some("explorer"));
        assert_eq!(child.count, 2);
        assert_eq!(child.cost_usd, Some(5.0));
        assert_eq!(child.active_secs, Some(20));
        (member.fast, child.fast)
    });
    assert_eq!(
        flags,
        [(true, false), (false, true), (false, true), (false, false)]
    );
}

#[test]
fn model_stats_orders_by_cost_tokens_and_model_id_with_unknowns_last() {
    let rows = model_stats(
        [
            (Some("expensive"), Some(2.0), 0, 0),
            (Some("cached"), Some(1.0), 0, 11),
            (Some("alpha"), Some(1.0), 10, 0),
            (Some("beta"), Some(1.0), 10, 0),
            (None, Some(1.0), 10, 0),
            (Some("unpriced"), None, 100, 0),
        ]
        .into_iter()
        .map(|(model, cost_usd, input, cache_read)| {
            (
                model.map(ToOwned::to_owned),
                spending::SlotEffort {
                    tokens: EffortTokens {
                        input,
                        cache_read,
                        ..EffortTokens::default()
                    },
                    cost_usd,
                    ..spending::SlotEffort::default()
                },
            )
        })
        .collect(),
    );

    assert_eq!(
        rows.iter()
            .map(|row| row.model.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("expensive"),
            Some("cached"),
            Some("alpha"),
            Some("beta"),
            None,
            Some("unpriced"),
        ]
    );
    assert_eq!(rows.last().expect("unpriced row").cost_usd, None);
    assert_eq!(rows.last().expect("unpriced row").tokens.input, 100);
}

#[test]
fn model_timing_merges_launched_children_and_uses_report_ratio_of_sums() {
    let dir = tempfile::tempdir().unwrap();
    let mut agents = Vec::new();
    for (id, output, ms, cost) in [
        ("parent", 100, 2_000, 1.0),
        ("child", 300, 4_000, 2.0),
        ("peer", 100, 10_000, 3.0),
    ] {
        let path = dir.path().join(format!("{id}.jsonl"));
        let rows = [
            json!({"type": "user", "timestamp": "2026-01-01T10:00:00.000Z", "message": {"content": "prompt"}}),
            json!({"timestamp": format!("2026-01-01T10:00:{:02}.000Z", ms / 1_000), "costUSD": cost, "requestId": id, "message": {"id": id, "model": "shared", "usage": {"output_tokens": output}}}),
            json!({"timestamp": "2026-01-01T10:00:11.000Z", "costUSD": 1.0, "requestId": format!("{id}-untimed"), "message": {"id": format!("{id}-untimed"), "model": "untimed", "usage": {"output_tokens": 1}}}),
        ];
        std::fs::write(&path, rows.map(|row| row.to_string()).join("\n")).unwrap();
        let mut record = agent(Path::new("/repo/lane"), id, "claude", 10);
        record.transcript_path = Some(path.to_string_lossy().into_owned());
        if id == "child" {
            record.parent_agent_id = Some("parent".into());
            record.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            record.launch_depth = Some(1);
            record.profile = Some("explorer".to_owned());
        }
        agents.push(record);
    }
    let report = build_for(&agents);
    let members = &report.groups[0].members;
    let parent = members
        .iter()
        .find(|member| !member.subagents.is_empty())
        .unwrap();
    let peer = members
        .iter()
        .find(|member| member.subagents.is_empty())
        .unwrap();
    let rate = |models: &[ModelStat]| {
        models
            .iter()
            .find(|model| model.model.as_deref() == Some("shared"))
            .unwrap()
            .tokens_per_sec
    };
    assert_eq!(rate(&parent.models), Some(67));
    assert_eq!(rate(&peer.models), Some(10));
    assert_eq!(rate(&report.models), Some(31));
    assert_eq!(parent.cost_usd, Some(5.0));
    assert_eq!(report.totals.cost_usd, Some(9.0));
    let json = serde_json::to_value(&report).unwrap();
    let untimed = json["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["model"] == "untimed")
        .unwrap();
    assert_eq!(
        untimed.get("tokens_per_sec"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(parent.subagents[0].active_secs, None);
}

#[test]
fn subagent_kinds_sort_by_cost_then_count_then_name_with_unpriced_last() {
    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    parent.tool_calls.insert("exec".to_owned(), 1);
    let mut children = Vec::new();
    let dir = tempfile::tempdir().unwrap();
    for (task, count, cost) in [
        (Some("expensive"), 1, Some(3.0)),
        (Some("many"), 3, Some(1.0)),
        (Some("alpha"), 1, Some(1.0)),
        (Some("beta"), 1, Some(1.0)),
        (None, 1, Some(1.0)),
        (Some("unpriced"), 4, None),
    ] {
        for ordinal in 0..count {
            let id = format!("{}-{ordinal}", task.unwrap_or("other"));
            let mut child = agent(Path::new("/repo/lane"), &id, "claude", 20);
            child.parent_agent_id = Some(parent.agent_id.clone());
            child.parent_agent_kind = Some(parent.kind.clone());
            child.launch_depth = Some(1);
            child.profile = task.map(ToOwned::to_owned);
            if let Some(cost) = cost.filter(|_| ordinal == 0) {
                let path = dir.path().join(format!("{id}.jsonl"));
                std::fs::write(&path, json!({"timestamp": "2026-01-01T10:00:00.000Z", "costUSD": cost, "message": {"usage": {"output_tokens": 1}}}).to_string()).unwrap();
                child.transcript_path = Some(path.to_string_lossy().into_owned());
            }
            children.push(child);
        }
    }
    children.push(parent);
    let report = build_for(&children);
    let member = &report.groups[0].members[0];
    assert_eq!(
        member
            .subagents
            .iter()
            .map(|stat| stat.task.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("expensive"),
            Some("many"),
            Some("alpha"),
            Some("beta"),
            None,
            Some("unpriced")
        ]
    );
    assert!(
        member
            .subagents
            .iter()
            .all(|stat| stat.active_secs.is_none())
    );
    assert_eq!(member.cost_usd, Some(7.0));
    assert_eq!(report.totals.cost_usd, Some(7.0));
}

#[test]
fn model_stats_merges_empty_ids_and_omits_rows_without_effort() {
    let rows = model_stats(
        [
            (Some(""), None, 10),
            (Some(" \t"), None, 5),
            (None, Some(0.25), 20),
            (Some("unused"), None, 0),
            (Some("unpriced"), None, 5),
            (Some("cost-only"), Some(0.5), 0),
        ]
        .into_iter()
        .map(|(model, cost_usd, input)| {
            (
                model.map(ToOwned::to_owned),
                spending::SlotEffort {
                    tokens: EffortTokens {
                        input,
                        ..EffortTokens::default()
                    },
                    cost_usd,
                    timed_ms: 1_000,
                    timed_output: 100,
                    fast: false,
                },
            )
        })
        .collect(),
    );

    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].model.as_deref(), Some("cost-only"));
    assert_eq!(rows[0].cost_usd, Some(0.5));
    assert_eq!(rows[0].tokens, EffortTokens::default());
    assert_eq!(rows[1].model, None);
    assert_eq!(rows[1].cost_usd, Some(0.25));
    assert_eq!(rows[1].tokens.input, 35);
    assert_eq!(rows[1].tokens_per_sec, Some(100));
    assert_eq!(rows[2].model.as_deref(), Some("unpriced"));
    assert_eq!(rows[2].cost_usd, None);
    assert_eq!(rows[2].tokens.input, 5);
    assert!(
        model_stats(BTreeMap::from([
            (None, spending::SlotEffort::default()),
            (Some(String::new()), spending::SlotEffort::default()),
        ]))
        .is_empty()
    );
}

#[test]
fn launched_only_delegation_keeps_the_member_with_all_in_cost() {
    let dir = tempfile::tempdir().expect("tempdir");
    let child_transcript = dir.path().join("child.jsonl");
    std::fs::write(
        &child_transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:01.000Z","costUSD":3.0,"requestId":"child","message":{"id":"child","usage":{"input_tokens":30,"output_tokens":3}}}"#,
            "\n"
        ),
    )
    .expect("write child transcript");
    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    parent.team = Some("forge".to_owned());
    parent.role = Some("planner".to_owned());
    let mut child = agent(Path::new("/repo/lane"), "child", "claude", 30);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.profile = Some("explorer".to_owned());
    child.transcript_path = Some(child_transcript.to_string_lossy().into_owned());
    let agents = [parent, child];
    let refs = agents.iter().collect::<Vec<_>>();
    let lifetimes = unbounded_lifetimes(agents.iter());
    let active_secs = BTreeMap::new();
    let pricing_cache_path = dir.path().join("prices.json");

    let report = build(AttributionRequest {
        agents: &refs,
        lifetimes: &lifetimes,
        peers: &refs,
        subagents: &[],
        transcript: &[],
        me: None,
        active_secs: &active_secs,
        pricing_cache_path: &pricing_cache_path,
        require_contribution: true,
        scope: AttributionScope::default(),
        now: at(100),
    });
    let member = &report.groups[0].members[0];

    assert_eq!(member.cost_usd, Some(3.0));
    assert_eq!(member.tokens.input, 30);
    assert_eq!(member.tokens.output, 3);
    assert_eq!(report.groups[0].totals.cost_usd, Some(3.0));
    assert_eq!(report.totals.cost_usd, Some(3.0));
}

#[test]
fn launched_child_in_another_lane_follows_its_parent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let child_transcript = dir.path().join("child.jsonl");
    std::fs::write(
        &child_transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:01.000Z","costUSD":3.0,"requestId":"child","message":{"id":"child","usage":{"input_tokens":30,"output_tokens":3}}}"#,
            "\n"
        ),
    )
    .expect("write child transcript");
    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    crate::testkit::set_lane(&mut parent, "feature");
    parent.team = Some("forge".to_owned());
    parent.role = Some("planner".to_owned());
    let mut child = agent(Path::new("/repo/lane"), "child", "claude", 30);
    child.worktree_path = Some("/repo/sibling".to_owned());
    crate::testkit::set_lane(&mut child, "sibling");
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.profile = Some("explorer".to_owned());
    child.transcript_path = Some(child_transcript.to_string_lossy().into_owned());

    let report = build_for(&[parent, child]);

    assert_eq!(report.totals.agents, 1);
    assert_eq!(report.totals.cost_usd, Some(3.0));
    assert_eq!(report.groups[0].members[0].subagents[0].count, 1);
}

#[test]
fn same_named_children_of_different_parents_stay_with_their_launcher() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut parents = Vec::new();
    let mut children = Vec::new();
    for (ordinal, role, child_id, cost) in [
        (0, "planner", "planner-audit", 1.0),
        (1, "coder", "coder-audit", 2.0),
    ] {
        let mut parent = agent(
            Path::new("/repo/lane"),
            role,
            "claude",
            10 + i64::from(ordinal),
        );
        parent.team = Some("forge".to_owned());
        parent.role = Some(role.to_owned());
        parent.launch_ordinal = Some(ordinal);
        let transcript = dir.path().join(format!("{child_id}.jsonl"));
        std::fs::write(
            &transcript,
            format!(
                "{{\"timestamp\":\"2026-01-01T10:00:01.000Z\",\"costUSD\":{cost},\"requestId\":\"{child_id}\",\"message\":{{\"id\":\"{child_id}\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n"
            ),
        )
        .expect("write child transcript");
        let mut child = agent(
            Path::new("/repo/lane"),
            child_id,
            "claude",
            30 + i64::from(ordinal),
        );
        child.name = Some("audit".to_owned());
        child.name_explicit = true;
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child.profile = Some("reviewer".to_owned());
        child.transcript_path = Some(transcript.to_string_lossy().into_owned());
        parents.push(parent);
        children.push(child);
    }
    let agents = parents.into_iter().chain(children).collect::<Vec<_>>();

    let report = build_for(&agents);
    let members = &report.groups[0].members;
    let planner = members
        .iter()
        .find(|member| member.role.as_deref() == Some("planner"))
        .expect("planner member");
    let coder = members
        .iter()
        .find(|member| member.role.as_deref() == Some("coder"))
        .expect("coder member");

    assert_eq!(planner.cost_usd, Some(1.0));
    assert_eq!(coder.cost_usd, Some(2.0));
    assert_eq!(planner.subagents[0].count, 1);
    assert_eq!(planner.subagents[0].cost_usd, Some(1.0));
    assert_eq!(coder.subagents[0].count, 1);
    assert_eq!(coder.subagents[0].cost_usd, Some(2.0));
    assert_eq!(report.totals.cost_usd, Some(3.0));
}

#[test]
fn all_in_cost_sums_child_slots_in_stable_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    parent.team = Some("forge".to_owned());
    parent.role = Some("planner".to_owned());
    let mut agents = vec![parent.clone()];
    for (ordinal, child_id, cost) in [
        (0, "child-a", 0.1_f64),
        (1, "child-b", 0.2_f64),
        (2, "child-c", 0.3_f64),
    ] {
        let transcript = dir.path().join(format!("{child_id}.jsonl"));
        std::fs::write(
            &transcript,
            format!(
                "{{\"timestamp\":\"2026-01-01T10:00:01.000Z\",\"costUSD\":{cost},\"requestId\":\"{child_id}\",\"message\":{{\"id\":\"{child_id}\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n"
            ),
        )
        .expect("write child transcript");
        let mut child = agent(Path::new("/repo/lane"), child_id, "claude", 30 + ordinal);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child.profile = Some("reviewer".to_owned());
        child.transcript_path = Some(transcript.to_string_lossy().into_owned());
        agents.push(child);
    }

    let report = build_for(&agents);
    let member = &report.groups[0].members[0];
    let expected = 0.1_f64 + 0.2_f64 + 0.3_f64;

    assert_eq!(member.cost_usd, Some(expected));
    assert_eq!(member.subagents[0].cost_usd, Some(expected));
}

#[test]
fn launched_child_without_a_retained_parent_is_not_a_member() {
    let dir = tempfile::tempdir().expect("tempdir");
    let transcript = dir.path().join("child.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            r#"{"timestamp":"2026-01-01T10:00:01.000Z","costUSD":2.0,"requestId":"child","message":{"id":"child","usage":{"input_tokens":20,"output_tokens":2}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let mut child = agent(Path::new("/repo/lane"), "child", "claude", 30);
    child.parent_agent_id = Some(AgentSessionId::from("missing"));
    child.launch_depth = Some(1);
    child.transcript_path = Some(transcript.to_string_lossy().into_owned());
    child.tool_calls.insert("exec".to_owned(), 1);

    let report = build_for(&[child]);

    assert_eq!(report.totals.agents, 0);
    assert!(report.groups.is_empty());
    assert_eq!(report.totals.cost_usd, None);
}

#[test]
fn team_roles_and_provider_kinds_keep_distinct_slots() {
    let mut planner = agent(Path::new("/repo/lane"), "planner", "claude", 10);
    planner.team = Some("forge".to_owned());
    planner.role = Some("planner".to_owned());
    planner.launch_ordinal = Some(0);
    planner.tool_calls.insert("read".to_owned(), 1);
    let mut coder = agent(Path::new("/repo/lane"), "coder", "codex", 11);
    coder.team = Some("forge".to_owned());
    coder.role = Some("coder".to_owned());
    coder.launch_ordinal = Some(1);
    coder.tool_calls.insert("exec".to_owned(), 1);
    let mut other_kind = coder.clone();
    other_kind.agent_id = "claude-coder".into();
    other_kind.kind = AgentKind::new_unchecked("claude");

    let report = build_for(&[planner, coder, other_kind]);
    assert_eq!(report.groups[0].members.len(), 3);
}

#[test]
fn identical_team_roles_in_different_lanes_keep_distinct_slots() {
    let mut auth = agent(Path::new("/repo/lane"), "auth-coder", "codex", 10);
    auth.team = Some("forge".to_owned());
    auth.role = Some("coder".to_owned());
    crate::testkit::set_lane(&mut auth, "auth");
    auth.tool_calls.insert("exec".to_owned(), 1);
    let mut docs = agent(Path::new("/repo/lane"), "docs-coder", "codex", 20);
    docs.team = Some("forge".to_owned());
    docs.role = Some("coder".to_owned());
    crate::testkit::set_lane(&mut docs, "docs");
    docs.tool_calls.insert("exec".to_owned(), 1);

    let report = build_for(&[auth, docs]);
    assert_eq!(report.groups[0].members.len(), 2);
    assert_eq!(report.groups[0].totals.agents, 2);
    assert!(
        report.groups[0]
            .members
            .iter()
            .all(|member| member.sessions == 1)
    );
}

#[test]
fn roleless_cohorts_and_reused_panes_fold() {
    let mut first = agent(Path::new("/repo/lane"), "one", "codex", 10);
    first.launch_group = Some("group".to_owned());
    first.launch_ordinal = Some(0);
    first.tool_calls.insert("exec".to_owned(), 1);
    let mut continuation = agent(Path::new("/repo/lane"), "two", "codex", 20);
    continuation.launch_group = Some("group".to_owned());
    continuation.launch_ordinal = Some(0);
    let mut pane_first = agent(Path::new("/repo/lane"), "pane-one", "claude", 30);
    pane_first.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
    ));
    pane_first.tool_calls.insert("read".to_owned(), 1);
    let mut pane_second = agent(Path::new("/repo/lane"), "pane-two", "claude", 40);
    pane_second.pane = pane_first.pane.clone();

    let report = build_for(&[first, continuation, pane_first, pane_second]);
    let sessions = report.groups[0]
        .members
        .iter()
        .map(|member| member.sessions)
        .collect::<Vec<_>>();
    assert_eq!(sessions, [2, 2]);
}

#[test]
fn sessions_of_one_launch_fold_into_one_seat() {
    let pane = |id| {
        Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
            crate::ids::MuxName::Tmux,
            id,
        )))
    };
    let session = |id, kind, epoch, pane| {
        let mut session = agent(
            Path::new("/repo/lane"),
            id,
            kind,
            10 + 20 * i64::from(epoch),
        );
        session.launch_id = Some(AgentSessionId::from("launch"));
        session.epoch = epoch;
        session.pane = pane;
        session.tool_calls.insert("exec".to_owned(), 1);
        session
    };
    let moved = [
        session("one", "claude", 0, pane("%1")),
        session("two", "claude", 1, pane("%2")),
    ];
    let paneless = [
        session("one", "claude", 0, None),
        session("two", "claude", 1, pane("%2")),
        session("three", "claude", 2, None),
    ];
    let other_provider = [
        session("one", "claude", 0, None),
        session("two", "codex", 1, None),
    ];
    let mut cleared_under_a_name = [
        session("one", "claude", 0, pane("%1")),
        session("two", "claude", 0, pane("%1")),
    ];
    cleared_under_a_name[0].name = Some("fix".to_owned());
    cleared_under_a_name[0].name_explicit = true;
    let mut role_on_another_provider = [
        session("one", "claude", 0, pane("%1")),
        session("two", "codex", 1, pane("%2")),
    ];
    for record in &mut role_on_another_provider {
        record.team = Some("forge".to_owned());
        record.role = Some("coder".to_owned());
    }
    let mut linked_clear = session("linked-clear", "claude", 0, pane("%1"));
    linked_clear.registered_at = Some(at(20));
    let mut hand_started = [
        session("cleared", "claude", 0, pane("%1")),
        session("launch", "claude", 0, pane("%1")),
        linked_clear.clone(),
        session("two", "codex", 1, pane("%2")),
    ];
    hand_started[0].launch_id = None;
    hand_started[1].launch_id = None;
    let mut hand_started_clear_only = [session("launch", "claude", 0, pane("%1")), linked_clear];
    hand_started_clear_only[0].launch_id = None;

    for (case, records) in [
        ("moved", moved.to_vec()),
        ("paneless", paneless.to_vec()),
        ("other provider", other_provider.to_vec()),
        ("cleared under a name", cleared_under_a_name.to_vec()),
        (
            "role on another provider",
            role_on_another_provider.to_vec(),
        ),
        ("hand started", hand_started.to_vec()),
        ("hand started clear only", hand_started_clear_only.to_vec()),
    ] {
        for records in [
            records.clone(),
            records.iter().rev().cloned().collect::<Vec<_>>(),
        ] {
            let refs = records.iter().collect::<Vec<_>>();
            let groups = slot_groups(&refs, &unbounded_lifetimes(records.iter()));
            assert_eq!(groups.len(), 1, "{case}");
            let report = build_for(&records);
            assert_eq!(report.totals.agents, 1, "{case}");
            let member = &report.groups[0].members[0];
            assert_eq!(member.sessions as usize, records.len(), "{case}");
            assert_eq!(member.tool_calls, records.len() as u64, "{case}");
        }
    }

    let mut kept = session("one", "claude", 0, pane("%1"));
    kept.ended_at = Some(at(20));
    let mut reservation = session("launch_reservation", "codex", 1, None);
    reservation.tool_calls.clear();
    reservation.status = crate::agents::AgentStatus::Failed;
    assert!(!reservation.stands());
    let report = build_for(&[kept, reservation]);
    let member = &report.groups[0].members[0];
    assert_eq!(
        (member.sessions, member.presence, member.kind.as_str()),
        (1, Presence::Exited, "claude")
    );

    let mut replaced = session("one", "claude", 0, pane("%1"));
    replaced.ended_at = Some(at(20));
    let mut failed = session("launch_failed", "claude", 1, pane("%2"));
    failed.launch_bound = true;
    failed.status = crate::agents::AgentStatus::Failed;
    let report = build_for(&[replaced, failed]);
    let member = &report.groups[0].members[0];
    assert_eq!((member.sessions, member.presence), (2, Presence::Exited));

    let mut resumed = session("one", "claude", 1, None);
    resumed.launch_id = Some(AgentSessionId::from("launch_resumed"));
    resumed.team = Some("forge".to_owned());
    resumed.role = Some("coder".to_owned());
    let mut stray = session("launch_resumed", "claude", 0, None);
    stray.launch_id = None;
    stray.channel = None;
    let refs = [&resumed, &stray];
    let groups = slot_groups(&refs, &unbounded_lifetimes([&resumed, &stray]));
    assert_eq!(groups.len(), 2);

    let mut other_kind_root = session("launch", "codex", 0, pane("%2"));
    other_kind_root.launch_id = None;
    let epoch_zero_clear = session("linked-clear", "claude", 0, pane("%1"));
    let refs = [&other_kind_root, &epoch_zero_clear];
    let groups = slot_groups(&refs, &unbounded_lifetimes(refs));
    assert_eq!(groups.len(), 2);

    let mut swapped_child = moved;
    let mut parent = session("parent", "claude", 0, None);
    parent.launch_id = None;
    for child in &mut swapped_child {
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
    }
    let [first, second] = swapped_child;
    let report = build_for(&[parent, first, second]);
    assert_eq!(report.groups[0].members[0].subagents[0].count, 1);
}

#[test]
fn a_launch_takes_the_slot_of_its_earliest_dated_session() {
    let session = |id: &str, launch: &str, named: bool, registered| {
        let mut session = agent(Path::new("/repo/lane"), id, "claude", registered);
        session.launch_id = Some(AgentSessionId::from(launch));
        session.name = named.then(|| "fix".to_owned());
        session.name_explicit = named;
        session
    };
    let first = session("first", "launch", true, 10);
    let mut undated = session("second", "launch", false, 20);
    undated.registered_at = None;
    let mut tied = session("second", "launch", false, 20);
    tied.registered_at = first.registered_at;
    let relaunched = session("third", "relaunch", true, 50);

    let mut seats = Vec::new();
    for (case, second) in [("undated", undated), ("tied", tied)] {
        let forward = [&first, &second, &relaunched];
        let reversed = [&relaunched, &second, &first];
        for records in [forward, reversed] {
            let groups = slot_groups(&records, &unbounded_lifetimes(records));
            seats.push((case, groups.len()));
        }
    }
    assert_eq!(
        seats,
        [("undated", 1), ("undated", 1), ("tied", 1), ("tied", 1)]
    );
}

#[test]
fn a_child_counts_once_under_the_session_that_spawned_it() {
    let lane = Path::new("/repo/lane");
    let started = agent(lane, "started", "claude", 10);
    let mut resumed = agent(lane, "cleared", "claude", 20);
    resumed.launch_id = Some(AgentSessionId::from("resumed-launch"));
    resumed.prior_launch_ids = vec![started.agent_id.clone()];
    let mut native = agent(lane, "native", "claude", 30);
    native.parent_agent_id = Some(started.agent_id.clone());
    let mut launched = agent(lane, "launched", "claude", 40);
    launched.parent_agent_id = Some(started.agent_id.clone());
    launched.launch_depth = Some(1);

    let children = |agents: &[AgentState]| {
        let report = build_with(agents, std::slice::from_ref(&native), &[]);
        [10, 20].map(|registered| {
            report
                .groups
                .iter()
                .flat_map(|group| &group.members)
                .filter(|member| member.registered_at == Some(at(registered)))
                .flat_map(|member| &member.subagents)
                .map(|stat| stat.count)
                .sum::<u32>()
        })
    };
    assert_eq!(
        [
            children(&[started.clone(), resumed.clone(), launched.clone()]),
            children(&[resumed.clone(), started, launched.clone()]),
            children(&[resumed, launched]),
        ],
        [[2, 0], [2, 0], [0, 2]]
    );
}

#[test]
fn launches_sharing_a_recycled_pane_stay_distinct() {
    let [first, second] = ["first", "second"].map(|id| {
        let mut agent = agent(Path::new("/repo/lane"), id, "claude", 10);
        agent.launch_id = Some(AgentSessionId::from(format!("launch-{id}")));
        agent.pane = Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
            crate::ids::MuxName::Tmux,
            "%1",
        )));
        agent.tool_calls.insert("exec".to_owned(), 1);
        agent
    });

    assert_eq!(build_for(&[first, second]).totals.agents, 2);
}

#[test]
fn exited_presence_wall_clock_and_teamless_order_are_honest() {
    let mut team = agent(Path::new("/repo/lane"), "team", "codex", 10);
    team.team = Some("forge".to_owned());
    team.role = Some("coder".to_owned());
    team.ended_at = Some(at(20));
    team.tool_calls.insert("exec".to_owned(), 1);
    let mut stray = agent(Path::new("/repo/lane"), "stray", "claude", 30);
    stray.tool_calls.insert("read".to_owned(), 1);

    let report = build_for(&[team, stray]);
    assert_eq!(report.groups.len(), 2);
    assert_eq!(report.groups[0].team.as_ref().unwrap().name, "forge");
    assert!(report.groups[1].team.is_none());
    assert_eq!(report.groups[0].members[0].presence, Presence::Exited);
    assert_eq!(report.totals.wall_clock_secs, 30);
    assert_eq!(report.totals.cost_usd, None);
}

#[test]
fn agents_without_a_recorded_contribution_are_omitted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut idle = agent(Path::new("/repo/lane"), "idle", "claude", 10);
    idle.team = Some("idle-team".to_owned());
    idle.role = Some("planner".to_owned());
    let mut contributor = agent(Path::new("/repo/lane"), "contributor", "codex", 20);
    contributor.team = Some("forge".to_owned());
    contributor.role = Some("coder".to_owned());
    contributor.tool_calls.insert("exec".to_owned(), 1);
    let mut turn_contributor = agent(
        Path::new("/repo/lane"),
        "turn-contributor",
        "antigravity",
        30,
    );
    turn_contributor.team = Some("durable".to_owned());
    turn_contributor.role = Some("reviewer".to_owned());
    turn_contributor.turn_started_at = Some(at(35));

    let agents = [idle, contributor, turn_contributor];
    let report = build_for(&agents);

    assert_eq!(report.totals.agents, 2);
    assert_eq!(report.groups.len(), 2);
    assert!(
        report
            .groups
            .iter()
            .filter_map(|group| group.team.as_ref())
            .all(|team| team.name != "idle-team")
    );
    let members = report
        .groups
        .iter()
        .flat_map(|group| group.members.iter())
        .collect::<Vec<_>>();
    assert!(
        members
            .iter()
            .any(|member| member.handle == "@coder" && member.active_secs.is_none())
    );
    let durable = members
        .iter()
        .find(|member| member.handle == "@reviewer")
        .expect("turn contributor");
    assert_eq!(durable.active_secs, None);
    assert_eq!(durable.tool_calls, 0);
    assert_eq!(durable.compactions, 0);
    assert_eq!(durable.tokens, EffortTokens::default());
    assert_eq!(durable.cost_usd, None);

    let refs = agents.iter().collect::<Vec<_>>();
    let lifetimes = unbounded_lifetimes(agents.iter());
    let active_secs = BTreeMap::new();
    let pricing_cache_path = dir.path().join("prices.json");
    let report = build(AttributionRequest {
        agents: &refs,
        lifetimes: &lifetimes,
        peers: &refs,
        subagents: &[],
        transcript: &[],
        me: None,
        active_secs: &active_secs,
        pricing_cache_path: &pricing_cache_path,
        require_contribution: true,
        scope: AttributionScope::default(),
        now: at(100),
    });

    assert_eq!(report.totals.agents, 1);
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].team.as_ref().unwrap().name, "forge");
}

#[test]
fn transcript_counts_exclude_legacy_paste_fragments() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::ids::WorkspaceId::from_project_root(Path::new("/repo/lane"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id, dir.path()).unwrap();
    let planner = agent(Path::new("/repo/lane"), "planner-session", "claude", 10);
    let human = crate::agents::sanitize_user_prompt(Some(
        "<pasted_content id=\"human\">\nplease review\n</pasted_content id=\"human\">",
    ))
    .unwrap();
    for (kind, text) in [
        (TranscriptKind::Prompt, "<pasted_content id=\"a\">"),
        (TranscriptKind::Wait, "Implement is yours."),
        (TranscriptKind::Prompt, "</pasted_content id=\"a\">"),
        (TranscriptKind::Prompt, human.as_str()),
    ] {
        let entry = TranscriptEntry::new(
            at(50),
            planner.kind.clone(),
            planner.agent_id.clone(),
            kind,
            text.to_owned(),
        );
        crate::transcript::append(&paths, &entry).unwrap();
    }

    let transcript = crate::transcript::read_all(&paths).unwrap();
    let report = build_with(&[planner], &[], &transcript);
    assert_eq!(report.totals.messages.from_user, 1);
}

#[test]
fn transcript_counts_messages_asks_and_sent_credit_per_slot() {
    let mut planner = agent(Path::new("/repo/lane"), "planner-session", "claude", 10);
    planner.team = Some("forge".to_owned());
    planner.role = Some("planner".to_owned());
    crate::testkit::set_lane(&mut planner, "feature");
    let mut coder = agent(Path::new("/repo/lane"), "coder-session", "codex", 20);
    coder.team = Some("forge".to_owned());
    coder.role = Some("coder".to_owned());
    crate::testkit::set_lane(&mut coder, "feature");
    let mut docs_coder = agent(Path::new("/repo/lane"), "docs-coder", "codex", 30);
    docs_coder.team = Some("forge".to_owned());
    docs_coder.role = Some("coder".to_owned());
    crate::testkit::set_lane(&mut docs_coder, "docs");

    let entry = |kind: &str, id: &str, entry| {
        TranscriptEntry::new(
            at(50),
            AgentKind::new_unchecked(kind),
            AgentSessionId::from(id),
            entry,
            String::new(),
        )
    };
    let mut received = entry("codex", "coder-session", TranscriptKind::Message);
    received.channel = Some(crate::ids::LaneName::dashed("feature"));
    received.from = Some("@planner".to_owned());
    let mut cross_lane = entry("codex", "docs-coder", TranscriptKind::Message);
    cross_lane.channel = Some(crate::ids::LaneName::dashed("docs"));
    cross_lane.from = Some("@planner#feature".to_owned());
    let mut system_nudge = entry("claude", "planner-session", TranscriptKind::Prompt);
    system_nudge.from = Some("rimz".to_owned());
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcdef").expect("ask id");
    let mut ask = entry("claude", "planner-session", TranscriptKind::Ask);
    ask.id = Some(ask_id.clone());
    let mut answer = entry("claude", "planner-session", TranscriptKind::Answer);
    answer.id = Some(ask_id);
    let mut unrelated_answer = entry("claude", "planner-session", TranscriptKind::Answer);
    unrelated_answer.id =
        Some(crate::ids::AskId::parse("ask_0123456789abcdee").expect("unrelated ask id"));
    let transcript = vec![
        entry("claude", "planner-session", TranscriptKind::Prompt),
        ask,
        answer,
        unrelated_answer,
        received,
        cross_lane,
        system_nudge,
    ];

    let report = build_with(&[planner, coder, docs_coder], &[], &transcript);
    let members = report.groups[0].members.iter().collect::<Vec<_>>();
    let planner = members
        .iter()
        .find(|member| member.handle == "@planner")
        .expect("planner");
    assert_eq!(planner.asks, 1);
    assert_eq!(planner.asks_answered, 1);
    assert_eq!(
        planner.messages,
        MessageCounts {
            from_user: 1,
            from_teammates: 0,
            to_teammates: 2,
        }
    );
    assert_eq!(report.totals.asks, 1);
    assert_eq!(report.totals.asks_answered, 1);
    assert_eq!(report.totals.messages.from_user, 1);
    assert_eq!(report.totals.messages.from_teammates, 2);
}

#[test]
fn subagents_group_by_task_and_join_durable_child_cost() {
    let dir = tempfile::tempdir().expect("tempdir");
    let transcript = dir.path().join("parent.jsonl");
    let subagent_dir = dir.path().join("parent/subagents");
    std::fs::create_dir_all(&subagent_dir).unwrap();
    std::fs::write(&transcript, "").unwrap();
    for (child, cost) in [
        ("explore-one", 1.25),
        ("explore-two", 2.0),
        ("untyped", 0.5),
    ] {
        std::fs::write(
            subagent_dir.join(format!("agent-{child}.jsonl")),
            format!(
                "{{\"timestamp\":\"2026-01-01T10:00:01.000Z\",\"costUSD\":{cost},\"requestId\":\"{child}\",\"isSidechain\":true,\"message\":{{\"id\":\"{child}\",\"model\":\"child-model\",\"usage\":{{\"input_tokens\":20,\"output_tokens\":2}}}}}}\n"
            ),
        )
        .unwrap();
    }
    let mut parent = agent(Path::new("/repo/lane"), "parent", "claude", 10);
    parent.team = Some("forge".to_owned());
    parent.role = Some("planner".to_owned());
    parent.transcript_path = Some(transcript.to_string_lossy().into_owned());
    let mut explore_one = agent(Path::new("/repo/lane"), "explore-one", "claude", 20);
    explore_one.parent_agent_id = Some(AgentSessionId::from("parent"));
    explore_one.task = Some("Explore".to_owned());
    let mut explore_two = agent(Path::new("/repo/lane"), "explore-two", "claude", 30);
    explore_two.parent_agent_id = Some(AgentSessionId::from("parent"));
    explore_two.task = Some("Explore".to_owned());
    let mut described = agent(Path::new("/repo/lane"), "described", "claude", 40);
    described.parent_agent_id = Some(AgentSessionId::from("parent"));
    described.task = Some("Inspect every parser call site".to_owned());

    let report = build_with(&[parent], &[explore_one, explore_two, described], &[]);
    let stats = &report.groups[0].members[0].subagents;

    assert_eq!(
        stats,
        &[
            SubagentStat {
                active_secs: None,
                task: Some("explore".to_owned()),
                count: 2,
                fast: false,
                cost_usd: Some(3.25),
            },
            SubagentStat {
                active_secs: None,
                task: None,
                count: 2,
                fast: false,
                cost_usd: Some(0.5),
            },
        ]
    );
}

#[test]
fn subagent_type_rejects_descriptions_and_unbounded_labels() {
    assert_eq!(subagent_type(Some("Explore")), Some("explore".to_owned()));
    assert_eq!(
        subagent_type(Some("general-purpose")),
        Some("general-purpose".to_owned())
    );
    assert_eq!(subagent_type(Some("Inspect auth retries")), None);
    assert_eq!(subagent_type(Some(&"x".repeat(25))), None);
}

#[test]
fn sent_messages_alone_are_a_contribution() {
    let idle = agent(Path::new("/repo/lane"), "idle", "claude", 10);
    let mut sent = TranscriptEntry::new(
        at(50),
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("receiver"),
        TranscriptKind::Message,
        "hello".to_owned(),
    );
    sent.channel = Some(crate::ids::LaneName::dashed("lane"));
    sent.from = Some("@claude".to_owned());

    let report = build_with(&[idle], &[], &[sent]);

    assert_eq!(report.totals.agents, 1);
    assert_eq!(report.groups[0].members[0].messages.to_teammates, 1);
}

#[test]
fn a_message_sent_under_trunks_routing_name_credits_the_trunk_member() {
    for (suffix, credited) in [
        (Some("root"), 1),
        (None, 1),
        (Some("main"), 0),
        (Some("repo"), 0),
    ] {
        let trunk = agent(Path::new("/repo"), "trunk", "claude", 10);
        let mut sent = TranscriptEntry::new(
            at(50),
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("receiver"),
            TranscriptKind::Message,
            "hello".to_owned(),
        );
        sent.channel = Some(crate::ids::LaneName::dashed(crate::ids::LaneName::TRUNK));
        sent.from = Some(suffix.map_or_else(|| "@claude".to_owned(), |s| format!("@claude#{s}")));
        let report = build_with(&[trunk], &[], &[sent]);
        let sent_by_trunk = report
            .groups
            .first()
            .map_or(0, |group| group.members[0].messages.to_teammates);
        assert_eq!(sent_by_trunk, credited, "{suffix:?}");
    }
}

#[test]
fn petname_sent_messages_are_credited_despite_short_list_handle() {
    let mut idle = agent(Path::new("/repo/lane"), "idle", "claude", 10);
    idle.name = Some("calm-fox".to_owned());
    let mut sent = TranscriptEntry::new(
        at(50),
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("receiver"),
        TranscriptKind::Message,
        "hello".to_owned(),
    );
    sent.channel = Some(crate::ids::LaneName::dashed("lane"));
    sent.from = Some("@calm-fox#lane".to_owned());
    let report = build_with(&[idle], &[], &[sent]);
    assert_eq!(report.totals.agents, 1);
    assert_eq!(report.groups[0].members[0].messages.to_teammates, 1);
}

#[test]
fn same_handle_sent_messages_credit_the_seat_registered_before_each_send() {
    let seat = |id: &str, registered| {
        let mut seat = agent(Path::new("/repo/lane"), id, "claude", registered);
        seat.name = Some("wise-route".to_owned());
        seat
    };
    let sent = |seconds| {
        let mut sent = TranscriptEntry::new(
            at(seconds),
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("receiver"),
            TranscriptKind::Message,
            "hello".to_owned(),
        );
        sent.channel = Some(crate::ids::LaneName::dashed("lane"));
        sent.from = Some("@wise-route".to_owned());
        sent
    };
    let transcript = [sent(5), sent(50), sent(150), sent(160)];
    for seats in [
        [seat("first", 10), seat("second", 100)],
        [seat("second", 100), seat("first", 10)],
    ] {
        let report = build_with(&seats, &[], &transcript);
        let sent_by = |registered| {
            report.groups[0]
                .members
                .iter()
                .find(|member| member.registered_at == Some(at(registered)))
                .map_or(0, |member| member.messages.to_teammates)
        };
        assert_eq!((sent_by(10), sent_by(100)), (1, 2));
    }
}

#[test]
fn session_id_sent_messages_credit_any_folded_session_across_lanes() {
    let foreign_root = Path::new("/x/root");
    let make_foreign = |id: &str, kind: &str, role: &str, registered: i64| {
        let mut seat = agent(foreign_root, id, kind, registered);
        seat.lane = Some(crate::ids::Lane::own(
            crate::ids::LaneHome::Foreign,
            foreign_root.to_string_lossy(),
        ));
        seat.team = Some("forge".to_owned());
        seat.role = Some(role.to_owned());
        seat
    };
    let coder_old = make_foreign("sess-coder-old", "claude", "coder", 10);
    let coder_new = make_foreign("sess-coder-new", "claude", "coder", 100);
    let mut other_coder = agent(Path::new("/repo/other"), "sess-other-coder", "claude", 10);
    other_coder.team = Some("forge".to_owned());
    other_coder.role = Some("coder".to_owned());
    other_coder.tool_calls.insert("exec".to_owned(), 1);

    let msg = |seconds: i64, receiver: &str, channel: &str, from: &str| {
        let mut entry = TranscriptEntry::new(
            at(seconds),
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from(receiver),
            TranscriptKind::Message,
            "update".to_owned(),
        );
        entry.channel = Some(crate::ids::LaneName::dashed(channel));
        entry.from = Some(from.to_owned());
        entry
    };
    let transcript = [
        msg(5, "sess-reviewer", "root", "@sess-coder-old"),
        msg(50, "sess-reviewer", "root", "@sess-coder-old"),
        msg(150, "sess-other-reviewer", "other", "@sess-coder-new"),
    ];

    let report = build_with(&[coder_old, coder_new, other_coder], &[], &transcript);
    let members = &report.groups[0].members;
    let foreign = members
        .iter()
        .find(|member| member.sessions == 2)
        .expect("foreign root coder should stay in report via sent-message credit");
    assert_eq!(foreign.messages.to_teammates, 2);
    let other = members
        .iter()
        .find(|member| member.sessions == 1)
        .expect("other lane coder");
    assert_eq!(other.messages.to_teammates, 0);
}

#[test]
fn member_prefers_context_model_and_effort_over_durable_scalars() {
    use crate::agents::AgentContext;

    let lane = Path::new("/repo/lane");
    let make = |id: &str, name: &str, ctx_model: Option<&str>, ctx_effort: Option<&str>| {
        let mut seat = agent(lane, id, "antigravity", 10);
        seat.name = Some(name.to_owned());
        seat.name_explicit = true;
        seat.model = Some("gemini-4-neon".to_owned());
        seat.effort = Some("high".to_owned());
        seat.tool_calls.insert("read_file".to_owned(), 1);
        if ctx_model.is_some() || ctx_effort.is_some() {
            seat.context = Some(AgentContext {
                model_id: ctx_model.map(str::to_owned),
                effort: ctx_effort.map(str::to_owned),
                ..AgentContext::new("antigravity", at(20))
            });
        }
        seat
    };

    let seats = [
        make("both", "both", Some("Gemini 4 Hydrogen"), Some("medium")),
        make("model-only", "model-only", Some("gemini-4-hydrogen"), None),
        make("effort-only", "effort-only", None, Some("xhigh")),
        make("scalar-only", "scalar-only", None, None),
    ];
    let report = build_with(&seats, &[], &[]);
    let by_name = |name: &str| {
        let member = report.groups[0]
            .members
            .iter()
            .find(|member| member.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("missing member {name}"));
        (member.model.clone(), member.effort.clone())
    };
    assert_eq!(
        vec![
            ("both", by_name("both")),
            ("model-only", by_name("model-only")),
            ("effort-only", by_name("effort-only")),
            ("scalar-only", by_name("scalar-only")),
        ],
        vec![
            (
                "both",
                (
                    Some("Gemini 4 Hydrogen".to_owned()),
                    Some("medium".to_owned())
                )
            ),
            (
                "model-only",
                (
                    Some("gemini-4-hydrogen".to_owned()),
                    Some("high".to_owned())
                )
            ),
            (
                "effort-only",
                (Some("gemini-4-neon".to_owned()), Some("xhigh".to_owned()))
            ),
            (
                "scalar-only",
                (Some("gemini-4-neon".to_owned()), Some("high".to_owned()))
            ),
        ],
    );
}

#[test]
fn member_carries_profile_for_rendering_without_changing_schema_ten_json() {
    let lane = Path::new("/repo/lane");
    let mut seat = agent(lane, "profiled", "claude", 10);
    seat.profile = Some("~debugger".to_owned());
    seat.tool_calls.insert("exec".to_owned(), 1);
    let report = build_with(&[seat], &[], &[]);

    assert_eq!(
        report.groups[0].members[0].profile.as_deref(),
        Some("~debugger")
    );
    let json = serde_json::to_value(&report).expect("serialize attribution");
    let member = &json["groups"][0]["members"][0];
    assert_eq!(json["schema"], 10);
    assert_eq!(member.as_object().map(serde_json::Map::len), Some(24));
    assert!(member.get("profile").is_none());
}
