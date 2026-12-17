use super::*;
use crate::ids::{FocusNonce, MuxClientId, MuxName, WorkspaceId};
use crate::mux::ClientPresence;
use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState, FocusOrigin};
use crate::pane::ClientPaneView;

fn test_runtime(dir: &std::path::Path) -> RuntimePaths {
    RuntimePaths::under(WorkspaceId::from_project_root(dir), dir).expect("runtime")
}

fn pane(mux: MuxName, id: &str) -> PaneId {
    PaneId::from_parts(mux, id)
}

fn client(mux: MuxName, pane_id: &PaneId) -> ClientPaneView {
    let client_id = match mux {
        MuxName::Tmux => MuxClientId::Tmux("c1".to_owned()),
        MuxName::Zellij => MuxClientId::Zellij(1),
    };
    ClientPaneView {
        client_id,
        pane_id: pane_id.clone(),
    }
}

fn tmux_set(ids: &[&str]) -> BTreeSet<MuxClientId> {
    ids.iter()
        .map(|id| MuxClientId::Tmux((*id).to_owned()))
        .collect()
}

fn zellij_set(ids: &[u32]) -> BTreeSet<MuxClientId> {
    ids.iter().map(|&id| MuxClientId::Zellij(id)).collect()
}

fn make_anchor(session: &str, pane_id: &PaneId, issued_at_ms: u64) -> FocusAnchor {
    FocusAnchor {
        nonce: FocusNonce::new(),
        session_name: session.to_owned(),
        pane_id: pane_id.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms,
        applied_at_ms: None,
        state: FocusIntentState::Requested,
        pre_action: Vec::new(),
        source_pane: None,
        placement: None,
        order: None,
    }
}

const TEST_DELAY: Duration = Duration::from_secs(5 * 60);

fn ts_ms(ms: i64) -> Timestamp {
    Timestamp::from_millisecond(ms).expect("timestamp")
}

fn restart(ms: i64) -> std::result::Result<BTreeSet<MuxClientId>, PaneHoldReason> {
    Err(PaneHoldReason::Restart {
        at: ts_ms(ms),
        viewers: None,
    })
}

fn restart_viewers(
    ms: i64,
    viewers: BTreeSet<MuxClientId>,
) -> std::result::Result<BTreeSet<MuxClientId>, PaneHoldReason> {
    Err(PaneHoldReason::Restart {
        at: ts_ms(ms),
        viewers: Some(viewers),
    })
}

#[test]
fn unfocused_pane_with_no_anchor_clears_hold() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(dir.path());
    for (mux, target, other) in [
        (
            MuxName::Tmux,
            pane(MuxName::Tmux, "%1"),
            pane(MuxName::Tmux, "%2"),
        ),
        (
            MuxName::Zellij,
            pane(MuxName::Zellij, "terminal_1"),
            pane(MuxName::Zellij, "terminal_2"),
        ),
    ] {
        let hold = check_pane_hold_with(&runtime, "room", &target, 50_000, TEST_DELAY, &[], || {
            Ok(ClientView {
                viewed_panes: vec![other.clone()],
                clients: vec![client(mux, &other)],
                presence: ClientPresence::default(),
            })
        });
        assert_eq!(
            hold,
            Ok(BTreeSet::new()),
            "unfocused {mux:?} pane should clear hold"
        );
    }
}

