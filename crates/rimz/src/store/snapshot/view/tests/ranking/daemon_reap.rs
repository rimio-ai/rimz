use std::sync::Arc;

use crate::ids::AgentSessionId;

use super::*;

fn daemon_codex(id: &str, worktree: &str, owner_pid: u32) -> AgentState {
    let mut codex = paneless_codex(id, worktree, 1_000);
    codex.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        id,
        owner_pid,
        None,
    ));
    codex
}

fn rollup_ids(snapshot: &SidebarSnapshot) -> Vec<String> {
    let mut ids: Vec<String> = snapshot
        .agents
        .iter()
        .map(|a| a.agent_id.to_string())
        .collect();
    ids.sort();
    ids
}

#[test]
fn daemon_session_reap_handles_loaded_set_edges() {
    struct Case {
        label: &'static str,
        daemon_pids: Vec<u32>,
        loaded: Option<Vec<&'static str>>,
        agents: Vec<AgentState>,
        expected: Vec<&'static str>,
    }

    for case in [
        Case {
            label: "absent daemon session is reaped",
            daemon_pids: vec![7],
            loaded: Some(vec!["t-live"]),
            agents: vec![
                daemon_codex("t-live", "/repo/a", 7),
                daemon_codex("t-gone", "/repo/b", 7),
            ],
            expected: vec!["t-live"],
        },
        Case {
            label: "unknown loaded set keeps every session",
            daemon_pids: vec![7],
            loaded: None,
            agents: vec![daemon_codex("t-gone", "/repo/b", 7)],
            expected: vec!["t-gone"],
        },
        Case {
            label: "empty daemon pids keeps every session",
            daemon_pids: Vec::new(),
            loaded: Some(Vec::new()),
            agents: vec![daemon_codex("t-gone", "/repo/b", 7)],
            expected: vec!["t-gone"],
        },
        Case {
            label: "standalone codex is not reaped by loaded set",
            daemon_pids: vec![7],
            loaded: Some(Vec::new()),
            agents: vec![daemon_codex("t-standalone", "/repo/b", 99)],
            expected: vec!["t-standalone"],
        },
        Case {
            label: "daemon owner kind is authoritative for new records",
            daemon_pids: vec![7],
            loaded: Some(Vec::new()),
            agents: {
                let mut daemon = daemon_codex("t-gone", "/repo/b", 99);
                daemon.runtime_owner = Some(RuntimeOwner::new(
                    RuntimeOwnerKind::Daemon,
                    "t-gone",
                    99,
                    None,
                ));
                vec![daemon]
            },
            expected: Vec::new(),
        },
        Case {
            label: "subagents and other kinds are not daemon-mode codex",
            daemon_pids: vec![7],
            loaded: Some(Vec::new()),
            agents: {
                let mut sub = daemon_codex("sub-1", "/repo/a", 7);
                sub.parent_agent_id = Some("root-1".into());
                let mut claude = daemon_codex("claude-1", "/repo/c", 7);
                claude.kind = AgentKind::new_unchecked("claude");
                vec![sub, claude]
            },
            expected: vec!["claude-1", "sub-1"],
        },
    ] {
        let daemon_pids = case.daemon_pids.into_iter().collect::<BTreeSet<_>>();
        let loaded = case
            .loaded
            .map(|ids| ids.into_iter().map(str::to_owned).collect::<BTreeSet<_>>());
        let mut snapshot = room(case.agents);
        snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
            daemon_pids: &daemon_pids,
            loaded: loaded.as_ref(),
            frame_panes: None,
        });
        assert_eq!(rollup_ids(&snapshot), case.expected, "{}", case.label);
    }
}

