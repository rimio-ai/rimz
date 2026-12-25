use super::*;
use std::path::PathBuf;

const HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode";

#[test]
fn forward_record_tracks_pairs_outcomes_and_state_ages() {
    let mut sync = PortSync::default();
    sync.observe(1_000, &[3000], Some(PortsScope::Room));
    let mut pending = vec![sync.snapshot()];
    sync.choose_local_port(1_100, 3000, |port| port == 3001, || None);
    pending.push(sync.snapshot());
    sync.mark_opened(1_200, 3000);
    sync.observe(9_000, &[3000], Some(PortsScope::Room));
    assert_eq!(
        serde_json::to_value(sync.snapshot()).unwrap(),
        serde_json::json!([{"remote":3000,"local":3001,"state":"forwarded","since_ms":1200}])
    );
    sync.mark_master_lost(10_000);
    sync.mark_master_lost(11_000);
    assert_eq!(sync.snapshot()[0].since_ms, 10_000);
    assert_eq!(sync.snapshot()[0].state, ForwardState::Reopening);
    sync.mark_open_failed(12_000, 3000, "forwarding disabled".into());
    assert_eq!(
        serde_json::to_value(sync.snapshot()).unwrap()[0],
        serde_json::json!({
            "remote":3000,"local":3001,"state":"refused",
            "error":"forwarding disabled","since_ms":12000
        })
    );
    sync.observe(13_000, &[], Some(PortsScope::Room));
    assert!(sync.snapshot().is_empty());
    sync.observe(14_000, &[3000], Some(PortsScope::Room));
    pending.push(sync.snapshot());
    sync.choose_local_port(14_100, 3000, |_| true, || None);
    pending.push(sync.snapshot());
    sync.mark_opened(14_200, 3000);
    assert_eq!(sync.snapshot()[0].local, Some(3001));
    assert_eq!(sync.snapshot()[0].since_ms, 14_200);
    assert_eq!(
        pending,
        vec![Vec::<ForwardEntry>::new(); 4],
        "new and returned listeners stay unpublished until their report opens settle"
    );
}

#[test]
fn waiting_forward_ages_survive_unchanged_reports() {
    let mut sync = PortSync::default();
    let ports = (3000..3017).collect::<Vec<_>>();
    sync.observe(1_000, &ports, Some(PortsScope::Room));
    for port in 3001..3016 {
        sync.choose_local_port(1_100, port, |_| true, || None);
        sync.mark_opened(1_200, port);
    }
    sync.choose_local_port(2_000, 3000, |_| false, || None);
    sync.observe(3_000, &ports, Some(PortsScope::Room));
    sync.choose_local_port(4_000, 3000, |_| false, || None);
    let entries = sync.snapshot();
    assert_eq!(entries.len(), 17);
    let limit = entries.iter().find(|entry| entry.remote == 3016).unwrap();
    assert_eq!(limit.state, ForwardState::Limit);
    assert_eq!(limit.since_ms, 1_000);
    let unavailable = &entries[0];
    assert_eq!(unavailable.state, ForwardState::NoLocalPort);
    assert_eq!(unavailable.since_ms, 2_000);
    assert_eq!(unavailable.local, None);
}

fn row(local: &str, state: &str, uid: u32) -> String {
    format!("   0: {local} 00000000:0000 {state} 00000000:00000000 00:00000000 00000000  {uid} 0 1")
}

#[test]
fn proc_parser_keeps_only_qualifying_listeners() {
    let tcp = [
        HEADER.to_owned(),
        row("0100007F:0BB8", "0A", 1000),
        row("0200007F:0BB9", "0A", 1000),
        row("00000000:1F90", "0A", 1000),
        row("0100007F:0050", "0A", 1000),
        row("0100007F:0BBA", "01", 1000),
        row("0100007F:0BBB", "0A", 1001),
        row("0200000A:0BBC", "0A", 1000),
        row("000000000:0BBD", "0A", 1000),
    ]
    .join("\n");
    let tcp6 = [
        HEADER.to_owned(),
        row("00000000000000000000000000000000:0BB8", "0A", 1000),
        row("00000000000000000000000001000000:2328", "0A", 1000),
        row("00000000000000000000000002000000:2329", "0A", 1000),
    ]
    .join("\n");

    let listeners = candidate_listeners(&tcp, &tcp6, 1000);
    assert_eq!(
        candidate_ports(&listeners, &BTreeSet::from([1])),
        [3000, 3001, 8080, 9000]
    );
}

