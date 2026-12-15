use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;

use super::*;
use crate::address::{ChannelOrigin, resolve_many};
use crate::agents::{AgentContext, AgentStatus};
use crate::ids::{AgentKind, Lane, LaneHome, MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::store::snapshot::PaneAgent;

fn now() -> Timestamp {
    Timestamp::from_second(1_000_000).unwrap()
}

fn ago(secs: u64) -> Timestamp {
    now() - Duration::from_secs(secs)
}

fn reader() -> AddressContext {
    AddressContext {
        channel: None,
        origin: ChannelOrigin::Stamped,
    }
}

fn agent(id: &str, pane: &str) -> AgentState {
    let mut agent = crate::sidebar::test_support::root_agent("codex", id, None);
    agent.name = Some(id.to_owned());
    agent.kind_ordinal = None;
    agent.status = AgentStatus::Idle;
    agent.last_activity = ago(60);
    agent.pane = Some(PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, pane)));
    agent.worktree_path = Some("/repo/feat".to_owned());
    agent.worktree_branch = Some("feat".to_owned());
    crate::testkit::set_own_lane(&mut agent);
    agent
}

fn child(id: &str, parent: &str, pane: &str) -> AgentState {
    let mut child = agent(id, pane);
    child.parent_agent_id = Some(parent.into());
    child.parent_agent_kind = Some(AgentKind::new_unchecked("codex"));
    child.launch_depth = Some(1);
    child
}

fn bound(agent: &AgentState) -> PaneAgent {
    PaneAgent {
        checkout: agent.lane_checkout().map(ToOwned::to_owned),
        root_lane: agent.in_trunk(),
        lane: agent.lane.clone(),
        kind: agent.kind.clone(),
        kind_ordinal: agent.kind_ordinal,
        name: agent.name.clone(),
        name_explicit: agent.name_explicit,
        profile: agent.profile.clone(),
        role: agent.role.clone(),
        channel: agent.channel.clone(),
        agent_id: Some(agent.agent_id.clone()),
        pane_id: agent.pane.as_ref().unwrap().pane_id.clone(),
        pane_pid: None,
        worktree_path: agent.worktree_path.clone(),
        worktree_branch: agent.worktree_branch.clone(),
    }
}

fn snapshot(agents: Vec<AgentState>, live: &[&str]) -> SidebarSnapshot {
    let mut snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(Path::new("/repo")),
        agents,
        now(),
    );
    snapshot.agent_panes = snapshot
        .agents
        .iter()
        .filter(|agent| live.contains(&agent.agent_id.as_str()))
        .map(bound)
        .collect::<Vec<_>>()
        .into();
    snapshot
}

fn seven_days() -> Duration {
    Duration::from_secs(7 * 24 * 3600)
}

#[test]
fn reopen_argv_shapes_match_resume_command_contract() {
    assert_eq!(
        Reopen::Session {
            reference: "@sess-1".to_owned(),
        }
        .argv(),
        vec!["agents", "resume", "@sess-1"]
    );
    assert_eq!(
        Reopen::TeamSeat {
            team: "forge".to_owned(),
            role: "reviewer".to_owned(),
            worktree: "palette-seams".to_owned(),
        }
        .argv(),
        vec![
            "agents",
            "forge.reviewer",
            "--continue",
            "-w",
            "palette-seams"
        ]
    );
    assert_eq!(
        Reopen::for_row("@sess-1", None, None),
        Reopen::Session {
            reference: "@sess-1".to_owned(),
        }
    );
    assert_eq!(
        Reopen::for_row("@sess-1", None, Some("palette-seams")),
        Reopen::Session {
            reference: "@sess-1".to_owned(),
        }
    );
    assert_eq!(
        Reopen::for_row("@sess-1", Some(("forge", "reviewer")), None),
        Reopen::Session {
            reference: "@sess-1".to_owned(),
        }
    );
    assert_eq!(
        Reopen::for_row(
            "@sess-1",
            Some(("forge", "reviewer")),
            Some("palette-seams")
        ),
        Reopen::TeamSeat {
            team: "forge".to_owned(),
            role: "reviewer".to_owned(),
            worktree: "palette-seams".to_owned(),
        }
    );
}

