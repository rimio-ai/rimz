use super::*;
use crate::config::MuxStatusBar;
use crate::mux::KeymapBind;
use serde_json::json;

#[test]
fn old_full_status_is_pending_without_migrating_the_birth_record() {
    let record: Record = serde_json::from_value(json!({
        "version": 1,
        "session": {"mux.status_bar": "full"},
        "client": null
    }))
    .unwrap();
    let PendingSettings::Tracked(pending) =
        diff(Some(&record), &MachineConfig::default(), MuxName::Zellij)
    else {
        panic!("tracked room")
    };
    assert!(
        pending.contains(&PendingSetting {
            key: "mux.status_bar".into(),
            configured: Some(json!("on")),
            recorded: Some(json!("full")),
            when: AppliesWhen::RoomStart,
        }),
        "{pending:?}"
    );
    assert_eq!(record.session.unwrap()["mux.status_bar"], json!("full"));
}

#[test]
fn every_room_setting_has_its_apply_class() {
    use AppliesWhen::{Attach, Reload, RoomStart};
    let config = MachineConfig::default();
    let table = classes(&config, MuxName::Zellij);
    for key in [
        "mouse_click_through",
        "focus_follows_mouse",
        "advanced_mouse_actions",
        "mouse_hover_effects",
        "pane_frames",
        "copy_clipboard",
        "copy_on_select",
    ] {
        assert_eq!(table.get(format!("zellij.{key}").as_str()), Some(&Reload));
    }
    for key in [
        "session_serialization",
        "disable_session_metadata",
        "scroll_buffer_size",
        "on_force_close",
        "osc8_hyperlinks",
        "show_startup_tips",
        "show_release_notes",
    ] {
        assert_eq!(
            table.get(format!("zellij.{key}").as_str()),
            Some(&RoomStart)
        );
    }
    for key in ["mouse_mode", "support_kitty_keyboard_protocol"] {
        assert_eq!(table.get(format!("zellij.{key}").as_str()), Some(&Attach));
    }
    assert_eq!(table.get("mux.status_bar"), Some(&RoomStart));
    assert!(!table.contains_key("mux.default"));
    assert_eq!(table.get("sidebar.focus_key"), Some(&Reload));
    assert_eq!(table.get("sidebar.zoom_key"), Some(&Reload));
    for key in [
        "room.style",
        "keys.keymap",
        "keys.prefix",
        "keys.bind.normal",
        "keys.bind.prefix",
        "keys.bind.resize",
        "keys.bind.move",
        "keys.bind.pane",
        "keys.bind.tab",
    ] {
        assert_eq!(table.get(key), Some(&Reload), "{key}");
    }
    let tmux = classes(&config, MuxName::Tmux);
    assert_eq!(tmux.get("mux.status_bar"), Some(&Reload));
    for key in [
        "mouse",
        "focus_events",
        "history_limit",
        "allow_passthrough",
        "set_clipboard",
        "extended_keys",
        "extended_keys_format",
        "escape_time_ms",
        "renumber_windows",
        "aggressive_resize",
        "pane_border_status",
        "pane_border_lines",
    ] {
        assert_eq!(tmux.get(format!("tmux.{key}").as_str()), Some(&Reload));
    }
}

#[test]
fn changing_room_style_defers_the_zellij_bar_but_not_the_keymap() {
    let mut record = Record::default();
    record.replace_session(&MultiplexerConfig::from(&MachineConfig::default()));
    let config = MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        "[room]\nstyle='rimz'\n",
        std::path::Path::new("missing-definitions"),
    )
    .unwrap();
    assert_eq!(
        classes(&config, MuxName::Zellij).get("room.style"),
        Some(&AppliesWhen::Reload)
    );
    let PendingSettings::Tracked(pending) = diff(Some(&record), &config, MuxName::Zellij) else {
        panic!("tracked room")
    };
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].key, "mux.status_bar");
    assert_eq!(pending[0].configured, Some(json!("off")));
    assert_eq!(pending[0].when, AppliesWhen::RoomStart);
}

