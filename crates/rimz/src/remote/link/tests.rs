use super::*;

fn target(input: &str) -> RemoteTarget {
    RemoteTarget::parse(input).unwrap()
}

#[test]
fn session_link_acknowledgement_establishes_before_gatetime() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), Some(Duration::from_secs(5)));
    state.begin_session();

    let update = state.advance(Duration::from_secs(5), [LinkEvent::FirstAck]);

    assert!(state.established);
    assert!(update.actions.is_empty());
    assert_eq!(update.next_deadline, Some(Duration::from_secs(30)));
}

#[test]
fn session_link_gatetime_fallback_restores_an_existing_outage() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), None);
    assert_eq!(
        state.transport_lost(),
        Some(SessionLinkAction::NotifyTransportLoss)
    );
    state.begin_session();

    let update = state.advance(Duration::from_secs(30), []);

    assert!(state.established);
    assert_eq!(update.actions, [SessionLinkAction::Restore]);
    assert_eq!(update.next_deadline, None);
}

#[test]
fn session_link_blackout_and_recovery_emit_edges_once() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), Some(Duration::from_secs(5)));
    state.begin_session();
    state.advance(Duration::from_secs(1), [LinkEvent::FirstAck]);

    let blackout = state.advance(
        Duration::from_secs(2),
        [LinkEvent::Blackout(Duration::from_secs(8))],
    );
    assert_eq!(
        blackout.actions,
        [
            SessionLinkAction::NotifyBlackout(Duration::from_secs(8)),
            SessionLinkAction::VerifyZombie,
        ]
    );

    let duplicate = state.advance(
        Duration::from_secs(3),
        [LinkEvent::Blackout(Duration::from_secs(9))],
    );
    assert!(duplicate.actions.is_empty());

    let recovered = state.advance(Duration::from_secs(4), [LinkEvent::Recovered]);
    assert_eq!(recovered.actions, [SessionLinkAction::Restore]);
}

#[test]
fn session_link_verifies_zombies_only_after_establishment() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), Some(Duration::from_secs(5)));
    state.begin_session();

    let blackout = state.advance(
        Duration::from_secs(2),
        [LinkEvent::Blackout(Duration::from_secs(8))],
    );
    assert_eq!(
        blackout.actions,
        [SessionLinkAction::NotifyBlackout(Duration::from_secs(8))]
    );

    let established = state.advance(Duration::from_secs(30), []);
    assert_eq!(
        established.actions,
        [SessionLinkAction::VerifyZombie],
        "gatetime makes the already-blacked-out session eligible"
    );
}

#[test]
fn session_link_restores_outage_on_next_session_ack() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), None);
    state.begin_session();
    state.advance(
        Duration::from_secs(2),
        [LinkEvent::Blackout(Duration::from_secs(8))],
    );

    state.begin_session();
    let update = state.advance(Duration::from_secs(1), [LinkEvent::FirstAck]);

    assert_eq!(update.actions, [SessionLinkAction::Restore]);
}

#[test]
fn session_link_child_exit_wins_while_zombie_verification_is_pending() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), Some(Duration::from_secs(5)));
    state.begin_session();
    let update = state.advance(
        Duration::from_secs(2),
        [
            LinkEvent::FirstAck,
            LinkEvent::Blackout(Duration::from_secs(8)),
        ],
    );
    assert!(update.actions.contains(&SessionLinkAction::VerifyZombie));

    assert!(
        state.finish(Duration::from_secs(2), []).0,
        "an exited acknowledged child is settled instead of zombie-killed"
    );
}

#[test]
fn session_link_transport_lost_notifies_once_per_outage() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), None);
    assert_eq!(
        state.transport_lost(),
        Some(SessionLinkAction::NotifyTransportLoss)
    );
    assert_eq!(state.transport_lost(), None);
}

