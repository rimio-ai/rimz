use super::*;
use crate::config::MachineConfig;
use serde_json::{Value, json};

#[test]
fn every_named_action_compiles() {
    for name in KeyActionName::vocabulary() {
        let action = KeyAction::Named(KeyActionName::parse(name).expect(name));
        assert_eq!(action.to_string(), name);
        let prefix = Some(KeyChord::Ctrl('b'));
        let compiled = step(
            &action,
            prefix,
            "room",
            Path::new("/project"),
            &mut Vec::new(),
        );
        assert!(compiled.is_object(), "{name}: {compiled}");
    }
}

fn wire(config: &str) -> Value {
    let config: MachineConfig = toml::from_str(config).unwrap();
    let encoded = encode(&config.room_keymap(), "room", Path::new("/project,=%2C"));
    assert!(!encoded.contains(','));
    serde_json::from_str(&encoded.replace("%2C", ",").replace("%25", "%")).unwrap()
}

#[test]
fn native_wire_keeps_stock_modes_and_pins_complete_commands() {
    let wire = wire("");
    assert_eq!(wire["report_modes"], false);
    assert_eq!(
        wire["commands"],
        json!([
            [
                "--mux",
                "zellij",
                "--root",
                "/project,=%2C",
                "pane",
                "zoom",
                "--session-name",
                "room"
            ],
            [
                "--mux",
                "zellij",
                "--root",
                "/project,=%2C",
                "sidebar",
                "focus",
                "--toggle",
                "--session-name",
                "room"
            ]
        ])
    );
    assert_eq!(wire["modes"].as_array().unwrap().len(), 2);
    for (index, mode) in ["locked", "normal"].into_iter().enumerate() {
        assert_eq!(wire["modes"][index]["mode"], mode);
        assert_eq!(wire["modes"][index]["clear"], false);
        assert_eq!(
            wire["modes"][index]["binds"],
            json!([
                {"key":"Alt g", "steps":[{"run":0}]},
                {"key":"Alt p", "steps":[{"run":1}]}
            ])
        );
    }
}