#[test]
fn filter_membership_excludes_live_replaced_native_and_non_resumable() {
    let live_root = agent("live-root", "%1");
    let mut unended_carried = agent("carried-paneless", "%2");
    unended_carried.pane = None;

    let mut closed_solo = agent("solo-sess-42", "%3");
    closed_solo.name = Some("round-brook".to_owned());
    closed_solo.profile = Some("~repo-dev".to_owned());
    closed_solo.description = Some("first line\nsecond line".to_owned());
    closed_solo.model = Some("gpt-5.3".to_owned());
    closed_solo.effort = Some("low".to_owned());
    let mut context = AgentContext::new("codex", ago(30));
    context.model_id = Some("gpt-5.5".to_owned());
    context.effort = Some("high".to_owned());
    closed_solo.context = Some(context);
    closed_solo.ended_at = Some(ago(120));

    let mut replaced = agent("replaced-sess", "%4");
    replaced.ended_at = Some(ago(90));
    replaced.replaced = true;

    let mut native_child = agent("native-kid", "%5");
    native_child.parent_agent_id = Some("live-root".into());
    native_child.parent_agent_kind = Some(AgentKind::new_unchecked("codex"));
    native_child.launch_depth = None;
    native_child.ended_at = Some(ago(80));

    let mut provisional = agent("launch_provisional", "%6");
    provisional.ended_at = Some(ago(70));

    let mut no_worktree = agent("no-worktree", "%7");
    no_worktree.worktree_path = None;
    no_worktree.ended_at = Some(ago(60));

    let mut empty_worktree = agent("empty-worktree", "%8");
    empty_worktree.worktree_path = Some(String::new());
    empty_worktree.ended_at = Some(ago(55));

    let mut unknown_provider = agent("unknown-prov", "%9");
    unknown_provider.kind = AgentKind::new_unchecked("no-such-provider");
    unknown_provider.ended_at = Some(ago(50));

    let mut closed_parent = agent("old-parent", "%10");
    closed_parent.name = Some("parent-oak".to_owned());
    closed_parent.ended_at = Some(ago(300));

    let mut closed_child = child("old-kid", "old-parent", "%11");
    closed_child.name = Some("explore-1".to_owned());
    closed_child.subagent_description = Some("map sidebar consumers".to_owned());
    closed_child.ended_at = Some(ago(200));

    let live = snapshot(
        vec![live_root.clone(), unended_carried.clone()],
        &["live-root"],
    );
    let audit = snapshot(
        vec![
            live_root,
            unended_carried,
            closed_solo,
            replaced,
            native_child,
            provisional,
            no_worktree,
            empty_worktree,
            unknown_provider,
            closed_parent,
            closed_child,
        ],
        &[],
    );

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |path| (path == Path::new("/repo/feat")).then(|| "feat".to_owned()),
        |_| true,
    );

    let ids: Vec<&str> = rows.iter().map(|row| row.session.as_str()).collect();
    assert_eq!(ids, vec!["solo-sess-42", "old-kid", "old-parent"]);

    let solo = &rows[0];
    assert_eq!(solo.kind.as_str(), "codex");
    assert_eq!(solo.handle, "@repo-dev");
    assert_eq!(solo.profile.as_deref(), Some("repo-dev"));
    assert_eq!(solo.description.as_deref(), Some("first line second line"));
    assert_eq!(solo.worktree.as_deref(), Some("feat"));
    assert_eq!(solo.worktree_path.as_deref(), Some("/repo/feat"));
    assert_eq!(solo.branch.as_deref(), Some("feat"));
    assert_eq!(solo.team, None);
    assert_eq!(solo.role, None);
    assert_eq!(solo.parent, None);
    assert_eq!(solo.closed, ClosedClock::Ended(ago(120)));
    assert_eq!(solo.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(solo.effort.as_deref(), Some("high"));
    assert_eq!(
        solo.reopen,
        Reopen::Session {
            reference: "@solo-sess-42".to_owned(),
        }
    );
    assert_eq!(
        solo.reopen.argv(),
        vec!["agents", "resume", "@solo-sess-42"]
    );
    assert_eq!(solo.blocked, None);

    let kid = &rows[1];
    assert_eq!(kid.parent.as_deref(), Some("@parent-oak"));
    assert_eq!(kid.description.as_deref(), Some("map sidebar consumers"));
    assert_eq!(
        kid.reopen,
        Reopen::Session {
            reference: "@old-kid".to_owned(),
        }
    );
    assert_eq!(kid.reopen.argv(), vec!["agents", "resume", "@old-kid"]);
    assert_eq!(kid.blocked, Some(ClosedBlock::ParentEnded));
}

