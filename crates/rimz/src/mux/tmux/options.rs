//! tmux room options and sidebar-pane classification.

use std::collections::BTreeSet;
use std::num::NonZeroU16;
use std::path::Path;

use crate::config::{ThemeConfig, TmuxConfig, TmuxExtendedKeysFormat, TmuxPaneBorderStatus};
use crate::ids::MuxName;
use crate::mux::{SidebarPaneOptions, sidebar_serve_args};
use crate::pane::SIDEBAR_CHROME_TITLE;
use crate::theme::{Palette, Tone, resolve_provider_brand};

pub(super) const SIDEBAR_WIDTH_OPTION: &str = "@rimz_sidebar_cols";
pub(super) const RIMZ_TITLE_OPTION: &str = "@rimz_title";
pub(super) const RIMZ_ORIGIN_OPTION: &str = "@rimz_origin";
pub(super) const RIMZ_TITLE_LEAD_OPTION: &str = "@rimz_title_lead";
pub(super) const RIMZ_TITLE_REST_OPTION: &str = "@rimz_title_rest";
pub(super) const RIMZ_TAB_BASE_OPTION: &str = "@rimz_tab_base";
pub(super) const RIMZ_TAB_FOUNDERS_OPTION: &str = "@rimz_tab_founders";

pub(super) fn stack_hook_commands() -> Vec<Vec<String>> {
    // The inner pane loop reads the active pane's stack in the same window,
    // so moving focus in one stack never clears another stack's open flag.
    let same_stack = "#{==:#{@rimz_stack},#{P:#{?pane_active,#{@rimz_stack},}}}";
    let focus = format!(
        "if-shell -F '#{{&&:#{{@rimz_stack}},#{{!=:#{{pane_floating_flag}},1}}}}' {{ \
         run-shell -C '#{{P:#{{?#{{&&:#{{@rimz_stack}},{same_stack}}},set-option -pu -t #{{pane_id}} @rimz_stack_open ; ,}}}}\
         set-option -p -t #{{pane_id}} @rimz_stack_open 1 ; \
         #{{?#{{&&:#{{!=:#{{window_zoomed_flag}},1}},#{{!=:#{{P:#{{?#{{&&:{same_stack},#{{!=:#{{pane_active}},1}}}},1,}}}},}}}},resize-pane -t #{{pane_id}} -y #{{window_height}},}}' }}"
    );
    let restore = concat!(
        "if-shell -F '#{&&:#{!=:#{window_zoomed_flag},1},#{!=:#{P:#{?#{&&:#{@rimz_stack},#{!=:#{@rimz_stack_open},1}},1,}},}}' { ",
        "run-shell -C '#{P:#{?#{&&:#{@rimz_stack},#{&&:#{==:#{@rimz_stack_open},1},#{!=:#{pane_floating_flag},1}}},resize-pane -t #{pane_id} -y #{window_height} ; ,}}' }",
    );
    [
        ("window-pane-changed[240]", focus),
        ("window-layout-changed[240]", restore.to_owned()),
    ]
    .into_iter()
    .map(|(event, body)| vec!["set-hook".into(), "-g".into(), event.into(), body])
    .collect()
}

pub(super) fn spawn_command_is_sidebar_serve(spawn: &str) -> bool {
    // tmux quotes a single shell-command argument as a whole. Decode that
    // layer so a hook-born sidebar is chrome before it publishes its title.
    shlex::split(spawn)
        .and_then(|argv| match argv.as_slice() {
            [command] => shlex::split(command),
            _ => Some(argv),
        })
        .is_some_and(|argv| {
            argv.get(1).is_some_and(|arg| arg == "sidebar")
                && argv.get(2).is_some_and(|arg| arg == "serve")
        })
}

