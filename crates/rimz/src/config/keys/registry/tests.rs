use std::collections::BTreeSet;

use super::*;
use crate::config::MachineConfig;
use crate::config::keys::{KeyAction, RIMZ_COMMANDS, TYPED_ACTIONS};

fn machine(toml_text: &str) -> MachineConfig {
    toml::from_str(toml_text).unwrap()
}

fn chord(raw: &str) -> KeyChord {
    KeyChord::parse(raw).unwrap_or_else(|| panic!("invalid chord {raw:?}"))
}

#[test]
fn registry_covers_every_room_and_sidebar_action_exactly_once() {
    let expected_room: BTreeSet<&str> = TYPED_ACTIONS
        .iter()
        .map(|(id, _)| *id)
        .chain(RIMZ_COMMANDS.iter().map(|(id, _)| *id))
        .collect();
    assert_eq!(
        expected_room.len(),
        TYPED_ACTIONS.len() + RIMZ_COMMANDS.len()
    );

    let mut seen_room = BTreeSet::new();
    let mut prev_order = 0;
    for entry in actions() {
        assert!(
            seen_room.insert(entry.id),
            "duplicate room action id {}",
            entry.id
        );
        assert!(!entry.label.is_empty(), "empty label for {}", entry.id);
        assert!(
            entry.order > prev_order,
            "order must increase at {}",
            entry.id
        );
        prev_order = entry.order;
        assert_eq!(action_info(entry.id), Some(entry));
    }
    assert_eq!(seen_room, expected_room);
    assert_eq!(action_info("does.not.exist"), None);

    let card_slots: Vec<&str> = actions()
        .iter()
        .filter(|entry| entry.family == Some(ActionFamily::CardSlot))
        .map(|entry| entry.id)
        .collect();
    assert_eq!(
        card_slots,
        (1..=9)
            .map(|n| format!("card.slot.{n}"))
            .collect::<Vec<_>>()
    );
    let terminal_tabs: Vec<&str> = actions()
        .iter()
        .filter(|entry| entry.family == Some(ActionFamily::TerminalTab))
        .map(|entry| entry.id)
        .collect();
    assert_eq!(
        terminal_tabs,
        (1..=9)
            .map(|n| format!("tab.terminal.{n}"))
            .collect::<Vec<_>>()
    );

    let expected_sidebar: BTreeSet<&str> = sidebar::action_table()
        .iter()
        .map(|(id, _, _)| *id)
        .collect();
    let mut seen_sidebar = BTreeSet::new();
    let mut prev_sidebar_order = 0;
    for entry in SIDEBAR_ACTIONS {
        assert!(
            seen_sidebar.insert(entry.id),
            "duplicate sidebar action id {}",
            entry.id
        );
        assert!(
            entry.order > prev_sidebar_order,
            "sidebar order must increase at {}",
            entry.id
        );
        prev_sidebar_order = entry.order;
    }
    assert_eq!(seen_sidebar, expected_sidebar);

    let default_sidebar = SidebarKeymap::default();
    let entries = sidebar_bindings(&default_sidebar);
    assert_eq!(entries.len(), default_sidebar.bindings().len());
    assert!(
        entries
            .windows(2)
            .all(|pair| pair[0].order <= pair[1].order)
    );
    for entry in &entries {
        assert_eq!(entry.origin, BindingOrigin::SidebarDefault);
        let (_, action, _) = sidebar::action_table()
            .iter()
            .find(|(id, _, _)| *id == entry.id)
            .unwrap();
        assert_eq!(entry.label, SidebarAction::label(*action));
    }
    let commands_entry = entries
        .iter()
        .find(|entry| entry.id == "palette.commands")
        .unwrap();
    assert_eq!(commands_entry.palette, Some(KeyPaletteMode::Commands));
    assert_eq!(display_sidebar_sequence(&commands_entry.sequence), ":");

    let top_entry = entries.iter().find(|entry| entry.id == "move.top").unwrap();
    assert_eq!(display_sidebar_sequence(&top_entry.sequence), "g g");

    let rebound = SidebarKeymap::rebound(&[("x", "move.down"), ("j", "none")]);
    let rebound_entries = sidebar_bindings(&rebound);
    let move_downs: Vec<_> = rebound_entries
        .iter()
        .filter(|entry| entry.id == "move.down")
        .collect();
    assert_eq!(move_downs.len(), 2);
    assert!(move_downs.iter().any(|entry| {
        display_sidebar_sequence(&entry.sequence) == "Down"
            && entry.origin == BindingOrigin::SidebarDefault
    }));
    assert!(move_downs.iter().any(|entry| {
        display_sidebar_sequence(&entry.sequence) == "x"
            && entry.origin == BindingOrigin::UserSidebar
    }));
}

