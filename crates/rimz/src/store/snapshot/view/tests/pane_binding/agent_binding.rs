use super::*;
use crate::agents::{AgentContext, SessionOrigin};
use crate::ids::{MuxName, PaneId};

#[test]
fn on_screen_owner_follows_focus_and_unstamped_asks() {
    let mut actual = Vec::new();
    for (a_status, b_status, a_stamp, b_stamp, interrupted) in [
        (
            AgentStatus::Running,
            AgentStatus::Idle,
            Some(60),
            Some(30),
            false,
        ),
        (
            AgentStatus::Waiting,
            AgentStatus::Running,
            None,
            Some(30),
            false,
        ),
        (
            AgentStatus::Running,
            AgentStatus::Running,
            None,
            Some(30),
            false,
        ),
        (
            AgentStatus::Waiting,
            AgentStatus::Running,
            Some(60),
            Some(30),
            true,
        ),
        (
            AgentStatus::Waiting,
            AgentStatus::Waiting,
            Some(60),
            Some(30),
            false,
        ),
        (
            AgentStatus::Waiting,
            AgentStatus::Waiting,
            Some(30),
            Some(30),
            false,
        ),
    ] {
        let mut a = agent("opencode", "a", a_status, 1_000)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(1);
        let mut b = agent("opencode", "b", b_status, 2_000)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(10);
        for row in [&mut a, &mut b] {
            row.runtime_owner = Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "client",
                42,
                Some("start".into()),
            ));
        }
        a.on_screen_at = a_stamp.map(ago);
        b.on_screen_at = b_stamp.map(ago);
        if interrupted {
            a.context = Some(AgentContext {
                settle: Some(crate::agents::TurnSettle::new(
                    epoch(),
                    TurnSettleOutcome::Interrupted,
                )),
                ..AgentContext::new("opencode", epoch())
            });
        }
        let mut snapshot = room(vec![a, b]);
        snapshot.reap_stale_sessions();
        let retained = snapshot
            .agents
            .iter()
            .map(|row| row.agent_id.to_string())
            .collect::<Vec<_>>();
        let bound = snapshot.with_live_panes(vec![pane("%1", "opencode", "/repo/main")], None);
        actual.push((rows(&bound)[0].id.clone(), retained));
    }
    assert_eq!(
        actual,
        vec![
            ("b".into(), vec!["b".into()]),
            ("a".into(), vec!["a".into(), "b".into()]),
            ("b".into(), vec!["b".into()]),
            ("b".into(), vec!["b".into()]),
            ("b".into(), vec!["a".into(), "b".into()]),
            ("b".into(), vec!["a".into(), "b".into()]),
        ]
    );
}

#[test]
fn live_panes_overlay_only_matching_agent_rows() {
    for (label, stamped_pane, pane_command, expect_agent) in [
        (
            "stamped agent overlays matching pane",
            Some("%1"),
            "codex",
            true,
        ),
        (
            "unmatched store agent leaves process row",
            None,
            "zsh",
            false,
        ),
    ] {
        let mut codex =
            agent("codex", "sess-1", AgentStatus::Running, 1_000).worktree("/repo/main");
        if let Some(raw_pane) = stamped_pane {
            codex = codex.branch("main").in_pane(raw_pane);
        }
        let snapshot =
            room(vec![codex]).with_live_panes(vec![pane("%1", pane_command, "/repo/main")], None);

        assert_eq!(snapshot.worktree_groups.len(), 1, "{label}");
        assert_eq!(snapshot.worktree_groups[0].rows.len(), 1, "{label}");
        let row = &snapshot.worktree_groups[0].rows[0];
        assert_eq!(row.is_agent(), expect_agent, "{label}");
        assert_eq!(row.is_process(), !expect_agent, "{label}");
        assert_eq!(row.pane.as_ref().unwrap().pane_id.raw(), "%1", "{label}");
        if expect_agent {
            assert_eq!(row.id, "sess-1", "{label}");
        } else {
            assert_eq!(row.name, "zsh", "{label}");
        }
    }
}

