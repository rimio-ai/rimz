use super::super::sig::{
    AggregateKey, AggregateSig, EventPaneSig, EventsSig, GroupSig, OwnViewSig, PulledFrameSig,
    WatchedValues, extract_sig,
};
use super::*;
use crate::agents::{AgentStatus, TurnPhase};
use crate::sidebar::event_store::EventStore;
use crate::sidebar::test_support::{
    activity_row, provider_panel, snapshot_with_panels, worktree_group,
};
use crate::sidebar::timing::OBSERVE_WARMUP;
use crate::store::snapshot::{
    SidebarProviderPanel, SidebarSnapshot, SidebarStatusCount, SidebarSubAgent, SidebarWorktreeKind,
};
use crate::{SpendTally, SpendWindow, WorkspaceId};

fn sig(at_ms: u64, rows: Vec<RowSig>) -> FrameSig {
    let mut by_group = BTreeMap::<String, (Vec<String>, BTreeMap<String, usize>)>::new();
    for row in &rows {
        let (row_ids, status_counts) = by_group
            .entry(row.group_key.clone())
            .or_insert_with(|| (Vec::new(), BTreeMap::new()));
        row_ids.push(row.row_id.clone());
        if let Some(status) = row.attention_status.as_ref() {
            *status_counts.entry(status.clone()).or_default() += 1;
        }
    }
    FrameSig {
        at_ms,
        panes_produced_at_ms: Some(1),
        rows,
        groups: by_group
            .into_iter()
            .map(|(key, (mut row_ids, status_counts))| {
                let render_order = row_ids.clone();
                row_ids.sort();
                GroupSig {
                    key,
                    kind: SidebarWorktreeKind::Worktree,
                    row_ids,
                    render_order,
                    status_counts: status_counts
                        .into_iter()
                        .map(|(status, count)| StatusCountSig { status, count })
                        .collect(),
                }
            })
            .collect(),
        aggregates: Vec::new(),
        own_view: Some(OwnViewSig {
            sibling_count: 1,
            focused_pane: Some("zellij:terminal_1".to_owned()),
            working_pane_ids: vec!["zellij:terminal_1".to_owned()],
        }),
        events: EventsSig::default(),
        pulled_rows: 0,
        pulled_panes_produced_at_ms: Some(1),
        pulled_row_ids: BTreeSet::new(),
        pulled_pane_ids: BTreeSet::new(),
        gate_reject_streak: 0,
        health_failure_streak: 0,
    }
}

fn row(id: &str, pane: &str, group: &str) -> RowSig {
    row_with_status(id, pane, group, "running")
}

fn row_with_status(id: &str, pane: &str, group: &str, status: &str) -> RowSig {
    RowSig {
        row_id: id.to_owned(),
        hibernated: false,
        agent_kind: Some("claude".to_owned()),
        pane_id: Some(pane.to_owned()),
        pane_pid: None,
        pane_process_start: None,
        group_key: group.to_owned(),
        watched: WatchedValues {
            status: Some(status.to_owned()),
            context_pct: Some(10),
            total_tokens: Some(100),
            group_key: group.to_owned(),
            model: Some("sonnet".to_owned()),
        },
        attention_status: Some(status.to_owned()),
        top: matches!(status, "waiting" | "failed"),
        inactive: false,
        archived: false,
        attention_at_ms: Some(0),
        sub_agent_ids: Vec::new(),
    }
}

fn row_with_context_pct(id: &str, pane: &str, group: &str, context_pct: Option<u8>) -> RowSig {
    let mut row = row(id, pane, group);
    row.watched.context_pct = context_pct;
    row
}

#[test]
fn own_roster_detection_keeps_siblings_events_and_streaks_local() {
    let own_sig = |at_ms, rows, siblings, closed| super::super::sig::OwnFrameSig {
        at_ms,
        frame: crate::diag::record::FrameStamp {
            produced_at_ms: Some(1),
            rows,
            agents: rows,
            processes: 0,
            pulled_rows: Some(1),
            pulled_panes_produced_at_ms: Some(1),
        },
        own_view: Some(OwnViewSig {
            sibling_count: siblings,
            focused_pane: None,
            working_pane_ids: vec!["zellij:terminal_1".to_owned()],
        }),
        events: EventsSig {
            pane_closed: if closed {
                vec![EventPaneSig {
                    pane_id: "zellij:terminal_1".to_owned(),
                    sent_at_ms: at_ms,
                }]
            } else {
                vec![]
            },
            ..Default::default()
        },
        pane_ids: (0..rows)
            .map(|_| Some("zellij:terminal_1".to_owned()))
            .collect(),
        gate_reject_streak: 7,
        health_failure_streak: 9,
    };
    let mut active = OwnObserver::default();
    let mut empty_tab = OwnObserver::default();
    let mut closed_tab = OwnObserver::default();
    for observer in [&mut active, &mut empty_tab, &mut closed_tab] {
        assert!(observer.observe(own_sig(0, 1, 1, false)).is_empty());
        assert!(
            observer
                .observe(own_sig(millis(OBSERVE_WARMUP), 1, 1, false))
                .is_empty()
        );
    }
    let now = millis(OBSERVE_WARMUP) + 1;
    active.observe(own_sig(now, 0, 1, false));
    empty_tab.observe(own_sig(now, 0, 0, false));
    closed_tab.observe(own_sig(now, 0, 1, true));
    let drafts = active.observe(own_sig(now + 1, 1, 1, false));
    assert_eq!(
        drafts.len(),
        1,
        "only the unexplained own roster disappearance flaps"
    );
    assert!(matches!(drafts[0].kind, AnomalyKind::RosterFlap { .. }));
    assert_eq!(
        (
            drafts[0].gate_reject_streak,
            drafts[0].health_failure_streak
        ),
        (7, 9)
    );
    assert!(empty_tab.observe(own_sig(now + 1, 1, 0, false)).is_empty());
    assert!(closed_tab.observe(own_sig(now + 1, 1, 1, false)).is_empty());
}

fn row_with_total_tokens(id: &str, pane: &str, group: &str, total_tokens: Option<u64>) -> RowSig {
    let mut row = row(id, pane, group);
    row.watched.total_tokens = total_tokens;
    row
}

fn row_with_model(id: &str, pane: &str, group: &str, model: Option<&str>) -> RowSig {
    let mut row = row(id, pane, group);
    row.watched.model = model.map(str::to_owned);
    row
}

fn row_with_subagents(id: &str, pane: &str, group: &str, sub_agent_ids: Vec<&str>) -> RowSig {
    let mut row = row(id, pane, group);
    row.sub_agent_ids = sub_agent_ids
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    row
}

fn with_pane_closed(mut frame: FrameSig, pane_id: &str) -> FrameSig {
    frame.events.pane_closed.push(EventPaneSig {
        pane_id: pane_id.to_owned(),
        sent_at_ms: frame.at_ms,
    });
    frame
}

fn with_sibling_count(mut frame: FrameSig, sibling_count: usize) -> FrameSig {
    if let Some(view) = &mut frame.own_view {
        view.sibling_count = sibling_count;
    }
    frame
}

fn with_pulled_rows(mut frame: FrameSig, rows: &[(&str, &str)], produced_at_ms: u64) -> FrameSig {
    frame.pulled_rows = rows.len();
    frame.pulled_panes_produced_at_ms = Some(produced_at_ms);
    frame.pulled_row_ids = rows
        .iter()
        .map(|(row_id, _)| (*row_id).to_owned())
        .collect();
    frame.pulled_pane_ids = rows
        .iter()
        .map(|(_, pane_id)| (*pane_id).to_owned())
        .collect();
    frame
}