#[test]
fn mode_entry_path_finds_shortest_paths_multi_step_and_unreachable_modes() {
    let native = machine("").room_keymap();
    assert_eq!(mode_entry_path(&native, KeyMode::Normal), Some(vec![]));
    for mode in [
        KeyMode::Prefix,
        KeyMode::Resize,
        KeyMode::Move,
        KeyMode::Pane,
        KeyMode::Tab,
    ] {
        assert_eq!(mode_entry_path(&native, mode), None, "native {mode}");
    }

    for (keymap_name, prefix_key) in [("rimz", "Alt+p"), ("tmux", "Ctrl+b"), ("vim", "Alt+w")] {
        let km = machine(&format!(
            "[room]\nstyle = 'rimz'\n[keys]\nkeymap = '{keymap_name}'\n"
        ))
        .room_keymap();
        assert_eq!(mode_entry_path(&km, KeyMode::Normal), Some(vec![]));
        assert_eq!(
            mode_entry_path(&km, KeyMode::Prefix),
            Some(vec![chord(prefix_key)]),
            "{keymap_name} prefix"
        );
        assert_eq!(
            mode_entry_path(&km, KeyMode::Resize),
            Some(vec![chord(prefix_key), chord("r")]),
            "{keymap_name} resize"
        );
        for unreachable in [KeyMode::Move, KeyMode::Pane, KeyMode::Tab] {
            assert_eq!(
                mode_entry_path(&km, unreachable),
                None,
                "{keymap_name} {unreachable}"
            );
        }
    }

    let zellij = machine("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'zellij'\n").room_keymap();
    assert_eq!(mode_entry_path(&zellij, KeyMode::Normal), Some(vec![]));
    assert_eq!(
        mode_entry_path(&zellij, KeyMode::Prefix),
        Some(vec![chord("Ctrl+g")])
    );
    assert_eq!(
        mode_entry_path(&zellij, KeyMode::Pane),
        Some(vec![chord("Ctrl+g"), chord("p")])
    );
    assert_eq!(
        mode_entry_path(&zellij, KeyMode::Tab),
        Some(vec![chord("Ctrl+g"), chord("t")])
    );
    assert_eq!(
        mode_entry_path(&zellij, KeyMode::Resize),
        Some(vec![chord("Ctrl+g"), chord("r")])
    );
    assert_eq!(
        mode_entry_path(&zellij, KeyMode::Move),
        Some(vec![chord("Ctrl+g"), chord("m")])
    );

    let custom_prefix_and_cycle = machine(
        "[room]\nstyle = 'rimz'\n[keys]\nprefix = 'Ctrl+a'\n\
         [keys.bind.normal]\n'Alt+m' = 'mode.move'\n\
         [keys.bind.resize]\np = 'mode.prefix'\n",
    )
    .room_keymap();
    assert_eq!(
        mode_entry_path(&custom_prefix_and_cycle, KeyMode::Prefix),
        Some(vec![chord("Ctrl+a")])
    );
    assert_eq!(
        mode_entry_path(&custom_prefix_and_cycle, KeyMode::Resize),
        Some(vec![chord("Ctrl+a"), chord("r")])
    );
    assert_eq!(
        mode_entry_path(&custom_prefix_and_cycle, KeyMode::Move),
        Some(vec![chord("Alt+m")])
    );
    assert_eq!(
        mode_entry_path(&custom_prefix_and_cycle, KeyMode::Pane),
        None
    );
}