/// The `rimz sidebar serve …` argv a tmux sidebar pane runs. Shared by every
/// site that creates one (the pristine-birth `respawn-pane`, the
/// non-destructive open split, the `after-new-window` hook, and the reconcile
/// re-dock) so they cannot drift.
pub(super) fn sidebar_serve_command(opts: &SidebarPaneOptions) -> Vec<String> {
    let mut command = vec![opts.rimz_bin.to_string_lossy().into_owned()];
    command.extend(sidebar_serve_args(MuxName::Tmux, opts));
    command
}

/// Fresh tmux birth path: repurpose the session's pristine first pane as the
/// sidebar, then create the work shell to its right at its final width.
pub(super) fn birth_split_commands(
    sidebar_pane: &str,
    sidebar_cols: NonZeroU16,
    window_width: u64,
    cwd: &Path,
    sidebar_argv: &[String],
) -> Vec<Vec<String>> {
    let shell_width = window_width
        .saturating_sub(u64::from(sidebar_cols.get()) + 1)
        .max(1);
    let mut respawn = vec![
        "respawn-pane".to_owned(),
        "-k".to_owned(),
        "-t".to_owned(),
        sidebar_pane.to_owned(),
    ];
    respawn.extend(sidebar_argv.iter().cloned());
    let split = vec![
        "split-window".to_owned(),
        "-h".to_owned(),
        "-l".to_owned(),
        shell_width.to_string(),
        "-t".to_owned(),
        sidebar_pane.to_owned(),
        "-c".to_owned(),
        cwd.to_string_lossy().into_owned(),
    ];
    vec![respawn, split]
}