#[test]
fn session_link_transport_loss_after_blackout_notifies_once_and_restores() {
    let mut state = SessionLinkState::new(Duration::from_secs(30), Some(Duration::from_secs(5)));
    state.begin_session();
    state.advance(Duration::from_secs(1), [LinkEvent::FirstAck]);

    let blackout = state.advance(
        Duration::from_secs(2),
        [LinkEvent::Blackout(Duration::from_secs(8))],
    );
    assert_eq!(
        blackout.actions,
        [
            SessionLinkAction::NotifyBlackout(Duration::from_secs(8)),
            SessionLinkAction::VerifyZombie,
        ]
    );

    assert_eq!(
        state.transport_lost(),
        Some(SessionLinkAction::NotifyTransportLoss),
        "confirmed drop after probe blackout must still notify transport loss"
    );
    assert_eq!(state.transport_lost(), None);

    state.begin_session();
    assert_eq!(state.transport_lost(), None);
    let suppressed_blackout = state.advance(
        Duration::from_secs(2),
        [LinkEvent::Blackout(Duration::from_secs(8))],
    );
    assert!(
        !suppressed_blackout
            .actions
            .iter()
            .any(|action| matches!(action, SessionLinkAction::NotifyBlackout(_))),
        "transport-lost outage must not re-emit blackout"
    );

    let restored = state.advance(Duration::from_secs(3), [LinkEvent::FirstAck]);
    assert_eq!(restored.actions, [SessionLinkAction::Restore]);

    let second_blackout = state.advance(
        Duration::from_secs(4),
        [LinkEvent::Blackout(Duration::from_secs(8))],
    );
    assert_eq!(
        second_blackout.actions,
        [
            SessionLinkAction::NotifyBlackout(Duration::from_secs(8)),
            SessionLinkAction::VerifyZombie,
        ]
    );
    assert_eq!(
        state.transport_lost(),
        Some(SessionLinkAction::NotifyTransportLoss)
    );
}

#[test]
fn tier_and_badge_heat_boundaries_are_exact() {
    for (rtt, loss, expected) in [
        (Some(150), 0, LinkTier::Good),
        (Some(151), 0, LinkTier::Degraded),
        (Some(400), 0, LinkTier::Degraded),
        (Some(401), 0, LinkTier::Bad),
        (Some(10), 0, LinkTier::Good),
        (Some(10), 1, LinkTier::Degraded),
        (Some(10), 10, LinkTier::Degraded),
        (Some(10), 11, LinkTier::Bad),
    ] {
        assert_eq!(link_tier(rtt, loss), expected, "{rtt:?}/{loss}");
    }

    let approx = |actual: Option<f32>, expected: f32| {
        let got = actual.expect("heat");
        assert!(
            (got - expected).abs() < 1e-4,
            "expected {expected}, got {got}"
        );
    };
    assert_eq!(link_badge_heat(None, 0), None);
    approx(link_badge_heat(Some(100), 0), 0.0);
    approx(link_badge_heat(Some(200), 0), 1.0 / 3.0);
    approx(link_badge_heat(Some(300), 0), 2.0 / 3.0);
    approx(link_badge_heat(Some(400), 0), 1.0);
    approx(link_badge_heat(Some(401), 0), 1.0);
    approx(link_badge_heat(Some(100), 0), 0.0);
    approx(link_badge_heat(Some(100), 1), 1.0 / 30.0);
    approx(link_badge_heat(Some(100), 10), 1.0 / 3.0);
    approx(link_badge_heat(Some(100), 11), 11.0 / 30.0);
    approx(link_badge_heat(Some(100), 20), 2.0 / 3.0);
    approx(link_badge_heat(Some(100), 30), 1.0);
    approx(link_badge_heat(Some(100), 31), 1.0);
    approx(link_badge_heat(Some(120), 30), 1.0);
    approx(link_badge_heat(Some(300), 10), 2.0 / 3.0);
}

#[test]
fn probe_window_accounts_ack_miss_late_ack_trim() {
    let mut window = ProbeWindow::with_timeout(Duration::from_millis(100));
    window.record_sent(1, 1_000);
    assert!(window.record_ack(1, 1_050));
    assert_eq!(window.stats().rtt_ms, None);
    assert_eq!(window.stats().miss_pct, 0);
    assert_eq!(window.stats().window, 1);

    window.record_sent(2, 1_060);
    assert!(window.record_ack(2, 1_115));
    assert_eq!(window.stats().rtt_ms, Some(55));

    window.record_sent(3, 1_100);
    window.expire(1_201);
    assert_eq!(window.stats().miss_pct, 33);
    assert!(
        !window.record_ack(3, 1_230),
        "late ack after miss is ignored"
    );
    assert_eq!(window.blackout_ms(1_250), 135);

    for seq in 4..=(LINK_WINDOW as u64 + 5) {
        let sent_at_ms = 2_000 + seq * 10;
        window.record_sent(seq, sent_at_ms);
        assert!(window.record_ack(seq, sent_at_ms + 1));
    }
    assert_eq!(usize::from(window.stats().window), LINK_WINDOW);
}

