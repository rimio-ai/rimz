use super::*;
use rimz::diag::record::{
    AnomalyKind, DiagEnvelope, DiagEvent, EventsSig, FrameStamp, HostedCarryDropReason,
    LocalSessionBindRejectReason, PaneDropEvidence, PaneDropViewEvidence, TickLoop,
    WorkPaneBoundaryMove,
};
use rimz::ids::LinkTier;

#[test]
fn storage_folders_warn_only_above_limit_without_a_sweep() {
    use rimz::config::HistoryRetention::{Duration, Forever};
    use rimz::disk::paths::Class;

    let cases = [
        (Class::Shared, 150_001, Forever, (true, true)),
        (Class::Shared, 150_000, Forever, (true, false)),
        (Class::Shared, 0, Forever, (true, false)),
        (Class::Cache, 150_001, Forever, (true, true)),
        (Class::TeamNotes, 150_001, Forever, (true, true)),
        (
            Class::TeamNotes,
            150_001,
            Duration(std::time::Duration::from_secs(86_400)),
            (false, false),
        ),
        (Class::Log, 1_000_000, Forever, (false, false)),
        (Class::Records, 1_000_000, Forever, (false, false)),
        (Class::Audit, 1_000_000, Forever, (false, false)),
        (Class::Owned, 1_000_000, Forever, (false, false)),
        (Class::Tmp, 1_000_000, Forever, (false, false)),
        (Class::Out, 1_000_000, Forever, (false, false)),
        (Class::Locks, 1_000_000, Forever, (false, false)),
    ];
    let actual = cases.map(|(class, entries, retention, _)| {
        let row = storage_folder(measured_storage_folder(class, entries, None), retention);
        (row.never_swept, row.fix.is_some())
    });
    assert_eq!(actual, cases.map(|(_, _, _, expected)| expected));
}

#[test]
fn storage_fixes_name_the_folder_largest_child_and_class_remedy() {
    use rimz::config::HistoryRetention::Forever;
    use rimz::disk::paths::Class;
    use rimz::disk::usage::LargestDirectory;

    let cases = [
        (Class::Shared, "remove by hand"),
        (
            Class::Cache,
            "`rimz reset` clears it but restarts the room with no agents",
        ),
        (
            Class::TeamNotes,
            "rimz config set gc.team_notes_retention 30d",
        ),
    ];
    let actual = cases.map(|(class, remedy)| {
        [false, true].map(|with_largest| {
            let largest = with_largest.then(|| LargestDirectory {
                name: "runaway".into(),
                entries: 150_001,
            });
            let folder = measured_storage_folder(class, 150_002, largest);
            let path = folder.path.display().to_string();
            let row = storage_folder(folder, Forever);
            let json = serde_json::to_value(&row).unwrap();
            let Some(fix) = row.fix else { return false };
            fix.contains(&path)
                && fix.contains(remedy)
                && if with_largest {
                    fix.contains(&format!("{path}/runaway"))
                        && fix.contains("150001")
                        && json["largest"]
                            == serde_json::json!({"name": "runaway", "entries": 150_001})
                } else {
                    !fix.contains("largest") && json.get("largest").is_none()
                }
        })
    });
    assert_eq!(actual, [[true; 2]; 3]);
}

fn measured_storage_folder(
    class: rimz::disk::paths::Class,
    entries: u64,
    largest: Option<rimz::disk::usage::LargestDirectory>,
) -> rimz::disk::usage::FolderStorage {
    rimz::disk::usage::FolderStorage {
        class,
        path: PathBuf::from(format!("/room/{}", class.dir_name())),
        present: true,
        entries,
        bytes: 1024,
        largest,
    }
}

#[test]
fn hook_drainer_diagnostics_contain_short_gaps_and_investigate_even_recovered_outages() {
    let cases = [
        (
            "hook_drainer_reconnected",
            None,
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
        (
            "hook_drainer_unreachable",
            None,
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            "hook_drainer_unreachable",
            Some(12_000),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
    ];
    let results = cases.map(|(kind, recovered, state, impact)| {
        let wire = serde_json::json!({
            "kind": kind, "agent_kind": "claude", "agent_name": "coder",
            "since_ms": 100, "gap_ms": 650, "error": null,
            "recovered_after_ms": recovered,
        });
        serde_json::from_value::<DiagEvent>(wire)
            .is_ok_and(|event| classify_diagnostic(&event, event.severity()) == (state, impact))
    });
    assert_eq!(results, [true; 3]);
}

#[test]
fn hook_drainer_incidents_fold_agents_and_recovery_without_downgrading() {
    let results = ["hook_drainer_reconnected", "hook_drainer_unreachable"].map(|kind| {
        let records = [None, Some(12_000)]
            .into_iter()
            .enumerate()
            .map(|(i, recovered)| {
                let event = serde_json::from_value::<DiagEvent>(serde_json::json!({
                    "kind": kind, "agent_kind": "claude",
                    "agent_name": if i == 0 { "coder" } else { "reviewer" },
                    "since_ms": 100 + i, "gap_ms": 650, "error": null,
                    "recovered_after_ms": recovered,
                }))
                .ok()?;
                Some(diag_record(1000 + i as u64, event))
            })
            .collect::<Option<Vec<_>>>();
        let Some(records) = records else { return false };
        let incidents = diagnostic_incidents(records, 12, None, 2000).incidents;
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].record_count, 2);
        let expected = if kind == "hook_drainer_reconnected" {
            (model::DoctorState::Contained, model::DoctorImpact::Info)
        } else {
            (model::DoctorState::Investigate, model::DoctorImpact::Warn)
        };
        assert_eq!((incidents[0].state, incidents[0].impact), expected);
        true
    });
    assert_eq!(results, [true; 2], "one reload must fold across agents");
}

#[test]
fn scoped_bind_repairs_recover_and_failures_need_investigation() {
    let cases = [
        (
            "scoped_bind_restored",
            model::DoctorState::Recovered,
            model::DoctorImpact::Info,
        ),
        (
            "scoped_bind_restore_failed",
            model::DoctorState::Investigate,
            model::DoctorImpact::Alarm,
        ),
    ];
    let results = cases.map(|(kind, state, impact)| {
        let mut wire = serde_json::json!({
            "kind": kind, "agent_kind": "claude", "paths": ["/home/user/.gitconfig"],
        });
        if kind == "scoped_bind_restore_failed" {
            wire["error"] = "mount: permission denied".into();
        }
        let event = serde_json::from_value::<DiagEvent>(wire);
        (
            kind,
            event.is_ok_and(|event| {
                classify_diagnostic(&event, event.severity()) == (state, impact)
            }),
        )
    });
    assert_eq!(
        results,
        [
            ("scoped_bind_restored", true),
            ("scoped_bind_restore_failed", true)
        ]
    );
}

#[test]
fn sidebar_view_repairs_are_recovered_information() {
    let event = serde_json::from_value::<DiagEvent>(serde_json::json!({
        "kind": "sidebar_view_repaired", "view": "@0",
        "closed": ["tmux:%1"], "added": "tmux:%2",
    }));
    assert!(
        event.is_ok(),
        "doctor must recognize a view repair: {event:?}"
    );
    let event = event.unwrap();
    assert_eq!(
        classify_diagnostic(&event, event.severity()),
        (model::DoctorState::Recovered, model::DoctorImpact::Info)
    );
}

#[test]
fn workflow_runs_a_pass_ended_are_contained_information() {
    let event = serde_json::from_value::<DiagEvent>(serde_json::json!({
        "kind": "workflow_runs_ended", "runs": ["wf_0190b8172c0070008000000000000001"],
        "causes": ["1 written by an older RimZ (record version 3)"],
        "released": [],
    }));
    assert!(
        event.is_ok(),
        "doctor must recognize a workflow pass: {event:?}"
    );
    let event = event.unwrap();
    assert_eq!(
        classify_diagnostic(&event, event.severity()),
        (model::DoctorState::Contained, model::DoctorImpact::Info)
    );
}

