use super::*;

use crate::agents::{LocalSessionObservation, LocalSessionProjection, LocalSessionState};
use crate::diag::record::{DiagEvent, LocalSessionBindRejectReason};
use crate::ids::{AgentKind, AgentSessionId};

fn observation(
    id: &str,
    created_secs_ago: i64,
    event_secs_ago: Option<i64>,
    fresh_binding_secs_ago: Option<i64>,
) -> LocalSessionObservation {
    let event_at = event_secs_ago.map(ago);
    LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("kiro"),
        session_id: AgentSessionId::from(id),
        workspace: PathBuf::from("/repo/main"),
        transcript_path: PathBuf::from(format!("/kiro/{id}/messages.jsonl")),
        created_at: ago(created_secs_ago),
        fresh_binding_at: fresh_binding_secs_ago.map(ago),
        first_event_at: event_at,
        last_activity: event_at.unwrap_or_else(|| ago(created_secs_ago)),
        projection: LocalSessionProjection::Lifecycle(Box::new(LocalSessionState {
            status: if event_at.is_some() {
                AgentStatus::Running
            } else {
                AgentStatus::Idle
            },
            phase: if event_at.is_some() {
                TurnPhase::Reasoning
            } else {
                TurnPhase::Idle
            },
            latest_prompt: event_at.map(|_| "ping".to_owned()),
            native_prompt_detail: None,
            waiting_since: None,
            usage: event_at.map(|_| crate::agents::AgentUsageSummary::from_percent(12)),
        })),
    }
}

fn lifecycle_state(observation: &mut LocalSessionObservation) -> &mut LocalSessionState {
    let LocalSessionProjection::Lifecycle(state) = &mut observation.projection else {
        panic!("lifecycle projection")
    };
    state
}

fn event_observation(
    id: &str,
    created_secs_ago: i64,
    event_secs_ago: i64,
) -> LocalSessionObservation {
    observation(
        id,
        created_secs_ago,
        Some(event_secs_ago),
        Some(created_secs_ago),
    )
}

fn newborn_observation(id: &str, created_secs_ago: i64) -> LocalSessionObservation {
    observation(id, created_secs_ago, None, Some(created_secs_ago))
}

fn identity_observation(kind: &str, id: &str, last_secs_ago: i64) -> LocalSessionObservation {
    let mut observation = observation(id, 20, Some(last_secs_ago), Some(20));
    observation.kind = AgentKind::new_unchecked(kind);
    observation.transcript_path = PathBuf::from(format!("/{kind}/{id}.jsonl"));
    observation.projection = LocalSessionProjection::IdentityOnly;
    observation
}

#[test]
fn local_session_tokenizing_is_bounded_per_simple_pane_and_kind() {
    let panes: Vec<_> = (0..8)
        .map(|index| pane(&format!("%{index}"), "kiro-cli chat", "/repo/main"))
        .collect();
    let observations = (0..32)
        .map(|index| {
            let kind = if index % 2 == 0 { "kiro" } else { "claude" };
            let mut observation = identity_observation(kind, &format!("sess-{index}"), 10);
            observation.workspace = PathBuf::from("/elsewhere");
            observation
        })
        .collect();
    crate::proc::command::TOKENIZE_CALLS.set(0);
    let (snapshot, diagnostics) =
        room(Vec::new()).with_local_sessions_and_diagnostics(&panes, observations);
    let calls = crate::proc::command::TOKENIZE_CALLS.get();
    assert!(
        calls > 0 && calls <= panes.len() * (2 + 1),
        "{calls} tokenizations"
    );
    assert!(snapshot.agents.is_empty());
    assert!(diagnostics.is_empty());
}

#[test]
fn pane_demand_preserves_full_scan_bindings_and_merged_rows() {
    for kind in ["claude", "codex", "antigravity"] {
        for scenario in [
            "stamped",
            "fenced",
            "co-resident",
            "resume",
            "launched-child",
            "reserved-missing",
            "provisional",
            "absent-pane",
            "paneless-recorded",
            "several-panes",
            "registered-only",
            "no-clock",
        ] {
            for reads_recorded in [false, true] {
                assert_demand_equivalence(kind, scenario, reads_recorded);
            }
        }
    }
}