fn steps(wire: &Value, mode: &str, key: &str) -> Value {
    let bind = wire["modes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["mode"] == mode)
        .flat_map(|entry| entry["binds"].as_array().unwrap())
        .find(|bind| bind["key"] == key);
    assert!(bind.is_some(), "{mode} {key} must be bound");
    bind.unwrap()["steps"].clone()
}

#[test]
fn sticky_modes_stay_only_after_a_motion_and_prefix_stays_one_shot() {
    let wire = wire(
        "[room]\nstyle='rimz'\n[keys.bind.pane]\nh='pane.focus.left'\nz='pane.zoom'\n\
         [keys.bind.tab]\nn='tab.next'\nc='tab.new'\n[keys.bind.resize]\nz='pane.zoom'\n\
         [keys.bind.move]\nz='pane.zoom'\n[keys.bind.prefix]\np='mode.pane'\n",
    );
    assert_eq!(
        steps(&wire, "pane", "h"),
        json!([{"action":["MoveFocus","Left"]}])
    );
    assert_eq!(
        steps(&wire, "tab", "n"),
        json!([{"action":["GoToNextTab"]}])
    );
    assert_eq!(
        steps(&wire, "move", "h"),
        json!([{"guard":{"action":["MovePane","Left"]}}])
    );
    assert_eq!(
        steps(&wire, "tab", "c"),
        json!([{"action":["NewTab"]},{"mode":"locked"}])
    );
    for mode in ["pane", "resize", "move"] {
        let steps = steps(&wire, mode, "z");
        assert_eq!(
            steps[1],
            json!({"mode":"locked"}),
            "{mode} z must return to normal"
        );
    }
    assert_eq!(steps(&wire, "tmux", "p"), json!([{"mode":"pane"}]));
    assert_eq!(
        steps(&wire, "tmux", "h"),
        json!([{"action":["MoveFocus","Left"]},{"mode":"locked"}])
    );
}

#[test]
fn split_close_and_swap_compile_to_guarded_steps_naming_the_sidebar() {
    let wire = wire(
        "[room]\nstyle='rimz'\n[keys.bind.pane]\nx='pane.close'\nd='pane.split.down'\n\
         r='pane.split.right'\n[keys.bind.move]\nl='pane.swap.right'\n",
    );
    assert_eq!(wire["sidebar"], crate::pane::SIDEBAR_CHROME_TITLE);
    assert_eq!(
        steps(&wire, "pane", "x"),
        json!([{"guard":{"action":["CloseFocus"]}},{"mode":"locked"}])
    );
    assert_eq!(
        steps(&wire, "move", "l"),
        json!([{"guard":{"action":["MovePane","Right"]}}])
    );
    for (key, side, word) in [("d", "down", "Down"), ("r", "right", "Right")] {
        let steps = steps(&wire, "pane", key);
        let index = steps[0]["guard"]["run"].as_u64().unwrap() as usize;
        assert_eq!(
            steps[0]["guard"],
            json!({"action":["NewPane", word],"run":index})
        );
        assert_eq!(
            wire["commands"][index],
            json!([
                "--mux",
                "zellij",
                "--root",
                "/project,=%2C",
                "sidebar",
                "split",
                side,
                "--session-name",
                "room"
            ])
        );
    }
}

#[test]
fn card_close_runs_the_close_of_the_focused_pane_in_every_bundled_keymap_and_a_user_bind() {
    let user = "[room]\nstyle='rimz'\n[keys.bind.normal]\n'Alt+;'='card.close'\n";
    let bundled = ["rimz", "tmux", "zellij", "vim"]
        .map(|keymap| format!("[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"));
    for config in bundled.iter().map(String::as_str).chain([user]) {
        let wire = wire(config);
        let machine: MachineConfig = toml::from_str(config).unwrap();
        let mut checked = 0;
        for (&mode, bindings) in &machine.room_keymap().modes {
            for (&key, action) in bindings {
                if *action != KeyAction::Named(KeyActionName::CardClose) {
                    continue;
                }
                let steps = steps(&wire, mode_word(mode), &key_label(key));
                let index = steps[0]["run_focused"].as_u64();
                assert!(index.is_some(), "{config} {key:?}: {steps}");
                assert_eq!(
                    wire["commands"][index.unwrap() as usize],
                    json!([
                        "--mux",
                        "zellij",
                        "--root",
                        "/project,=%2C",
                        "sidebar",
                        "close",
                        "--session-name",
                        "room"
                    ]),
                    "{config} {key:?}"
                );
                checked += 1;
            }
        }
        assert!(checked >= 1, "{config}: card.close must be bound");
    }
}

#[test]
fn tab_close_runs_the_close_of_the_focused_pane_tab_in_every_bundled_keymap_and_a_user_bind() {
    let user = "[room]\nstyle='rimz'\n[keys.bind.normal]\n'Alt+;'='tab.close'\n";
    let bundled = ["rimz", "tmux", "zellij", "vim"]
        .map(|keymap| format!("[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"));
    let mut bundled_checked = 0;
    for (index, config) in bundled.iter().map(String::as_str).chain([user]).enumerate() {
        let wire = wire(config);
        let machine: MachineConfig = toml::from_str(config).unwrap();
        let mut checked = 0;
        for (&mode, bindings) in &machine.room_keymap().modes {
            for (&key, action) in bindings {
                if action.to_string() != "tab.close" {
                    continue;
                }
                assert_eq!(
                    *action,
                    KeyAction::Named(KeyActionName::TabClose),
                    "{config} {key:?}"
                );
                let steps = steps(&wire, mode_word(mode), &key_label(key));
                let cmd_index = steps[0]["run_focused"].as_u64();
                assert!(cmd_index.is_some(), "{config} {key:?}: {steps}");
                assert_eq!(
                    wire["commands"][cmd_index.unwrap() as usize],
                    json!([
                        "--mux",
                        "zellij",
                        "--root",
                        "/project,=%2C",
                        "sidebar",
                        "close",
                        "--tab",
                        "--session-name",
                        "room"
                    ]),
                    "{config} {key:?}"
                );
                checked += 1;
            }
        }
        if index == 0 || index == bundled.len() {
            assert!(checked >= 1, "{config}: tab.close must be bound");
        }
        if index < bundled.len() {
            bundled_checked += checked;
        }
    }
    assert!(bundled_checked >= 1, "rimz keymap must bind tab.close");
}

#[test]
fn send_prefix_focus_next_and_arrow_keys_encode() {
    for (prefix, bytes) in [
        ("Ctrl+b", json!(["Write", "2"])),
        ("Alt+w", json!(["Write", "27", "119"])),
    ] {
        let wire = wire(&format!(
            "[room]\nstyle='rimz'\n[keys]\nprefix='{prefix}'\n[keys.bind.prefix]\n\
             b='pane.send_prefix'\no='pane.focus.next'\nLeft='pane.focus.left'\n\
             'Alt+Up'='pane.focus.up'\n'Ctrl+Down'='pane.focus.down'\n"
        ));
        assert_eq!(
            steps(&wire, "tmux", "b")[0],
            json!({"action":bytes}),
            "{prefix}"
        );
        assert_eq!(
            steps(&wire, "tmux", "o")[0],
            json!({"action":["FocusNextPane"]})
        );
        assert_eq!(
            steps(&wire, "tmux", "Left")[0],
            json!({"action":["MoveFocus","Left"]})
        );
        assert_eq!(
            steps(&wire, "tmux", "Alt Up")[0],
            json!({"action":["MoveFocus","Up"]})
        );
        assert_eq!(
            steps(&wire, "tmux", "Ctrl Down")[0],
            json!({"action":["MoveFocus","Down"]})
        );
    }
}

fn scroll_trio(wire: &Value) -> Vec<Value> {
    wire["modes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|mode| {
            matches!(
                mode["mode"].as_str(),
                Some("scroll" | "entersearch" | "search")
            )
        })
        .cloned()
        .collect()
}