#[test]
fn sidebar_view_repair_failures_need_investigation_as_warnings() {
    let event = serde_json::from_value::<DiagEvent>(serde_json::json!({
        "kind": "sidebar_view_repair_failed", "view": "@0", "step": "close",
        "pane": "tmux:%1", "error": "kill-pane: can't find pane",
    }));
    assert!(
        event.is_ok(),
        "doctor must recognize a failed view repair: {event:?}"
    );
    let event = event.unwrap();
    assert_eq!(
        classify_diagnostic(&event, event.severity()),
        (model::DoctorState::Investigate, model::DoctorImpact::Warn)
    );
}

#[test]
fn frozen_presence_roster_is_an_actionable_warning() {
    let event = serde_json::from_value::<DiagEvent>(serde_json::json!({
        "kind": "presence_roster_stale", "session_name": "frozen-room",
        "ghost_panes": ["zellij:terminal_3"],
        "produced_at_ms": 200, "observed_at_ms": 100,
    }));
    assert!(
        event.is_ok(),
        "doctor must recognize a frozen roster: {event:?}"
    );
    let event = event.unwrap();
    assert_eq!(
        classify_diagnostic(&event, event.severity()),
        (model::DoctorState::Investigate, model::DoctorImpact::Warn)
    );
    let incidents = diagnostic_incidents(vec![diag_record(1, event)], 12, None, 2).incidents;
    assert_eq!(incidents.len(), 1);
    let summary = &incidents[0].summary;
    assert!(
        summary.contains("frozen-room") && summary.contains("frozen"),
        "{summary}"
    );
    assert!(summary.contains("reattach or restart"), "{summary}");
}

#[test]
fn remote_control_status_preserves_host_readiness_labels() {
    use RemoteControlHost::{Claude, Codex};
    use RuntimeControlLiveness::{Down, Unknown, Up};
    use RuntimeControlReadiness::{Blocked, Disabled, Ready, Uninstalled};

    // The issue constructor is library-private; obtain one through the public capability.
    let home = tempfile::tempdir().unwrap();
    let login_env = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        home.path().to_str().unwrap().to_owned(),
    )]);
    let Uninstalled(issue) = rimz::agents::find_definition("codex")
        .unwrap()
        .runtime_control_readiness(true, &login_env, None)
    else {
        panic!("empty Codex home has no managed install");
    };
    let ready = Ready { host_argv: None };
    let uninstalled = Uninstalled(issue.clone());
    let blocked = Blocked(issue);
    for (host, readiness, liveness, expected) in [
        (Claude, &ready, Some(Up), ("ready, host serving", true)),
        (
            Claude,
            &ready,
            Some(Down),
            ("ready, but the host stopped serving this project", false),
        ),
        (Claude, &ready, Some(Unknown), ("ready", true)),
        (Claude, &ready, None, ("ready", true)),
        (Claude, &uninstalled, None, ("enabled, not on PATH", false)),
        (Claude, &blocked, None, ("enabled, blocked", false)),
        (Claude, &Disabled, None, ("ready", true)),
        (
            Codex,
            &uninstalled,
            None,
            ("enabled, managed install missing", false),
        ),
        (
            Codex,
            &blocked,
            None,
            ("enabled, managed install missing", false),
        ),
        (Codex, &ready, None, ("ready", true)),
        (Codex, &Disabled, None, ("ready", true)),
    ] {
        assert_eq!(
            remote_control_status(host, readiness, liveness),
            expected,
            "{host:?}, {readiness:?}, {liveness:?}"
        );
    }
}

#[test]
fn a_waived_host_reads_off_for_this_run_and_keeps_its_blocker_visible() {
    use RemoteControlHost::Claude;

    let home = tempfile::tempdir().unwrap();
    let login_env = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        home.path().to_str().unwrap().to_owned(),
    )]);
    let rimz::agents::runtime_control::RuntimeControlReadiness::Uninstalled(issue) =
        rimz::agents::find_definition("codex")
            .unwrap()
            .runtime_control_readiness(true, &login_env, None)
    else {
        panic!("empty Codex home has no managed install");
    };
    let blocked = RuntimeControlReadiness::Blocked(issue);

    let waived = remote_agent(Claude, &blocked, true, None);
    assert_eq!(waived.detail, "off for this run (skipped at room birth)");
    assert!(waived.ready);
    assert!(waived.blocker.is_some());

    let live = remote_agent(Claude, &blocked, false, None);
    assert_eq!(live.detail, "enabled, blocked");
    assert!(live.blocker.is_none());
}

fn sidebar(raw: &str) -> rimz::SidebarInstanceId {
    rimz::SidebarInstanceId::parse(raw).expect("valid sidebar id")
}

fn heartbeat(
    session_name: &str,
    instance_id: &str,
    pane: Option<&str>,
) -> rimz::wakeup::heartbeat::SidebarHeartbeat {
    heartbeat_on(rimz::MuxName::Zellij, session_name, instance_id, pane)
}

fn heartbeat_on(
    mux: rimz::MuxName,
    session_name: &str,
    instance_id: &str,
    pane: Option<&str>,
) -> rimz::wakeup::heartbeat::SidebarHeartbeat {
    rimz::wakeup::heartbeat::SidebarHeartbeat::new(
        rimz::WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
        sidebar(instance_id),
        mux,
        session_name,
        "/tmp/sidebar.sock".into(),
        pane.map(|pane| rimz::PaneId::parse(pane).unwrap()),
    )
}

fn diag_record(at_ms: u64, event: DiagEvent) -> DiagEnvelope {
    DiagEnvelope::new(
        rimz::WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
        "rimz-test".to_owned(),
        None,
        at_ms,
        event,
    )
}

fn topology_writer(
    plugin_id: u32,
    loaded_at_ms: u64,
) -> rimz::mux::zellij::pane_topology::TopologyWriter {
    rimz::mux::zellij::pane_topology::TopologyWriter {
        plugin_id,
        client_id: None,
        loaded_at_ms,
        build: None,
        config: None,
    }
}

fn identified_topology_writer(
    plugin_id: u32,
    loaded_at_ms: u64,
    build: &str,
) -> rimz::mux::zellij::pane_topology::TopologyWriter {
    rimz::mux::zellij::pane_topology::TopologyWriter {
        plugin_id,
        client_id: None,
        loaded_at_ms,
        build: Some(build.to_owned()),
        config: Some(format!("{build}-config")),
    }
}

fn plugin_span(
    plugin_id: u32,
    loaded_at_ms: u64,
    build: Option<&str>,
    last_at_ms: u64,
) -> rimz::diag::plugin_presence::PluginPresenceSpan {
    rimz::diag::plugin_presence::PluginPresenceSpan {
        plugin_id,
        loaded_at_ms,
        build: build.map(str::to_owned),
        sample_count: 2,
        first_at_ms: last_at_ms.saturating_sub(100),
        last_at_ms,
        zellij_version: Some("0.44.3".to_owned()),
        page_growth: 1,
        byte_growth: 65_536,
        commands_completed_delta: 2,
        commands_succeeded_delta: Some(1),
        stale_writer_rejections_delta: Some(0),
        topology_failures_delta: Some(0),
        other_failures_delta: Some(0),
        last_failure: None,
    }
}

fn ready_presence_plugins(
    value: Option<model::Probe<model::PresencePlugins>>,
) -> model::PresencePlugins {
    match value {
        Some(model::Probe::Ready(plugins)) => plugins,
        other => panic!("expected ready presence plugins, got {other:?}"),
    }
}

