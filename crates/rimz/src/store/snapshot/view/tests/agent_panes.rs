//! `SidebarSnapshot::agent_panes` — the uncapped, binding-site source that
//! command resolution (`message --steer`) reads. It lists every live agent pane (bound and
//! lazy), carries the producer-bound pane for a cwd-bound session, survives row
//! capping, and never admits a standalone ask that merely shares the agent-card
//! shape.

use super::*;

#[test]
fn empty_dir_cwd_keeps_checkout_lane_group_and_address() {
    for (checkout, root_lane, lane) in
        [("/repo", true, "root"), ("/repo/feature", false, "feature")]
    {
        let home = if root_lane {
            crate::ids::LaneHome::Trunk
        } else {
            crate::ids::LaneHome::Worktree
        };
        let mut bound = agent("codex", "sess-1", AgentStatus::Running, 1_000).in_pane("term1");
        bound.worktree_path = Some("/rimz/empty/room/searcher".into());
        bound.checkout = Some(checkout.into());
        bound.lane = Some(crate::ids::Lane::own(home, checkout));
        let snapshot = room(vec![bound])
            .with_project_root(Some(PathBuf::from("/repo")))
            .with_live_panes(
                vec![pane("term1", "codex", "/rimz/empty/room/searcher")],
                None,
            );
        assert_eq!(
            snapshot.agents[0].lane_name().map(String::from).as_deref(),
            Some(lane)
        );
        assert_eq!(snapshot.agent_panes[0].root_lane, root_lane);
        let pane = &snapshot.agent_panes[0];
        assert_eq!(pane.lane_name().map(String::from).as_deref(), Some(lane));
        let row = rows(&snapshot)[0];
        assert_eq!(serde_json::to_value(row).unwrap()["checkout"], checkout);
        assert_eq!(
            row.worktree_path.as_deref(),
            Some("/rimz/empty/room/searcher")
        );
        assert!(
            snapshot
                .worktree_groups
                .iter()
                .all(|group| group.key != "external")
        );
        assert!(
            crate::address::resolve_targets(
                &snapshot,
                &format!("@codex#{lane}"),
                None,
                &crate::address::AddressContext {
                    channel: None,
                    origin: crate::address::ChannelOrigin::Stamped
                }
            )
            .is_ok()
        );
    }
}

#[test]
fn a_bound_pane_of_a_lane_less_row_is_never_trunk_whatever_its_cwd() {
    for (cwd, root_lane) in [("/repo", false), ("/repo/feature", false)] {
        let mut bound = agent("codex", "sess-1", AgentStatus::Running, 1_000).in_pane("term1");
        bound.worktree_path = None;
        let snapshot = room(vec![bound])
            .with_project_root(Some(PathBuf::from("/repo")))
            .with_live_panes(vec![pane("term1", "codex", cwd)], None);
        assert_eq!(snapshot.agent_panes.len(), 1);
        assert_eq!(snapshot.agent_panes[0].root_lane, root_lane, "{cwd}");
        let resolved = crate::address::resolve_targets(
            &snapshot,
            "@codex#root",
            None,
            &crate::address::AddressContext {
                channel: None,
                origin: crate::address::ChannelOrigin::Stamped,
            },
        );
        assert_eq!(resolved.is_ok(), root_lane, "{cwd}: {resolved:?}");
    }
}

#[test]
fn cwd_bound_session_lists_its_producer_bound_pane() {
    // A daemon-routed codex carries no stamped pane; the fold binds it to the live
    // pane by cwd, and agent_panes carries that pane so message can reach it — even
    // though the rollup session itself still has no pane of its own.
    let mut snapshot = room(vec![paneless_codex("sess-1", "/repo/main", 1_000)]);
    snapshot.wired_kinds = vec!["codex".to_owned()];
    let mut live = pane("term1", "codex", "/repo/main");
    live.pane_pid = Some(12_345);
    let snapshot = snapshot.with_live_panes(vec![live], None);

    assert_eq!(snapshot.agent_panes.len(), 1);
    let bound = &snapshot.agent_panes[0];
    assert_eq!(bound.kind.as_str(), "codex");
    assert_eq!(
        bound.agent_id.as_ref().map(|id| id.as_str()),
        Some("sess-1")
    );
    assert_eq!(bound.pane_id.raw(), "term1");
    assert_eq!(bound.pane_pid, Some(12_345));
    assert!(
        snapshot.agents[0].pane.is_none(),
        "the rollup session it came from carries no pane of its own"
    );
}

#[test]
fn cwd_bound_session_binds_wrapper_pane_hosting_agent_process() {
    let mut live = pane("term1", "chezmoi cd", "/repo/main");
    live.hosted_agent_kind = Some(crate::ids::AgentKind::new_unchecked("codex"));
    live.hosted_agent_process_start = Some(ago(60));
    let mut snapshot = room(vec![paneless_codex("sess-1", "/repo/main", 1_000)]);
    snapshot.wired_kinds = vec!["codex".to_owned()];
    let snapshot = snapshot.with_live_panes(vec![live], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].is_agent());
    assert_eq!(rows[0].id, "sess-1");
    assert_eq!(snapshot.agent_panes.len(), 1);
    assert_eq!(snapshot.agent_panes[0].pane_id.raw(), "term1");
}