#[test]
fn proc_parser_deduplicates_sorts_and_caps_reports() {
    let tcp = (1024..1064)
        .rev()
        .map(|port| row(&format!("0100007F:{port:04X}"), "0A", 1000))
        .chain(std::iter::once(row("00000000:0400", "0A", 1000)))
        .collect::<Vec<_>>()
        .join("\n");
    let ports = candidate_ports(&candidate_listeners(&tcp, "", 1000), &BTreeSet::from([1]));

    assert_eq!(ports.len(), MAX_CANDIDATE_PORTS);
    assert_eq!(ports[0], 1024);
    assert_eq!(ports[31], 1055);
}

#[test]
fn proc_parser_keeps_socket_inodes_and_rejects_missing_or_invalid_ones() {
    let tcp = [
        "0: 0100007F:0BB8 00000000:0000 0A 0:0 00:0 0 1000 0 12345",
        "1: 00000000:0BB8 00000000:0000 0A 0:0 00:0 0 1000 0 67890",
        "2: 0100007F:0BB9 00000000:0000 0A 0:0 00:0 0 1000 0",
        "3: 0100007F:0BBA 00000000:0000 0A 0:0 00:0 0 1000 0 invalid",
    ]
    .join("\n");
    assert_eq!(
        candidate_listeners(&tcp, "", 1000),
        [
            Listener {
                port: 3000,
                inode: 12345
            },
            Listener {
                port: 3000,
                inode: 67890
            },
        ]
    );
}

#[test]
fn room_filter_runs_before_deduplication_and_the_report_cap() {
    let listeners = (1024..1104)
        .rev()
        .map(|port| Listener {
            port,
            inode: u64::from(port),
        })
        .chain([Listener {
            port: 1064,
            inode: 99999,
        }])
        .collect::<Vec<_>>();
    let room_inodes = (1064..1104).chain([99999]).collect();
    assert_eq!(
        candidate_ports(&listeners, &room_inodes),
        (1064..1096).collect::<Vec<_>>()
    );
}

#[test]
fn room_scoped_first_report_opens_existing_listeners() {
    let mut sync = PortSync::default();
    assert_eq!(
        sync.observe(0, &[3000], Some(PortsScope::Room)),
        [PortAction::Open(3000)]
    );
}

#[test]
fn room_scope_does_not_inherit_the_legacy_baseline() {
    let mut sync = PortSync::default();
    assert!(sync.observe(0, &[3000], None).is_empty());
    assert_eq!(
        sync.observe(0, &[3000], Some(PortsScope::Room)),
        [PortAction::Open(3000)]
    );
}

#[test]
fn port_sync_baselines_debounces_parks_and_reoffers() {
    let mut sync = PortSync::default();
    assert!(sync.observe(0, &[1500], None).is_empty());
    assert_eq!(
        sync.observe(0, &[1500, 3000], None),
        [PortAction::Open(3000)]
    );
    let choice = sync.choose_local_port(0, 3000, |_| true, || None);
    assert_eq!(choice.local, Some(3000));
    sync.mark_opened(0, 3000);
    assert!(
        sync.reopen_active().is_empty(),
        "held forwards stay untouched"
    );
    assert!(sync.observe(0, &[1500], None).is_empty());
    assert!(sync.observe(0, &[1500], None).is_empty());
    assert_eq!(
        sync.observe(0, &[1500], None),
        [PortAction::Close {
            remote: 3000,
            local: 3000
        }]
    );

    assert_eq!(
        sync.observe(0, &[1500, 4000], None),
        [PortAction::Open(4000)]
    );
    sync.mark_open_failed(0, 4000, "administratively prohibited".to_owned());
    assert_eq!(
        sync.forwards.get(&4000).map(|forward| &forward.state),
        Some(&ForwardState::Refused {
            error: "administratively prohibited".to_owned()
        })
    );
    assert!(sync.observe(0, &[1500, 4000], None).is_empty());
    assert!(sync.observe(0, &[1500], None).is_empty());
    assert_eq!(
        sync.observe(0, &[1500, 4000], None),
        [PortAction::Open(4000)]
    );
}