#[test]
fn probe_window_smooths_rtt_and_rearms_stream() {
    let mut window = ProbeWindow::with_timeout(Duration::from_millis(100));
    window.record_sent(1, 0);
    assert!(window.record_ack(1, 740));
    assert_eq!(
        window.stats(),
        LinkStats {
            rtt_ms: None,
            miss_pct: 0,
            window: 1,
        }
    );

    window.record_sent(2, 1_000);
    assert!(window.record_ack(2, 1_210));
    assert_eq!(window.stats().rtt_ms, Some(210));

    window.begin_stream();
    window.record_sent(3, 2_000);
    assert!(window.record_ack(3, 2_700));
    assert_eq!(
        window.stats().rtt_ms,
        Some(210),
        "a new stream discards its cold first ack and holds the prior display"
    );

    window.record_sent(4, 3_000);
    assert!(window.record_ack(4, 3_210));
    assert_eq!(window.stats().rtt_ms, Some(210));

    window.record_sent(5, 3_400);
    assert!(window.record_ack(5, 3_615));
    assert_eq!(
        window.stats().rtt_ms,
        Some(210),
        "small jitter stays inside the display hysteresis"
    );

    window.record_sent(6, 4_000);
    assert!(window.record_ack(6, 4_600));
    let jumped = window.stats().rtt_ms.expect("large jump is reported");
    assert!(
        (400..600).contains(&jumped),
        "large deviation uses fast alpha and updates the reported value"
    );
}

#[test]
fn link_monitor_emits_first_ack_publish_blackout_recovered() {
    let mut monitor = LinkMonitor::with_timeout(Duration::from_millis(100), LINK_BLACKOUT_AFTER);
    let blackout_after_ms = LINK_BLACKOUT_AFTER.as_millis() as u64;

    let first_probe = monitor.next_probe(1_000);
    let second_probe = monitor.next_probe(1_010);
    assert_eq!(
        monitor.check_blackout(1_000 + blackout_after_ms),
        None,
        "blackout requires at least one accepted ack"
    );

    let first = monitor.record_ack(first_probe.seq, 1_020);
    assert!(first.accepted);
    assert!(
        !first.reported_rtt_changed,
        "the first ack is accounted but keeps the badge warming"
    );
    assert_eq!(first.events, vec![LinkEvent::FirstAck]);
    assert_eq!(monitor.window.stats().rtt_ms, None);

    let second = monitor.record_ack(second_probe.seq, 1_040);
    assert!(second.accepted);
    assert!(
        second.reported_rtt_changed,
        "the second ack seeds the displayed RTT and should publish immediately"
    );
    assert!(second.events.is_empty());
    assert!(monitor.window.stats().rtt_ms.is_some());
    let stats = monitor.window.stats();
    assert_eq!(stats.window, 2);
    assert_eq!(stats.miss_pct, 0);

    assert_eq!(monitor.check_blackout(1_040 + blackout_after_ms - 1), None);
    assert_eq!(
        monitor.check_blackout(1_040 + blackout_after_ms),
        Some(LinkEvent::Blackout(LINK_BLACKOUT_AFTER))
    );
    assert_eq!(
        monitor.check_blackout(1_040 + blackout_after_ms + 1_000),
        None,
        "latched blackout events are not repeated"
    );

    let recovered_probe = monitor.next_probe(1_040 + blackout_after_ms + 1_100);
    let recovered = monitor.record_ack(recovered_probe.seq, 1_040 + blackout_after_ms + 1_120);
    assert!(recovered.accepted);
    assert_eq!(recovered.events, vec![LinkEvent::Recovered]);
}

#[test]
fn stats_refresh_probe_acks_are_ignored_by_the_window() {
    let mut monitor = LinkMonitor::with_timeout(LINK_PROBE_TIMEOUT, LINK_BLACKOUT_AFTER);
    let refresh = monitor.stats_refresh_probe(1_000);
    let outcome = monitor.record_ack(refresh.seq, 1_020);
    assert!(!outcome.accepted);
    assert!(!outcome.reported_rtt_changed);
    assert!(outcome.events.is_empty());
}