#[test]
fn birth_replaces_session_and_clears_prior_client() {
    let mut record = Record::default();
    let mut config = MultiplexerConfig::default();
    config.zellij.scroll_buffer_size = Some(10000);
    config.zellij.pane_frames = Some(true);
    record.replace_session(&config);
    assert!(record.session.is_some(), "birth records its settings");
    let session = record.session.as_ref().unwrap();
    assert_eq!(session["mux.status_bar"], json!("on"));
    assert_eq!(session["zellij.scroll_buffer_size"], json!(10000));
    assert_eq!(session["zellij.pane_frames"], json!(true));
    for fixed in [
        "auto_layout",
        "stacked_resize",
        "stacked_pane_list",
        "serialize_pane_viewport",
    ] {
        assert!(!session.contains_key(&format!("zellij.{fixed}")));
    }
    config.status_bar = MuxStatusBar::Off;
    config.zellij.pane_frames = None;
    record.client = Some(BTreeMap::new());
    record.replace_session(&config);
    assert_eq!(
        record.session.as_ref().unwrap()["mux.status_bar"],
        json!("off")
    );
    assert!(
        !record
            .session
            .as_ref()
            .unwrap()
            .contains_key("zellij.pane_frames")
    );
    assert!(record.client.is_none());
    let mut successor = Record::default();
    successor.replace_session(&config);
    assert_eq!(successor.session, record.session);
}

#[test]
fn handoff_updates_only_live_keys_without_fabricating_a_birth() {
    let mut record = Record {
        session: Some(BTreeMap::from([
            ("zellij.pane_frames".into(), json!(false)),
            ("zellij.copy_on_select".into(), json!(true)),
            ("zellij.session_serialization".into(), json!(false)),
            (
                "zellij.support_kitty_keyboard_protocol".into(),
                json!(false),
            ),
        ])),
        ..Record::default()
    };
    let config = ZellijConfig {
        pane_frames: Some(true),
        session_serialization: true,
        support_kitty_keyboard_protocol: Some(true),
        ..Default::default()
    };
    record.merge_live(&super::super::zellij::zellij_session_options(&config));
    let session = record.session.as_ref().unwrap();
    assert_eq!(session["zellij.pane_frames"], json!(true));
    assert_eq!(session["zellij.copy_on_select"], json!(true));
    assert_eq!(session["zellij.session_serialization"], json!(false));
    assert_eq!(
        session["zellij.support_kitty_keyboard_protocol"],
        json!(false)
    );
    let mut older = Record::default();
    older.merge_live(&super::super::zellij::zellij_session_options(&config));
    assert!(older.session.is_none());
}

#[test]
fn attach_records_exactly_the_client_flags_and_replaces_previous_ones() {
    let mut record = Record::default();
    record.replace_client(&ZellijConfig {
        mouse_mode: Some(false),
        support_kitty_keyboard_protocol: Some(true),
        ..Default::default()
    });
    assert_eq!(
        record.client,
        Some(BTreeMap::from([
            ("zellij.mouse_mode".into(), json!(false)),
            ("zellij.support_kitty_keyboard_protocol".into(), json!(true)),
        ]))
    );
    record.replace_client(&ZellijConfig {
        mouse_mode: Some(true),
        ..Default::default()
    });
    assert_eq!(record.client, Some(BTreeMap::new()));
    assert!(record.session.is_none());
}

#[test]
fn pending_compares_birth_removals_and_attach_assertions_but_not_live_changes() {
    let record = Record {
        session: Some(BTreeMap::from([
            ("mux.status_bar".into(), json!("on")),
            ("zellij.pane_frames".into(), json!(false)),
            ("zellij.copy_on_select".into(), json!(true)),
        ])),
        client: Some(BTreeMap::new()),
        ..Record::default()
    };
    let mut config = MachineConfig::default();
    config.mux.status_bar = Some(MuxStatusBar::Off);
    config.zellij.pane_frames = Some(true);
    config.zellij.mouse_mode = Some(false);
    config.mux.default = Some(MuxName::Tmux);
    let PendingSettings::Tracked(pending) = diff(Some(&record), &config, MuxName::Zellij) else {
        panic!("tracked room")
    };
    for (key, configured, recorded, when) in [
        (
            "mux.status_bar",
            Some(json!("off")),
            Some(json!("on")),
            AppliesWhen::RoomStart,
        ),
        (
            "zellij.copy_on_select",
            None,
            Some(json!(true)),
            AppliesWhen::RoomStart,
        ),
        (
            "zellij.mouse_mode",
            Some(json!(false)),
            None,
            AppliesWhen::Attach,
        ),
    ] {
        assert!(
            pending.contains(&PendingSetting {
                key: key.into(),
                configured,
                recorded,
                when
            }),
            "{pending:?}"
        );
    }
    assert!(
        !pending
            .iter()
            .any(|p| p.key == "zellij.pane_frames" || p.key == "mux.default")
    );
    config.zellij.mouse_mode = Some(true);
    let PendingSettings::Tracked(pending) = diff(Some(&record), &config, MuxName::Zellij) else {
        unreachable!()
    };
    assert!(!pending.iter().any(|p| p.when == AppliesWhen::Attach));
    config.zellij.mouse_mode = Some(false);
    let no_client = Record {
        client: None,
        ..record
    };
    let PendingSettings::Tracked(pending) = diff(Some(&no_client), &config, MuxName::Zellij) else {
        unreachable!()
    };
    assert!(!pending.iter().any(|p| p.when == AppliesWhen::Attach));
}

