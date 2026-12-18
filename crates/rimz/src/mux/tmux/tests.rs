use super::options::stack_hook_commands;
use super::*;
use crate::config::TmuxConfig;

#[cfg(unix)]
#[test]
fn popup_argv_preserves_words_and_job_exit_is_not_an_open_failure() {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$*\" in *list-clients*) cat \"$d/clients\" || exit 1; exit 0;; esac\n\
         printf '%s\\n' \"$@\" > \"$d/argv\"\nexit 3\n",
    );
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);
    let clients = temp.path().join("clients");
    for (anchored, listing, size) in [
        (
            true,
            Some("/dev/pts/0 300 90 300 90\n/dev/pts/1 255 77 240 76\n"),
            ["144", "38"],
        ),
        (true, Some("/dev/pts/1 255  255 73\n"), ["60%", "50%"]),
        (true, Some("view /dev/pts/1 %4 @1\n"), ["60%", "50%"]),
        (true, None, ["60%", "50%"]),
        (false, Some("/dev/pts/1 255 77 255 77\n"), ["60%", "50%"]),
    ] {
        let _ = std::fs::remove_file(temp.path().join("calls"));
        match listing {
            Some(listing) => std::fs::write(&clients, listing).unwrap(),
            None => {
                let _ = std::fs::remove_file(&clients);
            }
        }
        let request = crate::mux::PopupRequest {
            session_name: "room".to_owned(),
            program: "/bin/rimz with space".to_owned(),
            args: vec!["palette".to_owned(), "literal $word;".to_owned()],
            cwd: "/project with space".into(),
            client: anchored.then(|| "/dev/pts/1".to_owned()),
            anchor_pane: anchored.then(|| crate::PaneId::from_parts(crate::MuxName::Tmux, "%4")),
            ..Default::default()
        };
        let result = backend.open_popup(&request);
        assert_eq!(
            result.expect("popup should accept the job's exit"),
            crate::mux::PopupOutcome::Opened,
        );
        let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
        let mut expected = vec!["-S", "/test/socket", "-u", "display-popup"];
        if anchored {
            expected.extend(["-c", "/dev/pts/1", "-t", "%4"]);
        }
        expected.extend([
            "-E",
            "-w",
            size[0],
            "-h",
            size[1],
            "-T",
            "rimz palette",
            "-d",
            "/project with space",
            "/bin/rimz with space",
            "palette",
            "literal $word;",
        ]);
        assert_eq!(argv.lines().collect::<Vec<_>>(), expected, "{listing:?}");
        let calls = std::fs::read_to_string(temp.path().join("calls")).unwrap();
        let reads = calls.lines().filter(|call| call.contains("list-clients"));
        assert_eq!(
            reads.count(),
            usize::from(anchored),
            "one area read: {calls}"
        );
    }
    let (_temp, refusing) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\necho \"can't find client: gone\" >&2\nexit 1\n",
    );
    backend.program = Some(refusing);
    let refused = backend.open_popup(&crate::mux::PopupRequest::default());
    assert!(
        refused.is_err_and(|error| error.to_string().contains("can't find client: gone")),
        "a tmux refusal is a failed open, not a job exit"
    );
}

#[test]
fn width_request_freshness_boundaries() {
    assert!(!WidthRequest::After(10).accepts(9));
    assert!(!WidthRequest::After(10).accepts(10));
    assert!(WidthRequest::After(10).accepts(11));
    assert!(!WidthRequest::Fresh(10).accepts(9));
    assert!(WidthRequest::Fresh(10).accepts(10));
    assert!(WidthRequest::Fresh(10).accepts(11));
    let backstop = WidthRequest::Backstop {
        deadline_ms: 10_000,
        max_age: Duration::from_secs(5),
    };
    assert!(!backstop.accepts(5_000));
    assert!(backstop.accepts(5_001));
    assert!(backstop.accepts(10_001));
}

#[cfg(unix)]
#[test]
fn future_width_samples_are_resampled_for_every_request() {
    let (temp, backend) = detached_geometry_shim("%1 @1 50 240 1\n");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%1");
    let mut memo = WidthMemo::new(backend);
    let outcomes = [
        WidthRequest::Backstop {
            deadline_ms: 0,
            max_age: Duration::from_secs(5),
        },
        WidthRequest::After(0),
        WidthRequest::Fresh(0),
    ]
    .map(|request| {
        memo.sample = Some(WidthSample {
            started_at_ms: u64::MAX,
            widths: Ok(HashMap::from([(pane.clone(), 80)])),
        });
        let view_cols = memo.step("rimz-test", &pane, request).unwrap().view_cols;
        let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap_or_default();
        let queries = argv
            .lines()
            .filter(|line| line.contains("list-panes -s"))
            .count();
        (view_cols, queries)
    });
    assert_eq!(outcomes, [(240, 1), (240, 2), (240, 3)]);
}

#[cfg(unix)]
#[test]
fn fit_views_isolates_read_and_fit_failures_in_input_order() {
    use crate::ids::ViewId;
    use crate::mux::{FittedPane, ViewFit, ViewSize};

    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\ndir=$(dirname \"$0\")\nprintf '%s\\n' \"$*\" >> \"$dir/argv\"\nif [ -f \"$dir/read-stdin\" ]; then\ncat > \"$dir/fit-stdin\"\ncat \"$dir/fit\"\nelse\ncat > \"$dir/read-stdin\"\ncat \"$dir/read\"\nfi\nexit 1\n",
    );
    let mut before = String::new();
    for index in 0..6 {
        before.push_str(&format!("__rimz_script_begin_{index}__\n%1 1\n%2 0\n"));
        if index != 2 {
            before.push_str(&format!("__rimz_script_end_{index}__\n"));
        }
    }
    std::fs::write(temp.path().join("read"), before).unwrap();
    std::fs::write(
        temp.path().join("fit"),
        "__rimz_script_begin_0__\n%1 65\n%2 65\n__rimz_script_end_0__\n\
         __rimz_script_begin_1__\nskipped\n__rimz_script_end_1__\n\
         __rimz_script_begin_2__\n__rimz_script_end_2__\n\
         __rimz_script_begin_3__\n%3 65\n\
         __rimz_script_begin_4__\nbad rows\n__rimz_script_end_4__\n\
         __rimz_script_begin_5__\n__rimz_script_end_5__\n",
    )
    .unwrap();
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);
    let views = ["@3", "@1", "@8", "@2", "@4", "@7"].map(ViewId::new_unchecked);
    let outcomes = backend
        .fit_views(
            &views,
            ViewSize {
                cols: 240,
                rows: 65,
            },
            std::num::NonZeroU16::new(60).unwrap(),
        )
        .unwrap();
    assert_eq!(
        outcomes,
        [
            ViewFit::Fitted(
                ["%1", "%2"]
                    .map(|pane| (
                        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, pane),
                        FittedPane {
                            rows: 65,
                            cols: None
                        },
                    ))
                    .into()
            ),
            ViewFit::Skipped,
            ViewFit::Failed,
            ViewFit::Failed,
            ViewFit::Failed,
            ViewFit::Failed,
        ],
        "a failed sidebar reassertion still supplies rows; other failures stay per-view"
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("argv")).unwrap(),
        "-S /test/socket -u source-file -\n".repeat(2),
        "all reads and all fits each share one client invocation"
    );
    let script = std::fs::read_to_string(temp.path().join("fit-stdin")).unwrap();
    let lines: Vec<_> = script.lines().collect();
    for index in [0, 1, 3, 4, 5] {
        assert!(lines[index].contains(&format!("'-t' '{}'", views[index].as_str())));
    }
    assert!(!lines[2].contains("resize-window"));
}

#[cfg(unix)]
#[test]
fn fit_views_reports_transport_failure_instead_of_skipping() {
    let (_temp, backend) = script_shim("-:2: unknown command: broken\n", "");
    let result = backend.fit_views(
        &[crate::ids::ViewId::new_unchecked("@1")],
        crate::mux::ViewSize {
            cols: 240,
            rows: 65,
        },
        std::num::NonZeroU16::new(60).unwrap(),
    );
    assert!(
        result.is_err(),
        "a script that never ran must fail: {result:?}"
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("unknown command: broken")
    );
}

#[cfg(unix)]
fn script_shim(stdout: &str, stderr: &str) -> (tempfile::TempDir, TmuxBackend) {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\ndir=$(dirname \"$0\")\nprintf '%s\\n' \"$*\" >> \"$dir/argv\"\ncat > \"$dir/stdin\"\ncat \"$dir/stdout\"\ncat \"$dir/stderr\" >&2\nexit 1\n",
    );
    std::fs::write(temp.path().join("stdout"), stdout).unwrap();
    std::fs::write(temp.path().join("stderr"), stderr).unwrap();
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);
    (temp, backend)
}

#[test]
fn script_output_keeps_failed_lines_separate_and_preserves_stderr() {
    let output = parse_script_output(
        "__rimz_script_begin_0__\nfirst\n__rimz_script_end_0__\n\
         __rimz_script_begin_1__\npartial\n\
         __rimz_script_begin_2__\nlast\n__rimz_script_end_2__\n",
        "no such window: @999\n",
        3,
    );
    assert!(output.is_ok(), "a runtime failure costs only its line");
    let output = output.unwrap();
    assert_eq!(
        output.lines,
        [
            ScriptLine {
                completed: true,
                stdout: "first\n".into()
            },
            ScriptLine {
                completed: false,
                stdout: "partial\n".into()
            },
            ScriptLine {
                completed: true,
                stdout: "last\n".into()
            },
        ],
    );
    assert_eq!(output.stderr, "no such window: @999\n");
}

#[test]
fn script_parse_error_reports_stdout_without_markers() {
    let error = parse_script_output("-:2: unknown command: not-a-command\n", "", 2)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("-:2: unknown command: not-a-command"),
        "{error}"
    );
    let error = parse_script_output("", "connection refused", 2)
        .unwrap_err()
        .to_string();
    assert!(error.contains("connection refused"), "{error}");
}

#[cfg(unix)]
#[test]
fn script_transport_quotes_words_and_accepts_partial_execution() {
    let (temp, backend) = script_shim(
        "__rimz_script_begin_0__\nhello\n__rimz_script_end_0__\n",
        "a later line failed\n",
    );
    let output = backend.run_script(&[vec![
        vec![
            "display-message".into(),
            "-p".into(),
            "# lead ' ; #{pane_id}".into(),
        ],
        vec!["display-message".into(), "-p".into(), "done".into()],
    ]]);
    assert!(
        output.is_ok(),
        "markers, not the exit status, prove execution"
    );
    let output = output.unwrap();
    assert_eq!(output.lines[0].stdout, "hello\n");
    assert!(output.lines[0].completed);
    assert_eq!(output.stderr, "a later line failed\n");
    assert_eq!(
        std::fs::read_to_string(temp.path().join("argv")).unwrap(),
        "-S /test/socket -u source-file -\n",
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("stdin")).unwrap(),
        "'display-message' '-p' '__rimz_script_begin_0__' ; 'display-message' '-p' '# lead '\\'' ; #{pane_id}' ; 'display-message' '-p' 'done' ; 'display-message' '-p' '__rimz_script_end_0__'\n",
    );
}

#[cfg(unix)]
#[test]
fn script_transport_refuses_line_breaks_before_spawning() {
    let (temp, backend) = script_shim("", "");
    let errors = ["line\nbreak", "line\rbreak"].map(|word| {
        backend
            .run_script(&[vec![vec!["display-message".into(), word.into()]]])
            .unwrap_err()
            .to_string()
    });
    assert!(
        errors.iter().all(|error| error.contains("line break")),
        "{errors:?}"
    );
    assert!(!temp.path().join("argv").exists());
}

#[cfg(unix)]
#[test]
fn script_transport_empty_input_does_not_spawn() {
    let (temp, backend) = script_shim("", "");
    assert_eq!(backend.run_script(&[]).ok(), Some(ScriptOutput::default()));
    assert!(!temp.path().join("argv").exists());
}