#[test]
fn unknown_port_scope_keeps_the_legacy_baseline() {
    let ack: LinkAck = serde_json::from_str(
        r#"{"v":"rimz.link.v1","seq":42,"ports":[3000],"ports_scope":"future"}"#,
    )
    .unwrap();
    let mut sync = super::super::forward::PortSync::default();
    assert!(
        sync.observe(0, ack.ports.as_ref().unwrap(), ack.ports_scope)
            .is_empty()
    );
    assert_eq!(
        sync.observe(1, &[3000, 4000], ack.ports_scope),
        [super::super::forward::PortAction::Open(4000)]
    );
}

#[test]
fn unknown_forward_states_keep_probe_and_sidecar_data_readable() {
    let forwards = serde_json::json!({
        "target":"dev", "host":"dev-box", "pid":123,
        "started_at_ms":10, "at_ms":20, "auto_forward":true,
        "forwards":[{"remote":3000,"local":3000,"state":"paused","since_ms":10}]
    });
    let stats = serde_json::json!({"miss_pct":0,"window":1});
    let probe = serde_json::from_value::<LinkProbe>(serde_json::json!({
        "v":"rimz.link.v1", "seq":42, "sent_at_ms":20,
        "stats":stats, "forwards":forwards
    }));
    let file = serde_json::from_value::<LinkStatsFile>(serde_json::json!({
        "v":"rimz.link.v1", "received_at_ms":30, "client":"client",
        "stats":stats, "forwards":forwards
    }));
    assert_eq!(
        [probe.is_ok(), file.is_ok()],
        [true, true],
        "unknown forward state must not discard link data: {probe:?}, {file:?}"
    );
    for record in [
        probe.unwrap().forwards.unwrap(),
        file.unwrap().forwards.unwrap(),
    ] {
        let value = serde_json::to_value(record).unwrap();
        assert_eq!(value["forwards"][0]["state"], "unknown");
        assert_eq!(value["forwards"][0]["remote"], 3000);
    }
}