#[test]
fn stamped_codex_returned_to_shell_without_hosted_process_renders_process_row() {
    // A stamped lazy agent holds through child foreground commands only while
    // the producer confirms its in-pane CLI process is still present. Once the
    // pane returns to a shell with no hosted agent process, the old Codex card
    // demotes even though the stale session remains in the rollup.
    let codex = agent("codex", "sess-1", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1");
    let returned = PaneRef {
        spawn_command: Some("/bin/rimz agents exec codex --worktree-path /repo/main".to_owned()),
        ..pane("%1", "zsh", "/repo/main")
    };
    let snapshot = room(vec![codex]).with_live_panes(vec![returned], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].is_process());
    assert_eq!(rows[0].name, "zsh");
    assert_eq!(rows[0].pane.as_ref().unwrap().pane_id.raw(), "%1");
}

#[test]
fn forked_side_session_does_not_repaint_primary_card() {
    // A persistent in-process fork has a fresh session id in the same pane and
    // process. Both sessions stamp `%1` as root agents, but the fork registered
    // later and just posted a prompt, so it holds the newer `last_activity`.
    // The card must stay on the primary (earliest-registered) session — never
    // flip to the fork.
    let mut main = agent("codex", "main-sess", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120);
    main.registered_at = Some(ago(600));

    let mut fork = agent("codex", "fork-sess", AgentStatus::Running, 2_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    fork.registered_at = Some(ago(60));

    let snapshot =
        room(vec![main, fork]).with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1, "one top-level row on the shared pane");
    assert!(rows[0].is_agent());
    assert_eq!(
        rows[0].id, "main-sess",
        "the card stays on the primary session, not the newer-activity fork",
    );
    assert_eq!(rows[0].pane.as_ref().unwrap().pane_id.raw(), "%1");
}

#[test]
fn turn_dead_primary_yields_pane_to_successful_same_pane_replacement() {
    let owner = |id| {
        RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            id,
            9_999,
            Some("process-start".to_owned()),
        )
    };

    let mut first = agent("codex", "first", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120)
        .overloaded_turn_error(110, "server_overloaded");
    first.registered_at = Some(ago(600));
    first.runtime_owner = Some(owner("first"));
    first.origin = Some(SessionOrigin::Fresh);
    first.launch_id = Some("launch-coder".into());
    first.role = Some("coder".to_owned());

    let mut second = agent("codex", "second", AgentStatus::Running, 2_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(60)
        .overloaded_turn_error(50, "server_overloaded");
    second.registered_at = Some(ago(300));
    second.runtime_owner = Some(owner("second"));
    second.origin = Some(SessionOrigin::Fresh);
    second.launch_id = Some("launch-coder".into());
    second.role = Some("coder".to_owned());

    let mut successful = agent("codex", "successful", AgentStatus::Success, 3_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    successful.registered_at = Some(ago(30));
    successful.runtime_owner = Some(owner("successful"));
    successful.origin = Some(SessionOrigin::Forked);
    successful.launch_id = Some("launch-coder".into());
    successful.role = Some("coder".to_owned());

    let pane_less = room(vec![first, second, successful]);
    let resolved = crate::address::resolve_one(
        &pane_less,
        "@coder",
        None,
        &crate::address::AddressContext {
            channel: None,
            origin: crate::address::ChannelOrigin::Stamped,
        },
    )
    .expect("launch role resolves without a pane frame");
    assert_eq!(resolved.agent_id.as_str(), "successful");
    let snapshot = pane_less.with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);

    let pane_rows = rows(&snapshot);
    assert_eq!(pane_rows.len(), 1);
    assert_eq!(pane_rows[0].id, "successful");
    assert_eq!(pane_rows[0].status(), Some(AgentStatus::Success));
    assert_eq!(
        pane_rows[0]
            .as_agent()
            .and_then(|card| card.handle.as_deref()),
        Some("coder")
    );
    let resolved = crate::address::resolve_one(
        &snapshot,
        "@coder",
        None,
        &crate::address::AddressContext {
            channel: None,
            origin: crate::address::ChannelOrigin::Stamped,
        },
    )
    .expect("launch role resolves through the pane owner");
    assert_eq!(resolved.agent_id.as_str(), "successful");

    let mut dead = agent("codex", "dead", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120)
        .overloaded_turn_error(110, "server_overloaded");
    dead.registered_at = Some(ago(600));
    dead.origin = Some(SessionOrigin::Fresh);

    let mut replacement = agent("codex", "replacement", AgentStatus::Success, 2_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    replacement.registered_at = Some(ago(60));
    replacement.origin = Some(SessionOrigin::Fresh);

    let snapshot = room(vec![dead, replacement])
        .with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);
    assert_eq!(rows(&snapshot)[0].id, "replacement");
}