fn tick_breach(since_ms: u64, recovered_after_ms: Option<u64>, over_ticks: u32) -> DiagEvent {
    DiagEvent::TickBudgetBreach {
        tick_loop: TickLoop::Fetch,
        over_ticks,
        last_wall_ms: 1_100,
        last_mux_wait_ms: 0,
        last_fold_bytes: 0,
        last_spawns: 0,
        wall_ms: 1_500,
        mux_wait_ms: 0,
        fold_bytes: 0,
        spawns: 0,
        budget_wall_ms: 1_000,
        budget_mux_wait_ms: 5_000,
        budget_fold_bytes: 262_144,
        budget_spawns: 32,
        since_ms,
        recovered_after_ms,
        spawns_by_step: Default::default(),
        wall_ms_by_step: Default::default(),
    }
}

fn frame_anomaly(produced_at_ms: u64) -> DiagEvent {
    DiagEvent::FrameAnomaly {
        anomaly: AnomalyKind::RosterFlap {
            rows_before: 2,
            empty_at_ms: 10,
            restored_at_ms: 20,
            rows_after: 2,
        },
        window_ms: Some(10),
        frame: FrameStamp {
            produced_at_ms: Some(produced_at_ms),
            rows: 2,
            agents: 2,
            processes: 0,
            pulled_rows: Some(2),
            pulled_panes_produced_at_ms: Some(produced_at_ms),
        },
        events_recent: EventsSig::default(),
        gate_reject_streak: 0,
        health_failure_streak: 0,
        dropped_msgs: 0,
    }
}

/// A presence flap stamped with the frame the row went missing on, returning at
/// `back_at_ms` — the field that varies across renderers observing one fault.
fn presence_flap(onset_produced_at_ms: u64, back_at_ms: u64) -> DiagEvent {
    DiagEvent::FrameAnomaly {
        anomaly: AnomalyKind::RowPresenceFlap {
            row_id: "zellij:terminal_6".to_owned(),
            pane_id: Some("zellij:terminal_6".to_owned()),
            gone_at_ms: 1_000,
            back_at_ms,
            gap_evidence: None,
        },
        window_ms: Some(7_000),
        frame: FrameStamp {
            produced_at_ms: Some(onset_produced_at_ms),
            rows: 1,
            agents: 1,
            processes: 0,
            pulled_rows: Some(1),
            pulled_panes_produced_at_ms: Some(onset_produced_at_ms),
        },
        events_recent: EventsSig::default(),
        gate_reject_streak: 0,
        health_failure_streak: 0,
        dropped_msgs: 0,
    }
}

#[test]
fn tmux_poll_presence_is_expected_when_watch_attached() {
    for stamp_age_ms in [None, Some(61_000)] {
        let presence = tmux_poll_presence(stamp_age_ms, true, true);
        match presence {
            model::Presence::Poll {
                reason, expected, ..
            } => {
                assert!(
                    expected,
                    "attached watch is the expected idle polling state"
                );
                assert!(reason.contains("live tmux watch attached"), "{reason}");
                if stamp_age_ms.is_some() {
                    assert!(reason.contains("last poke 61s ago"), "{reason}");
                } else {
                    assert!(!reason.contains("last poke"), "{reason}");
                }
                assert!(!reason.contains("old tmux"), "{reason}");
            }
            other => panic!("expected poll verdict, got {other:?}"),
        }
    }
}

#[test]
fn presence_plugins_classify_active_rejected_and_inactive_generations() {
    let now_ms = 1_000_000;
    let active = identified_topology_writer(49, 300, "desired-build");
    let rejected = identified_topology_writer(41, 200, "old-build");
    let cache = rimz::mux::zellij::pane_topology::PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms: now_ms,
        writer: Some(active),
        focused_pane: None,
        clients_withheld: false,
        clients: None,
        panes: Vec::new(),
    };
    let conflict = rimz::sidebar::presence::TopologyWriterConflict {
        stale_writer: Some(rejected),
        accepted_writer: cache.writer.clone(),
        rejected_count: 4,
        last_ms: now_ms.saturating_sub(1_000),
        last_diag_ms: now_ms.saturating_sub(1_000),
    };
    let desired = rimz::mux::zellij::pane_topology::PresenceDesired {
        build: "desired-build".to_owned(),
        config: "desired-config".to_owned(),
        recorded_at_ms: now_ms,
    };

    let plugins = ready_presence_plugins(presence_plugins_view(
        Ok(vec![49, 41]),
        vec![
            plugin_span(49, 300, None, now_ms.saturating_sub(2_000)),
            plugin_span(31, 100, Some("old-build"), now_ms.saturating_sub(3_000)),
        ],
        Some(&cache),
        Some(&conflict),
        Some(&desired),
        vec!["/tmp/plugin-presence.log.jsonl".to_owned()],
        now_ms,
    ));

    assert_eq!(plugins.desired_build.as_deref(), Some("desired-build"));
    assert_eq!(plugins.rows.len(), 2);
    assert_eq!(plugins.rows[0].plugin_id, 49);
    assert_eq!(plugins.rows[0].loaded_at_ms, Some(300));
    assert_eq!(plugins.rows[0].status, model::PresencePluginStatus::Active);
    assert_eq!(plugins.rows[0].build.as_deref(), Some("desired-build"));
    assert!(plugins.rows[0].telemetry.is_some());
    assert!(!plugins.rows[0].outdated);
    assert_eq!(plugins.rows[1].plugin_id, 41);
    assert_eq!(plugins.rows[1].loaded_at_ms, Some(200));
    assert_eq!(
        plugins.rows[1].status,
        model::PresencePluginStatus::Rejected
    );
    assert_eq!(plugins.rows[1].rejected_count, Some(4));
    assert!(plugins.rows[1].outdated);
    assert!(plugins.rows[1].telemetry.is_none());
    assert_eq!(plugins.history, vec!["/tmp/plugin-presence.log.jsonl"]);
    assert!(plugins.rows.iter().all(|row| row.plugin_id != 31));
}

#[test]
fn presence_plugins_pick_newest_generation_unless_fresh_writer_names_one() {
    let now_ms = 1_000_000;
    let spans = vec![
        plugin_span(7, 100, Some("old"), now_ms - 2_000),
        plugin_span(7, 200, Some("new"), now_ms - 1_000),
    ];
    let newest = ready_presence_plugins(presence_plugins_view(
        Ok(vec![7]),
        spans.clone(),
        None,
        None,
        None,
        Vec::new(),
        now_ms,
    ));
    assert_eq!(newest.rows.len(), 1);
    assert_eq!(newest.rows[0].loaded_at_ms, Some(200));
    assert_eq!(newest.rows[0].build.as_deref(), Some("new"));

    let cache = rimz::mux::zellij::pane_topology::PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms: now_ms,
        writer: Some(identified_topology_writer(7, 100, "old")),
        focused_pane: None,
        clients_withheld: false,
        clients: None,
        panes: Vec::new(),
    };
    let writer = ready_presence_plugins(presence_plugins_view(
        Ok(vec![7]),
        spans,
        Some(&cache),
        None,
        None,
        Vec::new(),
        now_ms,
    ));
    assert_eq!(writer.rows.len(), 1);
    assert_eq!(writer.rows[0].loaded_at_ms, Some(100));
    assert_eq!(writer.rows[0].build.as_deref(), Some("old"));
    assert_eq!(writer.rows[0].status, model::PresencePluginStatus::Active);
}

