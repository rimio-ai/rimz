use std::path::{Path, PathBuf};

use jiff::SignedDuration;

use super::*;
use crate::agents::{AgentStatus, KeptVerdict};
use crate::ids::{AgentKind, FireId, Lane, LaneHome, LaneName, TaskId, WorkspaceId};

fn now() -> Timestamp {
    "2026-11-26T12:00:00Z".parse().unwrap()
}

fn ago(secs: i64) -> Timestamp {
    now() - SignedDuration::from_secs(secs)
}

fn link(id: &str) -> LaunchedBy {
    LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: id.into(),
    }
}

/// A living launching agent `id` with its own launch id `<id>`.
fn launcher(id: &str) -> AgentState {
    AgentState {
        launch_id: Some(id.into()),
        registered_at: Some(ago(10_000)),
        ..crate::sidebar::test_support::root_agent("claude", id, None)
    }
}

/// A live row `id` that `launcher` launched at `registered` seconds ago, its launch id
/// `<id>-launch`.
fn peer(id: &str, launcher: &str, registered: i64) -> AgentState {
    AgentState {
        launch_id: Some(format!("{id}-launch").as_str().into()),
        launched_by: Some(link(launcher)),
        registered_at: Some(ago(registered)),
        profile: Some("coder".to_owned()),
        ..crate::sidebar::test_support::root_agent("claude", id, None)
    }
}

fn ended(agent: AgentState, secs_ago: i64) -> AgentState {
    AgentState {
        ended_at: Some(ago(secs_ago)),
        ..agent
    }
}

fn lane(name: &str) -> Option<Lane> {
    Some(Lane::own(LaneHome::Trunk, "/w").named(LaneName::dashed(name)))
}

fn seat(id: &str, launcher: &str, registered: i64) -> AgentState {
    AgentState {
        team: Some("forge".to_owned()),
        lane: lane("feat"),
        ..peer(id, launcher, registered)
    }
}

fn room_dirs(dir: &Path) -> (PathBuf, RuntimePaths) {
    let root = dir.join("project");
    std::fs::create_dir_all(&root).unwrap();
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&root), dir).unwrap();
    runtime.ensure_dirs().unwrap();
    (root, runtime)
}

/// A linked checkout whose `.git` file leads to a RimZ marker naming `branch`.
fn marked_tree(dir: &Path, name: &str, branch: &str, root: &Path) -> PathBuf {
    let tree = dir.join(name);
    let admin = dir.join("admin").join(name);
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    let marker = crate::worktree::WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 4,
        name: name.to_owned(),
        branch: branch.to_owned(),
        base_branch: None,
        from_pr: None,
        base_ref: "main".to_owned(),
        repo_root: root.to_path_buf(),
        worktree_path: tree.clone(),
        created_at: "2026-11-26T10:00:00Z".parse().unwrap(),
        pr_head: None,
    };
    std::fs::write(
        admin.join("rimz-worktree.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    tree
}

/// One pass over `rows` with no prior publication.
fn pass(rows: &[AgentState], root: &Path, runtime: &RuntimePaths) -> Vec<LaunchedFacts> {
    pass_with_prior(rows, root, runtime, &LaunchedCache::default())
}

fn pass_with_prior(
    rows: &[AgentState],
    root: &Path,
    runtime: &RuntimePaths,
    prior: &LaunchedCache,
) -> Vec<LaunchedFacts> {
    let room = Room {
        rows,
        source: &CiSource::read(runtime),
        root,
    };
    collect(&room, prior)
}

fn write_board(checkout: &Path, stage: &str) {
    let path = crate::harness::scratch::board_path(checkout);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("Stage: {stage}\n")).unwrap();
}

fn names(facts: &[LaunchedFacts]) -> Vec<(String, Option<&str>, Vec<&str>)> {
    facts
        .iter()
        .map(|facts| {
            let starts = match &facts.starts {
                BookingStarts::Team(name) => format!("team {name}"),
                BookingStarts::Profile(name) => name.clone(),
            };
            (
                starts,
                facts.lane.as_deref(),
                facts.launches.iter().map(String::as_str).collect(),
            )
        })
        .collect()
}

/// A solo peer lists once across its molt (two rows on one launch id), a team once for all
/// its seats, each under its launcher in launch order; a `rimz subagents` child and a
/// booked fire's launch never list, whatever link they carry.
#[test]
fn a_peer_lists_once_across_a_molt_and_a_team_once_for_its_seats() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let molted = AgentState {
        launch_id: Some("solo-launch".into()),
        description: Some("the replaced row's text".to_owned()),
        ..ended(peer("solo-old", "lead", 600), 300)
    };
    let successor = AgentState {
        launch_id: Some("solo-launch".into()),
        epoch: 1,
        description: Some("store refactor".to_owned()),
        ..peer("solo-new", "lead", 300)
    };
    let child = AgentState {
        parent_agent_id: Some("lead".into()),
        launch_depth: Some(1),
        ..peer("child", "lead", 500)
    };
    let fired = AgentState {
        loop_fire: Some(FireId::new(&TaskId::new())),
        ..peer("fired", "lead", 500)
    };
    let plain = AgentState {
        launched_by: None,
        ..peer("plain", "lead", 500)
    };
    // In Audit order (by kind, then agent id): the successor sorts before the row it
    // replaced.
    let rows = [
        launcher("lead"),
        launcher("someone"),
        child,
        fired,
        peer("other", "someone", 100),
        plain,
        seat("seat-a", "lead", 450),
        seat("seat-b", "lead", 400),
        successor,
        molted,
    ];
    let facts = pass(&rows, &root, &runtime);
    assert_eq!(
        names(&facts),
        [
            ("coder".to_owned(), None, vec!["solo-launch"]),
            (
                "team forge".to_owned(),
                Some("feat"),
                vec!["seat-a-launch", "seat-b-launch"]
            ),
            ("coder".to_owned(), None, vec!["other-launch"]),
        ]
    );
    assert_eq!(facts[0].launched_by, link("lead"));
    assert_eq!(facts[2].launched_by, link("someone"));
    assert_eq!(facts[0].at, ago(600), "the first registration");
    assert!(!facts[0].closed, "its successor is alive");
    assert_eq!(
        facts[0].description.as_deref(),
        Some("store refactor"),
        "the newest row's text"
    );
    assert_eq!(facts[1].at, ago(450));
    assert_eq!(facts[1].team, Some("forge#feat".parse().unwrap()));
    assert_eq!(facts[0].team, None);
}

/// A peer swapped to another kind reads as its newest row: the Audit rows list the
/// replaced `claude` row before its `codex` holder.
#[test]
fn a_swapped_peer_reads_its_newest_row() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let replaced = AgentState {
        profile: None,
        ..ended(peer("swap", "lead", 600), 300)
    };
    let holder = AgentState {
        kind: AgentKind::new_unchecked("codex"),
        launch_id: Some("swap-launch".into()),
        epoch: 1,
        profile: None,
        ..peer("swap-new", "lead", 300)
    };
    let facts = pass(&[launcher("lead"), replaced, holder], &root, &runtime);
    assert_eq!(
        names(&facts),
        [("codex".to_owned(), None, vec!["swap-launch"])]
    );
}