#[test]
fn filter_blocks_closed_children_whose_parent_is_ended_gone_or_paneless() {
    let mut live_parent = agent("live-parent", "%1");
    live_parent.name = Some("live-oak".to_owned());

    let mut paneless_parent = agent("paneless-parent", "%2");
    paneless_parent.name = Some("quiet-elm".to_owned());
    paneless_parent.pane = None;

    let mut ended_parent = agent("ended-parent", "%3");
    ended_parent.name = Some("old-ash".to_owned());
    ended_parent.ended_at = Some(ago(300));

    let mut ok_kid = child("ok-kid", "live-parent", "%10");
    ok_kid.ended_at = Some(ago(100));

    let mut paneless_parent_kid = child("paneless-parent-kid", "paneless-parent", "%11");
    paneless_parent_kid.ended_at = Some(ago(120));

    let mut ended_parent_kid = child("ended-parent-kid", "ended-parent", "%12");
    ended_parent_kid.ended_at = Some(ago(140));

    let mut orphan_kid = child("orphan-kid", "missing-parent", "%13");
    orphan_kid.ended_at = Some(ago(160));

    let live = snapshot(
        vec![live_parent.clone(), paneless_parent.clone()],
        &["live-parent"],
    );
    let audit = snapshot(
        vec![
            live_parent,
            paneless_parent,
            ended_parent,
            ok_kid,
            paneless_parent_kid,
            ended_parent_kid,
            orphan_kid,
        ],
        &[],
    );

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| Some("feat".to_owned()),
        |_| true,
    );

    let by_id = |id: &str| {
        rows.iter()
            .find(|row| row.session.as_str() == id)
            .unwrap_or_else(|| panic!("missing {id}"))
    };
    assert_eq!(by_id("ok-kid").blocked, None);
    assert_eq!(
        by_id("paneless-parent-kid").blocked,
        Some(ClosedBlock::ParentNoLivePane)
    );
    assert_eq!(
        by_id("ended-parent-kid").blocked,
        Some(ClosedBlock::ParentEnded)
    );
    assert_eq!(by_id("orphan-kid").blocked, Some(ClosedBlock::ParentGone));
}