#[test]
fn daemon_session_reap_handles_stamped_pane_liveness() {
    struct Case {
        label: &'static str,
        agent: AgentState,
        frame_panes: Option<Vec<PaneRef>>,
        expected: Vec<&'static str>,
    }

    for case in [
        Case {
            label: "dead stamped pane is reaped when absent from live frame",
            agent: daemon_codex("t-gone", "/repo/a", 7).in_pane("%dead"),
            frame_panes: Some(vec![pane("%other", "codex", "/repo/a")]),
            expected: Vec::new(),
        },
        Case {
            label: "live stamped pane keeps absent loaded thread",
            agent: daemon_codex("t-gone", "/repo/a", 7).in_pane("%live"),
            frame_panes: Some(vec![pane("%live", "codex", "/repo/a")]),
            expected: vec!["t-gone"],
        },
        Case {
            label: "absent frame keeps stamped daemon session",
            agent: daemon_codex("t-gone", "/repo/a", 7).in_pane("%dead"),
            frame_panes: None,
            expected: vec!["t-gone"],
        },
        Case {
            label: "paneless absent loaded thread still reaps",
            agent: daemon_codex("t-gone", "/repo/a", 7),
            frame_panes: Some(vec![pane("%other", "codex", "/repo/a")]),
            expected: Vec::new(),
        },
    ] {
        let daemon_pids = BTreeSet::from([7]);
        let loaded = BTreeSet::new();
        let mut snapshot = room(vec![case.agent]);
        snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
            daemon_pids: &daemon_pids,
            loaded: Some(&loaded),
            frame_panes: case.frame_panes.as_deref(),
        });
        assert_eq!(rollup_ids(&snapshot), case.expected, "{}", case.label);
    }
}

#[test]
fn host_pane_roots_are_dropped_only_when_frame_is_present() {
    let host_root = agent("claude", "host-root", AgentStatus::Running, 1_000)
        .worktree("/repo/daemon")
        .in_pane("%host");
    let mut host_child = agent("claude", "host-child", AgentStatus::Running, 1_001)
        .worktree("/repo/daemon")
        .in_pane("%host");
    host_child.parent_agent_id = Some("host-root".into());
    let normal = agent("claude", "normal", AgentStatus::Running, 1_002)
        .worktree("/repo/main")
        .in_pane("%work");
    let mut host_pane = pane("%host", "claude", "/repo/daemon");
    host_pane.spawn_command = Some("claude remote-control --spawn worktree".to_owned());
    let work_pane = pane("%work", "claude", "/repo/main");
    let mut snapshot = room(vec![host_root.clone(), host_child.clone(), normal.clone()]);

    snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &BTreeSet::new(),
        loaded: None,
        frame_panes: Some(&[host_pane, work_pane]),
    });

    assert_eq!(rollup_ids(&snapshot), vec!["normal"]);

    let mut snapshot = room(vec![host_root, host_child, normal]);
    snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &BTreeSet::new(),
        loaded: None,
        frame_panes: None,
    });

    assert_eq!(
        rollup_ids(&snapshot),
        vec!["host-child", "host-root", "normal"]
    );
}

#[test]
fn daemon_view_agent_survives_reap_and_live_pane_fold() {
    let root = agent("claude", "loop-root", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%loop");
    let host = agent("claude", "host-root", AgentStatus::Running, 1_001)
        .worktree("/repo/daemon")
        .in_pane("%host");
    let mut loop_pane = pane("%loop", "claude", "/repo/main");
    loop_pane.view_name = Some(crate::pane::DAEMONS_VIEW_NAME.to_owned());
    let mut host_pane = pane("%host", "claude", "/repo/daemon");
    host_pane.view_name = Some(crate::pane::DAEMONS_VIEW_NAME.to_owned());
    host_pane.spawn_command = Some("claude remote-control --spawn worktree".to_owned());
    let panes = vec![loop_pane.clone(), host_pane];
    let mut snapshot = room(vec![root, host]);

    snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &BTreeSet::new(),
        loaded: None,
        frame_panes: Some(&panes),
    });

    assert_eq!(rollup_ids(&snapshot), vec!["loop-root"]);
    let snapshot = snapshot.with_live_panes(panes);
    assert_eq!(snapshot.agent_panes.len(), 1);
    assert!(
        snapshot
            .worktree_groups
            .iter()
            .flat_map(|group| group.rows.iter())
            .any(|row| {
                row.is_agent()
                    && row
                        .pane
                        .as_ref()
                        .is_some_and(|pane| pane.pane_id == loop_pane.pane_id)
            })
    );
}