#[test]
fn presence_plugins_omit_dead_ids_and_keep_bare_live_ids() {
    let now_ms = 1_000_000;
    let plugins = ready_presence_plugins(presence_plugins_view(
        Ok(vec![88]),
        vec![plugin_span(31, 100, Some("dead"), now_ms - 1_000)],
        None,
        None,
        None,
        Vec::new(),
        now_ms,
    ));

    assert_eq!(plugins.rows.len(), 1);
    assert_eq!(plugins.rows[0].plugin_id, 88);
    assert_eq!(plugins.rows[0].loaded_at_ms, None);
    assert_eq!(plugins.rows[0].build, None);
    assert_eq!(
        plugins.rows[0].status,
        model::PresencePluginStatus::Inactive
    );
    assert!(plugins.rows[0].telemetry.is_none());
}

#[test]
fn presence_plugins_report_live_listing_unavailable_without_history_fallback() {
    let value = presence_plugins_view(
        Err("list-panes failed".to_owned()),
        vec![plugin_span(31, 100, Some("dead"), 900_000)],
        None,
        None,
        None,
        vec!["/tmp/plugin-presence.log.jsonl".to_owned()],
        1_000_000,
    );

    match value {
        Some(model::Probe::Unavailable { error, .. }) => assert_eq!(error, "list-panes failed"),
        other => panic!("expected unavailable presence plugins, got {other:?}"),
    }
}

#[test]
fn presence_plugins_suppress_empty_live_view_without_desired_build() {
    assert!(
        presence_plugins_view(
            Ok(Vec::new()),
            Vec::new(),
            None,
            None,
            None,
            Vec::new(),
            1_000_000,
        )
        .is_none()
    );

    let desired = rimz::mux::zellij::pane_topology::PresenceDesired {
        build: "desired-build".to_owned(),
        config: "desired-config".to_owned(),
        recorded_at_ms: 1_000_000,
    };
    let plugins = ready_presence_plugins(presence_plugins_view(
        Ok(Vec::new()),
        Vec::new(),
        None,
        None,
        Some(&desired),
        Vec::new(),
        1_000_000,
    ));
    assert!(plugins.rows.is_empty());
}

#[test]
fn tmux_poll_presence_is_expected_without_sidebar() {
    for stamp_age_ms in [None, Some(61_000)] {
        let presence = tmux_poll_presence(stamp_age_ms, false, false);
        match presence {
            model::Presence::Poll {
                reason, expected, ..
            } => {
                assert!(expected, "no sidebar is the expected polling state");
                assert!(reason.contains("no sidebar running"), "{reason}");
                assert!(!reason.contains("last poke"), "{reason}");
                assert!(!reason.contains("old tmux"), "{reason}");
            }
            other => panic!("expected poll verdict, got {other:?}"),
        }
    }
}

#[test]
fn tmux_poll_presence_warns_when_sidebar_lacks_watch() {
    let presence = tmux_poll_presence(Some(61_000), true, false);
    match presence {
        model::Presence::Poll {
            reason,
            expected,
            summary,
            fix,
        } => {
            assert!(!expected, "running sidebar without a watch is unhealthy");
            assert!(
                reason.contains("live tmux watch is not attached"),
                "{reason}"
            );
            assert!(!reason.contains("last poke"), "{reason}");
            assert!(!reason.contains("old tmux"), "{reason}");
            assert!(!summary.unwrap().contains("rimz reload"));
            assert_eq!(fix, Some("reattach or run `rimz reload`"));
        }
        other => panic!("expected poll verdict, got {other:?}"),
    }
}

#[test]
fn a_different_cache_writer_supersedes_the_conflict() {
    let older = Some(topology_writer(1, 100));
    let newer = Some(topology_writer(2, 200));

    assert!(topology_conflict_superseded(older.as_ref(), None));
    assert!(topology_conflict_superseded(newer.as_ref(), older.as_ref()));
    assert!(!topology_conflict_superseded(
        older.as_ref(),
        older.as_ref()
    ));
    assert!(topology_conflict_superseded(older.as_ref(), newer.as_ref()));
    assert!(topology_conflict_superseded(None, newer.as_ref()));
    assert!(!topology_conflict_superseded(None, None));
}

#[test]
fn diagnostic_incidents_collapse_same_episode_records() {
    let incidents = diagnostic_incidents(
        vec![
            diag_record(1, tick_breach(10, None, 5)),
            diag_record(2, tick_breach(10, None, 6)),
        ],
        12,
        None,
        0,
    )
    .incidents;

    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].last_at_ms, 2);
    assert_eq!(incidents[0].record_count, 2);
    assert!(incidents[0].summary.contains("over budget for 6 ticks"));
}

fn hook_lag(lag_ms: u64, pending_bytes: u64) -> DiagEvent {
    DiagEvent::HookDrainLag {
        ingress: rimz::ids::EventId::new(),
        hook_event: Some("Stop".into()),
        lag_ms,
        pending_bytes,
    }
}

#[test]
fn hook_lag_incidents_join_sparse_samples_and_keep_independent_peaks() {
    let mut first = diag_record(1, hook_lag(1_399_944, 12));
    first.suppressed_since_last = 3;
    let incidents = diagnostic_incidents(
        vec![
            diag_record(120_003, hook_lag(11_000, 100)),
            first,
            diag_record(70_002, hook_lag(12_000, 5_474_624)),
        ],
        12,
        None,
        120_003 + 899_999,
    )
    .incidents;
    assert_eq!(
        incidents.len(),
        1,
        "samples under 15 minutes apart are one episode"
    );
    let incident = &incidents[0];
    assert_eq!((incident.first_at_ms, incident.last_at_ms), (1, 120_003));
    assert_eq!(incident.record_count, 3);
    assert_eq!(incident.sink_suppressed, 3);
    assert_eq!(incident.state, model::DoctorState::Investigate);
    assert_eq!(incident.impact, model::DoctorImpact::Warn);
    assert!(incident.summary.contains("23m19s"), "{}", incident.summary);
    assert!(incident.summary.contains("5.2 MB"), "{}", incident.summary);
    let json = serde_json::to_value(incident).unwrap();
    assert_eq!(
        json["drain_lag"],
        serde_json::json!({"worst_lag_ms": 1_399_944, "peak_pending_bytes": 5_474_624})
    );
    let other =
        diagnostic_incidents(vec![diag_record(1, tick_breach(1, None, 5))], 12, None, 2).incidents;
    assert!(
        serde_json::to_value(&other[0])
            .unwrap()
            .get("drain_lag")
            .is_none()
    );
}

#[test]
fn hook_lag_incidents_recover_at_fifteen_quiet_minutes() {
    for quiet_ms in [899_999, 900_000, 900_001] {
        let incidents = diagnostic_incidents(
            vec![diag_record(100, hook_lag(60_000, 1024))],
            12,
            None,
            100 + quiet_ms,
        )
        .incidents;
        let incident = &incidents[0];
        let expected = if quiet_ms < 900_000 {
            (model::DoctorState::Investigate, model::DoctorImpact::Warn)
        } else {
            (model::DoctorState::Recovered, model::DoctorImpact::Info)
        };
        assert_eq!(
            (incident.state, incident.impact),
            expected,
            "quiet for {quiet_ms}ms"
        );
        assert_eq!(
            incident.source_severity,
            rimz::diag::record::DiagSeverity::Warn
        );
    }
}

#[test]
fn hook_lag_incidents_split_at_fifteen_quiet_minutes() {
    for gap_ms in [899_999, 900_000, 900_001] {
        let incidents = diagnostic_incidents(
            vec![
                diag_record(1, hook_lag(60_000, 1024)),
                diag_record(1 + gap_ms, hook_lag(11_000, 512)),
            ],
            12,
            None,
            2 + gap_ms,
        )
        .incidents;
        assert_eq!(
            incidents.len(),
            if gap_ms < 900_000 { 1 } else { 2 },
            "gap {gap_ms}ms"
        );
        assert_eq!(
            incidents.last().unwrap().state,
            model::DoctorState::Investigate
        );
    }
}