#[test]
fn idle_primary_follows_a_newer_fork_until_it_is_prompted_again() {
    let mut primary = agent("codex", "primary", AgentStatus::Success, 1_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120);
    primary.registered_at = Some(ago(600));

    let mut fork = agent("codex", "fork", AgentStatus::Running, 2_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    fork.registered_at = Some(ago(60));

    let snapshot = room(vec![primary.clone(), fork.clone()])
        .with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);
    assert_eq!(rows(&snapshot)[0].id, "fork");

    primary.status = AgentStatus::Running;
    primary.last_activity = ago(1);
    let snapshot =
        room(vec![primary, fork]).with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);
    assert_eq!(rows(&snapshot)[0].id, "primary");
}

#[test]
fn antigravity_shared_pane_follows_latest_conversation() {
    let mut older = agent(
        "antigravity",
        "conversation-old",
        AgentStatus::Success,
        1_000,
    )
    .worktree("/repo/main")
    .in_pane("%1")
    .active_ago(120);
    older.registered_at = Some(ago(600));

    let mut newer = agent(
        "antigravity",
        "conversation-new",
        AgentStatus::Running,
        2_000,
    )
    .worktree("/repo/main")
    .in_pane("%1")
    .active_ago(5);
    newer.registered_at = Some(ago(60));

    let snapshot = room(vec![older.clone(), newer.clone()])
        .with_live_panes(vec![pane("%1", "agy", "/repo/main")], None);
    let pane_rows = rows(&snapshot);
    assert_eq!(pane_rows.len(), 1);
    assert_eq!(pane_rows[0].id, "conversation-new");

    older.status = AgentStatus::Running;
    let snapshot =
        room(vec![older, newer]).with_live_panes(vec![pane("%1", "agy", "/repo/main")], None);
    assert_eq!(rows(&snapshot)[0].id, "conversation-new");
}

#[test]
fn antigravity_open_legacy_roots_fall_back_to_latest_activity() {
    let mut older = agent(
        "antigravity",
        "conversation-old",
        AgentStatus::Running,
        1_000,
    )
    .worktree("/repo/main")
    .in_pane("%1")
    .active_ago(120);
    older.registered_at = None;
    let mut newer = agent(
        "antigravity",
        "conversation-new",
        AgentStatus::Running,
        2_000,
    )
    .worktree("/repo/main")
    .in_pane("%1")
    .active_ago(5);
    newer.registered_at = None;

    let snapshot =
        room(vec![older, newer]).with_live_panes(vec![pane("%1", "agy", "/repo/main")], None);

    assert_eq!(rows(&snapshot)[0].id, "conversation-new");
}

#[test]
fn antigravity_rested_roots_follow_latest_activity_over_registration() {
    let mut switched_back = agent(
        "antigravity",
        "conversation-old",
        AgentStatus::Success,
        1_000,
    )
    .worktree("/repo/main")
    .in_pane("%1")
    .active_ago(5);
    switched_back.registered_at = Some(ago(600));
    let mut previously_latest = agent(
        "antigravity",
        "conversation-new",
        AgentStatus::Success,
        2_000,
    )
    .worktree("/repo/main")
    .in_pane("%1")
    .active_ago(120);
    previously_latest.registered_at = Some(ago(60));

    let snapshot = room(vec![switched_back, previously_latest])
        .with_live_panes(vec![pane("%1", "agy", "/repo/main")], None);

    assert_eq!(rows(&snapshot)[0].id, "conversation-old");
}