#[cfg(unix)]
fn window_options_shim(
    windows: &str,
    read_stdout: &str,
    script_stdout: &str,
) -> (tempfile::TempDir, TmuxBackend) {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\ndir=$(dirname \"$0\")\nprintf '%s\\n' \"$*\" >> \"$dir/argv\"\n\
         if [ \"$4\" = source-file ]; then\n\
         if [ -f \"$dir/read-stdin\" ]; then\n\
         cat > \"$dir/stdin\"\ncat \"$dir/script-stdout\"\n\
         else\ncat > \"$dir/read-stdin\"\ncat \"$dir/read-stdout\"\nfi\n\
         printf 'no such window: @999\\n' >&2\nexit 1\nfi\n\
         case \"$*\" in\n*'#{allow-passthrough}'*) cat \"$dir/windows\" ;;\n\
         *) awk -F '|' '/^@/ { print $1 \"|\" $2 \"|\" $4 \"|\" $7; next } { print }' \"$dir/windows\" ;;\nesac\n",
    );
    let border_format = tmux_window_options(&TmuxConfig::default(), &Default::default())
        .into_iter()
        .find_map(|(key, value)| (key == "pane-border-format").then_some(value).flatten())
        .unwrap();
    std::fs::write(
        temp.path().join("windows"),
        windows.replace("<rimz-format>", &border_format),
    )
    .unwrap();
    std::fs::write(
        temp.path().join("read-stdout"),
        read_stdout.replace("<rimz-format>", &border_format),
    )
    .unwrap();
    std::fs::write(temp.path().join("script-stdout"), script_stdout).unwrap();
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);
    (temp, backend)
}

#[cfg(unix)]
#[test]
fn window_options_matching_effective_values_need_no_writes() {
    let (temp, backend) = window_options_shim(
        "single\n@4||on|on|top|single|1|<rimz-format>\n",
        "__rimz_script_begin_0__\non\ntop\nsingle\n<rimz-format>\n__rimz_script_end_0__\n",
        "",
    );
    assert!(
        backend
            .apply_window_options("room", &MultiplexerConfig::default())
            .is_ok()
    );
    let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    assert_eq!(
        argv.lines().count(),
        2,
        "the fixed-size batch and window-scoped read need no write script: {argv}"
    );
    assert!(!temp.path().join("stdin").exists());
    let read = std::fs::read_to_string(temp.path().join("read-stdin")).unwrap();
    for key in [
        "allow-passthrough",
        "pane-border-status",
        "pane-border-lines",
        "pane-border-format",
    ] {
        assert!(
            read.contains(&format!("'show-options' '-wAv' '-t' '@4' '{key}'")),
            "{read}"
        );
    }
}

#[cfg(unix)]
#[test]
fn window_options_script_writes_only_the_differing_key() {
    let (temp, backend) = window_options_shim(
        "single\n@4||on|off|top|single|1|<rimz-format>\n",
        "__rimz_script_begin_0__\non\ntop\nsingle\n<rimz-format>\n__rimz_script_end_0__\n",
        "__rimz_script_begin_0__\n__rimz_script_end_0__\n",
    );
    assert!(
        backend
            .apply_window_options("room", &MultiplexerConfig::default())
            .is_ok()
    );
    assert!(
        temp.path().join("stdin").exists(),
        "differing options travel on stdin"
    );
    let script = std::fs::read_to_string(temp.path().join("stdin")).unwrap();
    assert_eq!(script.lines().count(), 1);
    assert!(
        script.contains("'set-window-option' '-t' '@4' 'aggressive-resize' 'on'"),
        "{script}"
    );
    assert!(!script.contains("pane-border"), "{script}");
    assert!(!script.contains("allow-passthrough"), "{script}");
}

#[cfg(unix)]
#[test]
fn window_options_partial_failure_still_applies_other_windows() {
    let (temp, backend) = window_options_shim(
        "single\n\
         @999||on|off|top|single|1|<rimz-format>\n\
         @998||on|off|top|single|1|<rimz-format>\n\
         @4||on|off|top|single|1|<rimz-format>\n",
        "__rimz_script_begin_0__\non\ntop\nsingle\n<rimz-format>\n__rimz_script_end_0__\n\
         __rimz_script_begin_1__\non\n\
         __rimz_script_begin_2__\non\ntop\nsingle\n<rimz-format>\n__rimz_script_end_2__\n",
        "__rimz_script_begin_0__\n__rimz_script_begin_1__\n__rimz_script_end_1__\n",
    );
    assert!(
        backend
            .apply_window_options("room", &MultiplexerConfig::default())
            .is_ok()
    );
    assert!(
        temp.path().join("stdin").exists(),
        "windows share a script, not an argv batch"
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("argv"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    let script = std::fs::read_to_string(temp.path().join("stdin")).unwrap();
    assert!(script.contains("'-t' '@999'"), "{script}");
    assert!(!script.contains("'-t' '@998'"), "{script}");
    assert!(script.contains("'-t' '@4'"), "{script}");
}

#[cfg(unix)]
#[test]
fn window_options_all_lines_failing_refuses_room_open() {
    let (_temp, backend) = window_options_shim(
        "single\n@999||on|off|top|single|1|<rimz-format>\n",
        "__rimz_script_begin_0__\non\ntop\nsingle\n<rimz-format>\n__rimz_script_end_0__\n",
        "__rimz_script_begin_0__\n",
    );
    assert!(
        backend
            .apply_window_options("room", &MultiplexerConfig::default())
            .is_err(),
        "a listed session with no applied window must fail"
    );
}

#[cfg(unix)]
#[test]
fn window_options_failed_read_does_not_count_a_matching_window() {
    let (temp, backend) = window_options_shim(
        "single\n@999||on|on|top|single|1|<rimz-format>\n",
        "__rimz_script_begin_0__\non\n",
        "",
    );
    assert!(
        backend
            .apply_window_options("room", &MultiplexerConfig::default())
            .is_err(),
        "a window that closed during the read was not applied"
    );
    assert!(!temp.path().join("stdin").exists());
}

#[cfg(unix)]
#[test]
fn window_options_read_transport_failure_refuses_room_open() {
    let (temp, backend) = window_options_shim(
        "single\n@4||on|on|top|single|1|<rimz-format>\n",
        "-:2: unknown command: broken\n",
        "",
    );
    assert!(
        backend
            .apply_window_options("room", &MultiplexerConfig::default())
            .is_err(),
        "a read that never ran cannot prove the window matches"
    );
    assert!(!temp.path().join("stdin").exists());
}

#[cfg(unix)]
fn detached_geometry_shim(read: &str) -> (tempfile::TempDir, TmuxBackend) {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/argv\"\nprintf '%s' '{read}'\n",
    ));
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);
    (temp, backend)
}

#[cfg(unix)]
#[test]
fn detached_geometry_matching_probe_needs_no_writes() {
    let (temp, backend) = detached_geometry_shim("212x50|on|@4|212|49|latest\n\n");
    backend.normalize_detached_geometry("room", 212, 50);
    let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    assert_eq!(
        argv.lines().count(),
        1,
        "unchanged geometry needs only the read: {argv}"
    );
}

#[cfg(unix)]
#[test]
fn detached_geometry_changes_only_current_window_and_restores_local_option() {
    let (temp, backend) = detached_geometry_shim("80x24|on|@4|80|24|smallest\nsmallest\n");
    backend.normalize_detached_geometry("room", 212, 50);
    let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    assert_eq!(argv.lines().count(), 2);
    assert_eq!(
        argv.lines().nth(1).unwrap(),
        "-S /test/socket -u set-option -t room default-size 212x50 ; resize-window -t @4 -x 212 -y 49 ; set-window-option -t @4 window-size smallest"
    );
}

#[cfg(unix)]
#[test]
fn detached_geometry_manual_window_is_not_resized() {
    let (temp, backend) = detached_geometry_shim("212x50|on|@4|80|24|manual\nmanual\n");
    backend.normalize_detached_geometry("room", 212, 50);
    let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    assert_eq!(
        argv.lines().count(),
        1,
        "manual geometry stays pinned: {argv}"
    );
}

#[cfg(unix)]
#[test]
fn detached_geometry_status_rows_and_inherited_option_are_preserved() {
    let logs = [("off", 50), ("2", 48), ("5", 45)].map(|(status, expected_rows)| {
        let (temp, backend) =
            detached_geometry_shim(&format!("212x50|{status}|@4|80|24|latest\n\n"));
        backend.normalize_detached_geometry("room", 212, 50);
        let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
        (argv, expected_rows)
    });
    for (argv, expected_rows) in logs {
        assert!(
            argv.contains(&format!("resize-window -t @4 -x 212 -y {expected_rows}")),
            "{argv}"
        );
        assert!(
            argv.contains("set-window-option -u -t @4 window-size"),
            "{argv}"
        );
        assert!(!argv.contains("set-option -t room default-size"), "{argv}");
    }
}

#[cfg(unix)]
#[test]
fn tab_birth_width_subtracts_status_rows_from_client_height() {
    use std::path::{Path, PathBuf};

    use crate::ids::WorkspaceId;
    use crate::mux::SidebarPaneOptions;

    let runtime_root = tempfile::tempdir().expect("runtime root");
    let sidebar = SidebarPaneOptions {
        runtime: crate::disk::paths::RuntimePaths::under(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-tab-birth")),
            runtime_root.path(),
        )
        .expect("runtime paths"),
        session_name: "room".to_owned(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/tmp/rimz-tab-birth")),
        project_root: PathBuf::from("/tmp/rimz-tab-birth"),
        extra_env: Default::default(),
        cwd: PathBuf::from("/tmp/rimz-tab-birth"),
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(30).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: PathBuf::from("/bin/true"),
        pristine_birth: false,
        config: crate::config::MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms: None,
    };

    for (client_h, window_w, status, expected_rows) in [
        (50_u64, 80_u64, "off", Some(50_u64)),
        (50, 80, "on", Some(49)),
        (50, 80, "2", Some(48)),
        (50, 80, "5", Some(45)),
        (3, 80, "5", Some(1)),
        (50, 212, "on", None),
    ] {
        let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$(dirname "$0")/argv"
case "$4" in
    list-clients) printf '212 {client_h} attached\n' ;;
    display-message)
        case "$*" in
            *status*) printf '{window_w}|{status}\n' ;;
            *) printf '{window_w}\n' ;;
        esac
        ;;
    list-panes) printf '1 %%0\n' ;;
esac
"#
        ));
        let mut backend = TmuxBackend::with_socket("/test/socket");
        backend.program = Some(shim);

        let normalized = backend.normalize_tab_birth_width("@4", "%1", &sidebar);
        let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
        match expected_rows {
            Some(rows) => {
                assert!(normalized, "status={status} argv={argv}");
                assert!(
                    argv.contains(&format!("resize-window -t @4 -x 212 -y {rows}")),
                    "status={status} expected -y {rows}: {argv}"
                );
            }
            None => {
                assert!(!normalized, "wide window should skip resize: {argv}");
                assert!(!argv.contains("resize-window"), "{argv}");
            }
        }
    }
}

#[cfg(unix)]
use crate::ids::MuxName;

#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
#[test]
fn pane_content_size_reads_dimensions_and_preserves_zero() {
    for (rows, cols) in [(38, 118), (0, 118)] {
        let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"$(dirname \"$0\")/argv\"\nprintf '{rows} {cols}\\n'\n"
        ));
        let mut backend = TmuxBackend::with_socket("/test/socket");
        backend.program = Some(shim);
        let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
        assert_eq!(
            backend
                .pane_content_size(&pane, None, Duration::from_secs(2))
                .ok(),
            Some(Some(crate::mux::PaneContentSize { rows, cols }))
        );
        assert_eq!(
            std::fs::read_to_string(temp.path().join("argv"))
                .unwrap()
                .trim(),
            "-S /test/socket -u display-message -p -t %7 #{pane_height} #{pane_width}"
        );
    }
}

