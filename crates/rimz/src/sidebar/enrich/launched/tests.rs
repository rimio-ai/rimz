use std::path::Path;

use jiff::{SignedDuration, Timestamp};

use super::*;
use crate::agents::{AgentState, AgentStatus, KeptVerdict, LaunchedBy, TurnPhase};
use crate::ids::{AgentKind, WorkspaceId};
use crate::sidebar::refresh::launched::LaunchedFacts;
use crate::sidebar::test_support::{activity_row, pane, root_agent, worktree_group};
use crate::store::snapshot::{
    BookingPr, BookingStarts, LaunchedVerdict, SidebarLaunched, SidebarPipeline, SidebarRow,
};

fn now() -> Timestamp {
    "2026-11-26T12:00:00Z".parse().unwrap()
}

fn ago(secs: i64) -> Timestamp {
    now() - SignedDuration::from_secs(secs)
}

fn agent(id: &str) -> AgentState {
    AgentState {
        launch_id: Some(id.into()),
        registered_at: Some(ago(3_600)),
        ..root_agent("claude", id, None)
    }
}

fn row(agent: &AgentState, pane_at: usize) -> SidebarRow {
    let mut row = activity_row(true, Some(agent.status), now(), Path::new("/w"));
    row.id = agent.agent_id.to_string();
    row.name = agent.kind.to_string();
    row.pane = Some(pane(&format!("terminal_{pane_at}"), "claude", "/w"));
    if let Some(card) = row.as_agent_mut() {
        card.phase = agent.phase;
        card.description = agent.description.clone();
        card.user_turn_started_at = agent.user_turn_started_at;
        card.compacting = agent.is_compacting(now());
    }
    row
}

/// A fold holding `agents`, each with a row in one group unless it has ended.
fn snapshot(agents: Vec<AgentState>) -> SidebarSnapshot {
    let rows = agents
        .iter()
        .enumerate()
        .filter(|(_, agent)| agent.ended_at.is_none())
        .map(|(index, agent)| row(agent, index))
        .collect();
    let mut snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(Path::new("/w")),
        agents,
        now(),
    );
    snapshot.worktree_groups = vec![worktree_group(Path::new("/w"), rows)].into();
    snapshot
}

fn link(id: &str) -> LaunchedBy {
    LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: id.into(),
    }
}

fn facts(launcher: &str, starts: BookingStarts, launches: &[&str]) -> LaunchedFacts {
    let kind =
        matches!(starts, BookingStarts::Profile(_)).then(|| AgentKind::new_unchecked("claude"));
    LaunchedFacts {
        launched_by: link(launcher),
        starts,
        kind,
        lane: None,
        description: None,
        leader: None,
        team: None,
        launches: launches.iter().map(|id| (*id).to_owned()).collect(),
        at: ago(600),
        closed: false,
        begun: false,
        finished_at: None,
        team_done: None,
        verdict: None,
        reopen_session: None,
        branch: None,
        pr: BookingPr::Unread,
    }
}

fn coder() -> BookingStarts {
    BookingStarts::Profile("coder".to_owned())
}

fn cache(launched: Vec<LaunchedFacts>) -> LaunchedCache {
    LaunchedCache {
        version: 3,
        launched,
    }
}

/// Each agent row's launched entries, by session id.
fn on_cards(
    snapshot: &SidebarSnapshot,
) -> std::collections::BTreeMap<String, Vec<SidebarLaunched>> {
    snapshot.worktree_groups[0]
        .rows
        .iter()
        .filter_map(|row| Some((row.id.clone(), row.as_agent()?.launched.clone())))
        .filter(|(_, launched)| !launched.is_empty())
        .collect()
}

/// A running peer, a team whose seats are alive, and a peer that ended land on their
/// launcher's card in cache order: the live ones with their status and the pane a click
/// focuses, the ended one with nothing alive and its end.
#[test]
fn launched_entries_land_on_the_launchers_card_with_what_they_have_alive() {
    let peer = AgentState {
        status: AgentStatus::Waiting,
        description: Some("store refactor".to_owned()),
        ..agent("peer")
    };
    let seat = |id: &str| AgentState {
        team: Some("forge".to_owned()),
        ..agent(id)
    };
    let mut fold = snapshot(vec![agent("lead"), peer, seat("seat-a"), seat("seat-b")]);
    let ended = LaunchedFacts {
        finished_at: Some(ago(60)),
        ..facts("lead", coder(), &["gone"])
    };
    attach(
        &mut fold,
        &cache(vec![
            facts("lead", coder(), &["peer"]),
            facts(
                "lead",
                BookingStarts::Team("forge".to_owned()),
                &["seat-a", "seat-b"],
            ),
            ended,
            facts("nobody", coder(), &["peer"]),
        ]),
    );
    let cards = on_cards(&fold);
    assert_eq!(cards.keys().collect::<Vec<_>>(), ["lead"]);
    let launched = &cards["lead"];
    assert_eq!(launched.len(), 3);
    let live = launched[0].live.as_ref().expect("the peer is alive");
    assert_eq!(live.status, AgentStatus::Waiting);
    assert_eq!(live.description.as_deref(), Some("store refactor"));
    assert_eq!(
        launched[0].live_pane().map(ToString::to_string),
        fold.worktree_groups[0].rows[1]
            .pane
            .as_ref()
            .map(|pane| pane.pane_id.to_string())
    );
    assert!(launched[1].live.is_some(), "the team's seats are alive");
    assert!(launched[1].live.as_ref().unwrap().description.is_none());
    assert!(launched[2].is_finished());
    assert_eq!(launched[2].finished_at, Some(ago(60)));
}

#[test]
fn a_launched_entry_follows_its_launcher_across_a_swap() {
    let replaced = agent("lead");
    let holder = AgentState {
        launch_id: Some("lead".into()),
        epoch: 1,
        ..agent("swapped")
    };
    let mut fold = snapshot(vec![replaced, holder, agent("peer")]);
    attach(&mut fold, &cache(vec![facts("lead", coder(), &["peer"])]));
    assert_eq!(
        on_cards(&fold).keys().collect::<Vec<_>>(),
        ["swapped"],
        "the holder at the next epoch carries the entry; the replaced row does not"
    );
}

/// A successor copies its predecessor's link: an entry naming the card's own launch never
/// lists on that card.
#[test]
fn a_card_never_lists_its_own_launch() {
    let mut fold = snapshot(vec![agent("lead"), agent("peer")]);
    attach(&mut fold, &cache(vec![facts("peer", coder(), &["peer"])]));
    assert!(on_cards(&fold).is_empty());
}

/// With no seat asking, a team entry focuses the seat holding its configured leader role,
/// as `rimz teams focus` does, not its first seat; it carries its team instance.
#[test]
fn a_team_entry_focuses_its_leader_seat() {
    let seat = |id: &str, role: &str| AgentState {
        team: Some("forge".to_owned()),
        role: Some(role.to_owned()),
        ..agent(id)
    };
    let mut fold = snapshot(vec![
        agent("lead"),
        seat("seat-a", "coder"),
        seat("seat-b", "reviewer"),
    ]);
    let instance: crate::ids::TeamInstanceId = "forge#external".parse().unwrap();
    attach(
        &mut fold,
        &cache(vec![LaunchedFacts {
            leader: Some("reviewer".to_owned()),
            team: Some(instance.clone()),
            ..facts(
                "lead",
                BookingStarts::Team("forge".to_owned()),
                &["seat-a", "seat-b"],
            )
        }]),
    );
    let launched = &on_cards(&fold)["lead"][0];
    assert_eq!(
        launched.live_pane().map(ToString::to_string),
        fold.worktree_groups[0].rows[2]
            .pane
            .as_ref()
            .map(|pane| pane.pane_id.to_string())
    );
    assert_eq!(launched.team, Some(instance));
}

