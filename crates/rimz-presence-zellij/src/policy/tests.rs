use super::*;
use std::collections::BTreeMap;

fn pane(id: u32) -> PaneFields {
    PaneFields {
        id,
        is_plugin: false,
        is_fullscreen: false,
        is_suppressed: false,
        is_floating: false,
        exited: false,
        is_held: false,
        tab_position: 0,
        tab_viewed: false,
        stable_tab_id: Some(0),
        tab_name: Some("main".to_owned()),
        pane_x: Some(0),
        pane_columns: Some(80),
        title: format!("pane-{id}"),
        pane_command: None,
        pane_cwd: None,
        pane_pid: None,
        terminal_command: Some("zsh".to_owned()),
    }
}

fn tabs(panes: Vec<PaneFields>) -> BTreeMap<usize, Vec<PaneFields>> {
    BTreeMap::from([(0, panes)])
}

fn raw_hash_from_tabs(tabs: &BTreeMap<usize, Vec<PaneFields>>) -> u64 {
    raw_stable_hash(tabs.iter().flat_map(|(tab, panes)| {
        panes
            .iter()
            .map(move |pane| (*tab, RawStablePaneFields::from_projected(pane)))
    }))
}

#[test]
fn raw_stable_hash_ignores_titles_but_tracks_stable_fields() {
    let base = tabs(vec![pane(1)]);
    let mut renamed = pane(1);
    renamed.title = "line-mutated agent title".to_owned();
    assert_eq!(
        raw_hash_from_tabs(&base),
        raw_hash_from_tabs(&tabs(vec![renamed])),
        "title-only PaneUpdate events must stay on the cheap path",
    );

    let mut resized = pane(1);
    resized.pane_columns = Some(120);
    assert_ne!(
        raw_hash_from_tabs(&base),
        raw_hash_from_tabs(&tabs(vec![resized])),
        "geometry changes are stable pane state",
    );

    let mut fullscreen = pane(1);
    fullscreen.is_fullscreen = true;
    assert_ne!(
        raw_hash_from_tabs(&base),
        raw_hash_from_tabs(&tabs(vec![fullscreen])),
        "fullscreen transitions must republish topology",
    );
}