/// A solo agent's verdict is its newest Audit row's status, else its kept verdict when
/// resting at idle, pre-published while alive (with `closed: false`) so closing a resting
/// entry holds its mark before the next pass; rows without a verdict carry none.
#[test]
fn closed_solo_agent_verdict_reads_status_or_idle_kept_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let mut rows = vec![
        launcher("lead"),
        AgentState {
            status: AgentStatus::Success,
            ..ended(peer("ok", "lead", 700), 60)
        },
        AgentState {
            status: AgentStatus::Failed,
            ..ended(peer("fail", "lead", 650), 60)
        },
        AgentState {
            status: AgentStatus::Idle,
            kept_verdict: Some(KeptVerdict {
                status: AgentStatus::Success,
                finished_at: Some(ago(120)),
            }),
            ..ended(peer("kept-ok", "lead", 600), 60)
        },
        AgentState {
            status: AgentStatus::Idle,
            kept_verdict: Some(KeptVerdict {
                status: AgentStatus::Failed,
                finished_at: Some(ago(120)),
            }),
            ..ended(peer("kept-fail", "lead", 550), 60)
        },
        AgentState {
            status: AgentStatus::Idle,
            kept_verdict: None,
            ..ended(peer("reaped", "lead", 500), 60)
        },
        AgentState {
            status: AgentStatus::Success,
            ..peer("live-ok", "lead", 450)
        },
        // Molted peer: replaced row failed, newest row succeeded.
        AgentState {
            launch_id: Some("molt-launch".into()),
            status: AgentStatus::Failed,
            ..ended(peer("molt-old", "lead", 400), 200)
        },
        AgentState {
            launch_id: Some("molt-launch".into()),
            epoch: 1,
            status: AgentStatus::Success,
            ..ended(peer("molt-new", "lead", 300), 60)
        },
    ];
    rows.reverse();
    let facts = pass(&rows, &root, &runtime);
    let verdicts: Vec<_> = facts
        .iter()
        .map(|entry| (entry.launches[0].as_str(), entry.closed, entry.verdict))
        .collect();
    assert_eq!(
        verdicts,
        [
            ("ok-launch", true, Some(LaunchedVerdict::Success)),
            ("fail-launch", true, Some(LaunchedVerdict::Failed)),
            ("kept-ok-launch", true, Some(LaunchedVerdict::Success)),
            ("kept-fail-launch", true, Some(LaunchedVerdict::Failed)),
            ("reaped-launch", true, None),
            ("live-ok-launch", false, Some(LaunchedVerdict::Success)),
            ("molt-launch", true, Some(LaunchedVerdict::Success)),
        ]
    );
}

/// A team's verdict is `Success` exactly when its board reads `Done`, and `None` for any
/// other stage or an unreadable board, pre-published while alive (`closed: false`) so
/// closing at `Done` never flashes `–`; a `Done` reading is carried if the team's checkout
/// is later removed.
#[test]
fn closed_team_verdict_is_success_only_when_board_reads_done() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let done_tree = marked_tree(dir.path(), "done", "done-branch", &root);
    write_board(&done_tree, "Done");
    let build_tree = marked_tree(dir.path(), "build", "build-branch", &root);
    write_board(&build_tree, "Build");
    let missing_board_tree = marked_tree(dir.path(), "noboard", "noboard-branch", &root);
    let main_done_tree = dir.path().join("main-done");
    std::fs::create_dir_all(&main_done_tree).unwrap();
    write_board(&main_done_tree, "Done");
    let live_done_tree = marked_tree(dir.path(), "live", "live-branch", &root);
    write_board(&live_done_tree, "Done");

    let team_seat = |id: &str, name: &str, worktree_lane: bool, tree: &Path, reg: i64| AgentState {
        team: Some(name.to_owned()),
        lane: worktree_lane.then(|| Lane::own(LaneHome::Worktree, tree.display().to_string())),
        worktree_path: Some(tree.display().to_string()),
        ..peer(id, "lead", reg)
    };
    let rows = [
        launcher("lead"),
        ended(team_seat("s1", "forge", true, &done_tree, 600), 60),
        ended(team_seat("s2", "forge", true, &build_tree, 500), 60),
        ended(team_seat("s3", "forge", true, &missing_board_tree, 400), 60),
        ended(team_seat("s4", "mainteam", false, &main_done_tree, 300), 60),
        team_seat("s5", "forge", true, &live_done_tree, 200),
    ];
    let facts = pass(&rows, &root, &runtime);
    let readings: Vec<_> = facts
        .iter()
        .map(|entry| {
            (
                entry.launches[0].as_str(),
                entry.closed,
                entry.verdict,
                entry.reopen_session.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        readings,
        [
            ("s1-launch", true, Some(LaunchedVerdict::Success), None),
            ("s2-launch", true, None, None),
            ("s3-launch", true, None, None),
            ("s4-launch", true, Some(LaunchedVerdict::Success), None),
            ("s5-launch", false, Some(LaunchedVerdict::Success), None),
        ]
    );

    // Removing the checkout keeps the already-read Done verdict, and never fabricates one
    // for a team whose board read Build.
    let prior = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: facts,
    };
    std::fs::remove_dir_all(&done_tree).unwrap();
    std::fs::remove_dir_all(&build_tree).unwrap();
    let after = pass_with_prior(&rows, &root, &runtime, &prior);
    let carried: Vec<_> = after
        .iter()
        .map(|entry| (entry.launches[0].as_str(), entry.closed, entry.verdict))
        .collect();
    assert_eq!(
        carried,
        [
            ("s1-launch", true, Some(LaunchedVerdict::Success)),
            ("s2-launch", true, None),
            ("s3-launch", true, None),
            ("s4-launch", true, Some(LaunchedVerdict::Success)),
            ("s5-launch", false, Some(LaunchedVerdict::Success)),
        ]
    );
}

