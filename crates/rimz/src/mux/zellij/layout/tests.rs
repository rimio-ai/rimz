use super::*;
use crate::ids::WorkspaceId;
use crate::mux::{PaneCmd, SidebarWidth};

#[test]
fn session_layout_carries_one_resolved_plugin_block_and_omits_unknown_lists() {
    let opts = sidebar_opts("rimz-contract", None, None);
    let mut plugins: kdl::KdlDocument = "zellij:link\nmy_alias cwd=\"/a b\" { setting \"v\"; }\n"
        .parse()
        .unwrap();
    let presence = super::super::tests::support::presence_opts("rimz-contract", "/usr/bin/rimz");
    plugins
        .nodes_mut()
        .push(super::super::presence::presence_plugin_entry(&presence));
    let layout =
        render_session_layout(&opts, None, &[], Some(&plugins), BirthTabOrder::DaemonFirst)
            .unwrap();
    let document: kdl::KdlDocument = layout.parse().expect("whole layout parses as KDL");
    assert_eq!(
        document
            .nodes()
            .iter()
            .filter(|node| node.name().value() == "load_plugins")
            .count(),
        1,
        "{layout}"
    );
    let carried = document.get("load_plugins").unwrap().children().unwrap();
    assert_eq!(carried.nodes().len(), 3);
    assert_eq!(carried.nodes()[0].name().value(), "zellij:link");
    assert_eq!(
        carried.nodes()[1].to_string(),
        plugins.nodes()[1].to_string()
    );
    assert_eq!(
        carried.nodes()[2].name().value(),
        format!("file:{}", presence.wasm.display())
    );
    let unknown =
        render_session_layout(&opts, None, &[], None, BirthTabOrder::DaemonFirst).unwrap();
    assert!(
        unknown
            .parse::<kdl::KdlDocument>()
            .unwrap()
            .get("load_plugins")
            .is_none()
    );
}

fn sidebar_opts(
    session_name: &str,
    refresh_ms: Option<u16>,
    detected_cols: Option<u16>,
) -> SidebarPaneOptions {
    let width = SidebarWidth::default();
    let share = detected_cols.and_then(std::num::NonZeroU16::new).map_or(
        crate::mux::WidthPermille::from_percent(width.percent.resolve(None)),
        |view_cols| {
            let requested_cols = std::num::NonZeroU16::new(
                u16::try_from(width.target_cols(u64::from(view_cols.get()))).expect("test target"),
            )
            .expect("nonzero test target");
            crate::mux::WidthPermille::from_cols(requested_cols, view_cols)
        },
    );
    let target = crate::mux::SidebarTarget {
        share,
        max_cols: width.max_cols,
        pinned: false,
    };
    SidebarPaneOptions {
        runtime: crate::disk::paths::RuntimePaths::under(
            WorkspaceId::from_project_root(Path::new("/proj/root")),
            tempfile::tempdir().expect("runtime root").path(),
        )
        .expect("runtime paths"),
        session_name: session_name.to_owned(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/proj/root")),
        project_root: PathBuf::from("/proj/root"),
        extra_env: Default::default(),
        cwd: PathBuf::from("/proj/worktree"),
        target,
        max_percent: width.max_percent,
        detected_view_size: detected_cols.map(|cols| (cols, 80)),
        rimz_bin: PathBuf::from("/usr/bin/rimz"),
        pristine_birth: false,
        config: crate::config::MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms,
    }
}

fn host(argv: &[&str], cwd: &str) -> HostPane {
    HostPane {
        argv: argv.iter().map(|arg| arg.to_string()).collect(),
        cwd: PathBuf::from(cwd),
    }
}

fn stats_host() -> HostPane {
    host(&["/usr/bin/rimz", "stats", "--refresh"], "/proj/worktree")
}

fn background_view_opts(hosts: Vec<HostPane>) -> BackgroundViewOptions {
    BackgroundViewOptions {
        view: DaemonView {
            name: "rimzd".to_owned(),
            content: vec![stats_host()],
            hosts,
            loop_panel: host(
                &["/usr/bin/rimz", "loop", "watch", "--hold"],
                "/proj/worktree",
            ),
        },
        sidebar: sidebar_opts("rimz-bg", None, None),
    }
}

fn daemon_view(hosts: Vec<HostPane>) -> DaemonView {
    DaemonView {
        name: "rimzd".to_owned(),
        content: vec![stats_host()],
        hosts,
        loop_panel: host(
            &["/usr/bin/rimz", "loop", "watch", "--hold"],
            "/proj/worktree",
        ),
    }
}

fn layout_column(panes: &[&[&str]], stacked: bool) -> crate::mux::LayoutColumn {
    crate::mux::LayoutColumn {
        panes: panes
            .iter()
            .map(|argv| PaneCmd {
                argv: argv.iter().map(|arg| arg.to_string()).collect(),
                name: None,
            })
            .collect(),
        stacked,
    }
}

fn pane_header_before<'a>(layout: &'a str, needle: &str) -> &'a str {
    let args_at = layout.find(needle).expect("pane args present");
    let pane_at = layout[..args_at].rfind("pane").expect("pane header");
    &layout[pane_at..args_at]
}