fn assert_demand_equivalence(kind: &str, scenario: &str, reads_recorded: bool) {
    let observed = |id, created| {
        let mut observation = identity_observation(kind, id, 1);
        observation.created_at = ago(created);
        observation.fresh_binding_at = Some(ago(created));
        observation
    };
    let command = if kind == "antigravity" { "agy" } else { kind };
    let mut panes = vec![pane("%1", command, "/repo/tmp/../main")];
    panes[0].pane_process_start = Some(ago(100));
    let mut observations = vec![observed("history", 1000)];
    let mut agents = Vec::new();
    let mut expected_own = Vec::new();
    let mut expected_named = Vec::new();
    let mut expected_recorded = Vec::new();
    match scenario {
        "stamped" | "fenced" => {
            agents.push(agent(kind, "owned", AgentStatus::Idle, 1).in_pane("%1"));
            observations.push(observed("owned", 1000));
            expected_own.push("owned");
            expected_recorded.push("owned");
        }
        "co-resident" => {
            let mut old = agent(kind, "old", AgentStatus::Idle, 1).in_pane("%1");
            old.launch_id = Some(AgentSessionId::from("launch_old"));
            old.registered_at = Some(ago(600));
            let mut owner = agent(kind, "owned", AgentStatus::Running, 1).in_pane("%1");
            owner.launch_id = Some(AgentSessionId::from("launch_owned"));
            owner.registered_at = Some(ago(30));
            agents.extend([old, owner]);
            observations.extend([observed("old", 600), observed("owned", 20)]);
            expected_own.push("owned");
            expected_named.push("old");
            expected_recorded.extend(["old", "owned"]);
        }
        "resume" => {
            panes[0].resumed_session_id = Some(AgentSessionId::from("resumed"));
            observations.push(observed("resumed", 1000));
            expected_named.push("resumed");
        }
        "launched-child" => {
            let mut child = agent(kind, "owned", AgentStatus::Running, 1).in_pane("%1");
            child.launch_id = Some(AgentSessionId::from("launch_child"));
            child.parent_agent_id = Some(AgentSessionId::from("parent"));
            child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            child.launch_depth = Some(2);
            child.registered_at = Some(ago(30));
            agents.push(child);
            observations.extend([observed("owned", 1000), observed("other", 20)]);
            expected_own.push("owned");
            expected_recorded.push("owned");
        }
        "reserved-missing" => {
            let mut owner = agent(kind, "missing", AgentStatus::Idle, 1).in_pane("%1");
            owner.launch_id = Some(AgentSessionId::from("launch_missing"));
            owner.registered_at = Some(ago(30));
            agents.push(owner);
            observations.push(observed("other", 60));
            expected_own.push("missing");
            expected_recorded.push("missing");
        }
        "provisional" | "registered-only" => {
            let mut launch = agent(kind, "launch_new", AgentStatus::Idle, 1).in_pane("%1");
            launch.registered_at = Some(ago(30));
            agents.push(launch);
            observations.push(observed("new", 20));
            if scenario == "registered-only" {
                panes[0].pane_process_start = None;
            }
        }
        "absent-pane" => {
            agents.push(agent(kind, "absent", AgentStatus::Idle, 1).in_pane("%9"));
            observations.extend([observed("absent", 1000), observed("new", 20)]);
            expected_recorded.push("absent");
        }
        "paneless-recorded" => {
            agents.extend([
                agent(kind, "paneless", AgentStatus::Idle, 1),
                agent(kind, "paneless-old", AgentStatus::Idle, 1),
            ]);
            observations.extend([observed("paneless", 20), observed("paneless-old", 1000)]);
            expected_recorded.extend(["paneless", "paneless-old"]);
        }
        "several-panes" => {
            let mut newer = pane("%2", command, "/repo/main");
            newer.pane_process_start = Some(ago(30));
            panes.push(newer);
            observations.extend([observed("older", 60), observed("newer", 30)]);
        }
        "no-clock" => {
            panes[0].pane_process_start = None;
            observations.push(observed("other", 20));
        }
        _ => panic!("unknown fixture {scenario}"),
    }
    for agent in &mut agents {
        agent.worktree_path = Some("/repo/main".to_owned());
        agent.transcript_path = Some(format!("/hooks/{}.jsonl", agent.agent_id));
    }
    let mut snapshot = room(agents);
    if scenario == "fenced" {
        std::sync::Arc::make_mut(&mut snapshot.fenced_sessions).insert((
            AgentKind::new_unchecked(kind),
            AgentSessionId::from("owned"),
        ));
    }
    let admitted_count = panes.len();
    let other_kind = if kind == "claude" { "codex" } else { "claude" };
    for mut foreign in [
        pane("%7", other_kind, "/repo/main"),
        pane("%8", command, "/elsewhere"),
    ] {
        foreign.pane_process_start = Some(ago(50));
        panes.push(foreign);
    }
    let demands = snapshot.pane_session_demands(
        &panes,
        &AgentKind::new_unchecked(kind),
        &[PathBuf::from("/repo/main")],
    );
    let filtered = observations
        .iter()
        .filter(|observation| {
            demands.iter().any(|demand| {
                if observation.workspace != demand.workspace {
                    return false;
                }
                let named = demand
                    .panes
                    .iter()
                    .flat_map(|pane| pane.own.iter().chain(&pane.named))
                    .chain(demand.recorded.iter().filter(|_| reads_recorded))
                    .any(|named| named.id == observation.session_id);
                let window = demand.fresh_window(|id| {
                    observations
                        .iter()
                        .any(|observed| &observed.session_id == id)
                });
                named
                    || window
                        .zip(observation.fresh_binding_at)
                        .is_some_and(|(since, at)| at >= since)
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if scenario == "absent-pane" {
        assert_eq!(
            filtered
                .iter()
                .any(|observation| observation.session_id == "absent"),
            reads_recorded,
            "{kind}/{scenario} reads_recorded must toggle absent recorded observation"
        );
    }
    if scenario == "paneless-recorded" {
        assert_eq!(
            filtered
                .iter()
                .any(|observation| observation.session_id == "paneless-old"),
            reads_recorded,
            "{kind}/{scenario} reads_recorded must toggle older paneless recorded observation"
        );
    }
    let (limited, limited_diag) = snapshot
        .clone()
        .with_local_sessions_and_diagnostics(&panes, filtered);
    let (full, full_diag) = snapshot.with_local_sessions_and_diagnostics(&panes, observations);
    let pairs = |snapshot: &SidebarSnapshot| {
        snapshot
            .agents
            .iter()
            .map(|agent| {
                (
                    agent.kind.clone(),
                    agent.agent_id.clone(),
                    agent.pane.as_ref().map(|pane| pane.pane_id.clone()),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pairs(&limited),
        pairs(&full),
        "{kind}/{scenario} bound pairs"
    );
    if scenario == "paneless-recorded" {
        assert!(
            pairs(&full).contains(&(
                AgentKind::new_unchecked(kind),
                AgentSessionId::from("paneless"),
                Some(panes[0].pane_id.clone()),
            )),
            "{kind}/{scenario} full scan must bind and merge the paneless live row"
        );
    }
    assert_eq!(
        serde_json::to_value(&limited.agents).unwrap(),
        serde_json::to_value(&full.agents).unwrap(),
        "{kind}/{scenario} merged rows"
    );
    let ghosts = |diagnostics: Vec<DiagEvent>| {
        diagnostics
            .into_iter()
            .filter(|event| matches!(event, DiagEvent::GhostSessionBind { .. }))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ghosts(limited_diag.clone()),
        ghosts(full_diag.clone()),
        "{kind}/{scenario}"
    );
    let rejected = |diagnostics: Vec<DiagEvent>| {
        diagnostics
            .into_iter()
            .filter(|event| matches!(event, DiagEvent::LocalSessionBindRejected { .. }))
            .collect::<Vec<_>>()
    };
    let limited_rejections = rejected(limited_diag);
    let full_rejections = rejected(full_diag);
    assert!(
        limited_rejections
            .iter()
            .all(|event| full_rejections.contains(event)),
        "{kind}/{scenario}"
    );
    if !matches!(
        scenario,
        "launched-child" | "co-resident" | "registered-only" | "no-clock"
    ) {
        assert_eq!(limited_rejections, full_rejections, "{kind}/{scenario}");
    }
    assert_eq!(demands.len(), 1, "{kind}/{scenario} workspace demand");
    let demand = &demands[0];
    assert_eq!(demand.workspace, PathBuf::from("/repo/main"));
    assert_eq!(demand.panes.len(), admitted_count);
    let ids = |sessions: &[crate::agents::session::NamedSession]| {
        sessions
            .iter()
            .map(|session| session.id.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&demand.panes[0].own), expected_own, "{kind}/{scenario}");
    assert_eq!(
        ids(&demand.panes[0].named),
        expected_named,
        "{kind}/{scenario}"
    );
    assert_eq!(
        ids(&demand.recorded),
        expected_recorded,
        "{kind}/{scenario} recorded"
    );
    for session in &demand.recorded {
        assert_eq!(
            session.transcript_path,
            Some(PathBuf::from(format!("/hooks/{}.jsonl", session.id))),
            "{kind}/{scenario} recorded transcript hint"
        );
    }
    for session in demand.panes[0].own.iter().chain(&demand.panes[0].named) {
        assert_eq!(
            session.transcript_path,
            (scenario != "resume").then(|| PathBuf::from(format!("/hooks/{}.jsonl", session.id)))
        );
    }
    let expected_since = match scenario {
        "resume" | "no-clock" => None,
        "registered-only" => Some(ago(30)),
        _ => Some(ago(100)),
    };
    assert_eq!(
        demand.panes[0].fresh_since, expected_since,
        "{kind}/{scenario}"
    );
}

#[test]
fn pane_demand_recorded_carries_live_workspace_rows_for_wait_parity() {
    let mut pane_row = agent("antigravity", "pane-root", AgentStatus::Running, 10)
        .worktree("/repo/tmp/../main")
        .in_pane("%1");
    pane_row.transcript_path = Some("/agy/pane-root.jsonl".to_owned());

    let mut duplicate_pane_row =
        agent("antigravity", "pane-root", AgentStatus::Running, 9).worktree("/repo/main");
    duplicate_pane_row.transcript_path = Some("/agy/pane-root-dup.jsonl".to_owned());

    let mut paneless_root =
        agent("antigravity", "paneless-root", AgentStatus::Running, 9).worktree("/repo/main/");
    paneless_root.transcript_path = Some("/agy/paneless-root.jsonl".to_owned());

    let mut paneless_child =
        agent("antigravity", "paneless-child", AgentStatus::Running, 8).worktree("/repo/main");
    paneless_child.launch_id = Some(AgentSessionId::from("launch_child"));
    paneless_child.parent_agent_id = Some(AgentSessionId::from("pane-root"));
    paneless_child.parent_agent_kind = Some(AgentKind::new_unchecked("antigravity"));
    paneless_child.launch_depth = Some(1);
    paneless_child.transcript_path = Some("/agy/paneless-child.jsonl".to_owned());

    let absent_pane_row = agent("antigravity", "absent-pane", AgentStatus::Idle, 7)
        .worktree("/repo/main")
        .in_pane("%9");

    let mut ended = agent("antigravity", "ended", AgentStatus::Idle, 6).worktree("/repo/main");
    ended.ended_at = Some(ago(5));

    let provisional =
        agent("antigravity", "launch_provisional", AgentStatus::Idle, 5).worktree("/repo/main");
    let other_kind = agent("claude", "claude-row", AgentStatus::Running, 4).worktree("/repo/main");
    let other_workspace =
        agent("antigravity", "other-ws", AgentStatus::Running, 3).worktree("/elsewhere");
    let no_workspace = agent("antigravity", "no-ws", AgentStatus::Running, 2);

    let snapshot = room(vec![
        pane_row,
        duplicate_pane_row,
        paneless_root,
        paneless_child,
        absent_pane_row,
        ended,
        provisional,
        other_kind,
        other_workspace,
        no_workspace,
    ]);
    let admitted = [pane("%1", "agy", "/repo/main"), pane("%2", "agy", "/empty")];
    let demands = snapshot.pane_session_demands(
        &admitted,
        &AgentKind::new_unchecked("antigravity"),
        &[PathBuf::from("/repo/main"), PathBuf::from("/empty")],
    );

    assert_eq!(demands.len(), 2);
    assert_eq!(demands[0].workspace, PathBuf::from("/repo/main"));
    let recorded = demands[0]
        .recorded
        .iter()
        .map(|session| (session.id.as_str(), session.transcript_path.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        recorded,
        vec![
            (
                "pane-root",
                Some(std::path::Path::new("/agy/pane-root.jsonl"))
            ),
            (
                "paneless-root",
                Some(std::path::Path::new("/agy/paneless-root.jsonl"))
            ),
            (
                "paneless-child",
                Some(std::path::Path::new("/agy/paneless-child.jsonl"))
            ),
            ("absent-pane", None),
        ]
    );
    assert!(demands[1].recorded.is_empty());
}

#[test]
fn stamped_sessions_take_the_first_matching_unused_pane_in_frame_order() {
    for count in [1, 2] {
        let panes = [
            pane("%0", "kiro-cli chat", "/elsewhere"),
            pane("%2", "kiro-cli chat", "/repo/main"),
            pane("%1", "kiro-cli chat", "/repo/main"),
        ];
        let agents = panes
            .iter()
            .map(|pane| agent("kiro", "session", AgentStatus::Idle, 0).in_pane(pane.pane_id.raw()))
            .collect();
        let observations = (0..count)
            .map(|_| event_observation("session", 20, 10))
            .collect();
        let (snapshot, diagnostics) =
            room(agents).with_local_sessions_and_diagnostics(&panes, observations);
        assert!(diagnostics.is_empty());
        assert_eq!(
            snapshot.agents[0].pane.as_ref().unwrap().pane_id,
            panes[count].pane_id
        );
        assert_eq!(snapshot.agents.len(), 1);
    }
}

#[test]
fn fenced_session_still_consumes_its_stamped_live_pane() {
    let pane = pane("%1", "kiro-cli chat", "/repo/main");
    let durable = agent("kiro", "session", AgentStatus::Idle, 0).in_pane("%1");
    let mut snapshot = room(vec![durable]);
    std::sync::Arc::make_mut(&mut snapshot.fenced_sessions).insert((
        AgentKind::new_unchecked("kiro"),
        AgentSessionId::from("session"),
    ));
    let (snapshot, diagnostics) = snapshot
        .with_local_sessions_and_diagnostics(&[pane], vec![event_observation("session", 20, 10)]);
    assert!(diagnostics.is_empty());
    assert_eq!(
        snapshot.agents[0].transcript_path.as_deref(),
        Some("/kiro/session/messages.jsonl")
    );
}

#[test]
fn local_session_tokenizing_is_independent_of_observation_count() {
    let mut pane = pane("%1", "bash -lc 'kiro-cli chat'", "");
    pane.spawn_command = Some("sh -c 'echo warmup'".to_owned());
    let calls = |count| {
        let observations = (0..count)
            .map(|index| identity_observation("kiro", &format!("sess-{index}"), 10))
            .collect();
        crate::proc::command::TOKENIZE_CALLS.set(0);
        let (snapshot, _) = room(Vec::new())
            .with_local_sessions_and_diagnostics(std::slice::from_ref(&pane), observations);
        assert!(snapshot.agents.is_empty());
        crate::proc::command::TOKENIZE_CALLS.get()
    };
    let one = calls(1);
    assert!(one > 0);
    assert_eq!(calls(32), one);
}

#[test]
fn stock_kiro_session_bootstraps_only_when_a_live_pane_binds() {
    let mut pane = pane("%1", "kiro-cli chat --v3", "/repo/main");
    pane.pane_process_start = Some(ago(21));
    let snapshot = room(Vec::new())
        .with_local_sessions(
            std::slice::from_ref(&pane),
            vec![event_observation("sess-live", 20, 10)],
        )
        .with_live_panes(vec![pane], None);
    assert_eq!(snapshot.agents.len(), 1);
    assert_eq!(row(&snapshot, "sess-live").name, "kiro");
    assert_eq!(
        rollup_agent(&snapshot, "sess-live").usage.reading_percent(),
        Some(12)
    );

    let paneless =
        room(Vec::new()).with_local_sessions(&[], vec![event_observation("sess-disk", 20, 10)]);
    assert!(paneless.agents.is_empty());
}

#[test]
fn local_session_binding_normalizes_the_pane_workspace() {
    let mut pane = pane("%1", "kiro-cli chat --v3", "/repo/tmp/../main");
    pane.pane_process_start = Some(ago(21));
    let snapshot = room(Vec::new()).with_local_sessions(
        std::slice::from_ref(&pane),
        vec![event_observation("sess-live", 20, 10)],
    );

    assert_eq!(snapshot.agents.len(), 1);
    assert_eq!(snapshot.agents[0].agent_id.as_str(), "sess-live");
}

#[test]
fn exact_resume_wins_before_fresh_one_to_one_pairing() {
    let mut resumed = pane("%1", "kiro-cli chat --v3", "/repo/main");
    resumed.resumed_session_id = Some(AgentSessionId::from("sess-b"));
    let mut other = pane("%2", "kiro-cli chat --v3", "/repo/main");
    other.pane_process_start = Some(ago(21));
    let observations = vec![
        event_observation("sess-a", 20, 10),
        event_observation("sess-b", 20, 10),
    ];
    let snapshot = room(Vec::new())
        .with_local_sessions(&[resumed.clone(), other.clone()], observations)
        .with_live_panes(vec![resumed, other], None);
    assert_eq!(snapshot.agents.len(), 2);
    assert_eq!(
        rollup_agent(&snapshot, "sess-b")
            .pane
            .as_ref()
            .unwrap()
            .pane_id
            .raw(),
        "%1"
    );
}

#[test]
fn ambiguous_fresh_candidates_stay_identityless_idle_agent_rows() {
    let first = pane("%1", "kiro-cli chat --v3", "/repo/main");
    let second = pane("%2", "kiro-cli chat --v3", "/repo/main");
    let mut snapshot = room(Vec::new());
    snapshot.wired_kinds = vec!["kiro".to_owned()];
    let (snapshot, diagnostics) = snapshot.with_local_sessions_and_diagnostics(
        &[first.clone(), second.clone()],
        vec![event_observation("sess-a", 20, 10)],
    );
    let snapshot = snapshot.with_live_panes(vec![first, second], None);
    assert!(snapshot.agents.is_empty());
    assert!(
        diagnostics.is_empty(),
        "an ambiguous legacy fallback never selected a bind to reject"
    );
    assert!(rows(&snapshot).iter().all(|row| row.is_agent()));
    assert!(
        rows(&snapshot)
            .iter()
            .all(|row| row.status() == Some(AgentStatus::Idle))
    );
    assert_eq!(
        rows(&snapshot)
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["tmux:%1", "tmux:%2"]
    );
}

#[test]
fn newest_session_pairs_with_newest_compatible_pane() {
    let mut first = pane("%1", "kiro-cli chat --v3", "/repo/main");
    first.pane_process_start = Some(ago(100));
    let mut second = pane("%2", "kiro-cli chat --v3", "/repo/main");
    second.pane_process_start = Some(ago(95));
    let observations = vec![
        event_observation("sess-first", 90, 80),
        event_observation("sess-second", 70, 60),
    ];
    let snapshot = room(Vec::new())
        .with_local_sessions(&[first.clone(), second.clone()], observations)
        .with_live_panes(vec![first, second], None);
    assert_eq!(snapshot.agents.len(), 2);
    assert_eq!(
        rollup_agent(&snapshot, "sess-first")
            .pane
            .as_ref()
            .unwrap()
            .pane_id
            .raw(),
        "%1"
    );
    assert_eq!(
        rollup_agent(&snapshot, "sess-second")
            .pane
            .as_ref()
            .unwrap()
            .pane_id
            .raw(),
        "%2"
    );
}

#[test]
fn recordless_current_session_binds_only_to_its_live_process_incarnation() {
    let mut current_pane = pane("%1", "kiro-cli-chat", "/repo/main");
    current_pane.pane_process_start = Some(ago(21));
    let snapshot = room(Vec::new())
        .with_local_sessions(
            std::slice::from_ref(&current_pane),
            vec![newborn_observation("sess-newborn", 20)],
        )
        .with_live_panes(vec![current_pane], None);

    let agent = rollup_agent(&snapshot, "sess-newborn");
    assert_eq!(agent.status, AgentStatus::Idle);
    assert_eq!(agent.phase, TurnPhase::Idle);
    assert!(agent.turn_started_at.is_none());
    assert!(agent.prompt.is_none());
    assert!(agent.usage.reading().is_none());
    assert!(row(&snapshot, "sess-newborn").is_agent());

    let mut stale_pane = pane("%2", "kiro-cli-chat", "/repo/main");
    stale_pane.pane_process_start = Some(ago(19));
    let stale = room(Vec::new())
        .with_local_sessions(
            std::slice::from_ref(&stale_pane),
            vec![newborn_observation("sess-stale", 20)],
        )
        .with_live_panes(vec![stale_pane], None);
    assert!(stale.agents.is_empty());
    assert!(rows(&stale).iter().all(|row| row.is_process()));
}

#[test]
fn recordless_session_without_process_start_stays_a_process_row() {
    let pane = pane("%1", "kiro-cli-chat", "/repo/main");
    let snapshot = room(Vec::new())
        .with_local_sessions(
            std::slice::from_ref(&pane),
            vec![newborn_observation("sess-newborn", 20)],
        )
        .with_live_panes(vec![pane], None);

    assert!(snapshot.agents.is_empty());
    assert!(rows(&snapshot).iter().all(|row| row.is_process()));
}

#[test]
fn evidence_free_local_session_bind_fails_closed_with_diagnostic() {
    let pane = pane("%1", "kiro-cli-chat", "/repo/main");
    let (snapshot, diagnostics) = room(Vec::new()).with_local_sessions_and_diagnostics(
        std::slice::from_ref(&pane),
        vec![event_observation("sess-unproven", 20, 10)],
    );

    assert!(snapshot.agents.is_empty());
    assert_eq!(
        diagnostics,
        [DiagEvent::LocalSessionBindRejected {
            agent_kind: AgentKind::new_unchecked("kiro"),
            agent_session_id: AgentSessionId::from("sess-unproven"),
            pane_id: pane.pane_id,
            reason: LocalSessionBindRejectReason::NoEvidence,
        }]
    );
}

#[test]
fn exact_resume_binds_an_empty_session_without_fresh_authorization() {
    let mut pane = pane("%1", "kiro-cli-chat", "/repo/main");
    pane.resumed_session_id = Some(AgentSessionId::from("sess-resumed"));
    let observation = observation("sess-resumed", 20, None, None);
    let snapshot = room(Vec::new())
        .with_local_sessions(std::slice::from_ref(&pane), vec![observation])
        .with_live_panes(vec![pane], None);

    assert_eq!(
        rollup_agent(&snapshot, "sess-resumed").status,
        AgentStatus::Idle
    );
}

#[test]
fn equal_process_starts_remain_ambiguous() {
    let mut first = pane("%1", "kiro-cli-chat", "/repo/main");
    first.pane_process_start = Some(ago(30));
    let mut second = pane("%2", "kiro-cli-chat", "/repo/main");
    second.pane_process_start = Some(ago(30));
    let snapshot = room(Vec::new())
        .with_local_sessions(
            &[first.clone(), second.clone()],
            vec![newborn_observation("sess-newborn", 20)],
        )
        .with_live_panes(vec![first, second], None);

    assert!(snapshot.agents.is_empty());
    assert!(rows(&snapshot).iter().all(|row| row.is_process()));
}

#[test]
fn observations_without_fresh_authorization_are_exact_resume_only() {
    let pane = pane("%1", "agy", "/repo/main");
    let mut observation = observation("conversation-a", 20, Some(10), None);
    observation.kind = AgentKind::new_unchecked("antigravity");
    observation.transcript_path = PathBuf::from("/antigravity/conversation-a/transcript.jsonl");
    let snapshot = room(Vec::new())
        .with_local_sessions(std::slice::from_ref(&pane), vec![observation])
        .with_live_panes(vec![pane], None);

    assert!(snapshot.agents.is_empty());
    assert!(rows(&snapshot).iter().all(|row| row.is_process()));
}

#[test]
fn antigravity_transcript_question_projects_a_pane_only_wait() {
    let waiting_since = ago(10);
    let mut pane = pane("%1", "agy", "/repo/main");
    pane.resumed_session_id = Some(AgentSessionId::from("conversation-a"));
    let mut observation = observation("conversation-a", 20, Some(10), None);
    observation.kind = AgentKind::new_unchecked("antigravity");
    observation.transcript_path =
        PathBuf::from("/antigravity/conversation-a/transcript_full.jsonl");
    let projected = lifecycle_state(&mut observation);
    projected.status = AgentStatus::Waiting;
    projected.phase = TurnPhase::Idle;
    projected.native_prompt_detail = Some("Which option?".to_owned());
    projected.waiting_since = Some(waiting_since);

    let snapshot = room(Vec::new())
        .with_local_sessions(std::slice::from_ref(&pane), vec![observation])
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&snapshot, "conversation-a");
    assert_eq!(agent.status, AgentStatus::Waiting);
    assert_eq!(agent.phase, TurnPhase::Idle);
    assert_eq!(agent.task.as_deref(), Some("Which option?"));
    assert_eq!(agent.waiting_since, Some(waiting_since));
    assert!(agent.open_ask.is_none());
    assert_eq!(
        row(&snapshot, "conversation-a").task(),
        Some("Which option?")
    );
}

#[test]
fn hook_bound_antigravity_question_does_not_need_workspace_latest_authorization() {
    let waiting_since = ago(10);
    let pane = pane("%1", "agy", "/repo/main");
    let durable = agent("antigravity", "conversation-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    let mut observation = observation("conversation-a", 20, Some(10), None);
    observation.kind = AgentKind::new_unchecked("antigravity");
    observation.transcript_path =
        PathBuf::from("/antigravity/conversation-a/transcript_full.jsonl");
    let projected = lifecycle_state(&mut observation);
    projected.status = AgentStatus::Waiting;
    projected.phase = TurnPhase::Idle;
    projected.native_prompt_detail = Some("Which language?".to_owned());
    projected.waiting_since = Some(waiting_since);

    let snapshot = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane), vec![observation])
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&snapshot, "conversation-a");
    assert_eq!(agent.status, AgentStatus::Waiting);
    assert_eq!(agent.phase, TurnPhase::Idle);
    assert_eq!(agent.task.as_deref(), Some("Which language?"));
    assert_eq!(agent.waiting_since, Some(waiting_since));
    assert!(agent.open_ask.is_none());
    assert_eq!(
        row(&snapshot, "conversation-a").task(),
        Some("Which language?")
    );
}

#[test]
fn kiro_open_ask_holds_despite_a_newer_local_session_write() {
    let pane = pane("%1", "kiro-cli", "/repo/main");
    let durable = agent("kiro", "kiro-session", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    let mut local = observation("kiro-session", 30, Some(10), None);
    local.kind = AgentKind::new_unchecked("kiro");
    local.transcript_path = PathBuf::from("/kiro/public/kiro-session.jsonl");
    let projected = lifecycle_state(&mut local);
    projected.status = AgentStatus::Waiting;
    projected.phase = TurnPhase::Idle;
    projected.native_prompt_detail = Some("Which color?".to_owned());
    projected.waiting_since = Some(ago(20));

    let snapshot = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane), vec![local])
        .with_live_panes(vec![pane], None);
    assert_eq!(
        (
            rollup_agent(&snapshot, "kiro-session").effective_status(snapshot.now),
            row(&snapshot, "kiro-session").status(),
        ),
        (AgentStatus::Waiting, Some(AgentStatus::Waiting)),
        "the provider still reports an open ask despite the newer session write"
    );
}

#[test]
fn kiro_ask_is_exact_hook_bound_pane_truth_and_clears_transiently() {
    let waiting_since = ago(10);
    let pane = pane("%1", "kiro-cli", "/repo/main");
    let mut durable = agent("kiro", "kiro-session", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    durable.transcript_path = Some("/kiro/public/kiro-session.jsonl".to_owned());
    let mut local = observation("kiro-session", 20, Some(10), None);
    local.kind = AgentKind::new_unchecked("kiro");
    local.transcript_path = PathBuf::from("/kiro/public/kiro-session.jsonl");
    let projected = lifecycle_state(&mut local);
    projected.status = AgentStatus::Waiting;
    projected.phase = TurnPhase::Idle;
    projected.native_prompt_detail = Some("Which color?".to_owned());
    projected.waiting_since = Some(waiting_since);

    let waiting = room(vec![durable.clone()])
        .with_local_sessions(std::slice::from_ref(&pane), vec![local.clone()])
        .with_live_panes(vec![pane.clone()], None);
    let agent = rollup_agent(&waiting, "kiro-session");
    assert_eq!(agent.status, AgentStatus::Waiting);
    assert_eq!(agent.task.as_deref(), Some("Which color?"));
    assert_eq!(agent.waiting_since, Some(waiting_since));
    assert!(agent.open_ask.is_none());
    assert_eq!(
        agent.transcript_path.as_deref(),
        Some("/kiro/public/kiro-session.jsonl")
    );

    let unbound = room(Vec::new())
        .with_local_sessions(std::slice::from_ref(&pane), vec![local])
        .with_live_panes(vec![pane.clone()], None);
    assert!(
        unbound.agents.is_empty(),
        "disk history cannot invent a card"
    );

    let cleared = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane), Vec::new())
        .with_live_panes(vec![pane], None);
    assert_eq!(
        rollup_agent(&cleared, "kiro-session").status,
        AgentStatus::Running,
        "a disappeared pending call restores durable hook lifecycle"
    );
}

#[test]
fn hook_bound_prompt_survives_bounded_local_observations_without_prompt_evidence() {
    for status in [AgentStatus::Running, AgentStatus::Success] {
        let pane = pane("%1", "agy", "/repo/main");
        let mut durable = agent("antigravity", "conversation-a", status, 0)
            .worktree("/repo/main")
            .in_pane("%1");
        durable.prompt = Some("sticky hook prompt".to_owned());
        durable.prompt_wake_only = true;
        let mut local = observation("conversation-a", 20, Some(10), None);
        local.kind = AgentKind::new_unchecked("antigravity");
        let projected = lifecycle_state(&mut local);
        projected.status = status;
        projected.phase = if status == AgentStatus::Running {
            TurnPhase::Reasoning
        } else {
            TurnPhase::Idle
        };
        projected.latest_prompt = None;

        let snapshot = room(vec![durable])
            .with_local_sessions(std::slice::from_ref(&pane), vec![local])
            .with_live_panes(vec![pane], None);
        let merged = rollup_agent(&snapshot, "conversation-a");
        assert_eq!(merged.prompt.as_deref(), Some("sticky hook prompt"));
        assert!(merged.prompt_wake_only);
    }
}

#[test]
fn concrete_local_prompt_replaces_once_while_new_session_stays_blank() {
    let shared_pane = pane("%1", "agy", "/repo/main");
    let mut durable = agent("antigravity", "conversation-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    durable.prompt = Some("older prompt".to_owned());
    durable.prompt_wake_only = true;
    let mut local = observation("conversation-a", 20, Some(10), None);
    local.kind = AgentKind::new_unchecked("antigravity");
    lifecycle_state(&mut local).latest_prompt = Some("newer prompt".to_owned());

    let snapshot = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&shared_pane), vec![local.clone()]);
    let snapshot = snapshot
        .with_local_sessions(std::slice::from_ref(&shared_pane), vec![local])
        .with_live_panes(vec![shared_pane], None);
    let merged = rollup_agent(&snapshot, "conversation-a");
    assert_eq!(merged.prompt.as_deref(), Some("newer prompt"));
    assert!(!merged.prompt_wake_only);

    let mut blank_pane = pane("%2", "agy", "/repo/main");
    blank_pane.resumed_session_id = Some(AgentSessionId::from("conversation-blank"));
    let mut blank = observation("conversation-blank", 20, Some(10), None);
    blank.kind = AgentKind::new_unchecked("antigravity");
    lifecycle_state(&mut blank).latest_prompt = None;
    let blank_snapshot = room(vec![merged.clone()])
        .with_local_sessions(std::slice::from_ref(&blank_pane), vec![blank]);
    let blank = rollup_agent(&blank_snapshot, "conversation-blank");
    assert!(blank.prompt.is_none());
    assert!(!blank.prompt_wake_only);
}

#[test]
fn latest_hook_bound_antigravity_conversation_consumes_the_shared_pane() {
    let pane = pane("%1", "agy", "/repo/main");
    let mut older = agent("antigravity", "conversation-old", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120);
    older.registered_at = Some(ago(600));
    let mut newer = agent("antigravity", "conversation-new", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    newer.registered_at = Some(ago(60));

    let mut stale_cache = observation("conversation-old", 600, Some(120), Some(5));
    stale_cache.kind = AgentKind::new_unchecked("antigravity");
    lifecycle_state(&mut stale_cache).latest_prompt = Some("old cached prompt".to_owned());
    let mut current = observation("conversation-new", 60, Some(5), None);
    current.kind = AgentKind::new_unchecked("antigravity");
    lifecycle_state(&mut current).latest_prompt = Some("new prompt".to_owned());

    let snapshot = room(vec![older, newer])
        .with_local_sessions(std::slice::from_ref(&pane), vec![stale_cache, current])
        .with_live_panes(vec![pane], None);
    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "conversation-new");
    assert_eq!(
        rollup_agent(&snapshot, "conversation-new")
            .prompt
            .as_deref(),
        Some("new prompt")
    );
}

#[test]
fn exact_resume_moves_a_co_resident_non_owner_to_its_new_pane() {
    let shared_pane = pane("%1", "agy", "/repo/main");
    let mut resumed_pane = pane("%2", "agy", "/repo/main");
    resumed_pane.resumed_session_id = Some(AgentSessionId::from("conversation-old"));
    let mut old = agent("antigravity", "conversation-old", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120);
    old.registered_at = Some(ago(600));
    let mut owner = agent("antigravity", "conversation-owner", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    owner.registered_at = Some(ago(60));
    let mut resumed = observation("conversation-old", 600, Some(10), None);
    resumed.kind = AgentKind::new_unchecked("antigravity");

    let snapshot =
        room(vec![old, owner]).with_local_sessions(&[shared_pane, resumed_pane], vec![resumed]);

    assert_eq!(
        rollup_agent(&snapshot, "conversation-old")
            .pane
            .as_ref()
            .map(|pane| pane.pane_id.raw()),
        Some("%2")
    );
}

#[test]
fn lifecycle_state_newer_than_turn_start_but_older_than_activity_is_rejected() {
    let pane = pane("%1", "agy", "/repo/main");
    let mut durable = agent("antigravity", "conversation-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5)
        .turn_started_ago(15);
    durable.prompt = Some("current turn".to_owned());
    let mut stale = observation("conversation-a", 20, Some(10), Some(20));
    stale.kind = AgentKind::new_unchecked("antigravity");
    let projected = lifecycle_state(&mut stale);
    projected.status = AgentStatus::Success;
    projected.phase = TurnPhase::Idle;
    projected.latest_prompt = Some("prior turn".to_owned());

    let snapshot = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane), vec![stale])
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&snapshot, "conversation-a");
    assert_eq!(agent.status, AgentStatus::Running);
    assert_eq!(agent.prompt.as_deref(), Some("current turn"));
}

#[test]
fn same_second_lifecycle_state_is_accepted_without_replacing_turn_start() {
    let pane = pane("%1", "agy", "/repo/main");
    let turn_started_at = ago(20);
    let mut durable = agent("antigravity", "conversation-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(10);
    durable.turn_started_at = Some(turn_started_at);
    durable.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: Some("durable question".to_owned()),
        native_key: None,
        since: ago(12),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let mut current = observation("conversation-a", 30, Some(10), Some(30));
    current.kind = AgentKind::new_unchecked("antigravity");
    let projected = lifecycle_state(&mut current);
    projected.status = AgentStatus::Success;
    projected.phase = TurnPhase::Idle;
    projected.latest_prompt = Some("provider prompt".to_owned());

    let snapshot = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane), vec![current])
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&snapshot, "conversation-a");
    assert_eq!(agent.status, AgentStatus::Success);
    assert_eq!(agent.prompt.as_deref(), Some("provider prompt"));
    assert_eq!(agent.turn_started_at, Some(turn_started_at));
    assert!(agent.open_ask.is_none());
}