fn expected_scroll_global_binds(wire: &Value) -> Vec<Value> {
    mode_binds(wire, "locked")
        .iter()
        .map(|bind| {
            let step = &bind["steps"][0];
            let mut steps = vec![json!({"action": ["ScrollToBottom"]})];
            if step.get("mode").is_none() {
                steps.push(json!({"mode": "locked"}));
            }
            steps.push(step.clone());
            json!({"key": bind["key"], "steps": steps})
        })
        .collect()
}

fn with_scroll_globals(base: Vec<Value>, globals: &[Value]) -> Vec<Value> {
    base.into_iter()
        .map(|mut mode| {
            mode["binds"]
                .as_array_mut()
                .unwrap()
                .extend(globals.iter().cloned());
            mode
        })
        .collect()
}

#[test]
fn vi_scrollback_installs_the_rimz_scroll_tables() {
    let wire = wire("[room]\nstyle='rimz'");
    let globals = expected_scroll_global_binds(&wire);
    assert_eq!(
        scroll_trio(&wire),
        with_scroll_globals(scroll_modes(), &globals)
    );
}

#[test]
fn native_scrollback_installs_zellij_stock_keys_exiting_to_locked() {
    let config: MachineConfig = toml::from_str("[room]\nstyle='rimz'").unwrap();
    let mut keymap = config.room_keymap();
    keymap.style.as_mut().unwrap().scrollback = KeyScrollback::Native;
    let encoded = encode(&keymap, "room", Path::new("/project"));
    let wire: Value =
        serde_json::from_str(&encoded.replace("%2C", ",").replace("%25", "%")).unwrap();
    let rows = |table: &str| -> Vec<Value> {
        table
            .lines()
            .map(|row| {
                let (key, steps) = row.split_once(" => ").unwrap();
                let steps: Vec<_> = steps
                    .split(" ; ")
                    .map(|step| match step.strip_prefix("mode ") {
                        Some(mode) => json!({"mode":mode}),
                        None => json!({"action":step.split(' ').collect::<Vec<_>>()}),
                    })
                    .collect();
                json!({"key":key,"steps":steps})
            })
            .collect()
    };
    let motions = concat!(
        "j => ScrollDown\nDown => ScrollDown\nk => ScrollUp\nUp => ScrollUp\n",
        "Ctrl f => PageScrollDown\nPageDown => PageScrollDown\nRight => PageScrollDown\n",
        "l => PageScrollDown\nCtrl b => PageScrollUp\nPageUp => PageScrollUp\n",
        "Left => PageScrollUp\nh => PageScrollUp\nd => HalfPageScrollDown\n",
        "u => HalfPageScrollUp\n"
    );
    let exits = concat!(
        "Ctrl c => ScrollToBottom ; mode locked\nEsc => ScrollToBottom ; mode locked\n",
        "Enter => ScrollToBottom ; mode locked"
    );
    let scroll = format!(
        "{motions}e => EditScrollback ; mode locked\n\
         s => SearchInput 0 ; mode entersearch\n{exits}"
    );
    let search = format!(
        "{motions}n => Search Down\np => Search Up\nc => SearchToggleOption CaseSensitivity\n\
         w => SearchToggleOption Wrap\no => SearchToggleOption WholeWord\n{exits}"
    );
    let entersearch = "Enter => mode search\nEsc => mode scroll\nCtrl c => mode scroll";
    let globals = expected_scroll_global_binds(&wire);
    assert_eq!(
        scroll_trio(&wire),
        with_scroll_globals(
            vec![
                json!({"mode":"scroll","clear":true,"binds":rows(&scroll)}),
                json!({"mode":"entersearch","clear":true,"binds":rows(entersearch)}),
                json!({"mode":"search","clear":true,"binds":rows(&search)}),
            ],
            &globals,
        )
    );
}