#[test]
fn filter_includes_paneless_launched_children_from_live_and_deduplicates_audit() {
    let mut live_parent = agent("root-sess", "%1");
    live_parent.name = Some("level-kernel".to_owned());

    let live_kid = child("live-kid", "root-sess", "%2");

    let mut both_kid = child("both-kid", "root-sess", "%3");
    both_kid.name = Some("explore-1".to_owned());
    both_kid.team = Some("forge".to_owned());
    both_kid.role = Some("scout".to_owned());
    both_kid.ended_at = Some(ago(100));

    let mut ended_live_only_kid = child("ended-live-only-kid", "root-sess", "%4");
    ended_live_only_kid.name = Some("explore-2".to_owned());
    ended_live_only_kid.ended_at = Some(ago(200));

    let mut running_paneless_kid = child("running-paneless-kid", "root-sess", "%5");
    running_paneless_kid.name = Some("explore-running".to_owned());
    running_paneless_kid.pane = None;
    running_paneless_kid.last_activity = ago(30);

    let live = snapshot(
        vec![
            live_parent.clone(),
            live_kid.clone(),
            both_kid.clone(),
            ended_live_only_kid,
            running_paneless_kid,
        ],
        &["root-sess", "live-kid"],
    );
    let audit = snapshot(vec![live_parent, live_kid, both_kid], &[]);

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| Some("feat".to_owned()),
        |_| true,
    );

    let ids: Vec<&str> = rows.iter().map(|row| row.session.as_str()).collect();
    assert_eq!(ids, vec!["both-kid", "ended-live-only-kid"]);
    assert_eq!(rows[0].parent.as_deref(), Some("@level-kernel"));
    assert_eq!(rows[0].closed, ClosedClock::Ended(ago(100)));
    assert_eq!(
        rows[0].reopen,
        Reopen::Session {
            reference: "@both-kid".to_owned(),
        }
    );
    assert_eq!(rows[0].reopen.argv(), vec!["agents", "resume", "@both-kid"]);
    assert_eq!(rows[1].parent.as_deref(), Some("@level-kernel"));
    assert_eq!(rows[1].closed, ClosedClock::Ended(ago(200)));
    assert_eq!(
        rows[1].reopen,
        Reopen::Session {
            reference: "@ended-live-only-kid".to_owned(),
        }
    );
    assert_eq!(
        rows[1].reopen.argv(),
        vec!["agents", "resume", "@ended-live-only-kid"]
    );
}

#[test]
fn filter_clock_choice_window_edge_and_newest_first_order() {
    let window = Duration::from_secs(600);

    let mut ended_inside = agent("ended-inside", "%1");
    ended_inside.last_activity = ago(10_000);
    ended_inside.ended_at = Some(ago(100));

    let mut ended_outside = agent("ended-outside", "%2");
    ended_outside.last_activity = ago(10);
    ended_outside.ended_at = Some(ago(601));

    let mut exact_edge = agent("exact-edge", "%3");
    exact_edge.ended_at = Some(ago(600));

    let mut activity_fallback = agent("activity-fallback", "%4");
    activity_fallback.ended_at = None;
    activity_fallback.last_activity = ago(300);

    let mut activity_outside = agent("activity-outside", "%5");
    activity_outside.ended_at = None;
    activity_outside.last_activity = ago(601);

    let mut tie_b = agent("tie-b", "%6");
    tie_b.ended_at = Some(ago(100));

    let mut tie_a = agent("tie-a", "%7");
    tie_a.ended_at = Some(ago(100));

    let live = snapshot(vec![], &[]);
    let audit = snapshot(
        vec![
            exact_edge,
            activity_fallback,
            ended_outside,
            activity_outside,
            tie_b,
            ended_inside,
            tie_a,
        ],
        &[],
    );

    let rows = filter(&audit, &live, &reader(), now(), window, |_| None, |_| true);

    let summary: Vec<(&str, ClosedClock)> = rows
        .iter()
        .map(|row| (row.session.as_str(), row.closed))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("ended-inside", ClosedClock::Ended(ago(100))),
            ("tie-a", ClosedClock::Ended(ago(100))),
            ("tie-b", ClosedClock::Ended(ago(100))),
            ("activity-fallback", ClosedClock::Activity(ago(300))),
            ("exact-edge", ClosedClock::Ended(ago(600))),
        ]
    );
}