fn with_aggregate(
    mut frame: FrameSig,
    key: AggregateKey,
    committed: Option<&str>,
    pulled: Option<&str>,
) -> FrameSig {
    frame.aggregates = vec![AggregateSig {
        key,
        committed: committed.map(str::to_owned),
        pulled: pulled.map(str::to_owned),
    }];
    frame
}

fn spend_tally(year_usd: f64) -> SpendTally {
    SpendTally {
        year: SpendWindow {
            usd: year_usd,
            ..SpendWindow::default()
        },
        ..SpendTally::default()
    }
}

fn snapshot_with_spend(year_usd: Option<f64>) -> crate::store::snapshot::SidebarSnapshot {
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        Vec::new(),
        jiff::Timestamp::now(),
    );
    snapshot.value_tally = year_usd.map(spend_tally).map(Into::into);
    snapshot
}

fn extracted_spend_sig(at_ms: u64, committed_usd: f64, pulled_usd: f64) -> FrameSig {
    let pulled = snapshot_with_spend(Some(pulled_usd));
    extract_sig(
        &snapshot_with_spend(Some(committed_usd)),
        &PulledFrameSig::from_snapshot(&pulled),
        &EventStore::default(),
        0,
        0,
        at_ms,
    )
}

/// A committed frame whose pull agrees with it, past the frameless guard.
fn panel_frame(at_ms: u64, panels: Vec<SidebarProviderPanel>) -> FrameSig {
    let mut snapshot = snapshot_with_panels(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        panels,
    );
    snapshot.panes_produced_at_ms = Some(1);
    extract_sig(
        &snapshot,
        &PulledFrameSig::from_snapshot(&snapshot),
        &EventStore::default(),
        0,
        0,
        at_ms,
    )
}

fn claude_panel(year_usd: f64) -> SidebarProviderPanel {
    SidebarProviderPanel {
        spending: Some(spend_tally(year_usd).into()),
        ..provider_panel("claude", Vec::new())
    }
}

/// Each recorded flip as `(key identity, from, via, span_ms)`.
fn aggregate_flips(drafts: &[AnomalyDraft]) -> Vec<(String, String, String, u64)> {
    drafts
        .iter()
        .filter_map(|draft| match &draft.kind {
            AnomalyKind::AggregateOscillation {
                aggregate,
                from,
                via,
                span_ms,
                ..
            } => Some((aggregate.identity(), from.clone(), via.clone(), *span_ms)),
            _ => None,
        })
        .collect()
}

/// Each recorded row-value flip as `(field, from, via, span_ms)`.
fn value_flips(drafts: &[AnomalyDraft]) -> Vec<(WatchedField, String, String, u64)> {
    drafts
        .iter()
        .filter_map(|draft| match &draft.kind {
            AnomalyKind::ValueOscillation {
                field,
                from,
                via,
                span_ms,
                ..
            } => Some((*field, from.clone(), via.clone(), *span_ms)),
            _ => None,
        })
        .collect()
}

/// Each recorded order flap as `(order, via_order, span_ms)`.
fn order_flaps(drafts: &[AnomalyDraft]) -> Vec<(Vec<String>, Vec<String>, u64)> {
    drafts
        .iter()
        .filter_map(|draft| match &draft.kind {
            AnomalyKind::OrderFlap {
                order,
                via_order,
                span_ms,
                ..
            } => Some((order.clone(), via_order.clone(), *span_ms)),
            _ => None,
        })
        .collect()
}

fn has_kind(drafts: &[AnomalyDraft], key: &'static str) -> bool {
    drafts.iter().any(|draft| draft.kind.key() == key)
}

fn assert_lacks_kind(drafts: &[AnomalyDraft], key: &'static str, case: &str) {
    assert!(!has_kind(drafts, key), "{case}");
}

fn codex_mana_key() -> AggregateKey {
    AggregateKey::ProviderMana {
        login: "codex@default".parse().unwrap(),
        scope_id: None,
        duration_mins: Some(300),
    }
}

#[test]
fn pending_roster_records_structural_and_stamp_changes() {
    let mut observer = Observer::default();
    observer.observe(sig(0, vec![row("a", "p1", "main")]));
    let first = observer.pending_roster_update().expect("initial roster");
    assert_eq!(first.rows.len(), 1);

    observer.observe(sig(250, vec![row("a", "p1", "main")]));
    assert_eq!(
        observer
            .pending_roster_update()
            .expect("pending roster")
            .rows,
        first.rows
    );
    observer.clear_roster_update();

    let mut held = row("a", "p1", "main");
    held.hibernated = true;
    observer.observe(sig(375, vec![held]));
    assert!(
        observer
            .pending_roster_update()
            .expect("hibernation-only update")
            .rows[0]
            .hibernated
    );
    observer.clear_roster_update();

    observer.observe(sig(500, Vec::new()));
    let empty = observer.pending_roster_update().expect("empty roster");
    assert!(empty.rows.is_empty());

    observer.observe(sig(750, Vec::new()));
    assert!(
        observer
            .pending_roster_update()
            .expect("retry pending roster")
            .rows
            .is_empty()
    );
    observer.clear_roster_update();

    let mut republished = sig(1_000, Vec::new());
    republished.panes_produced_at_ms = Some(2);
    observer.observe(republished);
    assert_eq!(
        observer
            .pending_roster_update()
            .expect("republished roster")
            .panes_produced_at_ms,
        Some(2)
    );
}

#[test]
fn failed_anomaly_send_preserves_carried_drop_count() {
    let (tx, _rx) = std::sync::mpsc::sync_channel(0);
    let duplicate = || sig(0, vec![row("a", "p1", "main"), row("a", "p2", "main")]);
    let mut observer = Observer {
        dropped_msgs: 3,
        ..Observer::default()
    };

    observer.observe_into(duplicate(), &tx);
    assert_eq!(
        observer.dropped_msgs, 5,
        "the failed anomaly send carries the prior drop count, then the failed roster send adds one"
    );
    observer.observe_into(duplicate(), &tx);
    assert_eq!(
        observer.dropped_msgs, 7,
        "a consecutive full-channel commit keeps accumulating without losing the carried count or pending roster retry"
    );
}

#[test]
fn single_frame_invariants_fire_without_warmup() {
    let mut observer = Observer::default();
    let drafts = observer.observe(sig(
        0,
        vec![
            row("a", "p1", "main"),
            row("a", "p2", "main"),
            row("b", "p1", "main"),
        ],
    ));
    assert!(drafts.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::DuplicateRowId { row_id, count } if row_id == "a" && *count == 2
    )));
    assert!(drafts.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::DuplicatePaneRows { pane_id, row_ids }
            if pane_id == "p1" && row_ids == &vec!["a".to_owned(), "b".to_owned()]
    )));

    let mut visible_count = sig(0, vec![row("a", "p1", "main")]);
    visible_count.groups[0].status_counts = vec![StatusCountSig {
        status: "failed".to_owned(),
        count: 1,
    }];
    assert!(has_kind(
        &Observer::default().observe(visible_count),
        "status_count_mismatch"
    ));

    let mut declared_surplus = sig(0, vec![row("a", "p1", "main")]);
    declared_surplus.groups[0].status_counts = vec![StatusCountSig {
        status: "running".to_owned(),
        count: 3,
    }];
    assert!(has_kind(
        &Observer::default().observe(declared_surplus),
        "status_count_mismatch"
    ));

    let drafts = Observer::default().observe(sig(
        0,
        vec![
            row_with_subagents("parent", "p1", "main", vec!["child"]),
            row("child", "p2", "main"),
            row_with_subagents("self-nested", "p3", "main", vec!["self-nested"]),
        ],
    ));
    assert!(drafts.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::SubagentTopLevelLeak { agent_id } if agent_id == "self-nested"
    )));
    assert!(drafts.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::SubagentDoubleRender { id } if id == "child"
    )));

    let mut frameless = sig(0, vec![row("a", "p1", "main")]);
    frameless.panes_produced_at_ms = None;
    let drafts = Observer::default().observe(frameless);
    assert!(drafts.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::FramelessRows { rows } if rows == &vec!["a".to_owned()]
    )));
}