/// A seat the lane read alive whose card has not landed yet reads starting, not finished;
/// one that left the fold's rows since the lane's pass reads finished.
#[test]
fn a_launch_whose_card_has_not_landed_reads_starting() {
    let mut fold = snapshot(vec![agent("lead"), agent("fresh")]);
    let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
    std::sync::Arc::make_mut(&mut groups[0].rows).retain(|row| row.id != "fresh");
    attach(
        &mut fold,
        &cache(vec![
            facts("lead", coder(), &["fresh"]),
            facts("lead", coder(), &["left"]),
        ]),
    );
    let launched = &on_cards(&fold)["lead"];
    assert!(launched[0].live.is_none());
    assert!(launched[0].starting && !launched[0].is_finished());
    assert!(!launched[1].starting && launched[1].is_finished());
}

/// An entry the launcher no longer holds leaves its card.
#[test]
fn a_card_drops_an_entry_the_cache_no_longer_holds() {
    let mut fold = snapshot(vec![agent("lead"), agent("peer")]);
    attach(&mut fold, &cache(vec![facts("lead", coder(), &["peer"])]));
    assert_eq!(on_cards(&fold)["lead"].len(), 1);
    attach(&mut fold, &cache(Vec::new()));
    assert!(on_cards(&fold).is_empty());
}

fn resting_peer(id: &str, status: AgentStatus, finished_secs_ago: i64) -> AgentState {
    AgentState {
        status,
        finished_at: Some(ago(finished_secs_ago)),
        turn_ended_at: Some(ago(finished_secs_ago)),
        last_prompt_at: Some(ago(finished_secs_ago + 60)),
        ..agent(id)
    }
}