#[test]
fn shared_pane_primary_is_stable_when_registration_ties() {
    for (label, a_active_ago, b_active_ago) in [
        ("agent-b is fresher", 120, 5),
        ("agent-a is fresher", 5, 120),
    ] {
        let mut agent_a = agent("codex", "agent-a", AgentStatus::Running, 1_000)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(a_active_ago);
        agent_a.registered_at = None;

        let mut agent_b = agent("codex", "agent-b", AgentStatus::Running, 2_000)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(b_active_ago);
        agent_b.registered_at = None;

        let snapshot = room(vec![agent_a, agent_b])
            .with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);

        let rows = rows(&snapshot);
        assert_eq!(
            rows.len(),
            1,
            "{label}: one top-level row on the shared pane"
        );
        assert!(rows[0].is_agent(), "{label}");
        assert_eq!(
            rows[0].id, "agent-a",
            "{label}: registration ties pin to the stable lowest session id",
        );
        assert_eq!(rows[0].pane.as_ref().unwrap().pane_id.raw(), "%1");
    }
}

#[test]
fn forked_side_session_survives_the_reaper_and_keeps_primary_card() {
    // Production shape: the ghost reaper runs before the live-pane fold
    // (`assemble.rs`). A persistent in-process fork shares the primary's daemon
    // owner pid, so the same-pane supersession reaper must spare the primary
    // instead of collapsing it as a relaunch — otherwise
    // `PaneBindingIndex` never sees the primary and the card flips to the
    // fork.
    let mut main = agent("codex", "main-sess", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120);
    main.registered_at = Some(ago(600));
    main.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "main-sess",
        9_999,
        None,
    )); // shared app-server daemon pid

    let mut fork = agent("codex", "fork-sess", AgentStatus::Running, 2_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5);
    fork.registered_at = Some(ago(60));
    fork.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "fork-sess",
        9_999,
        None,
    )); // same daemon pid — a fork, not a relaunch

    let mut snapshot = room(vec![main, fork]);
    snapshot.reap_stale_sessions();
    let snapshot = snapshot.with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1, "one top-level row on the shared pane");
    assert!(rows[0].is_agent());
    assert_eq!(
        rows[0].id, "main-sess",
        "the reaper spares the fork's primary, so the card stays on it end-to-end",
    );
}

#[test]
fn cleared_fresh_session_reaps_while_binding_tracks_open_turns() {
    for (label, main_status, main_origin, replacement_origin, expected) in [
        (
            "fresh replacement",
            AgentStatus::Success,
            Some(SessionOrigin::Fresh),
            Some(SessionOrigin::Fresh),
            "new-sess",
        ),
        (
            "fork outranks a rested primary",
            AgentStatus::Success,
            Some(SessionOrigin::Fresh),
            Some(SessionOrigin::Forked),
            "new-sess",
        ),
        (
            "fork stays below an open primary",
            AgentStatus::Running,
            Some(SessionOrigin::Fresh),
            Some(SessionOrigin::Forked),
            "main-sess",
        ),
    ] {
        let mut main = agent("codex", "main-sess", main_status, 1_000)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(120);
        main.registered_at = Some(ago(600));
        main.runtime_owner = Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "main-sess",
            9_999,
            None,
        ));
        main.origin = main_origin;

        let mut replacement = agent("codex", "new-sess", AgentStatus::Running, 2_000)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(5);
        replacement.registered_at = Some(ago(60));
        replacement.runtime_owner = Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "new-sess",
            9_999,
            None,
        ));
        replacement.origin = replacement_origin;

        let mut snapshot = room(vec![main, replacement]);
        snapshot.reap_stale_sessions();
        let snapshot = snapshot.with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);

        let rows = rows(&snapshot);
        assert_eq!(rows.len(), 1, "{label}");
        assert!(rows[0].is_agent(), "{label}");
        assert_eq!(rows[0].id, expected, "{label}");
    }
}