#[test]
fn lazy_pane_lists_without_a_session() {
    // An unprompted wired codex lists as an agent pane: kind and pane, no session.
    let mut snapshot = room(Vec::new());
    snapshot.wired_kinds = vec!["codex".to_owned()];
    let snapshot = snapshot.with_live_panes(vec![pane("term1", "codex", "/repo/main")], None);

    assert_eq!(rows(&snapshot).len(), 1);
    assert_eq!(snapshot.agent_panes.len(), 1);
    assert_eq!(snapshot.agent_panes[0].kind.as_str(), "codex");
    assert_eq!(snapshot.agent_panes[0].agent_id, None);
    assert_eq!(snapshot.agent_panes[0].pane_id.raw(), "term1");
}

#[test]
fn claude_pane_lists_without_a_session() {
    let mut snapshot = room(Vec::new());
    snapshot.wired_kinds = vec!["claude".to_owned()];
    let snapshot = snapshot.with_live_panes(vec![pane("term1", "claude", "/repo/main")], None);

    let rows = rows(&snapshot);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "claude");
    assert_eq!(rows[0].status(), Some(AgentStatus::Idle));
    assert_eq!(snapshot.agent_panes.len(), 1);
    assert_eq!(snapshot.agent_panes[0].kind.as_str(), "claude");
    assert_eq!(snapshot.agent_panes[0].agent_id, None);
    assert_eq!(snapshot.agent_panes[0].pane_id.raw(), "term1");
}

#[test]
fn floating_agent_pane_stays_addressable_without_room_row() {
    let mut floating = pane("term1", "codex", "/repo/main");
    floating.is_floating = true;
    let mut row = paneless_codex("sess-1", "/repo/main", 1_000);
    crate::testkit::set_trunk(&mut row);
    let mut snapshot = room(vec![row]);
    snapshot.wired_kinds = vec!["codex".to_owned()];
    let snapshot = snapshot.with_live_panes(vec![floating], None);

    assert!(rows(&snapshot).is_empty());
    assert_eq!(snapshot.agent_panes.len(), 1);
    assert_eq!(snapshot.agent_panes[0].kind.as_str(), "codex");
    assert_eq!(
        snapshot.agent_panes[0]
            .agent_id
            .as_ref()
            .map(|id| id.as_str()),
        Some("sess-1")
    );
    assert_eq!(snapshot.agent_panes[0].pane_id.raw(), "term1");

    let targets = crate::address::resolve_targets(
        &snapshot,
        "@codex",
        None,
        &crate::address::AddressContext {
            channel: Some("root".parse().unwrap()),
            origin: crate::address::ChannelOrigin::Stamped,
        },
    )
    .unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].pane_id.raw(), "term1");
}

#[test]
fn agent_panes_are_uncapped() {
    // The sidebar snapshot and agent_panes both keep every live agent pane so a
    // command never misses one hidden by the renderer's `+K more` cap.
    let mut snapshot = room(Vec::new());
    snapshot.wired_kinds = vec!["codex".to_owned()];
    let panes: Vec<_> = (0..9)
        .map(|i| pane(&format!("term{i}"), "codex", "/repo/main"))
        .collect();
    let snapshot = snapshot.with_live_panes(panes, None);

    assert_eq!(
        snapshot.agent_panes.len(),
        9,
        "every codex pane lists, uncapped"
    );
    let rendered: usize = snapshot
        .worktree_groups
        .iter()
        .map(|group| group.rows.len())
        .sum();
    assert_eq!(rendered, 9, "snapshot rows stay uncapped: {rendered}");
}

#[test]
fn stamped_lazy_agent_holds_pane_across_non_agent_child_commands() {
    for (label, command, hosted_kind, expect_agent) in [
        ("own foreground still binds", "codex", Some("codex"), true),
        (
            "child foreground still binds",
            "git status",
            Some("codex"),
            true,
        ),
        ("quit shell demotes", "zsh", None, false),
        ("different agent foreground rejects", "claude", None, false),
    ] {
        let codex = agent("codex", "sess-1", AgentStatus::Running, 1_000)
            .worktree("/repo/main")
            .in_pane("term1");
        let mut live = pane("term1", command, "/repo/main");
        if let Some(kind) = hosted_kind {
            live.hosted_agent_kind = Some(crate::ids::AgentKind::new_unchecked(kind));
            live.hosted_agent_process_start = Some(ago(600));
        }
        let snapshot = room(vec![codex]).with_live_panes(vec![live], None);

        let rows = rows(&snapshot);
        assert_eq!(rows.len(), 1, "{label}");
        assert_eq!(rows[0].is_agent(), expect_agent, "{label}");
        if expect_agent {
            assert_eq!(rows[0].id, "sess-1", "{label}");
            assert_eq!(snapshot.agent_panes.len(), 1, "{label}");
            assert_eq!(
                snapshot.agent_panes[0]
                    .agent_id
                    .as_ref()
                    .map(|id| id.as_str()),
                Some("sess-1"),
                "{label}",
            );
        } else {
            assert!(rows[0].is_process(), "{label}");
            assert_eq!(
                rows[0].name,
                command.split_whitespace().next().unwrap(),
                "{label}"
            );
            assert!(
                snapshot.agent_panes.is_empty(),
                "rejected bind must not stay addressable: {label}",
            );
        }
        assert_eq!(rows[0].pane.as_ref().unwrap().pane_id.raw(), "term1");
    }
}