/// A team's board is read while a row of it is alive and on the first pass that sees it
/// closed, carrying `Done` across checkout removal on close and dropping it when the board
/// reopens while alive; once seen closed, later board changes in that checkout move none of
/// its reading, verdict, or finish instant in either direction until a row of the team comes
/// alive again.
#[test]
fn team_done_read_while_alive_survives_checkout_removal_on_close_and_drops_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let done_removed_tree = marked_tree(dir.path(), "done-removed", "done-removed", &root);
    write_board(&done_removed_tree, "Done");
    let reopened_alive_tree = marked_tree(dir.path(), "reopened-alive", "reopened-alive", &root);
    write_board(&reopened_alive_tree, "Done");
    let closed_done_tree = marked_tree(dir.path(), "closed-done", "closed-done", &root);
    write_board(&closed_done_tree, "Done");
    let closed_build_tree = marked_tree(dir.path(), "closed-build", "closed-build", &root);
    write_board(&closed_build_tree, "Build");

    let team_seat = |id: &str, tree: &Path, reg: i64, rest: i64| AgentState {
        team: Some("forge".to_owned()),
        lane: Some(Lane::own(LaneHome::Worktree, tree.display().to_string())),
        worktree_path: Some(tree.display().to_string()),
        status: AgentStatus::Success,
        finished_at: Some(ago(rest)),
        turn_ended_at: Some(ago(rest)),
        last_prompt_at: Some(ago(rest + 60)),
        ..peer(id, "lead", reg)
    };

    // Pass 1: s1 and s2 are alive at Done; s3 is closed at Done; s4 is closed at Build.
    let pass1_rows = [
        launcher("lead"),
        team_seat("s1", &done_removed_tree, 600, 200),
        team_seat("s2", &reopened_alive_tree, 500, 200),
        ended(team_seat("s3", &closed_done_tree, 400, 200), 60),
        ended(team_seat("s4", &closed_build_tree, 350, 200), 60),
    ];
    let pass1 = pass(&pass1_rows, &root, &runtime);
    let prior1 = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: pass1.clone(),
    };

    // Pass 2: s2 flips back to Build while alive; a later team rewrites closed s3's board
    // from Done to Build and closed s4's board from Build to Done. Both closed teams keep
    // their reading, verdict, and finish instant.
    write_board(&reopened_alive_tree, "Build");
    write_board(&closed_done_tree, "Build");
    write_board(&closed_build_tree, "Done");
    let pass2 = pass_with_prior(&pass1_rows, &root, &runtime, &prior1);
    let prior2 = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: pass2.clone(),
    };

    // Pass 3: s1 and s2 close AND checkout cleanup removes both trees before the lane runs;
    // s4 comes alive again and rereads its checkout's board (now Done).
    std::fs::remove_dir_all(&done_removed_tree).unwrap();
    std::fs::remove_dir_all(&reopened_alive_tree).unwrap();
    let pass3_rows = [
        launcher("lead"),
        ended(team_seat("s1", &done_removed_tree, 600, 200), 30),
        ended(team_seat("s2", &reopened_alive_tree, 500, 200), 30),
        ended(team_seat("s3", &closed_done_tree, 400, 200), 60),
        team_seat("s4", &closed_build_tree, 350, 200),
    ];
    let pass3 = pass_with_prior(&pass3_rows, &root, &runtime, &prior2);

    type Reading<'a> = (
        &'a str,
        bool,
        Option<bool>,
        Option<LaunchedVerdict>,
        Option<Timestamp>,
    );
    fn readings(entries: &[LaunchedFacts]) -> Vec<Reading<'_>> {
        entries
            .iter()
            .map(|entry| {
                (
                    entry.launches[0].as_str(),
                    entry.closed,
                    entry.team_done,
                    entry.verdict,
                    entry.finished_at,
                )
            })
            .collect()
    }
    assert_eq!(
        (readings(&pass1), readings(&pass2), readings(&pass3)),
        (
            vec![
                (
                    "s1-launch",
                    false,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
                (
                    "s2-launch",
                    false,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
                (
                    "s3-launch",
                    true,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
                ("s4-launch", true, Some(false), None, Some(ago(60))),
            ],
            vec![
                (
                    "s1-launch",
                    false,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
                ("s2-launch", false, Some(false), None, None),
                (
                    "s3-launch",
                    true,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
                ("s4-launch", true, Some(false), None, Some(ago(60))),
            ],
            vec![
                (
                    "s1-launch",
                    true,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
                ("s2-launch", true, Some(false), None, Some(ago(30))),
                (
                    "s3-launch",
                    true,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
                (
                    "s4-launch",
                    false,
                    Some(true),
                    Some(LaunchedVerdict::Success),
                    Some(ago(200)),
                ),
            ],
        )
    );
}

/// A solo entry carries its newest row's session id exactly when that row is resumable and
/// its recorded working directory exists on disk (pre-published while alive with
/// `closed: false` so closing it never flashes inert before the next pass); a team entry,
/// a non-resumable session, and an entry whose directory is gone carry none.
#[test]
fn closed_solo_entry_carries_reopen_session_only_when_resumable_and_cwd_exists() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let live_cwd = dir.path().join("live-cwd");
    let ok_cwd = dir.path().join("ok-cwd");
    let gone_cwd = dir.path().join("gone-cwd");
    let team_cwd = dir.path().join("team-cwd");
    for path in [&live_cwd, &ok_cwd, &gone_cwd, &team_cwd] {
        std::fs::create_dir_all(path).unwrap();
    }
    let rows = [
        launcher("lead"),
        AgentState {
            worktree_path: Some(ok_cwd.display().to_string()),
            ..ended(peer("reopen-me", "lead", 700), 60)
        },
        AgentState {
            launch_id: Some("molt-launch".into()),
            worktree_path: Some(ok_cwd.display().to_string()),
            ..ended(peer("molt-old", "lead", 650), 200)
        },
        AgentState {
            launch_id: Some("molt-launch".into()),
            epoch: 1,
            worktree_path: Some(ok_cwd.display().to_string()),
            ..ended(peer("molt-new", "lead", 600), 60)
        },
        AgentState {
            worktree_path: Some(gone_cwd.display().to_string()),
            ..ended(peer("gone-dir", "lead", 500), 60)
        },
        AgentState {
            worktree_path: Some(ok_cwd.display().to_string()),
            ..ended(peer("launch_provisional", "lead", 400), 60)
        },
        AgentState {
            worktree_path: None,
            ..ended(peer("no-cwd", "lead", 350), 60)
        },
        AgentState {
            worktree_path: Some(live_cwd.display().to_string()),
            ..peer("still-live", "lead", 300)
        },
        AgentState {
            worktree_path: Some(team_cwd.display().to_string()),
            ..ended(seat("team-seat", "lead", 250), 60)
        },
    ];
    let first = pass(&rows, &root, &runtime);
    let sessions: Vec<_> = first
        .iter()
        .map(|entry| {
            (
                entry.launches[0].as_str(),
                entry.closed,
                entry.reopen_session.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        sessions,
        [
            ("reopen-me-launch", true, Some("reopen-me")),
            ("molt-launch", true, Some("molt-new")),
            ("gone-dir-launch", true, Some("gone-dir")),
            ("launch_provisional-launch", true, None),
            ("no-cwd-launch", true, None),
            ("still-live-launch", false, Some("still-live")),
            ("team-seat-launch", true, None),
        ]
    );

    // Once its directory is removed on disk, the next pass drops the reopen session id.
    let prior = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: first,
    };
    std::fs::remove_dir_all(&gone_cwd).unwrap();
    let after = pass_with_prior(&rows, &root, &runtime, &prior);
    let gone_entry = after
        .iter()
        .find(|entry| entry.launches[0] == "gone-dir-launch")
        .expect("entry stays listed after checkout removal");
    assert_eq!(gone_entry.reopen_session, None);
}

/// A closed launched entry outlives both booking windows (past 15 minutes after a treeless
/// end, after its pull request merges, and after its checkout is removed) for as long as
/// its launcher lives and the room's Audit rows still hold it, and leaves once its rows
/// leave the Audit rows. A closed entry none of whose rows rested (solo or `Done` team)
/// finishes at its end, never its registration, and pre-publishes no finish instant while
/// alive.
#[test]
fn closed_entries_stay_past_booking_windows_and_drop_when_audit_rows_leave() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let kept_tree = marked_tree(dir.path(), "kept", "kept-branch", &root);
    let removed_tree = marked_tree(dir.path(), "removed", "removed-branch", &root);
    let done_no_rest_tree = marked_tree(dir.path(), "done-no-rest", "done-no-rest", &root);
    write_board(&done_no_rest_tree, "Done");
    let live_done_no_rest_tree =
        marked_tree(dir.path(), "live-done-no-rest", "live-done-no-rest", &root);
    write_board(&live_done_no_rest_tree, "Done");

    let rows = [
        launcher("lead"),
        ended(peer("old-treeless", "lead", 7_200), 16 * 60),
        AgentState {
            worktree_path: Some(kept_tree.display().to_string()),
            ..ended(peer("merged", "lead", 7_000), 3_600)
        },
        AgentState {
            worktree_path: Some(removed_tree.display().to_string()),
            ..ended(peer("removed", "lead", 6_800), 3_600)
        },
        AgentState {
            team: Some("forge".to_owned()),
            lane: lane("team"),
            ..ended(peer("team-a", "lead", 6_600), 5_000)
        },
        AgentState {
            team: Some("forge".to_owned()),
            lane: lane("team"),
            ..ended(peer("team-b", "lead", 6_500), 16 * 60)
        },
        // Closed Done team whose seats never rested: finishes at its end, not registration.
        AgentState {
            team: Some("forge".to_owned()),
            lane: Some(Lane::own(
                LaneHome::Worktree,
                done_no_rest_tree.display().to_string(),
            )),
            worktree_path: Some(done_no_rest_tree.display().to_string()),
            status: AgentStatus::Idle,
            ..ended(peer("done-unrested-a", "lead", 6_400), 1_200)
        },
        AgentState {
            team: Some("forge".to_owned()),
            lane: Some(Lane::own(
                LaneHome::Worktree,
                done_no_rest_tree.display().to_string(),
            )),
            worktree_path: Some(done_no_rest_tree.display().to_string()),
            status: AgentStatus::Idle,
            ..ended(peer("done-unrested-b", "lead", 6_300), 16 * 60)
        },
        // Live solo and live Done team with no rest stamps: pre-publish no finish instant.
        AgentState {
            status: AgentStatus::Idle,
            ..peer("live-unrested", "lead", 6_200)
        },
        AgentState {
            team: Some("forge".to_owned()),
            lane: Some(Lane::own(
                LaneHome::Worktree,
                live_done_no_rest_tree.display().to_string(),
            )),
            worktree_path: Some(live_done_no_rest_tree.display().to_string()),
            status: AgentStatus::Idle,
            ..peer("live-done-unrested", "lead", 6_100)
        },
    ];
    let first = pass(&rows, &root, &runtime);
    let summary = |entries: &[LaunchedFacts]| {
        entries
            .iter()
            .map(|entry| {
                (
                    entry.launches[0].clone(),
                    entry.finished_at,
                    entry.branch.clone(),
                    entry.pr,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        summary(&first),
        [
            (
                "old-treeless-launch".to_owned(),
                Some(ago(16 * 60)),
                None,
                BookingPr::Unread
            ),
            (
                "merged-launch".to_owned(),
                Some(ago(3_600)),
                Some("kept-branch".to_owned()),
                BookingPr::Unread
            ),
            (
                "removed-launch".to_owned(),
                Some(ago(3_600)),
                Some("removed-branch".to_owned()),
                BookingPr::Unread
            ),
            (
                "team-a-launch".to_owned(),
                Some(ago(16 * 60)),
                None,
                BookingPr::Unread
            ),
            (
                "done-unrested-a-launch".to_owned(),
                Some(ago(16 * 60)),
                Some("done-no-rest".to_owned()),
                BookingPr::Unread
            ),
            (
                "live-unrested-launch".to_owned(),
                None,
                None,
                BookingPr::Unread
            ),
            (
                "live-done-unrested-launch".to_owned(),
                None,
                Some("live-done-no-rest".to_owned()),
                BookingPr::Unread
            ),
        ],
        "entries without rest stamps finish at their end when closed and pre-publish none while alive"
    );

    // Carry a merged PR reading and remove the other checkout: both entries stay listed.
    let prior = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: first
            .iter()
            .map(|entry| LaunchedFacts {
                pr: if entry.launches[0] == "merged-launch" {
                    BookingPr::Merged { number: Some(7) }
                } else {
                    entry.pr
                },
                ..entry.clone()
            })
            .collect(),
    };
    std::fs::remove_dir_all(&removed_tree).unwrap();
    let after = pass_with_prior(&rows, &root, &runtime, &prior);
    assert_eq!(
        summary(&after),
        [
            (
                "old-treeless-launch".to_owned(),
                Some(ago(16 * 60)),
                None,
                BookingPr::Unread
            ),
            (
                "merged-launch".to_owned(),
                Some(ago(3_600)),
                Some("kept-branch".to_owned()),
                BookingPr::Merged { number: Some(7) }
            ),
            (
                "removed-launch".to_owned(),
                Some(ago(3_600)),
                Some("removed-branch".to_owned()),
                BookingPr::Unread
            ),
            (
                "team-a-launch".to_owned(),
                Some(ago(16 * 60)),
                None,
                BookingPr::Unread
            ),
            (
                "done-unrested-a-launch".to_owned(),
                Some(ago(16 * 60)),
                Some("done-no-rest".to_owned()),
                BookingPr::Unread
            ),
            (
                "live-unrested-launch".to_owned(),
                None,
                None,
                BookingPr::Unread
            ),
            (
                "live-done-unrested-launch".to_owned(),
                None,
                Some("live-done-no-rest".to_owned()),
                BookingPr::Unread
            ),
        ],
        "merged PR and removed checkout both stay listed with their carried branch and PR"
    );
    let removed_entry = after
        .iter()
        .find(|entry| entry.launches[0] == "removed-launch")
        .unwrap();
    assert_eq!(removed_entry.reopen_session, None);

    // Once the Audit rows are gone, the lane drops the entries instead of carrying them.
    let after_retention = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: after,
    };
    let gone = pass_with_prior(&rows[..1], &root, &runtime, &after_retention);
    assert!(gone.is_empty(), "{gone:?}");
}

#[test]
fn stale_version_launched_cache_reads_empty() {
    assert_eq!(LAUNCHED_CACHE_VERSION, 3);
    let dir = tempfile::tempdir().unwrap();
    let (_root, runtime) = room_dirs(dir.path());
    let stale = serde_json::json!({
        "version": 2,
        "launched": [],
    });
    crate::disk::atomic::write_temp_then_rename_cache(&runtime.launched_path(), &stale).unwrap();
    assert_eq!(
        *read_launched_cache(&runtime.launched_path()),
        LaunchedCache::default()
    );
}

/// A peer that launched and ended before any pass saw it has no row in the fold, so any
/// agent in the room opens the read.
#[test]
fn only_a_room_with_an_agent_or_a_published_entry_reads_the_audit_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let fold = |agents: Vec<AgentState>| {
        SidebarSnapshot::build_with_agents(WorkspaceId::from_project_root(&root), agents, now())
    };
    let plain = AgentState {
        launched_by: None,
        ..peer("plain", "lead", 60)
    };
    let child = AgentState {
        parent_agent_id: Some("lead".into()),
        launch_depth: Some(1),
        ..peer("child", "lead", 60)
    };
    let empty = LaunchedCache::default();
    assert!(!wanted(&fold(Vec::new()), &empty));
    assert!(wanted(&fold(vec![plain.clone(), child]), &empty));
    assert!(wanted(
        &fold(vec![plain.clone(), peer("p", "lead", 60)]),
        &empty
    ));
    let published = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: pass(&[launcher("lead"), peer("p", "lead", 60)], &root, &runtime),
    };
    assert!(wanted(&fold(vec![plain]), &published));
    assert!(wanted(&fold(Vec::new()), &published));
}

/// A team entry carries its team's configured leader role; a solo peer and a team the
/// config no longer names carry none.
#[test]
fn a_team_entry_carries_its_configured_leader_role() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let mut facts = pass(
        &[
            launcher("lead"),
            seat("seat", "lead", 60),
            peer("solo", "lead", 30),
            AgentState {
                team: Some("gone".to_owned()),
                ..peer("orphan", "lead", 10)
            },
        ],
        &root,
        &runtime,
    );
    let teams = crate::config::TeamsConfig(std::collections::BTreeMap::from([(
        "forge".to_owned(),
        crate::config::Team {
            leader: Some("reviewer".to_owned()),
            ..Default::default()
        },
    )]));
    name_leaders(&mut facts, &teams);
    let leaders: Vec<_> = facts.iter().map(|facts| facts.leader.as_deref()).collect();
    assert_eq!(leaders, [Some("reviewer"), None, None]);
}

#[test]
fn the_pull_request_lane_reads_each_unmerged_branch() {
    let facts = |branch: Option<&str>, pr: BookingPr| LaunchedFacts {
        launched_by: link("lead"),
        starts: BookingStarts::Profile("coder".to_owned()),
        kind: Some(AgentKind::new_unchecked("claude")),
        lane: None,
        description: None,
        leader: None,
        team: None,
        launches: vec!["x".to_owned()],
        at: now(),
        closed: false,
        begun: false,
        finished_at: None,
        team_done: None,
        verdict: None,
        reopen_session: None,
        branch: branch.map(ToOwned::to_owned),
        pr,
    };
    let cache = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: vec![
            facts(Some("open"), BookingPr::Open { number: Some(1) }),
            facts(Some("unread"), BookingPr::Unread),
            facts(Some("merged"), BookingPr::Merged { number: Some(2) }),
            facts(None, BookingPr::Unread),
        ],
    };
    assert_eq!(
        branch_demand(&cache),
        BTreeSet::from(["open".to_owned(), "unread".to_owned()])
    );
}

/// A launched team's board and an entry's branch read the cohort's launch checkout
/// (`AgentState::lane_checkout`), never a seat's drifted `worktree_path`; a lane-less legacy
/// row still falls back to `worktree_path`, and a `Done` reading and branch survive checkout
/// removal on close.
#[test]
fn team_board_and_branch_read_launch_checkout_not_drifted_worktree_path() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let team_a_tree = marked_tree(dir.path(), "team-a", "team-a", &root);
    write_board(&team_a_tree, "Done");
    let probe_tree = marked_tree(dir.path(), "probe", "probe", &root);
    write_board(&probe_tree, "Build");
    write_board(&root, "Done");
    let legacy_tree = marked_tree(dir.path(), "legacy", "legacy-branch", &root);
    write_board(&legacy_tree, "Done");
    let solo_tree = marked_tree(dir.path(), "solo-feat", "feat/solo", &root);

    let team_a_seat = AgentState {
        team: Some("forge".to_owned()),
        lane: Some(Lane::own(
            LaneHome::Worktree,
            team_a_tree.display().to_string(),
        )),
        // Simulates a hook reporting another worktree (such as `feed-claude-turn.sh` sending
        // the room's own worktree as `cwd`).
        worktree_path: Some(probe_tree.display().to_string()),
        ..peer("team-a-coder", "lead", 600)
    };
    let trunk_team_seat = AgentState {
        team: Some("forge".to_owned()),
        lane: Some(
            Lane::own(LaneHome::Trunk, root.display().to_string()).named(LaneName::dashed("forge")),
        ),
        worktree_path: Some(probe_tree.display().to_string()),
        ..peer("trunk-coder", "lead", 500)
    };
    let legacy_team_seat = AgentState {
        team: Some("legacy".to_owned()),
        lane: None,
        worktree_path: Some(legacy_tree.display().to_string()),
        ..peer("legacy-coder", "lead", 400)
    };
    let solo_row = AgentState {
        lane: Some(Lane::own(
            LaneHome::Worktree,
            solo_tree.display().to_string(),
        )),
        worktree_path: Some(probe_tree.display().to_string()),
        ..peer("solo", "lead", 300)
    };

    let pass1 = pass(
        &[
            launcher("lead"),
            team_a_seat.clone(),
            trunk_team_seat.clone(),
            legacy_team_seat.clone(),
            solo_row.clone(),
        ],
        &root,
        &runtime,
    );
    let summary = |entries: &[LaunchedFacts]| {
        entries
            .iter()
            .map(|entry| {
                (
                    entry.launches[0].clone(),
                    entry.team_done,
                    entry.verdict,
                    entry.branch.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        summary(&pass1),
        [
            (
                "team-a-coder-launch".to_owned(),
                Some(true),
                Some(LaunchedVerdict::Success),
                Some("team-a".to_owned()),
            ),
            (
                "trunk-coder-launch".to_owned(),
                Some(true),
                Some(LaunchedVerdict::Success),
                None,
            ),
            (
                "legacy-coder-launch".to_owned(),
                Some(true),
                Some(LaunchedVerdict::Success),
                Some("legacy-branch".to_owned()),
            ),
            (
                "solo-launch".to_owned(),
                None,
                None,
                Some("feat/solo".to_owned()),
            ),
        ]
    );

    // Stop `team-a` and remove its checkout before the next pass: its drifted
    // `worktree_path` still points at `probe`, yet `team-a` keeps Done, Success, and its own
    // branch.
    let prior = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: pass1,
    };
    std::fs::remove_dir_all(&team_a_tree).unwrap();
    let pass2 = pass_with_prior(
        &[
            launcher("lead"),
            ended(team_a_seat, 30),
            ended(trunk_team_seat, 30),
            ended(legacy_team_seat, 30),
            ended(solo_row, 30),
        ],
        &root,
        &runtime,
        &prior,
    );
    assert_eq!(
        summary(&pass2),
        [
            (
                "team-a-coder-launch".to_owned(),
                Some(true),
                Some(LaunchedVerdict::Success),
                Some("team-a".to_owned()),
            ),
            (
                "trunk-coder-launch".to_owned(),
                Some(true),
                Some(LaunchedVerdict::Success),
                None,
            ),
            (
                "legacy-coder-launch".to_owned(),
                Some(true),
                Some(LaunchedVerdict::Success),
                Some("legacy-branch".to_owned()),
            ),
            (
                "solo-launch".to_owned(),
                None,
                None,
                Some("feat/solo".to_owned()),
            ),
        ]
    );
}

/// `begun` records whether any non-provisional row of the entry has begun a turn or come
/// to rest, carried once true across a live reset that clears active status without turn
/// stamps (`ToolUsed`/`AwaitingInput` followed by `Registered`), and stays false for a
/// freshly registered row or a prompted provisional launch placeholder.
#[test]
fn begun_tracks_whether_any_row_has_started_a_turn_or_rested() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let team_begun_lane = Some(Lane::own(LaneHome::Trunk, "/w").named(LaneName::dashed("one")));
    let team_fresh_lane = Some(Lane::own(LaneHome::Trunk, "/w").named(LaneName::dashed("zero")));
    // `peer` inherits `AgentStatus::Running` from `root_agent`; a freshly registered row
    // that has not begun a turn starts at `Idle` with no turn or rest stamps.
    let fresh = |id: &str, registered: i64| AgentState {
        status: AgentStatus::Idle,
        ..peer(id, "lead", registered)
    };

    let pass1_rows = [
        launcher("lead"),
        fresh("fresh", 900),
        // Prompted launch placeholder (`assemble_launch_state` sets `Running` before the
        // provider registers a real session id).
        AgentState {
            status: AgentStatus::Running,
            turn_started_at: Some(ago(850)),
            ..peer("launch_prompted", "lead", 850)
        },
        AgentState {
            status: AgentStatus::Running,
            ..peer("running", "lead", 800)
        },
        AgentState {
            status: AgentStatus::Success,
            finished_at: Some(ago(120)),
            turn_ended_at: Some(ago(120)),
            last_prompt_at: Some(ago(180)),
            ..peer("resting", "lead", 750)
        },
        AgentState {
            status: AgentStatus::Idle,
            kept_verdict: Some(KeptVerdict {
                status: AgentStatus::Success,
                finished_at: Some(ago(100)),
            }),
            ..peer("resting-kept", "lead", 700)
        },
        AgentState {
            status: AgentStatus::Idle,
            turn_ended_at: Some(ago(90)),
            ..peer("interrupted", "lead", 650)
        },
        // Molted launch: old row rested, new row is fresh.
        AgentState {
            launch_id: Some("molt-launch".into()),
            status: AgentStatus::Success,
            finished_at: Some(ago(200)),
            turn_ended_at: Some(ago(200)),
            last_prompt_at: Some(ago(250)),
            ..ended(peer("molt-old", "lead", 600), 150)
        },
        AgentState {
            launch_id: Some("molt-launch".into()),
            epoch: 1,
            ..fresh("molt-new", 100)
        },
        // Team with one seat fresh and one seat begun.
        AgentState {
            team: Some("forge".to_owned()),
            lane: team_begun_lane.clone(),
            ..fresh("t1-fresh", 500)
        },
        AgentState {
            team: Some("forge".to_owned()),
            lane: team_begun_lane,
            status: AgentStatus::Running,
            ..peer("t1-running", "lead", 490)
        },
        // Team with every seat fresh.
        AgentState {
            team: Some("forge".to_owned()),
            lane: team_fresh_lane.clone(),
            ..fresh("t0-a", 400)
        },
        AgentState {
            team: Some("forge".to_owned()),
            lane: team_fresh_lane,
            ..fresh("t0-b", 390)
        },
    ];
    let pass1 = pass(&pass1_rows, &root, &runtime);
    let summarize = |entries: &[LaunchedFacts]| -> Vec<(String, bool)> {
        entries
            .iter()
            .map(|entry| {
                (
                    entry
                        .lane
                        .clone()
                        .unwrap_or_else(|| entry.launches[0].clone()),
                    entry.begun,
                )
            })
            .collect()
    };
    assert_eq!(
        summarize(&pass1),
        [
            ("fresh-launch".to_owned(), false),
            ("launch_prompted-launch".to_owned(), false),
            ("running-launch".to_owned(), true),
            ("resting-launch".to_owned(), true),
            ("resting-kept-launch".to_owned(), true),
            ("interrupted-launch".to_owned(), true),
            ("molt-launch".to_owned(), true),
            ("one".to_owned(), true),
            ("zero".to_owned(), false),
        ]
    );

    // Carry across a live reset: `running` opened via `ToolUsed` without `last_prompt_at`
    // and then received `Registered` (which `fold_lifecycle` + `kept_verdict` returns to
    // bare `Idle` with no turn stamps). `begun` stays true from the prior pass.
    let prior = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: pass1,
    };
    let reset_rows = [
        launcher("lead"),
        fresh("fresh", 900),
        AgentState {
            status: AgentStatus::Idle,
            ..peer("running", "lead", 800)
        },
    ];
    let pass2 = pass_with_prior(&reset_rows, &root, &runtime, &prior);
    assert_eq!(
        summarize(&pass2),
        [
            ("fresh-launch".to_owned(), false),
            ("running-launch".to_owned(), true),
        ]
    );
}

/// An entry whose launcher has no living row in the room's Audit rows drops from the
/// publication and from `branch_demand`; one whose launcher swapped sessions stays.
#[test]
fn entries_whose_launcher_ended_drop_and_leave_branch_demand_while_swapped_launchers_stay() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let lead_tree = marked_tree(dir.path(), "lead-peer", "feat/lead", &root);
    let swapped_tree = marked_tree(dir.path(), "swapped-peer", "feat/swapped", &root);

    let lead_alive = launcher("lead");
    let swapped_old = ended(launcher("swapped-lead"), 300);
    let swapped_new = AgentState {
        kind: AgentKind::new_unchecked("codex"),
        launch_id: Some("swapped-lead".into()),
        epoch: 1,
        ..launcher("swapped-lead-v2")
    };
    let lead_peer = AgentState {
        worktree_path: Some(lead_tree.display().to_string()),
        ..ended(peer("lead-peer", "lead", 600), 60)
    };
    let swapped_peer = AgentState {
        worktree_path: Some(swapped_tree.display().to_string()),
        ..ended(peer("swapped-peer", "swapped-lead", 500), 60)
    };

    let pass1_rows = [
        lead_alive.clone(),
        swapped_old.clone(),
        swapped_new.clone(),
        lead_peer.clone(),
        swapped_peer.clone(),
    ];
    let pass1 = pass(&pass1_rows, &root, &runtime);
    let cache1 = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: pass1,
    };
    assert_eq!(
        cache1
            .launched
            .iter()
            .map(|entry| entry.launches[0].as_str())
            .collect::<Vec<_>>(),
        ["lead-peer-launch", "swapped-peer-launch"]
    );
    assert_eq!(
        branch_demand(&cache1),
        BTreeSet::from(["feat/lead".to_owned(), "feat/swapped".to_owned()])
    );

    // Once `lead` ends, its entry leaves the publication and its branch leaves
    // `branch_demand`; `swapped-lead` stays through its live swapped successor.
    let pass2_rows = [
        ended(lead_alive, 10),
        swapped_old,
        swapped_new,
        lead_peer,
        swapped_peer,
    ];
    let pass2 = pass_with_prior(&pass2_rows, &root, &runtime, &cache1);
    let cache2 = LaunchedCache {
        version: LAUNCHED_CACHE_VERSION,
        launched: pass2,
    };
    assert_eq!(
        cache2
            .launched
            .iter()
            .map(|entry| entry.launches[0].as_str())
            .collect::<Vec<_>>(),
        ["swapped-peer-launch"]
    );
    assert_eq!(
        branch_demand(&cache2),
        BTreeSet::from(["feat/swapped".to_owned()])
    );
}