#[test]
fn relaunch_in_reused_cwd_still_takes_over_the_card() {
    // The earliest-registered preference must not over-pin. A genuine relaunch
    // is a NEW process whose start postdates the dead predecessor's last
    // activity, so the process-start guard evicts the old session before the
    // primary tiebreak runs — and the fresh session binds even though the dead
    // one registered earlier.
    let live = PaneRef {
        pane_process_start: Some(ago(30)),
        ..pane("%1", "codex", "/repo/main")
    };

    let mut dead = agent("codex", "old-sess", AgentStatus::Success, 1_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(120); // predates the new process start
    dead.registered_at = Some(ago(600)); // earliest-registered, yet evicted

    let mut fresh = agent("codex", "new-sess", AgentStatus::Running, 2_000)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(5); // postdates the new process start
    fresh.registered_at = Some(ago(20));

    let snapshot = room(vec![dead, fresh]).with_live_panes(vec![live], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].is_agent());
    assert_eq!(
        rows[0].id, "new-sess",
        "a relaunch (new process) takes over even though the dead session registered earlier",
    );
}

#[test]
fn an_unknown_eager_stamp_binds_only_its_own_pane_while_the_provider_runs_there() {
    // The pane-keyed invariant: a stamp the owner neither proves nor disproves
    // binds its exact pane id while the provider's program runs there. `%1`'s
    // command and cwd both match an agent stamped `%2`, and it still stays a
    // process row; a stamped `%1` that returned to its shell does the same.
    for (stamped, command, binds) in [
        ("%2", "claude", false),
        ("%1", "claude", true),
        ("%1", "zsh", false),
    ] {
        let claude = agent("claude", "sess-1", AgentStatus::Running, 1_000)
            .worktree("/repo/main")
            .in_pane(stamped);

        let snapshot =
            room(vec![claude]).with_live_panes(vec![pane("%1", command, "/repo/main")], None);

        let rows = &snapshot.worktree_groups[0].rows;
        assert_eq!(rows.len(), 1, "{stamped} over {command}");
        assert_eq!(rows[0].id == "sess-1", binds, "{stamped} over {command}");
        assert_eq!(rows[0].is_process(), !binds, "{stamped} over {command}");
        assert_eq!(rows[0].pane.as_ref().unwrap().pane_id.raw(), "%1");
    }
}

#[test]
fn live_agent_and_process_rows_are_pane_backed() {
    // In a live-pane fold, every visible top-level row is jumpable: agent
    // rows and process rows both carry a pane. A subagent that shares its
    // parent's pane nests in the parent card instead of becoming a second
    // top-level row with the same pane.
    let parent = agent("claude", "sess-root", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1");
    let child = child_state("sess-root", "child-1", AgentStatus::Running, 5)
        .worktree("/repo/main")
        .in_pane("%1");

    let snapshot = room(vec![parent, child]).with_live_panes(
        vec![
            pane("%1", "claude", "/repo/main"),
            pane("%2", "zsh", "/repo/main"),
        ],
        None,
    );

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 2, "root agent + process pane render two rows");
    assert!(
        rows.iter().all(|row| row.pane.is_some()),
        "every visible live-pane row has a pane: {rows:?}",
    );
    assert_eq!(
        row_identity_violations(rows.iter().copied()),
        Vec::<String>::new()
    );
    assert!(
        rows.iter().all(|row| row.id != "child-1"),
        "the subagent is not a top-level row",
    );
    let parent = rows
        .iter()
        .find(|row| row.id == "sess-root")
        .expect("parent row present");
    assert_eq!(parent.sub_agents().len(), 1);
    assert_eq!(parent.sub_agents()[0].id, "child-1");
}