#[test]
fn absent_or_future_records_predate_tracking_only_on_zellij() {
    let config = MachineConfig::default();
    let temp = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    for record in [
        None,
        Some(Record::default()),
        Some(Record {
            version: 2,
            session: Some(BTreeMap::new()),
            ..Record::default()
        }),
    ] {
        if let Some(record) = record {
            std::fs::write(
                runtime.lane_path("room-settings.json"),
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
        }
        assert_eq!(
            pending(&runtime, &config, MuxName::Zellij),
            PendingSettings::BeforeTracking
        );
        assert_eq!(
            pending(&runtime, &config, MuxName::Tmux),
            PendingSettings::Tracked(vec![])
        );
    }
    let record: Record = serde_json::from_value(json!({"version": 1,
        "session": {"unknown.future": 9}}))
    .unwrap();
    let PendingSettings::Tracked(pending) = diff(Some(&record), &config, MuxName::Zellij) else {
        panic!("known version")
    };
    assert!(!pending.iter().any(|p| p.key == "unknown.future"));
}

#[test]
fn releasing_a_false_mouse_override_names_the_configured_true_value() {
    let mut config = MachineConfig::default();
    let mut record = Record::default();
    record.replace_session(&MultiplexerConfig::from(&config));
    record.replace_client(&ZellijConfig {
        mouse_mode: Some(false),
        ..Default::default()
    });
    config.zellij.mouse_mode = Some(true);
    assert_eq!(
        diff(Some(&record), &config, MuxName::Zellij),
        PendingSettings::Tracked(vec![PendingSetting {
            key: "zellij.mouse_mode".into(),
            configured: Some(json!(true)),
            recorded: Some(json!(false)),
            when: AppliesWhen::Attach,
        }]),
        "an unassertable true is not an unset config key"
    );
}

fn parsed_config(text: &str) -> MachineConfig {
    MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        text,
        std::path::Path::new("missing-definitions"),
    )
    .unwrap()
}

fn runtime_for(root: &std::path::Path, project_name: &str) -> RuntimePaths {
    let project = root.join(project_name);
    let runtime =
        RuntimePaths::under(crate::ids::WorkspaceId::from_project_root(&project), root).unwrap();
    runtime.ensure_dirs().unwrap();
    runtime
}