#[cfg(unix)]
#[test]
fn pane_content_size_distinguishes_missing_pane_from_command_failure() {
    for (stderr, missing) in [("can't find pane: %7", true), ("server unavailable", false)] {
        let (_temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
            "#!/bin/sh\nprintf '%s\\n' \"{stderr}\" >&2\nexit 1\n"
        ));
        let mut backend = TmuxBackend::with_socket("/test/socket");
        backend.program = Some(shim);
        let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
        let result = backend.pane_content_size(&pane, None, Duration::from_secs(2));
        if missing {
            assert_eq!(result.ok(), Some(None));
        } else {
            assert!(result.is_err());
        }
    }
}

#[cfg(unix)]
#[test]
fn command_failure_omits_socket_from_native_stderr() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let shim = temp.path().join("tmux");
    std::fs::write(&shim, "#!/bin/sh\nprintf 'error connecting to %s (No such file or directory)\\n' \"$2\" >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let socket = temp.path().join("socket with spaces");
    let mut spec = TmuxBackend::with_socket(&socket)
        .cmd()
        .args(["capture-pane", "-p"]);
    spec.program = shim.to_string_lossy().into_owned();
    let error = spec.run().unwrap_err().to_string();
    assert!(!error.contains("socket with spaces"), "{error}");
    assert!(!error.contains("spaces capture-pane"), "{error}");
    assert!(error.contains("No such file or directory"), "{error}");
}

fn session_options() -> crate::mux::SessionOptions {
    crate::mux::SessionOptions {
        session_name: "rimz-test".to_owned(),
        workspace_id: crate::ids::WorkspaceId::from_project_root(Path::new("/project")),
        project_root: PathBuf::from("/project"),
        extra_env: Default::default(),
        birth_env_keys: &[],
        cwd: PathBuf::from("/project"),
        config: Default::default(),
        detected_size: None,
        truecolor: false,
    }
}

fn verb_args(spec: &CommandSpec) -> &[String] {
    assert_eq!(
        &spec.args[..1],
        ["-S"],
        "every tmux command must address an explicit socket",
    );
    assert_eq!(
        spec.args.get(2).map(String::as_str),
        Some("-u"),
        "every tmux command must preserve UTF-8 regardless of the caller's locale",
    );
    &spec.args[3..]
}

#[test]
fn managed_endpoint_prefixes_every_command() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let spec = backend.cmd();

    assert_eq!(
        spec.args,
        ["-S", "/run/user/1000/rimz/tmux/server", "-u"],
        "commands address the RimZ-owned server with a UTF-8 client",
    );
    assert_eq!(spec.cwd.as_deref(), Some(Path::new("/")));
    assert!(
        spec.env_remove.contains("TMUX"),
        "an inherited $TMUX would let an ambient server capture a managed command",
    );
}

#[test]
fn new_session_birth_removes_outer_mux_context() {
    let opts = session_options();
    let spec =
        TmuxBackend::with_socket("/test/socket").new_session_command(&opts, &Default::default());
    for key in crate::mux::AMBIENT_MUX_ENV.into_iter().chain([
        "RIMZ_REMOTE_CLIENT_VERSION",
        "RIMZ_REMOTE_LINEAGE",
        "RIMZ_REMOTE_RECONNECT",
        "RIMZ_REMOTE_SUPERVISED",
        "RIMZ_REMOTE_FORCE_VERSION",
        "RIMZ_CLIENT_SIZE",
        "RIMZ_OUTER_SCROLL_BRACKET",
    ]) {
        assert!(
            spec.env_remove.contains(key),
            "{key} remains inherited at birth"
        );
    }
    assert_eq!(verb_args(&spec)[0], "new-session");
}

#[test]
fn existing_session_attach_targets_the_managed_server() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let spec = backend.attach_existing_command("rimz-test");

    assert_eq!(verb_args(&spec), ["attach", "-t", "rimz-test"]);
}

#[test]
fn global_mux_context_removal_marks_mux_and_remote_client_names() {
    let spec = TmuxBackend::with_socket("/test/socket").global_mux_context_removal_command();
    let commands = verb_args(&spec).split(|arg| arg == ";").collect::<Vec<_>>();
    let expected = [
        "TMUX",
        "TMUX_PANE",
        "ZELLIJ",
        "ZELLIJ_PANE_ID",
        "ZELLIJ_SESSION_NAME",
        "ZELLIJ_SESSION_ID",
        "RIMZ_REMOTE_CLIENT_VERSION",
        "RIMZ_REMOTE_LINEAGE",
        "RIMZ_REMOTE_RECONNECT",
        "RIMZ_REMOTE_SUPERVISED",
        "RIMZ_REMOTE_FORCE_VERSION",
        "RIMZ_CLIENT_SIZE",
        "RIMZ_OUTER_SCROLL_BRACKET",
    ];
    assert_eq!(commands.len(), expected.len());
    for (command, key) in commands.into_iter().zip(expected) {
        assert_eq!(command, ["set-environment", "-g", "-r", key]);
    }
}

#[cfg(unix)]
#[test]
fn ensure_session_repairs_global_mux_context_before_and_after_birth() {
    for (pre_birth_error, duplicate) in [
        ("", false),
        ("", true),
        ("no server running on server", false),
        (
            "error connecting to server (No such file or directory)",
            false,
        ),
    ] {
        let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/argv"
if [ "$4" = set-environment ] && [ "$5" = -g ] && [ ! -e "$dir/repaired" ]; then
    touch "$dir/repaired"
    if [ -n '{pre_birth_error}' ]; then printf '%s\n' '{pre_birth_error}' >&2; exit 1; fi
fi
if [ "$4" = new-session ] && [ '{duplicate}' = true ]; then
    printf 'duplicate session: rimz-test\n' >&2
    exit 1
fi
"#
        ));
        let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
        backend.program = Some(shim);
        let opts = session_options();
        backend.ensure_session(&opts).expect("ensure session");
        let log = std::fs::read_to_string(temp.path().join("argv")).unwrap();
        let commands = log.lines().collect::<Vec<_>>();
        assert!(
            commands[0].contains("set-environment -g -r TMUX"),
            "repair must precede new-session: {log}"
        );
        let birth = commands
            .iter()
            .position(|line| line.contains(" new-session "))
            .unwrap();
        let repair = backend.global_mux_context_removal_command().args.join(" ");
        assert_eq!(commands[0], repair);
        assert!(
            commands[birth + 1..].contains(&repair.as_str()),
            "post-birth repair: {log}"
        );
    }
}

#[cfg(unix)]
fn birth_cwd_shim(response: &str) -> (tempfile::TempDir, TmuxBackend) {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
[ "$4" = display-message ] || exit 0
count=0
if [ -f "$dir/reads" ]; then read -r count < "$dir/reads"; fi
count=$((count + 1))
printf '%s\n' "$count" > "$dir/reads"
{response}
"#
    ));
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    (temp, backend)
}

#[cfg(unix)]
fn birth_cwd_read_count(temp: &tempfile::TempDir) -> usize {
    std::fs::read_to_string(temp.path().join("reads"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[cfg(unix)]
fn companion_append_with_shim(
    response: &str,
) -> (
    tempfile::TempDir,
    std::result::Result<crate::mux::CompanionPaneAppend, crate::mux::CompanionAppendErr>,
) {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$4" >> "$dir/zellij.log"
{response}
case "$4" in
  list-panes) printf '%%7 0 120 0 80|0|0|0|sleep||sleep 600\n' ;;
  display-message) printf '%%7|\n' ;;
esac
"#
    ));
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    let result = backend.append_companion_pane(crate::mux::SplitPaneOptions {
        target: crate::mux::SplitTarget::SessionPane {
            session_name: "rimz-test".into(),
            pane_id: crate::PaneId::from_parts(MuxName::Tmux, "%7"),
        },
        command: Some(vec!["sleep".into(), "600".into()]),
        ..Default::default()
    });
    (temp, result)
}

#[cfg(unix)]
#[test]
fn split_escapes_format_characters_in_the_start_directory() {
    use crate::mux::MuxBackend as _;
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
case "$4" in
  display-message) printf '%%7|\n' ;;
  split-window) printf '%%8\n' ;;