/// Round, finish-instant, verdict, and reopen-session rules across working, starting,
/// resting, resumed, closed, and end-stampless entries, plus a launcher with no turn start.
#[test]
fn finished_and_round_rules_for_closed_live_starting_and_resumed_entries() {
    let lead = AgentState {
        user_turn_started_at: Some(ago(100)),
        ..agent("lead")
    };
    let working = AgentState {
        status: AgentStatus::Running,
        ..agent("working")
    };
    let parked = AgentState {
        status: AgentStatus::Success,
        phase: TurnPhase::Parked,
        finished_at: Some(ago(300)),
        ..agent("parked")
    };
    let compacting = AgentState {
        status: AgentStatus::Success,
        finished_at: Some(ago(300)),
        compacting_since: Some(ago(5)),
        ..agent("compacting")
    };
    let never_started = AgentState {
        status: AgentStatus::Idle,
        ..agent("never-started")
    };
    let stalled = AgentState {
        status: AgentStatus::Running,
        last_prompt_at: Some(ago(500)),
        ..agent("stalled")
    };
    let looping = AgentState {
        status: AgentStatus::Running,
        last_prompt_at: Some(ago(500)),
        ..agent("looping")
    };
    let rest_prior = resting_peer("rest-prior", AgentStatus::Success, 200);
    let rest_current = resting_peer("rest-current", AgentStatus::Success, 50);
    let rest_tie = resting_peer("rest-tie", AgentStatus::Failed, 100);
    let rest_kept = AgentState {
        status: AgentStatus::Idle,
        kept_verdict: Some(KeptVerdict {
            status: AgentStatus::Success,
            finished_at: Some(ago(180)),
        }),
        ..agent("rest-kept")
    };
    let fresh_starting = agent("fresh-starting");
    let mut fold = snapshot(vec![
        lead,
        working,
        parked,
        compacting,
        never_started,
        stalled,
        looping,
        rest_prior,
        rest_current,
        rest_tie,
        rest_kept,
        fresh_starting,
    ]);
    // Remove `fresh-starting`'s card so it reads starting, and project `stalled` (no error
    // label) and `looping` (with `loop: …` label) to `Failed` matching `walk_rungs`.
    {
        let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
        let rows = std::sync::Arc::make_mut(&mut groups[0].rows);
        rows.retain(|row| row.id != "fresh-starting");
        let stalled_card = rows
            .iter_mut()
            .find(|row| row.id == "stalled")
            .unwrap()
            .as_agent_mut()
            .unwrap();
        stalled_card.status = AgentStatus::Failed;
        let looping_card = rows
            .iter_mut()
            .find(|row| row.id == "looping")
            .unwrap()
            .as_agent_mut()
            .unwrap();
        looping_card.status = AgentStatus::Failed;
        looping_card.turn_error_label = Some("loop: bash ×20".to_owned());
    }

    let entries = vec![
        facts("lead", coder(), &["working"]),
        facts("lead", coder(), &["parked"]),
        facts("lead", coder(), &["compacting"]),
        facts("lead", coder(), &["never-started"]),
        facts("lead", coder(), &["stalled"]),
        facts("lead", coder(), &["looping"]),
        facts("lead", coder(), &["fresh-starting"]),
        // Live row whose stale cache entry still carried closed verdict and reopen id:
        // live entries carry neither.
        LaunchedFacts {
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: Some("rest-prior".into()),
            ..facts("lead", coder(), &["rest-prior"])
        },
        facts("lead", coder(), &["rest-current"]),
        facts("lead", coder(), &["rest-tie"]),
        facts("lead", coder(), &["rest-kept"]),
        LaunchedFacts {
            finished_at: Some(ago(250)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: Some("closed-prior".into()),
            ..facts("lead", coder(), &["closed-prior"])
        },
        LaunchedFacts {
            finished_at: Some(ago(40)),
            verdict: Some(LaunchedVerdict::Failed),
            reopen_session: None,
            ..facts("lead", coder(), &["closed-current"])
        },
        // No finish stamp: closed before the lane published a finish; stays current even
        // when launched before the launcher's latest user prompt.
        LaunchedFacts {
            at: ago(300),
            finished_at: None,
            ..facts("lead", coder(), &["unstamped-prior"])
        },
        LaunchedFacts {
            at: ago(50),
            finished_at: None,
            ..facts("lead", coder(), &["unstamped-current"])
        },
    ];
    attach(&mut fold, &cache(entries.clone()));

    let summary = |fold: &SidebarSnapshot| -> Vec<_> {
        on_cards(fold)["lead"]
            .iter()
            .map(|entry| {
                (
                    entry.launches[0].clone(),
                    entry.is_finished(),
                    entry.finished_at,
                    entry.prior_turn,
                    entry.verdict,
                    entry.reopen_session.as_deref().map(ToOwned::to_owned),
                )
            })
            .collect()
    };
    assert_eq!(
        summary(&fold),
        [
            ("working".into(), false, None, false, None, None),
            ("parked".into(), false, None, false, None, None),
            ("compacting".into(), false, None, false, None, None),
            ("never-started".into(), false, None, false, None, None),
            ("stalled".into(), false, None, false, None, None),
            ("looping".into(), false, None, false, None, None),
            ("fresh-starting".into(), false, None, false, None, None),
            ("rest-prior".into(), true, Some(ago(200)), true, None, None),
            (
                "rest-current".into(),
                true,
                Some(ago(50)),
                false,
                None,
                None
            ),
            ("rest-tie".into(), true, Some(ago(100)), false, None, None),
            ("rest-kept".into(), true, Some(ago(180)), true, None, None),
            (
                "closed-prior".into(),
                true,
                Some(ago(250)),
                true,
                Some(LaunchedVerdict::Success),
                Some("closed-prior".into()),
            ),
            (
                "closed-current".into(),
                true,
                Some(ago(40)),
                false,
                Some(LaunchedVerdict::Failed),
                None,
            ),
            ("unstamped-prior".into(), true, None, false, None, None),
            ("unstamped-current".into(), true, None, false, None, None),
        ]
    );

    // An entry that rested in an earlier round returns to the current round once it works
    // again.
    {
        let agents = std::sync::Arc::make_mut(&mut fold.agents);
        let resumed = agents
            .iter_mut()
            .find(|a| a.agent_id == "rest-prior")
            .unwrap();
        resumed.status = AgentStatus::Running;
        resumed.finished_at = None;
        let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
        let rows = std::sync::Arc::make_mut(&mut groups[0].rows);
        rows.iter_mut()
            .find(|row| row.id == "rest-prior")
            .unwrap()
            .as_agent_mut()
            .unwrap()
            .status = AgentStatus::Running;
    }
    attach(&mut fold, &cache(entries.clone()));
    let resumed_entry = on_cards(&fold)["lead"]
        .iter()
        .find(|entry| entry.launches[0] == "rest-prior")
        .unwrap()
        .clone();
    assert!(
        !resumed_entry.is_finished()
            && resumed_entry.finished_at.is_none()
            && !resumed_entry.prior_turn,
        "resumed entry returns to current round: {resumed_entry:?}"
    );

    // A launching card with no `user_turn_started_at` puts nothing in an earlier round.
    {
        let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
        let rows = std::sync::Arc::make_mut(&mut groups[0].rows);
        rows[0].as_agent_mut().unwrap().user_turn_started_at = None;
    }
    attach(&mut fold, &cache(entries));
    let any_prior = on_cards(&fold)["lead"].iter().any(|entry| entry.prior_turn);
    assert!(!any_prior, "no user_turn_started_at puts nothing prior");
}

/// A live team is finished only when every live seat is at rest AND its board reads `Done`,
/// using the latest rest instant across its seats; a team resting mid-pipeline stays
/// working, and a done team whose seat resumes work returns to the current round.
#[test]
fn live_team_is_finished_only_when_every_member_rests_and_board_is_done() {
    let lead = AgentState {
        user_turn_started_at: Some(ago(100)),
        ..agent("lead")
    };
    let seat = |id: &str, status: AgentStatus, finished_secs_ago: Option<i64>| AgentState {
        team: Some("forge".to_owned()),
        status,
        finished_at: finished_secs_ago.map(ago),
        turn_ended_at: finished_secs_ago.map(ago),
        last_prompt_at: finished_secs_ago.map(|s| ago(s + 60)),
        ..agent(id)
    };
    let team_facts = cache(vec![LaunchedFacts {
        team: Some("forge#external".parse().unwrap()),
        ..facts(
            "lead",
            BookingStarts::Team("forge".to_owned()),
            &["seat-a", "seat-b"],
        )
    }]);
    let set_board = |fold: &mut SidebarSnapshot, stage: &str, done_at: Option<Timestamp>| {
        let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
        groups[0].pipeline = Some(SidebarPipeline {
            stages: vec!["Build".to_owned()],
            stage: stage.to_owned(),
            owner: None,
            started_at: Some(ago(600)),
            stage_started_at: None,
            stage_prior_secs: 0,
            visited: std::collections::BTreeSet::new(),
            done_at,
        });
    };

    // Mid-pipeline: both seats rest, board is at Build -> stays working.
    let mut mid = snapshot(vec![
        lead.clone(),
        seat("seat-a", AgentStatus::Success, Some(300)),
        seat("seat-b", AgentStatus::Success, Some(200)),
    ]);
    set_board(&mut mid, "Build", None);
    attach(&mut mid, &team_facts);

    // Done board, but one seat is still working -> stays working.
    let mut one_working = snapshot(vec![
        lead.clone(),
        seat("seat-a", AgentStatus::Success, Some(300)),
        seat("seat-b", AgentStatus::Running, None),
    ]);
    set_board(&mut one_working, "Done", Some(ago(200)));
    attach(&mut one_working, &team_facts);

    // Done board, both seats rest before user_turn_started_at -> finished at latest rest,
    // prior_turn = true.
    let mut done_prior = snapshot(vec![
        lead.clone(),
        seat("seat-a", AgentStatus::Success, Some(300)),
        seat("seat-b", AgentStatus::Success, Some(200)),
    ]);
    set_board(&mut done_prior, "Done", Some(ago(200)));
    attach(&mut done_prior, &team_facts);

    // Done board, latest seat rested after user_turn_started_at -> finished at latest rest,
    // prior_turn = false.
    let mut done_current = snapshot(vec![
        lead.clone(),
        seat("seat-a", AgentStatus::Success, Some(300)),
        seat("seat-b", AgentStatus::Success, Some(50)),
    ]);
    set_board(&mut done_current, "Done", Some(ago(50)));
    attach(&mut done_current, &team_facts);

    // Done board, one prompted resting seat and one live never-started seat: the
    // never-started seat does not hold back the team, and the join's finish instant equals
    // the lane's for the same rows.
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = lane_runtime(dir.path());
    let done_tree = dir.path().join("team-never-started");
    std::fs::create_dir_all(&done_tree).unwrap();
    write_board(&done_tree, "Done");
    let done_lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        done_tree.display().to_string(),
    ));
    let resting_seat = AgentState {
        launched_by: Some(link("lead")),
        lane: done_lane.clone(),
        worktree_path: Some(done_tree.display().to_string()),
        ..seat("seat-a", AgentStatus::Success, Some(200))
    };
    let never_started_seat = AgentState {
        launched_by: Some(link("lead")),
        lane: done_lane,
        worktree_path: Some(done_tree.display().to_string()),
        ..seat("seat-b", AgentStatus::Idle, None)
    };
    let lane_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[
            lead.clone(),
            resting_seat.clone(),
            never_started_seat.clone(),
        ],
        &root,
        &runtime,
        &LaunchedCache::default(),
    );
    let mut done_with_never_started = snapshot(vec![lead, resting_seat, never_started_seat]);
    set_board(&mut done_with_never_started, "Done", Some(ago(200)));
    attach(&mut done_with_never_started, &lane_cache);
    assert_eq!(
        on_cards(&done_with_never_started)["lead"][0].finished_at,
        lane_cache.launched[0].finished_at,
        "join finish instant must equal the lane's for the same rows"
    );

    let read = |fold: &SidebarSnapshot| {
        let entry = &on_cards(fold)["lead"][0];
        (entry.is_finished(), entry.finished_at, entry.prior_turn)
    };
    assert_eq!(
        [
            ("mid", read(&mid)),
            ("one_working", read(&one_working)),
            ("done_prior", read(&done_prior)),
            ("done_current", read(&done_current)),
            ("done_with_never_started", read(&done_with_never_started)),
        ],
        [
            ("mid", (false, None, false)),
            ("one_working", (false, None, false)),
            ("done_prior", (true, Some(ago(200)), true)),
            ("done_current", (true, Some(ago(50)), false)),
            ("done_with_never_started", (true, Some(ago(200)), true)),
        ]
    );
}