#[test]
fn bundled_keymap_wires_match_their_plugin_fixtures() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/zellij-keymaps");
    for keymap in ["rimz", "tmux", "zellij", "vim"] {
        let wire = wire(&format!(
            "[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"
        ));
        let path = dir.join(format!("{keymap}.json"));
        if std::env::var("RIMZ_KEYMAP_FIXTURES").as_deref() == Ok("update") {
            std::fs::write(&path, serde_json::to_string_pretty(&wire).unwrap() + "\n").unwrap();
        }
        let fixture = std::fs::read_to_string(&path).unwrap_or_default();
        let fixture: Value = serde_json::from_str(&fixture).unwrap_or_default();
        assert_eq!(
            wire,
            fixture,
            "{} is stale; regenerate the fixtures with \
             `RIMZ_KEYMAP_FIXTURES=update cargo nextest run -p rimz --lib --all-features \
             -E 'test(=mux::zellij::keymap::tests::bundled_keymap_wires_match_their_plugin_fixtures)'` \
             (`cargo xtask test` strips RIMZ_KEYMAP_FIXTURES, so it cannot update them)",
            path.display()
        );
    }
}

#[test]
fn alt_digits_run_the_tab_verbs_and_an_overlay_restores_a_slot() {
    let command = |wire: &Value, key: &str| {
        let index = steps(wire, "locked", key)[0]["run"].as_u64().unwrap() as usize;
        wire["commands"][index].clone()
    };
    let room = ["--mux", "zellij", "--root", "/project,=%2C"];
    let session = ["--session-name", "room"];
    let bundled = wire("[room]\nstyle='rimz'");
    for (key, verb) in [
        ("Alt 3", &["tab", "terminal", "3"][..]),
        ("Alt 0", &["tab", "dashboard"][..]),
    ] {
        assert_eq!(
            command(&bundled, key),
            json!([&room[..], verb, &session[..]].concat())
        );
    }
    let overlay =
        wire("[room]\nstyle='rimz'\n[keys.bind.normal]\n'Alt+3'='card.slot.3'\n'Alt+0'='none'");
    assert_eq!(
        command(&overlay, "Alt 3"),
        json!([&room[..], &["sidebar", "slot", "3"][..], &session[..]].concat())
    );
    assert!(
        !overlay["modes"][0]["binds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|bind| bind["key"] == "Alt 0")
    );
}

#[test]
fn rimz_wire_clears_every_enterable_mode_exits_prefix_and_keeps_literal_run_arguments() {
    let wire = wire(
        "[room]\nstyle='rimz'\n[keys.bind.normal]\n\"Alt+,\"={run=\"rimz message @coder -- 'a,%2C=word'\"}",
    );
    assert_eq!(wire["report_modes"], true);
    let modes = wire["modes"].as_array().expect("mode array");
    let words: Vec<_> = modes
        .iter()
        .map(|mode| mode["mode"].as_str().unwrap())
        .collect();
    assert_eq!(
        words,
        [
            "locked",
            "tmux",
            "pane",
            "tab",
            "resize",
            "move",
            "scroll",
            "entersearch",
            "search"
        ]
    );
    assert!(modes.iter().all(|mode| mode["clear"] == true));
    let normal = &modes[0];
    assert_eq!(normal["mode"], "locked");
    let binds = normal["binds"].as_array().unwrap();
    let custom = binds.iter().find(|bind| bind["key"] == "Alt ,").unwrap();
    let index = custom["steps"][0]["run"].as_u64().unwrap() as usize;
    assert_eq!(
        wire["commands"][index],
        json!([
            "--mux",
            "zellij",
            "--root",
            "/project,=%2C",
            "message",
            "@coder",
            "--",
            "a,%2C=word"
        ])
    );
    let prefix = modes.iter().find(|mode| mode["mode"] == "tmux").unwrap();
    let binds = prefix["binds"].as_array().unwrap();
    assert!(binds.iter().any(|bind| bind["key"] == "h"
        && bind["steps"] == json!([{"action":["MoveFocus","Left"]},{"mode":"locked"}])));
    assert!(
        binds
            .iter()
            .any(|bind| bind["key"] == "r" && bind["steps"] == json!([{"mode":"resize"}]))
    );
    assert!(binds.iter().any(|bind| bind["key"] == "p"
        && bind["steps"] == json!([{"palette":"commands"},{"mode":"locked"}])));
    assert!(
        binds.iter().any(|bind| bind["key"] == "?"
            && bind["steps"] == json!([{"palette":"keys"},{"mode":"locked"}]))
    );
    assert!(!wire["commands"].as_array().unwrap().iter().any(|cmd| {
        cmd.as_array()
            .is_some_and(|args| args.iter().any(|arg| arg == "--wait"))
    }));
    let resize = modes.iter().find(|mode| mode["mode"] == "resize").unwrap();
    assert!(
        resize["binds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|bind| bind["key"] == "h"
                && bind["steps"] == json!([{"action":["Resize","Increase Left"]}]))
    );
    for mode in ["scroll", "entersearch", "search"] {
        assert!(
            modes.iter().any(
                |entry| entry["mode"] == mode && !entry["binds"].as_array().unwrap().is_empty()
            )
        );
    }
}

fn mode_binds<'a>(wire: &'a Value, mode: &str) -> &'a [Value] {
    wire["modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mode"] == mode)
        .unwrap_or_else(|| panic!("missing mode {mode}"))["binds"]
        .as_array()
        .unwrap()
}