#[test]
fn exact_identity_only_codex_observation_preserves_hook_owned_wait() {
    let pane = pane("%1", "codex", "/repo/main");
    let waiting_since = ago(8);
    let turn_started_at = ago(20);
    let mut durable = agent("codex", "session-a", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    durable.phase = TurnPhase::Idle;
    durable.prompt = Some("choose a database".to_owned());
    durable.turn_started_at = Some(turn_started_at);
    durable.waiting_since = Some(waiting_since);
    durable.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: Some("Which database?".to_owned()),
        native_key: None,
        since: waiting_since,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let open_ask = durable.open_ask.clone();

    let snapshot = room(vec![durable])
        .with_local_sessions(
            std::slice::from_ref(&pane),
            vec![identity_observation("codex", "session-a", 1)],
        )
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&snapshot, "session-a");
    assert_eq!(agent.status, AgentStatus::Waiting);
    assert_eq!(agent.prompt.as_deref(), Some("choose a database"));
    assert_eq!(agent.turn_started_at, Some(turn_started_at));
    assert_eq!(agent.waiting_since, Some(waiting_since));
    assert_eq!(agent.open_ask, open_ask);
}

#[test]
fn newer_identity_only_observation_preserves_running_lifecycle_and_clocks() {
    let pane = pane("%1", "codex", "/repo/main");
    let turn_started_at = ago(20);
    let last_activity = ago(5);
    let mut durable = agent("codex", "session-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    durable.phase = TurnPhase::Acting;
    durable.prompt = Some("current prompt".to_owned());
    durable.prompt_wake_only = true;
    durable.turn_started_at = Some(turn_started_at);
    durable.last_seen = last_activity;
    durable.last_activity = last_activity;
    durable.usage.set_percent(42);

    let snapshot = room(vec![durable])
        .with_local_sessions(
            std::slice::from_ref(&pane),
            vec![identity_observation("codex", "session-a", 1)],
        )
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&snapshot, "session-a");
    assert_eq!(agent.status, AgentStatus::Running);
    assert_eq!(agent.phase, TurnPhase::Acting);
    assert_eq!(agent.prompt.as_deref(), Some("current prompt"));
    assert!(agent.prompt_wake_only);
    assert_eq!(agent.turn_started_at, Some(turn_started_at));
    assert_eq!(agent.last_activity, last_activity);
    assert_eq!(agent.usage.reading_percent(), Some(42));
}

