use super::*;
use crate::config::MachineConfig;

#[test]
fn every_named_action_compiles() {
    for name in KeyActionName::vocabulary() {
        let action = KeyAction::Named(KeyActionName::parse(name).expect(name));
        assert_eq!(action.to_string(), name);
        assert!(
            !action_command(&action, Path::new("/bin/rimz"), Some(KeyChord::Ctrl('b'))).is_empty()
        );
    }
}

fn commands(config: &str, roots: &str, prior: Option<&str>) -> Vec<Vec<String>> {
    let mut options = vec![("@rimz_keys", roots), ("mode-keys", "emacs")];
    options.extend(prior.map(|prior| ("@rimz_mode_keys", prior)));
    commands_with(config, &options)
}

fn commands_with(config: &str, options: &[(&str, &str)]) -> Vec<Vec<String>> {
    let config: MachineConfig = toml::from_str(config).unwrap();
    let options: Vec<_> = options
        .iter()
        .map(|(name, value)| words(&[name, value]))
        .collect();
    keymap_commands(&config.room_keymap(), Path::new("/bin/rimz"), &options)
        .into_iter()
        .flat_map(|line| std::iter::once(line.command).chain(line.then))
        .collect()
}

fn prefix_commands(commands: &[Vec<String>]) -> Vec<Vec<String>> {
    commands
        .iter()
        .filter(|cmd| cmd[0] == "set-option" && cmd.iter().any(|arg| arg.contains("prefix")))
        .cloned()
        .collect()
}

#[test]
fn a_colliding_tmux_prefix_is_recorded_once_turned_off_and_restored() {
    let ctrl_b = "[room]\nstyle='rimz'\n[keys]\nprefix='Ctrl+b'\n";
    let first = commands_with(ctrl_b, &[("prefix", "C-b"), ("prefix2", "None")]);
    assert_eq!(
        prefix_commands(&first),
        [
            words(&["set-option", "-s", "@rimz_prefix", "C-b"]),
            words(&["set-option", "-g", "prefix", "None"]),
        ]
    );
    let second = commands_with(
        ctrl_b,
        &[
            ("prefix", "None"),
            ("prefix2", "None"),
            ("@rimz_prefix", "C-b"),
        ],
    );
    assert_eq!(prefix_commands(&second), [] as [Vec<String>; 0]);
    let native = commands_with("", &[("prefix", "None"), ("@rimz_prefix", "C-b")]);
    assert_eq!(
        prefix_commands(&native),
        [
            words(&["set-option", "-g", "prefix", "C-b"]),
            words(&["set-option", "-su", "@rimz_prefix"]),
        ]
    );
    let rimz = commands_with(
        "[room]\nstyle='rimz'",
        &[("prefix", "C-b"), ("prefix2", "M-y")],
    );
    assert_eq!(prefix_commands(&rimz), [] as [Vec<String>; 0]);
    let second_prefix = commands_with(ctrl_b, &[("prefix", "C-a"), ("prefix2", "C-b")]);
    assert_eq!(
        prefix_commands(&second_prefix),
        [
            words(&["set-option", "-s", "@rimz_prefix2", "C-b"]),
            words(&["set-option", "-g", "prefix2", "None"]),
        ]
    );
}

#[test]
fn a_recorded_value_is_unset_only_on_the_line_that_restores_it() {
    let config: MachineConfig = toml::from_str("").unwrap();
    let options = [
        words(&["mode-keys", "vi"]),
        words(&["@rimz_mode_keys", "emacs"]),
        words(&["prefix", "None"]),
        words(&["@rimz_prefix", "C-b"]),
    ];
    let chained: Vec<_> = keymap_commands(&config.room_keymap(), Path::new("/bin/rimz"), &options)
        .into_iter()
        .filter_map(|line| Some((line.command, line.then?)))
        .collect();
    assert_eq!(
        chained,
        [
            (
                words(&["set-option", "-gw", "mode-keys", "emacs"]),
                words(&["set-option", "-su", "@rimz_mode_keys"]),
            ),
            (
                words(&["set-option", "-g", "prefix", "C-b"]),
                words(&["set-option", "-su", "@rimz_prefix"]),
            ),
        ],
        "tmux skips the rest of a script line after a failed command, so a failed restore keeps its marker"
    );
}