#[test]
fn provider_child_attention_matches_declared_status_count() {
    let now = jiff::Timestamp::now();
    let path = std::path::Path::new("/repo");
    let mut parent = activity_row(true, Some(AgentStatus::Idle), now, path);
    parent
        .as_agent_mut()
        .expect("agent row")
        .sub_agents
        .push(SidebarSubAgent {
            pane: None,
            first_prompt: None,
            finished_at: None,
            rested_at: None,
            turn_error_label: None,
            id: "child".to_owned(),
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            prior_turn: false,
            reopenable: false,
            name: "Explore".to_owned(),
            petname: None,
            provider_native: true,
            outcome: None,
            fast: false,
            stalled: false,
            compacting: false,
            status: AgentStatus::Failed,
            phase: TurnPhase::Idle,
            task: None,
            profile: None,
            lane: None,
            model: None,
            effort: None,
            description: None,
            tokens: None,
            context_window: None,
            compaction_count: 0,
            cost_usd: None,
            elapsed_secs: None,
            started_at: None,
            last_activity: now,
            quiet_since: None,
            registered_at: None,
        });
    let mut group = worktree_group(path, vec![parent]);
    group.status_counts = vec![SidebarStatusCount {
        status: AgentStatus::Failed,
        count: 1,
    }];
    let mut snapshot =
        SidebarSnapshot::build(WorkspaceId::from_project_root(path), Vec::new(), now);
    snapshot.panes_produced_at_ms = Some(1);
    snapshot.worktree_groups = vec![group].into();
    let frame = extract_sig(
        &snapshot,
        &PulledFrameSig::from_snapshot(&snapshot),
        &EventStore::default(),
        0,
        0,
        0,
    );
    assert_eq!(frame.rows[0].watched.status.as_deref(), Some("idle"));
    assert_eq!(frame.rows[0].attention_status.as_deref(), Some("failed"));

    assert_lacks_kind(
        &Observer::default().observe(frame),
        "status_count_mismatch",
        "provider-child attention must use the declared tally status",
    );
}

#[test]
fn dropped_message_count_attaches_to_first_emitted_anomaly() {
    let mut observer = Observer {
        dropped_msgs: 4,
        ..Observer::default()
    };

    let drafts = observer.observe(sig(0, vec![row("a", "p1", "main"), row("a", "p2", "main")]));

    assert_eq!(drafts.first().map(|draft| draft.dropped_msgs), Some(4));
    assert!(drafts.iter().skip(1).all(|draft| draft.dropped_msgs == 0));
    assert_eq!(observer.dropped_msgs, 0);
}

#[test]
fn roster_flap_respects_warmup_window_and_empty_tab_guards() {
    let mut observer = Observer::default();
    observer.observe(sig(0, vec![row("a", "p1", "main")]));
    observer.observe(sig(11_000, vec![row("a", "p1", "main")]));
    observer.observe(sig(12_000, Vec::new()));
    let drafts = observer.observe(sig(13_000, vec![row("a", "p1", "main")]));
    assert!(drafts.iter().any(|draft| matches!(
        draft.kind,
        AnomalyKind::RosterFlap {
            rows_before: 1,
            rows_after: 1,
            empty_at_ms: 12_000,
            restored_at_ms: 13_000
        }
    )));

    let mut pre_warmup = Observer::default();
    pre_warmup.observe(sig(0, vec![row("a", "p1", "main")]));
    pre_warmup.observe(sig(1_000, Vec::new()));
    let drafts = pre_warmup.observe(sig(2_000, vec![row("a", "p1", "main")]));
    assert_lacks_kind(&drafts, "roster_flap", "pre-warmup empty/refill");

    let warmup_ms = OBSERVE_WARMUP.as_millis() as u64;
    let mut before = Observer::default();
    before.observe(sig(0, vec![row("a", "p1", "main")]));
    assert!(before.observe(sig(warmup_ms - 1, Vec::new())).is_empty());
    let drafts = before.observe(sig(warmup_ms, vec![row("a", "p1", "main")]));
    assert_lacks_kind(&drafts, "roster_flap", "boundary after pre-warmup empty");

    let mut at = Observer::default();
    at.observe(sig(0, vec![row("a", "p1", "main")]));
    at.observe(sig(warmup_ms, Vec::new()));
    let drafts = at.observe(sig(warmup_ms + 1, vec![row("a", "p1", "main")]));
    assert!(has_kind(&drafts, "roster_flap"));

    let mut pane_closed = Observer::default();
    pane_closed.observe(sig(0, vec![row("a", "p1", "main")]));
    pane_closed.observe(sig(11_000, vec![row("a", "p1", "main")]));
    pane_closed.observe(with_pane_closed(sig(12_000, Vec::new()), "p1"));
    let drafts = pane_closed.observe(sig(13_000, vec![row("a", "p1", "main")]));
    assert_lacks_kind(&drafts, "roster_flap", "pane closed");

    let mut no_siblings = Observer::default();
    no_siblings.observe(with_sibling_count(sig(0, vec![row("a", "p1", "main")]), 1));
    no_siblings.observe(with_sibling_count(
        sig(11_000, vec![row("a", "p1", "main")]),
        1,
    ));
    no_siblings.observe(with_sibling_count(sig(12_000, Vec::new()), 0));
    let drafts = no_siblings.observe(with_sibling_count(
        sig(13_000, vec![row("a", "p1", "main")]),
        0,
    ));
    assert_lacks_kind(&drafts, "roster_flap", "empty tab has no siblings");

    let mut outside_window = Observer::default();
    outside_window.observe(sig(0, vec![row("a", "p1", "main")]));
    outside_window.observe(sig(11_000, vec![row("a", "p1", "main")]));
    outside_window.observe(sig(12_000, Vec::new()));
    let drafts = outside_window.observe(sig(23_001, vec![row("a", "p1", "main")]));
    assert_lacks_kind(&drafts, "roster_flap", "refill outside window");
}