#[test]
fn plain_shell_pane_is_not_an_agent_pane() {
    // Expanded mux listings may admit more visible terminal panes, including
    // floating shells. Only panes running a known agent command enter
    // agent_panes.
    let mut snapshot = room(Vec::new());
    snapshot.wired_kinds = vec!["codex".to_owned()];
    let snapshot = snapshot.with_live_panes(vec![pane("term1", "zsh", "/repo/main")], None);

    assert!(
        snapshot.agent_panes.is_empty(),
        "a plain shell never becomes an addressable @agent"
    );
}

#[test]
fn a_laned_row_reads_its_lanes_name_and_a_lane_less_row_of_that_lane_reads_none() {
    use crate::ids::{Lane, LaneHome};
    let trunk = Lane::own(LaneHome::Trunk, "/repo");
    let cases = [
        (trunk.clone(), Some("root"), true, "root"),
        (trunk.clone(), Some("repo"), true, "root"),
        (
            Lane::own(LaneHome::Worktree, "/repo/.rimz/worktrees/auth"),
            Some("auth"),
            false,
            "auth",
        ),
        (
            trunk.named("design".parse().unwrap()),
            Some("design"),
            false,
            "design",
        ),
    ];
    for (lane, stamp, trunk, name) in cases {
        for laned in [true, false] {
            let mut bound = agent("codex", "sess-1", AgentStatus::Running, 1_000).in_pane("term1");
            bound.worktree_path = Some(lane.path().to_owned());
            if laned {
                bound.lane = Some(lane.clone());
            } else {
                bound.channel = stamp.map(ToOwned::to_owned);
                bound.root_lane = trunk;
            }
            let snapshot = room(vec![bound])
                .with_project_root(Some(PathBuf::from("/repo")))
                .with_live_panes(vec![pane("term1", "codex", lane.path())], None);
            let agent = &snapshot.agents[0];
            let pane = &snapshot.agent_panes[0];
            assert_eq!(
                pane.lane.as_ref(),
                laned.then_some(&lane),
                "{lane:?} laned={laned}"
            );
            assert_eq!(
                rows(&snapshot)[0].lane.as_ref(),
                laned.then_some(&lane),
                "{lane:?} laned={laned}"
            );
            for (reading, in_trunk) in [
                (agent.lane_name(), agent.in_trunk()),
                (pane.lane_name(), pane.in_trunk()),
            ] {
                assert_eq!(
                    reading.as_ref().map(crate::ids::LaneName::as_str),
                    laned.then_some(name),
                    "{lane:?} laned={laned}"
                );
                assert_eq!(in_trunk, laned && trunk, "{lane:?} laned={laned}");
            }
        }
    }
}

#[test]
fn replaced_agent_pane_drops_role_while_live_agent_keeps_role() {
    let mut live_root = agent("claude", "live-root", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%1");
    live_root.role = Some("lead".to_owned());

    let mut replaced_root = agent("claude", "replaced-root", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .in_pane("%2");
    replaced_root.role = Some("old-lead".to_owned());
    replaced_root.replaced = true;

    let mut live_child = child_state("live-root", "live-child", AgentStatus::Running, 5)
        .worktree("/repo/main")
        .in_pane("%3");
    live_child.launch_depth = Some(1);
    live_child.role = Some("reviewer".to_owned());

    let mut replaced_child = child_state("live-root", "replaced-child", AgentStatus::Running, 5)
        .worktree("/repo/main")
        .in_pane("%4");
    replaced_child.launch_depth = Some(1);
    replaced_child.role = Some("old-reviewer".to_owned());
    replaced_child.replaced = true;

    let snapshot = room(vec![live_root, replaced_root, live_child, replaced_child])
        .with_live_panes(
            vec![
                pane("%1", "claude", "/repo/main"),
                pane("%2", "claude", "/repo/main"),
                pane("%3", "claude", "/repo/main"),
                pane("%4", "claude", "/repo/main"),
            ],
            None,
        );

    let mut top_level_ids: Vec<&str> = rows(&snapshot)
        .into_iter()
        .map(|row| row.id.as_str())
        .collect();
    top_level_ids.sort_unstable();
    assert_eq!(top_level_ids, vec!["live-root", "replaced-root"]);

    let mut roles: Vec<(Option<&str>, Option<&str>)> = snapshot
        .agent_panes
        .iter()
        .map(|pane| (pane.agent_id.as_deref(), pane.role.as_deref()))
        .collect();
    roles.sort_unstable();
    assert_eq!(
        roles,
        vec![
            (Some("live-child"), Some("reviewer")),
            (Some("live-root"), Some("lead")),
            (Some("replaced-child"), None),
            (Some("replaced-root"), None),
        ]
    );
}