#[test]
fn native_binds_only_sidebar_commands_and_removes_recorded_keys() {
    let commands = commands("", "M-x M-; M-?", None);
    for key in ["M-x", "M-;", "M-?"] {
        assert!(
            commands.contains(
                &["unbind-key", "-T", "root", key]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
    }
    let binds: Vec<_> = commands.iter().filter(|cmd| cmd[0] == "bind-key").collect();
    assert_eq!(binds.len(), 2);
    assert!(
        binds
            .iter()
            .any(|cmd| cmd[3] == "M-p"
                && cmd.last().unwrap().contains("'sidebar' 'focus' '--toggle'"))
    );
    assert!(
        binds
            .iter()
            .any(|cmd| cmd[3] == "M-g" && cmd.last().unwrap().contains("'pane' 'zoom'"))
    );
    assert!(
        !commands
            .iter()
            .any(|cmd| cmd.iter().any(|arg| arg == "mode-keys"))
    );
}

#[test]
fn rimz_compiles_native_actions_sticky_tables_and_uppercase_aliases() {
    let commands = commands("[room]\nstyle='rimz'", "", None);
    let bind = |table: &str, key: &str| {
        commands
            .iter()
            .find(|cmd| cmd[0] == "bind-key" && cmd[2] == table && cmd[3] == key)
            .unwrap()
    };
    assert_eq!(&bind("root", "M-h")[4..], ["select-pane", "-L"]);
    assert_eq!(
        &bind("root", "M-t")[4..],
        ["new-window", "-c", "#{pane_current_path}"]
    );
    assert_eq!(
        &bind("rimz-resize", "h")[4..],
        [
            "resize-pane",
            "-L",
            ";",
            "switch-client",
            "-T",
            "rimz-resize"
        ]
    );
    assert_eq!(
        &bind("rimz-prefix", "r")[4..],
        ["switch-client", "-T", "rimz-resize"]
    );
    assert_eq!(&bind("root", "M-J")[4..], &bind("root", "M-S-J")[4..]);
    for key in ["H", "J", "K", "L", "X"] {
        assert!(
            commands.iter().any(|command| command[0] == "bind-key"
                && command[2] == "rimz-prefix"
                && command[3] == format!("S-{key}")),
            "extended shifted {key} must work on tmux 3.5"
        );
        assert_eq!(
            &bind("rimz-prefix", key)[4..],
            &bind("rimz-prefix", &format!("S-{key}"))[4..],
        );
    }
    assert_eq!(&bind("root", "M-?")[4..], &bind("root", "M-S-?")[4..]);
    assert!(
        commands.contains(
            &["set-option", "-gw", "mode-keys", "vi"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    assert!(
        commands.contains(
            &["set-option", "-s", "@rimz_mode_keys", "emacs"]
                .map(str::to_owned)
                .to_vec()
        )
    );
}

fn bind<'a>(commands: &'a [Vec<String>], table: &str, key: &str) -> &'a [String] {
    let bind = commands
        .iter()
        .find(|cmd| cmd[0] == "bind-key" && cmd[2] == table && cmd[3] == key);
    assert!(bind.is_some(), "{table} {key} must be bound");
    &bind.unwrap()[4..]
}

#[test]
fn sticky_modes_reenter_only_after_a_motion_and_prefix_stays_one_shot() {
    let commands = commands(
        "[room]\nstyle='rimz'\n[keys.bind.pane]\nh='pane.focus.left'\nz='pane.zoom'\n\
         [keys.bind.tab]\nn='tab.next'\nc='tab.new'\n[keys.bind.resize]\nz='pane.zoom'\n\
         [keys.bind.move]\nz='pane.zoom'\n",
        "",
        None,
    );
    for table in [
        "rimz-prefix",
        "rimz-pane",
        "rimz-tab",
        "rimz-resize",
        "rimz-move",
    ] {
        assert!(
            commands.contains(&words(&["unbind-key", "-a", "-T", table])),
            "{table} must be cleared on every apply"
        );
    }
    let sticky = |table: &str| words(&[";", "switch-client", "-T", table]);
    assert_eq!(
        bind(&commands, "rimz-pane", "h"),
        [words(&["select-pane", "-L"]), sticky("rimz-pane")].concat()
    );
    assert_eq!(
        bind(&commands, "rimz-tab", "n"),
        [words(&["next-window"]), sticky("rimz-tab")].concat()
    );
    let move_h = bind(&commands, "rimz-move", "h");
    assert_eq!(move_h[0], "if-shell");
    assert_eq!(move_h[5..], sticky("rimz-move"));
    for (table, key) in [
        ("rimz-pane", "z"),
        ("rimz-tab", "c"),
        ("rimz-resize", "z"),
        ("rimz-move", "z"),
        ("rimz-prefix", "h"),
    ] {
        assert!(
            !bind(&commands, table, key).contains(&";".to_owned()),
            "{table} {key} must return to normal"
        );
    }
}

fn parsed(command: &str) -> Vec<String> {
    shlex::split(command).unwrap()
}

#[test]
fn split_close_and_swap_leave_the_sidebar_alone_in_every_bundled_keymap() {
    let on_sidebar =
        "#{||:#{==:#{pane_title},rimz-sidebar},#{m:* sidebar serve*,#{pane_start_command}}}";
    for keymap in ["rimz", "tmux", "zellij", "vim"] {
        let config = format!("[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n");
        let commands = commands(&config, "", None);
        let machine: MachineConfig = toml::from_str(&config).unwrap();
        let mut checked = 0;
        for (&mode, bindings) in &machine.room_keymap().modes {
            for (&key, action) in bindings {
                let KeyAction::Named(
                    name @ (KeyActionName::PaneClose
                    | KeyActionName::PaneSplit(_)
                    | KeyActionName::PaneSwap(_)),
                ) = action
                else {
                    continue;
                };
                let body = bind(&commands, table(mode), &keys(key)[0]);
                assert_eq!(
                    body[..3],
                    words(&["if-shell", "-F", on_sidebar]),
                    "{keymap} {key:?}"
                );
                match *name {
                    KeyActionName::PaneClose => {
                        assert_eq!(body[3..5], words(&["", "kill-pane"]))
                    }
                    KeyActionName::PaneSplit(direction) => {
                        let (side, flag) = match direction {
                            KeySplitDirection::Right => ("right", "-h"),
                            KeySplitDirection::Down => ("down", "-v"),
                        };
                        let child = parsed(&body[3]);
                        assert_eq!(child[..2], words(&["run-shell", "-b"]));
                        assert_eq!(
                            parsed(&child[2]),
                            words(&[
                                "/bin/rimz",
                                "--mux",
                                "tmux",
                                "sidebar",
                                "split",
                                side,
                                "--from-pane",
                                "tmux:#{pane_id}",
                                "--session-name",
                                "#{session_name}",
                            ])
                        );
                        assert_eq!(
                            parsed(&body[4]),
                            words(&["split-window", flag, "-c", "#{pane_current_path}"])
                        );
                    }
                    KeyActionName::PaneSwap(direction) => {
                        let target = format!("{{{direction}-of}}");
                        assert_eq!(body[3], "");
                        let inner = parsed(&body[4]);
                        assert_eq!(
                            inner[..6],
                            words(&[
                                "if-shell",
                                "-F",
                                "-t",
                                &target,
                                &format!("#{{&&:#{{pane_format}},{on_sidebar}}}"),
                                "",
                            ])
                        );
                        assert_eq!(parsed(&inner[6]), words(&["swap-pane", "-s", &target]));
                    }
                    _ => unreachable!("filtered above"),
                }
                checked += 1;
            }
        }
        assert!(checked >= 7, "{keymap}: close, both splits and four swaps");
    }
}

#[test]
fn card_close_runs_the_close_of_the_pressed_pane_in_every_bundled_keymap_and_a_user_bind() {
    let user = "[room]\nstyle='rimz'\n[keys.bind.normal]\n'Alt+;'='card.close'\n";
    let bundled = ["rimz", "tmux", "zellij", "vim"]
        .map(|keymap| format!("[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"));
    for config in bundled.iter().map(String::as_str).chain([user]) {
        let commands = commands(config, "", None);
        let machine: MachineConfig = toml::from_str(config).unwrap();
        let mut checked = 0;
        for (&mode, bindings) in &machine.room_keymap().modes {
            for (&key, action) in bindings {
                if *action != KeyAction::Named(KeyActionName::CardClose) {
                    continue;
                }
                let body = bind(&commands, table(mode), &keys(key)[0]);
                assert_eq!(body[..2], words(&["run-shell", "-b"]), "{config} {key:?}");
                assert_eq!(
                    parsed(&body[2]),
                    words(&[
                        "/bin/rimz",
                        "--mux",
                        "tmux",
                        "sidebar",
                        "close",
                        "--from-pane",
                        "tmux:#{pane_id}",
                        "--session-name",
                        "#{session_name}",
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
fn tab_close_runs_the_close_of_the_pressed_pane_tab_in_every_bundled_keymap_and_a_user_bind() {
    let user = "[room]\nstyle='rimz'\n[keys.bind.normal]\n'Alt+;'='tab.close'\n";
    let bundled = ["rimz", "tmux", "zellij", "vim"]
        .map(|keymap| format!("[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"));
    let mut bundled_checked = 0;
    for (index, config) in bundled.iter().map(String::as_str).chain([user]).enumerate() {
        let commands = commands(config, "", None);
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
                let body = bind(&commands, table(mode), &keys(key)[0]);
                assert_eq!(body[..2], words(&["run-shell", "-b"]), "{config} {key:?}");
                assert_eq!(
                    parsed(&body[2]),
                    words(&[
                        "/bin/rimz",
                        "--mux",
                        "tmux",
                        "sidebar",
                        "close",
                        "--tab",
                        "--from-pane",
                        "tmux:#{pane_id}",
                        "--session-name",
                        "#{session_name}",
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
fn send_prefix_focus_next_and_arrow_keys_compile() {
    for (prefix, sent) in [("Ctrl+b", "C-b"), ("Alt+w", "M-w"), ("Alt+;", "M-;")] {
        let commands = commands(
            &format!(
                "[room]\nstyle='rimz'\n[keys]\nprefix='{prefix}'\n[keys.bind.prefix]\n\
                 b='pane.send_prefix'\no='pane.focus.next'\nLeft='pane.focus.left'\n\
                 'Alt+Up'='pane.focus.up'\n'Ctrl+Down'='pane.focus.down'\n"
            ),
            "",
            None,
        );
        assert_eq!(
            bind(&commands, "rimz-prefix", "b"),
            [
                "if-shell",
                "-F",
                "#{pane_in_mode}",
                "",
                &format!("'send-keys' '{sent}'")
            ]
        );
        assert_eq!(
            bind(&commands, "rimz-prefix", "o"),
            ["select-pane", "-t", ":.+"]
        );
        assert_eq!(
            bind(&commands, "rimz-prefix", "Left")[..2],
            ["select-pane", "-L"]
        );
        assert_eq!(
            bind(&commands, "rimz-prefix", "M-Up")[..2],
            ["select-pane", "-U"]
        );
        assert_eq!(
            bind(&commands, "rimz-prefix", "C-Down")[..2],
            ["select-pane", "-D"]
        );
    }
}

#[test]
fn keymap_lines_name_binds_by_chord_and_tolerate_only_absent_rimz_tables() {
    let config: MachineConfig =
        toml::from_str("[room]\nstyle='rimz'\n[keys]\nprefix='Ctrl+b'\n").unwrap();
    let options = [words(&["@rimz_keys", "M-x"]), words(&["prefix", "C-b"])];
    let lines = keymap_commands(&config.room_keymap(), Path::new("/bin/rimz"), &options);
    let names = |command: &[&str]| -> Vec<Option<String>> {
        lines
            .iter()
            .filter(|line| line.command.starts_with(&words(command)))
            .map(|line| line.name.clone())
            .collect()
    };
    let name = |text: &str| vec![Some(text.to_owned())];
    let cases = [
        ["unbind-key", "-a", "-T", "rimz-prefix"].as_slice(),
        &["unbind-key", "-T", "root", "M-x"],
        &["bind-key", "-T", "root", "M-j"],
        &["bind-key", "-T", "copy-mode-vi", "M-j"],
        &["bind-key", "-T", "root", "M-S-J"],
        &["bind-key", "-T", "rimz-prefix", "S-X"],
        &["bind-key", "-T", "rimz-resize", "h"],
        &["set-option", "-g", "prefix"],
    ];
    assert_eq!(
        cases.map(names),
        [
            vec![None],
            name("unbind-key -T root M-x"),
            name("Alt+j"),
            name("Alt+j"),
            name("Alt+J"),
            name("Ctrl+b X"),
            name("Ctrl+b r h"),
            name("set-option -g prefix None"),
        ]
    );
    let tolerated: Vec<_> = lines
        .iter()
        .filter(|line| line.name.is_none())
        .map(|line| line.command.join(" "))
        .collect();
    assert_eq!(
        tolerated,
        [
            "rimz-prefix",
            "rimz-pane",
            "rimz-tab",
            "rimz-resize",
            "rimz-move"
        ]
        .map(|table| format!("unbind-key -a -T {table}"))
    );

    let unentered: MachineConfig = toml::from_str(
        "[room]\nstyle='rimz'\n[keys]\nkeymap='rimz'\n[keys.bind.prefix]\nr='none'\n",
    )
    .unwrap();
    let lines = keymap_commands(&unentered.room_keymap(), Path::new("/bin/rimz"), &options);
    let names = |table: &str| -> Vec<Option<String>> {
        lines
            .iter()
            .filter(|line| {
                line.command
                    .starts_with(&words(&["bind-key", "-T", table, "h"]))
            })
            .map(|line| line.name.clone())
            .collect()
    };
    assert_eq!(
        [names("rimz-resize"), names("rimz-move")],
        [name("resize h"), name("move h")],
        "a mode no chord enters names its binds by mode, so two modes failing on one key count twice"
    );
}

#[test]
fn native_scrollback_leaves_mode_keys_and_restores_a_recorded_value() {
    let config: MachineConfig = toml::from_str("[room]\nstyle='rimz'").unwrap();
    let mut keymap = config.room_keymap();
    keymap.style.as_mut().unwrap().scrollback = KeyScrollback::Native;
    let run = |options: &[(&str, &str)]| -> Vec<Vec<String>> {
        let options: Vec<_> = options
            .iter()
            .map(|(name, value)| words(&[name, value]))
            .collect();
        keymap_commands(&keymap, Path::new("/bin/rimz"), &options)
            .into_iter()
            .flat_map(|line| std::iter::once(line.command).chain(line.then))
            .filter(|cmd| {
                cmd.iter()
                    .any(|arg| arg.contains("mode-keys") || arg.contains("mode_keys"))
            })
            .collect()
    };
    assert_eq!(run(&[("mode-keys", "emacs")]), [] as [Vec<String>; 0]);
    assert_eq!(
        run(&[("mode-keys", "vi"), ("@rimz_mode_keys", "emacs")]),
        [
            words(&["set-option", "-gw", "mode-keys", "emacs"]),
            words(&["set-option", "-su", "@rimz_mode_keys"]),
        ]
    );
}

#[test]
fn native_restores_mode_keys_only_behind_the_marker() {
    let commands = commands("", "", Some("emacs"));
    assert!(
        commands.contains(
            &["set-option", "-gw", "mode-keys", "emacs"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    assert!(
        commands.contains(
            &["set-option", "-su", "@rimz_mode_keys"]
                .map(str::to_owned)
                .to_vec()
        )
    );
}

#[test]
fn user_commands_quote_literal_formats_and_do_not_append_session_name() {
    let commands = commands(
        "[room]\nstyle='rimz'\n[keys.bind.normal]\n\"Alt+y\"={run=\"rimz message @coder -- '#{session_name} % ;'\"}",
        "",
        None,
    );
    let bind = commands
        .iter()
        .find(|cmd| cmd[0] == "bind-key" && cmd[3] == "M-y")
        .unwrap();
    assert_eq!(
        &bind[4..],
        [
            "run-shell",
            "-b",
            "cd -- #{q:session_path} && '/bin/rimz' '--mux' 'tmux' 'message' '@coder' \
             '--' '##{session_name} % ;'"
        ]
    );
    let palette = commands
        .iter()
        .find(|cmd| cmd[0] == "bind-key" && cmd[3] == "M-n")
        .unwrap();
    assert!(
        palette
            .last()
            .unwrap()
            .contains("'--client' '#{client_name}' '--from-pane' 'tmux:#{pane_id}'")
    );
    assert!(
        palette
            .last()
            .unwrap()
            .contains("'--session-name' '#{session_name}'")
    );
}

#[test]
fn alt_digits_run_the_tab_verbs_and_an_overlay_restores_a_slot() {
    let bind = |commands: &[Vec<String>], key: &str| {
        commands
            .iter()
            .find(|cmd| cmd[0] == "bind-key" && cmd[3] == key)
            .map(|cmd| cmd[4..].to_vec())
    };
    let bundled = commands("[room]\nstyle='rimz'", "", None);
    for (key, verb) in [
        ("M-3", "'tab' 'terminal' '3'"),
        ("M-0", "'tab' 'dashboard'"),
    ] {
        assert_eq!(
            bind(&bundled, key).unwrap(),
            [
                "run-shell".to_owned(),
                "-b".to_owned(),
                format!("'/bin/rimz' '--mux' 'tmux' {verb} '--session-name' '#{{session_name}}'")
            ]
        );
    }
    let overlay = commands(
        "[room]\nstyle='rimz'\n[keys.bind.normal]\n'Alt+3'='card.slot.3'\n'Alt+0'='none'",
        "",
        None,
    );
    assert!(
        bind(&overlay, "M-3")
            .unwrap()
            .last()
            .unwrap()
            .contains("'sidebar' 'slot' '3'")
    );
    assert_eq!(bind(&overlay, "M-0"), None);
}

#[test]
fn named_commands_do_not_depend_on_the_session_start_directory() {
    for config in ["", "[room]\nstyle='rimz'"] {
        for command in commands(config, "", None) {
            if command[0] == "bind-key" && command.get(4).is_some_and(|word| word == "run-shell") {
                assert!(
                    command[6].starts_with("'/bin/rimz' '--mux' 'tmux' "),
                    "named actions must run even after the start directory is removed: {command:?}"
                );
            }
        }
    }
}

fn table_binds(commands: &[Vec<String>], table: &str) -> Vec<(String, Vec<String>)> {
    commands
        .iter()
        .filter(|cmd| cmd[0] == "bind-key" && cmd[2] == table)
        .map(|cmd| (cmd[3].clone(), cmd[4..].to_vec()))
        .collect()
}

fn server_option<'a>(commands: &'a [Vec<String>], name: &str) -> Option<&'a [String]> {
    commands
        .iter()
        .find(|cmd| cmd[0] == "set-option" && cmd.get(2).map(String::as_str) == Some(name))
        .map(Vec::as_slice)
}

#[test]
fn rimz_binds_every_normal_key_into_both_copy_tables_and_records_copy_marker() {
    let custom = concat!(
        "[room]\nstyle='rimz'\n",
        "[keys.bind.normal]\n",
        "'Alt+?'='card.reopen'\n",
        "'Alt+x'='none'\n",
        "'Alt+y'={run=\"rimz message @coder 'hi ;'\"}\n",
    );
    let configs = [
        "[room]\nstyle='rimz'\n[keys]\nkeymap='rimz'\n",
        "[room]\nstyle='rimz'\n[keys]\nkeymap='tmux'\n",
        "[room]\nstyle='rimz'\n[keys]\nkeymap='zellij'\n",
        "[room]\nstyle='rimz'\n[keys]\nkeymap='vim'\n",
        custom,
    ];
    let mut mismatches = Vec::new();
    for config in configs {
        let cmds = commands_with(config, &[("mode-keys", "emacs")]);
        let root = table_binds(&cmds, "root");
        let root_keys: Vec<_> = root.iter().map(|(key, _)| key.as_str()).collect();
        let expected_marker = root_keys.join(" ");
        for copy_table in ["copy-mode", "copy-mode-vi"] {
            let copy = table_binds(&cmds, copy_table);
            if copy != root {
                mismatches.push(format!(
                    "{config} {copy_table}: got {copy:?}, want {root:?}"
                ));
            }
        }
        let copy_marker = server_option(&cmds, "@rimz_copy_keys").map(<[String]>::to_vec);
        let want_marker = Some(words(&[
            "set-option",
            "-s",
            "@rimz_copy_keys",
            &expected_marker,
        ]));
        if copy_marker != want_marker {
            mismatches.push(format!(
                "{config} @rimz_copy_keys: got {copy_marker:?}, want {want_marker:?}"
            ));
        }
        let root_marker = server_option(&cmds, "@rimz_keys").map(<[String]>::to_vec);
        let want_root = Some(words(&["set-option", "-s", "@rimz_keys", &expected_marker]));
        if root_marker != want_root {
            mismatches.push(format!(
                "{config} @rimz_keys: got {root_marker:?}, want {want_root:?}"
            ));
        }
    }
    assert_eq!(mismatches, Vec::<String>::new());
}

#[test]
fn copy_key_marker_unbinds_on_next_apply_and_native_leaves_copy_tables_untouched() {
    let copy_unbinds = |cmds: &[Vec<String>]| -> Vec<Vec<String>> {
        cmds.iter()
            .filter(|cmd| {
                cmd[0] == "unbind-key"
                    && matches!(
                        cmd.get(2).map(String::as_str),
                        Some("copy-mode" | "copy-mode-vi")
                    )
            })
            .cloned()
            .collect()
    };

    let native_upgrade = commands_with("", &[("@rimz_keys", "M-x M-p"), ("mode-keys", "emacs")]);
    assert_eq!(copy_unbinds(&native_upgrade), Vec::<Vec<String>>::new());
    assert_eq!(table_binds(&native_upgrade, "copy-mode"), vec![]);
    assert_eq!(table_binds(&native_upgrade, "copy-mode-vi"), vec![]);
    assert_eq!(server_option(&native_upgrade, "@rimz_copy_keys"), None);

    let rimz_reapply = commands_with(
        "[room]\nstyle='rimz'\n[keys.bind.normal]\n'Alt+x'='none'\n",
        &[
            ("@rimz_keys", "M-x M-p"),
            ("@rimz_copy_keys", "M-x M-S-X C-b"),
            ("mode-keys", "emacs"),
        ],
    );
    assert_eq!(
        copy_unbinds(&rimz_reapply),
        [
            words(&["unbind-key", "-T", "copy-mode", "M-x"]),
            words(&["unbind-key", "-T", "copy-mode-vi", "M-x"]),
            words(&["unbind-key", "-T", "copy-mode", "M-S-X"]),
            words(&["unbind-key", "-T", "copy-mode-vi", "M-S-X"]),
            words(&["unbind-key", "-T", "copy-mode", "C-b"]),
            words(&["unbind-key", "-T", "copy-mode-vi", "C-b"]),
        ]
    );
    assert!(
        !table_binds(&rimz_reapply, "copy-mode")
            .iter()
            .any(|(key, _)| key == "M-x"),
        "unbound normal key must not re-enter copy-mode"
    );
    assert!(
        !table_binds(&rimz_reapply, "copy-mode-vi")
            .iter()
            .any(|(key, _)| key == "M-x"),
        "unbound normal key must not re-enter copy-mode-vi"
    );

    let to_native = commands_with(
        "",
        &[
            ("@rimz_keys", "M-x M-p"),
            ("@rimz_copy_keys", "M-x M-p"),
            ("mode-keys", "emacs"),
        ],
    );
    assert_eq!(
        copy_unbinds(&to_native),
        [
            words(&["unbind-key", "-T", "copy-mode", "M-x"]),
            words(&["unbind-key", "-T", "copy-mode-vi", "M-x"]),
            words(&["unbind-key", "-T", "copy-mode", "M-p"]),
            words(&["unbind-key", "-T", "copy-mode-vi", "M-p"]),
        ]
    );
    assert_eq!(table_binds(&to_native, "copy-mode"), vec![]);
    assert_eq!(table_binds(&to_native, "copy-mode-vi"), vec![]);
    assert_eq!(
        server_option(&to_native, "@rimz_copy_keys"),
        Some(words(&["set-option", "-su", "@rimz_copy_keys"]).as_slice())
    );
}

fn strip_tmux_room_flags(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if matches!(arg, "--from-pane" | "--session-name" | "--client") {
            index += 2;
            continue;
        }
        out.push(arg);
        index += 1;
    }
    out
}

#[track_caller]
fn tmux_rimz_argv(command: &[String]) -> Vec<String> {
    assert_eq!(command.len(), 3, "expected run-shell -b <cmd>: {command:?}");
    assert_eq!(&command[..2], ["run-shell", "-b"]);
    let words = parsed(&command[2]);
    assert_eq!(
        &words[..3],
        ["/bin/rimz", "--mux", "tmux"],
        "expected rimz tmux wrapper: {words:?}"
    );
    strip_tmux_room_flags(&words[3..])
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[test]
fn registry_runs_match_tmux_compile() {
    use crate::config::keys::registry::{self, ActionRuns};

    for info in registry::actions() {
        let name = KeyActionName::parse(info.id)
            .unwrap_or_else(|| panic!("registry id not in KeyActionName: {}", info.id));
        let compiled = action_command(
            &KeyAction::Named(name),
            Path::new("/bin/rimz"),
            Some(KeyChord::Ctrl('b')),
        );
        match &info.runs {
            ActionRuns::Rimz(expected) => {
                assert_eq!(
                    tmux_rimz_argv(&compiled),
                    *expected,
                    "{} rimz argv drifted from tmux compile",
                    info.id
                );
            }
            ActionRuns::PaletteTab(mode) => {
                assert_eq!(
                    tmux_rimz_argv(&compiled),
                    mode.command(),
                    "{} palette argv drifted from tmux compile",
                    info.id
                );
            }
            ActionRuns::KeysHelp => {
                assert_eq!(
                    tmux_rimz_argv(&compiled),
                    crate::config::keys::KeyPaletteMode::Keys.command(),
                    "{} palette argv drifted from tmux compile",
                    info.id
                );
            }
            ActionRuns::Mode(mode) => {
                assert_eq!(
                    compiled,
                    words(&["switch-client", "-T", table(*mode)]),
                    "{}",
                    info.id
                );
            }
            ActionRuns::Mux { on_sidebar: None } => {
                assert!(
                    !matches!(
                        compiled[0].as_str(),
                        "run-shell" | "display-popup" | "switch-client"
                    ),
                    "{} expected mux-native compile, got {compiled:?}",
                    info.id
                );
                if compiled[0] == "if-shell" {
                    assert_eq!(
                        compiled[3], "",
                        "{} unexpected on-sidebar action in {compiled:?}",
                        info.id
                    );
                }
            }
            ActionRuns::Mux {
                on_sidebar: Some(expected),
            } => {
                assert_eq!(compiled[0], "if-shell", "{}", info.id);
                let on_sidebar = parsed(&compiled[3]);
                assert_eq!(
                    tmux_rimz_argv(&on_sidebar),
                    *expected,
                    "{} on_sidebar argv drifted from tmux compile",
                    info.id
                );
                let normal_branch = parsed(&compiled[4]);
                assert_ne!(normal_branch[0], "run-shell", "{}", info.id);
            }
            ActionRuns::Custom(_) => panic!("static registry must not hold Custom: {}", info.id),
        }
    }
}

#[test]
fn prefix_question_mark_opens_palette_keys_and_no_bundled_bind_runs_keys_wait() {
    for keymap in ["rimz", "tmux", "zellij", "vim"] {
        let cmds = commands(
            &format!("[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"),
            "",
            None,
        );
        for cmd in &cmds {
            assert!(
                !cmd.iter().any(|word| word.contains("--wait")),
                "{keymap} must not bind keys --wait: {cmd:?}"
            );
        }
        let help = bind(&cmds, "rimz-prefix", "?");
        assert_eq!(&help[..2], ["run-shell", "-b"], "{keymap}");
        assert_eq!(
            parsed(&help[2]),
            words(&[
                "/bin/rimz",
                "--mux",
                "tmux",
                "palette",
                "--popup",
                "--mode",
                "keys",
                "--client",
                "#{client_name}",
                "--from-pane",
                "tmux:#{pane_id}",
                "--session-name",
                "#{session_name}",
            ]),
            "{keymap}"
        );
    }
}