#[test]
fn filter_drops_live_again_team_seats_and_reopens_every_seat_by_session() {
    let mut live_seat = agent("live-reviewer", "%1");
    live_seat.team = Some("forge".to_owned());
    live_seat.role = Some("reviewer".to_owned());
    live_seat.worktree_path = Some("/repo/wt/.".to_owned());
    crate::testkit::set_own_lane(&mut live_seat);

    let mut closed_same_seat = agent("closed-same", "%2");
    closed_same_seat.team = Some("forge".to_owned());
    closed_same_seat.role = Some("reviewer".to_owned());
    closed_same_seat.worktree_path = Some("/repo/wt".to_owned());
    closed_same_seat.ended_at = Some(ago(100));
    crate::testkit::set_own_lane(&mut closed_same_seat);

    let mut closed_other_role = agent("closed-coder", "%3");
    closed_other_role.team = Some("forge".to_owned());
    closed_other_role.role = Some("coder".to_owned());
    closed_other_role.worktree_path = Some("/repo/wt".to_owned());
    closed_other_role.ended_at = Some(ago(110));
    crate::testkit::set_own_lane(&mut closed_other_role);

    let mut closed_named_lane_wt = agent("closed-review-coder", "%6");
    closed_named_lane_wt.team = Some("forge".to_owned());
    closed_named_lane_wt.role = Some("coder".to_owned());
    closed_named_lane_wt.worktree_path = Some("/repo/wt".to_owned());
    closed_named_lane_wt.lane =
        Some(Lane::own(LaneHome::Worktree, "/repo/wt").adopt(Some("review")));
    closed_named_lane_wt.ended_at = Some(ago(115));

    let mut closed_other_team = agent("closed-other-team", "%4");
    closed_other_team.team = Some("audit".to_owned());
    closed_other_team.role = Some("reviewer".to_owned());
    closed_other_team.worktree_path = Some("/repo/wt".to_owned());
    closed_other_team.ended_at = Some(ago(120));
    crate::testkit::set_own_lane(&mut closed_other_team);

    let mut closed_other_lane = agent("closed-room-seat", "%5");
    closed_other_lane.team = Some("forge".to_owned());
    closed_other_lane.role = Some("reviewer".to_owned());
    closed_other_lane.worktree_path = Some("/repo".to_owned());
    closed_other_lane.ended_at = Some(ago(130));
    crate::testkit::set_own_lane(&mut closed_other_lane);

    let live = snapshot(vec![live_seat.clone()], &["live-reviewer"]);
    let audit = snapshot(
        vec![
            live_seat,
            closed_same_seat,
            closed_other_role,
            closed_named_lane_wt,
            closed_other_team,
            closed_other_lane,
        ],
        &[],
    );

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |path| (path == Path::new("/repo/wt")).then(|| "wt".to_owned()),
        |_| true,
    );

    let ids: Vec<&str> = rows.iter().map(|row| row.session.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "closed-coder",
            "closed-review-coder",
            "closed-other-team",
            "closed-room-seat",
        ]
    );
    assert_eq!(rows[0].worktree.as_deref(), Some("wt"));
    assert_eq!(
        rows[0].reopen,
        Reopen::Session {
            reference: "@closed-coder".to_owned(),
        }
    );
    assert_eq!(
        rows[0].reopen.argv(),
        vec!["agents", "resume", "@closed-coder"]
    );
    assert_eq!(rows[1].worktree.as_deref(), Some("wt"));
    assert_eq!(
        rows[1].reopen,
        Reopen::Session {
            reference: "@closed-review-coder".to_owned(),
        }
    );
    assert_eq!(
        rows[1].reopen.argv(),
        vec!["agents", "resume", "@closed-review-coder"]
    );
    assert_eq!(
        rows[3].reopen,
        Reopen::Session {
            reference: "@closed-room-seat".to_owned(),
        }
    );
    assert_eq!(
        rows[3].reopen.argv(),
        vec!["agents", "resume", "@closed-room-seat"]
    );
    assert_eq!(rows[3].worktree, None);
}