/// A harness-delivered prompt advances `turn_started_at` without moving
/// `user_turn_started_at` (proved by
/// `store::snapshot::project::tests::subagents::harness_prompt_keeps_finished_children_listed`),
/// so it moves no launched entry to an earlier round; a subsequent user prompt does.
#[test]
fn harness_delivered_prompt_to_launcher_moves_no_entry() {
    let lead = AgentState {
        user_turn_started_at: Some(ago(400)),
        turn_started_at: Some(ago(50)),
        last_prompt_at: Some(ago(50)),
        ..agent("lead")
    };
    let mut fold = snapshot(vec![lead]);
    let entry = cache(vec![LaunchedFacts {
        finished_at: Some(ago(200)),
        ..facts("lead", coder(), &["peer"])
    }]);
    attach(&mut fold, &entry);
    assert!(
        !on_cards(&fold)["lead"][0].prior_turn,
        "harness-delivered turn_started_at past the peer's end leaves prior_turn false"
    );
    let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
    let rows = std::sync::Arc::make_mut(&mut groups[0].rows);
    rows[0].as_agent_mut().unwrap().user_turn_started_at = Some(ago(30));
    attach(&mut fold, &entry);
    assert!(
        on_cards(&fold)["lead"][0].prior_turn,
        "a user prompt past the peer's end moves it to an earlier round"
    );
}

fn lane_runtime(dir: &Path) -> (std::path::PathBuf, crate::RuntimePaths) {
    let root = dir.join("project");
    std::fs::create_dir_all(&root).unwrap();
    let runtime = crate::RuntimePaths::under(WorkspaceId::from_project_root(&root), dir).unwrap();
    runtime.ensure_dirs().unwrap();
    (root, runtime)
}

fn write_board(checkout: &Path, stage: &str) {
    let path = crate::harness::scratch::board_path(checkout);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("Stage: {stage}\n")).unwrap();
}

/// Closing the pane of a resting solo agent across a launcher user prompt moves none of
/// its finish instant, frozen runtime, or earlier-round status; reopening it at idle and
/// closing it again without a new turn keeps the same finish instant, and a finish stamp
/// past the close clamps to the close.
#[test]
fn closing_resting_solo_across_launcher_prompt_keeps_finish_round_and_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = lane_runtime(dir.path());
    let lead = AgentState {
        user_turn_started_at: Some(ago(100)),
        ..agent("lead")
    };
    let live_resting = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(600)),
        profile: Some("worker".to_owned()),
        ..resting_peer("solo", AgentStatus::Success, 200)
    };
    let live_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), live_resting.clone()],
        &root,
        &runtime,
        &LaunchedCache::default(),
    );
    let mut live_fold = snapshot(vec![lead.clone(), live_resting.clone()]);
    attach(&mut live_fold, &live_cache);
    let while_open = on_cards(&live_fold)["lead"][0].clone();

    // Pane closes at ago(10), AFTER the launcher's prompt at ago(100).
    let closed_row = AgentState {
        ended_at: Some(ago(10)),
        ..live_resting.clone()
    };
    let closed_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), closed_row],
        &root,
        &runtime,
        &live_cache,
    );
    let mut closed_fold = snapshot(vec![lead.clone()]);
    attach(&mut closed_fold, &closed_cache);
    let after_close = on_cards(&closed_fold)["lead"][0].clone();

    // Reopened at Idle with kept_verdict (the fold shape `project::kept_verdict` writes on
    // `Registered`), then closed again at ago(5) without starting a new turn.
    let reopened_row = AgentState {
        status: AgentStatus::Idle,
        finished_at: None,
        ended_at: None,
        turn_started_at: Some(ago(8)),
        kept_verdict: Some(KeptVerdict {
            status: AgentStatus::Success,
            finished_at: Some(ago(200)),
        }),
        ..live_resting.clone()
    };
    let reopened_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), reopened_row.clone()],
        &root,
        &runtime,
        &closed_cache,
    );
    let mut reopened_fold = snapshot(vec![lead.clone(), reopened_row.clone()]);
    attach(&mut reopened_fold, &reopened_cache);
    let after_reopen = on_cards(&reopened_fold)["lead"][0].clone();

    let reclosed_row = AgentState {
        ended_at: Some(ago(5)),
        ..reopened_row
    };
    let reclosed_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), reclosed_row],
        &root,
        &runtime,
        &reopened_cache,
    );
    let mut reclosed_fold = snapshot(vec![lead.clone()]);
    attach(&mut reclosed_fold, &reclosed_cache);
    let after_reclose = on_cards(&reclosed_fold)["lead"][0].clone();

    // Clock skew: a finish stamp later than `ended_at` clamps to `ended_at`.
    let skewed_row = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(600)),
        status: AgentStatus::Success,
        finished_at: Some(ago(10)),
        ended_at: Some(ago(50)),
        ..agent("skewed")
    };
    let skewed_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), skewed_row],
        &root,
        &runtime,
        &LaunchedCache::default(),
    );
    let mut skewed_fold = snapshot(vec![lead]);
    attach(&mut skewed_fold, &skewed_cache);
    let skewed = on_cards(&skewed_fold)["lead"][0].clone();

    let runtime_secs = |entry: &SidebarLaunched| {
        entry
            .finished_at
            .map(|end| end.as_second() - entry.at.as_second())
    };
    let summarize = |entry: &SidebarLaunched| {
        (
            entry.finished_at,
            runtime_secs(entry),
            entry.prior_turn,
            entry.verdict,
        )
    };
    assert_eq!(
        [
            ("open", summarize(&while_open)),
            ("closed", summarize(&after_close)),
            ("reopened", summarize(&after_reopen)),
            ("reclosed", summarize(&after_reclose)),
            ("skewed", summarize(&skewed)),
        ],
        [
            ("open", (Some(ago(200)), Some(400), true, None)),
            (
                "closed",
                (
                    Some(ago(200)),
                    Some(400),
                    true,
                    Some(LaunchedVerdict::Success)
                )
            ),
            ("reopened", (Some(ago(200)), Some(400), true, None)),
            (
                "reclosed",
                (
                    Some(ago(200)),
                    Some(400),
                    true,
                    Some(LaunchedVerdict::Success)
                )
            ),
            (
                "skewed",
                (
                    Some(ago(50)),
                    Some(550),
                    false,
                    Some(LaunchedVerdict::Success)
                )
            ),
        ]
    );
}