fn key_occurrences(wire: &Value, mode: &str, key: &str) -> Vec<Value> {
    mode_binds(wire, mode)
        .iter()
        .filter(|bind| bind["key"] == key)
        .map(|bind| bind["steps"].clone())
        .collect()
}

#[test]
fn global_chords_propagate_to_sticky_modes_with_mode_precedence_and_locked_prefix() {
    let wire = wire(concat!(
        "[room]\nstyle='rimz'\n",
        "[keys.bind.normal]\n",
        "'Alt+m'='mode.move'\n",
        "[keys.bind.pane]\n",
        "'Alt+j'='pane.focus.down'\n",
    ));
    let locked_x = steps(&wire, "locked", "Alt x");
    let locked_t = steps(&wire, "locked", "Alt t");
    let locked_j = steps(&wire, "locked", "Alt j");
    let mut errors = Vec::new();
    for mode in ["tmux", "pane", "tab", "resize", "move"] {
        let want_x = json!([{"mode": "locked"}, locked_x[0]]);
        let got_x = key_occurrences(&wire, mode, "Alt x");
        if got_x != vec![want_x.clone()] {
            errors.push(format!("{mode} Alt x: got {got_x:?}, want [{want_x}]"));
        }
        let want_t = json!([{"mode": "locked"}, locked_t[0]]);
        let got_t = key_occurrences(&wire, mode, "Alt t");
        if got_t != vec![want_t.clone()] {
            errors.push(format!("{mode} Alt t: got {got_t:?}, want [{want_t}]"));
        }
        let want_m = json!([{"mode": "move"}]);
        let got_m = key_occurrences(&wire, mode, "Alt m");
        if got_m != vec![want_m.clone()] {
            errors.push(format!("{mode} Alt m: got {got_m:?}, want [{want_m}]"));
        }
        let got_p = key_occurrences(&wire, mode, "Alt p");
        let want_p = if mode == "tmux" {
            json!([{"palette": "commands"}, {"mode": "locked"}])
        } else {
            json!([{"mode": "tmux"}])
        };
        if got_p != vec![want_p.clone()] {
            errors.push(format!("{mode} Alt p: got {got_p:?}, want [{want_p}]"));
        }
        let got_j = key_occurrences(&wire, mode, "Alt j");
        let want_j = if mode == "pane" {
            json!([{"action": ["MoveFocus", "Down"]}])
        } else {
            json!([{"mode": "locked"}, locked_j[0]])
        };
        if got_j != vec![want_j.clone()] {
            errors.push(format!("{mode} Alt j: got {got_j:?}, want [{want_j}]"));
        }
    }
    assert_eq!(errors, Vec::<String>::new());
}