#[test]
fn bindings_by_action_inverts_every_bundled_keymap_and_native_style() {
    for keymap_name in ["rimz", "tmux", "zellij", "vim"] {
        let km = machine(&format!(
            "[room]\nstyle = 'rimz'\n[keys]\nkeymap = '{keymap_name}'\n"
        ))
        .room_keymap();
        let by_action = bindings_by_action(&km);

        let expected_count: usize = km.modes.values().map(BTreeMap::len).sum();
        let actual_count: usize = by_action.values().map(Vec::len).sum();
        assert_eq!(actual_count, expected_count, "{keymap_name} total count");

        for (&mode, bindings) in &km.modes {
            let entry = mode_entry_path(&km, mode);
            for (&key, action) in bindings {
                let id = action.to_string();
                let list = by_action
                    .get(&id)
                    .unwrap_or_else(|| panic!("{keymap_name}: missing {id}"));
                let expected_path = entry.as_ref().map(|prefix| {
                    let mut full = prefix.clone();
                    full.push(key);
                    full
                });
                let expected_runs = action_info(&id).unwrap().runs.clone();
                assert!(
                    list.iter().any(|binding| {
                        binding.mode == mode
                            && binding.chord == key
                            && binding.chord_path == expected_path
                            && binding.origin
                                == BindingOrigin::Bundled {
                                    keymap: keymap_name,
                                }
                            && binding.runs == expected_runs
                    }),
                    "{keymap_name}: missing ({mode}, {key}) for {id} in {list:?}"
                );
            }
        }

        for (id, list) in &by_action {
            let order_keys: Vec<_> = list
                .iter()
                .map(|binding| {
                    let mode_pos = MODE_ORDER
                        .iter()
                        .position(|candidate| *candidate == binding.mode)
                        .unwrap();
                    (mode_pos, binding.chord)
                })
                .collect();
            let mut sorted = order_keys.clone();
            sorted.sort();
            assert_eq!(
                order_keys, sorted,
                "{keymap_name} {id} bindings must follow MODE_ORDER then chord"
            );
        }
    }

    let rimz_map = bindings_by_action(&machine("[room]\nstyle = 'rimz'\n").room_keymap());
    let resize_left = &rimz_map["pane.resize.left"];
    assert_eq!(resize_left.len(), 1);
    assert_eq!(
        display_chord_path(resize_left[0].chord_path.as_deref().unwrap()),
        "Alt+p r h"
    );
    let swap_left = &rimz_map["pane.swap.left"];
    assert_eq!(swap_left.len(), 2);
    assert_eq!(swap_left[0].mode, KeyMode::Prefix);
    assert_eq!(
        display_chord_path(swap_left[0].chord_path.as_deref().unwrap()),
        "Alt+p H"
    );
    assert_eq!(swap_left[1].mode, KeyMode::Move);
    assert_eq!(swap_left[1].chord, chord("h"));
    assert_eq!(swap_left[1].chord_path, None);

    let tmux_map = bindings_by_action(
        &machine("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n").room_keymap(),
    );
    let tmux_next = &tmux_map["card.next"];
    assert_eq!(tmux_next.len(), 2);
    assert_eq!(tmux_next[0].mode, KeyMode::Normal);
    assert_eq!(
        display_chord_path(tmux_next[0].chord_path.as_deref().unwrap()),
        "Alt+j"
    );
    assert_eq!(tmux_next[1].mode, KeyMode::Prefix);
    assert_eq!(
        display_chord_path(tmux_next[1].chord_path.as_deref().unwrap()),
        "Ctrl+b j"
    );

    let zellij_map = bindings_by_action(
        &machine("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'zellij'\n").room_keymap(),
    );
    assert_eq!(
        display_chord_path(zellij_map["card.slot.1"][0].chord_path.as_deref().unwrap()),
        "Ctrl+g t 1"
    );
    assert_eq!(
        display_chord_path(
            zellij_map["pane.swap.left"][0]
                .chord_path
                .as_deref()
                .unwrap()
        ),
        "Ctrl+g m h"
    );

    let native_map =
        bindings_by_action(&machine("[keys.bind.normal]\n'Alt+x' = 'card.close'\n").room_keymap());
    assert_eq!(native_map.len(), 2);
    assert_eq!(native_map["sidebar.focus"].len(), 1);
    assert_eq!(native_map["sidebar.focus"][0].origin, BindingOrigin::Native);
    assert_eq!(
        native_map["sidebar.focus"][0].chord_path,
        Some(vec![chord("Alt+p")])
    );
    assert_eq!(native_map["pane.zoom"].len(), 1);
    assert_eq!(native_map["pane.zoom"][0].origin, BindingOrigin::Native);
    assert_eq!(
        native_map["pane.zoom"][0].chord_path,
        Some(vec![chord("Alt+g")])
    );
}