#[test]
fn apply_tmux_keys_round_trips_and_failed_apply_keeps_prior_applied() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime_for(temp.path(), "room-a");
    let rimz_map = parsed_config("[room]\nstyle = 'rimz'\n").room_keymap();
    let tmux_map = parsed_config("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n").room_keymap();

    assert_eq!(applied_keys(&runtime, MuxName::Tmux), None);
    let mut saw_sent_before_apply = false;
    let initial_err = apply_tmux_keys(&runtime, &rimz_map, || -> Result<KeymapBind, &str> {
        saw_sent_before_apply = read_keys_file(&runtime.tmux_keys_path())
            .and_then(|file| file.sent)
            .is_some_and(|sent| sent.fingerprint == rimz_map.fingerprint())
            && applied_keys(&runtime, MuxName::Tmux).is_none();
        Err("initial fail")
    });
    assert_eq!(initial_err, Err("initial fail"));
    assert!(saw_sent_before_apply);
    assert_eq!(applied_keys(&runtime, MuxName::Tmux), None);

    {
        let _clock =
            crate::utils::time::pin_clock(jiff::Timestamp::from_millisecond(1_000).unwrap());
        assert_eq!(
            apply_tmux_keys(&runtime, &rimz_map, || Ok::<_, &str>(KeymapBind::default())),
            Ok(KeymapBind::default())
        );
    }
    let recorded = applied_keys(&runtime, MuxName::Tmux).expect("applied record present");
    assert_eq!(recorded.applied.fingerprint, rimz_map.fingerprint());
    assert_eq!(recorded.applied.keymap_name.as_deref(), Some("rimz"));
    assert_eq!(recorded.applied.room_style, RoomStyle::Rimz);
    assert_eq!(recorded.applied.applied_at_ms, 1_000);
    assert_eq!(recorded.applied.label(), "rimz keymap");
    assert_eq!(recorded.sent_fingerprint, Some(rimz_map.fingerprint()));
    assert_eq!(recorded.sent_at_ms, Some(1_000));

    assert_eq!(
        apply_tmux_keys(&runtime, &tmux_map, || Err::<KeymapBind, _>("bind failed")),
        Err("bind failed")
    );
    let after_failed =
        applied_keys(&runtime, MuxName::Tmux).expect("prior applied survives failed reload");
    assert_eq!(after_failed.applied, recorded.applied);
    assert_eq!(after_failed.sent_fingerprint, Some(tmux_map.fingerprint()));

    let incomplete = KeymapBind {
        failed: vec!["Alt+?".to_owned()],
    };
    {
        let _clock =
            crate::utils::time::pin_clock(jiff::Timestamp::from_millisecond(1_500).unwrap());
        assert_eq!(
            apply_tmux_keys(&runtime, &tmux_map, || Ok::<_, &str>(incomplete.clone())),
            Ok(incomplete)
        );
    }
    let after_incomplete =
        applied_keys(&runtime, MuxName::Tmux).expect("prior applied survives an incomplete bind");
    assert_eq!(after_incomplete.applied, recorded.applied);
    assert_eq!(
        after_incomplete.sent_fingerprint,
        Some(tmux_map.fingerprint())
    );
    assert_eq!(after_incomplete.sent_at_ms, Some(1_500));

    {
        let _clock =
            crate::utils::time::pin_clock(jiff::Timestamp::from_millisecond(2_000).unwrap());
        assert_eq!(
            apply_tmux_keys(&runtime, &tmux_map, || Ok::<_, &str>(KeymapBind::default())),
            Ok(KeymapBind::default())
        );
    }
    let updated = applied_keys(&runtime, MuxName::Tmux).expect("updated applied record");
    assert_eq!(updated.applied.fingerprint, tmux_map.fingerprint());
    assert_eq!(updated.applied.keymap_name.as_deref(), Some("tmux"));
    assert_eq!(updated.applied.applied_at_ms, 2_000);
    assert_eq!(updated.applied.label(), "tmux keymap");
    assert_eq!(updated.sent_fingerprint, Some(tmux_map.fingerprint()));
    assert_eq!(updated.sent_at_ms, Some(2_000));
}

#[test]
fn apply_tmux_keys_holds_the_lock_from_sent_through_applied_so_sibling_binds_serialize() {
    let temp = tempfile::tempdir().unwrap();
    let runtime_a = runtime_for(temp.path(), "room-a");
    let runtime_b = runtime_for(temp.path(), "room-b");
    let map_a = parsed_config("[room]\nstyle = 'rimz'\n").room_keymap();
    let map_b = parsed_config("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n").room_keymap();

    let (lock_free_during_bind, sent_during_bind, sibling_saw) = std::thread::scope(|scope| {
        let mut lock_free = None;
        let mut sent = None;
        let mut sibling = None;
        apply_tmux_keys(&runtime_a, &map_a, || {
            lock_free = Some(
                WorkspaceLock::try_acquire(&runtime_a.tmux_keys_lock())
                    .unwrap()
                    .is_some(),
            );
            sent = read_keys_file(&runtime_a.tmux_keys_path())
                .and_then(|file| file.sent)
                .map(|sent| sent.fingerprint);
            sibling = Some(scope.spawn(|| {
                let mut seen = None;
                let bound = apply_tmux_keys(&runtime_b, &map_b, || {
                    seen = applied_keys(&runtime_b, MuxName::Tmux);
                    Ok::<_, ()>(KeymapBind::default())
                });
                (bound, seen)
            }));
            Ok::<_, ()>(KeymapBind::default())
        })
        .unwrap();
        let sibling = sibling.map(|handle| handle.join().unwrap());
        (lock_free, sent, sibling)
    });

    assert_eq!(
        lock_free_during_bind,
        Some(false),
        "the tmux keys lock is held while the bind runs"
    );
    assert_eq!(sent_during_bind, Some(map_a.fingerprint()));
    let (bound, seen) = sibling_saw.expect("the sibling bind ran");
    assert_eq!(bound, Ok(KeymapBind::default()));
    let seen = seen.expect("the sibling bind starts after the first recorded applied");
    assert_eq!(
        (seen.applied.fingerprint, seen.sent_fingerprint),
        (map_a.fingerprint(), Some(map_b.fingerprint()))
    );
    assert_eq!(
        applied_keys(&runtime_a, MuxName::Tmux).map(|record| record.applied.fingerprint),
        Some(map_b.fingerprint())
    );
}