#[test]
fn row_presence_reports_real_blinks_and_short_lived_rows() {
    let mut observer = Observer::default();
    observer.observe(sig(0, vec![row("a", "p1", "main"), row("b", "p2", "main")]));
    observer.observe(sig(
        11_000,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    observer.observe(sig(12_000, vec![row("b", "p2", "main")]));
    let drafts = observer.observe(sig(
        13_000,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    assert!(drafts.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::RowPresenceFlap {
            row_id,
            pane_id,
            gone_at_ms: 12_000,
            back_at_ms: 13_000,
            ..
        } if row_id == "a" && pane_id.as_deref() == Some("p1")
    )));
    assert_lacks_kind(
        &drafts,
        "roster_flap",
        "single-row blink keeps roster nonempty",
    );

    let mut phantom = Observer::default();
    phantom.observe(sig(0, Vec::new()));
    phantom.observe(sig(11_000, vec![row("p", "p9", "external")]));
    let drafts = phantom.observe(sig(12_000, Vec::new()));
    assert!(matches!(
        drafts.as_slice(),
        [AnomalyDraft {
            kind:
                AnomalyKind::ShortLivedRow {
                    row_id,
                    pane_id,
                    group_key,
                    born_at_ms: 11_000,
                    gone_at_ms: 12_000,
                },
            ..
        }] if row_id == "p" && pane_id.as_deref() == Some("p9") && group_key == "external"
    ));
}

#[test]
fn row_presence_records_missing_edge_pulled_truth_membership() {
    struct Case {
        name: &'static str,
        missing_pulled: Vec<(&'static str, &'static str)>,
        pulled_row_present: bool,
        pulled_pane_present: bool,
    }

    for case in [
        Case {
            name: "published omission",
            missing_pulled: vec![("b", "p2")],
            pulled_row_present: false,
            pulled_pane_present: false,
        },
        Case {
            name: "renderer-local omission",
            missing_pulled: vec![("a", "p1"), ("b", "p2")],
            pulled_row_present: true,
            pulled_pane_present: true,
        },
    ] {
        let mut observer = Observer::default();
        observer.observe(sig(0, vec![row("a", "p1", "main"), row("b", "p2", "main")]));
        observer.observe(sig(
            11_000,
            vec![row("a", "p1", "main"), row("b", "p2", "main")],
        ));
        observer.observe(with_pulled_rows(
            sig(12_000, vec![row("b", "p2", "main")]),
            &case.missing_pulled,
            77,
        ));

        let drafts = observer.observe(sig(
            13_000,
            vec![row("a", "p1", "main"), row("b", "p2", "main")],
        ));
        let evidence = drafts
            .iter()
            .find_map(|draft| match &draft.kind {
                AnomalyKind::RowPresenceFlap {
                    row_id,
                    gap_evidence,
                    ..
                } if row_id == "a" => gap_evidence.as_ref(),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{} evidence", case.name));

        assert_eq!(evidence.frame.produced_at_ms, Some(1), "{}", case.name);
        assert_eq!(evidence.frame.rows, 1, "{}", case.name);
        assert_eq!(
            evidence.frame.pulled_panes_produced_at_ms,
            Some(77),
            "{}",
            case.name
        );
        assert_eq!(
            evidence.pulled_row_present, case.pulled_row_present,
            "{}",
            case.name
        );
        assert_eq!(
            evidence.pulled_pane_present,
            Some(case.pulled_pane_present),
            "{}",
            case.name
        );
    }
}

#[test]
fn row_presence_flap_stamps_the_frame_the_row_went_missing_on() {
    fn at_frame(mut sig: FrameSig, produced_at_ms: u64) -> FrameSig {
        sig.panes_produced_at_ms = Some(produced_at_ms);
        sig
    }

    let mut observer = Observer::default();
    observer.observe(at_frame(
        sig(0, vec![row("a", "p1", "main"), row("b", "p2", "main")]),
        100,
    ));
    observer.observe(at_frame(
        sig(11_000, vec![row("a", "p1", "main"), row("b", "p2", "main")]),
        400,
    ));
    observer.observe(at_frame(sig(12_000, vec![row("b", "p2", "main")]), 500));
    // Renderers return on their own pull cadence, so the recovery frame varies
    // across observers of one fault while the missing edge is shared.
    let drafts = observer.observe(at_frame(
        sig(13_000, vec![row("a", "p1", "main"), row("b", "p2", "main")]),
        900,
    ));

    let flap = drafts
        .iter()
        .find(|draft| matches!(&draft.kind, AnomalyKind::RowPresenceFlap { row_id, .. } if row_id == "a"))
        .expect("presence flap");

    assert_eq!(flap.frame.produced_at_ms, Some(500));
    assert_eq!(flap.frame.rows, 1);
}

#[test]
fn row_presence_ignores_expected_absence_causes() {
    let mut pane_closed = Observer::default();
    pane_closed.observe(sig(0, vec![row("a", "p1", "main"), row("b", "p2", "main")]));
    pane_closed.observe(sig(
        11_000,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    pane_closed.observe(with_pane_closed(
        sig(12_000, vec![row("b", "p2", "main")]),
        "p1",
    ));
    let drafts = pane_closed.observe(sig(
        13_000,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    assert_lacks_kind(&drafts, "row_presence_flap", "closed pane absence");

    let mut closed_short = Observer::default();
    closed_short.observe(sig(0, Vec::new()));
    closed_short.observe(sig(11_000, vec![row("p", "p9", "external")]));
    let drafts = closed_short.observe(with_pane_closed(sig(12_000, Vec::new()), "p9"));
    assert_lacks_kind(&drafts, "short_lived_row", "closed pane short-lived row");

    let mut outside_window = Observer::default();
    outside_window.observe(sig(0, vec![row("a", "p1", "main"), row("b", "p2", "main")]));
    outside_window.observe(sig(
        11_000,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    outside_window.observe(sig(12_000, vec![row("b", "p2", "main")]));
    let drafts = outside_window.observe(sig(
        20_001,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    assert_lacks_kind(&drafts, "row_presence_flap", "return outside window");

    let mut rebound = Observer::default();
    rebound.observe(sig(0, Vec::new()));
    rebound.observe(sig(11_000, vec![row("branch:wt", "p9", "branch:wt")]));
    let drafts = rebound.observe(sig(12_000, vec![row("/repo/wt", "p9", "/repo/wt")]));
    assert_lacks_kind(&drafts, "short_lived_row", "branch key rebounded to path");
}

#[test]
fn row_presence_ignores_same_pane_identity_rebound() {
    let mut observer = Observer::default();
    observer.observe(sig(0, Vec::new()));
    observer.observe(sig(11_000, vec![row("a", "p1", "main")]));
    observer.observe(sig(12_000, vec![row("b", "p1", "main")]));
    let drafts = observer.observe(sig(13_000, vec![row("a", "p1", "main")]));

    assert_lacks_kind(&drafts, "row_presence_flap", "same-pane rebound");
}

#[test]
fn value_oscillation_measures_time_away() {
    let cases = [
        (
            WatchedField::GroupKey,
            row("a", "p1", "external"),
            row("a", "p1", "main"),
            "external",
            "main",
        ),
        (
            WatchedField::ContextPct,
            row_with_context_pct("a", "p1", "main", Some(10)),
            row_with_context_pct("a", "p1", "main", Some(20)),
            "10",
            "20",
        ),
        (
            WatchedField::TotalTokens,
            row_with_total_tokens("a", "p1", "main", Some(100)),
            row_with_total_tokens("a", "p1", "main", Some(200)),
            "100",
            "200",
        ),
        (
            WatchedField::Model,
            row_with_model("a", "p1", "main", Some("sonnet")),
            row_with_model("a", "p1", "main", Some("opus")),
            "sonnet",
            "opus",
        ),
    ];
    for (field, initial, via, expected_from, expected_via) in cases {
        let run = |via_at_ms: u64, back_at_ms: u64| {
            let mut observer = Observer::default();
            observer.observe(sig(0, vec![initial.clone()]));
            observer.observe(sig(11_000, vec![initial.clone()]));
            observer.observe(sig(via_at_ms, vec![via.clone()]));
            value_flips(&observer.observe(sig(back_at_ms, vec![initial.clone()])))
        };
        let flip = |span_ms| {
            vec![(
                field,
                expected_from.to_owned(),
                expected_via.to_owned(),
                span_ms,
            )]
        };

        assert_eq!(
            run(3_611_000, 3_613_000),
            flip(2_000),
            "{field:?} blink on a value stable for an hour"
        );
        assert_eq!(
            run(12_000, 17_000),
            flip(5_000),
            "{field:?} return at exactly the window"
        );
        assert_eq!(
            run(12_000, 17_001),
            Vec::new(),
            "{field:?} away past the window"
        );
    }

    let mut first_enrichment = Observer::default();
    first_enrichment.observe(sig(0, vec![row_with_context_pct("a", "p1", "main", None)]));
    first_enrichment.observe(sig(
        11_000,
        vec![row_with_context_pct("a", "p1", "main", None)],
    ));
    first_enrichment.observe(sig(
        12_000,
        vec![row_with_context_pct("a", "p1", "main", Some(10))],
    ));
    let drafts = first_enrichment.observe(sig(
        13_000,
        vec![row_with_context_pct("a", "p1", "main", None)],
    ));
    assert_lacks_kind(
        &drafts,
        "value_oscillation",
        "first None to value to None enrichment",
    );
}

#[test]
fn value_oscillation_never_records_status() {
    for (name, via_at_ms, back_at_ms) in [
        ("fresh", 12_000, 13_000),
        ("long stable", 3_611_000, 3_613_000),
    ] {
        let mut observer = Observer::default();
        observer.observe(sig(0, vec![row_with_status("a", "p1", "main", "idle")]));
        observer.observe(sig(
            11_000,
            vec![row_with_status("a", "p1", "main", "idle")],
        ));
        observer.observe(sig(
            via_at_ms,
            vec![row_with_status("a", "p1", "main", "running")],
        ));
        let drafts = observer.observe(sig(
            back_at_ms,
            vec![row_with_status("a", "p1", "main", "idle")],
        ));
        assert_lacks_kind(&drafts, "value_oscillation", name);
    }
}

#[test]
fn status_churn_requires_four_real_transitions() {
    let mut observer = Observer::default();
    observer.observe(sig(0, vec![row_with_status("a", "p1", "main", "running")]));
    observer.observe(sig(
        11_000,
        vec![row_with_status("a", "p1", "main", "running")],
    ));
    observer.observe(sig(
        12_000,
        vec![row_with_status("a", "p1", "main", "waiting")],
    ));
    let repeated = observer.observe(sig(
        12_500,
        vec![row_with_status("a", "p1", "main", "waiting")],
    ));
    assert_lacks_kind(&repeated, "status_churn", "same status repeated");
    observer.observe(sig(
        13_000,
        vec![row_with_status("a", "p1", "main", "running")],
    ));

    let third_transition = observer.observe(sig(
        14_000,
        vec![row_with_status("a", "p1", "main", "idle")],
    ));
    assert_lacks_kind(&third_transition, "status_churn", "third transition");

    let fourth_transition = observer.observe(sig(
        15_000,
        vec![row_with_status("a", "p1", "main", "running")],
    ));
    assert!(fourth_transition.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::StatusChurn {
            row_id,
            transitions: 4,
            ..
        } if row_id == "a"
    )));
}

#[test]
fn aggregate_oscillation_reports_spend_and_mana_bounces() {
    struct Case {
        name: &'static str,
        key: AggregateKey,
        from: &'static str,
        via_committed: Option<&'static str>,
        via_pulled: Option<&'static str>,
        expected_via: &'static str,
        expected_pulled_via: Option<&'static str>,
    }

    for case in [
        Case {
            name: "cockpit tally went unavailable on both sides",
            key: AggregateKey::CockpitTally,
            from: "1234",
            via_committed: None,
            via_pulled: None,
            expected_via: "<none>",
            expected_pulled_via: None,
        },
        Case {
            name: "cockpit consumer lost a figure the pull still held",
            key: AggregateKey::CockpitTally,
            from: "1234",
            via_committed: None,
            via_pulled: Some("1234"),
            expected_via: "<none>",
            expected_pulled_via: Some("1234"),
        },
        Case {
            name: "provider mana bounce through a real zero",
            key: codex_mana_key(),
            from: "88",
            via_committed: Some("0"),
            via_pulled: Some("0"),
            expected_via: "0",
            expected_pulled_via: Some("0"),
        },
    ] {
        let mut observer = Observer::default();
        observer.observe(with_aggregate(
            sig(0, Vec::new()),
            case.key.clone(),
            Some(case.from),
            Some(case.from),
        ));
        observer.observe(with_aggregate(
            sig(11_000, Vec::new()),
            case.key.clone(),
            Some(case.from),
            Some(case.from),
        ));
        observer.observe(with_aggregate(
            sig(12_000, Vec::new()),
            case.key.clone(),
            case.via_committed,
            case.via_pulled,
        ));

        let drafts = observer.observe(with_aggregate(
            sig(13_000, Vec::new()),
            case.key.clone(),
            Some(case.from),
            Some(case.from),
        ));

        assert!(
            drafts.iter().any(|draft| matches!(
                &draft.kind,
                AnomalyKind::AggregateOscillation {
                    aggregate,
                    from,
                    via,
                    back,
                    pulled_via,
                    ..
                } if aggregate == &case.key
                    && from == case.from
                    && via == case.expected_via
                    && back == case.from
                    && pulled_via.as_deref() == case.expected_pulled_via
            )),
            "missing aggregate oscillation for {}",
            case.name
        );
    }

    let mut first_appearance = Observer::default();
    first_appearance.observe(with_aggregate(
        sig(0, Vec::new()),
        AggregateKey::WorkspaceTally,
        None,
        None,
    ));
    first_appearance.observe(with_aggregate(
        sig(11_000, Vec::new()),
        AggregateKey::WorkspaceTally,
        None,
        None,
    ));
    first_appearance.observe(with_aggregate(
        sig(12_000, Vec::new()),
        AggregateKey::WorkspaceTally,
        Some("7"),
        Some("7"),
    ));
    let drafts = first_appearance.observe(with_aggregate(
        sig(13_000, Vec::new()),
        AggregateKey::WorkspaceTally,
        None,
        None,
    ));
    assert_lacks_kind(
        &drafts,
        "aggregate_oscillation",
        "aggregate first appearance",
    );

    let mut warmup = Observer::default();
    warmup.observe(with_aggregate(
        sig(0, Vec::new()),
        AggregateKey::CockpitTally,
        Some("7"),
        Some("7"),
    ));
    warmup.observe(with_aggregate(
        sig(1_000, Vec::new()),
        AggregateKey::CockpitTally,
        None,
        None,
    ));
    let drafts = warmup.observe(with_aggregate(
        sig(2_000, Vec::new()),
        AggregateKey::CockpitTally,
        Some("7"),
        Some("7"),
    ));
    assert_lacks_kind(&drafts, "aggregate_oscillation", "aggregate warmup");
}

#[test]
fn aggregate_oscillation_measures_time_away() {
    let frame = |at_ms, figure| {
        with_aggregate(
            sig(at_ms, Vec::new()),
            codex_mana_key(),
            Some(figure),
            Some(figure),
        )
    };

    let mut long_stable = Observer::default();
    long_stable.observe(frame(0, "40"));
    long_stable.observe(frame(11_000, "40"));
    long_stable.observe(frame(3_611_000, "41"));
    let drafts = long_stable.observe(frame(3_613_000, "40"));
    assert_eq!(
        aggregate_flips(&drafts),
        vec![(
            codex_mana_key().identity(),
            "40".to_owned(),
            "41".to_owned(),
            2_000
        )],
        "a blink on a figure stable for an hour"
    );

    let mut long_away = Observer::default();
    long_away.observe(frame(0, "40"));
    long_away.observe(frame(11_000, "40"));
    long_away.observe(frame(12_000, "41"));
    let drafts = long_away.observe(frame(24_001, "40"));
    assert_lacks_kind(&drafts, "aggregate_oscillation", "away past the window");
}

#[test]
fn aggregate_oscillation_reports_a_provider_version_flip() {
    let frame = |at_ms, version: &str| {
        panel_frame(
            at_ms,
            vec![SidebarProviderPanel {
                version: Some(version.to_owned()),
                ..provider_panel("claude", Vec::new())
            }],
        )
    };
    let flip = |span_ms| {
        vec![(
            "provider_field:claude@default:version".to_owned(),
            "2.1.289".to_owned(),
            "2.1.291".to_owned(),
            span_ms,
        )]
    };

    let mut fresh = Observer::default();
    fresh.observe(frame(0, "2.1.289"));
    fresh.observe(frame(11_000, "2.1.289"));
    fresh.observe(frame(13_000, "2.1.291"));
    let drafts = fresh.observe(frame(21_000, "2.1.289"));
    assert_eq!(aggregate_flips(&drafts), flip(8_000));

    let mut long_stable = Observer::default();
    long_stable.observe(frame(0, "2.1.289"));
    long_stable.observe(frame(11_000, "2.1.289"));
    long_stable.observe(frame(3_611_000, "2.1.291"));
    let drafts = long_stable.observe(frame(3_613_000, "2.1.289"));
    assert_eq!(aggregate_flips(&drafts), flip(2_000));
}

#[test]
fn aggregate_reset_credit_signature_ignores_subsecond_precision() {
    let fractional = "2026-11-06T23:39:59.900000Z";
    let frame = |at_ms, count, expiry: &str| {
        let expiry = expiry.parse().unwrap();
        panel_frame(
            at_ms,
            vec![SidebarProviderPanel {
                reset_credits: Some(crate::agents::ResetCredits {
                    count,
                    soonest_expiry: Some(expiry),
                    expiries: vec![expiry],
                    effect: crate::agents::RedeemEffect::RestartsWindow,
                    grants: Vec::new(),
                }),
                ..provider_panel("codex", Vec::new())
            }],
        )
    };
    let flips = [
        (1, "2026-11-06T23:39:59Z"),
        (2, fractional),
        (1, "2026-11-06T23:40:00Z"),
    ]
    .map(|(count, expiry)| {
        let mut observer = Observer::default();
        observer.observe(frame(0, 1, fractional));
        observer.observe(frame(11_000, 1, fractional));
        observer.observe(frame(12_000, count, expiry));
        aggregate_flips(&observer.observe(frame(13_000, 1, fractional)))
    });

    let identity = "provider_field:codex@default:reset_credits";
    assert_eq!(
        flips,
        [
            vec![],
            vec![(
                identity.to_owned(),
                "1@2026-11-06T23:39:59Z".to_owned(),
                "2@2026-11-06T23:39:59Z".to_owned(),
                1_000,
            )],
            vec![(
                identity.to_owned(),
                "1@2026-11-06T23:39:59Z".to_owned(),
                "1@2026-11-06T23:40:00Z".to_owned(),
                1_000,
            )],
        ]
    );
}

#[test]
fn aggregate_oscillation_samples_a_missing_panel_as_absent() {
    let spend_identity = "provider_spend:claude@default";

    let mut blink = Observer::default();
    blink.observe(panel_frame(0, vec![claude_panel(12.34)]));
    blink.observe(panel_frame(11_000, vec![claude_panel(12.34)]));
    assert!(blink.observe(panel_frame(3_611_000, Vec::new())).is_empty());
    let drafts = blink.observe(panel_frame(3_613_000, vec![claude_panel(12.34)]));
    let flips = aggregate_flips(&drafts);
    assert!(
        flips.contains(&(
            spend_identity.to_owned(),
            "1234".to_owned(),
            "<none>".to_owned(),
            2_000
        )),
        "a panel missing from one frame: {flips:?}"
    );
    assert!(
        flips.iter().all(|(_, _, via, _)| via == "<none>"),
        "every key of the login blinks with its panel: {flips:?}"
    );

    let mut closed = Observer::default();
    closed.observe(panel_frame(0, vec![claude_panel(12.34)]));
    closed.observe(panel_frame(11_000, vec![claude_panel(12.34)]));
    closed.observe(panel_frame(12_000, Vec::new()));
    assert!(closed.aggregates.contains_key(spend_identity));
    closed.observe(panel_frame(24_001, Vec::new()));
    assert!(
        !closed.aggregates.contains_key(spend_identity),
        "history outlived the window"
    );
    let drafts = closed.observe(panel_frame(25_000, vec![claude_panel(12.34)]));
    assert_lacks_kind(&drafts, "aggregate_oscillation", "a panel reopened later");
}

#[test]
fn aggregate_reset_reports_spend_drops_only() {
    struct ResetCase {
        name: &'static str,
        key: AggregateKey,
        from: &'static str,
        pulled: Option<&'static str>,
    }

    for case in [
        ResetCase {
            name: "cockpit producer published zero",
            key: AggregateKey::CockpitTally,
            from: "1234",
            pulled: Some("0"),
        },
        ResetCase {
            name: "cockpit consumer zeroed",
            key: AggregateKey::CockpitTally,
            from: "1234",
            pulled: Some("1234"),
        },
        ResetCase {
            name: "workspace spend reset",
            key: AggregateKey::WorkspaceTally,
            from: "500",
            pulled: Some("0"),
        },
        ResetCase {
            name: "provider spend reset",
            key: AggregateKey::ProviderSpend {
                login: "claude@default".parse().unwrap(),
            },
            from: "500",
            pulled: Some("500"),
        },
    ] {
        let mut observer = Observer::default();
        observer.observe(with_aggregate(
            sig(0, Vec::new()),
            case.key.clone(),
            Some(case.from),
            Some(case.from),
        ));
        observer.observe(with_aggregate(
            sig(11_000, Vec::new()),
            case.key.clone(),
            Some(case.from),
            Some(case.from),
        ));

        let drafts = observer.observe(with_aggregate(
            sig(12_000, Vec::new()),
            case.key.clone(),
            Some("0"),
            case.pulled,
        ));

        assert_eq!(
            drafts
                .iter()
                .filter(|draft| matches!(draft.kind, AnomalyKind::AggregateReset { .. }))
                .count(),
            1,
            "wrong aggregate reset count for {}",
            case.name
        );
        assert!(
            drafts.iter().any(|draft| matches!(
                &draft.kind,
                AnomalyKind::AggregateReset {
                    aggregate,
                    from,
                    pulled,
                } if aggregate == &case.key && from == case.from && pulled.as_deref() == case.pulled
            )),
            "missing aggregate reset for {}",
            case.name
        );
    }

    let mut mana_roll = Observer::default();
    mana_roll.observe(with_aggregate(
        sig(0, Vec::new()),
        codex_mana_key(),
        Some("88"),
        Some("88"),
    ));
    mana_roll.observe(with_aggregate(
        sig(11_000, Vec::new()),
        codex_mana_key(),
        Some("88"),
        Some("88"),
    ));
    let drafts = mana_roll.observe(with_aggregate(
        sig(12_000, Vec::new()),
        codex_mana_key(),
        Some("0"),
        Some("0"),
    ));
    assert_lacks_kind(&drafts, "aggregate_reset", "provider mana can roll to zero");

    let mut first_zero = Observer::default();
    first_zero.observe(with_aggregate(
        sig(0, Vec::new()),
        AggregateKey::WorkspaceTally,
        None,
        None,
    ));
    first_zero.observe(with_aggregate(
        sig(11_000, Vec::new()),
        AggregateKey::WorkspaceTally,
        None,
        None,
    ));
    let drafts = first_zero.observe(with_aggregate(
        sig(12_000, Vec::new()),
        AggregateKey::WorkspaceTally,
        Some("0"),
        Some("0"),
    ));
    assert_lacks_kind(&drafts, "aggregate_reset", "first zero");

    let mut warmup_zero = Observer::default();
    warmup_zero.observe(with_aggregate(
        sig(0, Vec::new()),
        AggregateKey::CockpitTally,
        Some("7"),
        Some("7"),
    ));
    assert!(
        warmup_zero
            .observe(with_aggregate(
                sig(1_000, Vec::new()),
                AggregateKey::CockpitTally,
                Some("0"),
                Some("0"),
            ))
            .is_empty()
    );
    let drafts = warmup_zero.observe(with_aggregate(
        sig(11_000, Vec::new()),
        AggregateKey::CockpitTally,
        Some("0"),
        Some("0"),
    ));
    assert_lacks_kind(&drafts, "aggregate_reset", "warmup zero");

    let mut recovery = Observer::default();
    recovery.observe(with_aggregate(
        sig(0, Vec::new()),
        AggregateKey::ProviderSpend {
            login: "claude@default".parse().unwrap(),
        },
        Some("0"),
        Some("0"),
    ));
    recovery.observe(with_aggregate(
        sig(11_000, Vec::new()),
        AggregateKey::ProviderSpend {
            login: "claude@default".parse().unwrap(),
        },
        Some("0"),
        Some("0"),
    ));
    let drafts = recovery.observe(with_aggregate(
        sig(12_000, Vec::new()),
        AggregateKey::ProviderSpend {
            login: "claude@default".parse().unwrap(),
        },
        Some("500"),
        Some("500"),
    ));
    assert_lacks_kind(&drafts, "aggregate_reset", "zero-to-nonzero recovery");
}

#[test]
fn aggregate_backstep_reports_a_version_stepping_down() {
    let frame = |at_ms, version: Option<&str>, pulled: Option<&str>| {
        let panel = |version: Option<&str>| SidebarProviderPanel {
            version: version.map(str::to_owned),
            ..provider_panel("claude", Vec::new())
        };
        let mut committed = snapshot_with_panels(
            WorkspaceId::from_project_root(std::path::Path::new("/repo")),
            vec![panel(version)],
        );
        committed.panes_produced_at_ms = Some(1);
        let mut pulled_snapshot = committed.clone();
        pulled_snapshot.providers = vec![panel(pulled)];
        extract_sig(
            &committed,
            &PulledFrameSig::from_snapshot(&pulled_snapshot),
            &EventStore::default(),
            0,
            0,
            at_ms,
        )
    };
    let backsteps = |drafts: &[AnomalyDraft]| {
        drafts
            .iter()
            .filter_map(|draft| match &draft.kind {
                AnomalyKind::AggregateBackstep {
                    aggregate,
                    from,
                    to,
                    pulled,
                } => Some((
                    aggregate.identity(),
                    from.clone(),
                    to.clone(),
                    pulled.clone(),
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    // A step down long after the last change: no window bounds it.
    let mut observer = Observer::default();
    observer.observe(frame(0, Some("2.1.291"), Some("2.1.291")));
    observer.observe(frame(11_000, Some("2.1.291"), Some("2.1.291")));
    let drafts = observer.observe(frame(3_611_000, Some("2.1.289"), Some("2.1.291")));
    assert_eq!(
        backsteps(&drafts),
        vec![(
            "provider_field:claude@default:version".to_owned(),
            "2.1.291".to_owned(),
            "2.1.289".to_owned(),
            Some("2.1.291".to_owned()),
        )]
    );
    let drafts = observer.observe(frame(3_612_000, Some("2.2.0"), Some("2.2.0")));
    assert_lacks_kind(&drafts, "aggregate_backstep", "a version stepping up");
    let drafts = observer.observe(frame(3_613_000, None, None));
    assert_lacks_kind(&drafts, "aggregate_backstep", "a version going unset");
    let drafts = observer.observe(frame(3_614_000, Some("2.1.0"), None));
    assert_lacks_kind(&drafts, "aggregate_backstep", "a version after unset");

    let mut unparseable = Observer::default();
    unparseable.observe(frame(0, Some("nightly-b"), None));
    unparseable.observe(frame(11_000, Some("nightly-b"), None));
    let drafts = unparseable.observe(frame(12_000, Some("nightly-a"), None));
    assert_lacks_kind(&drafts, "aggregate_backstep", "unparseable versions");

    let mut warmup = Observer::default();
    warmup.observe(frame(0, Some("2.1.291"), None));
    let drafts = warmup.observe(frame(1_000, Some("2.1.289"), None));
    assert_lacks_kind(&drafts, "aggregate_backstep", "warmup");
}

#[test]
fn aggregate_spend_drops_record_only_a_year_reset() {
    let frame = |at_ms, headline: f64, week: f64, month: f64, year: f64| {
        let spent = |usd| SpendWindow {
            usd,
            ..SpendWindow::default()
        };
        panel_frame(
            at_ms,
            vec![SidebarProviderPanel {
                spending: Some(
                    SpendTally {
                        headline: spent(headline),
                        week: spent(week),
                        month: spent(month),
                        year: spent(year),
                        ..Default::default()
                    }
                    .into(),
                ),
                ..provider_panel("codex", Vec::new())
            }],
        )
    };

    let mut observer = Observer::default();
    observer.observe(frame(0, 5.0, 50.0, 500.0, 5000.0));
    observer.observe(frame(11_000, 5.0, 50.0, 500.0, 5000.0));
    // Every window shrinks as entries age out of it, the year included.
    let drafts = observer.observe(frame(12_000, 4.0, 40.0, 400.0, 4000.0));
    assert!(drafts.is_empty(), "ageing spend: {:?}", drafts.len());

    let drafts = observer.observe(frame(13_000, 0.0, 0.0, 0.0, 0.0));
    assert_eq!(drafts.len(), 1, "one edge writes one record");
    assert!(matches!(
        &drafts[0].kind,
        AnomalyKind::AggregateReset { aggregate, from, .. }
            if aggregate.identity() == "provider_spend:codex@default" && from == "400000"
    ));
}

#[test]
fn aggregate_spend_signature_quantizes_to_cents() {
    let frame = extracted_spend_sig(0, 1.234, 1.236);
    let cockpit = frame
        .aggregates
        .iter()
        .find(|aggregate| aggregate.key == AggregateKey::CockpitTally)
        .expect("cockpit aggregate");
    assert_eq!(cockpit.committed.as_deref(), Some("123"));
    assert_eq!(cockpit.pulled.as_deref(), Some("124"));

    let mut observer = Observer::default();
    observer.observe(extracted_spend_sig(0, 1.2340, 1.2340));
    observer.observe(extracted_spend_sig(11_000, 1.2344, 1.2344));
    let drafts = observer.observe(extracted_spend_sig(12_000, 1.2340, 1.2340));
    assert_lacks_kind(&drafts, "aggregate_oscillation", "same rounded cents");
}

#[test]
fn order_flap_reports_only_stable_membership_reorders() {
    let mut observer = Observer::default();
    observer.observe(sig(0, vec![row("a", "p1", "main"), row("b", "p2", "main")]));
    observer.observe(sig(
        11_000,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    observer.observe(sig(
        12_000,
        vec![row("b", "p2", "main"), row("a", "p1", "main")],
    ));
    let drafts = observer.observe(sig(
        13_000,
        vec![row("a", "p1", "main"), row("b", "p2", "main")],
    ));
    assert!(drafts.iter().any(|draft| matches!(
        &draft.kind,
        AnomalyKind::OrderFlap {
            group_key,
            order,
            via_order,
            ..
        } if group_key == "main"
            && order == &vec!["a".to_owned(), "b".to_owned()]
            && via_order == &vec!["b".to_owned(), "a".to_owned()]
    )));

    for (name, via) in [
        (
            "membership changes under same stable edge",
            vec![row("a", "p1", "main"), row("c", "p3", "main")],
        ),
        (
            "same-count membership changes",
            vec![row("b", "p2", "main"), row("c", "p3", "main")],
        ),
    ] {
        let mut observer = Observer::default();
        observer.observe(sig(0, vec![row("a", "p1", "main"), row("b", "p2", "main")]));
        observer.observe(sig(
            11_000,
            vec![row("a", "p1", "main"), row("b", "p2", "main")],
        ));
        observer.observe(sig(12_000, via));
        let drafts = observer.observe(sig(
            13_000,
            vec![row("a", "p1", "main"), row("b", "p2", "main")],
        ));
        assert_lacks_kind(&drafts, "order_flap", name);
    }
}

#[test]
fn order_flap_measures_time_away() {
    let ab = || vec![row("a", "p1", "main"), row("b", "p2", "main")];
    let ba = || vec![row("b", "p2", "main"), row("a", "p1", "main")];
    let run = |via_at_ms: u64, back_at_ms: u64| {
        let mut observer = Observer::default();
        observer.observe(sig(0, ab()));
        observer.observe(sig(11_000, ab()));
        observer.observe(sig(via_at_ms, ba()));
        order_flaps(&observer.observe(sig(back_at_ms, ab())))
    };
    let flap = |span_ms| {
        vec![(
            vec!["a".to_owned(), "b".to_owned()],
            vec!["b".to_owned(), "a".to_owned()],
            span_ms,
        )]
    };

    assert_eq!(
        run(3_611_000, 3_613_000),
        flap(2_000),
        "a flip on an order stable for an hour"
    );
    assert_eq!(
        run(12_000, 19_000),
        flap(7_000),
        "return at exactly the window"
    );
    assert_eq!(run(12_000, 19_001), Vec::new(), "away past the window");
}

#[test]
fn order_flap_reports_reorders_explained_only_by_calm_status_churn() {
    let frame = |at_ms, b_first: bool, b_status: &str| {
        let a = row_with_status("a", "p1", "main", "idle");
        let b = row_with_status("b", "p2", "main", b_status);
        sig(at_ms, if b_first { vec![b, a] } else { vec![a, b] })
    };
    let actual = [
        (
            "short turn moves the row up and back",
            vec![
                frame(0, false, "idle"),
                frame(11_000, false, "idle"),
                frame(3_611_000, true, "running"),
                frame(3_613_000, false, "idle"),
            ],
        ),
        (
            "status reaches the snapshot a frame before the order",
            vec![
                frame(0, false, "idle"),
                frame(11_000, false, "idle"),
                frame(12_000, false, "running"),
                frame(13_000, true, "running"),
                frame(14_000, false, "idle"),
            ],
        ),
        (
            "status returns a frame before the order",
            vec![
                frame(0, false, "idle"),
                frame(11_000, false, "idle"),
                frame(12_000, true, "running"),
                frame(13_000, true, "idle"),
                frame(14_000, false, "idle"),
            ],
        ),
    ]
    .map(|(name, frames)| {
        let mut observer = Observer::default();
        let drafts = frames
            .into_iter()
            .flat_map(|frame| observer.observe(frame))
            .collect::<Vec<_>>();
        (name, order_flaps(&drafts).len())
    });
    assert_eq!(actual.map(|(_, count)| count), [1; 3], "{actual:?}");
}

#[test]
fn process_reorders_are_explained_by_derived_stamps_and_bands() {
    let path = std::path::Path::new("/repo");
    for (input, changed_birth) in [("stamp", 9_999), ("cooling", 8_000), ("archive", 7_000)] {
        let frame = |at_ms, changed| {
            let mut rows = ["a", "b"]
                .map(|id| {
                    let birth = if id == "b" && changed {
                        changed_birth
                    } else {
                        10_000
                    };
                    let mut row = activity_row(
                        false,
                        None,
                        jiff::Timestamp::from_millisecond(birth).unwrap(),
                        path,
                    );
                    row.id = id.to_owned();
                    let mut pane = crate::sidebar::test_support::pane(id, "zsh", "/repo");
                    pane.first_seen_at_ms = Some(birth as u64);
                    row.pane = Some(pane);
                    row
                })
                .to_vec();
            if changed {
                rows.reverse();
            }
            let mut snapshot = SidebarSnapshot::build_with_agents(
                WorkspaceId::from_project_root(path),
                Vec::new(),
                jiff::Timestamp::from_millisecond(10_000).unwrap(),
            );
            snapshot.panes_produced_at_ms = Some(1);
            snapshot.attention.inactive_after_secs = std::num::NonZeroU32::new(1).unwrap();
            snapshot.attention.archive_after_secs = std::num::NonZeroU32::new(2).unwrap();
            snapshot.worktree_groups = vec![worktree_group(path, rows)].into();
            crate::sidebar::attention::AttentionStamps::default().derive(&mut snapshot);
            let frame = extract_sig(
                &snapshot,
                &PulledFrameSig::from_snapshot(&snapshot),
                &EventStore::default(),
                0,
                0,
                at_ms,
            );
            let b = frame.rows.iter().find(|row| row.row_id == "b").unwrap();
            assert_eq!(
                b.attention_at_ms,
                Some(if changed { changed_birth } else { 10_000 })
            );
            assert_eq!(b.inactive, changed && input != "stamp");
            assert_eq!(b.archived, changed && input == "archive");
            assert!(!b.top);
            frame
        };
        let mut observer = Observer::default();
        observer.observe(frame(0, false));
        observer.observe(frame(11_000, false));
        observer.observe(frame(12_000, true));
        assert!(
            order_flaps(&observer.observe(frame(14_000, false))).is_empty(),
            "{input}"
        );
    }
}

#[test]
fn order_flap_is_quiet_when_zone_band_or_stamp_explains_it() {
    let actual = ["zone", "cooling", "archive", "stamp"].map(|input| {
        let frame = |at_ms, b_first, changed| {
            let a = row("a", "p1", "main");
            let mut b = row("b", "p2", "main");
            if changed {
                match input {
                    "zone" => {
                        b.top = true;
                        b.attention_status = Some("waiting".into());
                    }
                    "cooling" => b.inactive = true,
                    "archive" => b.archived = true,
                    _ => b.attention_at_ms = Some(1),
                }
            }
            sig(at_ms, if b_first { vec![b, a] } else { vec![a, b] })
        };
        let mut observer = Observer::default();
        observer.observe(frame(0, false, false));
        observer.observe(frame(11_000, false, false));
        observer.observe(frame(12_000, true, true));
        order_flaps(&observer.observe(frame(14_000, false, false))).len()
    });
    assert_eq!(actual, [0; 4]);
}

#[test]
fn order_flap_ignores_a_status_change_on_a_row_that_kept_its_place() {
    let frame = |at_ms, b_first: bool, c_status: &str| {
        let a = row_with_status("a", "p1", "main", "idle");
        let b = row_with_status("b", "p2", "main", "idle");
        let c = row_with_status("c", "p3", "main", c_status);
        sig(
            at_ms,
            if b_first {
                vec![b, a, c]
            } else {
                vec![a, b, c]
            },
        )
    };
    let mut observer = Observer::default();
    observer.observe(frame(0, false, "idle"));
    observer.observe(frame(11_000, false, "idle"));
    observer.observe(frame(12_000, true, "idle"));
    let flaps = order_flaps(&observer.observe(frame(14_000, false, "running")));

    let order = ["a", "b", "c"].map(str::to_owned).to_vec();
    let via_order = ["b", "a", "c"].map(str::to_owned).to_vec();
    assert_eq!(flaps, vec![(order, via_order, 2_000)]);
}

#[test]
fn historical_detector_state_prunes_after_row_absence_window() {
    let mut observer = Observer::default();
    observer.observe(sig(0, vec![row_with_status("a", "p1", "main", "running")]));
    observer.observe(sig(
        11_000,
        vec![row_with_status("a", "p1", "main", "running")],
    ));
    observer.observe(sig(
        12_000,
        vec![row_with_status("a", "p1", "main", "waiting")],
    ));
    assert!(observer.values.keys().any(|(row_id, _)| row_id == "a"));
    assert!(observer.last_status.contains_key("a"));
    assert!(observer.status_transitions.contains_key("a"));

    observer.observe(sig(13_000, Vec::new()));
    observer.observe(sig(21_001, Vec::new()));

    assert!(!observer.values.keys().any(|(row_id, _)| row_id == "a"));
    assert!(!observer.last_status.contains_key("a"));
    assert!(!observer.status_transitions.contains_key("a"));
}