esac
"#,
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    let pane = backend
        .split_pane(crate::mux::SplitPaneOptions {
            target: crate::mux::SplitTarget::Pane(crate::PaneId::from_parts(MuxName::Tmux, "%7")),
            cwd: Some("/work/a#{pane_id}b#c".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(pane, Some(crate::PaneId::from_parts(MuxName::Tmux, "%8")));
    let log = crate::mux::zellij::tests::support::shim_log(&temp);
    let split = log
        .lines()
        .find(|line| line.contains("split-window"))
        .unwrap_or_else(|| panic!("no split-window in {log}"));
    assert!(
        split.contains(" -c /work/a##{pane_id}b##c"),
        "tmux expands formats in `-c`, so each `#` must be doubled: {split}"
    );
}

#[cfg(unix)]
#[test]
fn split_refuses_an_explicit_target_tmux_cannot_find_and_issues_no_split() {
    use crate::mux::MuxBackend as _;
    let pane = || crate::PaneId::from_parts(MuxName::Tmux, "%9");
    let cases = [
        (
            crate::mux::SplitTarget::Pane(pane()),
            Some("target pane `tmux:%9` is absent"),
        ),
        (
            crate::mux::SplitTarget::SessionPane {
                session_name: "room".into(),
                pane_id: pane(),
            },
            Some("target pane `tmux:%9` is absent"),
        ),
        (
            crate::mux::SplitTarget::Session("room".into()),
            Some("target session `room` is absent"),
        ),
        (crate::mux::SplitTarget::Ambient, None),
    ];
    for (target, refusal) in cases {
        let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
            r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
case "$4" in
  display-message) printf '|\n' ;;
  split-window) printf '%%8\n' ;;
esac
"#,
        );
        let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
        backend.program = Some(shim);
        let label = format!("{target:?}");
        let result = backend.split_pane(crate::mux::SplitPaneOptions {
            target,
            ..Default::default()
        });
        let log = crate::mux::zellij::tests::support::shim_log(&temp);
        match refusal {
            Some(reason) => {
                assert_eq!(
                    result.as_ref().map_err(crate::mux::MuxErr::reason),
                    Err(Some(reason)),
                    "{label}: {result:?}"
                );
                assert!(!log.contains("split-window"), "{label}: {log}");
            }
            None => {
                assert!(result.is_ok(), "{label}: {result:?}");
                assert!(log.contains("split-window"), "{label}: {log}");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn companion_append_geometry_timeout_is_before_spawn() {
    let (temp, result) =
        companion_append_with_shim(r#"if [ "$4" = list-panes ]; then exec sleep 3; fi"#);
    assert!(
        matches!(
            &result,
            Err(crate::mux::CompanionAppendErr::BeforeSpawn(
                crate::mux::MuxErr::Timeout { timeout, .. }
            )) if *timeout == Duration::from_secs(2)
        ),
        "{result:?}"
    );
    let log = crate::mux::zellij::tests::support::shim_log(&temp);
    assert_eq!(
        log.lines().filter(|line| *line == "list-panes").count(),
        1,
        "{log}"
    );
    assert!(!log.contains("split-window"), "{log}");
}

#[cfg(unix)]
#[test]
fn companion_append_display_failure_is_before_spawn() {
    let (temp, result) = companion_append_with_shim(
        r#"if [ "$4" = display-message ]; then printf 'pane disappeared\n' >&2; exit 1; fi"#,
    );
    assert!(
        matches!(
            &result,
            Err(crate::mux::CompanionAppendErr::BeforeSpawn(
                crate::mux::MuxErr::Command { stderr, .. }
            )) if stderr.contains("pane disappeared")
        ),
        "{result:?}"
    );
    let log = crate::mux::zellij::tests::support::shim_log(&temp);
    assert_eq!(
        log.lines().filter(|line| *line == "list-panes").count(),
        1,
        "{log}"
    );
    assert_eq!(
        log.lines()
            .filter(|line| *line == "display-message")
            .count(),
        1,
        "{log}"
    );
    assert!(!log.contains("split-window"), "{log}");
}

#[cfg(unix)]
#[test]
fn companion_append_stack_batch_failure_is_before_spawn() {
    let (temp, result) = companion_append_with_shim(
        r#"if [ "$4" = set-option ]; then printf 'batch refused\n' >&2; exit 1; fi"#,
    );
    assert!(
        matches!(
            &result,
            Err(crate::mux::CompanionAppendErr::BeforeSpawn(
                crate::mux::MuxErr::Command { stderr, .. }
            )) if stderr.contains("batch refused")
        ),
        "{result:?}"
    );
    let log = crate::mux::zellij::tests::support::shim_log(&temp);
    assert_eq!(
        log.lines().filter(|line| *line == "set-option").count(),
        1,
        "{log}"
    );
    assert!(!log.contains("split-window"), "{log}");
}

#[cfg(unix)]
#[test]
fn companion_append_missing_pane_id_is_spawn_error() {
    let (temp, result) = companion_append_with_shim("");
    assert!(
        matches!(
            &result,
            Err(crate::mux::CompanionAppendErr::Spawn(crate::mux::MuxErr::Output { reason, .. }))
                if reason == "split-window did not print a pane id"
        ),
        "{result:?}"
    );
    let log = crate::mux::zellij::tests::support::shim_log(&temp);
    assert_eq!(
        log.lines().filter(|line| *line == "list-panes").count(),
        1,
        "{log}"
    );
    assert_eq!(
        log.lines()
            .filter(|line| *line == "display-message")
            .count(),
        1,
        "{log}"
    );
    assert_eq!(
        log.lines().filter(|line| *line == "split-window").count(),
        1,
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn birth_cwd_raced_reads_pass_once_the_path_settles() {
    let (temp, backend) =
        birth_cwd_shim(r#"if [ "$count" -le 3 ]; then printf '/\n'; else printf '/project\n'; fi"#);
    let result = backend.ensure_session(&session_options());
    assert!(
        result.is_ok(),
        "a transient cwd must not refuse birth: {result:?}"
    );
    assert_eq!(birth_cwd_read_count(&temp), 4);
}

#[cfg(unix)]
#[test]
fn birth_cwd_healthy_or_empty_read_is_single() {
    for response in ["printf '/project\\n'", ":"] {
        let (temp, backend) = birth_cwd_shim(response);
        let result = backend.ensure_session(&session_options());
        assert!(
            result.is_ok(),
            "a matching or unknown cwd passes: {result:?}"
        );
        assert_eq!(birth_cwd_read_count(&temp), 1);
    }
}

#[cfg(unix)]
#[test]
fn birth_cwd_stranding_server_refuses_after_the_bound() {
    let (temp, backend) = birth_cwd_shim("printf '/\\n'");
    let bound = Duration::from_millis(200);
    let started = Instant::now();
    let result = backend.verify_birth_cwd_within("rimz-test", Path::new("/project"), bound);
    assert!(started.elapsed() >= bound, "refused before the bound");
    let MuxErr::ServerCwdUnusable {
        session,
        requested,
        actual,
        socket,
    } = result.expect_err("a persistent mismatch must refuse birth")
    else {
        panic!("expected ServerCwdUnusable");
    };
    assert_eq!(session, "rimz-test");
    assert_eq!(requested, Path::new("/project"));
    assert_eq!(actual, Path::new("/"));
    assert_eq!(socket, backend.socket);
    assert!(birth_cwd_read_count(&temp) > 1);
}

#[cfg(unix)]
#[test]
fn birth_cwd_empty_reread_passes() {
    let (temp, backend) = birth_cwd_shim(r#"if [ "$count" = 1 ]; then printf '/\n'; fi"#);
    let result = backend.ensure_session(&session_options());
    assert!(
        result.is_ok(),
        "an unreadable reread is unknown, not unsafe: {result:?}"
    );
    assert_eq!(birth_cwd_read_count(&temp), 2);
}

#[cfg(unix)]
#[test]
fn birth_cwd_slow_first_read_still_gets_a_reread() {
    let (temp, backend) = birth_cwd_shim(
        r#"if [ "$count" = 1 ]; then sleep 0.1; printf '/\n'; else printf '/project\n'; fi"#,
    );
    let result = backend.verify_birth_cwd_within(
        "rimz-test",
        Path::new("/project"),
        Duration::from_millis(25),
    );
    assert!(
        result.is_ok(),
        "a slow first read must not spend the reread bound: {result:?}"
    );
    assert_eq!(birth_cwd_read_count(&temp), 2);
}

#[cfg(unix)]
#[test]
fn birth_cwd_reread_spawn_failure_propagates() {
    let (temp, backend) = birth_cwd_shim("rm \"$0\"; printf '/\\n'");
    let result =
        backend.verify_birth_cwd_within("rimz-test", Path::new("/project"), Duration::ZERO);
    assert!(
        matches!(result, Err(MuxErr::NotInstalled { .. })),
        "a reread spawn failure must propagate: {result:?}"
    );
    assert_eq!(birth_cwd_read_count(&temp), 1);
}

#[cfg(unix)]
#[test]
fn ensure_session_does_not_ignore_global_environment_repair_failure() {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\nif [ \"$4\" = set-environment ] && [ \"$5\" = -g ]; then printf 'error connecting to server (Permission denied)\\n' >&2; exit 1; fi\n",
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    let opts = session_options();
    assert!(
        matches!(
            backend.ensure_session(&opts),
            Err(MuxErr::SocketConnectDenied { .. })
        ),
        "only the pre-birth no-server error may be ignored"
    );
}

#[cfg(unix)]
#[test]
fn session_listing_preserves_socket_connect_errors() {
    let cases = [
        ("no server running on /socket with spaces", "absent"),
        (
            "error connecting to /socket with spaces (No such file or directory)",
            "absent",
        ),
        (
            "error connecting to /socket with spaces (Permission denied)",
            "Permission denied",
        ),
        (
            "error connecting to /socket with spaces (Operation not permitted)",
            "Operation not permitted",
        ),
        (
            "error connecting to /socket with spaces (Too many open files)",
            "command",
        ),
    ];
    let results: Vec<_> = cases
        .into_iter()
        .map(|(stderr, expected)| {
            let (_temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
                "#!/bin/sh\nprintf '%s\\n' '{stderr}' >&2\nexit 1\n"
            ));
            let mut backend = TmuxBackend::with_socket("/socket with spaces");
            backend.program = Some(shim);
            let result = backend.list_sessions_within(Duration::from_secs(1));
            let correct = match &result {
                Ok(sessions) => expected == "absent" && sessions.is_empty(),
                Err(MuxErr::Command { .. }) => expected == "command",
                Err(MuxErr::SocketConnectDenied {
                    mux,
                    socket,
                    reason,
                }) => {
                    *mux == MuxName::Tmux
                        && socket == Path::new("/socket with spaces")
                        && reason == expected
                }
                Err(_) => false,
            };
            (stderr, correct, result)
        })
        .collect();
    assert!(
        results.iter().all(|(_, correct, _)| *correct),
        "{results:?}"
    );

    let (_temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\nprintf 'other-room\\nrimz-test\\n'\n",
    );
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);
    assert_eq!(
        backend.list_sessions().unwrap(),
        ["other-room", "rimz-test"]
    );
    assert_eq!(
        backend.session_liveness("rimz-test").unwrap(),
        crate::mux::SessionLiveness::Live
    );
    assert_eq!(
        backend.session_liveness("missing").unwrap(),
        crate::mux::SessionLiveness::Absent
    );
}

#[cfg(unix)]
#[test]
fn session_liveness_does_not_fold_socket_denial_into_absence() {
    let (_temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        "#!/bin/sh\nprintf 'error connecting to /test/socket (Operation not permitted)\\n' >&2\nexit 1\n",
    );
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);
    assert!(matches!(
        backend.session_liveness("rimz-test"),
        Err(MuxErr::SocketConnectDenied { .. })
    ));
}

#[cfg(unix)]
#[test]
fn kill_session_only_tolerates_missing_sessions_and_servers() {
    let cases = [
        ("can't find session: rimz-test", "absent"),
        ("no server running on /test/socket", "absent"),
        (
            "error connecting to /test/socket (No such file or directory)",
            "absent",
        ),
        (
            "error connecting to /test/socket (Permission denied)",
            "Permission denied",
        ),
        (
            "error connecting to /test/socket (Operation not permitted)",
            "Operation not permitted",
        ),
        (
            "error connecting to /test/socket (Too many open files)",
            "command",
        ),
    ];
    let results: Vec<_> = cases
        .into_iter()
        .map(|(stderr, expected)| {
            let (_temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
                "#!/bin/sh\nprintf '%s\\n' \"{stderr}\" >&2\nexit 1\n"
            ));
            let mut backend = TmuxBackend::with_socket("/test/socket");
            backend.program = Some(shim);
            let result = backend.kill_session("rimz-test");
            let correct = match &result {
                Ok(()) => expected == "absent",
                Err(MuxErr::Command { .. }) => expected == "command",
                Err(MuxErr::SocketConnectDenied {
                    mux,
                    socket,
                    reason,
                }) => {
                    *mux == MuxName::Tmux
                        && socket == Path::new("/test/socket")
                        && reason == expected
                }
                Err(_) => false,
            };
            (stderr, correct, result)
        })
        .collect();
    assert!(
        results.iter().all(|(_, correct, _)| *correct),
        "{results:?}"
    );
}

#[cfg(unix)]
#[test]
fn list_panes_reports_a_missing_session_or_server_as_session_not_found() {
    let cases = [
        ("can't find session: rimz-test", "absent"),
        ("can't find window: rimz-test", "absent"),
        ("no server running on /test/socket", "absent"),
        (
            "error connecting to /test/socket (No such file or directory)",
            "absent",
        ),
        (
            "error connecting to /test/socket (Permission denied)",
            "denied",
        ),
        ("server exited unexpectedly", "command"),
    ];
    let results: Vec<_> = cases
        .into_iter()
        .map(|(stderr, expected)| {
            let (_temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
                "#!/bin/sh\nprintf '%s\\n' \"{stderr}\" >&2\nexit 1\n"
            ));
            let mut backend = TmuxBackend::with_socket("/test/socket");
            backend.program = Some(shim);
            let result = backend.list_panes(crate::mux::PaneListOptions {
                session_name: Some("rimz-test".to_owned()),
                ..crate::mux::PaneListOptions::default()
            });
            let correct = match &result {
                Err(MuxErr::SessionNotFound { session }) => {
                    expected == "absent" && session == "rimz-test"
                }
                Err(MuxErr::SocketConnectDenied { .. }) => expected == "denied",
                Err(MuxErr::Command { .. }) => expected == "command",
                _ => false,
            };
            (stderr, correct, result.err())
        })
        .collect();
    assert!(
        results.iter().all(|(_, correct, _)| *correct),
        "{results:?}"
    );
}

#[test]
fn rename_tab_targets_the_anchor_pane_and_encodes_the_name() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
    let spec = backend
        .rename_window_command(&pane, "#feat:one.2 ✓")
        .expect("tmux pane");

    assert_eq!(
        verb_args(&spec),
        ["rename-window", "-t", "%7", "##feat-one-2 ✓"]
    );
}

#[test]
fn tab_claim_pins_the_verbatim_pane_title_not_the_tab_name() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
    let claim = backend
        .claim_window_command(&pane, "#feat:one.2", &"opus.fast (@brave-fox)".into())
        .expect("tmux pane");
    assert_eq!(
        verb_args(&claim),
        [
            "set-option",
            "-p",
            "-t",
            "%7",
            "@rimz_title",
            "opus.fast (@brave-fox)",
            ";",
            "set-option",
            "-pu",
            "-t",
            "%7",
            "@rimz_origin",
            ";",
            "set-option",
            "-pu",
            "-t",
            "%7",
            "@rimz_title_lead",
            ";",
            "set-option",
            "-pu",
            "-t",
            "%7",
            "@rimz_title_rest",
            ";",
            "rename-window",
            "-t",
            "%7",
            "##feat-one-2",
            ";",
            "set-option",
            "-w",
            "-t",
            "%7",
            "@rimz_tab_base",
            "#feat-one-2",
            ";",
            "set-option",
            "-w",
            "-t",
            "%7",
            "@rimz_tab_founders",
            "%7",
        ]
    );
}

#[test]
fn tab_claim_publishes_the_origin_parts() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let launch = crate::agents::LaunchParams {
        team: Some("recon".into()),
        role: Some("planner".into()),
        ..Default::default()
    };
    let title = crate::agents::pane_title::title(
        crate::agents::pane_title::Seat::from_launch(&kind, Some("swift-otter"), &launch),
        &[],
    );
    let claim = backend
        .claim_window_command(&pane, "team:recon", &title)
        .unwrap();
    assert_eq!(
        verb_args(&claim)
            .iter()
            .take(27)
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "set-option",
            "-p",
            "-t",
            "%7",
            "@rimz_title",
            "recon · planner (@swift-otter)",
            ";",
            "set-option",
            "-p",
            "-t",
            "%7",
            "@rimz_origin",
            "team",
            ";",
            "set-option",
            "-p",
            "-t",
            "%7",
            "@rimz_title_lead",
            "recon",
            ";",
            "set-option",
            "-p",
            "-t",
            "%7",
            "@rimz_title_rest",
            " · planner (@swift-otter)",
        ]
    );
}