#[test]
fn live_launched_child_promotes_when_its_parent_has_no_row() {
    let mut child = agent("codex", "child-1", AgentStatus::Running, 1_000)
        .worktree("/repo/child")
        .in_pane("%2");
    child.parent_agent_id = Some("parent-gone".into());
    child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child.launch_depth = Some(1);

    let snapshot =
        room(vec![child]).with_live_panes(vec![pane("%2", "codex", "/repo/child")], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "child-1");
    assert!(rows[0].is_agent());
    assert_eq!(
        rows[0].pane.as_ref().map(|pane| pane.pane_id.raw()),
        Some("%2")
    );
    assert_eq!(
        snapshot
            .agent_panes
            .iter()
            .find_map(|pane| pane.agent_id.as_deref()),
        Some("child-1"),
        "promotion preserves pane addressing"
    );
}

#[test]
fn promoted_child_listed_under_its_parent_owns_its_pane() {
    let mut child = agent("claude", "child", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%3");
    child.parent_agent_id = Some("root-gone".into());
    child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child.launch_depth = Some(1);
    let mut grandchild = agent("claude", "grandchild", AgentStatus::Running, 2_000)
        .worktree("/repo/main")
        .in_pane("%2");
    grandchild.parent_agent_id = Some("child".into());
    grandchild.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    grandchild.launch_depth = Some(2);

    let mut snapshot = room(vec![child, grandchild]).with_live_panes(
        vec![
            pane("%2", "claude", "/repo/main"),
            pane("%3", "claude", "/repo/main"),
        ],
        None,
    );
    // Row order is not part of the helper's contract: put the listing card first.
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        .reverse();

    let grandchild_pane = PaneId::from_parts(MuxName::Tmux, "%2");
    let rows = rows(&snapshot);
    assert_eq!(rows[0].id, "child");
    assert_eq!(
        rows[0].sub_agents()[0].pane.as_ref(),
        Some(&grandchild_pane)
    );
    assert_eq!(
        snapshot
            .row_owning_pane(&grandchild_pane)
            .map(|row| row.id.as_str()),
        Some("grandchild")
    );
}

#[test]
fn nested_children_carry_only_frame_bound_launched_panes() {
    for (launched, live) in [(true, true), (true, false), (false, true)] {
        let parent = agent("claude", "parent", AgentStatus::Running, 1_000)
            .worktree("/repo/main")
            .in_pane("%1");
        let mut child = child_state("parent", "child", AgentStatus::Running, 5)
            .worktree("/repo/main")
            .in_pane("%2");
        if launched {
            child.launch_depth = Some(1);
        }
        let mut panes = vec![pane("%1", "claude", "/repo/main")];
        if live {
            panes.push(pane("%2", "claude", "/repo/main"));
        }
        let snapshot = room(vec![parent, child]).with_live_panes(panes, None);
        let parent = rows(&snapshot)
            .into_iter()
            .find(|row| row.id == "parent")
            .unwrap();
        assert_eq!(
            parent.sub_agents()[0].pane,
            (launched && live).then(|| PaneId::from_parts(MuxName::Tmux, "%2")),
            "launched={launched}, live={live}",
        );
    }
}

#[test]
fn closing_a_nested_child_pane_clears_its_binding() {
    let parent = agent("claude", "parent", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1");
    let mut child = child_state("parent", "child", AgentStatus::Running, 5)
        .worktree("/repo/main")
        .in_pane("%2");
    child.launch_depth = Some(1);
    let mut snapshot = room(vec![parent, child]).with_live_panes(
        vec![
            pane("%1", "claude", "/repo/main"),
            pane("%2", "claude", "/repo/main"),
        ],
        None,
    );
    let child_pane = PaneId::from_parts(MuxName::Tmux, "%2");
    // Isolate the close consumer from projection.
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .sub_agents[0]
        .pane = Some(child_pane.clone());
    assert!(snapshot.remove_pane_rows(&child_pane));
    assert_eq!(rows(&snapshot)[0].sub_agents()[0].pane, None);
}

#[test]
fn closing_a_delegated_wait_pane_clears_its_binding_and_keeps_the_wait() {
    let child_pane = PaneId::from_parts(MuxName::Tmux, "%2");
    for clear_child_pane_first in [false, true] {
        let parent = agent("claude", "parent", AgentStatus::Running, 1_000)
            .worktree("/repo/main")
            .in_pane("%1");
        let mut child = child_state("parent", "child", AgentStatus::Waiting, 5)
            .worktree("/repo/main")
            .in_pane("%2");
        child.launch_depth = Some(1);
        let mut snapshot = room(vec![parent, child]).with_live_panes(
            vec![
                pane("%1", "claude", "/repo/main"),
                pane("%2", "claude", "/repo/main"),
            ],
            None,
        );
        assert_eq!(
            rows(&snapshot)[0]
                .delegated_wait()
                .and_then(|wait| wait.pane.as_ref()),
            Some(&child_pane),
            "clear_child_pane_first={clear_child_pane_first}"
        );
        if clear_child_pane_first {
            std::sync::Arc::make_mut(
                &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
            )[0]
            .as_agent_mut()
            .unwrap()
            .sub_agents[0]
                .pane = None;
        }
        let removed = snapshot.remove_pane_rows(&child_pane);
        let wait = rows(&snapshot)[0]
            .delegated_wait()
            .expect("delegated wait survives pane close");
        assert_eq!(
            (removed, wait.pane.as_ref()),
            (true, None),
            "clear_child_pane_first={clear_child_pane_first}"
        );
    }
}

#[test]
fn closing_an_unrelated_pane_preserves_shared_cards() {
    let mut snapshot =
        room_with_agent_panes(vec![agent("claude", "parent", AgentStatus::Running, 0)]);
    let before = snapshot.clone();
    assert!(!snapshot.remove_pane_rows(&PaneId::from_parts(MuxName::Tmux, "%absent")));
    assert!(snapshot.rows().next().is_some());
    for (row, prior) in snapshot.rows().zip(before.rows()) {
        let (
            crate::store::snapshot::RowCard::Agent(card),
            crate::store::snapshot::RowCard::Agent(prior),
        ) = (&row.card, &prior.card)
        else {
            panic!("agent cards")
        };
        assert!(std::sync::Arc::ptr_eq(card, prior));
    }
}

#[test]
fn seat_relaunched_from_its_leftover_shell_shows_before_the_first_turn() {
    // The wrapper typed into the seat's shell is a child of the pane root, and
    // its Bound event predates the provider CLI below it. The owner's recorded
    // parent chain proves the tenancy the clocks cannot. The failed first
    // launch still owns the root pid, and loses to the later relaunch.
    let seat = |id: &str, status, pid: u32, active_ago: i64| {
        let mut seat = agent("codex", id, status, 1)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(active_ago);
        seat.launch_id = Some(seat.agent_id.clone());
        seat.role = Some("coder".to_owned());
        seat.team = Some("recon".to_owned());
        seat.registered_at = Some(ago(active_ago + 2));
        seat.pane.as_mut().expect("stamped pane").pane_pid = Some(pid);
        seat.runtime_owner = Some(crate::pane::RuntimeOwner {
            ancestors: [84, 1_000]
                .into_iter()
                .filter(|parent| *parent != pid)
                .collect(),
            ..crate::pane::RuntimeOwner::new(crate::pane::RuntimeOwnerKind::Agent, id, pid, None)
        });
        seat
    };
    let failed = seat("launch_failed", AgentStatus::Failed, 84, 60);
    let relaunched = seat("launch_relaunched", AgentStatus::Idle, 85, 10);
    let live = PaneRef {
        pane_pid: Some(84),
        pane_process_start: Some(ago(5)),
        hosted_agent_kind: Some(crate::ids::AgentKind::new_unchecked("codex")),
        hosted_agent_process_start: Some(ago(5)),
        ..pane("%1", "zsh", "/repo/main")
    };

    let snapshot = room(vec![failed, relaunched]).with_live_panes(vec![live], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "launch_relaunched");
    let card = rows[0].as_agent().expect("agent card");
    assert_eq!(card.handle.as_deref(), Some("coder"));
    assert_eq!(card.team.as_deref(), Some("recon"));
    assert_eq!(
        snapshot
            .agent_panes
            .iter()
            .filter_map(|pane| pane.agent_id.as_deref())
            .collect::<Vec<_>>(),
        ["launch_relaunched"]
    );
}