#[test]
fn filter_drops_live_again_team_seats_by_team_instance() {
    let mut live_alpha = agent("live-alpha", "%1");
    live_alpha.team = Some("forge".to_owned());
    live_alpha.role = Some("coder".to_owned());
    live_alpha.worktree_path = Some("/repo/wt".to_owned());
    live_alpha.lane = Some(Lane::own(LaneHome::Worktree, "/repo/wt").adopt(Some("alpha")));

    let mut closed_beta = agent("closed-beta", "%2");
    closed_beta.team = Some("forge".to_owned());
    closed_beta.role = Some("coder".to_owned());
    closed_beta.worktree_path = Some("/repo/wt".to_owned());
    closed_beta.lane = Some(Lane::own(LaneHome::Worktree, "/repo/wt").adopt(Some("beta")));
    closed_beta.ended_at = Some(ago(100));

    let mut live_shared = agent("live-shared", "%3");
    live_shared.team = Some("forge".to_owned());
    live_shared.role = Some("reviewer".to_owned());
    live_shared.worktree_path = Some("/repo/wt-a".to_owned());
    live_shared.lane = Some(Lane::own(LaneHome::Worktree, "/repo/wt-a").adopt(Some("shared")));

    let mut closed_shared_other_path = agent("closed-shared-other-path", "%4");
    closed_shared_other_path.team = Some("forge".to_owned());
    closed_shared_other_path.role = Some("reviewer".to_owned());
    closed_shared_other_path.worktree_path = Some("/repo/wt-b".to_owned());
    closed_shared_other_path.lane =
        Some(Lane::own(LaneHome::Worktree, "/repo/wt-b").adopt(Some("shared")));
    closed_shared_other_path.ended_at = Some(ago(110));

    let live = snapshot(
        vec![live_alpha.clone(), live_shared.clone()],
        &["live-alpha", "live-shared"],
    );
    let audit = snapshot(
        vec![
            live_alpha,
            closed_beta,
            live_shared,
            closed_shared_other_path,
        ],
        &[],
    );

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| None,
        |_| true,
    );
    let ids: Vec<&str> = rows.iter().map(|row| row.session.as_str()).collect();
    assert_eq!(ids, vec!["closed-beta"]);
}

#[test]
fn filter_keeps_distinct_providers_sharing_session_id() {
    let mut claude = agent("shared-sess", "%1");
    claude.kind = AgentKind::new_unchecked("claude");
    claude.ended_at = Some(ago(100));

    let mut codex = agent("shared-sess", "%2");
    codex.kind = AgentKind::new_unchecked("codex");
    codex.ended_at = Some(ago(200));

    let live = snapshot(vec![], &[]);
    let audit = snapshot(vec![claude, codex], &[]);

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| None,
        |_| true,
    );
    let keys: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.kind.as_str(), row.session.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![("claude", "shared-sess"), ("codex", "shared-sess")]
    );
}

#[test]
fn filter_marks_worktree_gone_when_saved_directory_is_missing() {
    let mut present = agent("present-sess", "%1");
    present.worktree_path = Some("/repo/present".to_owned());
    present.ended_at = Some(ago(100));

    let mut checkout_backed = agent("empty-dir-sess", "%3");
    checkout_backed.checkout = Some("/repo/present".to_owned());
    checkout_backed.worktree_path = Some("/tmp/empty-dir-gone".to_owned());
    checkout_backed.ended_at = Some(ago(150));

    let mut gone = agent("gone-sess", "%2");
    gone.worktree_path = Some("/repo/gone".to_owned());
    gone.ended_at = Some(ago(200));

    let live = snapshot(vec![], &[]);
    let audit = snapshot(vec![present, checkout_backed, gone], &[]);

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| None,
        |path| path == Path::new("/repo/present"),
    );

    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].session.as_str(), "present-sess");
    assert_eq!(rows[0].blocked, None);
    assert_eq!(rows[1].session.as_str(), "empty-dir-sess");
    assert_eq!(rows[1].blocked, None);
    assert_eq!(rows[2].session.as_str(), "gone-sess");
    assert_eq!(rows[2].blocked, Some(ClosedBlock::WorktreeGone));
    assert_eq!(
        rows[2].reopen,
        Reopen::Session {
            reference: "@gone-sess".to_owned(),
        }
    );
    assert_eq!(
        rows[2].reopen.argv(),
        vec!["agents", "resume", "@gone-sess"]
    );
}

#[test]
fn filter_handle_resolves_through_audit_when_live_agent_shares_name() {
    let mut live_otter = agent("otter-live", "%1");
    live_otter.name = Some("otter".to_owned());

    let mut closed_otter = agent("otter-old", "%2");
    closed_otter.name = Some("otter".to_owned());
    closed_otter.ended_at = Some(ago(100));

    let live = snapshot(vec![live_otter.clone()], &["otter-live"]);
    let audit = snapshot(vec![live_otter, closed_otter], &[]);

    let rows = filter(
        &audit,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| None,
        |_| true,
    );

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].handle, "@otter-old");
    assert!(resolve_many(&live, &rows[0].handle, None, &reader()).is_err());
    let resolved = resolve_many(&audit, &rows[0].handle, None, &reader()).unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].agent_id.as_str(), "otter-old");
}