#[test]
fn global_chords_win_in_scroll_trio_with_scroll_to_bottom_exit_and_no_duplicates() {
    let mut errors = Vec::new();
    let tmux = wire("[room]\nstyle='rimz'\n[keys]\nkeymap='tmux'\n");
    let tmux_j = steps(&tmux, "locked", "Alt j");
    for mode in ["scroll", "entersearch", "search"] {
        let got_prefix = key_occurrences(&tmux, mode, "Ctrl b");
        let want_prefix = json!([{"action": ["ScrollToBottom"]}, {"mode": "tmux"}]);
        if got_prefix != vec![want_prefix.clone()] {
            errors.push(format!(
                "tmux {mode} Ctrl b: got {got_prefix:?}, want [{want_prefix}]"
            ));
        }
        let got_j = key_occurrences(&tmux, mode, "Alt j");
        let want_j = json!([{"action": ["ScrollToBottom"]}, {"mode": "locked"}, tmux_j[0]]);
        if got_j != vec![want_j.clone()] {
            errors.push(format!("tmux {mode} Alt j: got {got_j:?}, want [{want_j}]"));
        }
    }
    for mode in ["scroll", "search"] {
        let got_f = key_occurrences(&tmux, mode, "Ctrl f");
        let want_f = json!([{"action": ["PageScrollDown"]}]);
        if got_f != vec![want_f.clone()] {
            errors.push(format!(
                "tmux {mode} Ctrl f: got {got_f:?}, want [{want_f}]"
            ));
        }
    }

    let vi = wire(concat!(
        "[room]\nstyle='rimz'\n",
        "[keys.bind.normal]\n",
        "'Ctrl+d'='card.close'\n",
        "'Alt+x'='none'\n",
        "'Alt+m'='mode.move'\n",
    ));
    let vi_d = steps(&vi, "locked", "Ctrl d");
    for mode in ["scroll", "entersearch", "search"] {
        let got_d = key_occurrences(&vi, mode, "Ctrl d");
        let want_d = json!([{"action": ["ScrollToBottom"]}, {"mode": "locked"}, vi_d[0]]);
        if got_d != vec![want_d.clone()] {
            errors.push(format!("vi {mode} Ctrl d: got {got_d:?}, want [{want_d}]"));
        }
        let got_m = key_occurrences(&vi, mode, "Alt m");
        let want_m = json!([{"action": ["ScrollToBottom"]}, {"mode": "move"}]);
        if got_m != vec![want_m.clone()] {
            errors.push(format!("vi {mode} Alt m: got {got_m:?}, want [{want_m}]"));
        }
        let got_x = key_occurrences(&vi, mode, "Alt x");
        if !got_x.is_empty() {
            errors.push(format!("vi {mode} Alt x should be absent, got {got_x:?}"));
        }
    }

    let native_c = wire(concat!(
        "[room]\nstyle='rimz'\n",
        "[keys]\nkeymap='tmux'\n",
        "[keys.bind.normal]\n'Ctrl+c'='tab.new'\n",
    ));
    for mode in ["scroll", "entersearch", "search"] {
        let got_c = key_occurrences(&native_c, mode, "Ctrl c");
        let want_c = json!([
            {"action": ["ScrollToBottom"]},
            {"mode": "locked"},
            {"action": ["NewTab"]}
        ]);
        if got_c != vec![want_c.clone()] {
            errors.push(format!(
                "native {mode} Ctrl c: got {got_c:?}, want [{want_c}]"
            ));
        }
    }
    assert_eq!(errors, Vec::<String>::new());
}