#[test]
fn bindings_by_action_tracks_user_origin_moved_prefix_and_custom_runs() {
    let km = machine(
        "[room]\nstyle = 'rimz'\n\
         [keys]\nprefix = 'Ctrl+a'\n\
         [keys.bind.normal]\n\
         'Alt+s' = 'pane.split.down'\n\
         'Alt+y' = { run = 'rimz worktree list' }\n\
         'Alt+t' = 'none'\n\
         [keys.bind.prefix]\n\
         'Ctrl+a' = 'card.close'\n",
    )
    .room_keymap();
    let by_action = bindings_by_action(&km);

    let split_down = &by_action["pane.split.down"];
    assert_eq!(split_down.len(), 2);
    assert_eq!(split_down[0].mode, KeyMode::Normal);
    assert_eq!(split_down[0].chord, chord("Alt+s"));
    assert_eq!(split_down[0].origin, BindingOrigin::User(KeyMode::Normal));
    assert_eq!(split_down[1].mode, KeyMode::Prefix);
    assert_eq!(split_down[1].chord, chord("s"));
    assert_eq!(
        split_down[1].origin,
        BindingOrigin::Bundled { keymap: "rimz" }
    );

    let mode_prefix = &by_action["mode.prefix"];
    assert_eq!(mode_prefix.len(), 1);
    assert_eq!(mode_prefix[0].chord, chord("Ctrl+a"));
    assert_eq!(
        mode_prefix[0].origin,
        BindingOrigin::Bundled { keymap: "rimz" }
    );

    let palette_commands = &by_action["palette.commands"];
    assert!(palette_commands.iter().any(|binding| {
        binding.mode == KeyMode::Prefix
            && binding.chord == chord("Ctrl+a")
            && binding.origin == BindingOrigin::Bundled { keymap: "rimz" }
    }));

    assert!(!by_action.contains_key("tab.new"));

    let custom_key = KeyAction::Run {
        args: vec!["worktree".into(), "list".into()],
    }
    .to_string();
    assert_eq!(custom_key, "rimz worktree list");
    let custom = &by_action[&custom_key];
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].mode, KeyMode::Normal);
    assert_eq!(custom[0].chord, chord("Alt+y"));
    assert_eq!(custom[0].chord_path, Some(vec![chord("Alt+y")]));
    assert_eq!(custom[0].origin, BindingOrigin::User(KeyMode::Normal));
    assert_eq!(
        custom[0].runs,
        ActionRuns::Custom(vec!["worktree".into(), "list".into()])
    );

    assert_eq!(
        BindingOrigin::Bundled { keymap: "rimz" }.to_string(),
        "the rimz keymap"
    );
    assert_eq!(BindingOrigin::Native.to_string(), "room style native");
    assert_eq!(
        BindingOrigin::User(KeyMode::Normal).to_string(),
        "your [keys.bind.normal]"
    );
    assert_eq!(BindingOrigin::SidebarDefault.to_string(), "rimz defaults");
    assert_eq!(
        BindingOrigin::UserSidebar.to_string(),
        "your [keys.sidebar]"
    );
}