#[test]
fn a_retry_of_the_same_keymap_restamps_sent_on_both_muxes() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime_for(temp.path(), "room-a");
    let keymap = parsed_config("[room]\nstyle = 'rimz'\n").room_keymap();
    let sent_at = |path: &std::path::Path| {
        read_keys_file(path)
            .and_then(|file| file.sent)
            .and_then(|sent| sent.sent_at_ms)
    };

    let mut stamps = Vec::new();
    for at in [1_000, 30_000] {
        let _clock = crate::utils::time::pin_clock(jiff::Timestamp::from_millisecond(at).unwrap());
        let failed = apply_tmux_keys(&runtime, &keymap, || Err::<KeymapBind, _>("bind failed"));
        record_zellij_keys_sent(&runtime, &keymap, "cfg").unwrap();
        stamps.push((
            failed,
            sent_at(&runtime.tmux_keys_path()),
            sent_at(&runtime.lane_path("applied-keys.json")),
        ));
    }
    assert_eq!(
        stamps,
        [
            (Err("bind failed"), Some(1_000), Some(1_000)),
            (Err("bind failed"), Some(30_000), Some(30_000)),
        ]
    );
}

#[test]
fn zellij_sent_writes_nothing_once_applied_and_sent_match_and_replaces_a_stale_attempt() {
    use std::os::unix::fs::MetadataExt;

    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime_for(temp.path(), "room-a");
    let rimz_map = parsed_config("[room]\nstyle = 'rimz'\n").room_keymap();
    let tmux_map = parsed_config("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n").room_keymap();
    let path = runtime.lane_path("applied-keys.json");
    let sent = || read_keys_file(&path).and_then(|file| file.sent);

    record_zellij_keys_sent(&runtime, &rimz_map, "cfg-rimz").unwrap();
    assert!(promote_zellij_keys(&runtime, "cfg-rimz", 500).unwrap());
    let held_open = std::fs::File::open(&path).unwrap();
    let before = held_open.metadata().unwrap();
    record_zellij_keys_sent(&runtime, &rimz_map, "cfg-rimz").unwrap();
    let after = std::fs::metadata(&path).unwrap();
    assert_eq!(
        (before.dev(), before.ino()),
        (after.dev(), after.ino()),
        "a settled room's re-send must not rewrite applied-keys.json"
    );
    drop(held_open);

    record_zellij_keys_sent(&runtime, &tmux_map, "cfg-tmux").unwrap();
    record_zellij_keys_sent(&runtime, &rimz_map, "cfg-rimz").unwrap();
    let resent = sent().expect("sent present");
    assert_eq!(
        (resent.fingerprint, resent.plugin_config.as_deref()),
        (rimz_map.fingerprint(), Some("cfg-rimz")),
        "a stale attempt is replaced even while applied matches"
    );
}

fn keys_record(applied: &str, sent: Option<(&str, Option<u64>)>) -> RoomKeysRecord {
    RoomKeysRecord {
        applied: AppliedKeymap {
            fingerprint: applied.to_owned(),
            keymap_name: None,
            room_style: RoomStyle::Rimz,
            applied_at_ms: 1,
        },
        sent_fingerprint: sent.map(|(fingerprint, _)| fingerprint.to_owned()),
        sent_at_ms: sent.and_then(|(_, at)| at),
    }
}