#[test]
fn every_bundled_keymap_binds_each_normal_key_once_per_mode_and_reuses_its_step() {
    use std::collections::BTreeSet;

    let mut errors = Vec::new();
    for keymap_name in ["rimz", "tmux", "zellij", "vim"] {
        let config: MachineConfig = toml::from_str(&format!(
            "[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap_name}'\n"
        ))
        .unwrap();
        for scrollback in [KeyScrollback::Vi, KeyScrollback::Native] {
            let mut keymap = config.room_keymap();
            keymap.style.as_mut().unwrap().scrollback = scrollback;
            let encoded = encode(&keymap, "room", Path::new("/project"));
            let wire: Value =
                serde_json::from_str(&encoded.replace("%2C", ",").replace("%25", "%")).unwrap();
            let normal_keys: BTreeSet<&str> = mode_binds(&wire, "locked")
                .iter()
                .map(|bind| bind["key"].as_str().unwrap())
                .collect();
            for mode in wire["modes"].as_array().unwrap() {
                let name = mode["mode"].as_str().unwrap();
                let binds = mode["binds"].as_array().unwrap();
                let mut seen = BTreeSet::new();
                for bind in binds {
                    let key = bind["key"].as_str().unwrap();
                    if !seen.insert(key) {
                        errors.push(format!(
                            "{keymap_name} {scrollback:?} {name}: duplicate key {key:?}"
                        ));
                    }
                }
                for &key in &normal_keys {
                    if !seen.contains(key) {
                        errors.push(format!(
                            "{keymap_name} {scrollback:?} {name}: missing normal key {key:?}"
                        ));
                    }
                }
            }
            for mode in ["scroll", "entersearch", "search"] {
                for locked in mode_binds(&wire, "locked") {
                    let key = locked["key"].as_str().unwrap();
                    let propagated = key_occurrences(&wire, mode, key);
                    let last = propagated
                        .first()
                        .and_then(|steps| steps.as_array()?.last());
                    if last != Some(&locked["steps"][0]) {
                        errors.push(format!(
                            "{keymap_name} {scrollback:?} {mode} {key:?}: last step {last:?}"
                        ));
                    }
                }
            }
        }
    }
    assert_eq!(errors, Vec::<String>::new());
}

#[test]
fn normal_mode_sorts_first() {
    let others = [
        KeyMode::Prefix,
        KeyMode::Pane,
        KeyMode::Tab,
        KeyMode::Resize,
        KeyMode::Move,
    ];
    let _exhaustive = |mode: KeyMode| match mode {
        KeyMode::Normal
        | KeyMode::Prefix
        | KeyMode::Pane
        | KeyMode::Tab
        | KeyMode::Resize
        | KeyMode::Move => {}
    };
    for mode in others {
        assert!(KeyMode::Normal < mode, "{mode:?}");
    }
}