fn assert_sidebar_sizes_are_percent(layout: &str) {
    let sidebar_headers = layout
        .lines()
        .filter(|line| line.contains(r#"name="rimz-sidebar""#))
        .collect::<Vec<_>>();
    assert!(
        !sidebar_headers.is_empty(),
        "layout carries a sidebar:\n{layout}"
    );
    for header in sidebar_headers {
        assert!(
            header.contains(r#"pane size=""#) && header.contains(r#"%" name="rimz-sidebar""#),
            "fixed-size Zellij sidebars are resize-pinned; use percentage spelling:\n{layout}",
        );
    }
}

fn assert_work_area_template(layout: &str, visible_compact_bars: usize, focused: usize) {
    assert!(layout.contains("compact-bar"), "{layout}");
    assert!(
        !layout.contains("swap_tiled_layout"),
        "RimZ must leave Zellij's native focused-pane split path unobstructed:\n{layout}",
    );
    assert_eq!(layout.matches("focus=true").count(), focused, "{layout}");
    assert_eq!(
        layout
            .matches(r#"plugin location="zellij:compact-bar""#)
            .count(),
        visible_compact_bars,
        "every visible tab/template carries compact-bar:\n{layout}",
    );
}

fn assert_undocked_work_area_template(layout: &str, visible_compact_bars: usize, focused: usize) {
    assert!(layout.contains("compact-bar"), "{layout}");
    assert!(
        !layout.contains("swap_tiled_layout"),
        "undocked layouts must not reintroduce a swap layout:\n{layout}",
    );
    assert_eq!(layout.matches("focus=true").count(), focused, "{layout}");
    assert_eq!(
        layout
            .matches(r#"plugin location="zellij:compact-bar""#)
            .count(),
        visible_compact_bars,
        "every visible tab/template carries compact-bar:\n{layout}",
    );
}

fn resume_tab(label: &str, panes: &[&[&str]], cwd: &str) -> ResumeTab {
    resume_tab_with_columns(label, &[panes], cwd)
}

fn resume_tab_with_columns(label: &str, columns: &[&[&[&str]]], cwd: &str) -> ResumeTab {
    ResumeTab {
        label: label.to_owned(),
        cwd: PathBuf::from(cwd),
        env: std::collections::BTreeMap::new(),
        layout: crate::mux::LayoutPanes {
            columns: columns
                .iter()
                .map(|column| crate::mux::LayoutColumn {
                    panes: column
                        .iter()
                        .map(|argv| crate::mux::PaneCmd {
                            argv: argv.iter().map(|arg| arg.to_string()).collect(),
                            name: None,
                        })
                        .collect(),
                    stacked: false,
                })
                .collect(),
            focused_pane: 0,
        },
    }
}

#[test]
fn session_layout_renders_terminal_template_bar_and_runtime_args() {
    let layout = render_session_layout(
        &sidebar_opts("rimz-contract", Some(50), None),
        None,
        &[],
        None,
        BirthTabOrder::DaemonFirst,
    )
    .unwrap();
    assert_work_area_template(&layout, 2, 3);
    let shell = crate::proc::shell_pane_name();
    assert_eq!(
        layout
            .matches(&format!(r#"pane focus=true name="{shell}""#))
            .count(),
        2,
        "the birth pane and new-tab template have stable shell titles:\n{layout}",
    );
    assert!(layout.contains("tab focus=true"), "{layout}");
    assert!(!layout.contains("default_tab_template"), "{layout}");
    assert!(layout.contains("start_suspended false"), "{layout}");
    assert!(!layout.contains("start_suspended true"), "{layout}");
    assert!(layout.contains(r#""--refresh-ms" "50""#), "{layout}");
    assert!(layout.contains("session_serialization false"), "{layout}");
    assert!(layout.contains("disable_session_metadata true"), "{layout}");
    assert!(layout.contains("stacked_pane_list false"), "{layout}");
    assert!(layout.contains("serialize_pane_viewport false"), "{layout}");
    for style in [
        crate::config::RoomStyle::Native,
        crate::config::RoomStyle::Rimz,
    ] {
        let mut machine = crate::config::MachineConfig::default();
        machine.room.style = style;
        let mut opts = sidebar_opts("rimz-contract", None, None);
        opts.config = crate::config::MultiplexerConfig::from(&machine);
        let layout =
            render_session_layout(&opts, None, &[], None, BirthTabOrder::DaemonFirst).unwrap();
        let document: kdl::KdlDocument = layout.parse().expect("whole layout parses as KDL");
        assert_eq!(
            document
                .get_arg("default_mode")
                .and_then(kdl::KdlValue::as_string),
            Some("locked"),
            "{style:?} room is born with every client starting locked:\n{layout}"
        );
    }
}

fn status_bar_layouts(mode: crate::config::MuxStatusBar) -> [String; 4] {
    let mut background = background_view_opts(vec![stats_host()]);
    background.sidebar.config.status_bar = mode;
    let session = render_session_layout(
        &background.sidebar,
        Some(&background.view),
        &[resume_tab("#test", &[&["sleep", "600"]], "/proj/root")],
        None,
        BirthTabOrder::DaemonFirst,
    )
    .unwrap();
    let mut tab = TabOptions {
        env: Default::default(),
        title: "test".to_owned(),
        panes: crate::mux::LayoutPanes {
            columns: vec![layout_column(&[&["sleep", "600"]], false)],
            focused_pane: 0,
        },
        focus: true,
        dock_sidebar: true,
        after: None,
        sidebar: background.sidebar.clone(),
    };
    let docked = render_tab_layout(&tab, 30).unwrap();
    tab.dock_sidebar = false;
    [
        session,
        render_background_view_layout(&background).unwrap(),
        docked,
        render_tab_layout(&tab, 30).unwrap(),
    ]
}

#[test]
fn status_bar_off_omits_every_bar_and_keeps_all_layouts_valid() {
    let layouts = status_bar_layouts(crate::config::MuxStatusBar::Off);
    let observations = layouts.each_ref().map(|layout| {
        (
            layout
                .matches(r#"plugin location="zellij:compact-bar""#)
                .count(),
            layout.parse::<kdl::KdlDocument>().is_ok(),
        )
    });
    assert_eq!(observations, [(0, true); 4], "{layouts:#?}");
}

#[test]
fn status_bar_compact_is_identical_to_on_in_every_layout() {
    let on = status_bar_layouts(crate::config::MuxStatusBar::On);
    assert_eq!(
        on.each_ref()
            .map(|layout| layout.matches("zellij:compact-bar").count()),
        [4, 1, 1, 1],
        "{on:#?}",
    );
    assert_eq!(on, status_bar_layouts(crate::config::MuxStatusBar::Compact));
}

#[test]
fn session_layout_uses_configured_birth_fixed_options() {
    let mut opts = sidebar_opts("rimz-options", None, None);
    opts.config.zellij.session_serialization = true;
    opts.config.zellij.disable_session_metadata = false;
    opts.config.zellij.on_force_close = Some(crate::config::ZellijForceClose::Quit);
    opts.config.zellij.scroll_buffer_size = Some(123_456);
    opts.config.zellij.pane_frames = Some(true);

    let layout = render_session_layout(&opts, None, &[], None, BirthTabOrder::DaemonFirst)
        .expect("render layout");

    assert!(
        layout.ends_with(concat!(
            "auto_layout false\n",
            "stacked_resize true\n",
            "stacked_pane_list false\n",
            "serialize_pane_viewport false\n",
            "mouse_click_through true\n",
            "focus_follows_mouse false\n",
            "session_serialization true\n",
            "disable_session_metadata false\n",
            "pane_frames true\n",
            "on_force_close \"quit\"\n",
            "scroll_buffer_size 123456\n",
        )),
        "{layout}"
    );
    assert!(layout.contains("session_serialization true"), "{layout}");
    assert!(
        layout.contains("disable_session_metadata false"),
        "{layout}"
    );
}

#[test]
fn session_layout_seeds_template_and_birth_from_probed_width() {
    let opts = sidebar_opts("rimz-width", None, Some(120));
    let layout = render_session_layout(&opts, None, &[], None, BirthTabOrder::DaemonFirst)
        .expect("render layout");
    assert_eq!(
        layout
            .matches(r#"pane size="25%" name="rimz-sidebar" borderless=true"#)
            .count(),
        2,
        "the template and explicit birth tab share the probed seed:\n{layout}",
    );
    assert_eq!(
        layout
            .matches(r#"pane size="30%" name="rimz-sidebar" borderless=true"#)
            .count(),
        0,
        "a probed narrow launch does not use the wide fallback:\n{layout}",
    );
    let capped = sidebar_opts("rimz-width", None, Some(340));
    let layout = render_session_layout(&capped, None, &[], None, BirthTabOrder::DaemonFirst)
        .expect("render layout");
    assert_eq!(
        layout
            .matches(r#"pane size="20%" name="rimz-sidebar" borderless=true"#)
            .count(),
        2,
        "the template and explicit birth tab share the cap-aware seed:\n{layout}",
    );
    let new_tab_template = layout
        .split("new_tab_template")
        .nth(1)
        .and_then(|section| section.split("\n    tab").next())
        .expect("layout carries a new_tab_template");
    assert!(
        new_tab_template.contains(r#"size="20%""#),
        "the new_tab_template carries the cap-aware launch seed:\n{layout}",
    );
    let birth_tab = layout
        .split("    tab focus=true")
        .nth(1)
        .expect("layout carries an explicit birth tab");
    assert!(
        !birth_tab.contains("pane size=72 name=\"rimz-sidebar\""),
        "the explicit birth tab carries no fixed sidebar size:\n{layout}",
    );
    assert_sidebar_sizes_are_percent(&layout);

    let mut capped = sidebar_opts("rimz-width", None, Some(300));
    capped.target.max_cols = std::num::NonZeroU16::new(64).unwrap();
    let layout = render_session_layout(
        &capped,
        Some(&daemon_view(vec![stats_host()])),
        &[resume_tab("#test", &[&["sleep", "600"]], "/proj/root")],
        None,
        BirthTabOrder::DaemonFirst,
    )
    .unwrap();
    assert_eq!(
        layout.matches(r#"size="20%" name="rimz-sidebar""#).count(),
        4,
        "{layout}"
    );
    assert!(
        layout.contains(r#"size="20%" split_direction="horizontal""#),
        "{layout}"
    );
    let mut background = background_view_opts(vec![stats_host()]);
    background.sidebar = capped;
    let layout = render_background_view_layout(&background).unwrap();
    assert!(
        layout.contains(r#"size="20%" name="rimz-sidebar""#),
        "{layout}"
    );
    assert!(
        layout.contains(r#"size="20%" split_direction="horizontal""#),
        "{layout}"
    );

    let mut configured = sidebar_opts("rimz-width", None, None);
    configured.target.share = crate::mux::WidthPermille::from_percent(12);
    let layout =
        render_session_layout(&configured, None, &[], None, BirthTabOrder::DaemonFirst).unwrap();
    assert_eq!(
        layout.matches(r#"size="10%" name="rimz-sidebar""#).count(),
        2,
        "{layout}"
    );

    let unprobed = sidebar_opts("rimz-width", None, None);
    let layout = render_session_layout(&unprobed, None, &[], None, BirthTabOrder::DaemonFirst)
        .expect("render layout");
    let new_tab_template = layout
        .split("new_tab_template")
        .nth(1)
        .and_then(|section| section.split("\n    tab").next())
        .expect("layout carries a new_tab_template");
    assert!(
        new_tab_template.contains(r#"size="25%""#),
        "an unprobed launch uses the unknown-geometry narrow fallback:\n{layout}",
    );
}

#[test]
fn background_view_layout_renders_content_and_stacked_daemons() {
    let layout = render_background_view_layout(&background_view_opts(vec![
        host(
            &["claude", "remote-control", "--spawn", "worktree"],
            "/proj/root",
        ),
        host(
            &["/usr/bin/rimz", "codex", "app-server", "serve"],
            "/proj/worktree",
        ),
    ]))
    .expect("render background view layout");
    assert_work_area_template(&layout, 1, 1);
    assert!(layout.contains(r#"args "stats" "--refresh""#), "{layout}");
    assert!(
        !pane_header_before(&layout, r#"args "stats" "--refresh""#).contains("size="),
        "content stays sizeless so it absorbs the middle column:\n{layout}",
    );
    assert!(layout.contains(r#"command "claude""#), "{layout}");
    assert!(
        layout.contains(r#"args "remote-control" "--spawn" "worktree""#),
        "{layout}",
    );
    assert!(
        layout.contains(r#"name="claude remote-control --spawn worktree""#),
        "managed pane carries stable title identity:\n{layout}",
    );
    assert!(layout.contains(r#"command "/usr/bin/rimz""#), "{layout}");
    assert!(
        layout.contains(r#"args "codex" "app-server" "serve""#),
        "{layout}",
    );
    assert!(
        layout.contains(r#"name="/usr/bin/rimz stats --refresh""#)
            && layout.contains(r#"name="/usr/bin/rimz loop watch --hold""#),
        "content and loop panes carry stable title identity:\n{layout}",
    );
    assert!(
        layout.contains(r#"pane size="25%" split_direction="horizontal""#),
        "daemon hosts stack in a right column at the sidebar birth width:\n{layout}",
    );
    assert!(layout.contains("pane focus=true"), "{layout}");
    assert!(layout.contains("start_suspended false"), "{layout}");
    assert!(layout.contains("close_on_exit true"), "{layout}");
    assert!(
        layout.contains(r#"name="rimz-sidebar" borderless=true"#),
        "{layout}"
    );
    assert_sidebar_sizes_are_percent(&layout);
    assert!(layout.contains(r#""sidebar" "serve""#), "{layout}");
    assert!(layout.contains(r#"cwd="/proj/worktree""#), "{layout}");
    assert!(layout.contains(r#"cwd="/proj/root""#), "{layout}");

    let layout = render_background_view_layout(&background_view_opts(vec![]))
        .expect("render content-only background view layout");
    assert_work_area_template(&layout, 1, 1);
    assert!(layout.contains(r#"args "stats" "--refresh""#), "{layout}");
    assert!(
        !layout.contains(r#"split_direction="horizontal""#),
        "no stacked content or daemon column with one content pane and no hosts:\n{layout}",
    );
    assert_eq!(
        layout.matches("focus=true").count(),
        1,
        "first content pane takes focus in a daemon-less view:\n{layout}",
    );

    let mut opts = background_view_opts(vec![]);
    opts.view.content.push(host(&["btop"], "/proj/worktree"));
    let layout = render_background_view_layout(&opts).expect("render multi-content layout");
    assert_work_area_template(&layout, 1, 1);
    assert!(
        layout.contains(r#"pane split_direction="horizontal""#),
        "multiple content panes stack in the middle column:\n{layout}",
    );
    assert!(layout.contains(r#"command "btop""#), "{layout}");
}

#[test]
fn tab_layout_injects_env_into_every_pane_without_renaming() {
    for dock_sidebar in [false, true] {
        let opts = TabOptions {
            env: std::collections::BTreeMap::from([(
                "RIMZ_TEST_VAR".into(),
                "marker with spaces".into(),
            )]),
            title: "env".into(),
            panes: crate::mux::LayoutPanes {
                columns: vec![
                    layout_column(&[&["/bin/sh", "-l"], &["codex"]], false),
                    layout_column(&[&["bash"], &["fish"]], true),
                ],
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar,
            after: None,
            sidebar: background_view_opts(vec![]).sidebar,
        };
        let layout = render_tab_layout(&opts, 25).unwrap();
        assert_eq!(layout.matches(r#"command "env""#).count(), 4, "{layout}");
        for argv in [r#""/bin/sh" "-l""#, r#""codex""#, r#""bash""#, r#""fish""#] {
            assert!(
                layout.contains(&format!(
                    r#"args "RIMZ_TEST_VAR=marker with spaces" {argv}"#
                )),
                "{layout}"
            );
        }
        for name in ["sh", "codex", "bash", "fish"] {
            assert!(layout.contains(&format!(r#"name="{name}""#)), "{layout}");
        }
        assert!(!layout.contains(r#"name="env""#), "{layout}");
    }
}

#[test]
fn tab_layout_derives_percent_from_an_explicit_live_width() {
    let sidebar = background_view_opts(vec![]).sidebar;
    let opts = TabOptions {
        env: Default::default(),
        title: "review".to_owned(),
        panes: crate::mux::LayoutPanes {
            columns: vec![
                layout_column(&[&["/bin/sh"]], false),
                layout_column(&[&["codex"], &["/bin/sh", "-l"]], false),
            ],
            focused_pane: 0,
        },
        focus: true,
        dock_sidebar: true,
        after: None,
        sidebar,
    };
    let layout = render_tab_layout(&opts, 20).expect("render tab layout");
    assert_work_area_template(&layout, 1, 1);
    assert!(
        layout.contains(r#"pane size="20%" name="rimz-sidebar" borderless=true"#),
        "custom tab layouts spell the shared target as a 5% step:\n{layout}",
    );
    assert_sidebar_sizes_are_percent(&layout);
    assert!(
        layout.contains(r#"pane split_direction="horizontal""#),
        "{layout}"
    );
    assert!(layout.contains(r#"command "codex""#), "{layout}");
    assert!(layout.contains(r#"name="codex""#), "{layout}");
    assert_eq!(layout.matches("focus=true").count(), 1, "{layout}");

    let mut focused = opts.clone();
    focused.panes.focused_pane = 2;
    let layout = render_tab_layout(&focused, 21).expect("render tab layout");
    assert_eq!(layout.matches("focus=true").count(), 1, "{layout}");
    assert!(
        pane_header_before(&layout, r#"args "-l""#).contains("focus=true"),
        "focused_pane focuses the third layout pane:\n{layout}",
    );

    let layout = render_tab_layout(&opts, 25).expect("render tab layout");
    assert!(
        layout.contains(r#"pane size="25%" name="rimz-sidebar" borderless=true"#),
        "custom tab layouts accept the backend's derived live percentage:\n{layout}",
    );
    assert_sidebar_sizes_are_percent(&layout);
}

#[test]
fn tab_layout_prefers_the_callers_pane_name_over_the_argv_wrapper() {
    let opts = TabOptions {
        env: Default::default(),
        title: "#feature".to_owned(),
        panes: crate::mux::LayoutPanes {
            columns: vec![crate::mux::LayoutColumn {
                panes: vec![PaneCmd {
                    argv: vec![
                        "env".to_owned(),
                        "RIMZ_CHANNEL=feature".to_owned(),
                        "zsh".to_owned(),
                    ],
                    name: Some("#feature".into()),
                }],
                stacked: false,
            }],
            focused_pane: 0,
        },
        focus: true,
        dock_sidebar: true,
        after: None,
        sidebar: background_view_opts(vec![]).sidebar,
    };

    let layout = render_tab_layout(&opts, 25).expect("render tab layout");

    assert!(layout.contains(r##"name="#feature""##), "{layout}");
    assert!(!layout.contains(r#"name="env""#), "{layout}");
}

#[test]
fn tab_layout_renders_tiled_and_stacked_columns() {
    let sidebar = background_view_opts(vec![]).sidebar;
    let opts = TabOptions {
        env: Default::default(),
        title: "review".to_owned(),
        panes: crate::mux::LayoutPanes {
            columns: vec![
                layout_column(&[&["planner"], &["logs"]], false),
                layout_column(&[&["coder"], &["reviewer"]], true),
            ],
            focused_pane: 0,
        },
        focus: true,
        dock_sidebar: true,
        after: None,
        sidebar,
    };

    let layout = render_tab_layout(&opts, 30).expect("render tab layout");

    assert_work_area_template(&layout, 1, 1);
    assert!(
        layout.contains(r#"pane split_direction="horizontal""#),
        "tiled column should use horizontal split:\n{layout}",
    );
    assert!(
        layout.contains("pane stacked=true"),
        "stacked column should use native Zellij stack:\n{layout}",
    );
    assert!(layout.contains(r#"command "coder""#), "{layout}");
    assert!(layout.contains(r#"command "reviewer""#), "{layout}");
    assert!(layout.contains(r#"name="coder""#), "{layout}");
    assert!(layout.contains(r#"name="reviewer""#), "{layout}");
    assert_eq!(layout.matches("focus=true").count(), 1, "{layout}");
}

#[test]
fn undocked_tab_layout_renders_stacked_columns() {
    let sidebar = background_view_opts(vec![]).sidebar;
    let opts = TabOptions {
        env: Default::default(),
        title: "review".to_owned(),
        panes: crate::mux::LayoutPanes {
            columns: vec![layout_column(&[&["coder"], &["reviewer"]], true)],
            focused_pane: 0,
        },
        focus: true,
        dock_sidebar: false,
        after: None,
        sidebar,
    };

    let layout = render_tab_layout(&opts, 30).expect("render tab layout");

    assert!(!layout.contains("rimz-sidebar"), "{layout}");
    assert!(
        layout.contains("pane stacked=true"),
        "undocked layout should preserve native stack:\n{layout}",
    );
    assert_eq!(layout.matches("focus=true").count(), 1, "{layout}");
    assert_undocked_work_area_template(&layout, 1, 1);
}

#[test]
fn tab_layout_can_omit_sidebar_for_gallery_columns() {
    let sidebar = background_view_opts(vec![]).sidebar;
    let opts = TabOptions {
        env: Default::default(),
        title: "sidebar gallery".to_owned(),
        panes: crate::mux::LayoutPanes {
            columns: vec![layout_column(&[&["rimz", "sidebar"]], false)],
            focused_pane: 0,
        },
        focus: true,
        dock_sidebar: false,
        after: None,
        sidebar,
    };
    let layout = render_tab_layout(&opts, 30).expect("render gallery layout");
    assert!(!layout.contains("rimz-sidebar"), "{layout}");
    assert_undocked_work_area_template(&layout, 1, 1);
}

#[test]
fn session_layout_seeds_resumed_agents_and_focuses_working_when_empty() {
    let opts = background_view_opts(vec![]).sidebar;
    let resume = vec![
        resume_tab(
            "#feature",
            &[
                &["claude", "--resume", "sess-1"],
                &["codex", "resume", "sess-2"],
            ],
            "/proj/feature",
        ),
        resume_tab("#main", &[&["pi", "resume", "sess-3"]], "/proj/main"),
    ];
    let layout = render_session_layout(&opts, None, &resume, None, BirthTabOrder::DaemonFirst)
        .expect("render resume layout");
    assert_work_area_template(&layout, 4, 5);
    assert!(layout.contains(r#"command "claude""#), "{layout}");
    assert!(layout.contains(r#"args "--resume" "sess-1""#), "{layout}");
    assert!(layout.contains(r#"command "codex""#), "{layout}");
    assert!(layout.contains(r#"args "resume" "sess-2""#), "{layout}");
    assert!(layout.contains(r#"command "pi""#), "{layout}");
    assert!(layout.contains(r#"args "resume" "sess-3""#), "{layout}");
    assert!(layout.contains(r#"cwd="/proj/feature""#), "{layout}");
    assert!(layout.contains(r#"cwd="/proj/main""#), "{layout}");
    assert!(layout.contains("start_suspended false"), "{layout}");
    assert!(
        layout.contains(r##"tab name="#feature" focus=true"##),
        "the freshest resumed channel leads:\n{layout}",
    );
    assert!(
        !layout.contains(r##"tab name="#main" focus=true"##),
        "only the first resumed tab is focused:\n{layout}",
    );
    assert!(
        layout.contains("    tab {"),
        "a bare working terminal tab remains:\n{layout}",
    );
    assert!(layout.contains("new_tab_template"), "{layout}");

    let layout = render_session_layout(&opts, None, &[], None, BirthTabOrder::DaemonFirst)
        .expect("render layout");
    assert_work_area_template(&layout, 2, 3);
    assert!(layout.contains("tab focus=true"), "{layout}");
    assert!(
        !layout.contains("tab name="),
        "no daemon or agent tabs without a daemon or resume set:\n{layout}",
    );
}

#[test]
fn session_layout_renders_resume_columns() {
    let opts = background_view_opts(vec![]).sidebar;
    let resume = vec![resume_tab_with_columns(
        "#team",
        &[
            &[&["planner", "resume"]],
            &[&["coder", "resume"], &["reviewer", "resume"]],
        ],
        "/proj/team",
    )];

    let layout = render_session_layout(&opts, None, &resume, None, BirthTabOrder::DaemonFirst)
        .expect("render resume layout");

    assert!(
        layout.contains(r##"tab name="#team" focus=true"##),
        "{layout}"
    );
    assert!(
        layout.contains(r#"pane split_direction="horizontal" {"#),
        "right column rows stay nested instead of flattening into peer columns:\n{layout}",
    );
    assert!(layout.contains(r#"command "planner""#), "{layout}");
    assert!(layout.contains(r#"command "coder""#), "{layout}");
    assert!(layout.contains(r#"command "reviewer""#), "{layout}");
    assert!(layout.contains(r#"name="planner""#), "{layout}");
    assert!(layout.contains(r#"name="coder""#), "{layout}");
    assert!(layout.contains(r#"name="reviewer""#), "{layout}");
}

#[test]
fn session_layout_names_an_empty_resumed_channel_pane() {
    let opts = background_view_opts(vec![]).sidebar;
    let mut tab = resume_tab("#feature", &[&["/bin/sh"]], "/proj/feature");
    tab.layout.columns[0].panes[0].name = Some("#feature".into());
    let resume = vec![tab];

    let layout = render_session_layout(&opts, None, &resume, None, BirthTabOrder::DaemonFirst)
        .expect("render resume layout");

    assert!(
        layout.contains(r##"pane focus=true name="#feature""##),
        "empty resumed channel pane must keep its channel identity:\n{layout}",
    );
}

#[test]
fn session_layout_injects_resume_tab_env_into_every_pane_without_renaming() {
    let opts = background_view_opts(vec![]).sidebar;
    let mut tab = resume_tab_with_columns(
        "#feature",
        &[&[&["claude"], &["codex"]], &[&["/bin/sh"]]],
        "/proj/feature",
    );
    tab.env = std::collections::BTreeMap::from([
        ("RIMZ_CHANNEL".to_owned(), "feature".to_owned()),
        ("RIMZ_WORKTREE_PATH".to_owned(), "/proj/feature".to_owned()),
    ]);
    for (pane, name) in tab
        .layout
        .columns
        .iter_mut()
        .flat_map(|column| &mut column.panes)
        .zip(["claude", "codex", "#feature"])
    {
        pane.name = Some(name.into());
    }

    let layout = render_session_layout(&opts, None, &[tab], None, BirthTabOrder::DaemonFirst)
        .expect("render resume layout");

    assert_eq!(layout.matches(r#"command "env""#).count(), 3, "{layout}");
    for argv in [r#""claude""#, r#""codex""#, r#""/bin/sh""#] {
        assert!(
            layout.contains(&format!(
                r#"args "RIMZ_CHANNEL=feature" "RIMZ_WORKTREE_PATH=/proj/feature" {argv}"#
            )),
            "{layout}"
        );
    }
    for name in ["claude", "codex", "#feature"] {
        assert!(layout.contains(&format!(r#"name="{name}""#)), "{layout}");
    }
    assert!(!layout.contains(r#"name="env""#), "{layout}");
}

#[test]
fn session_layout_leads_daemon_tab_with_three_column_daemon_view() {
    let bg = background_view_opts(vec![
        host(&["claude", "remote-control"], "/proj/root"),
        host(
            &["/usr/bin/rimz", "codex", "app-server", "serve"],
            "/proj/worktree",
        ),
    ]);
    let layout = render_session_layout(
        &bg.sidebar,
        Some(&daemon_view(bg.view.hosts.clone())),
        &[],
        None,
        BirthTabOrder::DaemonFirst,
    )
    .expect("render session layout with daemon");
    assert_work_area_template(&layout, 3, 4);
    let daemon_at = layout.find(r#"tab name="rimzd""#).expect("daemon tab");
    let work_at = layout.find("tab focus=true").expect("working tab");
    assert!(
        daemon_at < work_at,
        "daemon tab must precede the working tab\n{layout}",
    );
    assert!(layout.contains("new_tab_template"), "{layout}");
    assert!(layout.contains(r#"command "claude""#), "{layout}");
    assert!(
        layout.contains(r#"args "codex" "app-server" "serve""#),
        "{layout}",
    );
    assert!(layout.contains(r#"args "stats" "--refresh""#), "{layout}");
    assert!(
        !pane_header_before(&layout, r#"args "stats" "--refresh""#).contains("size="),
        "content stays sizeless so it absorbs the middle column:\n{layout}",
    );
    assert!(
        layout.contains(r#"pane size="25%" split_direction="horizontal""#),
        "daemon hosts stack in a right column at the sidebar birth width:\n{layout}",
    );
    assert!(
        layout.contains(r#"name="rimz-sidebar" borderless=true"#),
        "{layout}"
    );
    assert!(layout.contains(r#"cwd="/proj/root""#), "{layout}");

    let bg = background_view_opts(vec![]);
    let layout = render_session_layout(
        &bg.sidebar,
        Some(&daemon_view(vec![])),
        &[],
        None,
        BirthTabOrder::DaemonFirst,
    )
    .expect("render content-only daemon tab");
    assert_work_area_template(&layout, 3, 4);
    assert!(layout.contains(r#"tab name="rimzd""#), "{layout}");
    assert!(layout.contains(r#"args "stats" "--refresh""#), "{layout}");
    assert!(
        !layout.contains(r#"split_direction="horizontal""#),
        "no stacked content or daemon column with one content pane and no hosts:\n{layout}",
    );
}

#[test]
fn session_layout_focused_first_puts_focused_tab_before_daemon_tab() {
    let bg = background_view_opts(vec![]);
    let daemon = daemon_view(vec![]);

    // No resumed channels: the working tab takes tab_id 0 and daemon takes position 1.
    let work_first = render_session_layout(
        &bg.sidebar,
        Some(&daemon),
        &[],
        None,
        BirthTabOrder::FocusedFirst,
    )
    .expect("render focused-first layout with daemon");
    assert_work_area_template(&work_first, 3, 4);
    let work_at = work_first.find("    tab focus=true").expect("working tab");
    let daemon_at = work_first.find(r#"tab name="rimzd""#).expect("daemon tab");
    assert!(
        work_at < daemon_at,
        "working tab must precede daemon tab under FocusedFirst:\n{work_first}",
    );

    // With resumed channels: focused resume[0] takes tab_id 0, daemon sits at
    // position 1 so one move-tab left yields [rimzd, #feature, #main, work].
    let resume = vec![
        resume_tab(
            "#feature",
            &[&["claude", "--resume", "s1"]],
            "/proj/feature",
        ),
        resume_tab("#main", &[&["codex", "resume", "s2"]], "/proj/main"),
    ];
    let resume_first = render_session_layout(
        &bg.sidebar,
        Some(&daemon),
        &resume,
        None,
        BirthTabOrder::FocusedFirst,
    )
    .expect("render focused-first layout with daemon and resume tabs");
    let feature_at = resume_first
        .find(r##"tab name="#feature" focus=true"##)
        .expect("#feature tab");
    let daemon_at = resume_first
        .find(r#"tab name="rimzd""#)
        .expect("daemon tab");
    let main_at = resume_first
        .find(r##"tab name="#main""##)
        .expect("#main tab");
    let work_at = resume_first.find("    tab {").expect("working tab");
    assert!(
        feature_at < daemon_at && daemon_at < main_at && main_at < work_at,
        "expected [#feature, rimzd, #main, work]:\n{resume_first}",
    );

    // Without a daemon view, FocusedFirst is identical to DaemonFirst.
    let no_daemon_focused = render_session_layout(
        &bg.sidebar,
        None,
        &resume,
        None,
        BirthTabOrder::FocusedFirst,
    )
    .unwrap();
    let no_daemon_default =
        render_session_layout(&bg.sidebar, None, &resume, None, BirthTabOrder::DaemonFirst)
            .unwrap();
    assert_eq!(no_daemon_focused, no_daemon_default);
}