/// Mid-turn solo closes finish at their end; a `Done` team (even when its checkout is
/// removed on close) finishes at the latest rest instant of its rows with `Success`; a
/// team short of `Done` (or reopened out of `Done`) finishes at its end with no verdict.
#[test]
fn mid_turn_close_and_team_finish_instants_follow_rest_and_done_rules() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = lane_runtime(dir.path());
    let done_tree = dir.path().join("team-done");
    let build_tree = dir.path().join("team-build");
    let reopened_tree = dir.path().join("team-reopened");
    for tree in [&done_tree, &build_tree, &reopened_tree] {
        std::fs::create_dir_all(tree).unwrap();
    }
    write_board(&done_tree, "Done");
    write_board(&build_tree, "Build");
    write_board(&reopened_tree, "Done");

    let lead = AgentState {
        user_turn_started_at: Some(ago(100)),
        ..agent("lead")
    };
    let team_seat = |id: &str, tree: &Path, rest_ago: i64| AgentState {
        launched_by: Some(link("lead")),
        team: Some("forge".to_owned()),
        lane: Some(crate::ids::Lane::own(
            crate::ids::LaneHome::Worktree,
            tree.display().to_string(),
        )),
        worktree_path: Some(tree.display().to_string()),
        registered_at: Some(ago(600)),
        ..resting_peer(id, AgentStatus::Success, rest_ago)
    };

    // Pass 1 while teams are alive so the lane sees Done on done_tree and reopened_tree.
    let done_a = team_seat("done-a", &done_tree, 300);
    let done_b = team_seat("done-b", &done_tree, 150);
    let build_a = team_seat("build-a", &build_tree, 300);
    let build_b = team_seat("build-b", &build_tree, 150);
    let reopened_a = team_seat("reopen-a", &reopened_tree, 300);
    let pass1 = crate::sidebar::refresh::launched::collect_for_tests(
        &[
            lead.clone(),
            done_a.clone(),
            done_b.clone(),
            build_a.clone(),
            build_b.clone(),
            reopened_a.clone(),
        ],
        &root,
        &runtime,
        &LaunchedCache::default(),
    );

    // Reopen `reopened_tree` back to Build while alive.
    write_board(&reopened_tree, "Build");
    let pass2 = crate::sidebar::refresh::launched::collect_for_tests(
        &[
            lead.clone(),
            done_a.clone(),
            done_b.clone(),
            build_a.clone(),
            build_b.clone(),
            reopened_a.clone(),
        ],
        &root,
        &runtime,
        &pass1,
    );

    // Close all entries at ago(20) (after launcher prompt at ago(100)) and remove the
    // checkouts of done_tree and reopened_tree before the next lane pass.
    std::fs::remove_dir_all(&done_tree).unwrap();
    std::fs::remove_dir_all(&reopened_tree).unwrap();
    let close_at = |row: AgentState, secs: i64| AgentState {
        ended_at: Some(ago(secs)),
        ..row
    };
    let mid_turn_failed = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(600)),
        status: AgentStatus::Failed,
        last_prompt_at: Some(ago(250)),
        finished_at: Some(ago(20)),
        ended_at: Some(ago(20)),
        ..agent("mid-failed")
    };
    let mid_turn_reaped = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(600)),
        status: AgentStatus::Idle,
        last_prompt_at: Some(ago(250)),
        finished_at: None,
        turn_ended_at: None,
        ended_at: Some(ago(20)),
        ..agent("mid-reaped")
    };
    let closed_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[
            lead.clone(),
            mid_turn_failed,
            mid_turn_reaped,
            close_at(done_a, 20),
            close_at(done_b, 20),
            close_at(build_a, 20),
            close_at(build_b, 20),
            close_at(reopened_a, 20),
        ],
        &root,
        &runtime,
        &pass2,
    );
    let mut fold = snapshot(vec![lead]);
    attach(&mut fold, &closed_cache);

    let summary: Vec<_> = on_cards(&fold)["lead"]
        .iter()
        .map(|entry| {
            (
                entry
                    .lane
                    .clone()
                    .unwrap_or_else(|| entry.launches[0].clone()),
                entry.finished_at,
                entry.prior_turn,
                entry.verdict,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "mid-failed".to_owned(),
                Some(ago(20)),
                false,
                Some(LaunchedVerdict::Failed),
            ),
            ("mid-reaped".to_owned(), Some(ago(20)), false, None),
            (
                "team-done".to_owned(),
                Some(ago(150)),
                true,
                Some(LaunchedVerdict::Success),
            ),
            ("team-build".to_owned(), Some(ago(20)), false, None),
            ("team-reopened".to_owned(), Some(ago(20)), false, None),
        ]
    );
}