#[test]
fn bindings_for_argv_matches_named_and_custom_bindings_without_room_flags() {
    let km = machine(
        "[room]\nstyle = 'rimz'\n\
         [keys]\nkeymap = 'tmux'\n\
         [keys.bind.normal]\n\
         'Alt+y' = { run = 'rimz worktree list' }\n\
         'Alt+r' = { run = 'rimz --root /other/repo worktree list' }\n\
         'Alt+z' = { run = 'rimz pane zoom --session-name B' }\n\
         'Alt+u' = { run = 'rimz --mux tmux sidebar walk next --session-name demo --from-pane tmux:%1' }\n\
         'Alt+m' = { run = 'rimz message @coder -- --session-name literal' }\n",
    )
    .room_keymap();

    let next_bindings = bindings_for_argv(&km, &["sidebar", "walk", "next"]);
    let worktree = bindings_for_argv(&km, &["worktree", "list"]);
    let zoom = bindings_for_argv(&km, &["pane", "zoom"]);
    let matched_chords = |bindings: &[KeyBinding]| -> Vec<(KeyMode, KeyChord)> {
        bindings.iter().map(|b| (b.mode, b.chord)).collect()
    };
    assert_eq!(
        vec![
            ("sidebar walk next", matched_chords(&next_bindings)),
            ("worktree list", matched_chords(&worktree)),
            ("pane zoom", matched_chords(&zoom)),
        ],
        vec![
            (
                "sidebar walk next",
                vec![
                    (KeyMode::Normal, chord("Alt+j")),
                    (KeyMode::Prefix, chord("j")),
                ],
            ),
            ("worktree list", vec![(KeyMode::Normal, chord("Alt+y"))]),
            ("pane zoom", vec![(KeyMode::Prefix, chord("z"))]),
        ]
    );

    assert_eq!(
        next_bindings[0].runs,
        ActionRuns::Rimz(&["sidebar", "walk", "next"])
    );
    assert_eq!(
        next_bindings[1].chord_path,
        Some(vec![chord("Ctrl+b"), chord("j")])
    );

    assert_eq!(
        bindings_for_argv(
            &km,
            &[
                "--mux",
                "tmux",
                "--root",
                "/tmp/project",
                "sidebar",
                "walk",
                "next",
                "--session-name=demo",
                "--from-pane",
                "tmux:%2",
                "--client",
                "/dev/pts/1",
            ]
        ),
        next_bindings
    );

    assert_eq!(
        worktree[0].runs,
        ActionRuns::Custom(vec!["worktree".into(), "list".into()])
    );
    assert_eq!(zoom[0].chord_path, Some(vec![chord("Ctrl+b"), chord("z")]));

    let close = bindings_for_argv(&km, &["sidebar", "close"]);
    assert_eq!(close.len(), 1);
    assert_eq!(close[0].mode, KeyMode::Prefix);
    assert_eq!(close[0].chord, chord("x"));

    let rimz_km = machine("[room]\nstyle = 'rimz'\n").room_keymap();
    let tab_close = bindings_for_argv(&rimz_km, &["sidebar", "close", "--tab"]);
    assert_eq!(tab_close.len(), 1);
    assert_eq!(tab_close[0].mode, KeyMode::Normal);
    assert_eq!(tab_close[0].chord, chord("Alt+X"));

    assert!(bindings_for_argv(&rimz_km, &["sidebar", "split", "down"]).is_empty());

    let keys_help = bindings_for_argv(&km, &["keys"]);
    assert_eq!(keys_help.len(), 1);
    assert_eq!(keys_help[0].mode, KeyMode::Prefix);
    assert_eq!(keys_help[0].chord, chord("?"));
    assert_eq!(keys_help[0].runs, ActionRuns::KeysHelp);
    assert_eq!(
        keys_help[0].chord_path,
        Some(vec![chord("Ctrl+b"), chord("?")])
    );
    assert_eq!(
        bindings_for_argv(&km, &["--mux", "tmux", "keys"]),
        keys_help
    );
    assert!(bindings_for_argv(&km, &["keys", "--wait"]).is_empty());

    let literal = bindings_for_argv(
        &km,
        &["message", "@coder", "--", "--session-name", "literal"],
    );
    assert_eq!(literal.len(), 1);
    assert_eq!(literal[0].chord, chord("Alt+m"));
    assert!(bindings_for_argv(&km, &["message", "@coder", "--"]).is_empty());

    assert!(bindings_for_argv(&km, &[]).is_empty());
    assert!(bindings_for_argv(&km, &["does", "not", "exist"]).is_empty());
}