#[test]
fn hook_lag_incidents_drop_records_at_or_before_watermark() {
    let incidents = diagnostic_incidents(
        vec![
            diag_record(9, hook_lag(90_000, 4096)),
            diag_record(10, hook_lag(80_000, 2048)),
            diag_record(11, hook_lag(11_000, 512)),
        ],
        12,
        Some(10),
        12,
    )
    .incidents;
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].record_count, 1);
    let json = serde_json::to_value(&incidents[0]).unwrap();
    assert_eq!(
        json["drain_lag"],
        serde_json::json!({"worst_lag_ms": 11_000, "peak_pending_bytes": 512})
    );
}

#[test]
fn diagnostic_incidents_pair_recovery_and_keep_recurrence_distinct() {
    let mut records = Vec::new();
    for at_ms in 1..=13 {
        records.push(diag_record(at_ms, tick_breach(10, None, at_ms as u32)));
    }
    records.push(diag_record(20, tick_breach(10, Some(10), 13)));
    records.push(diag_record(21, tick_breach(30, None, 5)));

    let incidents = diagnostic_incidents(records, 12, None, 0).incidents;

    assert_eq!(incidents.len(), 2);
    assert_eq!(incidents[0].record_count, 14);
    assert_eq!(incidents[0].state, model::DoctorState::Recovered);
    assert!(incidents[0].summary.contains("recovered after 10ms"));
    assert!(incidents[1].summary.contains("over budget for 5 ticks"));
}

#[test]
fn diagnostic_incidents_pair_link_recovery_by_stable_episode_start() {
    let active = DiagEvent::LinkAlert {
        tier: LinkTier::Degraded,
        rtt_ms: Some(231),
        miss_pct: 0,
        since_ms: 10,
        recovered_after_ms: None,
    };
    let recovered = DiagEvent::LinkAlert {
        tier: LinkTier::Good,
        rtt_ms: Some(50),
        miss_pct: 0,
        since_ms: 10,
        recovered_after_ms: Some(500),
    };
    let recurrence = DiagEvent::LinkAlert {
        tier: LinkTier::Bad,
        rtt_ms: None,
        miss_pct: 100,
        since_ms: 30,
        recovered_after_ms: None,
    };

    let incidents = diagnostic_incidents(
        vec![
            diag_record(10, active),
            diag_record(20, recovered),
            diag_record(30, recurrence),
        ],
        12,
        None,
        0,
    )
    .incidents;

    assert_eq!(incidents.len(), 2);
    assert_eq!(incidents[0].record_count, 2);
    assert_eq!(incidents[0].state, model::DoctorState::Recovered);
    assert_eq!(incidents[0].impact, model::DoctorImpact::Info);
    assert_eq!(incidents[1].record_count, 1);
    assert_eq!(incidents[1].state, model::DoctorState::Investigate);
}

#[test]
fn diagnostic_incidents_collapse_cross_observer_frame_copies_only() {
    let mut first = diag_record(1, frame_anomaly(900));
    first.instance_id = Some(sidebar("sb_019e8c565bbd708097fce9514f79da04"));
    let mut second = diag_record(2, frame_anomaly(900));
    second.instance_id = Some(sidebar("sb_019eb7da41f478b2a84079743e472a87"));
    let mut recurrence = diag_record(3, frame_anomaly(901));
    recurrence.instance_id = second.instance_id.clone();

    let incidents = diagnostic_incidents(vec![first, second, recurrence], 12, None, 0).incidents;

    assert_eq!(incidents.len(), 2);
    assert_eq!(incidents[0].record_count, 2);
    assert_eq!(incidents[0].distinct_observer_count, 2);
    assert_eq!(incidents[1].record_count, 1);
}

#[test]
fn diagnostic_incidents_collapse_cross_observer_presence_flaps() {
    // Every renderer sees the same missing edge and returns on its own pull
    // cadence, so one fault reaches the log as N records that agree on the
    // onset frame and disagree on `back_at_ms`.
    let mut first = diag_record(1, presence_flap(900, 1_500));
    first.instance_id = Some(sidebar("sb_019e8c565bbd708097fce9514f79da04"));
    let mut second = diag_record(2, presence_flap(900, 2_400));
    second.instance_id = Some(sidebar("sb_019eb7da41f478b2a84079743e472a87"));
    let mut third = diag_record(3, presence_flap(900, 2_400));
    third.instance_id = Some(sidebar("sb_019ec1f0a25c7f9284d3b1e5c6a70b12"));

    let incidents = diagnostic_incidents(vec![first, second, third], 12, None, 0).incidents;

    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].record_count, 3);
    assert_eq!(incidents[0].distinct_observer_count, 3);
}

#[test]
fn diagnostic_incidents_split_same_identity_after_quiet_gap() {
    let incidents = diagnostic_incidents(
        vec![
            diag_record(1, tick_breach(10, None, 1)),
            diag_record(60_002, tick_breach(10, None, 2)),
        ],
        12,
        None,
        0,
    )
    .incidents;

    assert_eq!(incidents.len(), 2);

    let mut first = frame_anomaly(1);
    let mut second = frame_anomaly(2);
    for event in [&mut first, &mut second] {
        if let DiagEvent::FrameAnomaly { frame, .. } = event {
            frame.produced_at_ms = None;
        }
    }
    let incidents = diagnostic_incidents(
        vec![diag_record(1, first), diag_record(60_002, second)],
        12,
        None,
        0,
    )
    .incidents;
    assert_eq!(
        incidents.len(),
        2,
        "missing frame identity follows the bounded episode rule"
    );
}

#[test]
fn diagnostic_classification_requires_complete_positive_evidence() {
    let pane = |raw| rimz::PaneId::from_parts(rimz::MuxName::Zellij, raw);
    let expected_drop = DiagEvent::PaneCountDrop {
        prior: 2,
        new: 1,
        removed: vec![pane("terminal_1")],
        added: Vec::new(),
        evidence: Some(PaneDropEvidence {
            prior_panes: 2,
            fresh_panes: 1,
            mass_shrink: false,
            affected_views: vec![PaneDropViewEvidence {
                view_id: "tab_1".to_owned(),
                prior_panes: 1,
                remaining_panes: 0,
                removed_pane_ids: vec![pane("terminal_1")],
                managed_panes: Vec::new(),
            }],
        }),
        frames_ref: None,
    };
    let legacy_drop = DiagEvent::PaneCountDrop {
        prior: 2,
        new: 1,
        removed: vec![pane("terminal_1")],
        added: Vec::new(),
        evidence: None,
        frames_ref: None,
    };
    assert_eq!(
        classify_diagnostic(&expected_drop, expected_drop.severity()).0,
        model::DoctorState::Expected
    );
    assert_eq!(
        classify_diagnostic(&legacy_drop, legacy_drop.severity()).0,
        model::DoctorState::Investigate
    );
}