/// The session-scoped hook that docks the sidebar into every tmux window opened
/// after birth. Shared by launch and reconcile so the template cannot drift.
pub(super) fn after_new_window_hook_set_cmd(opts: &SidebarPaneOptions) -> Vec<String> {
    let serve = sidebar_serve_command(opts).join(" ");
    let split = format!(
        "split-window -h -b -d -c '#{{session_path}}' -l '#{{{SIDEBAR_WIDTH_OPTION}}}' '{serve}'"
    );
    // The hook body is one tmux command string rather than argv, so an argument
    // carrying a space or a `#{…}` reference is quoted on the way in.
    let mut hook_commands: Vec<String> = tmux_window_options(&opts.config.tmux, &opts.config.theme)
        .into_iter()
        .map(|(key, value)| {
            window_option_argv(key, value.as_deref(), None)
                .into_iter()
                .map(|arg| match arg.contains([' ', '#']) {
                    true => format!("'{arg}'"),
                    false => arg,
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    hook_commands.push(split);
    // A plain default-shell tab has an empty `pane_start_command`: tmux births
    // it full width, then the sidebar split above shrinks it after zsh can draw
    // a prompt and surface PROMPT_SP's `%` marker. Respawn only that plain work
    // pane as a fresh shell at the post-split width. Explicit-command windows
    // keep their process and layout.
    let shell = crate::proc::user_shell_program();
    hook_commands.push(format!(
        "if-shell -F '#{{pane_start_command}}' '' 'respawn-pane -k \"{shell}\"'"
    ));
    vec![
        "set-hook".to_owned(),
        "-t".to_owned(),
        opts.session_name.clone(),
        "after-new-window".to_owned(),
        hook_commands.join(" ; "),
    ]
}

/// Set the live absolute-column target consumed by the `after-new-window`
/// hook. Keeping the mutable width in a session option lets renderer target
/// recording refresh future births without reconstructing its command.
pub(super) fn sidebar_width_option_set_cmd(
    session: &str,
    cols: std::num::NonZeroU16,
) -> Vec<String> {
    vec![
        "set-option".to_owned(),
        "-t".to_owned(),
        session.to_owned(),
        SIDEBAR_WIDTH_OPTION.to_owned(),
        cols.to_string(),
    ]
}

/// The same write for a session that may already carry a recorded width: `-o`
/// refuses to replace a set option, and `-q` silences that refusal so the
/// commands batched after it still run.
pub(super) fn sidebar_width_option_seed_cmd(session: &str, cols: NonZeroU16) -> Vec<String> {
    let mut argv = sidebar_width_option_set_cmd(session, cols);
    argv.insert(1, "-oq".to_owned());
    argv
}

/// One-shot hook for pristine tmux birth. The first real client attach respawns
/// the birth work shell so its first prompt lands after the attach resize
/// settles, then removes the hook. Control-mode clients only carry presence
/// wakeups, so they leave the one-shot armed for the user's first pty attach.
pub(super) fn birth_shell_cleanup_hook_set_cmd(session: &str, work_pane: &str) -> Vec<String> {
    let body = format!(
        "if-shell -F '#{{client_control_mode}}' '' \
         'respawn-pane -k -t {work_pane} ; set-hook -u client-attached'"
    );
    vec![
        "set-hook".to_owned(),
        "-t".to_owned(),
        session.to_owned(),
        "client-attached".to_owned(),
        body,
    ]
}

pub(super) fn tmux_bool(value: bool) -> String {
    if value { "on" } else { "off" }.to_owned()
}

pub(super) fn tmux_server_options(config: &TmuxConfig) -> Vec<(&'static str, String)> {
    let mut opts = vec![
        ("focus-events", tmux_bool(config.focus_events)),
        ("set-clipboard", config.set_clipboard.as_str().to_owned()),
        ("extended-keys", tmux_bool(config.extended_keys)),
        (
            "extended-keys-format",
            config.extended_keys_format.as_str().to_owned(),
        ),
    ];
    if config.escape_time_ms <= TmuxConfig::INT_MAX {
        opts.push(("escape-time", config.escape_time_ms.to_string()));
    }
    if config.extended_keys {
        // tmux accepts `ESC[27;1u` as Escape but leaks Ghostty's bare
        // `ESC[27u`; name that sequence so the root binding can normalize it.
        opts.push(("user-keys[240]", "\u{1b}[27u".to_owned()));
    }
    opts
}

/// Idempotent `terminal-features` writes plus repair commands for entries
/// leaked by RimZ's former append path.
pub(super) fn tmux_terminal_features_commands(
    config: &TmuxConfig,
    current: &[(u32, String)],
) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = current
        .iter()
        .filter(|(index, value)| {
            !matches!(index, 240..=242)
                && matches!(value.as_str(), "*:sync" | "*:extkeys" | "*:hyperlinks")
        })
        .map(|(index, _)| {
            vec![
                "set-option".to_owned(),
                "-su".to_owned(),
                format!("terminal-features[{index}]"),
            ]
        })
        .collect();
    // Fixed high indices keep repeated writes idempotent and clear of the
    // user's entries, matching the `user-keys[240]` convention above.
    commands.push(vec![
        "set-option".to_owned(),
        "-s".to_owned(),
        "terminal-features[240]".to_owned(),
        "*:sync".to_owned(),
    ]);
    commands.push(if config.extended_keys {
        vec![
            "set-option".to_owned(),
            "-s".to_owned(),
            "terminal-features[241]".to_owned(),
            "*:extkeys".to_owned(),
        ]
    } else {
        vec![
            "set-option".to_owned(),
            "-su".to_owned(),
            "terminal-features[241]".to_owned(),
        ]
    });
    commands.push(vec![
        "set-option".to_owned(),
        "-s".to_owned(),
        "terminal-features[242]".to_owned(),
        "*:hyperlinks".to_owned(),
    ]);
    commands
}

pub(super) fn tmux_extended_key_bindings(config: &TmuxConfig) -> Vec<Vec<String>> {
    if !config.extended_keys {
        return Vec::new();
    }

    let (shift_enter, alt_enter) = match config.extended_keys_format {
        TmuxExtendedKeysFormat::CsiU => ("[13;2u", "[13;3u"),
        TmuxExtendedKeysFormat::Xterm => ("[27;2;13~", "[27;3;13~"),
    };

    let mut bindings: Vec<Vec<String>> = [("S-Enter", shift_enter), ("M-Enter", alt_enter)]
        .into_iter()
        .map(|(key, sequence)| {
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                key.to_owned(),
                "send-keys".to_owned(),
                "Escape".to_owned(),
                sequence.to_owned(),
            ]
        })
        .collect();
    // Copy mode leaves User240 unbound, so tmux falls back to this root binding,
    // and a key-named `send-keys Escape` runs the mode table's own Escape binding.
    bindings.push(vec![
        "bind-key".to_owned(),
        "-n".to_owned(),
        "User240".to_owned(),
        "send-keys".to_owned(),
        "Escape".to_owned(),
    ]);
    bindings
}

pub(super) fn tmux_session_options(config: &TmuxConfig) -> Vec<(&'static str, String)> {
    let mut opts = vec![("mouse", tmux_bool(config.mouse))];
    if config.history_limit <= TmuxConfig::INT_MAX {
        opts.push(("history-limit", config.history_limit.to_string()));
    }
    opts.extend([
        ("renumber-windows", tmux_bool(config.renumber_windows)),
        ("set-titles", "on".to_owned()),
        (
            "set-titles-string",
            "#S | #{?#{@rimz_title},#{@rimz_title},#{pane_current_command}}".to_owned(),
        ),
    ]);
    opts
}

fn border_tone(tone: Tone) -> String {
    match tone {
        Tone::Indexed(index) => format!("#[fg=colour{index}]"),
        Tone::Rgb(red, green, blue) => format!("#[fg=#{red:02x}{green:02x}{blue:02x}]"),
    }
}

fn pane_border_format(theme: &ThemeConfig) -> String {
    let palette = Palette::resolve(theme, theme.effective_theme_mode().depth(true));
    let muted = border_tone(palette.muted);
    let mut title_style = border_tone(palette.body);
    let kinds: BTreeSet<_> = crate::agents::registry::known_kinds()
        .map(str::to_owned)
        .chain(theme.providers.keys().cloned())
        .filter(|kind| crate::agents::plugins::valid_kind(kind))
        .collect();
    for kind in kinds {
        let brand = border_tone(resolve_provider_brand(&kind, &theme.providers).tone(&palette));
        title_style = format!("#{{?#{{==:#{{@rimz_kind}},{kind}}},{brand},{title_style}}}");
    }
    let origin_style = [
        "#{?#{==:#{@rimz_origin},team},",
        &border_tone(palette.meta),
        ",#{?#{==:#{@rimz_origin},automation},",
        &border_tone(palette.accent),
        ",",
        &border_tone(palette.body),
        "}}",
    ]
    .concat();
    let title = [
        "#{?#{@rimz_origin},",
        &origin_style,
        " #{@rimz_title_lead},}",
        &title_style,
        "#{?#{@rimz_origin},#{@rimz_title_rest}, #{@rimz_title}} ",
    ]
    .concat();
    [
        "#{?#{==:#{pane_title},",
        SIDEBAR_CHROME_TITLE,
        "},,#{?#{@rimz_title},",
        &title,
        ",",
        &muted,
        " #{pane_current_command} }}",
    ]
    .concat()
}

/// Every owned window key; `None` restores inheritance from the global option.
/// One `set-window-option` argv for an owned window key: the value, or `-u` to
/// hand the key back to the user's `~/.tmux.conf`. A `target` is spelled only by
/// a caller addressing a window by id; the `after-new-window` hook runs inside
/// the window it configures. Apply and hook render through this one function so
/// a key needing a different flag cannot be fixed in one and missed in the other.
pub(super) fn window_option_argv(
    key: &str,
    value: Option<&str>,
    target: Option<&str>,
) -> Vec<String> {
    let mut argv = vec!["set-window-option".to_owned()];
    if value.is_none() {
        argv.push("-u".to_owned());
    }
    if let Some(target) = target {
        argv.extend(["-t".to_owned(), target.to_owned()]);
    }
    argv.push(key.to_owned());
    argv.extend(value.map(str::to_owned));
    argv
}

pub(super) fn tmux_window_options(
    config: &TmuxConfig,
    theme: &ThemeConfig,
) -> Vec<(&'static str, Option<String>)> {
    let mut options = vec![
        (
            "allow-passthrough",
            Some(tmux_bool(config.allow_passthrough)),
        ),
        (
            "aggressive-resize",
            Some(tmux_bool(config.aggressive_resize)),
        ),
    ];
    if config.pane_border_status != TmuxPaneBorderStatus::Inherit {
        options.extend([
            (
                "pane-border-status",
                Some(config.pane_border_status.as_str().to_owned()),
            ),
            ("pane-border-format", Some(pane_border_format(theme))),
            ("@rimz_borders", Some("1".into())),
        ]);
    }
    options.push((
        "pane-border-lines",
        config
            .pane_border_lines
            .map(|lines| lines.as_str().to_owned()),
    ));
    options
}

#[cfg(test)]
mod tests {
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
                            .filter(|(key, _)| {
                                key.starts_with("pane-border") || key.starts_with('@')
                            })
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
            "rimz-stub sidebar serve",
            "",
            "rimz",
            "rimz sidebar",
            "rimz sidebar snapshot",
            "rimz loop watch --hold",
            "rimz codex app-server serve",
            "'rimz sidebar serve",
            "\"'rimz sidebar serve\"",
        ];
        assert_eq!(
            commands.map(spawn_command_is_sidebar_serve),
            [
                true, true, true, false, false, false, false, false, false, false, false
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
        let command = sidebar_serve_command(&sidebar_opts(Some(75)));
        assert_eq!(
            &command[command.len() - 2..],
            ["--refresh-ms".to_owned(), "75".to_owned()],
        );

        let without = sidebar_serve_command(&sidebar_opts(None));
        assert!(
            !without.iter().any(|arg| arg == "--refresh-ms"),
            "default launch leaves refresh cadence config-driven: {without:?}",
        );
    }

    #[test]
    fn birth_split_respawns_sidebar_then_splits_work_shell_at_final_width() {
        let sidebar_argv = sidebar_serve_command(&sidebar_opts(None));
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
    fn after_new_window_hook_threads_refresh_override_width_option_and_options() {
        let mut opts = sidebar_opts(Some(75));
        let command = after_new_window_hook_set_cmd(&opts);
        let serve = sidebar_serve_command(&opts).join(" ");
        let shell = crate::proc::user_shell_program();

        assert_eq!(
            &command[..4],
            ["set-hook", "-t", "room", "after-new-window"]
        );
        let body = &command[4];
        assert!(
            body.contains("set-window-option pane-border-status top"),
            "{body}"
        );
        assert!(body.contains("set-window-option @rimz_borders 1"), "{body}");
        assert!(body.contains("#{@rimz_title}"), "{body}");
        assert!(
            body.contains(&format!("-l '#{{@rimz_sidebar_cols}}' '{serve}'")),
            "{body}"
        );
        assert!(
            body.contains(&format!("'respawn-pane -k \"{shell}\"'")),
            "{body}"
        );
        opts.config.tmux =
            toml::from_str("pane_border_status = 'inherit'\npane_border_lines = 'heavy'").unwrap();
        let body = &after_new_window_hook_set_cmd(&opts)[4];
        assert!(
            !body.contains("pane-border-status")
                && !body.contains("pane-border-format")
                && !body.contains("@rimz_borders"),
            "{body}"
        );
        assert!(body.contains("pane-border-lines heavy"), "{body}");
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
        let (format, options): (Vec<_>, Vec<_>) =
            tmux_window_options(&config, &ThemeConfig::default())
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
}
