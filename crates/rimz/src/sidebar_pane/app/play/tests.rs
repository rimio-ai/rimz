use super::*;

fn pilot() -> Scenario {
    Scenario::parse("pilot", include_str!("../../../../scenarios/pilot.scn")).unwrap()
}

fn text_at(column: &mut Column, scenario: &Scenario, millis: u64) -> String {
    column
        .run_until(scenario, Duration::from_millis(millis), |_| Ok(()))
        .unwrap();
    column.capture().unwrap().text(None)
}

fn before(text: &str, first: &str, second: &str) -> bool {
    text.find(first).unwrap() < text.find(second).unwrap()
}

#[test]
fn a_still_player_keeps_width_control_idle() {
    let scenario = Scenario::parse("still", "scenario still length 8s pets off").unwrap();
    let mut column = Column::build(&scenario, None, None, Surface::Text).unwrap();
    column
        .run_until(&scenario, Duration::from_secs(1), |_| Ok(()))
        .unwrap();

    let end = Duration::from_secs(6);
    while column.at < end {
        let delay = column.next - column.at;
        assert!(
            delay > Duration::from_millis(1),
            "idle player scheduled {delay:?} after {:?}",
            column.at
        );
        let next = column.next.min(column.next_tick).min(end);
        column.run_until(&scenario, next, |_| Ok(())).unwrap();
    }
}