#[test]
fn port_sync_caps_active_forwards() {
    let mut sync = PortSync::default();
    sync.observe(0, &[], None);
    let report = (2000..2020).collect::<Vec<_>>();
    let actions = sync.observe(0, &report, None);

    assert_eq!(actions.len(), MAX_ACTIVE_FORWARDS);
    assert_eq!(actions.first(), Some(&PortAction::Open(2000)));
    assert_eq!(actions.last(), Some(&PortAction::Open(2015)));
    assert_eq!(
        sync.forwards.get(&2019).map(|f| &f.state),
        Some(&ForwardState::Limit)
    );
    sync.choose_local_port(0, 2000, |_| true, || None);
    sync.mark_opened(0, 2000);
    let report = (2001..2020).collect::<Vec<_>>();
    assert!(sync.observe(0, &report, None).is_empty());
    assert!(sync.observe(0, &report, None).is_empty());
    assert_eq!(
        sync.observe(0, &report, None),
        [
            PortAction::Close {
                remote: 2000,
                local: 2000
            },
            PortAction::Open(2016)
        ]
    );
    let pending = sync.snapshot();
    sync.choose_local_port(0, 2016, |_| true, || None);
    assert!(
        [pending, sync.snapshot()]
            .iter()
            .all(|entries| entries.iter().all(|entry| entry.remote != 2016)),
        "a limit entry with a free slot stays unpublished until its report open settles"
    );
    sync.mark_opened(0, 2016);
    assert_eq!(sync.snapshot()[0].state, ForwardState::Forwarded);
}

#[test]
fn port_sync_reopens_only_after_the_master_is_lost() {
    let mut sync = PortSync::default();
    sync.observe(0, &[], None);
    assert_eq!(
        sync.observe(0, &[3000, 4000], None),
        [PortAction::Open(3000), PortAction::Open(4000)]
    );
    sync.choose_local_port(0, 3000, |port| port != 3000, || None);
    sync.choose_local_port(0, 4000, |_| true, || None);
    sync.mark_opened(0, 3000);
    sync.mark_opened(0, 4000);
    sync.mark_master_lost(0);
    assert_eq!(
        sync.forwards.get(&3000).map(|f| &f.state),
        Some(&ForwardState::Reopening)
    );
    assert_eq!(
        sync.reopen_active(),
        [PortAction::Reopen(3000), PortAction::Reopen(4000)]
    );
    let choice = sync.choose_local_port(0, 3000, |_| true, || None);
    assert_eq!(choice.local, Some(3001));
    sync.mark_opened(0, 3000);
    sync.mark_opened(0, 4000);
    assert!(
        sync.reopen_active().is_empty(),
        "a replacement opens each forward once"
    );
    assert!(sync.observe(0, &[], None).is_empty());
    assert!(sync.observe(0, &[], None).is_empty());
    assert_eq!(
        sync.observe(0, &[], None),
        [
            PortAction::Close {
                remote: 3000,
                local: 3001
            },
            PortAction::Close {
                remote: 4000,
                local: 4000
            }
        ]
    );
}

#[test]
fn local_port_selection_scans_above_busy_ports() {
    let mut sync = PortSync::default();
    let mut tried = Vec::new();
    let choice = sync.choose_local_port(
        0,
        3000,
        |port| {
            tried.push(port);
            port == 3002
        },
        || None,
    );
    assert_eq!(
        choice.local,
        Some(3002),
        "busy candidates are remapped to the next free port"
    );
    assert_eq!(tried, [3000, 3001, 3002]);
}

#[test]
fn local_port_pins_survive_close_and_reserve_the_port_for_the_listener() {
    let mut sync = PortSync::default();
    sync.observe(0, &[], None);
    sync.observe(0, &[3000], None);
    let choice = sync.choose_local_port(0, 3000, |port| port != 3000, || None);
    assert_eq!(choice.local, Some(3001));
    sync.mark_opened(0, 3000);
    sync.observe(0, &[], None);
    sync.observe(0, &[], None);
    assert_eq!(
        sync.observe(0, &[], None),
        [PortAction::Close {
            remote: 3000,
            local: 3001
        }]
    );
    assert_eq!(
        sync.pins.get(&3000).copied(),
        Some(3001),
        "a closed listener keeps its pin"
    );
    sync.observe(0, &[3001], None);
    assert_eq!(
        sync.choose_local_port(0, 3001, |_| true, || None).local,
        Some(3002),
        "another remote never takes a dormant pin"
    );
    sync.mark_opened(0, 3001);
    assert_eq!(
        sync.observe(0, &[3000, 3001], None),
        [PortAction::Open(3000)]
    );
    assert_eq!(
        sync.choose_local_port(0, 3000, |_| true, || None).local,
        Some(3001),
        "a returning listener keeps its URL even if its original port is free"
    );
}