#[test]
fn identity_only_session_adopts_launch_identity_as_idle() {
    let mut provisional = agent("codex", "launch_abc", AgentStatus::Running, 1).in_pane("%1");
    provisional.name = Some("writer".to_owned());
    provisional.name_explicit = true;
    provisional.profile = Some("codex-yolo".to_owned());
    provisional.role = Some("coder".to_owned());
    provisional.channel = Some("auth".to_owned());
    provisional.prompt = Some("launch placeholder".to_owned());
    provisional.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: None,
        native_key: None,
        since: ago(5),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let pane = pane("%1", "codex", "/repo/main");
    let snapshot = room(vec![provisional]).with_local_sessions(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-real", 1)],
    );

    let adopted = rollup_agent(&snapshot, "session-real");
    assert_eq!(adopted.name.as_deref(), Some("writer"));
    assert_eq!(adopted.profile.as_deref(), Some("codex-yolo"));
    assert_eq!(adopted.role.as_deref(), Some("coder"));
    assert_eq!(adopted.channel.as_deref(), Some("auth"));
    assert_eq!(adopted.status, AgentStatus::Idle);
    assert_eq!(adopted.phase, TurnPhase::Idle);
    assert!(adopted.prompt.is_none());
    assert!(adopted.turn_started_at.is_none());
    assert!(adopted.open_ask.is_none());
}