/// On the very first fold after a resting solo, mid-turn solo, or team closes, whether its
/// card has left the fold while its row is still alive in `snapshot.agents` or its row has
/// already left, the entry reads closed (never flashing `starting`) with its pre-published
/// mark, reopenability, frozen runtime, and round; a freshly registered entry (unbound,
/// pane-bound, or a prompted provisional launch) still reads `starting` while cardless.
#[test]
fn closing_resting_solo_or_done_team_holds_mark_runtime_round_and_reopen_before_next_lane_pass() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = lane_runtime(dir.path());
    let ok_cwd = dir.path().join("ok-cwd");
    let gone_cwd = dir.path().join("gone-cwd");
    let done_tree = dir.path().join("team-done");
    let build_tree = dir.path().join("team-build");
    let probe_tree = dir.path().join("probe");
    for path in [&ok_cwd, &done_tree, &build_tree, &probe_tree] {
        std::fs::create_dir_all(path).unwrap();
    }
    write_board(&done_tree, "Done");
    write_board(&build_tree, "Build");
    write_board(&probe_tree, "Build");

    let lead = AgentState {
        user_turn_started_at: Some(ago(100)),
        ..agent("lead")
    };
    let solo_reopen = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(600)),
        profile: Some("worker".to_owned()),
        pane: Some(pane("tmux:%10", "claude", "/w")),
        worktree_path: Some(ok_cwd.display().to_string()),
        ..resting_peer("solo-reopen", AgentStatus::Success, 200)
    };
    let solo_inert = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(400)),
        profile: Some("worker".to_owned()),
        pane: Some(pane("tmux:%11", "claude", "/w")),
        worktree_path: Some(gone_cwd.display().to_string()),
        ..resting_peer("solo-inert", AgentStatus::Failed, 50)
    };
    let solo_working = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(90)),
        profile: Some("worker".to_owned()),
        status: AgentStatus::Running,
        last_prompt_at: Some(ago(80)),
        pane: Some(pane("tmux:%12", "claude", "/w")),
        worktree_path: Some(ok_cwd.display().to_string()),
        ..agent("solo-working")
    };
    let solo_starting = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(30)),
        profile: Some("worker".to_owned()),
        status: AgentStatus::Idle,
        worktree_path: Some(ok_cwd.display().to_string()),
        ..agent("solo-starting")
    };
    let solo_starting_bound = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(25)),
        profile: Some("worker".to_owned()),
        status: AgentStatus::Idle,
        pane: Some(pane("tmux:%15", "claude", "/w")),
        worktree_path: Some(ok_cwd.display().to_string()),
        ..agent("solo-starting-bound")
    };
    let solo_prompted_starting = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(20)),
        profile: Some("worker".to_owned()),
        status: AgentStatus::Running,
        turn_started_at: Some(ago(20)),
        pane: Some(pane("tmux:%16", "claude", "/w")),
        worktree_path: Some(ok_cwd.display().to_string()),
        ..agent("launch_prompted")
    };
    let team_lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        done_tree.display().to_string(),
    ));
    let team_a = AgentState {
        launched_by: Some(link("lead")),
        team: Some("forge".to_owned()),
        lane: team_lane.clone(),
        pane: Some(pane("tmux:%13", "claude", "/w")),
        worktree_path: Some(probe_tree.display().to_string()),
        registered_at: Some(ago(600)),
        ..resting_peer("team-a", AgentStatus::Success, 300)
    };
    let team_b = AgentState {
        launched_by: Some(link("lead")),
        team: Some("forge".to_owned()),
        lane: team_lane,
        pane: Some(pane("tmux:%14", "claude", "/w")),
        worktree_path: Some(probe_tree.display().to_string()),
        registered_at: Some(ago(550)),
        ..resting_peer("team-b", AgentStatus::Success, 150)
    };
    let build_lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        build_tree.display().to_string(),
    ));
    let build_a = AgentState {
        launched_by: Some(link("lead")),
        team: Some("forge".to_owned()),
        lane: build_lane.clone(),
        status: AgentStatus::Running,
        last_prompt_at: Some(ago(70)),
        pane: Some(pane("tmux:%17", "claude", "/w")),
        worktree_path: Some(probe_tree.display().to_string()),
        registered_at: Some(ago(85)),
        ..agent("build-a")
    };
    let build_b = AgentState {
        launched_by: Some(link("lead")),
        team: Some("forge".to_owned()),
        lane: build_lane,
        status: AgentStatus::Idle,
        pane: Some(pane("tmux:%18", "claude", "/w")),
        worktree_path: Some(probe_tree.display().to_string()),
        registered_at: Some(ago(80)),
        ..agent("build-b")
    };

    // Single lane pass while EVERY entry is still alive.
    let live_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[
            lead.clone(),
            solo_reopen.clone(),
            solo_inert.clone(),
            solo_working.clone(),
            solo_starting.clone(),
            solo_starting_bound.clone(),
            solo_prompted_starting.clone(),
            team_a.clone(),
            team_b.clone(),
            build_a.clone(),
            build_b.clone(),
        ],
        &root,
        &runtime,
        &LaunchedCache::default(),
    );

    // While alive (with fresh launches registered in `agents` but no card landed yet):
    // live entries expose no closed verdict or reopen session, and all three fresh launches
    // (unbound, pane-bound, and prompted provisional) read `starting`.
    let mut live_fold = snapshot(vec![
        lead.clone(),
        solo_reopen,
        solo_inert,
        solo_working,
        solo_starting,
        solo_starting_bound,
        solo_prompted_starting,
        team_a,
        team_b,
        build_a,
        build_b,
    ]);
    {
        let groups = std::sync::Arc::make_mut(&mut live_fold.worktree_groups);
        std::sync::Arc::make_mut(&mut groups[0].rows).retain(|row| {
            !matches!(
                row.id.as_str(),
                "solo-starting" | "solo-starting-bound" | "launch_prompted"
            )
        });
        groups[0].pipeline = Some(SidebarPipeline {
            stages: vec!["Build".to_owned()],
            stage: "Done".to_owned(),
            owner: None,
            started_at: Some(ago(600)),
            stage_started_at: None,
            stage_prior_secs: 0,
            visited: std::collections::BTreeSet::new(),
            done_at: Some(ago(150)),
        });
    }
    attach(&mut live_fold, &live_cache);
    let live_cards = on_cards(&live_fold);
    for id in ["solo-starting", "solo-starting-bound", "launch_prompted"] {
        let entry = live_cards["lead"]
            .iter()
            .find(|entry| entry.launches[0] == id)
            .unwrap();
        assert!(
            entry.starting && !entry.is_finished() && entry.verdict.is_none(),
            "fresh cardless launch `{id}` stays starting: {entry:?}"
        );
    }
    for entry in &live_cards["lead"] {
        assert!(
            entry.verdict.is_none() && entry.reopen_session.is_none(),
            "live or starting entry exposes no closed verdict or reopen session: {entry:?}"
        );
    }

    // Close window: every card leaves `worktree_groups` while every row is STILL alive in
    // `snapshot.agents` and `live_cache` still holds `closed: false`. Entries that have
    // begun (resting solo, mid-turn solo, Done team, working team) read closed at once with
    // their pre-published facts; fresh entries (unbound, pane-bound, and prompted
    // provisional) stay `starting`.
    let summarize = |fold: &SidebarSnapshot| -> Vec<_> {
        on_cards(fold)["lead"]
            .iter()
            .map(|entry| {
                (
                    entry
                        .lane
                        .clone()
                        .unwrap_or_else(|| entry.launches[0].clone()),
                    entry.starting,
                    entry.is_finished(),
                    entry.finished_at,
                    entry.prior_turn,
                    entry.verdict,
                    entry.reopen_session.as_deref().map(ToOwned::to_owned),
                )
            })
            .collect()
    };
    let mut cardless_fold = live_fold.clone();
    {
        let groups = std::sync::Arc::make_mut(&mut cardless_fold.worktree_groups);
        std::sync::Arc::make_mut(&mut groups[0].rows).retain(|row| row.id == "lead");
    }
    attach(&mut cardless_fold, &live_cache);
    assert_eq!(
        summarize(&cardless_fold),
        [
            (
                "solo-reopen".to_owned(),
                false,
                true,
                Some(ago(200)),
                true,
                Some(LaunchedVerdict::Success),
                Some("solo-reopen".to_owned()),
            ),
            (
                "team-done".to_owned(),
                false,
                true,
                Some(ago(150)),
                true,
                Some(LaunchedVerdict::Success),
                None,
            ),
            (
                "solo-inert".to_owned(),
                false,
                true,
                Some(ago(50)),
                false,
                Some(LaunchedVerdict::Failed),
                None,
            ),
            (
                "solo-working".to_owned(),
                false,
                true,
                None,
                false,
                None,
                Some("solo-working".to_owned()),
            ),
            (
                "team-build".to_owned(),
                false,
                true,
                None,
                false,
                None,
                None,
            ),
            (
                "solo-starting".to_owned(),
                true,
                false,
                None,
                false,
                None,
                None,
            ),
            (
                "solo-starting-bound".to_owned(),
                true,
                false,
                None,
                false,
                None,
                None,
            ),
            (
                "launch_prompted".to_owned(),
                true,
                false,
                None,
                false,
                None,
                None,
            ),
        ]
    );

    // Once the rows leave `snapshot.agents`, before the lane publishes another pass (still
    // `live_cache`), every entry reads closed with its pre-published facts.
    let mut closed_fold = snapshot(vec![lead]);
    attach(&mut closed_fold, &live_cache);
    assert_eq!(
        summarize(&closed_fold),
        [
            (
                "solo-reopen".to_owned(),
                false,
                true,
                Some(ago(200)),
                true,
                Some(LaunchedVerdict::Success),
                Some("solo-reopen".to_owned()),
            ),
            (
                "team-done".to_owned(),
                false,
                true,
                Some(ago(150)),
                true,
                Some(LaunchedVerdict::Success),
                None,
            ),
            (
                "solo-inert".to_owned(),
                false,
                true,
                Some(ago(50)),
                false,
                Some(LaunchedVerdict::Failed),
                None,
            ),
            (
                "solo-working".to_owned(),
                false,
                true,
                None,
                false,
                None,
                Some("solo-working".to_owned()),
            ),
            (
                "team-build".to_owned(),
                false,
                true,
                None,
                false,
                None,
                None,
            ),
            (
                "solo-starting".to_owned(),
                false,
                true,
                None,
                false,
                None,
                Some("solo-starting".to_owned()),
            ),
            (
                "solo-starting-bound".to_owned(),
                false,
                true,
                None,
                false,
                None,
                Some("solo-starting-bound".to_owned()),
            ),
            (
                "launch_prompted".to_owned(),
                false,
                true,
                None,
                false,
                None,
                None,
            ),
        ]
    );
}