#[test]
fn local_port_selection_moves_a_busy_pin_upwards() {
    let mut sync = PortSync::default();
    let first = sync.choose_local_port(0, 3000, |port| port != 3000, || None);
    assert_eq!(first.local, Some(3001));
    let second = sync.choose_local_port(0, 3000, |port| port != 3001, || None);
    assert_eq!(
        second.local,
        Some(3002),
        "reopen scans above the pin, not from the now-free remote port"
    );
    assert_eq!(sync.pins.get(&3000).copied(), Some(3002));
    assert_eq!(
        (first.tried, second.tried),
        (3000, 3001),
        "each choice reports the port it tried first, not the one it moved to"
    );
}

#[test]
fn local_port_selection_uses_an_os_pick_after_the_short_scan() {
    let mut sync = PortSync::default();
    let mut tried = Vec::new();
    let choice = sync.choose_local_port(
        0,
        3000,
        |port| {
            tried.push(port);
            port == 45000
        },
        || Some(45000),
    );
    assert_eq!(
        choice.local,
        Some(45000),
        "the OS pick follows an exhausted nearby scan"
    );
    assert_eq!(tried.first(), Some(&3000));
    assert_eq!(tried.last(), Some(&45000));
    assert!(tried.len() > 2);
    let max_choice = sync.choose_local_port(0, u16::MAX, |port| port == 45001, || Some(45001));
    assert_eq!(
        max_choice.local,
        Some(45001),
        "the nearby scan does not wrap at the last port"
    );
}

#[test]
fn local_port_selection_rejects_an_os_pick_reserved_by_another_remote() {
    let mut sync = PortSync::default();
    let first = sync.choose_local_port(0, 4000, |port| port == 45000, || Some(45000));
    assert_eq!(first.local, Some(45000));
    let mut picks = [45000, 45001].into_iter();
    let second = sync.choose_local_port(0, 3000, |port| port >= 45000, || picks.next());
    assert_eq!(second.local, Some(45001));
}

#[test]
fn local_port_exhaustion_is_visible_and_retried_on_the_next_report() {
    let mut sync = PortSync::default();
    sync.observe(0, &[], None);
    sync.observe(0, &[3000], None);
    let choice = sync.choose_local_port(0, 3000, |_| false, || None);
    assert_eq!(choice.local, None);
    assert_eq!(
        sync.forwards.get(&3000).map(|f| &f.state),
        Some(&ForwardState::NoLocalPort)
    );
    assert_eq!(sync.observe(0, &[3000], None), [PortAction::Open(3000)]);
    sync.choose_local_port(0, 3000, |_| true, || None);
    assert!(
        sync.snapshot().is_empty(),
        "an allocation retry stays unpublished until its report open settles"
    );
    sync.mark_opened(0, 3000);
    assert_eq!(sync.snapshot()[0].state, ForwardState::Forwarded);
}

#[test]
fn control_specs_open_and_cancel_the_same_loopback_forward() {
    let target = RemoteTarget::parse("dev-box:query-engine").unwrap();
    let control = PathBuf::from("/tmp/rimz.sock");
    assert_eq!(
        open_spec(&target, &control, 3001, 3000).args,
        [
            "-S",
            "/tmp/rimz.sock",
            "-O",
            "forward",
            "-L",
            "127.0.0.1:3001:localhost:3000",
            "-o",
            "BatchMode=yes",
            "--",
            "dev-box",
        ]
    );
    assert_eq!(
        cancel_spec(&target, &control, 3001, 3000).args[2..6],
        ["-O", "cancel", "-L", "127.0.0.1:3001:localhost:3000"]
    );
}

#[test]
fn master_reopen_keeps_its_origin_when_local_port_allocation_is_retried() {
    let mut sync = PortSync::default();
    sync.observe(0, &[], None);
    sync.observe(0, &[3000], None);
    sync.choose_local_port(0, 3000, |_| true, || None);
    sync.mark_opened(0, 3000);
    sync.mark_master_lost(0);
    assert_eq!(sync.reopen_active(), [PortAction::Reopen(3000)]);
    for _ in 0..2 {
        let choice = sync.choose_local_port(0, 3000, |_| false, || None);
        assert_eq!(choice.local, None);
        assert_eq!(
            sync.observe(0, &[3000], None),
            [PortAction::Reopen(3000)],
            "an allocation retry must remain master recovery, not a new report open"
        );
    }
    let choice = sync.choose_local_port(0, 3000, |_| true, || None);
    assert_eq!(choice.local, Some(3000));
    assert_eq!(sync.snapshot()[0].state, ForwardState::Reopening);
    sync.mark_opened(0, 3000);
    assert!(sync.reopen_active().is_empty());
}