#[test]
fn stale_rollout_cannot_adopt_a_fresh_launch_or_add_session_history() {
    let mut provisional = agent("codex", "launch_abc", AgentStatus::Idle, 1).in_pane("%1");
    provisional.launch_id = Some(provisional.agent_id.clone());
    provisional.registered_at = Some(ago(5));
    let pane = pane("%1", "codex", "/repo/main");

    let (snapshot, diagnostics) = room(vec![provisional]).with_local_sessions_and_diagnostics(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-old", 10)],
    );
    let snapshot = snapshot.with_live_panes(vec![pane.clone()], None);

    assert!(
        snapshot
            .agents
            .iter()
            .all(|agent| agent.agent_id != "session-old")
    );
    let launch = rollup_agent(&snapshot, "launch_abc");
    assert!(launch.transcript_path.is_none());
    assert!(
        !row(&snapshot, "launch_abc")
            .as_agent()
            .expect("launch agent row")
            .has_session_history()
    );
    assert_eq!(
        diagnostics,
        [DiagEvent::LocalSessionBindRejected {
            agent_kind: AgentKind::new_unchecked("codex"),
            agent_session_id: AgentSessionId::from("session-old"),
            pane_id: pane.pane_id,
            reason: LocalSessionBindRejectReason::StaleLaunchClock,
        }]
    );
}

#[test]
fn launch_clock_admits_a_session_created_after_the_launch() {
    let mut provisional = agent("codex", "launch_abc", AgentStatus::Idle, 1).in_pane("%1");
    provisional.launch_id = Some(provisional.agent_id.clone());
    provisional.registered_at = Some(ago(30));
    let pane = pane("%1", "codex", "/repo/main");

    let (snapshot, diagnostics) = room(vec![provisional]).with_local_sessions_and_diagnostics(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-current", 1)],
    );

    assert!(diagnostics.is_empty());
    assert_eq!(
        rollup_agent(&snapshot, "session-current")
            .pane
            .as_ref()
            .map(|pane| &pane.pane_id),
        Some(&pane.pane_id)
    );
}

#[test]
fn registered_session_reserves_its_launch_pane_from_other_rollouts() {
    let mut current = agent("codex", "session-current", AgentStatus::Idle, 1).in_pane("%1");
    current.launch_id = Some(AgentSessionId::from("launch_abc"));
    current.registered_at = Some(ago(30));
    let pane = pane("%1", "codex", "/repo/main");

    let (snapshot, diagnostics) = room(vec![current]).with_local_sessions_and_diagnostics(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-other", 1)],
    );

    assert!(
        snapshot
            .agents
            .iter()
            .all(|agent| agent.agent_id != "session-other")
    );
    assert_eq!(
        diagnostics,
        [DiagEvent::LocalSessionBindRejected {
            agent_kind: AgentKind::new_unchecked("codex"),
            agent_session_id: AgentSessionId::from("session-other"),
            pane_id: pane.pane_id,
            reason: LocalSessionBindRejectReason::PaneReserved,
        }]
    );
}

#[test]
fn exact_old_stamp_beside_a_newer_launch_reports_a_ghost_bind() {
    let mut old = agent("codex", "session-old", AgentStatus::Idle, 0).in_pane("%1");
    old.launch_id = Some(AgentSessionId::from("launch_old"));
    old.registered_at = Some(ago(60));
    let mut fresh = agent("codex", "launch_new", AgentStatus::Idle, 1).in_pane("%1");
    fresh.launch_id = Some(fresh.agent_id.clone());
    fresh.registered_at = Some(ago(5));
    let pane = pane("%1", "codex", "/repo/main");

    let (_, diagnostics) = room(vec![old, fresh]).with_local_sessions_and_diagnostics(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-old", 10)],
    );

    assert_eq!(
        diagnostics,
        [DiagEvent::GhostSessionBind {
            agent_kind: AgentKind::new_unchecked("codex"),
            agent_session_id: AgentSessionId::from("session-old"),
            pane_id: pane.pane_id,
        }]
    );
}

#[test]
fn ghost_diagnostics_distinguish_owner_co_resident_and_resume_binds() {
    for path in ["owner", "co-resident", "resume"] {
        let mut old = agent("codex", "session-old", AgentStatus::Running, 0).in_pane("%1");
        old.launch_id = Some(AgentSessionId::from("launch_old"));
        old.registered_at = Some(ago(60));
        let mut fresh = agent("codex", "launch_new", AgentStatus::Idle, 1).in_pane("%1");
        fresh.launch_id = Some(fresh.agent_id.clone());
        fresh.registered_at = Some(ago(5));
        let mut pane = pane("%1", "codex", "/repo/main");
        if path != "owner" {
            old.status = AgentStatus::Idle;
            fresh.status = AgentStatus::Running;
        }
        if path == "resume" {
            old.pane = None;
            pane.resumed_session_id = Some(old.agent_id.clone());
        }
        let mut observed_old = identity_observation("codex", "session-old", 10);
        observed_old.created_at = ago(60);
        let mut observations = vec![observed_old];
        if path == "co-resident" {
            observations.push(identity_observation("codex", "launch_new", 1));
        }
        let (snapshot, diagnostics) = room(vec![old, fresh])
            .with_local_sessions_and_diagnostics(std::slice::from_ref(&pane), observations);
        if path == "resume" {
            assert!(diagnostics.is_empty());
        } else {
            assert_eq!(
                diagnostics,
                [DiagEvent::GhostSessionBind {
                    agent_kind: AgentKind::new_unchecked("codex"),
                    agent_session_id: AgentSessionId::from("session-old"),
                    pane_id: pane.pane_id.clone(),
                }],
                "{path}"
            );
        }
        let bound_id = if path == "co-resident" {
            "launch_new"
        } else {
            "session-old"
        };
        assert_eq!(
            rollup_agent(&snapshot, bound_id).transcript_path.as_deref(),
            Some(format!("/codex/{bound_id}.jsonl").as_str()),
            "{path}"
        );
        if path == "co-resident" {
            assert!(
                rollup_agent(&snapshot, "session-old")
                    .transcript_path
                    .is_none()
            );
        }
    }
}

#[test]
fn ended_session_cannot_adopt_a_provisional_launch_identity() {
    let mut provisional = agent("codex", "launch_abc", AgentStatus::Running, 1).in_pane("%1");
    provisional.name = Some("writer".to_owned());
    provisional.name_explicit = true;
    provisional.role = Some("coder".to_owned());
    provisional.channel = Some("auth".to_owned());
    let pane = pane("%1", "codex", "/repo/main");
    let mut snapshot = room(vec![provisional]);
    std::sync::Arc::make_mut(&mut snapshot.fenced_sessions).insert((
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("session-dead"),
    ));

    let snapshot = snapshot.with_local_sessions(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-dead", 1)],
    );

    assert!(
        snapshot
            .agents
            .iter()
            .all(|agent| agent.agent_id != "session-dead")
    );
    let provisional = rollup_agent(&snapshot, "launch_abc");
    assert_eq!(provisional.name.as_deref(), Some("writer"));
    assert_eq!(provisional.role.as_deref(), Some("coder"));
    assert_eq!(provisional.channel.as_deref(), Some("auth"));
    assert_eq!(provisional.pane.as_ref().unwrap().pane_id.raw(), "%1");
    assert!(
        snapshot
            .agents
            .iter()
            .all(|agent| agent.transcript_path.as_deref() != Some("/codex/session-dead.jsonl"))
    );
}

#[test]
fn ownerless_session_stamped_to_an_absent_pane_cannot_fresh_bind_elsewhere() {
    let durable = agent("codex", "session-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%9");
    let pane = pane("%1", "codex", "/repo/main");

    let snapshot = room(vec![durable]).with_local_sessions(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-a", 1)],
    );

    assert_eq!(
        rollup_agent(&snapshot, "session-a")
            .pane
            .as_ref()
            .unwrap()
            .pane_id
            .raw(),
        "%9"
    );
}

#[test]
fn reborn_unstamped_session_can_fresh_bind_with_process_clock() {
    let durable = agent("codex", "session-a", AgentStatus::Running, 0).worktree("/repo/main");
    let mut pane = pane("%1", "codex", "/repo/main");
    pane.pane_process_start = Some(ago(21));

    let snapshot = room(vec![durable]).with_local_sessions(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-a", 1)],
    );

    assert_eq!(
        rollup_agent(&snapshot, "session-a")
            .pane
            .as_ref()
            .unwrap()
            .pane_id
            .raw(),
        "%1"
    );
}