/// A failed, unbound swap reservation row in the room's Audit projection does not shadow
/// the standing session holding the launch: verdict and reopen session come from the launch
/// holder, while a bound failed swap reservation becomes the holder.
#[test]
fn failed_unbound_swap_reservation_never_shadows_launch_holders_verdict_or_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let state = crate::StatePaths::for_project_root_under(&root, &dir.path().join("home")).unwrap();
    std::fs::create_dir_all(state.events_log.parent().unwrap()).unwrap();
    let ok_cwd = dir.path().join("peer-cwd");
    std::fs::create_dir_all(&ok_cwd).unwrap();

    let append = |secs_ago: i64, mut event: crate::EventEnvelope| {
        event.timestamp = ago(secs_ago);
        crate::store::event_log::append(&state.events_log, &event).unwrap();
    };
    let launcher_link = serde_json::json!({ "kind": "claude", "agent_id": "s_lead" });
    let launch_ev = |agent_id: &str,
                     agent_name: &str,
                     launch_id: &str,
                     state_str: &str,
                     epoch: Option<u32>,
                     pane: Option<&str>,
                     launched_by: Option<&serde_json::Value>| {
        let mut obj = serde_json::json!({
            "agent_id": agent_id,
            "agent_name": agent_name,
            "launch_id": launch_id,
            "state": state_str,
            "worktree_path": ok_cwd,
        });
        if let Some(epoch) = epoch {
            obj["epoch"] = serde_json::json!(epoch);
        }
        if let Some(pane) = pane {
            obj["pane_id"] = serde_json::json!(pane);
        }
        if let Some(by) = launched_by {
            obj["launched_by"] = by.clone();
        }
        let payload: crate::store::event::AgentLaunchPayload = serde_json::from_value(obj).unwrap();
        crate::EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "room",
            &AgentKind::new_unchecked("claude"),
            payload,
        )
    };
    let hook_ev = |session: &str,
                   agent_name: &str,
                   launch_id: &str,
                   epoch: Option<u32>,
                   signal: crate::agents::LifecycleSignal| {
        let mut obs = crate::agents::AgentLifecycleObservation::new(Some(session.into()), signal);
        obs.agent_name = Some(agent_name.to_owned());
        obs.launch_id = Some(launch_id.into());
        obs.launch.epoch = epoch;
        obs.worktree_path = Some(ok_cwd.display().to_string());
        crate::EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "room",
            "claude",
            "test",
            &obs,
        )
    };

    // Living launcher.
    append(
        1_000,
        launch_ev(
            "launch_lead",
            "lead",
            "launch_lead",
            "bound",
            None,
            Some("tmux:%0"),
            None,
        ),
    );
    append(
        990,
        hook_ev(
            "s_lead",
            "lead",
            "launch_lead",
            None,
            crate::agents::LifecycleSignal::Registered,
        ),
    );

    // Peer 1: succeeds and closes, then a swap reservation fails unbound at epoch 1.
    append(
        600,
        launch_ev(
            "launch_p1",
            "coder",
            "launch_p1",
            "bound",
            None,
            Some("tmux:%1"),
            Some(&launcher_link),
        ),
    );
    append(
        590,
        hook_ev(
            "s1",
            "coder",
            "launch_p1",
            None,
            crate::agents::LifecycleSignal::Registered,
        ),
    );
    append(
        500,
        hook_ev(
            "s1",
            "coder",
            "launch_p1",
            None,
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
    append(
        200,
        hook_ev(
            "s1",
            "coder",
            "launch_p1",
            None,
            crate::agents::LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    );
    append(
        100,
        launch_ev(
            "launch_p1_swap",
            "coder",
            "launch_p1",
            "starting",
            Some(1),
            None,
            Some(&launcher_link),
        ),
    );
    append(
        90,
        launch_ev(
            "launch_p1_swap",
            "coder",
            "launch_p1",
            "failed",
            Some(1),
            None,
            Some(&launcher_link),
        ),
    );
    append(
        60,
        hook_ev(
            "s1",
            "coder",
            "launch_p1",
            None,
            crate::agents::LifecycleSignal::Ended,
        ),
    );

    // Peer 2: succeeds, then a swap reservation binds on a pane and fails at epoch 1.
    append(
        550,
        launch_ev(
            "launch_p2",
            "reviewer",
            "launch_p2",
            "bound",
            None,
            Some("tmux:%2"),
            Some(&launcher_link),
        ),
    );
    append(
        540,
        hook_ev(
            "s2",
            "reviewer",
            "launch_p2",
            None,
            crate::agents::LifecycleSignal::Registered,
        ),
    );
    append(
        400,
        hook_ev(
            "s2",
            "reviewer",
            "launch_p2",
            None,
            crate::agents::LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    );
    append(
        80,
        launch_ev(
            "launch_p2_swap",
            "reviewer",
            "launch_p2",
            "starting",
            Some(1),
            None,
            Some(&launcher_link),
        ),
    );
    append(
        75,
        launch_ev(
            "launch_p2_swap",
            "reviewer",
            "launch_p2",
            "bound",
            Some(1),
            Some("tmux:%3"),
            Some(&launcher_link),
        ),
    );
    append(
        70,
        launch_ev(
            "launch_p2_swap",
            "reviewer",
            "launch_p2",
            "failed",
            Some(1),
            Some("tmux:%3"),
            Some(&launcher_link),
        ),
    );

    let audit = crate::store::runtime::audit_projection(&state).unwrap();
    // Prove the failed unbound reservation reaches the Audit rows with the peer's launch id
    // and launcher link while `s1` still holds the launch.
    let p1_swap = audit
        .agents
        .iter()
        .find(|row| row.agent_id == "launch_p1_swap")
        .expect("failed unbound swap reservation is in Audit rows");
    assert!(p1_swap.replaced);
    assert_eq!(p1_swap.launch_key().as_str(), "launch_p1");
    assert!(p1_swap.launched_by.is_some());

    let facts = pass(&audit.agents, &root, &runtime);
    let summary: Vec<_> = facts
        .iter()
        .map(|entry| {
            (
                entry.launches[0].as_str(),
                entry.closed,
                entry.verdict,
                entry.reopen_session.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "launch_p1",
                true,
                Some(LaunchedVerdict::Success),
                Some("s1")
            ),
            ("launch_p2", true, Some(LaunchedVerdict::Failed), None),
        ]
    );
}

/// Stopping a `Done` team whose second seat never took a turn (provisional launch row that
/// `exec::settle_after_exit` marks `AgentLaunchState::Failed`, or a registered-idle seat)
/// keeps the rested seat's finish instant across the stop; a closed unprompted solo still
/// finishes at its end (whether `Ended` followed `Failed` or `Failed` landed alone).
#[test]
fn done_team_with_unprompted_provisional_seat_keeps_finish_instant_across_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let state = crate::StatePaths::for_project_root_under(&root, &dir.path().join("home")).unwrap();
    std::fs::create_dir_all(state.events_log.parent().unwrap()).unwrap();
    let team_c_tree = marked_tree(dir.path(), "team-c", "team-c", &root);
    write_board(&team_c_tree, "Done");
    let team_reg_tree = marked_tree(dir.path(), "team-reg", "team-reg", &root);
    write_board(&team_reg_tree, "Done");
    let solo_cwd = dir.path().join("solo-cwd");
    std::fs::create_dir_all(&solo_cwd).unwrap();

    let append = |secs_ago: i64, mut event: crate::EventEnvelope| {
        event.timestamp = ago(secs_ago);
        crate::store::event_log::append(&state.events_log, &event).unwrap();
    };
    let launcher_link = serde_json::json!({ "kind": "claude", "agent_id": "s_lead" });
    let launch_ev = |agent_id: &str,
                     agent_name: &str,
                     launch_id: &str,
                     state_str: &str,
                     pane: Option<&str>,
                     cwd: &Path,
                     team: Option<(&str, &str)>,
                     launched_by: Option<&serde_json::Value>| {
        let mut obj = serde_json::json!({
            "agent_id": agent_id,
            "agent_name": agent_name,
            "launch_id": launch_id,
            "state": state_str,
            "worktree_path": cwd,
        });
        if let Some(pane) = pane {
            obj["pane_id"] = serde_json::json!(pane);
        }
        if let Some((team_name, _)) = team {
            obj["team"] = serde_json::json!(team_name);
        }
        if let Some(by) = launched_by {
            obj["launched_by"] = by.clone();
        }
        let mut payload: crate::store::event::AgentLaunchPayload =
            serde_json::from_value(obj).unwrap();
        if let Some((_, lane_name)) = team {
            payload.launch.lane = Some(
                Lane::own(LaneHome::Trunk, cwd.display().to_string())
                    .named(LaneName::dashed(lane_name)),
            );
        }
        crate::EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "room",
            &AgentKind::new_unchecked("claude"),
            payload,
        )
    };
    let hook_ev = |session: &str,
                   agent_name: &str,
                   launch_id: &str,
                   cwd: &Path,
                   signal: crate::agents::LifecycleSignal| {
        let mut obs = crate::agents::AgentLifecycleObservation::new(Some(session.into()), signal);
        obs.agent_name = Some(agent_name.to_owned());
        obs.launch_id = Some(launch_id.into());
        obs.worktree_path = Some(cwd.display().to_string());
        crate::EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "room",
            "claude",
            "rimz.agent-ended",
            &obs,
        )
    };

    // Living launcher.
    append(
        1_000,
        launch_ev(
            "launch_lead",
            "lead",
            "launch_lead",
            "bound",
            Some("tmux:%0"),
            &solo_cwd,
            None,
            None,
        ),
    );
    append(
        990,
        hook_ev(
            "s_lead",
            "lead",
            "launch_lead",
            &solo_cwd,
            crate::agents::LifecycleSignal::Registered,
        ),
    );

    // Team C: coder rests at ago(580), reviewer stays provisional and never takes a turn.
    append(
        600,
        launch_ev(
            "launch_c_coder",
            "coder",
            "launch_c_coder",
            "bound",
            Some("tmux:%1"),
            &team_c_tree,
            Some(("forge", "team-c")),
            Some(&launcher_link),
        ),
    );
    append(
        600,
        launch_ev(
            "launch_c_rev",
            "reviewer",
            "launch_c_rev",
            "bound",
            Some("tmux:%2"),
            &team_c_tree,
            Some(("forge", "team-c")),
            Some(&launcher_link),
        ),
    );
    append(
        595,
        hook_ev(
            "s_c_coder",
            "coder",
            "launch_c_coder",
            &team_c_tree,
            crate::agents::LifecycleSignal::Registered,
        ),
    );
    append(
        590,
        hook_ev(
            "s_c_coder",
            "coder",
            "launch_c_coder",
            &team_c_tree,
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
    append(
        580,
        hook_ev(
            "s_c_coder",
            "coder",
            "launch_c_coder",
            &team_c_tree,
            crate::agents::LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    );

    // Team Reg: coder rests at ago(580), reviewer registers at Idle and never takes a turn.
    append(
        570,
        launch_ev(
            "launch_r_coder",
            "coder-r",
            "launch_r_coder",
            "bound",
            Some("tmux:%3"),
            &team_reg_tree,
            Some(("forge", "team-reg")),
            Some(&launcher_link),
        ),
    );
    append(
        570,
        launch_ev(
            "launch_r_rev",
            "reviewer-r",
            "launch_r_rev",
            "bound",
            Some("tmux:%4"),
            &team_reg_tree,
            Some(("forge", "team-reg")),
            Some(&launcher_link),
        ),
    );
    append(
        565,
        hook_ev(
            "s_r_coder",
            "coder-r",
            "launch_r_coder",
            &team_reg_tree,
            crate::agents::LifecycleSignal::Registered,
        ),
    );
    append(
        565,
        hook_ev(
            "s_r_rev",
            "reviewer-r",
            "launch_r_rev",
            &team_reg_tree,
            crate::agents::LifecycleSignal::Registered,
        ),
    );
    append(
        560,
        hook_ev(
            "s_r_coder",
            "coder-r",
            "launch_r_coder",
            &team_reg_tree,
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
    append(
        550,
        hook_ev(
            "s_r_coder",
            "coder-r",
            "launch_r_coder",
            &team_reg_tree,
            crate::agents::LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    );

    // Step D solos: provisional idle solo closed via Failed + Ended, and one closed via Failed
    // alone.
    append(
        500,
        launch_ev(
            "launch_solo_idle",
            "solo-idle",
            "launch_solo_idle",
            "bound",
            Some("tmux:%5"),
            &solo_cwd,
            None,
            Some(&launcher_link),
        ),
    );
    append(
        490,
        launch_ev(
            "launch_solo_failed_only",
            "solo-failed",
            "launch_solo_failed_only",
            "bound",
            Some("tmux:%6"),
            &solo_cwd,
            None,
            Some(&launcher_link),
        ),
    );

    // Pass 1 (before stop, all panes open).
    let audit_before = crate::store::runtime::audit_projection(&state).unwrap();
    let pass1 = collect_for_tests(
        &audit_before.agents,
        &root,
        &runtime,
        &LaunchedCache::default(),
    );
    type Summary<'a> = (
        &'a str,
        bool,
        Option<bool>,
        Option<Timestamp>,
        Option<LaunchedVerdict>,
    );
    fn summarize(cache: &LaunchedCache) -> Vec<Summary<'_>> {
        cache
            .launched
            .iter()
            .map(|entry| {
                (
                    entry.lane.as_deref().unwrap_or(entry.launches[0].as_str()),
                    entry.closed,
                    entry.team_done,
                    entry.finished_at,
                    entry.verdict,
                )
            })
            .collect()
    }
    assert_eq!(
        summarize(&pass1),
        [
            (
                "team-c",
                false,
                Some(true),
                Some(ago(580)),
                Some(LaunchedVerdict::Success),
            ),
            (
                "team-reg",
                false,
                Some(true),
                Some(ago(550)),
                Some(LaunchedVerdict::Success),
            ),
            ("launch_solo_idle", false, None, None, None),
            ("launch_solo_failed_only", false, None, None, None),
        ]
    );

    // Stop / close at ago(100): exec marks provisional launches Failed and stamps Ended.
    append(
        100,
        hook_ev(
            "s_c_coder",
            "coder",
            "launch_c_coder",
            &team_c_tree,
            crate::agents::LifecycleSignal::Ended,
        ),
    );
    append(
        100,
        launch_ev(
            "launch_c_rev",
            "reviewer",
            "launch_c_rev",
            "failed",
            Some("tmux:%2"),
            &team_c_tree,
            Some(("forge", "team-c")),
            Some(&launcher_link),
        ),
    );
    append(
        99,
        hook_ev(
            "launch_c_rev",
            "reviewer",
            "launch_c_rev",
            &team_c_tree,
            crate::agents::LifecycleSignal::Ended,
        ),
    );
    append(
        100,
        hook_ev(
            "s_r_coder",
            "coder-r",
            "launch_r_coder",
            &team_reg_tree,
            crate::agents::LifecycleSignal::Ended,
        ),
    );
    append(
        100,
        hook_ev(
            "s_r_rev",
            "reviewer-r",
            "launch_r_rev",
            &team_reg_tree,
            crate::agents::LifecycleSignal::Ended,
        ),
    );
    append(
        100,
        launch_ev(
            "launch_solo_idle",
            "solo-idle",
            "launch_solo_idle",
            "failed",
            Some("tmux:%5"),
            &solo_cwd,
            None,
            Some(&launcher_link),
        ),
    );
    append(
        99,
        hook_ev(
            "launch_solo_idle",
            "solo-idle",
            "launch_solo_idle",
            &solo_cwd,
            crate::agents::LifecycleSignal::Ended,
        ),
    );
    append(
        100,
        launch_ev(
            "launch_solo_failed_only",
            "solo-failed",
            "launch_solo_failed_only",
            "failed",
            Some("tmux:%6"),
            &solo_cwd,
            None,
            Some(&launcher_link),
        ),
    );

    let audit_after = crate::store::runtime::audit_projection(&state).unwrap();
    // Confirm the store projection stamps `status: Failed` and `finished_at: Some(ago(100))`
    // onto provisional rows whose launch failed without ever starting a turn.
    for id in [
        "launch_c_rev",
        "launch_solo_idle",
        "launch_solo_failed_only",
    ] {
        let row = audit_after
            .agents
            .iter()
            .find(|agent| agent.agent_id == id)
            .unwrap_or_else(|| panic!("missing projected row {id}"));
        assert!(row.agent_id.is_provisional());
        assert_eq!(row.status, AgentStatus::Failed);
        assert_eq!(row.finished_at, Some(ago(100)));
        assert_eq!(row.last_prompt_at, None);
        assert_eq!(row.turn_ended_at, None);
    }

    // Pass 2 (after stop): team-c keeps ago(580), team-reg keeps ago(550), and both solos
    // finish at their own close/failure instant rather than registration.
    let pass2 = collect_for_tests(&audit_after.agents, &root, &runtime, &pass1);
    assert_eq!(
        summarize(&pass2),
        [
            (
                "team-c",
                true,
                Some(true),
                Some(ago(580)),
                Some(LaunchedVerdict::Success),
            ),
            (
                "team-reg",
                true,
                Some(true),
                Some(ago(550)),
                Some(LaunchedVerdict::Success),
            ),
            (
                "launch_solo_idle",
                true,
                None,
                Some(ago(99)),
                Some(LaunchedVerdict::Failed),
            ),
            (
                "launch_solo_failed_only",
                true,
                None,
                Some(ago(100)),
                Some(LaunchedVerdict::Failed),
            ),
        ]
    );
}

/// A solo launched entry carries its launch holder's provider kind from its provisional
/// `starting` row through live and closed states (ignoring a failed unbound swap
/// reservation), while a team entry carries no provider kind.
#[test]
fn launched_entry_carries_provider_kind_from_starting_through_close_and_none_for_team() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = room_dirs(dir.path());
    let starting_codex = AgentState {
        kind: AgentKind::new_unchecked("codex"),
        status: AgentStatus::Running,
        turn_started_at: Some(ago(500)),
        ..peer("launch_starting", "lead", 500)
    };
    assert!(starting_codex.agent_id.is_provisional());
    let live_gemini = AgentState {
        kind: AgentKind::new_unchecked("gemini"),
        profile: Some("reviewer".to_owned()),
        ..peer("live-gemini", "lead", 400)
    };
    let closed_claude = ended(peer("closed-claude", "lead", 300), 60);
    // Swapped solo: standing holder is claude; a newer failed unbound swap reservation on
    // codex must not shadow its provider kind.
    let standing = AgentState {
        launch_id: Some("swap-launch".into()),
        epoch: 1,
        ..peer("swap-standing", "lead", 250)
    };
    let failed_reservation = AgentState {
        launch_id: Some("swap-launch".into()),
        kind: AgentKind::new_unchecked("codex"),
        epoch: 2,
        status: AgentStatus::Failed,
        ..ended(peer("launch_swap_fail", "lead", 240), 230)
    };
    let team_a = seat("team-a", "lead", 200);
    let team_b = AgentState {
        kind: AgentKind::new_unchecked("codex"),
        ..seat("team-b", "lead", 190)
    };
    let rows = [
        launcher("lead"),
        starting_codex,
        live_gemini,
        closed_claude,
        standing,
        failed_reservation,
        team_a,
        team_b,
    ];
    let entries = pass(&rows, &root, &runtime);
    let summary: Vec<_> = entries
        .iter()
        .map(|entry| {
            (
                entry
                    .lane
                    .clone()
                    .unwrap_or_else(|| entry.launches[0].clone()),
                entry.closed,
                entry.begun,
                entry
                    .kind
                    .as_ref()
                    .map(AgentKind::as_str)
                    .map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "launch_starting-launch".to_owned(),
                false,
                false,
                Some("codex".to_owned()),
            ),
            (
                "live-gemini-launch".to_owned(),
                false,
                true,
                Some("gemini".to_owned()),
            ),
            (
                "closed-claude-launch".to_owned(),
                true,
                true,
                Some("claude".to_owned()),
            ),
            (
                "swap-launch".to_owned(),
                false,
                true,
                Some("claude".to_owned()),
            ),
            ("feat".to_owned(), false, true, None),
        ]
    );
}