#[test]
fn room_keys_state_reads_each_row_of_the_state_table() {
    use RoomKeysState::{Bound, JustSent, NotTaken, Pending};

    let now = 1_000_000;
    let cases = [
        ("bound", keys_record("saved", Some(("other", Some(now))))),
        ("bound, nothing sent", keys_record("saved", None)),
        ("pending, never sent", keys_record("old", None)),
        (
            "pending, other keys sent",
            keys_record("old", Some(("other", Some(now)))),
        ),
        (
            "just sent",
            keys_record("old", Some(("saved", Some(now - 14_999)))),
        ),
        (
            "not taken at the window",
            keys_record("old", Some(("saved", Some(now - 15_000)))),
        ),
        (
            "not taken long after",
            keys_record("old", Some(("saved", Some(now - 120_000)))),
        ),
        (
            "not taken, no stamp",
            keys_record("old", Some(("saved", None))),
        ),
        (
            "a future stamp reads as age 0",
            keys_record("old", Some(("saved", Some(now + 60_000)))),
        ),
    ];
    let states: Vec<_> = cases
        .iter()
        .map(|(case, record)| (*case, record.state("saved", now)))
        .collect();
    assert_eq!(
        states,
        [
            ("bound", Bound),
            ("bound, nothing sent", Bound),
            ("pending, never sent", Pending),
            ("pending, other keys sent", Pending),
            (
                "just sent",
                JustSent {
                    sent_at_ms: now - 14_999,
                    lapses_at_ms: now + 1,
                }
            ),
            (
                "not taken at the window",
                NotTaken {
                    sent_at_ms: Some(now - 15_000)
                }
            ),
            (
                "not taken long after",
                NotTaken {
                    sent_at_ms: Some(now - 120_000)
                }
            ),
            ("not taken, no stamp", NotTaken { sent_at_ms: None }),
            (
                "a future stamp reads as age 0",
                JustSent {
                    sent_at_ms: now + 60_000,
                    lapses_at_ms: now + 75_000,
                }
            ),
        ]
    );
}

#[test]
fn a_record_from_an_older_build_loads_without_a_stamp_and_reads_as_not_taken() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime_for(temp.path(), "room-a");
    let saved = parsed_config("[room]\nstyle = 'rimz'\n").room_keymap();
    std::fs::write(
        runtime.tmux_keys_path(),
        serde_json::to_vec(&json!({
            "version": 1,
            "applied": {
                "fingerprint": "abcdef012345",
                "keymap_name": "tmux",
                "room_style": "rimz",
                "applied_at_ms": 123
            },
            "sent": {
                "fingerprint": saved.fingerprint(),
                "keymap_name": "rimz",
                "room_style": "rimz"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let record = applied_keys(&runtime, MuxName::Tmux).expect("an unstamped v1 record loads");
    assert_eq!(record.sent_at_ms, None);
    assert_eq!(
        record.state(&saved.fingerprint(), 1_000_000),
        RoomKeysState::NotTaken { sent_at_ms: None }
    );
}

#[test]
fn concurrent_apply_tmux_keys_leaves_a_valid_record() {
    let temp = tempfile::tempdir().unwrap();
    let runtime_a = runtime_for(temp.path(), "room-a");
    let runtime_b = runtime_for(temp.path(), "room-b");
    let map_a = parsed_config("[room]\nstyle = 'rimz'\n").room_keymap();
    let map_b = parsed_config("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n").room_keymap();
    let expected = [map_a.fingerprint(), map_b.fingerprint()];

    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for (runtime, keymap) in [
            (&runtime_a, &map_a),
            (&runtime_b, &map_b),
            (&runtime_a, &map_a),
            (&runtime_b, &map_b),
        ] {
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                for _ in 0..8 {
                    let _ = apply_tmux_keys(runtime, keymap, || Ok::<_, ()>(KeymapBind::default()));
                }
            });
        }
    });

    let record = applied_keys(&runtime_a, MuxName::Tmux)
        .expect("concurrent tmux binds leave a decodable record");
    assert!(
        expected.contains(&record.applied.fingerprint),
        "unexpected fingerprint: {record:?}"
    );
    assert_eq!(applied_keys(&runtime_b, MuxName::Tmux), Some(record));
}