#[test]
fn closed_roster_reads_audit_projection_and_formats_errors_on_one_line() {
    let temp = tempfile::tempdir().unwrap();
    let project_root = temp.path().join("repo");
    let present_dir = temp.path().join("present-wt");
    let gone_dir = temp.path().join("gone-wt");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&present_dir).unwrap();

    let state_root = temp.path().join("state");
    let runtime_root = temp.path().join("runtime");
    let workspace_id = WorkspaceId::from_project_root(&project_root);
    let state = StatePaths::under(workspace_id.clone(), &state_root).unwrap();
    let runtime = RuntimePaths::under(workspace_id.clone(), &runtime_root).unwrap();
    state.ensure_dirs().unwrap();
    runtime.ensure_dirs().unwrap();

    let append = |secs_ago: u64, obs: &crate::agents::AgentLifecycleObservation| {
        let mut event = crate::EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "room",
            "codex",
            "rimz.agent-lifecycle",
            obs,
        );
        event.timestamp = ago(secs_ago);
        crate::store::event_log::append(&state.events_log, &event).unwrap();
    };

    let mut started = crate::agents::AgentLifecycleObservation::new(
        Some("closed-real-1".into()),
        crate::agents::LifecycleSignal::Registered,
    );
    started.agent_name = Some("quiet-cedar".to_owned());
    started.worktree_path = Some(present_dir.to_string_lossy().into_owned());
    started.worktree_branch = Some("main".to_owned());
    started.description = Some("check audit read".to_owned());
    append(300, &started);

    let mut ended = crate::agents::AgentLifecycleObservation::new(
        Some("closed-real-1".into()),
        crate::agents::LifecycleSignal::Ended,
    );
    ended.end_reason = Some(crate::agents::SessionEndReason::UserExit);
    append(120, &ended);

    let mut started_gone = crate::agents::AgentLifecycleObservation::new(
        Some("closed-real-2".into()),
        crate::agents::LifecycleSignal::Registered,
    );
    started_gone.agent_name = Some("bold-sprout".to_owned());
    started_gone.worktree_path = Some(gone_dir.to_string_lossy().into_owned());
    started_gone.worktree_branch = Some("gone".to_owned());
    append(400, &started_gone);

    let ended_gone = crate::agents::AgentLifecycleObservation::new(
        Some("closed-real-2".into()),
        crate::agents::LifecycleSignal::Ended,
    );
    append(240, &ended_gone);

    let live = snapshot(vec![], &[]);
    let (rows, audit_agents) = closed_roster(
        &state,
        &runtime,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| None,
    )
    .unwrap();
    assert_eq!(audit_agents.len(), 2);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].session.as_str(), "closed-real-1");
    assert_eq!(rows[0].blocked, None);
    assert_eq!(
        rows[0].end_reason,
        Some(crate::agents::SessionEndReason::UserExit)
    );
    assert_eq!(rows[0].description.as_deref(), Some("check audit read"));
    assert_eq!(rows[1].session.as_str(), "closed-real-2");
    assert_eq!(rows[1].end_reason, None);
    assert_eq!(rows[1].blocked, Some(ClosedBlock::WorktreeGone));

    let broken_state = StatePaths::under(
        WorkspaceId::from_project_root(&temp.path().join("broken")),
        &temp.path().join("broken-state"),
    )
    .unwrap();
    std::fs::create_dir_all(&broken_state.events_log).unwrap();
    let err = closed_roster(
        &broken_state,
        &runtime,
        &live,
        &reader(),
        now(),
        seven_days(),
        |_| None,
    )
    .unwrap_err();
    let line = err.to_string();
    assert!(!line.is_empty());
    assert!(!line.contains('\n'));
    assert!(!line.contains('\r'));
    assert_eq!(
        ClosedRosterError::from_display("first line\nsecond line\r\n  third").to_string(),
        "first line second line third"
    );
}