#[test]
fn cost_beat_key_frame_waits_for_the_money_roll() {
    let scenario = Scenario::parse("money", "scenario money length 4s\nagent @a claude\n0s @a runs \"work\"\n0s @a set cost $1\n1s @a set cost $5").unwrap();
    let mut keys = Vec::new();
    Column::new(&scenario, None, None)
        .unwrap()
        .run_until(&scenario, Duration::from_secs(3), |frame| {
            if frame.key && frame.beat == 2 {
                keys.push(frame.text(None));
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert!(
        keys[0].contains("$5.00"),
        "settled cost is the key frame: {}",
        keys[0]
    );
}

#[test]
fn unread_ui_beat_is_painted_before_at_and_key_capture() {
    let scenario = Scenario::parse("unread", "scenario unread length 3s\nagent @a claude\nagent @b codex\n0s @a done\n0s @b done\n0s ui select @a\n0s ui key f\n0s ui key u\n1s ui key m").unwrap();
    let mut column = Column::new(&scenario, None, None).unwrap();
    let opening = text_at(&mut column, &scenario, 0);
    assert!(opening.contains("@a#root") && opening.contains("@b#root"));
    let mut keys = Vec::new();
    column
        .run_until(&scenario, Duration::from_secs(1), |frame| {
            if frame.key && frame.beat == 5 {
                keys.push(frame.text(None));
            }
            Ok(())
        })
        .unwrap();
    let at = column.capture().unwrap().text(None);
    assert_ne!(
        at, opening,
        "--at the UI beat must include its unread toggle"
    );
    assert!(
        !at.contains("@a#root") && at.contains("@b#root"),
        "the read card leaves the unread filter: {at}"
    );
    column
        .run_until(&scenario, Duration::from_millis(1_500), |frame| {
            if frame.key && frame.beat == 5 {
                keys.push(frame.text(None));
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert!(
        !keys[0].contains("@a#root") && keys[0].contains("@b#root"),
        "the settled key includes the unread toggle: {}",
        keys[0]
    );
}

#[test]
fn filmstrip_reexport_removes_only_previous_export_files() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "0000.txt",
        "0017.ansi",
        "0017.png",
        "10000.ansi",
        "index.jsonl",
        "notes.txt",
    ] {
        std::fs::write(dir.path().join(name), "old").unwrap();
    }
    Filmstrip::new(dir.path()).unwrap();
    for name in ["0000.txt", "0017.ansi", "0017.png", "10000.ansi"] {
        assert!(!dir.path().join(name).exists(), "stale export {name}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("index.jsonl")).unwrap(),
        ""
    );
    assert!(dir.path().join("notes.txt").exists());
}

#[test]
fn an_offscreen_ui_beat_is_recorded_even_when_the_body_does_not_change() {
    let scenario = Scenario::parse(
        "missing-ui",
        "scenario missing-ui length 3s pets off\nagent @a claude\nagent @b codex\n0s @b runs \"work\"\n1s ui key f\n1s ui key w\n2s ui select @a",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Filmstrip::new(dir.path()).unwrap();
    Column::new(&scenario, None, None)
        .unwrap()
        .run_until(&scenario, Duration::from_millis(2_999), |frame| {
            writer.push(frame)
        })
        .unwrap();
    let index = std::fs::read_to_string(dir.path().join("index.jsonl")).unwrap();
    assert!(index.lines().any(|line| {
        let frame: serde_json::Value = serde_json::from_str(line).unwrap();
        frame["label"]
            .as_str()
            .unwrap()
            .contains("@a not on screen")
    }));
}

#[test]
fn ui_beats_toggle_a_single_cards_delegation_through_mouse_geometry() {
    let scenario = Scenario::parse("one", "scenario one length 5s\nagent @a claude\n0s @a runs \"work\"\n0s @a spawns @child codex \"nested work\"\n1s ui expand @a\n2s ui collapse @a\n3s ui expand @a").unwrap();
    let mut column = Column::new(&scenario, None, None).unwrap();
    assert!(text_at(&mut column, &scenario, 1_100).contains("nested work"));
    let collapsed = text_at(&mut column, &scenario, 2_100);
    assert!(!collapsed.contains("nested work"), "{collapsed}");
    assert!(text_at(&mut column, &scenario, 3_100).contains("nested work"));
}

#[test]
fn pilot_holds_then_reorders_at_the_loop_freeze_deadline() {
    let scenario = pilot();
    let mut column = Column::new(&scenario, None, None).unwrap();
    let before_ask = text_at(&mut column, &scenario, 12_000);
    assert!(before(&before_ask, "@planner#root", "@coder#root"));
    let deadline = (column.state.inspect_view(|ui, _| {
        ui.freeze
            .as_ref()
            .expect("selection arms the product freeze")
            .deadline_ms(false)
    }) - scenario.at(Duration::ZERO).now.as_millisecond()) as u64;
    assert!(
        deadline > 12_500 && deadline <= 17_000,
        "deadline {deadline}"
    );
    let during = text_at(&mut column, &scenario, deadline - 1);
    assert!(before(&during, "@planner#root", "@coder#root"));
    let after = text_at(&mut column, &scenario, deadline + 100);
    assert!(before(&after, "@coder#root", "@planner#root"));
}

#[test]
fn pilot_renders_nested_children_countdown_expansion_and_root_unread() {
    let scenario = pilot();
    let mut column = Column::new(&scenario, None, None).unwrap();
    let children = text_at(&mut column, &scenario, 6_500);
    // Both the running reviewer and the finished current-round reviewer list unasked.
    assert!(
        children.contains("codex")
            && children.contains("renderer reviewed")
            && !children.contains("▸ +1 done"),
        "{children}"
    );
    let first = text_at(&mut column, &scenario, 11_000);
    let second = text_at(&mut column, &scenario, 12_000);
    assert!(first.contains("wakes in 1m"), "{first}");
    assert!(second.contains("wakes now"), "{second}");
    text_at(&mut column, &scenario, 17_600);
    let selected = column.state.inspect_view(|ui, view| {
        ui.visible_roster(&view.current)
            .row(ui.selected_index.unwrap())
            .unwrap()
            .as_agent()
            .unwrap()
            .clone()
    });
    assert_eq!(selected.handle.as_deref(), Some("coder"));
    text_at(&mut column, &scenario, 21_100);
    let coder = column
        .state
        .views
        .mirror()
        .worktree_groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .find(|row| {
            row.as_agent()
                .is_some_and(|card| card.handle.as_deref() == Some("coder"))
        })
        .unwrap();
    assert!(coder.unread, "root finish opens an unread episode");
}

#[test]
fn wraps_and_seeks_rebuild_instead_of_carrying_loop_state() {
    let scenario = pilot();
    let mut column = Column::new(&scenario, None, None).unwrap();
    let opening = text_at(&mut column, &scenario, 0);
    text_at(&mut column, &scenario, 21_100);
    column.seek(&scenario, Duration::ZERO).unwrap();
    assert_eq!(column.capture().unwrap().text(None), opening);
    let mut first = Vec::new();
    column
        .run_until(
            &scenario,
            scenario.length - Duration::from_millis(1),
            |frame| {
                first.push((frame.t_ms, frame.text(None)));
                Ok(())
            },
        )
        .unwrap();
    column.seek(&scenario, Duration::ZERO).unwrap();
    let mut second = Vec::new();
    column
        .run_until(
            &scenario,
            scenario.length - Duration::from_millis(1),
            |frame| {
                second.push((frame.t_ms, frame.text(None)));
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(first, second);
}

#[test]
fn pilot_filmstrip_is_a_reviewable_index_and_key_frames() {
    let scenario = pilot();
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Filmstrip::new(dir.path()).unwrap();
    Column::new(&scenario, None, None)
        .unwrap()
        .run_until(
            &scenario,
            scenario.length - Duration::from_millis(1),
            |frame| writer.push(frame),
        )
        .unwrap();
    let index = std::fs::read_to_string(dir.path().join("index.jsonl")).unwrap();
    assert!(index.lines().any(|line| {
        let frame: serde_json::Value = serde_json::from_str(line).unwrap();
        (17_000..17_500).contains(&frame["t_ms"].as_u64().unwrap()) && frame["key"] == true
    }));
    let mut review = index.clone();
    for row in index.lines() {
        let row: serde_json::Value = serde_json::from_str(row).unwrap();
        if row["key"] == true {
            review.push_str(&format!(
                "\n== {}ms: {} ==\n",
                row["t_ms"],
                row["label"].as_str().unwrap()
            ));
            review.push_str(
                &std::fs::read_to_string(dir.path().join(row["text"].as_str().unwrap())).unwrap(),
            );
        }
    }
    let review = review
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(review);
}

#[test]
fn motion_emits_each_paint_and_still_frames_keep_money_easing() {
    let scenario = Scenario::parse("money", "scenario money length 4s\nagent @a claude\n0s @a runs \"work\"\n0s @a set cost $1\n1s @a set cost $5").unwrap();
    let mut column = Column::new(&scenario, None, None).unwrap();
    let start = text_at(&mut column, &scenario, 1_000);
    let end = text_at(&mut column, &scenario, 2_500);
    assert_ne!(start, end);
    assert!(
        end.contains("$5.00"),
        "money easing settles while cosmetic motion is held: {end}"
    );
    let window = Duration::ZERO..Duration::from_secs(1);
    let export = |dir: &Path| {
        let mut writer = Filmstrip::new(dir).unwrap();
        Column::new(&scenario, None, Some(window.clone()))
            .unwrap()
            .run_until(&scenario, Duration::from_secs(3), |frame| {
                writer.push(frame)
            })
            .unwrap();
    };
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    export(first.path());
    export(second.path());

    let index = std::fs::read_to_string(first.path().join("index.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = index
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let in_window_count = rows
        .iter()
        .filter(|row| row["t_ms"].as_u64().unwrap() < 1_000)
        .count();
    assert!(
        in_window_count >= 10,
        "motion paints on the refresh grid: {in_window_count}"
    );
    let mut saw_non_key_in_window = false;
    let mut saw_key_outside_window = false;
    let mut saw_non_key_outside_window = false;
    for row in &rows {
        let t_ms = row["t_ms"].as_u64().unwrap();
        let key = row["key"].as_bool().unwrap();
        let in_window = t_ms < 1_000;
        if in_window || key {
            let ansi_name = row["ansi"].as_str().unwrap_or_else(|| {
                panic!("expected .ansi for row (t_ms={t_ms}, key={key}): {row}")
            });
            let ansi_path = first.path().join(ansi_name);
            assert!(
                ansi_path.is_file(),
                "missing ansi file {} for row {row}",
                ansi_path.display()
            );
            if in_window && !key {
                saw_non_key_in_window = true;
            }
            if !in_window && key {
                saw_key_outside_window = true;
            }
        } else {
            assert!(
                row["ansi"].is_null(),
                "non-key row outside motion window must have ansi: null: {row}"
            );
            saw_non_key_outside_window = true;
        }
    }
    assert!(saw_non_key_in_window, "no non-key motion row: {rows:?}");
    assert!(
        saw_key_outside_window,
        "no key row outside motion window: {rows:?}"
    );
    assert!(
        saw_non_key_outside_window,
        "no non-key row outside motion window: {rows:?}"
    );

    let snapshot_dir = |dir: &Path| -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    };
    assert_eq!(
        snapshot_dir(first.path()),
        snapshot_dir(second.path()),
        "two exports of the same motion window must write identical bytes"
    );
}

#[test]
fn ui_select_targets_the_named_card_past_cards_with_child_entries() {
    let scenario = Scenario::parse(
        "select-children",
        "scenario select-children width 54 height 90 length 5s pets off\n\
         preset economy\n\
         1s ui select @pi\n\
         2s ui select @opencode\n\
         3s ui select @claude-3\n\
         3s ui key down\n\
         4s ui select @claude-3",
    )
    .unwrap();
    let mut column = Column::new(&scenario, None, None).unwrap();
    let selected = |column: &Column| {
        column.state.inspect_view(|ui, view| {
            let handle = ui
                .selected_index
                .and_then(|index| ui.visible_roster(&view.current).row(index))
                .and_then(|row| row.as_agent())
                .and_then(|card| card.handle.clone());
            (handle, ui.entry_cursor.is_some())
        })
    };

    let mut observed = Vec::new();
    for (at_ms, expected_handle) in [(1_100, "pi"), (2_100, "opencode"), (4_100, "claude-3")] {
        text_at(&mut column, &scenario, at_ms);
        observed.push((expected_handle, selected(&column)));
    }
    assert_eq!(
        observed,
        vec![
            ("pi", (Some("pi".to_owned()), false)),
            ("opencode", (Some("opencode".to_owned()), false)),
            ("claude-3", (Some("claude-3".to_owned()), false)),
        ]
    );
}