#[test]
fn exact_resume_can_bind_an_ended_session() {
    let mut pane = pane("%1", "codex", "/repo/main");
    pane.resumed_session_id = Some(AgentSessionId::from("session-ended"));
    let mut snapshot = room(Vec::new());
    std::sync::Arc::make_mut(&mut snapshot.fenced_sessions).insert((
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("session-ended"),
    ));

    let snapshot = snapshot.with_local_sessions(
        std::slice::from_ref(&pane),
        vec![identity_observation("codex", "session-ended", 1)],
    );

    assert_eq!(
        rollup_agent(&snapshot, "session-ended")
            .pane
            .as_ref()
            .unwrap()
            .pane_id
            .raw(),
        "%1"
    );
}

#[test]
fn provider_session_adopts_provisional_launch_identity() {
    let mut provisional = agent("kiro", "launch_abc", AgentStatus::Idle, 1).in_pane("%1");
    provisional.name = Some("writer".to_owned());
    provisional.name_explicit = true;
    provisional.profile = Some("kiro-yolo".to_owned());
    provisional.role = Some("coder".to_owned());
    provisional.channel = Some("auth".to_owned());
    provisional.description = Some("migration".to_owned());
    provisional.budget = Some("$5.00".to_owned());
    let pane = pane("%1", "kiro-cli chat --v3", "/repo/main");
    let snapshot = room(vec![provisional])
        .with_local_sessions(&[pane], vec![event_observation("sess-real", 20, 10)]);
    assert_eq!(snapshot.agents.len(), 1);
    let adopted = rollup_agent(&snapshot, "sess-real");
    assert_eq!(adopted.name.as_deref(), Some("writer"));
    assert_eq!(adopted.profile.as_deref(), Some("kiro-yolo"));
    assert_eq!(adopted.role.as_deref(), Some("coder"));
    assert_eq!(adopted.channel.as_deref(), Some("auth"));
    assert_eq!(adopted.description.as_deref(), Some("migration"));
    assert_eq!(adopted.budget.as_deref(), Some("$5.00"));
}

/// A recordless Codex session discovered under `login` and bound to its pane.
fn discovered_codex_agent(login: Option<&str>) -> AgentState {
    let mut pane = pane("%1", "codex", "/repo/main");
    pane.pane_process_start = Some(ago(21));
    let mut observation = event_observation("sess-live", 20, 10);
    observation.kind = AgentKind::new_unchecked("codex");
    observation.login = login.map(|name| name.parse().expect("login name"));
    let snapshot = room(Vec::new())
        .with_local_sessions(std::slice::from_ref(&pane), vec![observation])
        .with_live_panes(vec![pane], None);
    rollup_agent(&snapshot, "sess-live").clone()
}

#[test]
fn discovered_session_acts_as_the_account_it_was_discovered_under() {
    let accounts: crate::config::AccountsConfig =
        toml::from_str("[codex.work]\nhome = \"/srv/codex-work\"\nhistory = \"standalone\"\n")
            .expect("accounts toml");
    let catalog = crate::agents::LoginCatalog::from_config(&accounts).expect("login catalog");
    let work: crate::ids::LoginName = "work".parse().expect("login name");
    let codex = AgentKind::new_unchecked("codex");
    let logins = crate::agents::RoomAccounts::from(crate::ids::RoomLogins::from([(
        codex.clone(),
        work.clone(),
    )]));

    let agent = discovered_codex_agent(Some("work"));
    assert_eq!(
        crate::harness::resume::relaunch_login(&agent, None, true, &accounts)
            .map(|login| login.name().clone()),
        Ok(work)
    );
    let in_use = crate::agents::RoomLoginSet::new(Some(logins), Some(catalog), BTreeMap::new())
        .with_agents(&[agent])
        .keys_in_use();
    assert!(!in_use.contains(&crate::ids::LoginKey::default_for(codex)));

    assert_eq!(discovered_codex_agent(None).login, None);
}

#[test]
fn prior_row_keeps_its_account_when_a_discovered_session_binds() {
    let work: crate::ids::LoginName = "work".parse().expect("login name");
    let bound_login = |mut prior: AgentState, session: &str| {
        prior.login = Some(work.clone());
        let pane = pane("%1", "codex", "/repo/main");
        let mut observation = identity_observation("codex", session, 1);
        observation.login = Some("personal".parse().expect("login name"));
        let snapshot =
            room(vec![prior]).with_local_sessions(std::slice::from_ref(&pane), vec![observation]);
        rollup_agent(&snapshot, session).login.clone()
    };

    let exact = agent("codex", "session-a", AgentStatus::Idle, 5).in_pane("%1");
    assert_eq!(bound_login(exact, "session-a"), Some(work.clone()));
    let provisional = agent("codex", "launch_abc", AgentStatus::Running, 1).in_pane("%1");
    assert_eq!(bound_login(provisional, "session-real"), Some(work.clone()));
}

/// Folds a live Claude parent in `%1` and a Codex record still on its
/// provisional ID in `%2`, after provider-local discovery binds `real-child`
/// to `%2` and before the child's first SessionStart.
fn provisional_codex_adopted_by_discovery(launched_child: bool) -> (SidebarSnapshot, PaneRef) {
    let mut parent = agent("claude", "real-parent", AgentStatus::Running, 1)
        .active_ago(1)
        .worktree("/repo/main")
        .in_pane("%1");
    parent.launch_id = Some(AgentSessionId::from("launch_parent"));
    parent.registered_at = Some(ago(30));
    let mut child = agent("codex", "launch_child", AgentStatus::Running, 1)
        .active_ago(1)
        .worktree("/repo/main")
        .in_pane("%2");
    child.launch_id = Some(AgentSessionId::from("launch_child"));
    child.registered_at = Some(ago(30));
    if launched_child {
        child.parent_agent_id = Some(AgentSessionId::from("launch_parent"));
        child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        child.launch_depth = Some(2);
    }
    let mut panes = vec![
        pane("%1", "claude", "/repo/main"),
        pane("%2", "codex", "/repo/main"),
    ];
    for pane in &mut panes {
        pane.pane_process_start = Some(ago(30));
    }
    panes[1].hosted_agent_kind = Some(AgentKind::new_unchecked("codex"));
    let child_pane = panes[1].clone();
    let snapshot = room(vec![parent, child])
        .with_local_sessions(&panes, vec![identity_observation("codex", "real-child", 1)])
        .with_live_panes(panes, None);
    (snapshot, child_pane)
}

#[test]
fn discovery_keeps_a_launched_child_nested_before_its_session_start() {
    let (snapshot, child_pane) = provisional_codex_adopted_by_discovery(true);

    assert!(rollup_agent(&snapshot, "real-child").is_launched_child());
    assert_eq!(rows(&snapshot).len(), 1, "no standalone child row");
    let nested = row(&snapshot, "real-parent").sub_agents();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].id, "real-child");
    assert_eq!(nested[0].pane.as_ref(), Some(&child_pane.pane_id));
}

fn discovery_on_registered_codex_child(
    session_id: &str,
) -> (SidebarSnapshot, PaneRef, Vec<DiagEvent>) {
    let (snapshot, child_pane) = provisional_codex_adopted_by_discovery(true);
    let mut parent_pane = pane("%1", "claude", "/repo/main");
    parent_pane.pane_process_start = Some(ago(30));
    let panes = vec![parent_pane, child_pane.clone()];
    let mut observation = identity_observation("codex", session_id, 1);
    observation.transcript_path = PathBuf::from(format!("/codex/refreshed/{session_id}.jsonl"));
    let (snapshot, diagnostics) =
        snapshot.with_local_sessions_and_diagnostics(&panes, vec![observation]);
    (
        snapshot.with_live_panes(panes, None),
        child_pane,
        diagnostics,
    )
}

#[test]
fn registered_launched_child_reserves_its_pane_from_other_rollouts() {
    let (snapshot, child_pane, diagnostics) = discovery_on_registered_codex_child("guardian");

    assert_eq!(
        diagnostics,
        [DiagEvent::LocalSessionBindRejected {
            agent_kind: AgentKind::new_unchecked("codex"),
            agent_session_id: AgentSessionId::from("guardian"),
            pane_id: child_pane.pane_id.clone(),
            reason: LocalSessionBindRejectReason::PaneReserved,
        }]
    );
    assert!(
        snapshot
            .agents
            .iter()
            .all(|agent| agent.agent_id != "guardian")
    );
    assert_eq!(
        rows(&snapshot).len(),
        1,
        "no standalone child or Guardian row"
    );
    let nested = row(&snapshot, "real-parent").sub_agents();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].id, "real-child");
    assert_eq!(nested[0].pane.as_ref(), Some(&child_pane.pane_id));
    assert_eq!(
        snapshot.agent_bound_to_pane(&child_pane).unwrap().agent_id,
        "real-child"
    );
}

#[test]
fn registered_launched_child_accepts_its_own_session_observation() {
    let (snapshot, child_pane, diagnostics) = discovery_on_registered_codex_child("real-child");

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let child = rollup_agent(&snapshot, "real-child");
    assert!(child.is_launched_child());
    assert_eq!(
        child.parent_agent_id,
        Some(AgentSessionId::from("launch_parent"))
    );
    assert_eq!(
        child.transcript_path.as_deref(),
        Some("/codex/refreshed/real-child.jsonl")
    );
    assert_eq!(rows(&snapshot).len(), 1, "no standalone child row");
    let nested = row(&snapshot, "real-parent").sub_agents();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].id, "real-child");
    assert_eq!(nested[0].pane.as_ref(), Some(&child_pane.pane_id));
    assert_eq!(
        snapshot.agent_bound_to_pane(&child_pane).unwrap().agent_id,
        "real-child"
    );
}