#[test]
fn display_chord_family_collapses_contiguous_digit_ranges_and_rejects_others() {
    let alt_digits: Vec<Vec<KeyChord>> = ('1'..='9').map(|d| vec![KeyChord::Alt(d)]).collect();
    let alt_refs: Vec<&[KeyChord]> = alt_digits.iter().map(Vec::as_slice).collect();
    assert_eq!(display_chord_family(&alt_refs), Some("Alt+1…9".to_owned()));

    let prefix_digits: Vec<Vec<KeyChord>> = ('1'..='9')
        .map(|d| vec![chord("Ctrl+b"), KeyChord::Character(d)])
        .collect();
    let prefix_refs: Vec<&[KeyChord]> = prefix_digits.iter().map(Vec::as_slice).collect();
    assert_eq!(
        display_chord_family(&prefix_refs),
        Some("Ctrl+b 1…9".to_owned())
    );

    let zellij_tab_digits: Vec<Vec<KeyChord>> = ('1'..='9')
        .map(|d| vec![chord("Ctrl+g"), chord("t"), KeyChord::Character(d)])
        .collect();
    let zellij_refs: Vec<&[KeyChord]> = zellij_tab_digits.iter().map(Vec::as_slice).collect();
    assert_eq!(
        display_chord_family(&zellij_refs),
        Some("Ctrl+g t 1…9".to_owned())
    );

    let bare_digits: Vec<Vec<KeyChord>> =
        ('1'..='9').map(|d| vec![KeyChord::Character(d)]).collect();
    let bare_refs: Vec<&[KeyChord]> = bare_digits.iter().map(Vec::as_slice).collect();
    assert_eq!(display_chord_family(&bare_refs), Some("1…9".to_owned()));

    let ctrl_pair: [&[KeyChord]; 2] = [&[KeyChord::Ctrl('1')], &[KeyChord::Ctrl('2')]];
    assert_eq!(
        display_chord_family(&ctrl_pair),
        Some("Ctrl+1…2".to_owned())
    );

    let unsorted: [&[KeyChord]; 3] = [
        &[KeyChord::Alt('3')],
        &[KeyChord::Alt('1')],
        &[KeyChord::Alt('2')],
    ];
    let swapped_nine: Vec<Vec<KeyChord>> = ['2', '1', '3', '4', '5', '6', '7', '8', '9']
        .into_iter()
        .map(|d| vec![KeyChord::Alt(d)])
        .collect();
    let swapped_nine_refs: Vec<&[KeyChord]> = swapped_nine.iter().map(Vec::as_slice).collect();
    let swapped_three: [&[KeyChord]; 3] = [
        &[KeyChord::Alt('1')],
        &[KeyChord::Alt('3')],
        &[KeyChord::Alt('2')],
    ];
    let shifted_zero: Vec<Vec<KeyChord>> = ('0'..='8').map(|d| vec![KeyChord::Alt(d)]).collect();
    let shifted_zero_refs: Vec<&[KeyChord]> = shifted_zero.iter().map(Vec::as_slice).collect();
    let shifted_two: Vec<Vec<KeyChord>> = ('2'..='9').map(|d| vec![KeyChord::Alt(d)]).collect();
    let shifted_two_refs: Vec<&[KeyChord]> = shifted_two.iter().map(Vec::as_slice).collect();
    assert_eq!(
        vec![
            ("unsorted", display_chord_family(&unsorted)),
            ("swapped_nine", display_chord_family(&swapped_nine_refs)),
            ("swapped_three", display_chord_family(&swapped_three)),
            ("shifted_zero", display_chord_family(&shifted_zero_refs)),
            ("shifted_two", display_chord_family(&shifted_two_refs)),
        ],
        vec![
            ("unsorted", None),
            ("swapped_nine", None),
            ("swapped_three", None),
            ("shifted_zero", None),
            ("shifted_two", None),
        ]
    );

    assert_eq!(display_chord_family(&[]), None);
    assert_eq!(display_chord_family(&[&[KeyChord::Alt('1')]]), None);
    assert_eq!(
        display_chord_family(&[&[KeyChord::Alt('1')], &[KeyChord::Alt('1')]]),
        None
    );
    assert_eq!(
        display_chord_family(&[&[KeyChord::Alt('1')], &[KeyChord::Alt('3')]]),
        None
    );
    assert_eq!(
        display_chord_family(&[&[KeyChord::Alt('1')], &[KeyChord::Ctrl('2')]]),
        None
    );
    assert_eq!(
        display_chord_family(&[
            &[chord("Alt+p"), KeyChord::Character('1')],
            &[chord("Ctrl+b"), KeyChord::Character('2')],
        ]),
        None
    );
    assert_eq!(
        display_chord_family(&[
            &[KeyChord::Alt('1')],
            &[chord("Alt+p"), KeyChord::Character('2')],
        ]),
        None
    );
    assert_eq!(
        display_chord_family(&[&[KeyChord::Alt('a')], &[KeyChord::Alt('b')]]),
        None
    );
    assert_eq!(
        display_chord_family(&[&[KeyChord::Alt('/')], &[KeyChord::Alt('2')]]),
        None
    );
    assert_eq!(
        display_chord_family(&[&[KeyChord::Character('!')], &[KeyChord::Character('2')]]),
        None
    );
    assert_eq!(display_chord_family(&[&[], &[]]), None);
}