#[test]
fn tab_release_clears_all_window_and_pane_title_pins() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
    let release = backend
        .release_window_command(&pane, "zsh")
        .expect("tmux pane");
    assert_eq!(
        verb_args(&release)[15..],
        [
            "@rimz_tab_base",
            ";",
            "set-option",
            "-wu",
            "-t",
            "%7",
            "@rimz_tab_founders",
            ";",
            "set-option",
            "-wU",
            "-t",
            "%7",
            "@rimz_title",
            ";",
            "set-option",
            "-wU",
            "-t",
            "%7",
            "@rimz_origin",
            ";",
            "set-option",
            "-wU",
            "-t",
            "%7",
            "@rimz_title_lead",
            ";",
            "set-option",
            "-wU",
            "-t",
            "%7",
            "@rimz_title_rest",
        ]
    );
}

#[test]
fn rebuild_updates_the_base_inside_the_observed_name_guard() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
    let rebuild = backend
        .rebuild_window_command(&pane, "peer.fast ?", "peer-fast")
        .expect("tmux pane");
    let guarded = backend
        .window_name_guarded_command(&pane, "founder", "peer.fast ?", &rebuild)
        .expect("guard");
    assert_eq!(
        verb_args(&guarded)[19],
        "'rename-window' '-t' '%7' '#{@rimz_rename_target}' ; 'set-option' '-w' '-t' '%7' '@rimz_tab_base' 'peer-fast'"
    );
}

#[test]
fn release_clears_ownership_inside_the_observed_name_guard() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
    let release = backend
        .release_window_command(&pane, "sh")
        .expect("release");
    let guarded = backend
        .window_name_guarded_command(&pane, "opus", "sh", &release)
        .expect("guard");
    let command = &verb_args(&guarded)[19];
    assert!(
        command.contains("'set-option' '-wu' '-t' '%7' '@rimz_tab_base'"),
        "{command}"
    );
    assert!(
        command.contains("'set-option' '-wu' '-t' '%7' '@rimz_tab_founders'"),
        "{command}"
    );
}

#[test]
fn projected_rename_runs_under_one_window_name_check() {
    let backend = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
    for (observed, name) in [
        ("#feat ?", "#feat"),
        ("a_b", "a_b ✓"),
        ("x}y", "{x}"),
        ("it's ⢿", "it's"),
    ] {
        let rename = backend
            .rename_window_command(&pane, name)
            .expect("tmux pane");
        let guarded = backend
            .window_name_guarded_command(&pane, observed, name, &rename)
            .expect("guard");
        let target_name = name.replace([':', '.'], "-");
        assert_eq!(
            verb_args(&guarded),
            [
                "set-option",
                "-w",
                "-t",
                "%7",
                "@rimz_rename_observed",
                observed,
                ";",
                "set-option",
                "-w",
                "-t",
                "%7",
                "@rimz_rename_target",
                target_name.as_str(),
                ";",
                "if-shell",
                "-F",
                "-t",
                "%7",
                "#{==:#{window_name},#{@rimz_rename_observed}}",
                "'rename-window' '-t' '%7' '#{@rimz_rename_target}'",
                ";",
                "set-option",
                "-wu",
                "-t",
                "%7",
                "@rimz_rename_observed",
                ";",
                "set-option",
                "-wu",
                "-t",
                "%7",
                "@rimz_rename_target",
            ],
            "names travel as option values, never as command syntax"
        );
    }
}

#[test]
fn readonly_attach_blocks_input_and_ignores_viewer_size() {
    let spec = TmuxBackend::with_socket("/run/user/1000/rimz/tmux/server")
        .attach_readonly_command("rimz-test");

    assert_eq!(
        verb_args(&spec),
        ["attach", "-t", "rimz-test", "-r", "-f", "ignore-size"]
    );
}

#[test]
fn the_managed_endpoint_needs_no_workspace_to_reconstruct() {
    let runtime_root = Path::new("/run/user/1000");
    assert_eq!(
        managed_server_socket_path_under(runtime_root),
        PathBuf::from("/run/user/1000/rimz/tmux/server"),
    );
    assert_ne!(
        managed_server_socket_path_under(Path::new("/tmp/rimz-sandbox/runtime")),
        managed_server_socket_path_under(runtime_root),
    );
}

#[test]
fn legacy_conflict_recovery_is_scoped_to_the_one_session() {
    let conflict = LegacySessionConflict {
        session: "rimz-project-a1b2c3".to_owned(),
        socket: PathBuf::from("/tmp/tmux-1000/default"),
    };

    assert_eq!(
        conflict.recovery_command(),
        "tmux -S /tmp/tmux-1000/default kill-session -t rimz-project-a1b2c3",
    );
    assert!(!conflict.recovery_command().contains("kill-server"));
}

#[test]
fn default_server_socket_path_uses_tmux_default_layout() {
    assert_eq!(
        default_server_socket_path_from(Path::new("/tmp"), 1001),
        PathBuf::from("/tmp/tmux-1001/default"),
    );
}

#[test]
fn tmux_var_parser_extracts_a_nonempty_socket() {
    assert_eq!(
        socket_path_from_tmux_var("/tmp/tmux-1001/default,42,3"),
        Some(PathBuf::from("/tmp/tmux-1001/default")),
    );
    assert_eq!(
        socket_path_from_tmux_var("/tmp/tmux-1001/default"),
        Some(PathBuf::from("/tmp/tmux-1001/default")),
    );
    assert_eq!(
        socket_path_from_tmux_var(" /tmp/tmux-1001/default ,42,3"),
        Some(PathBuf::from("/tmp/tmux-1001/default")),
    );
    assert_eq!(socket_path_from_tmux_var(",42,3"), None);
    assert_eq!(socket_path_from_tmux_var(""), None);
}

#[test]
fn equal_splits_size_each_remaining_run() {
    let sizes = |pane_count| {
        (1..pane_count)
            .map(|index| window::equal_split_size(pane_count, index))
            .collect::<Vec<_>>()
    };

    assert_eq!(sizes(2), ["50%"]);
    assert_eq!(sizes(3), ["66%", "50%"]);
    assert_eq!(sizes(4), ["75%", "66%", "50%"]);
}

#[test]
fn even_column_heights_reserve_separators_and_distribute_remainder_last() {
    assert_eq!(window::even_column_heights(50, 3), [16, 16, 16]);
    assert_eq!(window::even_column_heights(51, 3), [16, 16, 17]);
    assert_eq!(window::even_column_heights(52, 3), [16, 17, 17]);
}

#[test]
fn even_split_sizes_hand_each_split_the_cells_its_remaining_panes_need() {
    assert_eq!(window::even_split_sizes(181, 3), [121, 60]);
    assert_eq!(window::even_split_sizes(66, 2), [33]);
    assert_eq!(window::even_split_sizes(50, 3), [33, 16]);
    assert!(window::even_split_sizes(50, 1).is_empty());
    assert_eq!(window::even_split_sizes(1, 3), [2, 1]);
}

#[test]
fn version_parser_and_floor_hold() {
    assert_eq!(parse_version("tmux 3.5a"), Some((3, 5, 0)));
    assert_eq!(parse_version("tmux 3.2"), Some((3, 2, 0)));
    assert_eq!(parse_version("  tmux 3.4  \n"), Some((3, 4, 0)));
    assert_eq!(parse_version("tmux 2.9a"), Some((2, 9, 0)));
    assert_eq!(parse_version("garbage"), None);

    assert!((3, 5, 0) >= MIN_TMUX_VERSION);
    assert!((3, 6, 0) >= MIN_TMUX_VERSION);
    assert!((3, 4, 0) < MIN_TMUX_VERSION);
    assert!((3, 2, 0) < MIN_TMUX_VERSION);
}

#[test]
fn window_name_neutralizes_tmux_target_separators() {
    use crate::mux::tab_name::tmux_window_name;

    assert_eq!(tmux_window_name("run: codex"), "run- codex");
    assert_eq!(tmux_window_name("feat: split.ci"), "feat- split-ci");
    assert_eq!(tmux_window_name("plain-name"), "plain-name");
}

#[test]
fn window_name_arg_encodes_literal_hashes_after_sanitizing() {
    use super::window::window_name_arg;

    assert_eq!(window_name_arg("#feat: split.ci##"), "##feat- split-ci####");
    assert_eq!(window_name_arg("plain-name"), "plain-name");
}