#[test]
fn registered_launched_child_accepts_its_own_session_without_clock_checks() {
    for (registered_at, process_start) in [(Some(ago(5)), Some(ago(30))), (None, None)] {
        let (mut snapshot, mut child_pane) = provisional_codex_adopted_by_discovery(true);
        let child = std::sync::Arc::make_mut(&mut snapshot.agents)
            .iter_mut()
            .find(|agent| agent.agent_id == "real-child")
            .unwrap();
        child.registered_at = registered_at;
        child_pane.pane_process_start = process_start;
        let mut parent_pane = pane("%1", "claude", "/repo/main");
        parent_pane.pane_process_start = Some(ago(30));
        let panes = vec![parent_pane, child_pane.clone()];
        let mut observation = identity_observation("codex", "real-child", 1);
        observation.transcript_path = PathBuf::from("/codex/refreshed/real-child.jsonl");

        let (snapshot, diagnostics) =
            snapshot.with_local_sessions_and_diagnostics(&panes, vec![observation]);
        let snapshot = snapshot.with_live_panes(panes, None);

        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let child = rollup_agent(&snapshot, "real-child");
        assert!(child.is_launched_child());
        assert_eq!(
            child.parent_agent_id,
            Some(AgentSessionId::from("launch_parent"))
        );
        assert_eq!(
            child.transcript_path.as_deref(),
            Some("/codex/refreshed/real-child.jsonl")
        );
        assert_eq!(rows(&snapshot).len(), 1, "no standalone child row");
        let nested = row(&snapshot, "real-parent").sub_agents();
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].id, "real-child");
        assert_eq!(nested[0].pane.as_ref(), Some(&child_pane.pane_id));
        assert_eq!(
            snapshot.agent_bound_to_pane(&child_pane).unwrap().agent_id,
            "real-child"
        );
    }
}

#[test]
fn discovery_keeps_an_adopted_provisional_root_a_root_row() {
    let (snapshot, child_pane) = provisional_codex_adopted_by_discovery(false);

    assert!(!rollup_agent(&snapshot, "real-child").is_launched_child());
    assert!(row(&snapshot, "real-parent").sub_agents().is_empty());
    let root = row(&snapshot, "real-child");
    assert_eq!(
        root.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&child_pane.pane_id)
    );
}

#[test]
fn a_fresh_local_session_takes_its_workspaces_own_lane_and_a_stored_row_keeps_its_own() {
    use crate::ids::{Lane, LaneHome};
    let mut pane = pane("%1", "kiro-cli chat --v3", "/repo/main");
    pane.pane_process_start = Some(ago(21));
    let trunk = Lane::own(LaneHome::Trunk, "/repo/main");
    let fold = |agents: Vec<AgentState>| {
        let mut snapshot = room(agents);
        snapshot
            .own_lanes
            .insert("/repo/main".to_owned(), trunk.clone());
        snapshot.with_local_sessions(
            std::slice::from_ref(&pane),
            vec![event_observation("sess-live", 20, 10)],
        )
    };

    let fresh = fold(Vec::new());
    let agent = rollup_agent(&fresh, "sess-live");
    assert_eq!(agent.lane, Some(trunk.clone()));
    assert!(crate::address::agent_in_lane(
        agent,
        &crate::address::LaneSelector::parse(Some("root"))
    ));
    assert_eq!(agent.channel, None);

    let mut stored = crate::testkit::agent_state("kiro", "sess-live", ago(30));
    stored.pane = Some(pane.clone());
    stored.worktree_path = Some("/repo/main".to_owned());
    let kept = fold(vec![stored]);
    let agent = rollup_agent(&kept, "sess-live");
    assert_eq!(
        agent.transcript_path.as_deref(),
        Some("/kiro/sess-live/messages.jsonl"),
        "the observation bound the stored row"
    );
    assert_eq!(
        agent.lane, None,
        "a row stored without a lane stays lane-less"
    );
}

#[test]
fn hooked_deepseek_row_keeps_native_open_ask_within_flush_lag_and_yields_when_stale() {
    let pane = pane("%1", "dsh-tui", "/repo/main");
    let make_waiting = || {
        let mut durable = agent("deepseek", "ds-session", AgentStatus::Waiting, 20)
            .active_ago(20)
            .worktree("/repo/main")
            .in_pane("%1");
        durable.task = Some("bash: run git push".to_owned());
        durable.waiting_since = Some(ago(20));
        durable.open_ask = Some(crate::agents::OpenAsk {
            id: "ask_0123456789abcdef".parse().unwrap(),
            kind: crate::agents::AskKind::Permission,
            detail: Some("bash: run git push".to_owned()),
            extra_questions: 0,
            native_key: Some("call-approve".to_owned()),
            since: ago(20),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        });
        durable
    };

    // Older (25s ago), equal (20s ago), and within the 1s flush lag (19s ago)
    // keep the native OpenAsk and Waiting status while attaching transcript_path.
    for local_secs_ago in [25, 20, 19] {
        let mut local = observation("ds-session", 30, Some(local_secs_ago), None);
        local.kind = AgentKind::new_unchecked("deepseek");
        local.transcript_path =
            PathBuf::from("/dsh/sessions/bucket/ds-session/session.v4.jsonl.zstd");
        let projected = lifecycle_state(&mut local);
        projected.status = AgentStatus::Running;
        projected.phase = TurnPhase::Reasoning;

        let snapshot = room(vec![make_waiting()])
            .with_local_sessions(std::slice::from_ref(&pane), vec![local])
            .with_live_panes(vec![pane.clone()], None);
        let agent = rollup_agent(&snapshot, "ds-session");
        assert_eq!(agent.status, AgentStatus::Waiting, "lag={local_secs_ago}");
        assert!(
            agent.open_ask.is_some(),
            "local log fold within flush lag must keep DeepSeek's native OpenAsk (lag={local_secs_ago})"
        );
        assert_eq!(agent.task.as_deref(), Some("bash: run git push"));
        assert_eq!(
            agent.transcript_path.as_deref(),
            Some("/dsh/sessions/bucket/ds-session/session.v4.jsonl.zstd")
        );
    }

    // Strictly past the 1s flush lag (e.g. plugin disabled mid-session and a later turn ran),
    // the fresher local log overrides Waiting and clears the stale OpenAsk.
    let mut fresher = observation("ds-session", 30, Some(15), None);
    fresher.kind = AgentKind::new_unchecked("deepseek");
    fresher.transcript_path =
        PathBuf::from("/dsh/sessions/bucket/ds-session/session.v4.jsonl.zstd");
    let projected = lifecycle_state(&mut fresher);
    projected.status = AgentStatus::Success;
    projected.phase = TurnPhase::Idle;
    let snapshot = room(vec![make_waiting()])
        .with_local_sessions(std::slice::from_ref(&pane), vec![fresher])
        .with_live_panes(vec![pane.clone()], None);
    let updated = rollup_agent(&snapshot, "ds-session");
    assert_eq!(updated.status, AgentStatus::Success);
    assert!(
        updated.open_ask.is_none(),
        "stale native OpenAsk must clear"
    );

    // A stale Running row (dropped turn_end) also falls back to the fresher local log fold.
    let mut running = agent("deepseek", "ds-run", AgentStatus::Running, 20)
        .active_ago(20)
        .worktree("/repo/main")
        .in_pane("%1");
    running.compacting_since = Some(ago(20));
    let mut ended = observation("ds-run", 30, Some(15), None);
    ended.kind = AgentKind::new_unchecked("deepseek");
    ended.transcript_path = PathBuf::from("/dsh/sessions/bucket/ds-run/session.v4.jsonl.zstd");
    let projected = lifecycle_state(&mut ended);
    projected.status = AgentStatus::Success;
    projected.phase = TurnPhase::Idle;
    let snapshot = room(vec![running])
        .with_local_sessions(std::slice::from_ref(&pane), vec![ended])
        .with_live_panes(vec![pane], None);
    let row = rollup_agent(&snapshot, "ds-run");
    assert_eq!(row.status, AgentStatus::Success);
    assert_eq!(row.compacting_since, None);
}

#[test]
fn pluginless_deepseek_row_still_projects_local_log_lifecycle() {
    let mut pane = pane("%1", "dsh-tui", "/repo/main");
    pane.pane_process_start = Some(ago(25));
    let mut local = event_observation("11111111-1111-4111-8111-111111111111", 20, 5);
    local.kind = AgentKind::new_unchecked("deepseek");
    local.transcript_path = PathBuf::from(
        "/dsh/sessions/bucket/11111111-1111-4111-8111-111111111111/session.v4.jsonl.zstd",
    );
    let projected = lifecycle_state(&mut local);
    projected.status = AgentStatus::Running;
    projected.phase = TurnPhase::Acting;

    let snapshot = room(Vec::new())
        .with_local_sessions(std::slice::from_ref(&pane), vec![local])
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&snapshot, "11111111-1111-4111-8111-111111111111");
    assert_eq!(agent.status, AgentStatus::Running);
    assert_eq!(agent.phase, TurnPhase::Acting);
}

#[test]
fn same_second_local_wait_keeps_hook_subsecond_floor_across_activity_join() {
    let pane = pane("%1", "agy", "/repo/main");
    let whole_second = ago(10);
    let hook_instant = whole_second + std::time::Duration::from_millis(89);
    let mut durable = agent("antigravity", "conversation-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    durable.last_activity = hook_instant;
    durable.last_seen = hook_instant;
    durable.turn_started_at = Some(hook_instant);

    let mut local = observation("conversation-a", 20, Some(10), Some(20));
    local.kind = AgentKind::new_unchecked("antigravity");
    local.last_activity = whole_second;
    let projected = lifecycle_state(&mut local);
    projected.status = AgentStatus::Waiting;
    projected.phase = TurnPhase::Idle;
    projected.native_prompt_detail = Some("Which option?".to_owned());
    projected.waiting_since = Some(whole_second);

    let prior_touch = crate::agent_activity::AgentActivity {
        kind: AgentKind::new_unchecked("antigravity"),
        agent_id: "conversation-a".into(),
        at: hook_instant,
        tool_at: None,
        repeat: None,
        running_tool: None,
        running_tool_at: None,
    };
    let waiting = room(vec![durable.clone()])
        .with_local_sessions(std::slice::from_ref(&pane), vec![local.clone()])
        .with_agent_activity(std::slice::from_ref(&prior_touch))
        .with_live_panes(vec![pane.clone()], None);
    assert_eq!(
        row(&waiting, "conversation-a").status(),
        Some(AgentStatus::Waiting),
        "same-second PreInvocation heartbeat must not falsely answer the transcript wait"
    );

    let later_touch = crate::agent_activity::AgentActivity {
        at: hook_instant + std::time::Duration::from_secs(1),
        ..prior_touch
    };
    let answered = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane), vec![local])
        .with_agent_activity(&[later_touch])
        .with_live_panes(vec![pane], None);
    assert_eq!(
        row(&answered, "conversation-a").status(),
        Some(AgentStatus::Running),
        "strictly newer hook activity still clears the transcript wait"
    );
}