#[test]
fn bindings_for_argv_skips_bindings_in_unreachable_modes() {
    let km = machine(
        "[room]\nstyle = 'rimz'\n\
         [keys.bind.prefix]\n\
         p = 'mode.pane'\n\
         [keys.bind.move]\n\
         w = { run = 'rimz worktree list' }\n\
         n = 'card.next'\n\
         [keys.bind.pane]\n\
         w = { run = 'rimz worktree list' }\n",
    )
    .room_keymap();

    assert_eq!(mode_entry_path(&km, KeyMode::Move), None);
    assert_eq!(
        mode_entry_path(&km, KeyMode::Pane),
        Some(vec![chord("Alt+p"), chord("p")])
    );

    let worktree = bindings_for_argv(&km, &["worktree", "list"]);
    let next = bindings_for_argv(&km, &["sidebar", "walk", "next"]);
    let matched = |list: &[KeyBinding]| -> Vec<(KeyMode, KeyChord, Option<Vec<KeyChord>>)> {
        list.iter()
            .map(|b| (b.mode, b.chord, b.chord_path.clone()))
            .collect()
    };
    assert_eq!(
        vec![
            ("worktree list", matched(&worktree)),
            ("sidebar walk next", matched(&next)),
        ],
        vec![
            (
                "worktree list",
                vec![(
                    KeyMode::Pane,
                    chord("w"),
                    Some(vec![chord("Alt+p"), chord("p"), chord("w")]),
                )],
            ),
            (
                "sidebar walk next",
                vec![(KeyMode::Normal, chord("Alt+j"), Some(vec![chord("Alt+j")]))],
            ),
        ]
    );

    let by_action = bindings_by_action(&km);
    assert!(
        by_action["rimz worktree list"]
            .iter()
            .any(|b| b.mode == KeyMode::Move && b.chord == chord("w") && b.chord_path.is_none())
    );
    assert!(
        by_action["card.next"]
            .iter()
            .any(|b| b.mode == KeyMode::Move && b.chord == chord("n") && b.chord_path.is_none())
    );
}

#[test]
fn sidebar_bindings_track_user_origin_and_palette_modes() {
    let default_entries = sidebar_bindings(&SidebarKeymap::default());
    let palette_mode = |id: &str| {
        default_entries
            .iter()
            .find(|entry| entry.id == id)
            .unwrap()
            .palette
    };

    let explicit_default = machine("[keys.sidebar]\nj = 'move.down'\n").sidebar_keymap();
    let explicit_entries = sidebar_bindings(&explicit_default);
    let origin_of = |entries: &[SidebarEntry], seq: &str| {
        entries
            .iter()
            .find(|entry| display_sidebar_sequence(&entry.sequence) == seq)
            .unwrap()
            .origin
    };

    assert_eq!(
        (
            palette_mode("palette.commands"),
            palette_mode("palette.new_agent"),
            palette_mode("palette.new_agent_worktree"),
            palette_mode("palette.repeat"),
            origin_of(&explicit_entries, "j"),
            origin_of(&explicit_entries, "Down"),
        ),
        (
            Some(KeyPaletteMode::Commands),
            Some(KeyPaletteMode::NewAgent),
            Some(KeyPaletteMode::NewAgent),
            None,
            BindingOrigin::UserSidebar,
            BindingOrigin::SidebarDefault,
        )
    );

    let conflicted =
        machine("[keys.sidebar]\ng = 'move.top'\nj = 'move.down'\nk = 'none'\n").sidebar_keymap();
    let conflicted_entries = sidebar_bindings(&conflicted);
    assert_eq!(
        origin_of(&conflicted_entries, "g g"),
        BindingOrigin::SidebarDefault
    );
    assert_eq!(
        origin_of(&conflicted_entries, "j"),
        BindingOrigin::UserSidebar
    );
    assert!(
        !conflicted_entries
            .iter()
            .any(|entry| display_sidebar_sequence(&entry.sequence) == "k")
    );
}