#[test]
fn link_protocol_serializes_and_builds_control_specs() {
    let probe = LinkProbe::new(
        42,
        1_000,
        LinkStats {
            rtt_ms: Some(42),
            miss_pct: 3,
            window: 12,
        },
    );
    let text = serde_json::to_string(&probe).unwrap();
    let parsed: LinkProbe = serde_json::from_str(&text).unwrap();
    assert!(parsed.version_ok());
    assert_eq!(parsed, probe);

    let ack = LinkAck::new(42);
    let ack_text = serde_json::to_string(&ack).unwrap();
    assert!(
        serde_json::from_str::<serde_json::Value>(&ack_text)
            .unwrap()
            .get("ports_scope")
            .is_none()
    );
    let parsed_ack = serde_json::from_str::<LinkAck>(&ack_text).unwrap();
    assert!(parsed_ack.version_ok());
    assert_eq!(parsed_ack.ports, None);
    assert_eq!(
        serde_json::from_str::<LinkAck>(r#"{"v":"rimz.link.v1","seq":42}"#)
            .unwrap()
            .ports,
        None
    );

    let ack = LinkAck::with_ports(43, vec![3000, 8080]);
    assert_eq!(serde_json::to_value(&ack).unwrap()["ports_scope"], "room");
    assert_eq!(
        serde_json::from_str::<LinkAck>(&serde_json::to_string(&ack).unwrap()).unwrap(),
        ack
    );
    #[derive(Deserialize)]
    struct OldLinkAck {
        v: String,
        seq: u64,
    }
    let old: OldLinkAck = serde_json::from_str(&serde_json::to_string(&ack).unwrap()).unwrap();
    assert_eq!(old.v, LINK_SCHEMA_VERSION);
    assert_eq!(old.seq, 43);

    #[derive(Deserialize)]
    struct OldLinkProbe {
        v: String,
        seq: u64,
        sent_at_ms: u64,
        stats: LinkStats,
    }
    let mut new_probe = serde_json::to_value(&probe).unwrap();
    new_probe["forwards"] = serde_json::json!({"host": "new supervisor data"});
    let old: OldLinkProbe = serde_json::from_value(new_probe).unwrap();
    assert_eq!(old.v, LINK_SCHEMA_VERSION);
    assert_eq!(old.seq, probe.seq);
    assert_eq!(old.sent_at_ms, probe.sent_at_ms);
    assert_eq!(old.stats, probe.stats);

    let mut capable = probe.clone();
    capable.opens_urls = true;
    capable.idle_ms = Some(1_500);
    capable.interval_ms = Some(2_000);
    let capable_text = serde_json::to_string(&capable).unwrap();
    assert_eq!(
        serde_json::from_str::<LinkProbe>(&capable_text).unwrap(),
        capable
    );
    let old: OldLinkProbe = serde_json::from_str(&capable_text).unwrap();
    assert_eq!(old.seq, probe.seq, "an old host reads a capable probe");
    assert!(
        !text.contains("opens_urls") && !text.contains("idle_ms") && !text.contains("interval_ms"),
        "an incapable probe stays the old shape: {text}"
    );

    let file = LinkStatsFile::new(2_000, "client-port server-port".to_owned(), probe.stats);
    let parsed: LinkStatsFile = serde_json::from_str(&serde_json::to_string(&file).unwrap())
        .expect("stats file round trips");
    assert!(parsed.version_ok());
    assert_eq!(parsed, file);

    let control = PathBuf::from("/tmp/rimz.sock");
    assert_eq!(
        super::super::control_options(&control),
        vec![
            "-o",
            "ControlMaster=auto",
            "-o",
            "ControlPath=/tmp/rimz.sock",
            "-o",
            "ControlPersist=no",
        ]
    );
    let path_prefix =
        "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"";
    let path_spec = probe_stream_spec(&target("dev-box:~/code/query-engine"), &control);
    assert_eq!(path_spec.program, "ssh");
    assert_eq!(
        path_spec.args[0..5],
        ["-S", "/tmp/rimz.sock", "-o", "BatchMode=yes", "--"]
    );
    assert_eq!(path_spec.args[5], "dev-box");
    assert_eq!(path_spec.args.len(), 7);
    assert_eq!(
        path_spec.args[6],
        format!(
            "{path_prefix}; exec rimz remote link-stats ingest --dir=\"$HOME\"'/code/query-engine'"
        )
    );
    let auto_spec = probe_stream_spec(&target("dev-box:query-engine"), &control);
    assert_eq!(auto_spec.args[..6], path_spec.args[..6]);
    assert_eq!(auto_spec.args.len(), 7);
    assert_eq!(
        auto_spec.args[6],
        format!(
            "{path_prefix}; if test -d \"$HOME\"/'query-engine'; then exec rimz remote link-stats ingest --dir=\"$HOME\"/'query-engine'; else exec rimz remote link-stats ingest --session='query-engine'; fi"
        )
    );

    let check = control_check_spec(&target("dev-box:query-engine"), &control);
    assert_eq!(check.program, "ssh");
    assert_eq!(
        check.args,
        [
            "-S",
            "/tmp/rimz.sock",
            "-O",
            "check",
            "-o",
            "BatchMode=yes",
            "--",
            "dev-box"
        ]
    );
}

#[test]
fn validated_control_path_rejects_overlong_runtime_roots() {
    let runtime_root = Path::new("/tmp").join("d".repeat(sock::AF_UNIX_PATH_LIMIT));
    let control = control_path_under(&runtime_root, 12345);

    let err =
        validated_control_path_under(&runtime_root, 12345).expect_err("overlong control path");

    assert_eq!(err.path, control);
    assert!(err.used > err.limit);
    assert!(err.to_string().contains(sock::XDG_REMEDY));
}

#[test]
fn probe_stream_spec_passes_leading_hyphen_sessions_with_equals() {
    let control = PathBuf::from("/tmp/rimz.sock");
    let path_prefix =
        "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"";
    let session_spec = probe_stream_spec(&target("dev-box:session:-app"), &control);
    assert_eq!(
        session_spec.args[6],
        format!("{path_prefix}; exec rimz remote link-stats ingest --session='-app'")
    );
    let auto_spec = probe_stream_spec(&target("dev-box:-app"), &control);
    assert_eq!(
        auto_spec.args[6],
        format!(
            "{path_prefix}; if test -d \"$HOME\"/'-app'; then exec rimz remote link-stats ingest --dir=\"$HOME\"/'-app'; else exec rimz remote link-stats ingest --session='-app'; fi"
        )
    );
}