#[test]
fn local_fold_not_newer_than_open_ask_preserves_antigravity_permission_ask() {
    use crate::agents::context::record::AgentContextRecord;
    use crate::agents::{
        AgentContext, AskKind, OpenAsk, PermissionMode, TurnSettle, TurnSettleOutcome,
    };

    let pane = pane("%1", "agy", "/repo/main");
    let whole_second = ago(10);
    let ask_since = whole_second + std::time::Duration::from_millis(336);
    let open_ask = OpenAsk {
        id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Permission,
        detail: None,
        extra_questions: 0,
        native_key: None,
        since: ask_since,
        granted_mode: Some(PermissionMode::Auto),
        permission_tool: None,
        plan_excerpt: None,
    };
    let mut durable = agent("antigravity", "conversation-a", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    durable.mode = Some(PermissionMode::AutoApprove);
    durable.phase = TurnPhase::Idle;
    durable.last_activity = ask_since;
    durable.last_seen = ask_since;
    durable.turn_started_at = Some(ago(20));
    durable.waiting_since = Some(ask_since);
    durable.open_ask = Some(open_ask.clone());

    let context_at = |at: jiff::Timestamp| {
        let mut ctx = AgentContext::new("antigravity", at);
        ctx.settle = Some(TurnSettle::new(at, TurnSettleOutcome::NativeWait));
        AgentContextRecord::new("antigravity", "conversation-a", ctx)
    };

    for (label, local_activity, settle_at) in [
        ("same-second floor", whole_second, ask_since),
        (
            "equal instant with newer NativeWait repaint",
            ask_since,
            ask_since + std::time::Duration::from_millis(250),
        ),
    ] {
        let mut local = observation("conversation-a", 30, Some(10), Some(30));
        local.kind = AgentKind::new_unchecked("antigravity");
        local.last_activity = local_activity;
        local.transcript_path = PathBuf::from("/agy/brain/conversation-a/transcript_full.jsonl");
        let projected = lifecycle_state(&mut local);
        projected.status = AgentStatus::Running;
        projected.phase = TurnPhase::Reasoning;

        let snapshot = room(vec![durable.clone()])
            .with_local_sessions(std::slice::from_ref(&pane), vec![local])
            .with_agent_context(vec![context_at(settle_at)])
            .with_live_panes(vec![pane.clone()], None);
        let agent = rollup_agent(&snapshot, "conversation-a");
        assert_eq!(agent.status, AgentStatus::Waiting, "{label}");
        assert_eq!(agent.waiting_since, Some(ask_since), "{label}");
        assert_eq!(agent.open_ask.as_ref(), Some(&open_ask), "{label}");
        assert_eq!(agent.actionable_blocking_ask(), Some(&open_ask), "{label}");
        assert_eq!(
            crate::harness::auto_approve::eligible_permission_ask(agent),
            Some(&open_ask),
            "{label}"
        );
        assert_eq!(
            agent.transcript_path.as_deref(),
            Some("/agy/brain/conversation-a/transcript_full.jsonl"),
            "{label}"
        );
    }

    let mut newer = observation("conversation-a", 30, Some(9), Some(30));
    newer.kind = AgentKind::new_unchecked("antigravity");
    newer.last_activity = whole_second + std::time::Duration::from_secs(1);
    let projected = lifecycle_state(&mut newer);
    projected.status = AgentStatus::Success;
    projected.phase = TurnPhase::Idle;

    let cleared = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane), vec![newer])
        .with_live_panes(vec![pane], None);
    let agent = rollup_agent(&cleared, "conversation-a");
    assert_eq!(agent.status, AgentStatus::Success);
    assert_eq!(agent.waiting_since, None);
    assert_eq!(agent.open_ask, None);
}

#[test]
fn current_local_lifecycle_without_percentage_preserves_antigravity_durable_reading() {
    use crate::agents::AgentUsageSummary;
    use crate::agents::context::reading::{CallSplit, ContextFill, ContextReading, Occupancy};

    let pane1 = pane("%1", "agy", "/repo/main");
    let split = CallSplit::new(Some(2_052), Some(0), Some(8_075), Some(14)).unwrap();
    let reading_at = ago(12);

    let mut durable = agent("antigravity", "conversation-a", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    durable.last_activity = reading_at;
    durable.last_seen = reading_at;
    durable.usage = AgentUsageSummary::from_reading(ContextReading::provider_and_call(
        Occupancy::tokens(14_383),
        split,
        jiff::Timestamp::UNIX_EPOCH,
    ));
    durable.usage.context_window = Some(1_048_576);
    durable.usage_reading_at = Some(reading_at);

    let mut local = observation("conversation-a", 20, Some(5), Some(20));
    local.kind = AgentKind::new_unchecked("antigravity");
    let projected = lifecycle_state(&mut local);
    projected.status = AgentStatus::Running;
    projected.phase = TurnPhase::Acting;
    projected.usage = None;

    let snapshot = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane1), vec![local])
        .with_live_panes(vec![pane1], None);

    let folded = rollup_agent(&snapshot, "conversation-a");
    let fill = folded
        .context_fill()
        .expect("durable ProviderAndCall reading must survive context_pct: None");
    assert_eq!(fill.tokens(), Some(14_383));
    assert_eq!(fill.call(), Some(split));
    assert_eq!(fill.display_percent(), Some(1));
    assert_eq!(folded.usage_reading_at, Some(reading_at));
    assert_eq!(
        row(&snapshot, "conversation-a")
            .context_fill()
            .and_then(ContextFill::tokens),
        Some(14_383)
    );
    assert_eq!(
        row(&snapshot, "conversation-a")
            .context_fill()
            .and_then(ContextFill::call),
        Some(split)
    );

    let mut provisional = agent("antigravity", "launch_agy", AgentStatus::Running, 1).in_pane("%2");
    provisional.usage = AgentUsageSummary::from_reading(ContextReading::provider_and_call(
        Occupancy::tokens(14_383),
        split,
        jiff::Timestamp::UNIX_EPOCH,
    ));
    provisional.usage.context_window = Some(1_048_576);
    provisional.usage_reading_at = Some(reading_at);
    let pane2 = pane("%2", "agy", "/repo/main");
    let adopted_snapshot = room(vec![provisional]).with_local_sessions(
        std::slice::from_ref(&pane2),
        vec![identity_observation("antigravity", "conversation-b", 1)],
    );
    let adopted = rollup_agent(&adopted_snapshot, "conversation-b");
    let adopted_fill = adopted
        .context_fill()
        .expect("IdentityOnly adoption must preserve durable token reading");
    assert_eq!(adopted_fill.tokens(), Some(14_383));
    assert_eq!(adopted_fill.call(), Some(split));
}

#[test]
fn disappearing_local_percentage_clears_kiro_percentage_reading() {
    use crate::agents::AgentUsageSummary;
    use crate::agents::context::reading::{ContextReading, Occupancy, OccupancyMeasure};

    let pane1 = pane("%1", "kiro-cli", "/repo/main");
    let reading_at = ago(12);
    let mut durable = agent("kiro", "kiro-sess", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    durable.last_activity = reading_at;
    durable.last_seen = reading_at;
    durable.usage = AgentUsageSummary::from_reading(ContextReading::occupancy_only(
        Occupancy::percent(42.0).unwrap(),
        OccupancyMeasure::ProviderFigure,
        jiff::Timestamp::UNIX_EPOCH,
    ));
    durable.usage_reading_at = Some(reading_at);

    let mut local = observation("kiro-sess", 20, Some(5), Some(20));
    local.kind = AgentKind::new_unchecked("kiro");
    let projected = lifecycle_state(&mut local);
    projected.status = AgentStatus::Idle;
    projected.phase = TurnPhase::Idle;
    projected.usage = None;

    let snapshot = room(vec![durable])
        .with_local_sessions(std::slice::from_ref(&pane1), vec![local])
        .with_live_panes(vec![pane1], None);

    let folded = rollup_agent(&snapshot, "kiro-sess");
    assert_eq!(folded.context_fill(), None);
    assert_eq!(folded.usage_reading_at, None);

    let mut provisional = agent("kiro", "launch_kiro", AgentStatus::Running, 1).in_pane("%2");
    provisional.usage = AgentUsageSummary::from_reading(ContextReading::occupancy_only(
        Occupancy::percent(42.0).unwrap(),
        OccupancyMeasure::ProviderFigure,
        jiff::Timestamp::UNIX_EPOCH,
    ));
    provisional.usage_reading_at = Some(reading_at);
    let pane2 = pane("%2", "kiro-cli", "/repo/main");
    let adopted_snapshot = room(vec![provisional]).with_local_sessions(
        std::slice::from_ref(&pane2),
        vec![identity_observation("kiro", "kiro-real", 1)],
    );
    let adopted = rollup_agent(&adopted_snapshot, "kiro-real");
    assert_eq!(adopted.context_fill(), None);
    assert_eq!(adopted.usage_reading_at, None);
}

#[test]
fn local_session_usage_carries_exact_marked_percent_and_explicit_clear() {
    use crate::agents::AgentUsageSummary;
    use crate::agents::context::reading::{ContextReading, Occupancy, OccupancyMeasure};

    let mut pane1 = pane("%1", "kiro-cli", "/repo/main");
    pane1.pane_process_start = Some(ago(21));
    let reading_at = ago(10);
    let mut local = observation("kiro-exact", 20, Some(10), Some(20));
    local.kind = AgentKind::new_unchecked("kiro");
    let projected = lifecycle_state(&mut local);
    projected.status = AgentStatus::Success;
    projected.phase = TurnPhase::Idle;
    projected.usage = Some(AgentUsageSummary::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent(12.6).unwrap(),
            OccupancyMeasure::ProviderFigure,
            jiff::Timestamp::UNIX_EPOCH,
        ),
    ));

    let snapshot = room(Vec::new())
        .with_local_sessions(std::slice::from_ref(&pane1), vec![local])
        .with_live_panes(vec![pane1.clone()], None);
    let folded = rollup_agent(&snapshot, "kiro-exact");
    let fill = folded
        .context_fill()
        .expect("exact marked local percentage survives local session fold");
    assert_eq!(fill.exact_percent(), Some(12.6));
    assert_eq!(fill.display_percent(), Some(12));
    assert_eq!(folded.usage_reading_at, Some(reading_at));

    let mut clear_obs = observation("kiro-exact", 20, Some(5), Some(20));
    clear_obs.kind = AgentKind::new_unchecked("kiro");
    let clear_state = lifecycle_state(&mut clear_obs);
    clear_state.status = AgentStatus::Idle;
    clear_state.phase = TurnPhase::Idle;
    clear_state.usage = Some(AgentUsageSummary::cleared());
    let cleared = snapshot.with_local_sessions(std::slice::from_ref(&pane1), vec![clear_obs]);
    let cleared_agent = rollup_agent(&cleared, "kiro-exact");
    assert_eq!(cleared_agent.context_fill(), None);
    assert_eq!(cleared_agent.usage_reading_at, Some(ago(5)));
    assert!(!cleared_agent.usage.is_reading_cleared());
}
