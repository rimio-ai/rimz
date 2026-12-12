use std::path::{Path, PathBuf};

use super::*;
use crate::config::MultiplexerConfig;
use crate::ids::WorkspaceId;
use crate::mux::SidebarPaneOptions;

#[test]
fn stack_hooks_are_indexed_global_and_guard_zoom_and_floats() {
    let hooks = stack_hook_commands();
    assert_eq!(hooks.len(), 2);
    for (hook, event) in hooks
        .iter()
        .zip(["window-pane-changed[240]", "window-layout-changed[240]"])
    {
        assert_eq!(&hook[..3], ["set-hook", "-g", event]);
        assert!(hook[3].contains("@rimz_stack"));
        assert!(hook[3].contains("window_zoomed_flag"));
        assert!(hook[3].contains("pane_floating_flag"));
    }
    assert!(hooks[0][3].contains("#{==:#{@rimz_stack},#{P:#{?pane_active,#{@rimz_stack},}}}"));
}

#[test]
fn border_modes_own_all_windows_or_leave_them_untouched() {
    let actual: Vec<_> = ["top", "bottom", "off", "inherit"]
        .map(|status| {
            toml::from_str::<TmuxConfig>(&format!("pane_border_status = '{status}'"))
                .ok()
                .map(|config| {
                    tmux_window_options(&config, &ThemeConfig::default())
                        .into_iter()
                        .filter(|(key, _)| *key != "pane-border-lines")
                        .filter(|(key, _)| key.starts_with("pane-border") || key.starts_with('@'))
                        .collect::<Vec<_>>()
                })
        })
        .into();
    let format = actual[0]
        .as_ref()
        .unwrap()
        .iter()
        .find(|(key, _)| *key == "pane-border-format")
        .unwrap()
        .1
        .clone();
    let expected = ["top", "bottom", "off"]
        .map(|status| {
            Some(vec![
                ("pane-border-status", Some(status.into())),
                ("pane-border-format", format.clone()),
                ("@rimz_borders", Some("1".into())),
            ])
        })
        .into_iter()
        .chain([Some(Vec::new())])
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn border_format_resolves_provider_and_hierarchy_tones() {
    let theme = toml::from_str("muted = '#112233'\nbody = '#445566'").unwrap();
    let format = pane_border_format(&theme);
    assert!(
        format.contains("#{==:#{pane_title},rimz-sidebar},,#{?#{@rimz_title},"),
        "{format}"
    );
    assert!(
        format.contains("#{==:#{@rimz_kind},claude},#[fg=#d97757],"),
        "{format}"
    );
    assert!(format.contains("#[fg=#445566]"), "{format}");
    assert!(
        format.contains(" #{@rimz_title}} ,#[fg=#112233] #{pane_current_command} "),
        "{format}"
    );
}

#[test]
fn border_format_colors_origin_leads_separately_from_the_provider() {
    let theme = toml::from_str("meta = '#aabbcc'\naccent = '#778899'").unwrap();
    let format = pane_border_format(&theme);
    assert_eq!(
        format.matches("#{==:#{@rimz_kind},claude}").count(),
        1,
        "{format}"
    );
    assert!(
        format.contains("#{==:#{@rimz_origin},team},#[fg=#aabbcc]"),
        "{format}"
    );
    assert!(
        format.contains("#{==:#{@rimz_origin},automation},#[fg=#778899]"),
        "{format}"
    );
    assert!(format.contains(" #{@rimz_title_lead}"), "{format}");
    assert!(
        format.contains("#{?#{@rimz_origin},#{@rimz_title_rest}, #{@rimz_title}} "),
        "{format}"
    );
    assert!(
        format.contains("#{==:#{@rimz_kind},claude},#[fg=#d97757]"),
        "{format}"
    );
}

#[test]
fn border_format_respects_indexed_mode() {
    let theme = ThemeConfig {
        mode: crate::config::ThemeMode::Indexed,
        ..Default::default()
    };
    let format = pane_border_format(&theme);
    assert!(
        format.contains("#{==:#{@rimz_kind},claude},#[fg=colour"),
        "{format}"
    );
    assert!(!format.contains("#[fg=#"), "{format}");
    for origin in ["team", "automation"] {
        assert!(
            format.contains(&format!("#{{==:#{{@rimz_origin}},{origin}}},#[fg=colour")),
            "{format}"
        );
    }
}

#[test]
fn border_format_filters_provider_keys_and_includes_custom_kinds() {
    let theme = toml::from_str(
        "[providers.custom-provider]\ncolor = '#123456'\n[providers.'bad,kind']\ncolor = 42",
    )
    .unwrap();
    let format = pane_border_format(&theme);
    assert_eq!(
        [
            format.contains("#{==:#{@rimz_kind},custom-provider},#[fg=#123456],"),
            format.contains("bad,kind"),
            format.contains('\'')
        ],
        [true, false, false],
        "{format}",
    );
}

#[test]
fn spawn_command_recognizes_sidebar_serve_before_title() {
    let commands = [
        "\"/home/u/.rimz/ws/room/rimz sidebar serve --mux tmux\"",
        "/home/u/.rimz/ws/room/rimz sidebar serve --mux tmux",
        "\"/tmp/my dir/rimz\" sidebar serve --mux tmux",
        "\"/tmp/dir space'q\\\"d\\$x#h/my'rimz\" sidebar serve --mux tmux",
        "/tmp/my\\\\bin sidebar serve --mux tmux",
        "\"/tmp/my \\\\bin\" sidebar serve --mux tmux",
        "\"/tmp/my'bin\" sidebar serve --mux tmux",
        "'/tmp/my\"bin' sidebar serve --mux tmux",
        "\"/tmp/my\\$bin\" sidebar serve --mux tmux",
        "\"/tmp/my#bin\" sidebar serve --mux tmux",
        "rimz-stub sidebar serve",
        "",
        "rimz",
        "rimz sidebar",
        "rimz sidebar snapshot",
        "rimz loop watch",
        "rimz codex app-server serve",
        "'rimz sidebar serve",
        "\"'rimz sidebar serve\"",
    ];
    assert_eq!(
        commands.map(spawn_command_is_sidebar_serve),
        [
            true, true, true, true, true, true, true, true, true, true, true, false, false, false,
            false, false, false, false, false,
        ],
    );
}

fn sidebar_opts(refresh_ms: Option<u16>) -> SidebarPaneOptions {
    SidebarPaneOptions {
        runtime: crate::disk::paths::RuntimePaths::under(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-tmux-refresh")),
            tempfile::tempdir().expect("runtime root").path(),
        )
        .expect("runtime paths"),
        session_name: "room".to_owned(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/tmp/rimz-tmux-refresh")),
        project_root: PathBuf::from("/tmp/rimz-tmux-refresh"),
        extra_env: Default::default(),
        cwd: PathBuf::from("/tmp/rimz-tmux-refresh"),
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(72).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: PathBuf::from("/usr/bin/rimz"),
        pristine_birth: false,
        config: MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms,
    }
}

#[test]
fn sidebar_command_threads_refresh_override() {
    let command = sidebar_serve_argv(MuxName::Tmux, &sidebar_opts(Some(75)));
    assert_eq!(
        &command[command.len() - 2..],
        ["--refresh-ms".to_owned(), "75".to_owned()],
    );

    let without = sidebar_serve_argv(MuxName::Tmux, &sidebar_opts(None));
    assert!(
        !without.iter().any(|arg| arg == "--refresh-ms"),
        "default launch leaves refresh cadence config-driven: {without:?}",
    );
}

#[test]
fn birth_split_respawns_sidebar_then_splits_work_shell_at_final_width() {
    let sidebar_argv = sidebar_serve_argv(MuxName::Tmux, &sidebar_opts(None));
    let commands = birth_split_commands(
        "%0",
        NonZeroU16::new(24).expect("nonzero"),
        100,
        Path::new("/tmp/rimz-tmux-refresh"),
        &sidebar_argv,
    );

    let mut expected_respawn = vec![
        "respawn-pane".to_owned(),
        "-k".to_owned(),
        "-t".to_owned(),
        "%0".to_owned(),
    ];
    expected_respawn.extend(sidebar_argv);
    assert_eq!(
        commands,
        vec![
            expected_respawn,
            vec![
                "split-window".to_owned(),
                "-h".to_owned(),
                "-l".to_owned(),
                "75".to_owned(),
                "-t".to_owned(),
                "%0".to_owned(),
                "-c".to_owned(),
                "/tmp/rimz-tmux-refresh".to_owned(),
            ],
        ],
    );
}

#[test]
fn birth_split_clamps_work_shell_width_to_one_column() {
    let commands = birth_split_commands(
        "%0",
        NonZeroU16::new(24).expect("nonzero"),
        20,
        Path::new("/tmp/rimz-tmux-refresh"),
        &["rimz".to_owned()],
    );

    assert_eq!(commands[1][3], "1");
}

#[test]
fn birth_split_escapes_format_prefix_in_cwd() {
    let commands = birth_split_commands(
        "%0",
        NonZeroU16::new(24).expect("nonzero"),
        100,
        Path::new("/tmp/proj#h/work"),
        &["rimz".to_owned()],
    );

    assert_eq!(commands[1][6], "-c");
    assert_eq!(commands[1][7], "/tmp/proj##h/work");
}

fn split_hook_commands(body: &str) -> Vec<Vec<String>> {
    shlex::split(body)
        .unwrap_or_else(|| panic!("invalid hook quoting: {body}"))
        .split(|word| word == ";")
        .map(|cmd| cmd.to_vec())
        .collect()
}

#[test]
fn after_new_window_hook_threads_refresh_override_width_option_and_options() {
    let mut opts = sidebar_opts(Some(75));
    let command = after_new_window_hook_set_cmd(&opts);
    let serve = sidebar_serve_argv(MuxName::Tmux, &opts);
    let shell = crate::proc::user_shell_program();

    assert_eq!(
        &command[..4],
        ["set-hook", "-t", "room", "after-new-window"]
    );
    let commands = split_hook_commands(&command[4]);
    assert!(
        commands.contains(&vec![
            "set-window-option".to_owned(),
            "pane-border-status".to_owned(),
            "top".to_owned(),
        ]),
        "{commands:?}"
    );
    assert!(
        commands.contains(&vec![
            "set-window-option".to_owned(),
            "@rimz_borders".to_owned(),
            "1".to_owned(),
        ]),
        "{commands:?}"
    );
    assert!(
        commands.iter().any(
            |cmd| cmd.first().map(String::as_str) == Some("set-window-option")
                && cmd.get(1).map(String::as_str) == Some("pane-border-format")
                && cmd.get(2).is_some_and(|v| v.contains("#{@rimz_title}"))
        ),
        "{commands:?}"
    );
    let mut expected_split = vec![
        "split-window".to_owned(),
        "-h".to_owned(),
        "-b".to_owned(),
        "-d".to_owned(),
        "-c".to_owned(),
        "#{session_path}".to_owned(),
        "-l".to_owned(),
        "#{@rimz_sidebar_cols}".to_owned(),
    ];
    expected_split.extend(serve);
    assert!(commands.contains(&expected_split), "{commands:?}");
    let if_shell = commands
        .iter()
        .find(|cmd| cmd.first().map(String::as_str) == Some("if-shell"))
        .expect("if-shell respawn command");
    assert_eq!(
        &if_shell[..4],
        ["if-shell", "-F", "#{pane_start_command}", ""]
    );
    let respawn = shlex::split(&if_shell[4]).expect("valid respawn quoting");
    assert_eq!(&respawn[..2], ["respawn-pane", "-k"]);
    assert_eq!(shlex::split(&respawn[2]).expect("shell argv"), vec![shell]);

    opts.config.tmux =
        toml::from_str("pane_border_status = 'inherit'\npane_border_lines = 'heavy'").unwrap();
    let commands = split_hook_commands(&after_new_window_hook_set_cmd(&opts)[4]);
    assert!(
        !commands.iter().flatten().any(|word| matches!(
            word.as_str(),
            "pane-border-status" | "pane-border-format" | "@rimz_borders"
        )),
        "{commands:?}"
    );
    assert!(
        commands.contains(&vec![
            "set-window-option".to_owned(),
            "pane-border-lines".to_owned(),
            "heavy".to_owned(),
        ]),
        "{commands:?}"
    );
}

#[test]
fn after_new_window_hook_quotes_sidebar_argv_and_shell_paths() {
    let mut opts = sidebar_opts(None);
    opts.rimz_bin = PathBuf::from("/tmp/dir space'q\"d$x#h;s/my'rimz");
    let shell = "/tmp/dir space'q\"d$x#h;s/my'sh";
    let commands = split_hook_commands(&after_new_window_hook_set_cmd_with_shell(&opts, shell)[4]);

    let split = commands
        .iter()
        .find(|cmd| cmd.first().map(String::as_str) == Some("split-window"))
        .expect("split-window command");
    let mut expected_split = vec![
        "split-window".to_owned(),
        "-h".to_owned(),
        "-b".to_owned(),
        "-d".to_owned(),
        "-c".to_owned(),
        "#{session_path}".to_owned(),
        "-l".to_owned(),
        "#{@rimz_sidebar_cols}".to_owned(),
    ];
    expected_split.extend(sidebar_serve_argv(MuxName::Tmux, &opts));
    assert_eq!(split, &expected_split);

    let if_shell = commands
        .iter()
        .find(|cmd| cmd.first().map(String::as_str) == Some("if-shell"))
        .expect("if-shell respawn command");
    assert_eq!(
        &if_shell[..4],
        ["if-shell", "-F", "#{pane_start_command}", ""]
    );
    let respawn = shlex::split(&if_shell[4]).expect("valid respawn quoting");
    assert_eq!(&respawn[..2], ["respawn-pane", "-k"]);
    assert_eq!(
        shlex::split(&respawn[2]).expect("shell argv"),
        vec![shell.to_owned()]
    );
}

#[test]
fn sidebar_width_option_sets_absolute_cols() {
    let cols = NonZeroU16::new(36).expect("nonzero");
    assert_eq!(
        sidebar_width_option_set_cmd("room", cols),
        vec!["set-option", "-t", "room", "@rimz_sidebar_cols", "36"],
    );
    assert_eq!(
        sidebar_width_option_seed_cmd("room", cols),
        vec![
            "set-option",
            "-oq",
            "-t",
            "room",
            "@rimz_sidebar_cols",
            "36"
        ],
    );
}

#[test]
fn birth_shell_cleanup_hook_builds_one_shot_guarded_respawn() {
    assert_eq!(
        birth_shell_cleanup_hook_set_cmd("room", "%7"),
        vec![
            "set-hook".to_owned(),
            "-t".to_owned(),
            "room".to_owned(),
            "client-attached".to_owned(),
            "if-shell -F '#{client_control_mode}' '' \
             'respawn-pane -k -t %7 ; set-hook -u client-attached'"
                .to_owned(),
        ],
    );
}

#[test]
fn tmux_options_skip_only_out_of_range_integers() {
    let mut config = TmuxConfig {
        history_limit: u32::MAX,
        escape_time_ms: 3_000_000_000,
        ..Default::default()
    };
    assert!(
        !tmux_session_options(&config)
            .iter()
            .any(|(key, _)| *key == "history-limit"),
        "invalid history-limit must not reach tmux"
    );
    assert!(
        !tmux_server_options(&config)
            .iter()
            .any(|(key, _)| *key == "escape-time"),
        "invalid escape-time must not reach tmux"
    );
    assert!(
        tmux_session_options(&config)
            .iter()
            .any(|(key, _)| *key == "mouse")
    );
    for value in [0, TmuxConfig::INT_MAX] {
        config.history_limit = value;
        config.escape_time_ms = value;
        assert!(tmux_session_options(&config).contains(&("history-limit", value.to_string())));
        assert!(tmux_server_options(&config).contains(&("escape-time", value.to_string())));
    }
}

#[test]
fn tmux_options_render_room_defaults() {
    let config = TmuxConfig::default();
    assert_eq!(
        tmux_server_options(&config),
        vec![
            ("focus-events", "on".to_owned()),
            ("set-clipboard", "on".to_owned()),
            ("extended-keys", "on".to_owned()),
            ("extended-keys-format", "csi-u".to_owned()),
            ("escape-time", "10".to_owned()),
            ("user-keys[240]", "\u{1b}[27u".to_owned()),
        ],
    );
    assert_eq!(
        tmux_terminal_features_commands(&config, &[]),
        vec![
            vec!["set-option", "-s", "terminal-features[240]", "*:sync"],
            vec!["set-option", "-s", "terminal-features[241]", "*:extkeys"],
            vec!["set-option", "-s", "terminal-features[242]", "*:hyperlinks"],
        ],
    );
    assert_eq!(
        tmux_session_options(&config),
        vec![
            ("mouse", "on".to_owned()),
            ("history-limit", "100000".to_owned()),
            ("renumber-windows", "on".to_owned()),
            ("set-titles", "on".to_owned()),
            (
                "set-titles-string",
                "#S | #{?#{@rimz_title},#{@rimz_title},#{pane_current_command}}".to_owned(),
            ),
        ],
    );
    let (format, options): (Vec<_>, Vec<_>) = tmux_window_options(&config, &ThemeConfig::default())
        .into_iter()
        .partition(|(key, _)| *key == "pane-border-format");
    assert!(
        matches!(format.as_slice(), [("pane-border-format", Some(format))] if format.contains(SIDEBAR_CHROME_TITLE))
    );
    assert_eq!(
        options,
        vec![
            ("allow-passthrough", Some("on".to_owned())),
            ("aggressive-resize", Some("on".to_owned())),
            ("pane-border-status", Some("top".to_owned())),
            ("@rimz_borders", Some("1".into())),
            ("pane-border-lines", None),
        ],
    );
    let config = TmuxConfig {
        extended_keys: false,
        ..TmuxConfig::default()
    };
    assert!(
        tmux_server_options(&config)
            .iter()
            .all(|(key, _)| *key != "user-keys[240]"),
    );
    assert_eq!(
        tmux_terminal_features_commands(&config, &[]),
        vec![
            vec!["set-option", "-s", "terminal-features[240]", "*:sync"],
            vec!["set-option", "-su", "terminal-features[241]"],
            vec!["set-option", "-s", "terminal-features[242]", "*:hyperlinks"],
        ],
    );

    let current = vec![
        (2, "xterm*:RGB".to_owned()),
        (8, "*:sync".to_owned()),
        (9, "*:extkeys".to_owned()),
        (10, "*:hyperlinks".to_owned()),
        (240, "*:sync".to_owned()),
        (241, "*:extkeys".to_owned()),
        (242, "*:hyperlinks".to_owned()),
    ];
    assert_eq!(
        tmux_terminal_features_commands(&TmuxConfig::default(), &current),
        vec![
            vec!["set-option", "-su", "terminal-features[8]"],
            vec!["set-option", "-su", "terminal-features[9]"],
            vec!["set-option", "-su", "terminal-features[10]"],
            vec!["set-option", "-s", "terminal-features[240]", "*:sync"],
            vec!["set-option", "-s", "terminal-features[241]", "*:extkeys"],
            vec!["set-option", "-s", "terminal-features[242]", "*:hyperlinks"],
        ],
    );
    assert_eq!(
        tmux_terminal_features_commands(&TmuxConfig::default(), &current[4..]),
        vec![
            vec!["set-option", "-s", "terminal-features[240]", "*:sync"],
            vec!["set-option", "-s", "terminal-features[241]", "*:extkeys"],
            vec!["set-option", "-s", "terminal-features[242]", "*:hyperlinks"],
        ],
    );
}

#[test]
fn tmux_extended_key_bindings_follow_extended_key_format() {
    let csi_u = crate::config::TmuxConfig {
        extended_keys_format: crate::config::TmuxExtendedKeysFormat::CsiU,
        ..Default::default()
    };
    assert_eq!(
        tmux_extended_key_bindings(&csi_u),
        vec![
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                "S-Enter".to_owned(),
                "if-shell".to_owned(),
                "-F".to_owned(),
                "#{pane_in_mode}".to_owned(),
                String::new(),
                "'send-keys' 'Escape' '[13;2u'".to_owned(),
            ],
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                "M-Enter".to_owned(),
                "if-shell".to_owned(),
                "-F".to_owned(),
                "#{pane_in_mode}".to_owned(),
                String::new(),
                "'send-keys' 'Escape' '[13;3u'".to_owned(),
            ],
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                "User240".to_owned(),
                "send-keys".to_owned(),
                "Escape".to_owned(),
            ],
        ],
    );

    let xterm = crate::config::TmuxConfig {
        extended_keys_format: crate::config::TmuxExtendedKeysFormat::Xterm,
        ..Default::default()
    };
    assert_eq!(
        tmux_extended_key_bindings(&xterm),
        vec![
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                "S-Enter".to_owned(),
                "if-shell".to_owned(),
                "-F".to_owned(),
                "#{pane_in_mode}".to_owned(),
                String::new(),
                "'send-keys' 'Escape' '[27;2;13~'".to_owned(),
            ],
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                "M-Enter".to_owned(),
                "if-shell".to_owned(),
                "-F".to_owned(),
                "#{pane_in_mode}".to_owned(),
                String::new(),
                "'send-keys' 'Escape' '[27;3;13~'".to_owned(),
            ],
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                "User240".to_owned(),
                "send-keys".to_owned(),
                "Escape".to_owned(),
            ],
        ],
    );

    let disabled = crate::config::TmuxConfig {
        extended_keys: false,
        ..Default::default()
    };
    assert!(tmux_extended_key_bindings(&disabled).is_empty());
}