#[test]
fn daemon_session_reap_fences_dropped_sessions_and_preserves_sharing_on_noop() {
    let daemon_pids = BTreeSet::from([7]);
    let loaded = BTreeSet::from(["t-live".to_owned()]);
    let mut live_only = room(vec![daemon_codex("t-live", "/repo/a", 7)]);
    let agents_before = Arc::clone(&live_only.agents);
    let fenced_before = Arc::clone(&live_only.fenced_sessions);
    live_only.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &daemon_pids,
        loaded: Some(&loaded),
        frame_panes: None,
    });
    assert!(Arc::ptr_eq(&agents_before, &live_only.agents));
    assert!(Arc::ptr_eq(&fenced_before, &live_only.fenced_sessions));

    let mut free_pane = pane("%free", "codex", "/repo/a");
    free_pane.pane_process_start = Some(ago(30));
    let obs = crate::agents::LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("codex"),
        session_id: AgentSessionId::from("t-gone"),
        workspace: PathBuf::from("/repo/a"),
        transcript_path: PathBuf::from("/codex/t-gone.jsonl"),
        created_at: ago(20),
        fresh_binding_at: Some(ago(20)),
        first_event_at: Some(ago(10)),
        last_activity: ago(5),
        projection: crate::agents::LocalSessionProjection::IdentityOnly,
    };
    let mut snapshot = room(vec![daemon_codex("t-gone", "/repo/a", 7)]);
    snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &daemon_pids,
        loaded: Some(&loaded),
        frame_panes: Some(std::slice::from_ref(&free_pane)),
    });
    assert!(rollup_ids(&snapshot).is_empty());
    assert!(snapshot.fenced_sessions.contains(&(
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("t-gone")
    )));
    let after_free = snapshot
        .clone()
        .with_local_sessions(std::slice::from_ref(&free_pane), vec![obs.clone()]);
    assert!(rollup_ids(&after_free).is_empty());

    let mut resumed_pane = free_pane;
    resumed_pane.resumed_session_id = Some(AgentSessionId::from("t-gone"));
    let after_resumed = snapshot.with_local_sessions(&[resumed_pane], vec![obs]);
    assert_eq!(rollup_ids(&after_resumed), vec!["t-gone"]);
}

#[test]
fn host_pane_reap_fences_dropped_sessions_and_preserves_sharing_on_noop() {
    let mut host_pane = pane("%host", "claude", "/repo/main");
    host_pane.spawn_command = Some("claude remote-control --spawn worktree".to_owned());
    let work_pane = pane("%work", "claude", "/repo/main");
    let normal = agent("claude", "normal", AgentStatus::Running, 1_002)
        .worktree("/repo/main")
        .in_pane("%work");

    let mut noop = room(vec![normal.clone()]);
    let agents_before = Arc::clone(&noop.agents);
    let fenced_before = Arc::clone(&noop.fenced_sessions);
    noop.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &BTreeSet::new(),
        loaded: None,
        frame_panes: Some(&[host_pane.clone(), work_pane.clone()]),
    });
    assert!(Arc::ptr_eq(&agents_before, &noop.agents));
    assert!(Arc::ptr_eq(&fenced_before, &noop.fenced_sessions));

    let host_root = agent("claude", "host-root", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%host");
    let mut host_child = agent("claude", "host-child", AgentStatus::Running, 1_001)
        .worktree("/repo/main")
        .in_pane("%host");
    host_child.parent_agent_id = Some("host-root".into());
    let mut free_pane = pane("%free", "claude", "/repo/main");
    free_pane.pane_process_start = Some(ago(30));

    let mut snapshot = room(vec![host_root, host_child, normal]);
    snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &BTreeSet::new(),
        loaded: None,
        frame_panes: Some(&[host_pane, work_pane, free_pane.clone()]),
    });
    assert_eq!(rollup_ids(&snapshot), vec!["normal"]);
    assert!(snapshot.fenced_sessions.contains(&(
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("host-root")
    )));
    assert!(snapshot.fenced_sessions.contains(&(
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("host-child")
    )));
    assert!(!snapshot.fenced_sessions.contains(&(
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("normal")
    )));

    let obs = crate::agents::LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("claude"),
        session_id: AgentSessionId::from("host-root"),
        workspace: PathBuf::from("/repo/main"),
        transcript_path: PathBuf::from("/claude/host-root.jsonl"),
        created_at: ago(20),
        fresh_binding_at: Some(ago(20)),
        first_event_at: Some(ago(10)),
        last_activity: ago(5),
        projection: crate::agents::LocalSessionProjection::IdentityOnly,
    };
    let after_free = snapshot
        .clone()
        .with_local_sessions(std::slice::from_ref(&free_pane), vec![obs.clone()]);
    assert_eq!(rollup_ids(&after_free), vec!["normal"]);

    let mut resumed_pane = free_pane;
    resumed_pane.resumed_session_id = Some(AgentSessionId::from("host-root"));
    let after_resumed = snapshot.with_local_sessions(&[resumed_pane], vec![obs]);
    assert_eq!(rollup_ids(&after_resumed), vec!["host-root", "normal"]);
}