#[test]
fn pane_focus_signature_is_order_independent_and_tracks_focus_and_layer_fields() {
    let pane_a = RawPaneFocusFields {
        tab_position: 0,
        is_plugin: false,
        id: 1,
        is_focused: true,
        is_floating: false,
        is_suppressed: false,
    };
    let pane_b = RawPaneFocusFields {
        tab_position: 1,
        is_plugin: false,
        id: 2,
        is_focused: false,
        is_floating: false,
        is_suppressed: false,
    };
    let base = pane_focus_signature([pane_a, pane_b]);
    assert_eq!(
        base,
        pane_focus_signature([pane_b, pane_a]),
        "pane focus signature must not depend on manifest iteration order",
    );

    let variants = [
        (
            "focus",
            RawPaneFocusFields {
                is_focused: false,
                ..pane_a
            },
        ),
        (
            "floating",
            RawPaneFocusFields {
                is_floating: true,
                ..pane_a
            },
        ),
        (
            "suppressed",
            RawPaneFocusFields {
                is_suppressed: true,
                ..pane_a
            },
        ),
        (
            "tab",
            RawPaneFocusFields {
                tab_position: 2,
                ..pane_a
            },
        ),
        (
            "plugin_kind",
            RawPaneFocusFields {
                is_plugin: true,
                ..pane_a
            },
        ),
        ("id", RawPaneFocusFields { id: 9, ..pane_a }),
    ];
    let changed: Vec<_> = variants
        .iter()
        .map(|(name, variant)| (*name, pane_focus_signature([*variant, pane_b]) != base))
        .collect();
    assert_eq!(
        changed,
        variants
            .iter()
            .map(|(name, _)| (*name, true))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn tab_focus_signature_is_order_independent_and_tracks_floating_and_other_clients() {
    let tab_0 = RawTabFocusFields {
        tab_id: 10,
        are_floating_panes_visible: false,
        other_focused_clients: vec![3, 1],
    };
    let tab_1 = RawTabFocusFields {
        tab_id: 11,
        are_floating_panes_visible: false,
        other_focused_clients: vec![],
    };
    let base = tab_focus_signature([tab_0.clone(), tab_1.clone()]);
    let reordered = tab_focus_signature([
        tab_1.clone(),
        RawTabFocusFields {
            other_focused_clients: vec![1, 3],
            ..tab_0.clone()
        },
    ]);
    assert_eq!(
        base, reordered,
        "tab focus signature must ignore tab and client list ordering",
    );

    let variants = [
        (
            "floating_visible",
            RawTabFocusFields {
                are_floating_panes_visible: true,
                ..tab_0.clone()
            },
        ),
        (
            "other_clients",
            RawTabFocusFields {
                other_focused_clients: vec![1, 2],
                ..tab_0.clone()
            },
        ),
        (
            "tab_id",
            RawTabFocusFields {
                tab_id: 99,
                ..tab_0.clone()
            },
        ),
    ];
    let changed: Vec<_> = variants
        .iter()
        .map(|(name, variant)| {
            (
                *name,
                tab_focus_signature([variant.clone(), tab_1.clone()]) != base,
            )
        })
        .collect();
    assert_eq!(
        changed,
        variants
            .iter()
            .map(|(name, _)| (*name, true))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn published_topology_payload_carries_clients_without_focus_verdict() {
    let manifest = vec![pane(1), pane(2)];
    let clients = ClientSample {
        views: vec![ClientViewEntry {
            client_id: 1,
            pane_id: ClientPaneId::Terminal(2),
        }],
    };
    let payload = published_topology_payload("rimz-test", 42, None, Some(clients), &manifest)
        .expect("topology payload publishes");

    let json = serde_json::to_value(payload).expect("topology serializes");
    assert!(json.get("focused_pane").is_none());
    assert_eq!(json["clients"]["views"][0]["pane_id"]["id"], 2);
    assert_eq!(json["panes"][0]["stable_tab_id"], 0);
    assert!(json["panes"].as_array().unwrap().iter().all(|pane| {
        pane.as_object()
            .is_some_and(|pane| !pane.contains_key("is_focused"))
    }));
}

#[test]
fn published_topology_payload_carries_writer() {
    let payload = published_topology_payload(
        "rimz-test",
        42,
        Some(TopologyWriter {
            plugin_id: 9,
            client_id: None,
            loaded_at_ms: 1000,
            build: Some("wasm-build".to_owned()),
            config: Some("config-hash".to_owned()),
        }),
        None,
        &[pane(1)],
    )
    .expect("topology payload publishes");

    assert_eq!(
        payload.writer,
        Some(TopologyWriter {
            plugin_id: 9,
            client_id: None,
            loaded_at_ms: 1000,
            build: Some("wasm-build".to_owned()),
            config: Some("config-hash".to_owned()),
        }),
    );
}

#[test]
fn published_topology_payload_carries_event_enrichment() {
    let enriched = PaneFields {
        pane_command: Some("zsh".to_owned()),
        pane_cwd: Some("/repo/main".to_owned()),
        pane_pid: Some(101),
        ..pane(1)
    };
    let manifest = vec![enriched];
    let payload = published_topology_payload("rimz-test", 42, None, None, &manifest)
        .expect("topology payload publishes");
    let encoded = serde_json::to_value(payload).expect("payload serializes");

    assert_eq!(encoded["panes"][0]["pane_command"], "zsh");
    assert_eq!(encoded["panes"][0]["pane_cwd"], "/repo/main");
    assert_eq!(encoded["panes"][0]["pane_pid"], 101);
}

#[test]
fn command_updates_distinguish_foreground_shell_and_empty() {
    assert_eq!(
        foreground_command_update(&["vim".to_owned()], true),
        ForegroundCommandUpdate::Remember("vim".to_owned()),
    );
    assert_eq!(
        foreground_command_update(&["zsh".to_owned()], false),
        ForegroundCommandUpdate::Shell("zsh".to_owned()),
    );
    assert_eq!(
        foreground_command_update(&[], false),
        ForegroundCommandUpdate::Forget,
    );
}

#[test]
fn pane_fields_deserialize_legacy_payload_without_pid() {
    let mut with_pid = pane(1);
    with_pid.pane_pid = Some(101);
    let encoded = serde_json::to_value(with_pid).expect("pane serializes");
    let decoded: PaneFields = serde_json::from_value(encoded).expect("pane round-trips");
    assert_eq!(decoded.pane_pid, Some(101));

    let mut legacy = serde_json::to_value(pane(2)).expect("pane serializes");
    legacy.as_object_mut().unwrap().remove("pane_pid");
    let decoded: PaneFields = serde_json::from_value(legacy).expect("legacy pane parses");
    assert_eq!(decoded.pane_pid, None);
}

// --- PokePolicy: immediate change, duplicate floor, keepalive ---

#[test]
fn explicit_signal_pokes_immediately_without_a_manifest_baseline() {
    let mut policy = PokePolicy::new(0);
    policy.on_signal(10);

    assert_eq!(policy.due(10), vec![Poke::Changed]);
}

#[test]
fn change_pokes_once_without_a_follow_up_settle_poke() {
    let mut policy = PokePolicy::new(0);
    policy.on_signal(10);

    assert_eq!(policy.due(10), vec![Poke::Changed]);
    assert_eq!(
        policy.next_wake_at(),
        KEEPALIVE_MS,
        "a single change arms no follow-up settle poke before keepalive",
    );
    assert_eq!(policy.due(260), Vec::<Poke>::new());
    assert_eq!(policy.due(1_000), Vec::<Poke>::new());

    // A later real change outside POKE_FLOOR_MS fires immediately without
    // being held behind a settle poke's last_changed_poke stamp.
    policy.on_signal(1_010);
    assert_eq!(policy.due(1_010), vec![Poke::Changed]);
}

#[test]
fn duplicate_changes_inside_the_floor_defer_once_and_never_drop() {
    let mut policy = PokePolicy::new(0);
    policy.on_signal(100);
    assert_eq!(policy.due(100), vec![Poke::Changed]);

    // A split or command handoff fans out several events. The first refreshed
    // panes already, so duplicates inside the 100ms floor wait and collapse
    // into one follow-up — deferred, never dropped.
    policy.on_signal(150);
    policy.on_signal(180);
    assert_eq!(policy.due(199), Vec::<Poke>::new());
    assert_eq!(
        policy.next_wake_at(),
        100 + POKE_FLOOR_MS,
        "the follow-up is armed for the floor's end",
    );
    assert_eq!(policy.due(200), vec![Poke::Changed]);
    assert_eq!(
        policy.next_wake_at(),
        KEEPALIVE_MS,
        "the duplicate-burst poke arms no follow-up settle poke",
    );
    assert_eq!(policy.due(450), Vec::<Poke>::new());
}

#[test]
fn keepalive_fires_on_cadence_without_changes() {
    let mut policy = PokePolicy::new(0);
    assert_eq!(policy.due(KEEPALIVE_MS - 1), Vec::<Poke>::new());
    assert_eq!(policy.due(KEEPALIVE_MS), vec![Poke::Alive]);
    assert_eq!(
        policy.next_wake_at(),
        2 * KEEPALIVE_MS,
        "the next keepalive re-arms from the firing instant",
    );
}

#[test]
fn change_and_keepalive_can_fire_together() {
    let mut policy = PokePolicy::new(0);
    policy.on_signal(KEEPALIVE_MS);
    let pokes = policy.due(KEEPALIVE_MS);
    assert!(pokes.contains(&Poke::Changed));
    assert!(pokes.contains(&Poke::Alive));
}

#[test]
fn next_wake_is_the_earlier_of_change_and_keepalive() {
    let mut policy = PokePolicy::new(0);
    policy.on_signal(40);
    assert_eq!(
        policy.next_wake_at(),
        40,
        "a pending change wakes immediately before the keepalive",
    );
}

// --- TimerGate: host-timer dedup across superseded chains ---

#[test]
fn timer_gate_dedupes_equal_and_later_deadlines() {
    let mut gate = TimerGate::default();
    assert!(gate.should_arm(1_000), "nothing armed: arm");
    assert!(!gate.should_arm(1_000), "same deadline: already covered");
    assert!(
        !gate.should_arm(5_000),
        "later deadline: the armed timer wakes first",
    );
    assert!(gate.should_arm(500), "earlier deadline supersedes");
}

#[test]
fn timer_gate_collapses_a_superseded_chain() {
    // The load arms the keepalive, then an earlier change supersedes it — two host
    // timers are now outstanding, and Zellij fires both.
    let mut gate = TimerGate::default();
    assert!(gate.should_arm(60_000));
    assert!(gate.should_arm(30_100));

    gate.on_fire(30_100);
    assert!(
        gate.should_arm(60_000),
        "after the earlier timer fires the keepalive re-arms",
    );
    gate.on_fire(60_000);
    assert!(
        gate.should_arm(120_000),
        "the fired keepalive chains forward",
    );

    // The timer superseded at 30_200 fires late, while the 120s chain is
    // outstanding: it must read as stale — clearing the mark here would arm
    // a duplicate for a deadline already covered, and since every fire
    // re-arms one successor, the duplicate would be a chain that never
    // collapses.
    gate.on_fire(60_005);
    assert!(
        !gate.should_arm(120_000),
        "a stale fire arms no duplicate chain",
    );
}