#[test]
fn placed_viewer_holds_only_on_recent_input_on_tmux_and_zellij() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(dir.path());
    let now_ms = 500_000u64;
    let tmux_target = pane(MuxName::Tmux, "%1");
    let zellij_target = pane(MuxName::Zellij, "terminal_1");
    let check_tmux = |delay, rows: &str| {
        let view = crate::mux::tmux::parse_client_view(rows.as_bytes());
        check_pane_hold_with(&runtime, "room", &tmux_target, now_ms, delay, &[], || {
            Ok(view)
        })
    };
    let check_zellij = |rows: &str, stamps: &[(u32, u64)]| {
        let raw = format!("CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n{rows}");
        let view = crate::mux::zellij::parse_client_view(raw.as_bytes(), |id| {
            stamps
                .iter()
                .find_map(|&(cid, ms)| (cid == id).then_some(ms))
        })
        .expect("zellij");
        check_pane_hold_with(
            &runtime,
            "room",
            &zellij_target,
            now_ms,
            TEST_DELAY,
            &[],
            || Ok(view),
        )
    };
    let viewed_only = check_pane_hold_with(
        &runtime,
        "room",
        &tmux_target,
        now_ms,
        TEST_DELAY,
        &[],
        || {
            Ok(ClientView {
                viewed_panes: vec![tmux_target.clone()],
                clients: vec![client(MuxName::Tmux, &pane(MuxName::Tmux, "%2"))],
                presence: ClientPresence {
                    client_input_ms: [(MuxClientId::Tmux("c1".to_owned()), 490_000)].into(),
                    ..Default::default()
                },
            })
        },
    );
    let cases = [
        (
            "tmux recent",
            check_tmux(TEST_DELAY, "c1|%1|201|root||focused\n"),
            restart(201_000),
        ),
        (
            "tmux boundary",
            check_tmux(TEST_DELAY, "c1|%1|200|root||focused\n"),
            Ok(tmux_set(&["c1"])),
        ),
        (
            "tmux old",
            check_tmux(TEST_DELAY, "c1|%1|100|root||focused\n"),
            Ok(tmux_set(&["c1"])),
        ),
        (
            "tmux missing",
            check_tmux(TEST_DELAY, "c1|%1|bad|root||focused\n"),
            Ok(tmux_set(&["c1"])),
        ),
        (
            "tmux unfocused",
            check_tmux(TEST_DELAY, "c1|%1|350|root||attached\n"),
            restart(350_000),
        ),
        (
            "tmux latest",
            check_tmux(
                TEST_DELAY,
                "c1|%1|250|root||focused\nc2|%1|400|root||attached\n",
            ),
            restart(400_000),
        ),
        (
            "tmux other pane",
            check_tmux(
                TEST_DELAY,
                "c1|%1|100|root||attached\nc2|%2|490|root||focused\n",
            ),
            Ok(tmux_set(&["c1"])),
        ),
        (
            "tmux future",
            check_tmux(TEST_DELAY, "c1|%1|505|root||focused\n"),
            restart(500_000),
        ),
        (
            "tmux max delay",
            check_tmux(Duration::from_secs(u64::MAX), "c1|%1|1|root||focused\n"),
            restart(1_000),
        ),
        ("viewed_panes only", viewed_only, Ok(BTreeSet::new())),
        (
            "zellij recent",
            check_zellij("1 terminal_1 claude\n", &[(1, 200_001)]),
            restart(200_001),
        ),
        (
            "zellij boundary",
            check_zellij("1 terminal_1 claude\n", &[(1, 200_000)]),
            Ok(zellij_set(&[1])),
        ),
        (
            "zellij old",
            check_zellij("1 terminal_1 claude\n", &[(1, 100_000)]),
            Ok(zellij_set(&[1])),
        ),
        (
            "zellij missing",
            check_zellij("1 terminal_1 claude\n", &[]),
            Ok(zellij_set(&[1])),
        ),
        (
            "zellij latest",
            check_zellij(
                "1 terminal_1 claude\n2 terminal_1 claude\n",
                &[(1, 250_000), (2, 400_500)],
            ),
            restart(400_500),
        ),
        (
            "zellij other pane",
            check_zellij("1 terminal_1 claude\n2 terminal_2 zsh\n", &[(2, 490_000)]),
            Ok(zellij_set(&[1])),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, got, _)| (*label, got.clone()))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, want)| (*label, want.clone()))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn unplaced_viewer_holds_only_on_recent_input_on_tmux_and_zellij() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(dir.path());
    let now_ms = 500_000u64;
    let tmux_target = pane(MuxName::Tmux, "%1");
    let zellij_target = pane(MuxName::Zellij, "terminal_1");
    let check_tmux = |rows: &str| {
        let view = crate::mux::tmux::parse_client_view(rows.as_bytes());
        check_pane_hold_with(
            &runtime,
            "room",
            &tmux_target,
            now_ms,
            TEST_DELAY,
            &[],
            || Ok(view),
        )
    };
    let check_zellij = |rows: &str, stamps: &[(u32, u64)]| {
        let raw = format!("CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n{rows}");
        let view = crate::mux::zellij::parse_client_view(raw.as_bytes(), |id| {
            stamps
                .iter()
                .find_map(|&(cid, ms)| (cid == id).then_some(ms))
        })
        .expect("zellij");
        check_pane_hold_with(
            &runtime,
            "room",
            &zellij_target,
            now_ms,
            TEST_DELAY,
            &[],
            || Ok(view),
        )
    };
    let cases = [
        (
            "tmux share recent",
            check_tmux("human|%2|1|root||focused\nro|%2|350|root||ignore-size,read-only\n"),
            restart(350_000),
        ),
        (
            "tmux share boundary",
            check_tmux("human|%2|1|root||focused\nro|%2|200|root||ignore-size,read-only\n"),
            Ok(BTreeSet::new()),
        ),
        (
            "tmux share old",
            check_tmux("human|%2|1|root||focused\nro|%2|100|root||ignore-size,read-only\n"),
            Ok(BTreeSet::new()),
        ),
        (
            "tmux share missing",
            check_tmux("human|%2|1|root||focused\nro|%2|bad|root||ignore-size,read-only\n"),
            Ok(BTreeSet::new()),
        ),
        (
            "tmux watch excluded",
            check_tmux("human|%2|1|root||focused\nwatch|%2|490|root||ignore-size,no-output\n"),
            Ok(BTreeSet::new()),
        ),
        (
            "tmux idle placed + share",
            check_tmux("human|%1|100|root||focused\nro|%2|360|root||ignore-size,read-only\n"),
            restart(360_000),
        ),
        (
            "zellij dash recent",
            check_zellij("1 terminal_2 zsh\n2 - zsh\n", &[(2, 350_250)]),
            restart(350_250),
        ),
        (
            "zellij dash boundary",
            check_zellij("1 terminal_2 zsh\n2 - zsh\n", &[(2, 200_000)]),
            Ok(BTreeSet::new()),
        ),
        (
            "zellij dash old",
            check_zellij("1 terminal_2 zsh\n2 - zsh\n", &[(2, 100_000)]),
            Ok(BTreeSet::new()),
        ),
        (
            "zellij dash missing",
            check_zellij("1 terminal_2 zsh\n2 - zsh\n", &[(1, 490_000)]),
            Ok(BTreeSet::new()),
        ),
        (
            "zellij dash latest",
            check_zellij("2 - zsh\n3 - zsh\n", &[(2, 250_000), (3, 420_000)]),
            restart(420_000),
        ),
        (
            "zellij other placed",
            check_zellij(
                "1 terminal_2 zsh\n2 plugin_2 rimz\n",
                &[(1, 490_000), (2, 490_000)],
            ),
            Ok(BTreeSet::new()),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, got, _)| (*label, got.clone()))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, want)| (*label, want.clone()))
        .collect();
    assert_eq!(actual, expected);

    crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &tmux_target, now_ms - 500))
        .expect("store anchor");
    assert_eq!(
        check_tmux("human|%1|100|root||focused\nro|%2|100|root||ignore-size,read-only\n"),
        restart(now_ms as i64),
        "idle viewers must still yield to a fresh focus anchor"
    );
}