/// Closing one resting seat of a `Done` team moves none of its finish instant, runtime, or
/// round: seat A rests, the launcher takes a prompt, seat B rests, then B alone closes (the
/// entry stays current with B's rest instant), then A closes too and nothing moves.
#[test]
fn closing_later_resting_seat_of_done_team_keeps_finish_round_and_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = lane_runtime(dir.path());
    let done_tree = dir.path().join("team-done");
    std::fs::create_dir_all(&done_tree).unwrap();
    write_board(&done_tree, "Done");

    let lead = AgentState {
        user_turn_started_at: Some(ago(100)),
        ..agent("lead")
    };
    let team_lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        done_tree.display().to_string(),
    ));
    let seat_a = AgentState {
        launched_by: Some(link("lead")),
        team: Some("forge".to_owned()),
        lane: team_lane.clone(),
        worktree_path: Some(done_tree.display().to_string()),
        registered_at: Some(ago(600)),
        ..resting_peer("seat-a", AgentStatus::Success, 300)
    };
    let seat_b = AgentState {
        launched_by: Some(link("lead")),
        team: Some("forge".to_owned()),
        lane: team_lane,
        worktree_path: Some(done_tree.display().to_string()),
        registered_at: Some(ago(550)),
        ..resting_peer("seat-b", AgentStatus::Success, 50)
    };
    let set_done = |fold: &mut SidebarSnapshot| {
        let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
        groups[0].pipeline = Some(SidebarPipeline {
            stages: vec!["Build".to_owned()],
            stage: "Done".to_owned(),
            owner: None,
            started_at: Some(ago(600)),
            stage_started_at: None,
            stage_prior_secs: 0,
            visited: std::collections::BTreeSet::new(),
            done_at: Some(ago(50)),
        });
    };

    // Both seats live at Done: latest rest is seat B (ago(50)), current round.
    let both_live_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), seat_a.clone(), seat_b.clone()],
        &root,
        &runtime,
        &LaunchedCache::default(),
    );
    let mut both_live_fold = snapshot(vec![lead.clone(), seat_a.clone(), seat_b.clone()]);
    set_done(&mut both_live_fold);
    attach(&mut both_live_fold, &both_live_cache);
    let both_live = on_cards(&both_live_fold)["lead"][0].clone();

    // Seat B closes alone at ago(20): both before and after the lane's next pass, the live
    // team entry keeps B's rest instant (ago(50)) and stays current.
    let mut b_closed_pre_lane_fold = snapshot(vec![lead.clone(), seat_a.clone()]);
    set_done(&mut b_closed_pre_lane_fold);
    attach(&mut b_closed_pre_lane_fold, &both_live_cache);
    let b_closed_pre_lane = on_cards(&b_closed_pre_lane_fold)["lead"][0].clone();

    let seat_b_closed = AgentState {
        ended_at: Some(ago(20)),
        ..seat_b
    };
    let b_closed_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), seat_a.clone(), seat_b_closed.clone()],
        &root,
        &runtime,
        &both_live_cache,
    );
    let mut b_closed_fold = snapshot(vec![lead.clone(), seat_a.clone()]);
    set_done(&mut b_closed_fold);
    attach(&mut b_closed_fold, &b_closed_cache);
    let b_closed = on_cards(&b_closed_fold)["lead"][0].clone();

    // Seat A closes too at ago(10): finish instant, runtime, and round stay unchanged.
    let seat_a_closed = AgentState {
        ended_at: Some(ago(10)),
        ..seat_a
    };
    let all_closed_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), seat_a_closed, seat_b_closed],
        &root,
        &runtime,
        &b_closed_cache,
    );
    let mut all_closed_fold = snapshot(vec![lead]);
    attach(&mut all_closed_fold, &all_closed_cache);
    let all_closed = on_cards(&all_closed_fold)["lead"][0].clone();

    let summarize = |entry: &SidebarLaunched| {
        (
            entry.is_finished(),
            entry.finished_at,
            entry
                .finished_at
                .map(|end| end.as_second() - entry.at.as_second()),
            entry.prior_turn,
            entry.verdict,
        )
    };
    assert_eq!(
        [
            ("both_live", summarize(&both_live)),
            ("b_closed_pre_lane", summarize(&b_closed_pre_lane)),
            ("b_closed", summarize(&b_closed)),
            ("all_closed", summarize(&all_closed)),
        ],
        [
            ("both_live", (true, Some(ago(50)), Some(550), false, None)),
            (
                "b_closed_pre_lane",
                (true, Some(ago(50)), Some(550), false, None),
            ),
            ("b_closed", (true, Some(ago(50)), Some(550), false, None)),
            (
                "all_closed",
                (
                    true,
                    Some(ago(50)),
                    Some(550),
                    false,
                    Some(LaunchedVerdict::Success),
                ),
            ),
        ]
    );
}

/// An entry launched before the launcher's latest user prompt that closes mid-turn with no
/// finish instant published yet stays in the current round (`prior_turn == false`).
#[test]
fn mid_turn_close_launched_before_launcher_prompt_stays_current_round() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = lane_runtime(dir.path());
    let lead = AgentState {
        user_turn_started_at: Some(ago(100)),
        ..agent("lead")
    };
    let working = AgentState {
        launched_by: Some(link("lead")),
        registered_at: Some(ago(300)),
        profile: Some("worker".to_owned()),
        status: AgentStatus::Running,
        last_prompt_at: Some(ago(280)),
        ..agent("working-early")
    };
    let live_cache = crate::sidebar::refresh::launched::collect_for_tests(
        &[lead.clone(), working],
        &root,
        &runtime,
        &LaunchedCache::default(),
    );
    assert_eq!(live_cache.launched[0].finished_at, None);

    // Closed mid-turn before the lane's next pass: no finish published yet, stays current.
    let mut closed_fold = snapshot(vec![lead]);
    attach(&mut closed_fold, &live_cache);
    let entry = &on_cards(&closed_fold)["lead"][0];
    assert!(entry.is_finished());
    assert_eq!(entry.finished_at, None);
    assert!(
        !entry.prior_turn,
        "closed entry with no published finish stays current across an earlier launch time: {entry:?}"
    );
}