#[track_caller]
fn zellij_rimz_argv(commands: &[Vec<String>], index: usize) -> Vec<String> {
    let words = &commands[index];
    assert_eq!(
        &words[..4],
        ["--mux", "zellij", "--root", "/project"],
        "expected zellij wrapper: {words:?}"
    );
    let mut out = Vec::new();
    let mut idx = 4;
    while idx < words.len() {
        if words[idx] == "--session-name" {
            idx += 2;
            continue;
        }
        out.push(words[idx].clone());
        idx += 1;
    }
    out
}

#[test]
fn registry_runs_match_zellij_compile() {
    use crate::config::keys::registry::{self, ActionRuns};

    for info in registry::actions() {
        let name = KeyActionName::parse(info.id)
            .unwrap_or_else(|| panic!("registry id not in KeyActionName: {}", info.id));
        let mut commands = Vec::new();
        let compiled = step(
            &KeyAction::Named(name),
            Some(KeyChord::Ctrl('b')),
            "room",
            Path::new("/project"),
            &mut commands,
        );
        match &info.runs {
            ActionRuns::Rimz(expected) => {
                let index = compiled
                    .get("run")
                    .or_else(|| compiled.get("run_focused"))
                    .and_then(Value::as_u64)
                    .unwrap_or_else(|| {
                        panic!("{} expected run/run_focused step, got {compiled}", info.id)
                    }) as usize;
                assert_eq!(
                    zellij_rimz_argv(&commands, index),
                    *expected,
                    "{} rimz argv drifted from zellij compile",
                    info.id
                );
            }
            ActionRuns::PaletteTab(mode) => {
                assert_eq!(compiled, json!({"palette": mode.as_str()}), "{}", info.id);
                assert!(commands.is_empty(), "{}", info.id);
            }
            ActionRuns::KeysHelp => {
                assert_eq!(compiled, json!({"palette": "keys"}), "{}", info.id);
                assert!(commands.is_empty(), "{}", info.id);
            }
            ActionRuns::Mode(mode) => {
                assert_eq!(compiled, json!({"mode": mode_word(*mode)}), "{}", info.id);
                assert!(commands.is_empty(), "{}", info.id);
            }
            ActionRuns::Mux { on_sidebar: None } => {
                let is_mux_native = compiled.get("action").is_some()
                    || compiled == json!({"mode": "scroll"})
                    || (compiled.get("guard").is_some() && compiled["guard"].get("run").is_none());
                assert!(
                    is_mux_native,
                    "{} expected mux-native step, got {compiled}",
                    info.id
                );
                assert!(commands.is_empty(), "{}", info.id);
            }
            ActionRuns::Mux {
                on_sidebar: Some(expected),
            } => {
                assert!(
                    compiled["guard"]["action"].is_array(),
                    "{} expected guarded mux action, got {compiled}",
                    info.id
                );
                let index = compiled["guard"]["run"].as_u64().unwrap_or_else(|| {
                    panic!("{} expected guard.run index, got {compiled}", info.id)
                }) as usize;
                assert_eq!(
                    zellij_rimz_argv(&commands, index),
                    *expected,
                    "{} on_sidebar argv drifted from zellij compile",
                    info.id
                );
            }
            ActionRuns::Custom(_) => panic!("static registry must not hold Custom: {}", info.id),
        }
    }
}

#[test]
fn prefix_question_mark_opens_palette_keys_and_no_bundled_wire_runs_keys_wait() {
    for keymap in ["rimz", "tmux", "zellij", "vim"] {
        let encoded = wire(&format!(
            "[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"
        ));
        assert_eq!(
            steps(&encoded, "tmux", "?"),
            json!([{"palette": "keys"}, {"mode": "locked"}]),
            "{keymap}"
        );
        for cmd in encoded["commands"].as_array().unwrap() {
            assert!(
                !cmd.as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg.as_str() == Some("--wait")),
                "{keymap} must not emit keys --wait: {cmd}"
            );
        }
    }
}