#[test]
fn latest_restart_wins_across_placed_unplaced_anchor_and_viewer_changes_on_tmux_and_zellij() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(dir.path());
    let now_ms = 500_000u64;
    let tmux_target = pane(MuxName::Tmux, "%1");
    let zellij_target = pane(MuxName::Zellij, "terminal_1");

    let check_tmux = |rows: &str, accounted: &[&BTreeSet<MuxClientId>]| {
        let view = crate::mux::tmux::parse_client_view(rows.as_bytes());
        check_pane_hold_with(
            &runtime,
            "room",
            &tmux_target,
            now_ms,
            TEST_DELAY,
            accounted,
            || Ok(view),
        )
    };
    let check_zellij = |rows: &str, stamps: &[(u32, u64)], accounted: &[&BTreeSet<MuxClientId>]| {
        let raw = format!("CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n{rows}");
        let view = crate::mux::zellij::parse_client_view(raw.as_bytes(), |id| {
            stamps
                .iter()
                .find_map(|&(cid, ms)| (cid == id).then_some(ms))
        })
        .expect("zellij");
        check_pane_hold_with(
            &runtime,
            "room",
            &zellij_target,
            now_ms,
            TEST_DELAY,
            accounted,
            || Ok(view),
        )
    };

    let empty = BTreeSet::new();
    let tmux_c1 = tmux_set(&["c1"]);
    let tmux_c2 = tmux_set(&["c2"]);
    let zellij_1 = zellij_set(&[1]);
    let zellij_2 = zellij_set(&[2]);

    let mut cases = vec![
        (
            "tmux placed older than newer unplaced",
            check_tmux(
                "c1|%1|250|root||focused\nro|%2|410|root||ignore-size,read-only\n",
                &[&tmux_c1],
            ),
            restart(410_000),
        ),
        (
            "zellij placed older than newer unplaced",
            check_zellij(
                "1 terminal_1 claude\n2 - zsh\n",
                &[(1, 250_000), (2, 410_500)],
                &[&zellij_1],
            ),
            restart(410_500),
        ),
        (
            "tmux live differs from host",
            check_tmux("c1|%1|100|root||focused\n", &[&empty]),
            restart_viewers(now_ms as i64, tmux_c1.clone()),
        ),
        (
            "tmux leave differs from host",
            check_tmux("c1|%2|100|root||focused\n", &[&tmux_c1]),
            restart_viewers(now_ms as i64, empty.clone()),
        ),
        (
            "tmux live equals host",
            check_tmux("c1|%1|100|root||focused\n", &[&tmux_c1]),
            Ok(tmux_c1.clone()),
        ),
        (
            "tmux live differs from host but equals recorded",
            check_tmux("c1|%1|100|root||focused\n", &[&tmux_c2, &tmux_c1]),
            Ok(tmux_c1.clone()),
        ),
        (
            "tmux neither accounted set available",
            check_tmux("c1|%1|100|root||focused\n", &[]),
            Ok(tmux_c1.clone()),
        ),
        (
            "tmux future input caps at the sample instant",
            check_tmux("c1|%1|505|root||focused\n", &[&tmux_c1]),
            restart(now_ms as i64),
        ),
        (
            "tmux future input + viewer change still yields live viewers",
            check_tmux("c1|%1|505|root||focused\n", &[&empty]),
            restart_viewers(now_ms as i64, tmux_c1.clone()),
        ),
        (
            "zellij live differs from host",
            check_zellij("1 terminal_1 claude\n", &[], &[&empty]),
            restart_viewers(now_ms as i64, zellij_1.clone()),
        ),
        (
            "zellij live equals host",
            check_zellij("1 terminal_1 claude\n", &[], &[&zellij_1]),
            Ok(zellij_1.clone()),
        ),
        (
            "zellij live differs from host but equals recorded",
            check_zellij("1 terminal_1 claude\n", &[], &[&zellij_2, &zellij_1]),
            Ok(zellij_1.clone()),
        ),
        (
            "zellij neither accounted set available",
            check_zellij("1 terminal_1 claude\n", &[], &[]),
            Ok(zellij_1.clone()),
        ),
    ];

    crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &tmux_target, now_ms - 500))
        .expect("store tmux anchor");
    cases.push((
        "tmux fresh anchor beats older active placed viewer",
        check_tmux("c1|%1|250|root||focused\n", &[&tmux_c1]),
        restart(now_ms as i64),
    ));

    crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &zellij_target, now_ms - 500))
        .expect("store zellij anchor");
    cases.push((
        "zellij fresh anchor beats older active placed viewer",
        check_zellij("1 terminal_1 claude\n", &[(1, 250_000)], &[&zellij_1]),
        restart(now_ms as i64),
    ));

    let actual: Vec<_> = cases
        .iter()
        .map(|(label, got, _)| (*label, got.clone()))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, want)| (*label, want.clone()))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn unreadable_client_view_fails_closed_on_tmux_and_zellij() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(dir.path());
    for target in [
        pane(MuxName::Tmux, "%1"),
        pane(MuxName::Zellij, "terminal_1"),
    ] {
        let hold = check_pane_hold_with(&runtime, "room", &target, 50_000, TEST_DELAY, &[], || {
            Err(MuxErr::Command {
                program: "mux".to_owned(),
                args: "list-clients".to_owned(),
                stderr: "server down".to_owned(),
            })
        });
        assert_eq!(hold, Err(PaneHoldReason::FocusUnreadable));
    }
}

#[test]
fn fresh_focus_anchor_holds_and_stale_or_other_pane_anchor_clears() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(dir.path());
    let target = pane(MuxName::Tmux, "%1");
    let other = pane(MuxName::Tmux, "%2");
    let now_ms = 50_000u64;

    crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &target, now_ms - 500))
        .expect("store fresh anchor");
    assert_eq!(
        check_pane_hold_with(&runtime, "room", &target, now_ms, TEST_DELAY, &[], || {
            Ok(ClientView::default())
        }),
        restart(now_ms as i64)
    );

    crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &target, now_ms - 10_000))
        .expect("store stale anchor");
    assert_eq!(
        check_pane_hold_with(&runtime, "room", &target, now_ms, TEST_DELAY, &[], || {
            Ok(ClientView::default())
        }),
        Ok(BTreeSet::new())
    );

    crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &other, now_ms - 100))
        .expect("store other pane anchor");
    assert_eq!(
        check_pane_hold_with(&runtime, "room", &target, now_ms, TEST_DELAY, &[], || {
            Ok(ClientView::default())
        }),
        Ok(BTreeSet::new())
    );
}