/// Stopping a `Done` team whose unprompted seat stays provisional keeps the rested seat's
/// finish instant in both the live join and the closed join, while a closed unprompted solo
/// finishes at its close and stays in the current round until a later launcher prompt.
#[test]
fn done_team_with_provisional_seat_keeps_finish_across_stop_and_idle_solo_stays_current() {
    let dir = tempfile::tempdir().unwrap();
    let (root, runtime) = lane_runtime(dir.path());
    let state = crate::StatePaths::for_project_root_under(&root, &dir.path().join("home")).unwrap();
    std::fs::create_dir_all(state.events_log.parent().unwrap()).unwrap();
    let team_dir = dir.path().join("team-c");
    std::fs::create_dir_all(&team_dir).unwrap();
    write_board(&team_dir, "Done");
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
                crate::ids::Lane::own(crate::ids::LaneHome::Trunk, cwd.display().to_string())
                    .named(crate::ids::LaneName::dashed(lane_name)),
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

    // Launcher prompted at ago(200) (after team rested at ago(580), before solo closes at ago(99)).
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
    append(
        200,
        hook_ev(
            "s_lead",
            "lead",
            "launch_lead",
            &solo_cwd,
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );

    // Team C: coder rests at ago(580), reviewer stays provisional.
    append(
        600,
        launch_ev(
            "launch_c_coder",
            "coder",
            "launch_c_coder",
            "bound",
            Some("tmux:%1"),
            &team_dir,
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
            &team_dir,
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
            &team_dir,
            crate::agents::LifecycleSignal::Registered,
        ),
    );
    append(
        590,
        hook_ev(
            "s_c_coder",
            "coder",
            "launch_c_coder",
            &team_dir,
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
    append(
        580,
        hook_ev(
            "s_c_coder",
            "coder",
            "launch_c_coder",
            &team_dir,
            crate::agents::LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    );

    // Unprompted solo launched at ago(500).
    append(
        500,
        launch_ev(
            "launch_solo_idle",
            "solo-idle",
            "launch_solo_idle",
            "bound",
            Some("tmux:%3"),
            &solo_cwd,
            None,
            Some(&launcher_link),
        ),
    );

    let audit_before = crate::store::runtime::audit_projection(&state).unwrap();
    let cache_before = crate::sidebar::refresh::launched::collect_for_tests(
        &audit_before.agents,
        &root,
        &runtime,
        &LaunchedCache::default(),
    );
    let mut live_fold = snapshot(audit_before.agents.clone());
    let groups = std::sync::Arc::make_mut(&mut live_fold.worktree_groups);
    groups[0].pipeline = Some(SidebarPipeline {
        stages: vec!["Build".to_owned()],
        stage: "Done".to_owned(),
        owner: None,
        started_at: Some(ago(600)),
        stage_started_at: None,
        stage_prior_secs: 0,
        visited: std::collections::BTreeSet::new(),
        done_at: Some(ago(580)),
    });
    attach(&mut live_fold, &cache_before);
    let before_entries = on_cards(&live_fold)["s_lead"].clone();
    assert_eq!(before_entries[0].finished_at, Some(ago(580)));
    assert_eq!(
        before_entries[0].finished_at,
        cache_before.launched[0].finished_at
    );
    assert!(before_entries[0].prior_turn);
    assert!(!before_entries[1].is_finished());
    assert!(!before_entries[1].prior_turn);

    // Stop team and close solo at ago(100) / ago(99).
    append(
        100,
        hook_ev(
            "s_c_coder",
            "coder",
            "launch_c_coder",
            &team_dir,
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
            &team_dir,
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
            &team_dir,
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
            Some("tmux:%3"),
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

    let audit_after = crate::store::runtime::audit_projection(&state).unwrap();
    let cache_after = crate::sidebar::refresh::launched::collect_for_tests(
        &audit_after.agents,
        &root,
        &runtime,
        &cache_before,
    );
    let lead_only: Vec<_> = audit_after
        .agents
        .iter()
        .filter(|agent| agent.agent_id == "s_lead")
        .cloned()
        .collect();
    let mut closed_fold = snapshot(lead_only);
    attach(&mut closed_fold, &cache_after);
    let after_entries = on_cards(&closed_fold)["s_lead"].clone();

    // Team keeps ago(580) and remains prior_turn; solo finishes at ago(99) and stays current
    // until a launcher prompt later than ago(99).
    assert_eq!(after_entries[0].finished_at, Some(ago(580)));
    assert!(after_entries[0].prior_turn);
    assert_eq!(after_entries[0].verdict, Some(LaunchedVerdict::Success));
    assert_eq!(after_entries[1].finished_at, Some(ago(99)));
    assert!(!after_entries[1].prior_turn);
    assert_eq!(after_entries[1].verdict, Some(LaunchedVerdict::Failed));

    // Launcher takes a new prompt at ago(50): solo now moves to prior_turn.
    append(
        50,
        hook_ev(
            "s_lead",
            "lead",
            "launch_lead",
            &solo_cwd,
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
    let audit_prompted = crate::store::runtime::audit_projection(&state).unwrap();
    let lead_prompted: Vec<_> = audit_prompted
        .agents
        .iter()
        .filter(|agent| agent.agent_id == "s_lead")
        .cloned()
        .collect();
    let mut prompted_fold = snapshot(lead_prompted);
    attach(&mut prompted_fold, &cache_after);
    assert!(on_cards(&prompted_fold)["s_lead"][1].prior_turn);
}

/// Solo launched entries forward their provider kind through enrichment across starting,
/// live, and closed states, while team entries keep no provider kind.
#[test]
fn launched_solo_carries_provider_kind_and_team_omits_it() {
    let starting_row = AgentState {
        kind: AgentKind::new_unchecked("codex"),
        ..agent("fresh")
    };
    let live_row = AgentState {
        kind: AgentKind::new_unchecked("gemini"),
        ..agent("live-peer")
    };
    let seat_row = AgentState {
        team: Some("forge".to_owned()),
        ..agent("seat-a")
    };
    let mut fold = snapshot(vec![agent("lead"), starting_row, live_row, seat_row]);
    let groups = std::sync::Arc::make_mut(&mut fold.worktree_groups);
    std::sync::Arc::make_mut(&mut groups[0].rows).retain(|row| row.id != "fresh");

    attach(
        &mut fold,
        &cache(vec![
            LaunchedFacts {
                kind: Some(AgentKind::new_unchecked("codex")),
                ..facts("lead", coder(), &["fresh"])
            },
            LaunchedFacts {
                kind: Some(AgentKind::new_unchecked("gemini")),
                ..facts("lead", coder(), &["live-peer"])
            },
            LaunchedFacts {
                kind: Some(AgentKind::new_unchecked("claude")),
                closed: true,
                begun: true,
                finished_at: Some(ago(60)),
                ..facts("lead", coder(), &["closed-peer"])
            },
            LaunchedFacts {
                team: Some("forge#external".parse().unwrap()),
                ..facts("lead", BookingStarts::Team("forge".to_owned()), &["seat-a"])
            },
        ]),
    );

    let summary: Vec<_> = on_cards(&fold)["lead"]
        .iter()
        .map(|entry| {
            (
                entry.launches[0].clone(),
                entry.starting,
                entry.live.is_some(),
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
            ("fresh".to_owned(), true, false, Some("codex".to_owned())),
            (
                "live-peer".to_owned(),
                false,
                true,
                Some("gemini".to_owned()),
            ),
            (
                "closed-peer".to_owned(),
                false,
                false,
                Some("claude".to_owned()),
            ),
            ("seat-a".to_owned(), false, true, None),
        ]
    );
}