#[test]
fn account_link_maintenance_is_contained_until_a_name_repeats() {
    for (repeated, state, impact) in [
        (
            Vec::<String>::new(),
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
        (
            vec!["history.jsonl".into()],
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
    ] {
        let event = serde_json::from_value::<rimz::diag::record::DiagEvent>(serde_json::json!({
            "kind": "account_links_maintained", "login": "claude@work",
            "account_home": "/accounts/work", "removed": [],
            "aside_dir": "/accounts/work/.rimz-aside/stamp",
            "set_aside": ["history.jsonl"], "repeated": repeated,
        }));
        assert!(event.is_ok(), "account-link upkeep must decode: {event:?}");
        let event = event.unwrap();
        assert_eq!(
            classify_diagnostic(&event, event.severity()),
            (state, impact)
        );
    }
}

#[test]
fn account_link_repeat_stays_investigate_when_quieter_upkeep_merges() {
    let upkeep = |repeated: &[&str]| {
        serde_json::from_value::<DiagEvent>(serde_json::json!({
            "kind": "account_links_maintained", "login": "claude@work",
            "account_home": "/accounts/work", "removed": [],
            "aside_dir": "/accounts/work/.rimz-aside/stamp",
            "set_aside": ["history.jsonl"], "repeated": repeated,
        }))
        .unwrap()
    };
    let incidents = diagnostic_incidents(
        vec![
            diag_record(1, upkeep(&["history.jsonl"])),
            diag_record(10_001, upkeep(&[])),
        ],
        12,
        None,
        0,
    )
    .incidents;
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].record_count, 2);
    assert_eq!(incidents[0].state, model::DoctorState::Investigate);
    assert_eq!(incidents[0].impact, model::DoctorImpact::Warn);
}

#[test]
fn model_catalog_baked_fallback_stays_investigate_when_cached_catalog_merges() {
    use rimz::diag::record::ModelCatalogFallback::{Baked, CachedCatalog};
    let catalog_failed = |rung| DiagEvent::ModelCatalogRefreshFailed {
        agent_kind: rimz::ids::AgentKind::new_unchecked("codex"),
        login: rimz::agents::ProviderLogin::default_for(rimz::ids::AgentKind::new_unchecked(
            "codex",
        ))
        .key(),
        alias: "sol".into(),
        rung,
        reason: "offline".into(),
    };
    for (first, state, impact) in [
        (
            Baked,
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            CachedCatalog,
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
    ] {
        let incidents = diagnostic_incidents(
            vec![
                diag_record(1, catalog_failed(first)),
                diag_record(10_001, catalog_failed(CachedCatalog)),
            ],
            12,
            None,
            0,
        )
        .incidents;
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].record_count, 2);
        assert_eq!(
            (incidents[0].state, incidents[0].impact),
            (state, impact),
            "first rung {first:?}"
        );
    }
}