#[test]
fn open_tab_rejects_an_empty_layout() {
    use std::path::{Path, PathBuf};

    use crate::ids::WorkspaceId;
    use crate::mux::{
        LayoutColumn, LayoutPanes, MuxBackend, MuxErr, PaneCmd, SidebarPaneOptions, TabOptions,
    };

    let backend = TmuxBackend::with_socket("/nonexistent/rimz-open-tab.sock");
    let sidebar = SidebarPaneOptions {
        runtime: crate::disk::paths::RuntimePaths::under(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-empty")),
            tempfile::tempdir().expect("runtime root").path(),
        )
        .expect("runtime paths"),
        session_name: "rimz-empty".to_owned(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/tmp/rimz-empty")),
        project_root: PathBuf::from("/tmp/rimz-empty"),
        extra_env: Default::default(),
        cwd: PathBuf::from("/tmp/rimz-empty"),
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(20).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: PathBuf::from("/bin/true"),
        pristine_birth: false,
        config: crate::config::MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms: None,
    };
    let tab = |columns: Vec<Vec<PaneCmd>>| TabOptions {
        env: Default::default(),
        title: "work".to_owned(),
        panes: LayoutPanes {
            columns: columns
                .into_iter()
                .map(|panes| LayoutColumn {
                    panes,
                    stacked: false,
                })
                .collect(),
            focused_pane: 0,
        },
        focus: true,
        after: None,
        sidebar: sidebar.clone(),
    };

    let err = backend
        .open_tab(&tab(Vec::new()))
        .expect_err("no columns must error");
    assert!(
        matches!(err, MuxErr::Output { ref reason, .. } if reason.contains("no columns")),
        "expected a no-columns Output error, got {err:?}",
    );

    let err = backend
        .open_tab(&tab(vec![Vec::new()]))
        .expect_err("an empty column must error");
    assert!(
        matches!(err, MuxErr::Output { ref reason, .. } if reason.contains("empty column")),
        "expected an empty-column Output error, got {err:?}",
    );
}

#[cfg(unix)]
#[test]
fn new_window_anchors_stay_in_the_target_session() {
    for (session, anchor_session, missing, anchored) in [
        ("room", "other-room", false, false),
        ("room", "room", false, true),
        ("room with spaces", "room with spaces", false, true),
        ("room", "", true, false),
    ] {
        let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$@" >> "$dir/argv"
if [ "$4" = display-message ]; then
    if [ '{missing}' = true ]; then exit 1; fi
    if [ "$8" = '#{{window_id}}' ]; then
        printf '@17\n'
    else
        printf '%s\n' '{anchor_session} @17'
    fi
elif [ "$4" = new-window ]; then
    printf '@23 %%24\n'
fi
"#
        ));
        let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
        backend.program = Some(shim);
        let anchor = crate::PaneId::from_parts(crate::MuxName::Tmux, "%7");
        let opened = backend
            .open_named_window(
                session,
                "new",
                Path::new("/project"),
                &["true".to_owned()],
                Some(&anchor),
                &Default::default(),
            )
            .expect("an unusable anchor must not fail the launch");
        assert_eq!(opened.window_id, "@23");
        assert_eq!(opened.first_pane, "%24");
        let log = std::fs::read_to_string(temp.path().join("argv")).unwrap();
        let args = log.lines().collect::<Vec<_>>();
        let new_window = args.iter().position(|arg| *arg == "new-window").unwrap();
        let command = &args[new_window..];
        let target = command.iter().position(|arg| *arg == "-t").unwrap() + 1;
        assert_eq!(command[target], if anchored { "@17" } else { session });
        assert_eq!(command.contains(&"-a"), anchored);
    }
}

#[test]
fn version_serves_the_memoized_probe() {
    let backend = TmuxBackend::default();
    backend
        .version
        .set("tmux 9.9".to_owned())
        .expect("a fresh instance has not probed yet");
    assert_eq!(backend.version().expect("cached version"), "tmux 9.9");
}

#[test]
fn list_panes_scopes_session_without_server_wide_flag() {
    let backend = TmuxBackend::default();

    let session_spec = backend.list_panes_command(Some("rimz-room"));
    let session_args = verb_args(&session_spec);
    assert_eq!(
        &session_args[..5],
        ["list-panes", "-s", "-t", "rimz-room", "-F"]
    );
    assert!(!session_args.iter().any(|arg| arg == "-a"));
    assert!(session_args[5].contains(
        ",#{s/,/_/g:#{?#{@rimz_title},#{@rimz_title},#{pane_title}}},#{pane_floating_flag},"
    ));

    let server_spec = backend.list_panes_command(None);
    assert_eq!(&verb_args(&server_spec)[..3], ["list-panes", "-a", "-F"]);
}

#[cfg(unix)]
#[test]
fn reconcile_samples_liveness_once_after_the_native_listing() {
    use crate::mux::{SidebarLiveness, SidebarLivenessSource, SidebarPaneOptions};
    use std::cell::Cell;

    struct AfterListing<'a> {
        temp: &'a tempfile::TempDir,
        samples: Cell<usize>,
    }
    impl SidebarLivenessSource for AfterListing<'_> {
        fn sample(&self) -> SidebarLiveness {
            self.samples.set(self.samples.get() + 1);
            let log = std::fs::read_to_string(self.temp.path().join("argv")).unwrap_or_default();
            let mut live = SidebarLiveness::default();
            if log.lines().any(|line| line == "list-panes") {
                live.young_panes
                    .insert(crate::PaneId::from_parts(MuxName::Tmux, "%1"));
            }
            live
        }
    }

    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$4" >> "$dir/argv"
if [ "$4" = list-panes ]; then
  printf '%s\n' 'rimz-test,@0,%1,rimz,/,1,work,rimz-sidebar,0' 'rimz-test,@0,%2,sh,/,2,work,shell,0'
fi
"#,
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim.clone());
    let workspace_id = crate::WorkspaceId::from_project_root(temp.path());
    let opts = SidebarPaneOptions {
        runtime: crate::RuntimePaths::under(workspace_id.clone(), temp.path()).unwrap(),
        session_name: "rimz-test".to_owned(),
        workspace_id,
        project_root: temp.path().to_path_buf(),
        extra_env: Default::default(),
        cwd: temp.path().to_path_buf(),
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(72).unwrap(),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: shim,
        pristine_birth: false,
        config: Default::default(),
        resume_tabs: Vec::new(),
        refresh_ms: None,
    };
    let live = AfterListing {
        temp: &temp,
        samples: Cell::new(0),
    };
    let report = backend
        .reconcile_sidebars(&opts, &live, crate::mux::ReconcileScope::Full)
        .unwrap();
    let log = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    assert_eq!(live.samples.get(), 1);
    assert!(
        !log.contains("split-window") && !log.contains("kill-pane"),
        "{log}"
    );
    assert_eq!(log.lines().filter(|line| *line == "list-panes").count(), 1);
    assert_eq!(report, crate::mux::SidebarRecovery::default());
}

#[cfg(unix)]
#[test]
fn close_duplicates_kills_only_unkept_sidebars_and_records_a_failed_close() {
    use crate::mux::{SidebarLiveness, SidebarRepairFailure};

    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
printf '%s\n' "$*" >> "$dir/argv"
case "$1" in
  list-panes)
    printf '%s\n' \
      'rimz-test,@0,%1,rimz,/,1,work,rimz-sidebar,0' \
      'rimz-test,@0,%2,sh,/,2,work,shell,0' \
      'rimz-test,@0,%3,rimz,/,3,work,rimz-sidebar,0' \
      'rimz-test,@1,%4,rimz,/,4,solo,rimz-sidebar,0' \
      'rimz-test,@1,%5,sh,/,5,solo,shell,0' \
      'rimz-test,@2,%6,rimz,/,6,stuck,rimz-sidebar,0' \
      'rimz-test,@2,%7,rimz,/,7,stuck,rimz-sidebar,0' \
      'rimz-test,@2,%8,sh,/,8,stuck,shell,0' \
      'rimz-test,@3,%9,rimz,/,9,unclaimed,rimz-sidebar,0' \
      'rimz-test,@3,%10,rimz,/,10,unclaimed,rimz-sidebar,0' \
      'rimz-test,@3,%11,sh,/,11,unclaimed,shell,0'
    ;;
  kill-pane)
    [ "$3" = %7 ] && { echo 'refused' >&2; exit 1; }
    ;;
esac
exit 0
"#,
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    let tmux = |raw: &str| crate::PaneId::from_parts(MuxName::Tmux, raw);
    let live = SidebarLiveness {
        claimed_panes: ["%3", "%1", "%4", "%6"].map(tmux).into(),
        ..SidebarLiveness::default()
    };
    let workspace_id = crate::WorkspaceId::from_project_root(temp.path());

    let report = backend
        .close_duplicate_sidebars("rimz-test", &workspace_id, &live)
        .unwrap();

    let log = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert!(lines[0].starts_with("list-panes -s -t rimz-test"), "{log}");
    assert_eq!(
        lines[1..],
        ["kill-pane -t %3", "kill-pane -t %7"],
        "one listing, then closes only: no hook, width, split, or geometry read",
    );
    assert_eq!(report.closed, 1);
    assert_eq!(report.failed, 1, "the failed close stops the pass");
    assert_eq!(report.recovered, 0);
    assert_eq!(
        report.repairs,
        [crate::mux::SidebarViewRepair {
            view: "@0".to_owned(),
            closed: vec![tmux("%3")],
            added: None,
        }],
    );
    assert_eq!(report.failures.len(), 1);
    let SidebarRepairFailure {
        view, step, pane, ..
    } = &report.failures[0];
    assert_eq!(
        (view.as_str(), *step, pane.clone()),
        (
            "@2",
            crate::diag::record::SidebarRepairStep::Close,
            Some(tmux("%7"))
        ),
    );
}

#[test]
fn client_view_uses_a_printable_field_separator() {
    let spec = TmuxBackend::default().client_view_command(Some("rimz-room"));
    assert_eq!(
        verb_args(&spec),
        [
            "list-clients",
            "-F",
            "#{client_name}|#{pane_id}|#{client_activity}|#{client_key_table}|#{pane_mode}|#{client_flags}",
            "-t",
            "rimz-room",
        ],
    );
}

#[test]
fn sidebar_geometry_probe_is_one_session_scoped_command() {
    let backend = TmuxBackend::default();

    let spec = backend.session_pane_geometries_command("rimz-room");
    assert_eq!(
        verb_args(&spec),
        [
            "list-panes",
            "-s",
            "-t",
            "rimz-room",
            "-F",
            "#{pane_id} #{window_id} #{pane_width} #{window_width} #{==:#{pane_title},rimz-sidebar}",
        ],
    );
}

#[test]
fn sidebar_geometry_probe_parser_requires_five_typed_fields() {
    use super::window::{TmuxPaneGeometry, parse_tmux_pane_geometry};

    assert_eq!(
        parse_tmux_pane_geometry("%3 @1 72 240 1"),
        Some(TmuxPaneGeometry {
            pane_id: "%3".to_owned(),
            window_id: "@1".to_owned(),
            pane_width: 72,
            window_width: 240,
            is_sidebar: true,
        }),
    );
    assert_eq!(parse_tmux_pane_geometry("%3 @1 wide 240 1"), None);
    assert_eq!(parse_tmux_pane_geometry("%3 @1 72 240 0 extra"), None);
}

#[cfg(unix)]
#[test]
fn tab_of_a_pane_is_closed_by_killing_its_window() {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
printf '%s\n' "$*" >> "$dir/argv"
exit 0
"#,
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    let pane = crate::PaneId::from_parts(MuxName::Tmux, "%7");
    crate::mux::MuxBackend::close_tab_of_pane(&backend, "rimz-test", &pane).unwrap();
    let log = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    assert_eq!(log.lines().collect::<Vec<_>>(), ["kill-window -t %7"]);
}

#[cfg(unix)]
#[test]
fn seed_resume_windows_opens_namesakes_skips_replays_and_survives_a_failed_open() {
    use crate::mux::{LayoutColumn, LayoutPanes, PaneCmd, ResumeTab, SidebarPaneOptions};
    use std::collections::BTreeMap;

    let working_glyph = crate::theme::unicode_glyph(crate::config::GlyphRole::StatusWorking);
    let make_tab = |label: &str, cmd: &str| ResumeTab {
        label: label.to_owned(),
        cwd: PathBuf::from("/repo"),
        env: BTreeMap::new(),
        layout: LayoutPanes {
            columns: vec![LayoutColumn {
                panes: vec![PaneCmd {
                    argv: vec![cmd.to_owned()],
                    name: None,
                }],
                stacked: false,
            }],
            focused_pane: 0,
        },
    };

    let run =
        |existing: &str, fail_first: bool, tabs: Vec<ResumeTab>| -> (Vec<String>, Vec<String>) {
            let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
                r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
printf '%s\n' "$*" >> "$dir/argv"
case "$1" in
  list-windows)
    cat "$dir/windows"
    exit 0
    ;;
  new-window)
    count=0
    [ -f "$dir/count" ] && count=$(cat "$dir/count")
    count=$((count + 1))
    printf '%s' "$count" > "$dir/count"
    printf '%s\n' "$*" >> "$dir/opens"
    if [ -f "$dir/fail-first" ] && [ "$count" -eq 1 ]; then
      echo "simulated failure" >&2
      exit 1
    fi
    printf '@%s %%%s\n' "$count" "$count"
    exit 0
    ;;