#[test]
fn applied_keys_ignores_missing_unreadable_corrupt_and_unknown_version_and_keeps_v1_room_settings()
{
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime_for(temp.path(), "room-a");

    std::fs::write(
        runtime.lane_path("room-settings.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "session": { "mux.status_bar": "on" },
            "client": null
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        pending(&runtime, &MachineConfig::default(), MuxName::Zellij),
        PendingSettings::Tracked(_)
    ));

    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let path = match mux {
            MuxName::Tmux => runtime.tmux_keys_path(),
            MuxName::Zellij => runtime.lane_path("applied-keys.json"),
        };
        assert_eq!(applied_keys(&runtime, mux), None, "{mux}: missing");

        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(applied_keys(&runtime, mux), None, "{mux}: corrupt");

        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "version": 2,
                "applied": {
                    "fingerprint": "abcdef012345",
                    "keymap_name": "rimz",
                    "room_style": "rimz",
                    "applied_at_ms": 123
                }
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(applied_keys(&runtime, mux), None, "{mux}: future version");

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(applied_keys(&runtime, mux), None, "{mux}: unreadable dir");
        std::fs::remove_dir(&path).unwrap();
    }
}

#[test]
fn applied_keys_tmux_is_server_scoped_and_zellij_is_room_scoped() {
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let room_a1 = runtime_for(root_a.path(), "alpha");
    let room_a2 = runtime_for(root_a.path(), "beta");
    let room_b1 = runtime_for(root_b.path(), "alpha");

    assert_eq!(room_a1.tmux_keys_path(), room_a2.tmux_keys_path());
    assert_eq!(room_a1.tmux_keys_lock(), room_a2.tmux_keys_lock());
    assert_ne!(room_a1.tmux_keys_path(), room_b1.tmux_keys_path());
    assert_eq!(
        room_a1.tmux_keys_path().parent(),
        crate::mux::tmux::managed_server_socket_path_under(root_a.path())
            .parent()
            .and_then(|dir| dir.parent()),
    );

    let rimz_map = parsed_config("[room]\nstyle = 'rimz'\n").room_keymap();
    let native_map = parsed_config("").room_keymap();

    apply_tmux_keys(&room_a1, &rimz_map, || Ok::<_, ()>(KeymapBind::default())).unwrap();
    let seen_by_sibling =
        applied_keys(&room_a2, MuxName::Tmux).expect("sibling workspace shares tmux server record");
    assert_eq!(seen_by_sibling.applied.fingerprint, rimz_map.fingerprint());
    assert_eq!(applied_keys(&room_b1, MuxName::Tmux), None);
    assert_eq!(applied_keys(&room_a1, MuxName::Zellij), None);

    record_zellij_keys_sent(&room_a1, &rimz_map, "cfg-a1").unwrap();
    assert!(promote_zellij_keys(&room_a1, "cfg-a1", 600).unwrap());
    assert_eq!(
        applied_keys(&room_a1, MuxName::Zellij)
            .expect("room_a1 zellij record")
            .applied
            .fingerprint,
        rimz_map.fingerprint()
    );
    assert_eq!(applied_keys(&room_a2, MuxName::Zellij), None);

    record_zellij_keys_sent(&room_a2, &native_map, "cfg-a2").unwrap();
    assert!(promote_zellij_keys(&room_a2, "cfg-a2", 700).unwrap());
    assert_eq!(
        applied_keys(&room_a2, MuxName::Zellij)
            .expect("room_a2 zellij record")
            .applied
            .room_style,
        RoomStyle::Native
    );
    assert_eq!(
        applied_keys(&room_a1, MuxName::Zellij)
            .expect("room_a1 unaffected")
            .applied
            .fingerprint,
        rimz_map.fingerprint()
    );

    clear_zellij_keys(&room_a1).unwrap();
    assert_eq!(applied_keys(&room_a1, MuxName::Zellij), None);
    assert!(applied_keys(&room_a2, MuxName::Zellij).is_some());
}

#[test]
fn keys_record_path_matches_backend_record_location() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    assert_eq!(
        keys_record_path(&runtime, MuxName::Tmux),
        runtime.tmux_keys_path()
    );
    assert_eq!(
        keys_record_path(&runtime, MuxName::Zellij),
        runtime.lane_path("applied-keys.json")
    );
}