#[test]
fn diagnostic_classification_covers_retained_and_reason_sensitive_events() {
    let strand = [
        (
            "failed",
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            "completed",
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
    ];
    for (outcome, state, impact) in strand {
        let event: DiagEvent = serde_json::from_value(serde_json::json!({
            "kind": "strand_verdict", "run_id": rimz::RunId::new(), "agent_kind": "codex",
            "agent_id": "session", "parked_at": "2026-01-01T00:00:00Z",
            "outcome": outcome, "card_in_snapshot": outcome == "completed"
        }))
        .unwrap();
        assert_eq!(
            classify_diagnostic(&event, event.severity()),
            (state, impact),
            "{outcome}"
        );
    }
    let retained_line = serde_json::to_string(&serde_json::json!({
        "v": "rimz.diag.v1",
        "workspace_id": "ws-test",
        "session_name": "rimz-test",
        "at_ms": 60_000,
        "severity": "info",
        "event": {
            "kind": "fetch_reduction_stats", "interval_ms": 60_000, "cycles": 60,
            "content_reductions": 2, "unchanged_reductions": 58, "fold_ms": 10
        }
    }))
    .unwrap();
    let retained = serde_json::from_str::<rimz::diag::record::DiagEnvelope>(&retained_line);
    assert!(
        retained.is_ok(),
        "retained fetch line must decode: {retained:?}"
    );
    let retained = retained.unwrap();
    assert_eq!(
        classify_diagnostic(&retained.event, retained.severity),
        (model::DoctorState::Expected, model::DoctorImpact::Info)
    );
    let fetch_cycles = serde_json::from_value::<DiagEvent>(serde_json::json!({
        "kind": "fetch_cycle_stats", "interval_ms": 60_000, "cycles": 5,
        "content_reductions": 2, "unchanged_reductions": 3, "fold_ms": 7,
        "backstop_cycles": 1, "deadline_cycles": 1, "normal_request_cycles": 1,
        "fresh_panes_request_cycles": 1, "hard_refresh_request_cycles": 1,
        "unwatched_cycles": 3
    }));
    assert!(
        fetch_cycles.is_ok(),
        "fetch cycle counts must decode: {fetch_cycles:?}"
    );
    let fetch_cycles = fetch_cycles.unwrap();
    assert_eq!(
        classify_diagnostic(&fetch_cycles, fetch_cycles.severity()),
        (model::DoctorState::Expected, model::DoctorImpact::Info)
    );
    for cause in [
        "no_room_clamp",
        "hold_expired",
        "banner_toggled",
        "selection_changed",
        "height_above_changed",
    ] {
        let event = serde_json::from_value::<DiagEvent>(serde_json::json!({
            "kind": "frame_anomaly",
            "anomaly": {"detector": "clicked_row_displaced", "row_id": "a", "from_y": 2, "to_y": 1, "dt_ms": 100, "cause": cause},
            "frame": {"produced_at_ms": 13000, "rows": 2, "agents": 2, "processes": 0},
            "events_recent": {"pane_closed": [], "pane_opened": []},
            "gate_reject_streak": 0, "health_failure_streak": 0, "dropped_msgs": 0
        }));
        assert!(
            event.is_ok(),
            "clicked-row diagnostic must decode: {event:?}"
        );
        let event = event.unwrap();
        let expected = if cause == "no_room_clamp" {
            (model::DoctorState::Expected, model::DoctorImpact::Info)
        } else {
            (model::DoctorState::Investigate, model::DoctorImpact::Warn)
        };
        assert_eq!(classify_diagnostic(&event, event.severity()), expected);
    }
    let catalog_failed = |rung| DiagEvent::ModelCatalogRefreshFailed {
        agent_kind: rimz::ids::AgentKind::new_unchecked("codex"),
        login: rimz::agents::ProviderLogin::default_for(rimz::ids::AgentKind::new_unchecked(
            "codex",
        ))
        .key(),
        alias: "sol".into(),
        rung,
        reason: "offline".into(),
    };
    let hosted = |reason| DiagEvent::HostedCarryDropped {
        pane_id: rimz::PaneId::from_parts(rimz::MuxName::Zellij, "terminal_5"),
        agent_kind: rimz::ids::AgentKind::new_unchecked("codex"),
        reason,
    };
    let cases = [
        (
            catalog_failed(rimz::diag::record::ModelCatalogFallback::CachedCatalog),
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
        (
            catalog_failed(rimz::diag::record::ModelCatalogFallback::Baked),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            DiagEvent::FetchReductionStats {
                interval_ms: 30_000,
                cycles: 1,
                content_reductions: 0,
                unchanged_reductions: 1,
                fold_ms: 0,
            },
            model::DoctorState::Expected,
            model::DoctorImpact::Info,
        ),
        (
            DiagEvent::ToolLoopEscalated {
                agent_kind: rimz::ids::AgentKind::new_unchecked("claude"),
                agent_id: "sess-loop".into(),
                tool: "Bash".to_owned(),
                count: 20,
            },
            model::DoctorState::Expected,
            model::DoctorImpact::Info,
        ),
        (
            DiagEvent::WorkPaneBoundaryMoved {
                view_id: rimz::ids::ViewId::new_unchecked("@1"),
                view_cols: 213,
                moves: vec![WorkPaneBoundaryMove {
                    pane: rimz::PaneId::from_parts(rimz::MuxName::Tmux, "%2"),
                    from_x: 55,
                    from_cols: 79,
                    to_x: 55,
                    to_cols: 47,
                }],
            },
            model::DoctorState::Expected,
            model::DoctorImpact::Info,
        ),
        (
            hosted(HostedCarryDropReason::ProbeReportsAbsent),
            model::DoctorState::Expected,
            model::DoctorImpact::Info,
        ),
        (
            hosted(HostedCarryDropReason::CarryExpired),
            model::DoctorState::Expected,
            model::DoctorImpact::Info,
        ),
        (
            hosted(HostedCarryDropReason::StartRegressed),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            hosted(HostedCarryDropReason::ForegroundKindMismatch),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            DiagEvent::LocalSessionBindRejected {
                agent_kind: rimz::ids::AgentKind::new_unchecked("codex"),
                agent_session_id: "sess-old".into(),
                pane_id: rimz::PaneId::from_parts(rimz::MuxName::Zellij, "terminal_5"),
                reason: LocalSessionBindRejectReason::StaleLaunchClock,
            },
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
        (
            DiagEvent::GhostSessionBind {
                agent_kind: rimz::ids::AgentKind::new_unchecked("codex"),
                agent_session_id: "sess-old".into(),
                pane_id: rimz::PaneId::from_parts(rimz::MuxName::Zellij, "terminal_5"),
            },
            model::DoctorState::Investigate,
            model::DoctorImpact::Alarm,
        ),
        (
            DiagEvent::LinkAlert {
                tier: LinkTier::Degraded,
                rtt_ms: Some(231),
                miss_pct: 0,
                since_ms: 10,
                recovered_after_ms: None,
            },
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            DiagEvent::LinkAlert {
                tier: LinkTier::Good,
                rtt_ms: Some(50),
                miss_pct: 0,
                since_ms: 10,
                recovered_after_ms: Some(500),
            },
            model::DoctorState::Recovered,
            model::DoctorImpact::Info,
        ),
    ];

    for (event, expected_state, expected_impact) in cases {
        assert_eq!(
            classify_diagnostic(&event, event.severity()),
            (expected_state, expected_impact),
            "{event:?}"
        );
    }
    let ingress = rimz::ids::EventId::new();
    for (wire, state, impact) in [
        (
            serde_json::json!({"kind": "hook_ingress_dropped", "dropped": 3500, "first_ingress": ingress, "last_ingress": rimz::ids::EventId::new()}),
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
        (
            serde_json::json!({"kind": "hook_drain_lag", "ingress": ingress, "hook_event": null, "lag_ms": 60_000, "pending_bytes": 1024}),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            serde_json::json!({"kind": "hook_apply_failed", "ingress": ingress, "error": "failed"}),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            serde_json::json!({"kind": "hook_ingress_skipped", "start": 12, "end": 34, "error": "corrupt"}),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            serde_json::json!({"kind": "hook_ingress_truncated", "start": 34, "end": 56}),
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
        (
            serde_json::json!({
                "kind": "soft_compact_reminder_withheld",
                "agent_kind": "claude",
                "agent_id": "sess-1",
                "agent_name": "scout",
                "compaction_count": 1,
                "low_water_tokens": 150_000,
                "threshold": "100000 tokens"
            }),
            model::DoctorState::Contained,
            model::DoctorImpact::Info,
        ),
        (
            serde_json::json!({
                "kind": "sidebar_key_failed",
                "action": "reopen",
                "target": "@coder",
                "error": "parent ended"
            }),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
        (
            serde_json::json!({
                "kind": "upload_failed",
                "reason": "5 B is over the 4 B upload limit (paste_max)"
            }),
            model::DoctorState::Investigate,
            model::DoctorImpact::Warn,
        ),
    ] {
        let event = serde_json::from_value::<DiagEvent>(wire);
        assert!(event.is_ok(), "hook diagnostic must decode: {event:?}");
        let event = event.unwrap();
        assert_eq!(
            classify_diagnostic(&event, event.severity()),
            (state, impact),
            "{event:?}"
        );
    }
}

#[test]
fn diagnostic_incidents_drop_records_at_or_before_watermark() {
    let incidents = diagnostic_incidents(
        vec![
            diag_record(9, tick_breach(9, None, 1)),
            diag_record(10, tick_breach(10, None, 2)),
            diag_record(11, tick_breach(11, None, 3)),
        ],
        12,
        Some(10),
        0,
    )
    .incidents;

    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].last_at_ms, 11);
}

fn fetch_cycle_stats() -> DiagEvent {
    DiagEvent::FetchCycleStats {
        interval_ms: 60_100,
        cycles: 5,
        content_reductions: 2,
        unchanged_reductions: 3,
        fold_ms: 4,
        backstop_cycles: 1,
        deadline_cycles: 0,
        normal_request_cycles: 2,
        fresh_panes_request_cycles: 1,
        hard_refresh_request_cycles: 1,
        unwatched_cycles: 0,
    }
}

fn width_settle(cols: u16) -> DiagEvent {
    DiagEvent::SidebarWidthSettle {
        settled_cols: cols,
        learned_step: None,
        outcome: rimz::diag::record::SidebarWidthSettleOutcome::ReachedTolerance,
    }
}

#[test]
fn diagnostic_incidents_keep_older_investigate_behind_routine_flood() {
    let mut records = vec![diag_record(1_000, frame_anomaly(1_000))];
    for i in 1..=13_u64 {
        records.push(diag_record(1_000 + i * 61_000, fetch_cycle_stats()));
    }
    records.push(diag_record(1_000 + 14 * 61_000, width_settle(32)));
    records.push(diag_record(1_000 + 15 * 61_000, width_settle(34)));

    let summary = diagnostic_incidents(records, 12, None, 2_000_000);

    assert_eq!(summary.omitted_investigate, 0);
    assert_eq!(summary.omitted_settled, 3);
    assert_eq!(
        summary.settled_counts,
        BTreeMap::from([
            ("fetch_cycle_stats".to_owned(), 13),
            ("sidebar_width_settle".to_owned(), 2),
        ])
    );
    assert_eq!(
        summary.incidents.len(),
        13,
        "1 investigative + 12 newest settled: {:?}",
        summary
            .incidents
            .iter()
            .map(|i| (&i.kind, i.state, i.last_at_ms))
            .collect::<Vec<_>>()
    );
    assert_eq!(summary.incidents[0].kind, "frame_anomaly");
    assert_eq!(summary.incidents[0].state, model::DoctorState::Investigate);
    assert_eq!(summary.incidents[0].last_at_ms, 1_000);
    assert!(
        summary
            .incidents
            .windows(2)
            .all(|pair| pair[0].last_at_ms <= pair[1].last_at_ms),
        "kept incidents stay in chronological order"
    );
}

#[test]
fn diagnostic_incidents_settle_quiet_hook_lag_before_per_class_cap() {
    // 12 quiet hook_drain_lag episodes sit after an older Investigate incident.
    // Settling them before trimming ensures they land in the settled class
    // rather than evicting the older investigative incident.
    let mut records = vec![diag_record(1_000, frame_anomaly(1_000))];
    let step_ms = 16 * 60 * 1_000_u64;
    for i in 1..=12_u64 {
        records.push(diag_record(1_000 + i * step_ms, hook_lag(60_000, 1024)));
    }
    let now_ms = 1_000 + 13 * step_ms;

    let summary = diagnostic_incidents(records, 12, None, now_ms);

    assert_eq!(summary.omitted_investigate, 0);
    assert_eq!(summary.omitted_settled, 0);
    assert_eq!(
        summary.settled_counts,
        BTreeMap::from([("hook_drain_lag".to_owned(), 12)])
    );
    assert_eq!(summary.incidents.len(), 13);
    assert_eq!(summary.incidents[0].kind, "frame_anomaly");
    assert_eq!(summary.incidents[0].state, model::DoctorState::Investigate);
    assert!(
        summary.incidents[1..]
            .iter()
            .all(|incident| incident.kind == "hook_drain_lag"
                && incident.state == model::DoctorState::Recovered),
        "every quiet hook lag settled to recovered before the cap"
    );
}

#[test]
fn diagnostic_incidents_cap_each_class_independently_and_preserve_order() {
    let mut records = Vec::new();
    for i in 1..=14_u64 {
        let at_ms = i * 61_000;
        records.push(diag_record(at_ms, fetch_cycle_stats()));
        records.push(diag_record(at_ms, frame_anomaly(at_ms)));
    }

    let summary = diagnostic_incidents(records, 12, None, 2_000_000);

    assert_eq!(summary.omitted_investigate, 2);
    assert_eq!(summary.omitted_settled, 2);
    assert_eq!(
        summary.settled_counts,
        BTreeMap::from([("fetch_cycle_stats".to_owned(), 14)])
    );
    assert_eq!(summary.incidents.len(), 24);
    assert_eq!(summary.incidents[0].last_at_ms, 3 * 61_000);
    assert_eq!(
        summary.incidents[0].kind, "fetch_cycle_stats",
        "equal last_at_ms ties keep builder order"
    );
    assert_eq!(summary.incidents[1].last_at_ms, 3 * 61_000);
    assert_eq!(summary.incidents[1].kind, "frame_anomaly");
    assert_eq!(summary.incidents.last().unwrap().last_at_ms, 14 * 61_000);
}

#[test]
fn stale_build_requires_two_known_different_builds() {
    assert!(!stale_build(Some("current"), Some("current")));
    assert!(stale_build(Some("old"), Some("current")));
    assert!(!stale_build(None, Some("current")));
    assert!(!stale_build(Some("old"), None));
    assert!(!stale_build(None, None));
}

#[test]
fn duplicate_sidebar_sessions_group_by_backend_and_session() {
    let same_session = vec![
        heartbeat(
            "rimz-current",
            "sb_019eb7da41f478b2a84079743e472a87",
            Some("zellij:terminal_1"),
        ),
        heartbeat(
            "rimz-current",
            "sb_019eb7da43787c6081a474afb02c2067",
            Some("zellij:terminal_2"),
        ),
    ];
    assert!(
        duplicate_sidebar_session_groups(&same_session).is_empty(),
        "multiple sidebars in one session are normal"
    );

    let cross_backend = vec![
        heartbeat_on(
            rimz::MuxName::Zellij,
            "rimz-current",
            "sb_019eb7da41f478b2a84079743e472a87",
            Some("zellij:terminal_1"),
        ),
        heartbeat_on(
            rimz::MuxName::Tmux,
            "rimz-current",
            "sb_019eb7da43787c6081a474afb02c2067",
            Some("tmux:%2"),
        ),
    ];
    let groups = duplicate_sidebar_session_groups(&cross_backend);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].mux, rimz::MuxName::Zellij);
    assert_eq!(groups[1].mux, rimz::MuxName::Tmux);

    let duplicate_sessions = vec![
        heartbeat(
            "rimz-current",
            "sb_019eb7da41f478b2a84079743e472a87",
            Some("zellij:terminal_1"),
        ),
        heartbeat(
            "rimz-old",
            "sb_019eb7da2dda7992b4286dee69d33358",
            Some("zellij:terminal_7"),
        ),
        heartbeat("rimz-old", "sb_019eb7da2de17752994de2401b433b70", None),
    ];
    let groups = duplicate_sidebar_session_groups(&duplicate_sessions);
    assert_eq!(
        groups,
        vec![
            SidebarSessionGroup {
                mux: rimz::MuxName::Zellij,
                session_name: "rimz-current".to_owned(),
                sidebar_count: 1,
                pane_ids: vec!["zellij:terminal_1".to_owned()],
            },
            SidebarSessionGroup {
                mux: rimz::MuxName::Zellij,
                session_name: "rimz-old".to_owned(),
                sidebar_count: 2,
                pane_ids: vec!["zellij:terminal_7".to_owned()],
            },
        ]
    );
}

#[test]
fn legacy_agent_override_discarded_classifies_as_contained_info() {
    let event = DiagEvent::LegacyAgentOverrideDiscarded {
        agent_kind: rimz::ids::AgentKind::new_unchecked("claude"),
        agent_id: Some("sess-1".into()),
        agent_name: Some("bright-otter".into()),
        discarded: "reviewer".into(),
    };
    assert_eq!(
        classify_diagnostic(&event, event.severity()),
        (model::DoctorState::Contained, model::DoctorImpact::Info)
    );
}

#[test]
fn loop_project_tasks_failed_classifies_as_investigate_warn() {
    let event = DiagEvent::LoopProjectTasksFailed {
        project_root: PathBuf::from("/repo"),
        load_error: None,
        refused_rows: BTreeMap::from([("bad".to_owned(), "must repeat".to_owned())]),
    };
    assert_eq!(
        classify_diagnostic(&event, event.severity()),
        (model::DoctorState::Investigate, model::DoctorImpact::Warn)
    );
}

#[test]
fn fresh_sidebar_heartbeats_for_doctor_filters_by_freshness_and_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = rimz::WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let other_workspace_id = rimz::WorkspaceId::parse("ws_ffffffffffffffffffffffff").unwrap();
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();

    let fresh_id = rimz::SidebarInstanceId::new();
    let stale_id = rimz::SidebarInstanceId::new();
    let other_id = rimz::SidebarInstanceId::new();

    let write = |ws: rimz::WorkspaceId,
                 id: &rimz::SidebarInstanceId,
                 modified: Option<std::time::SystemTime>| {
        let hb = rimz::wakeup::heartbeat::SidebarHeartbeat::new(
            ws,
            id.clone(),
            rimz::MuxName::Tmux,
            "rimz-room",
            runtime.sock_dir.join("sidebar.sock"),
            None,
        );
        let path = runtime.sidebar_heartbeat_path(id);
        std::fs::write(&path, serde_json::to_vec(&hb).unwrap()).unwrap();
        if let Some(modified) = modified {
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
    };

    write(workspace_id.clone(), &fresh_id, None);
    write(
        workspace_id,
        &stale_id,
        Some(
            std::time::SystemTime::now()
                - rimz::wakeup::heartbeat::SIDEBAR_HEARTBEAT_TTL
                - std::time::Duration::from_secs(5),
        ),
    );
    write(other_workspace_id, &other_id, None);

    let kept = fresh_sidebar_heartbeats_for_doctor(&runtime).unwrap();
    let kept_ids: Vec<_> = kept.iter().map(|hb| &hb.instance_id).collect();
    assert_eq!(kept_ids, vec![&fresh_id], "kept heartbeats: {kept:?}");
}

#[test]
fn room_keys_not_taken_waits_for_a_client_only_where_the_room_says_so() {
    use rimz::mux::room_settings::RoomKeysState;

    let actual = [
        (
            RoomKeysState::NotTaken {
                sent_at_ms: Some(5),
            },
            true,
        ),
        (RoomKeysState::NotTaken { sent_at_ms: None }, true),
        (
            RoomKeysState::NotTaken {
                sent_at_ms: Some(5),
            },
            false,
        ),
        (
            RoomKeysState::JustSent {
                sent_at_ms: 5,
                lapses_at_ms: 15_005,
            },
            true,
        ),
        (RoomKeysState::Bound, true),
    ]
    .map(|(state, waits)| format!("{:?}", room_keys_view(state, || waits)));
    assert_eq!(
        actual,
        [
            "AwaitingClient",
            "AwaitingClient",
            "NotTaken { sent_at_ms: Some(5) }",
            "JustSent { sent_at_ms: 5 }",
            "Bound",
        ]
    );
}