esac
exit 0
"#,
            );
            std::fs::write(temp.path().join("windows"), existing).unwrap();
            if fail_first {
                std::fs::write(temp.path().join("fail-first"), "").unwrap();
            }
            let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
            backend.program = Some(shim.clone());
            let workspace_id = crate::WorkspaceId::from_project_root(temp.path());
            let opts = SidebarPaneOptions {
                runtime: crate::RuntimePaths::under(workspace_id.clone(), temp.path()).unwrap(),
                session_name: "rimz-test".to_owned(),
                workspace_id,
                project_root: temp.path().to_path_buf(),
                extra_env: Default::default(),
                cwd: temp.path().to_path_buf(),
                target: crate::mux::SidebarTarget {
                    share: crate::mux::WidthPermille::from_percent(25),
                    max_cols: std::num::NonZeroU16::new(72).unwrap(),
                    pinned: false,
                },
                max_percent: 50,
                detected_view_size: None,
                rimz_bin: shim,
                pristine_birth: true,
                config: Default::default(),
                resume_tabs: tabs,
                refresh_ms: None,
            };
            backend.seed_resume_windows(&opts);
            let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap_or_default();
            assert!(
                argv.lines().any(|line| {
                    line == "list-windows -t rimz-test -F #{!=:#{@rimz_tab_base},}\t#{window_name}"
                }),
                "seed_resume_windows must probe RimZ ownership on list-windows; got {argv:?}",
            );
            let opens = std::fs::read_to_string(temp.path().join("opens"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect();
            let selects = argv
                .lines()
                .filter(|line| line.starts_with("select-window "))
                .map(str::to_owned)
                .collect();
            (opens, selects)
        };

    let two_coders = || vec![make_tab("coder", "cmd-1"), make_tab("coder", "cmd-2")];
    let replay_windows = format!("0\tzsh\n1\tcoder\n1\tcoder {working_glyph}\n");
    let one_existing = format!("0\tzsh\n1\tcoder {working_glyph}\n");

    let actual = [
        (
            "pristine opens both namesakes",
            run("0\tzsh\n", false, two_coders()),
        ),
        (
            "replay with both open skips both",
            run(&replay_windows, false, two_coders()),
        ),
        (
            "one existing claims one and opens the second",
            run(&one_existing, false, two_coders()),
        ),
        (
            "failed first open does not suppress the next namesake",
            run("0\tzsh\n", true, two_coders()),
        ),
        (
            "sanitized existing window claims one matching planned tab",
            run(
                "0\tzsh\n1\tteam-foo\n",
                false,
                vec![make_tab("team:foo", "cmd-1"), make_tab("team:foo", "cmd-2")],
            ),
        ),
        (
            "unowned birth shell window does not claim a same-named planned tab",
            run("0\tzsh\n", false, vec![make_tab("zsh", "cmd-1")]),
        ),
    ]
    .map(|(case, (opens, selects))| (case, opens.len(), selects));

    assert_eq!(
        actual,
        [
            (
                "pristine opens both namesakes",
                2,
                vec!["select-window -t @1".to_owned()]
            ),
            ("replay with both open skips both", 0, vec![]),
            (
                "one existing claims one and opens the second",
                1,
                vec!["select-window -t @1".to_owned()]
            ),
            (
                "failed first open does not suppress the next namesake",
                2,
                vec!["select-window -t @2".to_owned()],
            ),
            (
                "sanitized existing window claims one matching planned tab",
                1,
                vec!["select-window -t @1".to_owned()],
            ),
            (
                "unowned birth shell window does not claim a same-named planned tab",
                1,
                vec!["select-window -t @1".to_owned()],
            ),
        ]
    );
}

#[cfg(unix)]
#[test]
fn tmux_cmd_resolves_per_frame_path() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let dir_a = temp.path().join("bin-a");
    let dir_b = temp.path().join("bin-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let tmux_a = dir_a.join("tmux");
    let tmux_b = dir_b.join("tmux");
    for bin in [&tmux_a, &tmux_b] {
        std::fs::write(bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let socket = temp.path().join("server");

    let first = crate::utils::env::with_frame(
        BTreeMap::from([("PATH".to_owned(), dir_a.display().to_string())]),
        temp.path().to_path_buf(),
        || tmux_cmd(&socket).program,
    );
    let second = crate::utils::env::with_frame(
        BTreeMap::from([("PATH".to_owned(), dir_b.display().to_string())]),
        temp.path().to_path_buf(),
        || tmux_cmd(&socket).program,
    );

    assert_eq!(PathBuf::from(first), tmux_a);
    assert_eq!(PathBuf::from(second), tmux_b);
}

#[cfg(unix)]
#[test]
fn apply_room_options_batches_sections_in_frozen_order() {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$4" = show-options ] && [ "$5" = -s ] && [ "$6" = terminal-features ]; then
    printf 'terminal-features[8] *:sync\n'
    exit 0
fi
if [ ! -f "$dir/batch" ]; then
    shift 3
    printf '%s\n' "$@" > "$dir/batch"
fi
exit 0
"#,
    );
    let mut backend = TmuxBackend::with_socket("/test/socket");
    backend.program = Some(shim);

    backend
        .apply_room_options("rimz-test", &MultiplexerConfig::default())
        .expect("apply room options");

    let raw = std::fs::read_to_string(temp.path().join("batch")).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    let actual: Vec<Vec<String>> = lines
        .split(|word| *word == ";")
        .map(|cmd| cmd.iter().map(|word| (*word).to_owned()).collect())
        .collect();

    let mut expected: Vec<Vec<String>> = vec![
        vec![
            "set-option".into(),
            "-s".into(),
            "focus-events".into(),
            "on".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "set-clipboard".into(),
            "on".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "extended-keys".into(),
            "on".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "extended-keys-format".into(),
            "csi-u".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "escape-time".into(),
            "10".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "user-keys[240]".into(),
            "\u{1b}[27u".into(),
        ],
        vec![
            "set-option".into(),
            "-su".into(),
            "terminal-features[8]".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "terminal-features[240]".into(),
            "*:sync".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "terminal-features[241]".into(),
            "*:extkeys".into(),
        ],
        vec![
            "set-option".into(),
            "-s".into(),
            "terminal-features[242]".into(),
            "*:hyperlinks".into(),
        ],
        vec![
            "set-option".into(),
            "-t".into(),
            "rimz-test".into(),
            "mouse".into(),
            "on".into(),
        ],
        vec![
            "set-option".into(),
            "-t".into(),
            "rimz-test".into(),
            "history-limit".into(),
            "100000".into(),
        ],
        vec![
            "set-option".into(),
            "-t".into(),
            "rimz-test".into(),
            "renumber-windows".into(),
            "on".into(),
        ],
        vec![
            "set-option".into(),
            "-t".into(),
            "rimz-test".into(),
            "set-titles".into(),
            "on".into(),
        ],
        vec![
            "set-option".into(),
            "-t".into(),
            "rimz-test".into(),
            "set-titles-string".into(),
            "#S | #{?#{@rimz_title},#{@rimz_title},#{pane_current_command}}".into(),
        ],
        vec![
            "bind-key".into(),
            "-n".into(),
            "S-Enter".into(),
            "if-shell".into(),
            "-F".into(),
            "#{pane_in_mode}".into(),
            String::new(),
            "'send-keys' 'Escape' '[13;2u'".into(),
        ],
        vec![
            "bind-key".into(),
            "-n".into(),
            "M-Enter".into(),
            "if-shell".into(),
            "-F".into(),
            "#{pane_in_mode}".into(),
            String::new(),
            "'send-keys' 'Escape' '[13;3u'".into(),
        ],
        vec![
            "bind-key".into(),
            "-n".into(),
            "User240".into(),
            "send-keys".into(),
            "Escape".into(),
        ],
    ];
    expected.extend(stack_hook_commands());

    assert_eq!(actual, expected);
}

#[cfg(unix)]
#[test]
fn after_request_resamples_a_failed_baseline() {
    let (temp, backend) = detached_geometry_shim("%1 @1 50 240 1\n");
    let pane = crate::PaneId::from_parts(crate::MuxName::Tmux, "%1");
    let mut memo = WidthMemo::new(backend);
    let now_ms = crate::utils::time::unix_now_ms();
    memo.sample = Some(WidthSample {
        started_at_ms: now_ms.saturating_sub(500),
        widths: Err(output_error("baseline probe failed")),
    });

    let step = memo
        .step(
            "rimz-test",
            &pane,
            WidthRequest::After(now_ms.saturating_sub(1_000)),
        )
        .unwrap();
    let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap_or_default();
    assert_eq!(
        argv.lines()
            .filter(|line| line.contains("list-panes -s"))
            .count(),
        1,
        "{argv}"
    );
    assert_eq!(step.view_cols, 240);
    assert!(
        memo.sample
            .as_ref()
            .is_some_and(|sample| sample.widths.is_ok())
    );
}

#[cfg(unix)]
#[test]
fn free_form_border_format_is_read_last() {
    let (temp, backend) = window_options_shim(
        "single\n@4||on|on|top|single|1|<rimz-format>\n",
        "__rimz_script_begin_0__\non\ntop\nsingle\n<rimz-format>\n__rimz_script_end_0__\n",
        "",
    );
    backend
        .apply_window_options("room", &MultiplexerConfig::default())
        .unwrap();
    let read = std::fs::read_to_string(temp.path().join("read-stdin")).unwrap();
    let show_commands: Vec<_> = read
        .trim()
        .split(" ; ")
        .filter(|command| command.starts_with("'show-options'"))
        .collect();
    assert!(show_commands.len() >= 2, "{read}");
    assert!(
        show_commands
            .last()
            .is_some_and(|command| command.ends_with(&format!("'{TRAILING_FREEFORM_OPTION}'"))),
        "{show_commands:?}"
    );
}

#[test]
fn birth_env_lets_pin_and_caller_override_runtime_domain() {
    let workspace_id = crate::WorkspaceId::from_project_root(Path::new("/project/root"));
    let project_root = PathBuf::from("/project/root");
    let baseline = crate::disk::paths::runtime_domain_env();
    let opts = |truecolor| crate::mux::SessionOptions {
        session_name: "rimz-test".to_owned(),
        workspace_id: workspace_id.clone(),
        project_root: project_root.clone(),
        extra_env: std::collections::BTreeMap::from([
            ("HOME".to_owned(), "/caller/home".to_owned()),
            ("XDG_STATE_HOME".to_owned(), "/caller/state".to_owned()),
            (
                crate::workspace::ENV_WORKSPACE_ID.to_owned(),
                "caller-ws".to_owned(),
            ),
            ("COLORTERM".to_owned(), "256color".to_owned()),
        ]),
        birth_env_keys: &[],
        cwd: project_root.clone(),
        config: MultiplexerConfig::default(),
        detected_size: None,
        truecolor,
    };

    let env = super::backend::session_birth_env(&opts(false));
    assert_eq!(env.get("HOME").map(String::as_str), Some("/caller/home"));
    assert_eq!(
        env.get("XDG_STATE_HOME").map(String::as_str),
        Some("/caller/state")
    );
    assert_eq!(
        env.get(crate::workspace::ENV_WORKSPACE_ID)
            .map(String::as_str),
        Some("caller-ws")
    );
    assert_eq!(
        env.get(crate::workspace::ENV_PROJECT_ROOT)
            .map(String::as_str),
        Some("/project/root")
    );
    assert_eq!(env.get("RIMZ_HOME"), baseline.get("RIMZ_HOME"));
    assert_eq!(env.get("COLORTERM").map(String::as_str), Some("256color"));

    let truecolor_env = super::backend::session_birth_env(&opts(true));
    assert_eq!(
        truecolor_env.get("COLORTERM").map(String::as_str),
        Some("truecolor")
    );
}

#[cfg(unix)]
#[test]
fn failed_window_listing_seeds_no_resume_window() {
    use crate::mux::{LayoutColumn, LayoutPanes, PaneCmd, ResumeTab, SidebarPaneOptions};
    use std::collections::BTreeMap;

    let (temp, backend) = script_shim("", "server unavailable\n");
    let workspace_id = crate::WorkspaceId::from_project_root(temp.path());
    let opts = SidebarPaneOptions {
        runtime: crate::RuntimePaths::under(workspace_id.clone(), temp.path()).unwrap(),
        session_name: "rimz-test".to_owned(),
        workspace_id,
        project_root: temp.path().to_path_buf(),
        extra_env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(72).unwrap(),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: temp.path().join("rimz"),
        pristine_birth: true,
        config: Default::default(),
        resume_tabs: vec![ResumeTab {
            label: "coder".to_owned(),
            cwd: PathBuf::from("/repo"),
            env: BTreeMap::new(),
            layout: LayoutPanes {
                columns: vec![LayoutColumn {
                    panes: vec![PaneCmd {
                        argv: vec!["true".to_owned()],
                        name: None,
                    }],
                    stacked: false,
                }],
                focused_pane: 0,
            },
        }],
        refresh_ms: None,
    };

    backend.seed_resume_windows(&opts);
    let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    let lines: Vec<_> = argv.lines().collect();
    assert_eq!(lines.len(), 1, "{argv}");
    assert!(lines[0].contains("list-windows"), "{argv}");
    assert!(!argv.contains("new-window"), "{argv}");
    assert!(!argv.contains("select-window"), "{argv}");
}

#[cfg(unix)]
#[test]
fn companion_append_post_spawn_mark_failure_still_reports_appended() {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
printf '%s\n' "$*" >> "$dir/argv"
case "$1" in
  list-panes) printf '%%7 0 120 0 80|0|0|0|sleep||sleep 600\n' ;;
  display-message) printf '%%7|\n' ;;
  split-window) printf '%%8\n' ;;
  set-option)
    if [ "$2" = -p ]; then
      printf 'retention pin refused\n' >&2
      exit 1
    fi
    ;;
  set-hook)
    printf 'stack mark refused\n' >&2
    exit 1
    ;;
esac
"#,
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    let result = backend.append_companion_pane(crate::mux::SplitPaneOptions {
        target: crate::mux::SplitTarget::SessionPane {
            session_name: "rimz-test".into(),
            pane_id: crate::PaneId::from_parts(MuxName::Tmux, "%7"),
        },
        command: Some(vec!["sleep".into(), "600".into()]),
        close_on_exit: true,
        ..Default::default()
    });
    assert!(
        matches!(result, Ok(crate::mux::CompanionPaneAppend::Opened)),
        "{result:?}"
    );
    let argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    assert!(argv.contains("split-window"), "{argv}");
    assert!(
        argv.contains("set-option -p -t %8 remain-on-exit off"),
        "{argv}"
    );
    assert!(
        argv.lines().any(|line| {
            line.starts_with("set-hook -g window-pane-changed[240]")
                && line.contains("set-option -p -t %7 @rimz_stack %7")
                && line.contains("set-option -p -t %8 @rimz_stack %7")
        }),
        "{argv}"
    );
}

#[cfg(unix)]
#[test]
fn named_birth_targets_the_new_window_and_renames_last() {
    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
printf '%s\n' "$@" >> "$dir/argv"
if [ "$1" = new-window ]; then
  printf '@23 %%24\n'
fi
"#,
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);
    let opened = backend
        .open_named_window_after(
            "room",
            "coder",
            Path::new("/project"),
            &["true".to_owned()],
            None,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(opened.window_id, "@23");
    assert_eq!(opened.first_pane, "%24");

    let log = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    let words: Vec<_> = log.lines().collect();
    let parts: Vec<&[&str]> = words.split(|word| *word == ";").collect();
    assert_eq!(parts.len(), 4, "{parts:?}");
    fn flag_value<'a>(cmd: &[&'a str], flag: &str) -> &'a str {
        let pos = cmd.iter().position(|word| *word == flag).unwrap();
        cmd[pos + 1]
    }
    let birth_name = flag_value(parts[0], "-n");
    assert!(birth_name.starts_with("rimz-birth-"), "{birth_name}");
    let birth_target = format!("=room:={birth_name}");

    assert_eq!(parts[1][0], "set-option");
    assert_eq!(flag_value(parts[1], "-t"), birth_target);
    assert!(parts[1].contains(&super::options::RIMZ_TAB_BASE_OPTION));

    assert_eq!(parts[2][0], "set-option");
    assert_eq!(flag_value(parts[2], "-t"), birth_target);
    assert!(parts[2].contains(&super::options::RIMZ_TAB_FOUNDERS_OPTION));

    assert_eq!(parts[3][0], "rename-window");
    assert_eq!(flag_value(parts[3], "-t"), birth_target);
}

#[cfg(unix)]
#[test]
fn open_sidebar_sets_width_option_before_new_window_hook() {
    use crate::mux::SidebarPaneOptions;

    for pristine_birth in [true, false] {
        let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
            r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
printf '%s\n' "$@" >> "$dir/argv"
printf -- '---\n' >> "$dir/argv"
case "$1" in
  list-panes)
    if [ -f "$dir/spawned" ]; then
      printf '%%0\n%%1\n'
    else
      printf '%%0\n'
    fi
    ;;
  display-message)
    printf '160\n'
    ;;
  respawn-pane|split-window)
    : > "$dir/spawned"
    ;;
esac
"#,
        );
        let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
        backend.program = Some(shim.clone());
        let workspace_id = crate::WorkspaceId::from_project_root(temp.path());
        let opts = SidebarPaneOptions {
            runtime: crate::RuntimePaths::under(workspace_id.clone(), temp.path()).unwrap(),
            session_name: "rimz-test".to_owned(),
            workspace_id,
            project_root: temp.path().to_path_buf(),
            extra_env: Default::default(),
            cwd: temp.path().to_path_buf(),
            target: crate::mux::SidebarTarget {
                share: crate::mux::WidthPermille::from_percent(25),
                max_cols: std::num::NonZeroU16::new(72).unwrap(),
                pinned: false,
            },
            max_percent: 50,
            detected_view_size: Some((160, 40)),
            rimz_bin: shim,
            pristine_birth,
            config: Default::default(),
            resume_tabs: Vec::new(),
            refresh_ms: None,
        };
        backend.open_sidebar(&opts, &[]).unwrap();

        let log = std::fs::read_to_string(temp.path().join("argv")).unwrap();
        let invocations: Vec<Vec<&str>> = log
            .lines()
            .collect::<Vec<_>>()
            .split(|line| *line == "---")
            .filter(|group| !group.is_empty())
            .map(|group| group.to_vec())
            .collect();
        let batch = invocations
            .iter()
            .find(|args| args.contains(&"after-new-window"))
            .unwrap_or_else(|| panic!("missing hook batch for pristine={pristine_birth}: {log}"));
        let subcommands: Vec<&[&str]> = batch.split(|word| *word == ";").collect();
        assert_eq!(
            subcommands[0][0],
            if pristine_birth {
                "respawn-pane"
            } else {
                "split-window"
            }
        );
        let width_pos = subcommands
            .iter()
            .position(|cmd| cmd[0] == "set-option" && cmd.contains(&"@rimz_sidebar_cols"))
            .unwrap_or_else(|| panic!("missing width option: {subcommands:?}"));
        let hook_pos = subcommands
            .iter()
            .position(|cmd| cmd[0] == "set-hook" && cmd.contains(&"after-new-window"))
            .unwrap_or_else(|| panic!("missing after-new-window hook: {subcommands:?}"));
        assert!(
            width_pos < hook_pos,
            "width option must precede hook (pristine={pristine_birth}): {subcommands:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn literal_cwd_flags_double_tmux_format_prefixes() {
    let cwd = PathBuf::from("/tmp/proj#h/work");
    let expected = "/tmp/proj##h/work";

    let mut session_opts = session_options();
    session_opts.cwd = cwd.clone();
    let new_session = TmuxBackend::with_socket("/test/socket")
        .new_session_command(&session_opts, &Default::default());
    let new_session_args = verb_args(&new_session);
    let c_pos = new_session_args
        .iter()
        .position(|arg| arg == "-c")
        .expect("new-session -c");
    assert_eq!(new_session_args[c_pos + 1], expected);

    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
printf '%s\n' "$@" > "$dir/argv"
case "$1" in
  new-window) printf '@23 %%24\n' ;;
  split-window) printf '%%25\n' ;;
esac
"#,
    );
    let mut backend = TmuxBackend::with_socket(temp.path().join("server"));
    backend.program = Some(shim);

    backend
        .open_named_window_after(
            "room",
            "coder",
            &cwd,
            &["true".to_owned()],
            None,
            &Default::default(),
        )
        .unwrap();
    let window_argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    let window_words: Vec<_> = window_argv.lines().collect();
    let c_pos = window_words
        .iter()
        .position(|word| *word == "-c")
        .expect("new-window -c");
    assert_eq!(window_words[c_pos + 1], expected);

    let host_pane = crate::mux::HostPane {
        argv: vec!["true".to_owned()],
        cwd: cwd.clone(),
    };
    backend
        .append_equal_host_columns("%24", 2, [&host_pane], "missing pane id")
        .unwrap();
    let split_argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    let split_words: Vec<_> = split_argv.lines().collect();
    let c_pos = split_words
        .iter()
        .position(|word| *word == "-c")
        .expect("split-window -c");
    assert_eq!(split_words[c_pos + 1], expected);

    let popup_request = crate::mux::PopupRequest {
        session_name: "room".to_owned(),
        program: "/bin/true".to_owned(),
        args: Vec::new(),
        cwd,
        ..Default::default()
    };
    backend.open_popup(&popup_request).unwrap();
    let popup_argv = std::fs::read_to_string(temp.path().join("argv")).unwrap();
    let popup_words: Vec<_> = popup_argv.lines().collect();
    let d_pos = popup_words
        .iter()
        .position(|word| *word == "-d")
        .expect("display-popup -d");
    assert_eq!(popup_words[d_pos + 1], expected);
}

#[cfg(unix)]
#[test]
fn server_log_file_queries_managed_socket_without_starting_server() {
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let (temp, shim) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$@" > "$dir/argv"
if [ -f "$dir/fail" ]; then
  exit 1
fi
cat "$dir/pid"
"#,
    );
    let socket = temp.path().join("server");
    let mut backend = TmuxBackend::with_socket(&socket);
    backend.program = Some(shim);

    assert_eq!(backend.server_log_file(), None);
    assert!(
        !temp.path().join("argv").exists(),
        "missing socket must skip spawning tmux",
    );

    let cwd_dir = tempfile::tempdir().expect("cwd dir");
    let canonical_cwd = std::fs::canonicalize(cwd_dir.path()).expect("canonical cwd");
    let child = KillOnDrop(
        std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&canonical_cwd)
            .spawn()
            .expect("spawn sleep"),
    );
    let pid = child.0.id();
    std::fs::write(&socket, "").expect("socket placeholder");
    std::fs::write(temp.path().join("pid"), format!("{pid}\n")).expect("pid fixture");

    assert_eq!(backend.server_log_file(), None);
    let argv = std::fs::read_to_string(temp.path().join("argv")).expect("argv log");
    let words: Vec<_> = argv.lines().collect();
    assert_eq!(
        words,
        vec![
            "-S",
            socket.to_str().expect("utf-8 socket"),
            "-u",
            "-N",
            "display-message",
            "-p",
            "#{pid}",
        ],
    );

    let expected_log = canonical_cwd.join(format!("tmux-server-{pid}.log"));
    std::fs::write(&expected_log, "1700000000.000000 server started\n").expect("server log");
    assert_eq!(backend.server_log_file(), Some(expected_log));

    std::fs::write(temp.path().join("fail"), "").expect("fail marker");
    assert_eq!(backend.server_log_file(), None);
}
