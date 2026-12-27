use super::*;
use std::collections::HashSet;

#[cfg(unix)]
#[test]
fn popup_argv_opens_new_floating_pane_when_no_palette_float_is_cached() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (temp, shim) = support::zellij_shim(
        "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$*\" in *list-tabs*) cat \"$d/tabs\" 2>/dev/null; exit 0;; esac\n\
         printf '%s\\n' \"$@\" > \"$d/argv\"\n",
    );
    let backend = room.backend(&shim);
    let request = crate::mux::PopupRequest {
        session_name: "rimz-test".to_owned(),
        program: "/bin/rimz with space".to_owned(),
        args: vec!["palette".to_owned(), "literal $word;".to_owned()],
        cwd: "/project with space".into(),
        ..Default::default()
    };
    let tab = |id: u64, active: bool, cols: u16, rows: u16| {
        format!(
            r#"{{"name":"t{id}","tab_id":{id},"active":{active},"viewport_columns":{cols},"viewport_rows":{rows}}}"#
        )
    };
    let viewed = format!("[{},{}]", tab(0, true, 255, 76), tab(1, false, 80, 24));
    let disagreeing = format!("[{},{}]", tab(0, true, 255, 76), tab(1, true, 185, 52));
    let unviewed = format!("[{}]", tab(0, false, 255, 76));
    let zero = format!("[{}]", tab(0, true, 0, 76));
    for (title, floating, tabs, size) in [
        ("work", false, Some(viewed.as_str()), ["153", "38"]),
        (
            "rimz palette",
            false,
            Some(disagreeing.as_str()),
            ["60%", "50%"],
        ),
        ("work", false, Some(unviewed.as_str()), ["60%", "50%"]),
        ("work", false, Some(zero.as_str()), ["60%", "50%"]),
        ("work", false, Some("not json"), ["60%", "50%"]),
        ("work", false, None, ["60%", "50%"]),
    ] {
        let mut pane = terminal_pane(3, 0, 80, 0, title);
        pane.is_floating = floating;
        room.write_cache(unix_now_ms(), None, None, vec![pane]);
        let argv_path = temp.path().join("argv");
        let calls_path = temp.path().join("calls");
        let _ = std::fs::remove_file(&argv_path);
        let _ = std::fs::remove_file(&calls_path);
        match tabs {
            Some(tabs) => std::fs::write(temp.path().join("tabs"), tabs).unwrap(),
            None => {
                let _ = std::fs::remove_file(temp.path().join("tabs"));
            }
        }
        let result = backend.open_popup(&request);
        assert_eq!(
            result.expect("popup opens"),
            crate::mux::PopupOutcome::Opened,
        );
        let calls = std::fs::read_to_string(&calls_path).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>()[0],
            "--session rimz-test action list-tabs --json",
            "one area read before the open: {calls}"
        );
        let argv = std::fs::read_to_string(&argv_path).unwrap();
        assert_eq!(
            argv.lines().collect::<Vec<_>>(),
            [
                "--session",
                "rimz-test",
                "action",
                "new-pane",
                "--floating",
                "--close-on-exit",
                "--name",
                "rimz palette",
                "--width",
                size[0],
                "--height",
                size[1],
                "--cwd",
                "/project with space",
                "--",
                "/bin/rimz with space",
                "palette",
                "literal $word;",
            ],
            "{tabs:?}"
        );
        assert_eq!(calls.lines().count(), 2, "no retry: {calls}");
    }
}

#[cfg(unix)]
#[test]
fn popup_reopen_confirms_live_palette_and_routes_focus_by_opener() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (temp, shim) = support::zellij_shim(
        "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$*\" in\n\
           *list-panes*)\n\
             cat \"$d/panes\"\n\
             exit 0\n\
             ;;\n\
           *focus-pane-id*)\n\
             [ -f \"$d/focus_err\" ] && cat \"$d/focus_err\" >&2\n\
             exit \"$(cat \"$d/focus_code\")\"\n\
             ;;\n\
           *\" pipe \"*) exit 0;;\n\
           *list-clients*)\n\
             printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\\n1 terminal_9 rimz\\n'\n\
             exit 0\n\
             ;;\n\
           *) echo \"unexpected call: $*\" >&2; exit 9;;\n\
         esac\n",
    );
    let backend = room.backend(&shim);
    let mut cached_palette = terminal_pane(7, 0, 80, 0, "rimz palette");
    cached_palette.is_floating = true;
    cached_palette.stable_tab_id = Some(42);
    room.write_cache(unix_now_ms(), None, None, vec![cached_palette]);
    std::fs::write(
        temp.path().join("panes"),
        r#"[{"id":9,"tab_id":42,"is_floating":true,"title":"rimz palette"}]"#,
    )
    .unwrap();
    let expected_pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_9");

    for (label, focus_code, focus_err) in [
        ("hidden or unfocused", "0", ""),
        (
            "already focused",
            "2",
            "Pane Terminal(9) is already focused\n",
        ),
    ] {
        let calls_path = temp.path().join("calls");
        let _ = std::fs::remove_file(&calls_path);
        std::fs::write(temp.path().join("focus_code"), focus_code).unwrap();
        std::fs::write(temp.path().join("focus_err"), focus_err).unwrap();

        let request = crate::mux::PopupRequest {
            session_name: "rimz-test".to_owned(),
            program: "/bin/rimz".to_owned(),
            args: vec!["palette".to_owned()],
            cwd: "/project".into(),
            anchor_pane: None,
            runtime_paths: Some(room.runtime.clone()),
            ..Default::default()
        };
        let outcome = backend
            .open_popup(&request)
            .unwrap_or_else(|err| panic!("{label}: expected reveal, got {err:?}"));
        assert_eq!(
            outcome,
            crate::mux::PopupOutcome::Revealed(expected_pane.clone()),
            "{label}"
        );
        let calls = std::fs::read_to_string(&calls_path).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                "--session rimz-test action list-panes --all --json",
                "--session rimz-test action focus-pane-id terminal_9",
            ],
            "{label}: must confirm live pane id and focus directly without show-floating-panes"
        );
    }

    let calls_path = temp.path().join("calls");
    let _ = std::fs::remove_file(&calls_path);
    let request_with_opener = crate::mux::PopupRequest {
        session_name: "rimz-test".to_owned(),
        program: "/bin/rimz".to_owned(),
        args: vec!["palette".to_owned()],
        cwd: "/project".into(),
        anchor_pane: Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_2")),
        runtime_paths: Some(room.runtime.clone()),
        ..Default::default()
    };
    let outcome = backend
        .open_popup(&request_with_opener)
        .expect("opener-scoped reveal");
    assert_eq!(outcome, crate::mux::PopupOutcome::Revealed(expected_pane));
    let calls = std::fs::read_to_string(&calls_path).unwrap();
    let lines: Vec<_> = calls.lines().collect();
    assert_eq!(
        lines.len(),
        3,
        "live listing, presence focus pipe, and client confirmation only (no CLI focus fallback): {calls}"
    );
    assert_eq!(
        lines[0],
        "--session rimz-test action list-panes --all --json"
    );
    assert!(
        lines[1].starts_with("--session rimz-test pipe --name rimz:focus_pane -- "),
        "known opener must use presence route, got: {}",
        lines[1]
    );
    let payload_json = lines[1]
        .strip_prefix("--session rimz-test pipe --name rimz:focus_pane -- ")
        .unwrap();
    let payload: serde_json::Value = serde_json::from_str(payload_json).unwrap();
    assert_eq!(
        payload,
        serde_json::json!({ "target": "terminal_9", "source": "terminal_2" })
    );
    assert_eq!(lines[2], "--session rimz-test action list-clients");
}

#[cfg(unix)]
#[test]
fn popup_reopen_confirms_stale_match_before_opening_and_propagates_errors() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (temp, shim) = support::zellij_shim(
        "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$*\" in\n\
           *focus-pane-id*)\n\
             [ -f \"$d/focus_err\" ] && cat \"$d/focus_err\" >&2\n\
             exit \"$(cat \"$d/focus_code\")\"\n\
             ;;\n\
           *list-panes*)\n\
             [ -f \"$d/list_err\" ] && cat \"$d/list_err\" >&2\n\
             [ -f \"$d/panes\" ] && cat \"$d/panes\"\n\
             exit \"$(cat \"$d/list_code\")\"\n\
             ;;\n\
           *list-tabs*)\n\
             printf '[{\"name\":\"t0\",\"tab_id\":0,\"active\":true,\"viewport_columns\":255,\"viewport_rows\":76}]'\n\
             exit 0\n\
             ;;\n\
           *new-pane*) exit 0;;\n\
           *) echo \"unexpected call: $*\" >&2; exit 9;;\n\
         esac\n",
    );
    let backend = room.backend(&shim);
    let mut palette = terminal_pane(7, 1, 80, 0, "rimz palette");
    palette.is_floating = true;
    palette.stable_tab_id = Some(42);
    room.write_cache(unix_now_ms(), None, None, vec![palette]);

    let base_request = crate::mux::PopupRequest {
        session_name: "rimz-test".to_owned(),
        program: "/bin/rimz".to_owned(),
        args: vec!["palette".to_owned()],
        cwd: "/project".into(),
        runtime_paths: Some(room.runtime.clone()),
        ..Default::default()
    };

    let live_without_palette = r#"[{"id":1,"tab_id":0,"is_floating":false,"title":"work"}]"#;
    let live_with_other_float = r#"[{"id":1,"tab_id":42,"is_floating":false,"title":"work"},{"id":8,"tab_id":42,"is_floating":true,"title":"other-float"}]"#;
    let live_with_palette = r#"[{"id":7,"tab_id":42,"is_floating":true,"title":"rimz palette"}]"#;

    for (label, anchor, panes) in [
        ("stale cache empty", None, live_without_palette),
        (
            "stale cache with another float and known opener",
            Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_1")),
            live_with_other_float,
        ),
    ] {
        let calls_path = temp.path().join("calls");
        let _ = std::fs::remove_file(&calls_path);
        let _ = std::fs::remove_file(temp.path().join("list_err"));
        std::fs::write(temp.path().join("list_code"), "0").unwrap();
        std::fs::write(temp.path().join("panes"), panes).unwrap();

        let request = crate::mux::PopupRequest {
            anchor_pane: anchor,
            ..base_request.clone()
        };
        let outcome = backend
            .open_popup(&request)
            .unwrap_or_else(|err| panic!("{label}: stale match must open new pane, got {err:?}"));
        assert_eq!(outcome, crate::mux::PopupOutcome::Opened, "{label}");
        let calls = std::fs::read_to_string(&calls_path).unwrap();
        assert!(
            calls.contains("action list-panes --all --json"),
            "{label}: must confirm absence via live listing: {calls}"
        );
        assert!(
            !calls.contains("focus-pane-id") && !calls.contains("rimz:focus_pane"),
            "{label}: stale match must not attempt focus: {calls}"
        );
        assert!(
            calls.contains("action new-pane --floating"),
            "{label}: must open new pane once absence is confirmed: {calls}"
        );
    }

    let calls_path = temp.path().join("calls");
    let _ = std::fs::remove_file(&calls_path);
    std::fs::write(temp.path().join("list_code"), "0").unwrap();
    std::fs::write(temp.path().join("panes"), live_with_palette).unwrap();
    std::fs::write(temp.path().join("focus_code"), "2").unwrap();
    std::fs::write(
        temp.path().join("focus_err"),
        "Pane with id Terminal(7) not found\n",
    )
    .unwrap();
    let outcome = backend
        .open_popup(&base_request)
        .expect("focus not-found means absent and opens a new palette");
    assert_eq!(outcome, crate::mux::PopupOutcome::Opened);
    let calls = std::fs::read_to_string(&calls_path).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains("action list-panes --all --json"))
            .count(),
        1,
        "focus not-found opens a new pane directly without a second listing: {calls}"
    );
    assert!(calls.contains("action focus-pane-id terminal_7"), "{calls}");
    assert!(calls.contains("action new-pane --floating"), "{calls}");

    for (label, list_code, list_err, focus_code, focus_err) in [
        ("list failure", "1", "list failed\n", "0", ""),
        (
            "list session not found",
            "1",
            "Session 'rimz-test' not found. The following sessions are active:\n",
            "0",
            "",
        ),
        ("focus non-absence stderr", "0", "", "1", "focus failed\n"),
        (
            "focus session not found",
            "0",
            "",
            "1",
            "Session 'rimz-test' not found. The following sessions are active:\n",
        ),
    ] {
        let _ = std::fs::remove_file(&calls_path);
        std::fs::write(temp.path().join("list_code"), list_code).unwrap();
        std::fs::write(temp.path().join("list_err"), list_err).unwrap();
        std::fs::write(temp.path().join("panes"), live_with_palette).unwrap();
        std::fs::write(temp.path().join("focus_code"), focus_code).unwrap();
        std::fs::write(temp.path().join("focus_err"), focus_err).unwrap();

        let err = backend
            .open_popup(&base_request)
            .expect_err("non-absence failure must error");
        assert!(
            matches!(err, MuxErr::Command { .. } | MuxErr::SessionNotFound { .. }),
            "{label}: unexpected error variant {err:?}"
        );
        let calls = std::fs::read_to_string(&calls_path).unwrap();
        assert!(
            !calls.contains("new-pane"),
            "{label}: non-absence failure must not open a new pane: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn popup_reopen_shares_one_deadline_across_listing_and_focus() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (_temp, shim) = support::zellij_shim(
        "#!/bin/sh\n\
         case \"$*\" in\n\
           *list-panes*)\n\
             sleep 0.35\n\
             printf '[{\"id\":7,\"tab_id\":42,\"is_floating\":true,\"title\":\"rimz palette\"}]'\n\
             exit 0\n\
             ;;\n\
           *focus-pane-id*) sleep 0.5; exit 0;;\n\
           *) echo \"unexpected call: $*\" >&2; exit 9;;\n\
         esac\n",
    );
    let backend = room
        .backend(&shim)
        .with_popup_reveal_timeout_for_test(Duration::from_millis(600));
    let mut palette = terminal_pane(7, 0, 80, 0, "rimz palette");
    palette.is_floating = true;
    palette.stable_tab_id = Some(42);
    room.write_cache(unix_now_ms(), None, None, vec![palette]);

    let request = crate::mux::PopupRequest {
        session_name: "rimz-test".to_owned(),
        program: "/bin/rimz".to_owned(),
        args: vec!["palette".to_owned()],
        cwd: "/project".into(),
        runtime_paths: Some(room.runtime.clone()),
        ..Default::default()
    };
    let err = backend
        .open_popup(&request)
        .expect_err("shared 600ms deadline must expire during the 500ms focus after a 350ms list");
    assert!(
        matches!(err, MuxErr::Timeout { ref args, .. } if args.contains("focus-pane-id")),
        "expected focus timeout under shared deadline, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn popup_reopen_presence_focus_confirms_and_falls_back_to_cli_when_unlanded() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (temp, shim) = support::zellij_shim(
        "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$*\" in\n\
           *list-panes*)\n\
             printf '[{\"id\":9,\"tab_id\":42,\"is_floating\":true,\"title\":\"rimz palette\"}]'\n\
             exit 0\n\
             ;;\n\
           *\" pipe \"*) exit 0;;\n\
           *list-clients*)\n\
             cat \"$d/clients\"\n\
             exit 0\n\
             ;;\n\
           *focus-pane-id*)\n\
             [ -f \"$d/focus_err\" ] && cat \"$d/focus_err\" >&2\n\
             exit \"$(cat \"$d/focus_code\")\"\n\
             ;;\n\
           *list-tabs*)\n\
             printf '[{\"name\":\"t0\",\"tab_id\":0,\"active\":true,\"viewport_columns\":255,\"viewport_rows\":76}]'\n\
             exit 0\n\
             ;;\n\
           *new-pane*) exit 0;;\n\
           *) echo \"unexpected call: $*\" >&2; exit 9;;\n\
         esac\n",
    );
    let backend = room.backend(&shim);
    let mut cached_palette = terminal_pane(7, 0, 80, 0, "rimz palette");
    cached_palette.is_floating = true;
    cached_palette.stable_tab_id = Some(42);
    room.write_cache(unix_now_ms(), None, None, vec![cached_palette]);
    let expected_pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_9");
    let source = PaneId::from_parts(crate::MuxName::Zellij, "terminal_1");
    let base_request = crate::mux::PopupRequest {
        session_name: "rimz-test".to_owned(),
        program: "/bin/rimz".to_owned(),
        args: vec!["palette".to_owned()],
        cwd: "/project".into(),
        anchor_pane: Some(source.clone()),
        runtime_paths: Some(room.runtime.clone()),
        ..Default::default()
    };

    for (label, clients_out) in [
        (
            "client still on sidebar source (wrong source or no plugin)",
            "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 rimz\n",
        ),
        (
            "second client already on palette while requester stayed on source",
            "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 rimz\n2 terminal_9 rimz\n",
        ),
    ] {
        let calls_path = temp.path().join("calls");
        let _ = std::fs::remove_file(&calls_path);
        std::fs::write(temp.path().join("clients"), clients_out).unwrap();
        std::fs::write(temp.path().join("focus_code"), "0").unwrap();
        std::fs::write(temp.path().join("focus_err"), "").unwrap();

        let outcome = backend
            .open_popup(&base_request)
            .unwrap_or_else(|err| panic!("{label}: fallback must succeed, got {err:?}"));
        assert_eq!(
            outcome,
            crate::mux::PopupOutcome::Revealed(expected_pane.clone()),
            "{label}"
        );
        let calls = std::fs::read_to_string(&calls_path).unwrap();
        let lines: Vec<_> = calls.lines().collect();
        assert_eq!(lines.len(), 4, "{label}: {calls}");
        assert_eq!(
            lines[0],
            "--session rimz-test action list-panes --all --json"
        );
        assert!(lines[1].starts_with("--session rimz-test pipe --name rimz:focus_pane -- "));
        assert_eq!(lines[2], "--session rimz-test action list-clients");
        assert_eq!(
            lines[3],
            "--session rimz-test action focus-pane-id terminal_9"
        );
    }

    let calls_path = temp.path().join("calls");
    let _ = std::fs::remove_file(&calls_path);
    std::fs::write(
        temp.path().join("clients"),
        "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 rimz\n",
    )
    .unwrap();
    std::fs::write(temp.path().join("focus_code"), "2").unwrap();
    std::fs::write(
        temp.path().join("focus_err"),
        "Pane with id Terminal(9) not found\n",
    )
    .unwrap();
    let outcome = backend
        .open_popup(&base_request)
        .expect("unconfirmed presence plus CLI not-found opens a new palette");
    assert_eq!(outcome, crate::mux::PopupOutcome::Opened);
    let calls = std::fs::read_to_string(&calls_path).unwrap();
    assert!(calls.contains("action list-clients"), "{calls}");
    assert!(calls.contains("action focus-pane-id terminal_9"), "{calls}");
    assert!(calls.contains("action new-pane --floating"), "{calls}");

    for (label, anchor) in [
        ("requester moved to palette", source),
        ("palette was already focused", expected_pane.clone()),
    ] {
        let _ = std::fs::remove_file(&calls_path);
        std::fs::write(
            temp.path().join("clients"),
            "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_9 rimz\n",
        )
        .unwrap();
        let request = crate::mux::PopupRequest {
            anchor_pane: Some(anchor),
            ..base_request.clone()
        };
        let outcome = backend
            .open_popup(&request)
            .unwrap_or_else(|err| panic!("{label}: confirmed presence reveal failed: {err:?}"));
        assert_eq!(
            outcome,
            crate::mux::PopupOutcome::Revealed(expected_pane.clone()),
            "{label}"
        );
        let calls = std::fs::read_to_string(&calls_path).unwrap();
        let lines: Vec<_> = calls.lines().collect();
        assert_eq!(lines.len(), 3, "{label}: {calls}");
        assert_eq!(
            lines[0],
            "--session rimz-test action list-panes --all --json"
        );
        assert!(lines[1].starts_with("--session rimz-test pipe --name rimz:focus_pane -- "));
        assert_eq!(lines[2], "--session rimz-test action list-clients");
    }
}

#[cfg(unix)]
#[test]
fn popup_reopen_presence_confirm_and_fallback_share_one_deadline() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (_temp, shim) = support::zellij_shim(
        "#!/bin/sh\n\
         case \"$*\" in\n\
           *list-panes*)\n\
             sleep 0.25\n\
             printf '[{\"id\":9,\"tab_id\":42,\"is_floating\":true,\"title\":\"rimz palette\"}]'\n\
             exit 0\n\
             ;;\n\
           *\" pipe \"*)\n\
             sleep 0.15\n\
             exit 0\n\
             ;;\n\
           *list-clients*)\n\
             printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\\n1 terminal_1 rimz\\n'\n\
             exit 0\n\
             ;;\n\
           *focus-pane-id*)\n\
             sleep 0.5\n\
             exit 0\n\
             ;;\n\
           *) echo \"unexpected call: $*\" >&2; exit 9;;\n\
         esac\n",
    );
    let backend = room
        .backend(&shim)
        .with_popup_reveal_timeout_for_test(Duration::from_millis(600));
    let mut palette = terminal_pane(7, 0, 80, 0, "rimz palette");
    palette.is_floating = true;
    palette.stable_tab_id = Some(42);
    room.write_cache(unix_now_ms(), None, None, vec![palette]);

    let request = crate::mux::PopupRequest {
        session_name: "rimz-test".to_owned(),
        program: "/bin/rimz".to_owned(),
        args: vec!["palette".to_owned()],
        cwd: "/project".into(),
        anchor_pane: Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_1")),
        runtime_paths: Some(room.runtime.clone()),
        ..Default::default()
    };
    let err = backend
        .open_popup(&request)
        .expect_err("shared 600ms deadline must expire during fallback focus");
    assert!(
        matches!(err, MuxErr::Timeout { ref args, .. } if args.contains("focus-pane-id")),
        "expected fallback focus timeout under shared deadline, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn popup_reopen_requires_two_live_absences_before_opening_duplicate() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (temp, shim) = support::zellij_shim(
        "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$d/calls\"\n\
         case \"$*\" in\n\
           *list-panes*)\n\
             n=0\n\
             [ -f \"$d/list_n\" ] && n=$(cat \"$d/list_n\")\n\
             n=$((n + 1))\n\
             printf '%s' \"$n\" > \"$d/list_n\"\n\
             if [ \"$n\" -eq 1 ]; then cat \"$d/panes_1\"; else cat \"$d/panes_2\"; fi\n\
             exit 0\n\
             ;;\n\
           *focus-pane-id*) exit 0;;\n\
           *list-tabs*)\n\
             printf '[{\"name\":\"t0\",\"tab_id\":0,\"active\":true,\"viewport_columns\":255,\"viewport_rows\":76}]'\n\
             exit 0\n\
             ;;\n\
           *new-pane*) exit 0;;\n\
           *) echo \"unexpected call: $*\" >&2; exit 9;;\n\
         esac\n",
    );
    let backend = room.backend(&shim);
    let mut cached_palette = terminal_pane(7, 0, 80, 0, "rimz palette");
    cached_palette.is_floating = true;
    cached_palette.stable_tab_id = Some(42);
    room.write_cache(unix_now_ms(), None, None, vec![cached_palette]);

    let request = crate::mux::PopupRequest {
        session_name: "rimz-test".to_owned(),
        program: "/bin/rimz".to_owned(),
        args: vec!["palette".to_owned()],
        cwd: "/project".into(),
        runtime_paths: Some(room.runtime.clone()),
        ..Default::default()
    };

    let omitted = r#"[{"id":1,"tab_id":0,"is_floating":false,"title":"work"}]"#;
    let present = r#"[{"id":1,"tab_id":0,"is_floating":false,"title":"work"},{"id":9,"tab_id":42,"is_floating":true,"title":"rimz palette"}]"#;

    std::fs::write(temp.path().join("panes_1"), omitted).unwrap();
    std::fs::write(temp.path().join("panes_2"), present).unwrap();
    let outcome = backend
        .open_popup(&request)
        .expect("second live listing finding palette must reveal instead of duplicating");
    assert_eq!(
        outcome,
        crate::mux::PopupOutcome::Revealed(PaneId::from_parts(
            crate::MuxName::Zellij,
            "terminal_9"
        ))
    );
    let calls = std::fs::read_to_string(temp.path().join("calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains("action list-panes --all --json"))
            .count(),
        2,
        "{calls}"
    );
    assert!(calls.contains("action focus-pane-id terminal_9"), "{calls}");
    assert!(!calls.contains("new-pane"), "{calls}");

    let _ = std::fs::remove_file(temp.path().join("calls"));
    let _ = std::fs::remove_file(temp.path().join("list_n"));
    std::fs::write(temp.path().join("panes_1"), omitted).unwrap();
    std::fs::write(temp.path().join("panes_2"), omitted).unwrap();
    let outcome = backend
        .open_popup(&request)
        .expect("two live absences must open a new palette");
    assert_eq!(outcome, crate::mux::PopupOutcome::Opened);
    let calls = std::fs::read_to_string(temp.path().join("calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains("action list-panes --all --json"))
            .count(),
        2,
        "{calls}"
    );
    assert!(calls.contains("action new-pane --floating"), "{calls}");
}

#[cfg(unix)]
#[test]
fn presence_probe_detects_only_proven_terminal_ghosts() {
    use session::PresenceProbe;
    let room = TestRoom::new();
    let (temp, shim) =
        support::pane_roster_shim(r#"[{"id":5,"tab_id":0},{"id":99,"is_plugin":true,"tab_id":0}]"#);
    let backend = room.backend(&shim);
    for (published, ghost) in [(3, true), (5, false), (6, false), (99, false)] {
        let stamp = unix_now_ms() + 10_000;
        room.write_cache(
            stamp,
            None,
            None,
            vec![terminal_pane(published, 0, 40, 0, "work")],
        );
        let mut cache =
            pane_topology::read_pane_topology_cache(&room.runtime, "rimz-test").unwrap();
        cache.writer = Some(pane_topology::TopologyWriter {
            plugin_id: 7,
            client_id: None,
            loaded_at_ms: 50,
            build: None,
            config: None,
        });
        pane_topology::write_pane_topology_cache(&room.runtime, &cache).unwrap();
        let answer = backend.probe_presence(&room.runtime, "rimz-test", Duration::ZERO);
        if ghost {
            assert!(
                matches!(answer, PresenceProbe::Stale { ref ghost_panes, produced_at_ms, observed_at_ms, writer: Some(ref writer) }
                if ghost_panes == &[PaneId::from_parts(crate::MuxName::Zellij, "terminal_3")]
                && produced_at_ms == stamp && observed_at_ms <= stamp && writer.plugin_id == 7 && writer.loaded_at_ms == 50),
                "{answer:?}"
            );
        } else {
            assert_eq!(answer, PresenceProbe::Current, "published id {published}");
        }
    }
    let log = support::shim_log(&temp);
    assert_eq!(
        support::command_count(&log, "list-panes --all --json"),
        4,
        "{log}"
    );
    assert_eq!(
        support::command_count(&log, "pipe --name rimz:dump_topology"),
        4,
        "{log}"
    );
    assert!(
        log.find("list-panes").unwrap() < log.find("pipe --name rimz:dump_topology").unwrap(),
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn presence_probe_without_a_new_publication_is_silent() {
    let room = TestRoom::new();
    room.write_cache(1, None, None, vec![terminal_pane(3, 0, 40, 0, "work")]);
    let (temp, shim) = support::pane_roster_shim(r#"[{"id":5,"tab_id":0}]"#);
    let answer = room
        .backend(&shim)
        .probe_presence(&room.runtime, "rimz-test", Duration::ZERO);
    assert_eq!(answer, session::PresenceProbe::Silent);
    let log = support::shim_log(&temp);
    assert_eq!(
        support::command_count(&log, "list-panes --all --json"),
        1,
        "{log}"
    );
    assert_eq!(
        support::command_count(&log, "pipe --name rimz:dump_topology"),
        1,
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn presence_probe_with_an_unreadable_live_roster_is_silent() {
    let room = TestRoom::new();
    let (temp, shim) = support::failing_roster_shim();
    let answer = room
        .backend(&shim)
        .probe_presence(&room.runtime, "rimz-test", Duration::ZERO);
    assert_eq!(answer, session::PresenceProbe::Silent);
    let log = support::shim_log(&temp);
    assert_eq!(
        support::command_count(&log, "list-panes --all --json"),
        1,
        "{log}"
    );
    assert_eq!(
        support::command_count(&log, "pipe --name rimz:dump_topology"),
        0,
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn presence_probe_returns_current_without_dump_or_wait_on_detached_zellij_046() {
    let make_shim = |version: &str, client_row: &str| {
        support::zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    {client_row}
    ;;
  *" action list-panes --all --json "*)
    printf '[{{"id":5,"tab_id":0}}]\n'
    ;;
esac
exit 0
"#
        ))
    };

    let room = TestRoom::new();
    let (temp, shim) = make_shim("0.46.1", "");
    let started = std::time::Instant::now();
    let answer =
        room.backend(&shim)
            .probe_presence(&room.runtime, "rimz-test", Duration::from_secs(5));
    let elapsed = started.elapsed();
    assert_eq!(answer, session::PresenceProbe::Current);
    assert!(
        elapsed < Duration::from_secs(2),
        "detached 0.46 probe must not wait RELOAD_PRESENCE_PROBE_TIMEOUT: elapsed={elapsed:?}"
    );
    let log = support::shim_log(&temp);
    assert_eq!(
        support::command_count(&log, "action list-clients"),
        1,
        "{log}"
    );
    assert_eq!(
        support::command_count(&log, "pipe --name rimz:dump_topology"),
        0,
        "detached 0.46 probe must not broadcast dump_topology:\n{log}"
    );

    let room = TestRoom::new();
    let (attached_temp, attached_shim) = make_shim("0.46.1", "printf '2 terminal_5 zsh\\n'");
    let attached =
        room.backend(&attached_shim)
            .probe_presence(&room.runtime, "rimz-test", Duration::ZERO);
    assert_eq!(attached, session::PresenceProbe::Silent);
    let attached_log = support::shim_log(&attached_temp);
    assert_eq!(
        support::command_count(&attached_log, "pipe --name rimz:dump_topology"),
        1,
        "{attached_log}"
    );

    let room = TestRoom::new();
    let (legacy_temp, legacy_shim) = make_shim("0.45.1", "");
    let legacy =
        room.backend(&legacy_shim)
            .probe_presence(&room.runtime, "rimz-test", Duration::ZERO);
    assert_eq!(legacy, session::PresenceProbe::Silent);
    let legacy_log = support::shim_log(&legacy_temp);
    assert_eq!(
        support::command_count(&legacy_log, "action list-clients"),
        0,
        "pre-0.46 probe must not call list-clients:\n{legacy_log}"
    );
    assert_eq!(
        support::command_count(&legacy_log, "pipe --name rimz:dump_topology"),
        1,
        "{legacy_log}"
    );
}

#[cfg(unix)]
fn runtime_dir_beside_shim(temp: &tempfile::TempDir) -> PathBuf {
    temp.path().join("run")
}

#[cfg(unix)]
fn socket_listing_fixture(reply: &str) -> (tempfile::TempDir, ZellijBackend, PathBuf) {
    let (temp, shim) = support::zellij_shim(&format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/zellij.log\"\n{reply}\n"
    ));
    let mut backend =
        ZellijBackend::with_program_and_runtime_for_test(&shim, runtime_dir_beside_shim(&temp));
    backend.socket_dir = Some(temp.path().join("sock"));
    let socket = socket::spec_socket_path(&backend.cmd(), "room");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    (temp, backend, socket)
}

#[cfg(unix)]
fn denied_connect(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(nix::libc::EACCES))
}

#[cfg(unix)]
#[test]
fn unlisted_socket_denial_is_not_an_absent_or_exited_session() {
    let replies = [
        "printf 'No active zellij sessions found.\\n' >&2; exit 1",
        "printf 'There is no active session!\\n' >&2; exit 1",
        "printf 'room [Created 1m ago] (EXITED - attach to resurrect)\\n'",
    ];
    let results: Vec<_> = replies.into_iter().map(|reply| {
        let (temp, mut backend, socket) = socket_listing_fixture(reply);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        backend.socket_connect = Some(denied_connect);
        let listing = backend.list_sessions();
        let liveness = backend.session_liveness("room");
        let denied = |error: &MuxErr| matches!(error, MuxErr::SocketConnectDenied { mux: crate::MuxName::Zellij, socket: path, reason } if path == &socket && reason.contains("Permission denied"));
        let correct = listing.as_ref().is_err_and(&denied) && liveness.as_ref().is_err_and(&denied);
        let log = support::shim_log(&temp);
        let attempts = if reply.contains("There is no active session!") { 6 } else { 1 };
        assert_eq!(support::command_count(&log, "list-sessions"), attempts, "{log}");
        (reply, correct, listing, liveness)
    }).collect();
    assert!(
        results.iter().all(|(_, correct, _, _)| *correct),
        "{results:?}"
    );
}

#[cfg(unix)]
#[test]
fn listing_permission_denied_names_the_child_socket_directory() {
    let (temp, backend, socket) =
        socket_listing_fixture("printf 'Error occurred: PermissionDenied\\n' >&2; exit 1");
    let results = [
        backend.list_sessions().map(|_| ()),
        backend.session_liveness("room").map(|_| ()),
    ];
    assert!(results.iter().all(|result| matches!(result, Err(MuxErr::SocketConnectDenied { socket: path, .. }) if path == socket.parent().unwrap())), "{results:?}");
    assert_eq!(
        support::command_count(&support::shim_log(&temp), "list-sessions"),
        2
    );
}

#[cfg(unix)]
#[test]
fn delete_session_does_not_hide_socket_denial() {
    for reply in [
        "printf 'Session room not found\\n' >&2; exit 1",
        "printf 'Session: \"room\" successfully deleted.\\n'",
    ] {
        let (temp, mut backend, socket) = socket_listing_fixture(reply);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        backend.socket_connect = Some(denied_connect);
        let result = backend.kill_session("room");
        assert!(
            matches!(&result, Err(MuxErr::SocketConnectDenied { socket: path, .. }) if path == &socket),
            "{reply}: {result:?}"
        );
        assert_eq!(
            support::command_count(&support::shim_log(&temp), "delete-session"),
            0,
            "{reply}"
        );
    }
}

#[cfg(unix)]
#[test]
fn accepting_socket_overrides_missing_or_exited_listing_without_running_it() {
    for reply in [
        "printf 'No active zellij sessions found.\\n' >&2; exit 1",
        "printf 'room [Created 1m ago] (EXITED - attach to resurrect)\\n'",
    ] {
        let (temp, mut backend, socket) = socket_listing_fixture(reply);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        backend.socket_connect = Some(|_| Ok(()));
        assert_eq!(
            backend.session_liveness("room").unwrap(),
            crate::mux::SessionLiveness::Live,
            "{reply}",
        );
        assert_eq!(
            support::command_count(&support::shim_log(&temp), "list-sessions"),
            0,
            "{reply}",
        );
    }
}

#[cfg(unix)]
#[test]
fn full_socket_backlog_is_live_without_running_the_listing() {
    let (temp, mut backend, socket) =
        socket_listing_fixture("printf 'No active zellij sessions found.\\n' >&2; exit 1");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    backend.socket_connect = Some(|_| Err(std::io::ErrorKind::WouldBlock.into()));
    assert_eq!(
        backend.session_liveness("room").unwrap(),
        crate::mux::SessionLiveness::Live,
    );
    assert_eq!(
        support::command_count(&support::shim_log(&temp), "list-sessions"),
        0,
    );
    assert_eq!(backend.list_sessions().unwrap(), ["room"]);
    assert_eq!(
        support::command_count(&support::shim_log(&temp), "list-sessions"),
        1,
    );
}

#[cfg(unix)]
#[test]
fn nonaccepting_socket_preserves_listing_classification() {
    for reply in [
        "printf 'No active zellij sessions found.\\n' >&2; exit 1",
        "printf 'There is no active session!\\n' >&2; exit 1",
        "printf 'room [Created 1m ago] (EXITED - attach to resurrect)\\n'",
    ] {
        let (temp, mut backend, socket) = socket_listing_fixture(reply);
        let expected = if reply.contains("EXITED") {
            crate::mux::SessionLiveness::Exited
        } else {
            crate::mux::SessionLiveness::Absent
        };
        assert!(backend.list_sessions().unwrap().is_empty());
        assert_eq!(backend.session_liveness("room").unwrap(), expected);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        for connect in [
            (|_: &Path| Err(std::io::ErrorKind::ConnectionRefused.into()))
                as fn(&Path) -> std::io::Result<()>,
            |_| Err(std::io::ErrorKind::NotFound.into()),
            |_| Err(std::io::ErrorKind::Other.into()),
        ] {
            backend.socket_connect = Some(connect);
            assert!(backend.list_sessions().unwrap().is_empty());
            assert_eq!(backend.session_liveness("room").unwrap(), expected);
        }
        let attempts = if reply.contains("There is no active session!") {
            6
        } else {
            1
        };
        assert_eq!(
            support::command_count(&support::shim_log(&temp), "list-sessions"),
            2 + 6 * attempts
        );
        drop(listener);
    }
}

#[cfg(unix)]
#[test]
fn listing_includes_unlisted_accepting_sockets_but_not_refused_ones() {
    let (temp, mut backend, socket) = socket_listing_fixture("printf 'listed [Created 1m ago]\\n'");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let refused = socket.with_file_name("refused");
    let _refused_listener = std::os::unix::net::UnixListener::bind(&refused).unwrap();
    backend.socket_connect = Some(|path| {
        if path.file_name().unwrap() == "room" {
            Ok(())
        } else {
            Err(std::io::ErrorKind::ConnectionRefused.into())
        }
    });
    let mut sessions = backend.list_sessions().unwrap();
    sessions.sort();
    assert_eq!(sessions, ["listed", "room"]);
    assert_eq!(
        support::command_count(&support::shim_log(&temp), "list-sessions"),
        1,
    );
}

#[cfg(unix)]
#[test]
fn socket_probe_skips_live_sessions_directories_and_regular_files() {
    let (temp, mut backend, socket) = socket_listing_fixture("printf 'room [Created 1m ago]\\n'");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::fs::create_dir(socket.parent().unwrap().join("session_info")).unwrap();
    std::fs::write(socket.parent().unwrap().join("regular"), "").unwrap();
    backend.socket_connect = Some(|_| panic!("live sockets and non-sockets must not be probed"));
    assert_eq!(backend.list_sessions().unwrap(), ["room"]);
    backend.socket_connect = Some(|_| Ok(()));
    assert_eq!(
        backend.session_liveness("room").unwrap(),
        crate::mux::SessionLiveness::Live
    );
    backend.socket_connect = Some(denied_connect);
    assert_eq!(
        backend.session_liveness("another").unwrap(),
        crate::mux::SessionLiveness::Absent
    );
    assert_eq!(
        support::command_count(&support::shim_log(&temp), "list-sessions"),
        2
    );
}

#[cfg(unix)]
fn seed_backend_session_index(backend: &ZellijBackend, entries: &[(&str, Option<&str>)]) {
    let spec = backend.cmd();
    let index_path = super::session_index::index_path_for_spec(&spec)
        .expect("backend test fixture must resolve an index path");
    super::session_index::seed_for_test(&index_path, entries);
}

#[cfg(unix)]
#[test]
fn listing_deduplicates_046_id_socket_maps_unlisted_id_and_skips_lock_files() {
    let (temp, mut backend, name_socket) =
        socket_listing_fixture("printf 'probe-room [Created 2m ago]\\n'");
    seed_backend_session_index(&backend, &[("probe-room", Some("ee17a3f16811"))]);
    let sock_dir = name_socket.parent().unwrap();
    let _id_listener =
        std::os::unix::net::UnixListener::bind(sock_dir.join("ee17a3f16811")).unwrap();
    std::fs::write(sock_dir.join(".ee17a3f16811.lock"), "").unwrap();
    backend.socket_connect =
        Some(|_| panic!("listed 0.46 ID socket and lock file must not be probed"));
    assert_eq!(
        backend.list_sessions().unwrap(),
        ["probe-room"],
        "a listed session must not be duplicated by its 0.46 ID socket"
    );

    let (_temp2, mut backend2, name_socket2) =
        socket_listing_fixture("printf 'No active zellij sessions found.\\n' >&2; exit 1");
    seed_backend_session_index(&backend2, &[("probe-room", Some("ee17a3f16811"))]);
    let sock_dir2 = name_socket2.parent().unwrap();
    let _id_listener2 =
        std::os::unix::net::UnixListener::bind(sock_dir2.join("ee17a3f16811")).unwrap();
    let _legacy_listener =
        std::os::unix::net::UnixListener::bind(sock_dir2.join("legacy-room")).unwrap();
    std::fs::write(sock_dir2.join(".ee17a3f16811.lock"), "").unwrap();
    backend2.socket_connect = Some(|_| Ok(()));
    let mut sessions = backend2.list_sessions().unwrap();
    sessions.sort();
    assert_eq!(sessions, ["legacy-room", "probe-room"]);
    drop(temp);
}

#[cfg(unix)]
#[test]
fn liveness_and_delete_probe_046_session_id_socket() {
    let (temp, mut backend, name_socket) =
        socket_listing_fixture("printf 'No active zellij sessions found.\\n' >&2; exit 1");
    seed_backend_session_index(&backend, &[("probe-room", Some("ee17a3f16811"))]);
    let id_socket = name_socket.with_file_name("ee17a3f16811");
    let _listener = std::os::unix::net::UnixListener::bind(&id_socket).unwrap();

    let spec = backend.cmd();
    assert_eq!(socket::spec_socket_path(&spec, "probe-room"), id_socket);
    assert_eq!(
        socket::spec_socket_path(&spec, "unknown-room"),
        name_socket.with_file_name("unknown-room")
    );

    backend.socket_connect = Some(|_| Ok(()));
    assert_eq!(
        backend.session_liveness("probe-room").unwrap(),
        crate::mux::SessionLiveness::Live
    );
    assert_eq!(
        support::command_count(&support::shim_log(&temp), "list-sessions"),
        0
    );

    backend.socket_connect = Some(denied_connect);
    assert!(matches!(
        backend.session_liveness("probe-room"),
        Err(MuxErr::SocketConnectDenied { socket, .. }) if socket == id_socket
    ));
    assert!(matches!(
        backend.kill_session("probe-room"),
        Err(MuxErr::SocketConnectDenied { socket, .. }) if socket == id_socket
    ));
    assert_eq!(
        support::command_count(&support::shim_log(&temp), "delete-session"),
        0
    );
}

#[cfg(unix)]
#[test]
fn refused_live_session_tracks_046_id_socket_and_ignores_lock_files() {
    let (temp, backend) = counting_action_shim(&format!(
        "if [ \"$n\" -lt 3 ]; then {REFUSE}; fi; printf 'done\\n'"
    ));
    let action = pinned(&temp, backend.zellij_action("probe-room")).arg("new-pane");
    let index_path =
        super::session_index::index_path_for_spec(&action).expect("index path for action spec");
    super::session_index::seed_for_test(&index_path, &[("probe-room", Some("ee17a3f16811"))]);
    let id_socket = temp.path().join("sock/contract_version_1/ee17a3f16811");
    std::fs::create_dir_all(id_socket.parent().unwrap()).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(&id_socket).unwrap();
    let output = action.run().expect("0.46 ID socket refusal clears");
    assert_eq!(output.stdout, b"done\n");
    assert_eq!(action_runs(&temp), 3);

    let (temp_lock, backend_lock) = counting_action_shim(REFUSE);
    let sock_dir = temp_lock.path().join("sock/contract_version_1");
    std::fs::create_dir_all(&sock_dir).unwrap();
    std::fs::write(sock_dir.join(".ee17a3f16811.lock"), "").unwrap();
    pinned(&temp_lock, backend_lock.cmd())
        .arg("list-sessions")
        .run()
        .expect_err("lock file alone does not prove a live session");
    assert_eq!(
        action_runs(&temp_lock),
        1,
        "regular lock file must not trigger refusal reruns"
    );

    let _live_sock = std::os::unix::net::UnixListener::bind(sock_dir.join("ee17a3f16811")).unwrap();
    pinned(&temp_lock, backend_lock.cmd())
        .arg("list-sessions")
        .run()
        .expect_err("refusal with real socket still stops at bound");
    assert_eq!(
        action_runs(&temp_lock),
        1 + 1 + PREDISPATCH_REFUSAL_RERUNS,
        "actual socket still triggers refusal reruns"
    );
}

#[cfg(unix)]
#[test]
fn backend_resurrection_cache_paths_and_purge_cover_046_id_via_index() {
    let (_temp, backend, _socket) = socket_listing_fixture("exit 0");
    seed_backend_session_index(&backend, &[("probe-room", Some("ee17a3f16811"))]);
    let cache_dir =
        super::session_index::zellij_cache_dir_for_spec(&backend.cmd()).expect("backend cache dir");
    let session_info = cache_dir.join("contract_version_1/session_info");
    let id_dir = session_info.join("ee17a3f16811");
    let legacy_dir = session_info.join("probe-room");
    std::fs::create_dir_all(&id_dir).unwrap();
    std::fs::write(id_dir.join("session-layout.kdl"), b"layout").unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();

    let (root, mut found) = backend
        .resurrection_cache_paths("probe-room")
        .expect("resurrection cache paths");
    assert_eq!(root, cache_dir);
    found.sort();
    let mut expected = vec![id_dir.clone(), legacy_dir.clone()];
    expected.sort();
    assert_eq!(found, expected);

    let mut purged = backend.purge_resurrection_cache("probe-room");
    purged.sort();
    assert_eq!(purged, expected);
    assert_eq!(backend.resurrection_cache_paths("probe-room"), None);
    assert!(!id_dir.exists());
    assert!(!legacy_dir.exists());
}

#[cfg(unix)]
#[test]
fn backend_server_socket_name_reads_own_env_and_omits_display_name_matches() {
    let (_temp, backend, _socket) = socket_listing_fixture("exit 0");
    seed_backend_session_index(
        &backend,
        &[("probe-room", Some("ee17a3f16811")), ("legacy-room", None)],
    );
    assert_eq!(
        backend.server_socket_name("probe-room").as_deref(),
        Some("ee17a3f16811")
    );
    assert_eq!(
        backend.server_socket_name("legacy-room"),
        None,
        "migrated row whose socket name equals the display name returns None"
    );
    assert_eq!(backend.server_socket_name("absent-room"), None);
    assert_eq!(
        crate::mux::TmuxBackend::default().server_socket_name("probe-room"),
        None
    );
}

#[cfg(unix)]
#[test]
fn backend_cmd_strips_default_socket_dir_and_keeps_custom_override() {
    let temp = tempfile::tempdir().expect("tempdir");
    let uid = nix::unistd::Uid::current().as_raw().to_string();
    let default_base = socket::socket_base_from(None, Some(temp.path()), temp.path(), &uid);

    let mut default_pinned = ZellijBackend::with_runtime_dir(temp.path());
    default_pinned.socket_dir = Some(default_base);
    let default_spec = default_pinned.cmd();
    assert!(
        default_spec.env_remove.contains("ZELLIJ_SOCKET_DIR")
            && !default_spec.env.contains_key("ZELLIJ_SOCKET_DIR"),
        "a socket_dir equal to the child's default base must be stripped: {default_spec:?}"
    );

    let custom_base = temp.path().join("custom-sock");
    let mut custom_pinned = ZellijBackend::with_runtime_dir(temp.path());
    custom_pinned.socket_dir = Some(custom_base.clone());
    let custom_spec = custom_pinned.cmd();
    assert_eq!(
        custom_spec.env.get("ZELLIJ_SOCKET_DIR").map(Path::new),
        Some(custom_base.as_path()),
        "a non-default socket_dir must survive normalization: {custom_spec:?}"
    );
}

#[cfg(unix)]
use super::backend::{off_spec_sidebars, reconcile_pane};
pub(crate) mod support;

#[cfg(unix)]
use self::support::{command_count, shim_log, zellij_shim};

#[cfg(unix)]
use crate::config::MultiplexerConfig;
#[cfg(unix)]
use crate::disk::paths::RuntimePaths;
#[cfg(unix)]
use crate::ids::{PaneId, WorkspaceId};
#[cfg(unix)]
use crate::mux::zellij::pane_topology::{
    PaneTopologyCache, PaneTopologyPane, TopologyClients, write_pane_topology_cache,
};
#[cfg(unix)]
use crate::mux::{
    ClientFocusOptions, LayoutColumn, LayoutPanes, MuxBackend, PaneCmd, PaneListOptions,
    PaneReadConsistency, SessionHealth, SidebarLiveness, SidebarPaneOptions, SidebarWidth,
    SplitDirection, SplitPaneOptions, SplitPlacement, SplitTarget, TabOptions, WidthSyncOptions,
};
#[cfg(unix)]
use crate::utils::time::unix_now_ms;

#[test]
fn tab_move_count_places_new_last_tab_after_anchor() {
    assert_eq!(backend::moves_to_place_after(0, 2), 1);
    assert_eq!(backend::moves_to_place_after(2, 4), 1);
    assert_eq!(backend::moves_to_place_after(3, 4), 0);
    assert_eq!(backend::moves_to_place_after(4, 4), 0);
    assert_eq!(backend::moves_to_place_after(8, 4), 0);
}

#[test]
fn pane_short_name_uses_program_basename() {
    assert_eq!(
        pane_short_name(&[
            "/opt/rimz".to_owned(),
            "agents".to_owned(),
            "exec".to_owned(),
            "claude".to_owned(),
        ]),
        Some("rimz".to_owned()),
    );
    assert_eq!(
        pane_short_name(&["/usr/bin/zsh".to_owned(), "-l".to_owned()]),
        Some("zsh".to_owned()),
    );
    assert_eq!(pane_short_name(&[]), None);
}

#[cfg(unix)]
#[test]
fn send_keys_separates_dash_leading_text_from_zellij_options() {
    let (temp, shim) = support::logging_shim();
    let backend = ZellijBackend::with_program_for_test(&shim);
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");

    backend
        .send_keys(&pane, "room-a", "- keep the open questions")
        .expect("send literal text");

    assert_eq!(
        shim_log(&temp).trim(),
        "--session room-a action write-chars --pane-id terminal_7 -- - keep the open questions"
    );
}

#[cfg(unix)]
#[test]
fn every_pane_io_action_names_the_session() {
    let (temp, shim) = support::logging_shim();
    let backend = ZellijBackend::with_program_for_test(&shim);
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let session = "room-a";

    backend.send_keys(&pane, session, "hi").expect("send keys");
    backend
        .send_key(&pane, session, crate::pane::keys::NamedKey::Enter)
        .expect("send key");
    backend.paste_text(&pane, session, "hi").expect("paste");
    backend
        .capture_pane(&pane, session, None, false)
        .expect("capture");

    let log = shim_log(&temp);
    let verbs = log
        .lines()
        .map(|line| {
            line.strip_prefix("--session room-a action ")
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or_else(|| panic!("session-less pane action: {line}"))
        })
        .collect::<Vec<_>>();
    assert_eq!(verbs, ["write-chars", "write", "write", "dump-screen"]);
}

#[cfg(unix)]
#[test]
fn capture_pane_retries_a_zero_byte_reply() {
    let (temp, backend) =
        counting_action_shim("if [ \"$n\" -gt 1 ]; then printf 'pane content\\n'; fi");
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let capture = backend.capture_pane(&pane, "room", None, false).unwrap();

    assert_eq!(capture.raw_text, "pane content\n");
    assert_eq!(action_runs(&temp), 2);
}

#[cfg(unix)]
#[test]
fn capture_pane_errors_after_exhausting_zero_byte_replies() {
    let (temp, backend) = counting_action_shim("exit 0");
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let result = backend.capture_pane(&pane, "room", None, false);

    assert!(matches!(&result, Err(MuxErr::Output { .. })), "{result:?}");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("dump-screen") && err.contains("returned nothing"),
        "{err}"
    );
    assert_eq!(action_runs(&temp), TRANSIENT_EMPTY_ATTEMPTS);
}

#[cfg(unix)]
#[test]
fn capture_pane_keeps_a_blank_reply_without_retry() {
    let (temp, backend) = counting_action_shim("printf '\\n'");
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let capture = backend.capture_pane(&pane, "room", Some(5), false).unwrap();

    assert_eq!(capture.raw_text, "");
    assert!(capture.lines.is_empty());
    assert_eq!(action_runs(&temp), 1);
}

#[cfg(unix)]
#[test]
fn capture_pane_keeps_stdout_banner_text_without_retry() {
    for banner in ["Session 'x' not found", "There is no active session!"] {
        let (temp, backend) = counting_action_shim(&format!("printf \"{banner}\\n\""));
        let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
        let capture = backend.capture_pane(&pane, "room", None, false).unwrap();

        assert_eq!(capture.raw_text, format!("{banner}\n"));
        assert_eq!(action_runs(&temp), 1);
    }
}

#[cfg(unix)]
#[test]
fn capture_pane_classifies_a_stderr_banner_without_retry() {
    let (temp, backend) = counting_action_shim("printf \"Session 'room' not found\\n\" >&2");
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let result = backend.capture_pane(&pane, "room", None, false);

    assert!(
        matches!(&result, Err(MuxErr::SessionNotFound { session }) if session == "room"),
        "{result:?}"
    );
    assert_eq!(action_runs(&temp), 1);
}

#[cfg(unix)]
#[test]
fn paste_text_chunks_large_byte_streams_without_changing_bytes() {
    use crate::pane::keys::{BRACKET_PASTE_CLOSE, BRACKET_PASTE_OPEN};

    for (text, exact_chunks) in [
        (String::new(), Some(1)),
        ("x".repeat(100), Some(1)),
        ("é\r\n\0\x1b[200~".repeat(2048), None),
    ] {
        let (temp, shim) = support::logging_shim();
        let backend = ZellijBackend::with_program_for_test(&shim);
        let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
        backend
            .paste_text(&pane, "room-a", &text)
            .expect("paste text");
        let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
        let expected =
            format!("{BRACKET_PASTE_OPEN}{normalized}{BRACKET_PASTE_CLOSE}").into_bytes();
        let log = shim_log(&temp);
        let write_count = log.lines().count();
        assert_eq!(write_count, expected.len().div_ceil(ZELLIJ_WRITE_CHUNK));
        if let Some(expected_chunks) = exact_chunks {
            assert_eq!(write_count, expected_chunks);
        } else {
            assert!(write_count > 1);
        }
        let mut actual = Vec::new();
        for line in log.lines() {
            let bytes = line
                .strip_prefix("--session room-a action write --pane-id terminal_7 ")
                .expect("targeted byte write")
                .split_whitespace()
                .map(|byte| byte.parse::<u8>().expect("decimal byte"))
                .collect::<Vec<_>>();
            assert!(bytes.len() <= ZELLIJ_WRITE_CHUNK);
            actual.extend(bytes);
        }
        assert_eq!(actual, expected);
    }
}

#[cfg(unix)]
#[test]
fn paste_text_closes_after_second_failed_zellij_chunk() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ -e "$dir/first-chunk" ]; then
    if [ -e "$dir/failed-chunk" ]; then
        printf 'close failed\n' >&2
        exit 2
    fi
    touch "$dir/failed-chunk"
    printf 'chunk failed\n' >&2
    exit 1
fi
touch "$dir/first-chunk"
"#,
    );
    let backend = ZellijBackend::with_program_for_test(&shim);
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let err = backend
        .paste_text(&pane, "room-a", &"x".repeat(20 * 1024))
        .expect_err("second chunk fails");
    assert!(err.to_string().contains("chunk failed"));
    let log = shim_log(&temp);
    let writes = log
        .lines()
        .map(|line| {
            line.strip_prefix("--session room-a action write --pane-id terminal_7 ")
                .expect("targeted byte write")
                .split_whitespace()
                .map(|byte| byte.parse::<u8>().expect("decimal byte"))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        writes.len(),
        3,
        "no body chunks after the failed second chunk"
    );
    let expected = format!(
        "{}{}",
        crate::pane::keys::BRACKET_PASTE_OPEN,
        "x".repeat(20 * 1024)
    );
    assert_eq!(writes[0], expected.as_bytes()[..ZELLIJ_WRITE_CHUNK]);
    assert_eq!(
        writes[1],
        expected.as_bytes()[ZELLIJ_WRITE_CHUNK..2 * ZELLIJ_WRITE_CHUNK]
    );
    assert_eq!(writes[2], crate::pane::keys::BRACKET_PASTE_CLOSE.as_bytes());
}

#[cfg(unix)]
struct TestRoom {
    runtime_root: tempfile::TempDir,
    project_root: tempfile::TempDir,
    workspace_id: WorkspaceId,
    runtime: RuntimePaths,
}

#[cfg(unix)]
#[test]
fn birth_seeds_presence_permissions_before_spawning_the_client() {
    let room = TestRoom::new();
    let (_temp, shim) = support::zellij_shim(
        r#"#!/bin/sh
if [ -s "$HOME/zellij/permissions.kdl" ]; then
    printf seeded > "$HOME/birth-grant"
else
    printf missing > "$HOME/birth-grant"
fi
printf 'intentional birth refusal\n' >&2
exit 1
"#,
    );
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, room.runtime_root.path());
    assert!(
        backend
            .create_session_with_sidebar(&room.sidebar_options(120), &[])
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(room.runtime_root.path().join("birth-grant")).unwrap(),
        "seeded"
    );
}

#[cfg(unix)]
impl TestRoom {
    fn new() -> Self {
        let runtime_root = tempfile::TempDir::new().expect("runtime tempdir");
        let project_root = tempfile::TempDir::new().expect("project tempdir");
        let workspace_id = WorkspaceId::from_project_root(project_root.path());
        let runtime =
            RuntimePaths::under(workspace_id.clone(), runtime_root.path()).expect("runtime");
        runtime.ensure_dirs().expect("runtime dirs");
        Self {
            runtime_root,
            project_root,
            workspace_id,
            runtime,
        }
    }

    fn backend(&self, shim: &std::path::Path) -> ZellijBackend {
        ZellijBackend::with_program_and_runtime_for_test(shim, self.runtime_root.path())
    }

    fn publish_workspace(&self) {
        let state = crate::disk::paths::StatePaths::under(
            self.workspace_id.clone(),
            self.runtime_root.path(),
        )
        .unwrap();
        state.ensure_dirs().unwrap();
        crate::workspace::record::write(
            &state,
            &crate::workspace::record::WorkspaceRecord {
                layout: 2,
                workspace_id: self.workspace_id.clone(),
                project_root: self.project_root.path().to_path_buf(),
                worktree_root: None,
                session_name: "rimz-test".to_owned(),
                root_class: crate::workspace::RootClass::Directory,
                rimz_bin: None,
                rimz_build: None,
                host_pid_ns: None,
                pins: crate::ids::RoomLogins::new(),
                remote_control_off: Default::default(),
                agent_shell: None,
                terminal_path: None,
                skipped: Vec::new(),
                updated_at: jiff::Timestamp::now(),
            },
        )
        .unwrap();
    }

    fn write_cache(
        &self,
        produced_at_ms: u64,
        focused_pane: Option<u64>,
        clients: Option<TopologyClients>,
        panes: Vec<PaneTopologyPane>,
    ) {
        write_pane_topology_cache(
            &self.runtime,
            &PaneTopologyCache {
                session_name: "rimz-test".to_owned(),
                produced_at_ms,
                writer: None,
                focused_pane,
                clients_withheld: false,
                clients,
                panes,
            },
        )
        .expect("write topology cache");
    }

    fn sidebar_options(&self, view_cols: u16) -> SidebarPaneOptions {
        let width = SidebarWidth::default();
        let view_cols = std::num::NonZeroU16::new(view_cols).expect("nonzero test view");
        let requested_cols = std::num::NonZeroU16::new(
            u16::try_from(width.target_cols(u64::from(view_cols.get()))).expect("test target"),
        )
        .expect("nonzero test width");
        let share = crate::mux::WidthPermille::from_cols(requested_cols, view_cols);
        SidebarPaneOptions {
            runtime: self.runtime.clone(),
            session_name: "rimz-test".to_owned(),
            workspace_id: self.workspace_id.clone(),
            project_root: self.project_root.path().to_path_buf(),
            extra_env: Default::default(),
            cwd: self.project_root.path().to_path_buf(),
            target: crate::mux::SidebarTarget {
                share,
                max_cols: width.max_cols,
                pinned: false,
            },
            max_percent: width.max_percent,
            detected_view_size: None,
            rimz_bin: "rimz".into(),
            pristine_birth: false,
            config: MultiplexerConfig::default(),
            resume_tabs: Vec::new(),
            refresh_ms: None,
        }
    }
}

#[test]
fn existing_session_attach_has_no_creation_or_options_tail() {
    let spec = ZellijBackend::default().attach_existing_command("rimz-test");

    assert_eq!(spec.args, ["attach", "rimz-test"]);
    assert!(!spec.args.iter().any(|arg| arg == "--create"));
    assert!(!spec.args.iter().any(|arg| arg == "options"));
}

#[test]
fn existing_session_attach_starts_rimz_style_in_locked_mode() {
    let spec = ZellijBackend::default()
        .existing_attach_with_style("rimz-test", crate::config::RoomStyle::Rimz);
    assert_eq!(
        spec.args,
        ["attach", "rimz-test", "options", "--default-mode", "locked"]
    );
    assert!(!spec.args.iter().any(|arg| arg == "--create"));
}

#[test]
fn managed_attach_never_creates_and_removes_outer_mux_context() {
    let spec = ZellijBackend::default()
        .attach_command("rimz-test", &crate::config::MultiplexerConfig::default());
    for key in crate::mux::AMBIENT_MUX_ENV {
        assert!(
            spec.env_remove.contains(key),
            "{key} remains inherited by the attach client"
        );
    }
    assert_eq!(
        spec.args,
        ["attach", "rimz-test", "options", "--default-mode", "locked"]
    );
    assert!(
        !spec.env_remove.contains("RIMZ_REMOTE_LINEAGE"),
        "the attach client must keep its lineage for predecessor reaping"
    );
}

#[cfg(unix)]
#[test]
fn background_session_birth_removes_outer_mux_context() {
    let room = TestRoom::new();
    let spec = ZellijBackend::default().background_session_command(
        &room.sidebar_options(120),
        std::path::Path::new("/layout.kdl"),
    );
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
    assert!(spec.args.iter().any(|arg| arg == "--create-background"));
    for (key, value) in crate::workspace::pin_env(&room.workspace_id, room.project_root.path()) {
        assert_eq!(spec.env.get(&key), Some(&value));
    }
}

#[test]
fn readonly_attach_relies_on_the_broadcast_ttyd_input_boundary() {
    let spec = ZellijBackend::default().attach_readonly_command("rimz-test");

    assert_eq!(spec.args, ["attach", "rimz-test"]);
}

#[cfg(unix)]
#[test]
fn live_session_that_fails_native_probe_is_unresponsive() {
    let room = TestRoom::new();
    let (_temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
case " $* " in
  *" action list-panes --all --json "*) exit 1 ;;
esac
exit 0
"#,
    );

    let health = room
        .backend(&shim)
        .with_health_probe_timeout_for_test(Duration::from_millis(50))
        .ensure_clean_session(&room.sidebar_options(120), &[])
        .expect("classify live session");

    assert_eq!(health, SessionHealth::Unresponsive);
}

#[cfg(unix)]
#[test]
fn open_sidebar_refuses_live_room_without_deleting_session() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
exit 0
"#,
    );

    let opened = room
        .backend(&shim)
        .open_sidebar(&room.sidebar_options(120), &[]);

    let err = opened.expect_err("a live room refuses open_sidebar");
    assert!(
        err.to_string().contains("already live"),
        "unexpected error: {err}"
    );
    assert_eq!(
        command_count(&shim_log(&temp), "delete-session"),
        0,
        "open_sidebar must never delete a live session"
    );
}

#[cfg(unix)]
#[test]
fn live_session_native_probe_accepts_success_before_deadline() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; marker="$dir/probe-failed"
printf '%s\n' "$*" >> "$log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
case " $* " in
  *" action list-panes --all --json "*)
    if [ ! -e "$marker" ]; then : > "$marker"; exit 1; fi
    printf '[]\n'; exit 0 ;;
esac
exit 0
"#,
    );

    let health = room
        .backend(&shim)
        .with_health_probe_timeout_for_test(Duration::from_millis(500))
        .ensure_clean_session(&room.sidebar_options(120), &[])
        .expect("classify live session");

    assert_eq!(health, SessionHealth::Healthy);
    assert_eq!(
        command_count(&shim_log(&temp), "action list-panes --all --json"),
        2,
    );
}

#[cfg(unix)]
#[test]
fn wedged_birth_client_refuses_with_the_birth_bound() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "list-sessions" ]; then exit 0; fi
case " $* " in
  *" attach --create-background "*) exec sleep 30 ;;
esac
exit 0
"#,
    );
    let started = std::time::Instant::now();

    let err = room
        .backend(&shim)
        .with_birth_timeout_for_test(Duration::from_secs(1))
        .ensure_clean_session(&room.sidebar_options(120), &[])
        .expect_err("a wedged birth refuses rather than reading as stuck");

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the birth client outlived its bound: {:?}",
        started.elapsed()
    );
    assert!(
        matches!(
            err,
            crate::mux::MuxErr::Timeout { timeout, .. } if timeout == Duration::from_secs(1)
        ),
        "{err}"
    );
    let message = err.to_string();
    assert!(
        message.contains("attach rimz-test") && message.contains("within 1s; killed"),
        "{message}"
    );
    let log = shim_log(&temp);
    assert_eq!(command_count(&log, "attach --create-background"), 1);
    assert_eq!(command_count(&log, "delete-session"), 0);
}

const LIST_PANES: &str = "action list-panes --all --json";

#[cfg(unix)]
#[test]
fn pane_content_size_reads_terminal_content_not_outer_geometry() {
    let (temp, shim) = support::pane_roster_shim(
        r#"[{"id":7,"is_plugin":true,"pane_content_rows":1,"pane_content_columns":2},{"id":7,"pane_rows":40,"pane_columns":120,"pane_content_rows":38,"pane_content_columns":118}]"#,
    );
    let backend = ZellijBackend::with_program_for_test(&shim);
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    assert_eq!(
        backend
            .pane_content_size(&pane, Some("room-a"), Duration::from_secs(2))
            .ok(),
        Some(Some(crate::mux::PaneContentSize {
            rows: 38,
            cols: 118
        })),
    );
    assert_eq!(
        shim_log(&temp).trim(),
        "--session room-a action list-panes --all --json"
    );
}

#[cfg(unix)]
#[test]
fn pane_content_size_preserves_zero_and_missing_panes() {
    let (_temp, shim) =
        support::pane_roster_shim(r#"[{"id":7,"pane_content_rows":0,"pane_content_columns":118}]"#);
    let backend = ZellijBackend::with_program_for_test(&shim);
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    assert_eq!(
        backend
            .pane_content_size(&pane, Some("room-a"), Duration::from_secs(2))
            .ok(),
        Some(Some(crate::mux::PaneContentSize { rows: 0, cols: 118 }))
    );
    let missing = PaneId::from_parts(crate::MuxName::Zellij, "terminal_8");
    assert_eq!(
        backend
            .pane_content_size(&missing, Some("room-a"), Duration::from_secs(2))
            .ok(),
        Some(None)
    );
}

#[cfg(unix)]
#[test]
fn pane_room_check_reruns_a_transient_empty_listing() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
case $(wc -l < "$dir/zellij.log") in
  1) exit 0 ;;
  2) printf ' \n'; exit 0 ;;
esac
printf '[{"id":0,"is_plugin":false}]\n'
"#,
    );

    ZellijBackend::with_program_for_test(&shim)
        .require_pane_in_session(
            &PaneId::from_parts(crate::MuxName::Zellij, "terminal_0"),
            "rimz-test",
        )
        .expect("the pane is in the room once the listing answers");

    assert_eq!(command_count(&shim_log(&temp), LIST_PANES), 3);
}

#[cfg(unix)]
#[test]
fn pane_listing_retries_non_arrays_but_rejects_invalid_elements() {
    use crate::mux::MuxErr;

    let (temp, shim) = support::pane_roster_shim("[]");
    let listed = ZellijBackend::with_program_for_test(&shim)
        .raw_listed_panes("rimz-test", Duration::from_secs(5))
        .expect("an empty roster is an answer");
    assert!(listed.is_empty());
    assert_eq!(command_count(&shim_log(&temp), LIST_PANES), 1);

    let (temp, shim) = support::pane_roster_shim("[{}]");
    let err = ZellijBackend::with_program_for_test(&shim)
        .raw_listed_panes("rimz-test", Duration::from_secs(5))
        .expect_err("invalid array elements are not an answer");
    assert!(matches!(err, MuxErr::Output { .. }), "{err}");
    assert_eq!(command_count(&shim_log(&temp), LIST_PANES), 1);

    let (temp, shim) = support::failing_roster_shim();
    let err = ZellijBackend::with_program_for_test(&shim)
        .raw_listed_panes("rimz-test", Duration::from_secs(5))
        .expect_err("a failed listing is not an answer");
    assert!(matches!(err, MuxErr::Command { .. }), "{err}");
    assert_eq!(command_count(&shim_log(&temp), LIST_PANES), 1);

    for reply in ["", "1", "{}", "a foreign banner", "[{"] {
        let (temp, shim) = support::pane_roster_shim(reply);
        let err = ZellijBackend::with_program_for_test(&shim)
            .raw_listed_panes("rimz-test", Duration::from_secs(5))
            .expect_err("a listing that never returns an array is not an answer");
        assert!(
            err.to_string()
                .contains("`list-panes --all --json` returned no array on every attempt"),
            "{err}"
        );
        assert_eq!(command_count(&shim_log(&temp), LIST_PANES), 5, "{reply}");
    }
}

#[cfg(unix)]
#[test]
fn client_view_retries_a_foreign_reply_before_publishing_clients() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$(wc -l < "$dir/zellij.log")" -eq 1 ]; then
  printf '[{"id":7}]\n'
else
  printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n3 terminal_12 work\n'
fi
"#,
    );
    let view = ZellijBackend::with_program_for_test(&shim)
        .client_view(ClientFocusOptions {
            session_name: Some("room".to_owned()),
            ..Default::default()
        })
        .expect("a foreign reply must be retried until a genuine listing answers");

    assert_eq!(view.presence.human_clients, 1);
    assert_eq!(
        view.clients[0].client_id,
        crate::ids::MuxClientId::Zellij(3)
    );
    assert_eq!(
        view.viewed_panes,
        vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_12")]
    );
    assert_eq!(command_count(&shim_log(&temp), "action list-clients"), 2);
}

#[cfg(unix)]
#[test]
fn client_view_errors_after_exhausting_foreign_replies() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
printf 'terminal_12\n'
"#,
    );
    let err = ZellijBackend::with_program_for_test(&shim)
        .client_view(ClientFocusOptions {
            session_name: Some("room".to_owned()),
            ..Default::default()
        })
        .expect_err("foreign replies are never a detached client view");

    assert!(matches!(err, MuxErr::Output { .. }), "{err}");
    assert!(err.to_string().contains("list-clients"), "{err}");
    assert_eq!(
        command_count(&shim_log(&temp), "action list-clients"),
        TRANSIENT_EMPTY_ATTEMPTS as usize
    );
}

#[cfg(unix)]
#[test]
fn client_view_classifies_a_stdout_session_not_found_without_retry() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
printf "Session 'missing-room' not found. The following sessions are active:\n"
"#,
    );
    let err = ZellijBackend::with_program_for_test(&shim)
        .client_view(ClientFocusOptions {
            session_name: Some("missing-room".to_owned()),
            ..Default::default()
        })
        .expect_err("the missing-session banner is an error, not a client view");

    assert!(
        matches!(err, MuxErr::SessionNotFound { ref session } if session == "missing-room"),
        "{err}"
    );
    assert_eq!(command_count(&shim_log(&temp), "action list-clients"), 1);
}

#[cfg(unix)]
#[test]
fn go_to_lead_tab_retries_foreign_client_replies_without_moving_focus() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
printf '1 terminal_12 work\n'
"#,
    );
    ZellijBackend::with_program_for_test(&shim)
        .go_to_lead_tab("room")
        .expect("an unanswerable client read skips the focus courtesy");

    let log = shim_log(&temp);
    assert!(
        !log.contains("go-to-tab"),
        "a foreign client row must not move focus: {log}"
    );
    assert_eq!(
        command_count(&log, "action list-clients"),
        TRANSIENT_EMPTY_ATTEMPTS as usize
    );
}

#[cfg(unix)]
#[test]
fn a_failed_session_listing_does_not_accept_an_agent_close() {
    let (_temp, shim) = zellij_shim("#!/bin/sh\nprintf 'rimz-test [Created 1s ago]\\n'\n");
    assert!(ZellijBackend::with_program_for_test(&shim).session_accepts_agent_close("rimz-test"));

    let (_temp, shim) = zellij_shim("#!/bin/sh\necho 'socket refused' >&2\nexit 1\n");
    assert!(!ZellijBackend::with_program_for_test(&shim).session_accepts_agent_close("rimz-test"));
}

#[cfg(unix)]
#[test]
fn pane_listing_rerun_stays_inside_the_caller_budget() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$(wc -l < "$dir/zellij.log")" -eq 1 ]; then sleep 1; exit 0; fi
exec sleep 30
"#,
    );
    let started = std::time::Instant::now();

    let err = ZellijBackend::with_program_for_test(&shim)
        .raw_listed_panes("rimz-test", Duration::from_secs(2))
        .expect_err("the rerun hangs");

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the rerun restarted the budget: {:?}",
        started.elapsed()
    );
    assert!(
        matches!(
            err,
            crate::mux::MuxErr::Timeout { timeout, .. } if timeout == Duration::from_secs(2)
        ),
        "{err}"
    );
    assert_eq!(command_count(&shim_log(&temp), LIST_PANES), 2);
}

#[cfg(unix)]
#[test]
fn rename_tab_resolves_the_anchor_to_a_stable_id() {
    use crate::mux::tab_name::TabNameIntent;

    for intent in [
        TabNameIntent::Claim {
            pane_name: "-opus-4.5 (@brave-fox) › explorer subagent (@gold-tower)".into(),
        },
        TabNameIntent::Status {
            observed: "#feat".to_owned(),
        },
        TabNameIntent::Rest {
            observed: "#feat".to_owned(),
        },
        TabNameIntent::Rebuild {
            observed: "#feat".to_owned(),
            base: "#feat".to_owned(),
        },
        TabNameIntent::Release {
            observed: "#feat".to_owned(),
        },
    ] {
        let room = TestRoom::new();
        room.publish_workspace();
        let claim = matches!(intent, TabNameIntent::Claim { .. });
        let release = matches!(intent, TabNameIntent::Release { .. });
        let writes_ownership = !matches!(
            intent,
            TabNameIntent::Status { .. } | TabNameIntent::Rest { .. }
        );
        let (temp, shim) = support::pane_roster_shim(
            r##"[{"id":7,"is_plugin":false,"tab_id":42,"tab_position":3,"tab_name":"#feat","is_focused":false},{"id":8,"is_plugin":false,"tab_id":43,"tab_position":1,"is_focused":true}]"##,
        );
        let backend = room.backend(&shim);
        let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
        let original = crate::mux::tab_name::TabOwnerRecord {
            base: "#feat".to_owned(),
            founders: vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_99")],
        };
        let path = room.runtime.lane_path("tab-owners.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 1, "session_name": "rimz-test",
                "tabs": {"42": original, "43": {"base": "peer", "founders": []}, "99": original},
            }))
            .unwrap(),
        )
        .unwrap();

        backend
            .rename_tab("rimz-test", &pane, "#feat ✓", intent)
            .expect("rename by stable tab id");

        let file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        if release {
            assert!(
                file["tabs"]["42"].is_null(),
                "Release clears the anchor's ownership"
            );
        } else {
            let owner: crate::mux::tab_name::TabOwnerRecord =
                serde_json::from_value(file["tabs"]["42"].clone()).unwrap();
            assert_eq!(owner.base, "#feat", "recorded base excludes the glyph");
            assert_eq!(
                owner.founders,
                if claim {
                    vec![pane.clone()]
                } else {
                    original.founders
                }
            );
        }
        assert_eq!(
            file["tabs"]["43"]["base"], "peer",
            "live peer ownership survives"
        );
        assert_eq!(
            file["tabs"]["99"].is_null(),
            writes_ownership,
            "only owner writes prune dead tabs"
        );

        let log = shim_log(&temp);
        assert!(
            log.contains("--session rimz-test action rename-tab-by-id 42 #feat ✓"),
            "{log}"
        );
        assert_eq!(
            command_count(&log, "action rename-pane"),
            usize::from(claim)
        );
        if claim {
            assert!(
                log.contains(concat!(
                    "--session rimz-test action rename-pane --pane-id terminal_7 -- ",
                    "-opus-4.5 (@brave-fox) › explorer subagent (@gold-tower)"
                )),
                "{log}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn projected_rename_skips_a_tab_renamed_since_its_observation() {
    use crate::mux::tab_name::TabNameIntent;

    for intent in [
        TabNameIntent::Status {
            observed: "shell ?".to_owned(),
        },
        TabNameIntent::Rest {
            observed: "shell ?".to_owned(),
        },
        TabNameIntent::Rebuild {
            observed: "shell ?".to_owned(),
            base: "shell".to_owned(),
        },
        TabNameIntent::Release {
            observed: "shell ?".to_owned(),
        },
    ] {
        let room = TestRoom::new();
        room.publish_workspace();
        let (temp, shim) = support::pane_roster_shim(
            r#"[{"id":7,"is_plugin":false,"tab_id":42,"tab_position":3,"tab_name":"opus","is_focused":true}]"#,
        );
        let backend = room.backend(&shim);
        let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
        let path = room.runtime.lane_path("tab-owners.json");
        let record = serde_json::to_vec(&serde_json::json!({
            "version": 1, "session_name": "rimz-test",
            "tabs": {"42": {"base": "opus", "founders": [pane]}},
        }))
        .unwrap();
        std::fs::write(&path, &record).unwrap();

        backend
            .rename_tab("rimz-test", &pane, "shell", intent)
            .expect("a stale projection is a silent miss");

        let log = shim_log(&temp);
        assert_eq!(command_count(&log, "action rename-tab-by-id"), 0, "{log}");
        assert_eq!(
            std::fs::read(path).unwrap(),
            record,
            "stale projections leave ownership untouched"
        );
    }
}

#[cfg(unix)]
#[test]
fn rebuild_changes_only_the_owned_base() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (_temp, shim) = support::pane_roster_shim(
        r#"[{"id":7,"tab_id":42,"tab_position":3,"tab_name":"debugger"}]"#,
    );
    let backend = room.backend(&shim);
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let path = room.runtime.lane_path("tab-owners.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "session_name": "rimz-test",
            "tabs": {"42": {"base": "debugger", "founders": ["zellij:terminal_1"]}},
        }))
        .unwrap(),
    )
    .unwrap();
    backend
        .rename_tab(
            "rimz-test",
            &pane,
            "brainstormer ✓",
            crate::mux::tab_name::TabNameIntent::Rebuild {
                observed: "debugger".to_owned(),
                base: "brainstormer".to_owned(),
            },
        )
        .unwrap();
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["tabs"]["42"]["base"], "brainstormer");
    assert_eq!(
        file["tabs"]["42"]["founders"],
        serde_json::json!(["zellij:terminal_1"])
    );
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "session_name": "rimz-test", "tabs": {},
        }))
        .unwrap(),
    )
    .unwrap();
    backend
        .rename_tab(
            "rimz-test",
            &pane,
            "brainstormer ✓",
            crate::mux::tab_name::TabNameIntent::Rebuild {
                observed: "debugger".to_owned(),
                base: "brainstormer".to_owned(),
            },
        )
        .unwrap();
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(
        file["tabs"].as_object().unwrap().is_empty(),
        "Rebuild does not claim an unowned tab"
    );
}

#[cfg(unix)]
#[test]
fn ownership_rename_holds_the_lock_while_listing_and_renaming() {
    let room = TestRoom::new();
    room.publish_workspace();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
case " $* " in
  *" action list-panes "*)
    touch "$dir/listing"
    while [ ! -f "$dir/listing-continue" ]; do sleep 0.01; done
    printf '%s\n' '[{"id":7,"tab_id":42,"tab_name":"debugger"}]' ;;
  *" action rename-tab-by-id "*)
    touch "$dir/renaming"
    while [ ! -f "$dir/renaming-continue" ]; do sleep 0.01; done ;;
esac
"#,
    );
    let backend = room.backend(&shim);
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let lock_path = room.runtime.lock_path("tab-owners.lock");
    let mut held = Vec::new();
    std::thread::scope(|scope| {
        let rename = scope.spawn(|| {
            backend.rename_tab(
                "rimz-test",
                &pane,
                "brainstormer",
                crate::mux::tab_name::TabNameIntent::Rebuild {
                    observed: "debugger".to_owned(),
                    base: "brainstormer".to_owned(),
                },
            )
        });
        for stage in ["listing", "renaming"] {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !temp.path().join(stage).exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "rename did not reach {stage}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            held.push(
                crate::disk::lock::WorkspaceLock::try_acquire(&lock_path)
                    .unwrap()
                    .is_none(),
            );
            std::fs::write(temp.path().join(format!("{stage}-continue")), b"").unwrap();
        }
        rename.join().unwrap().unwrap();
    });
    assert_eq!(
        held,
        [true, true],
        "both decisions must exclude another owner writer"
    );
}

#[cfg(unix)]
#[test]
fn record_new_tab_releases_tab_owner_lock_during_list_panes_and_keeps_concurrent_tabs() {
    struct ReleaseContinue(std::path::PathBuf);
    impl Drop for ReleaseContinue {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, b"");
        }
    }

    let room = TestRoom::new();
    room.publish_workspace();
    tab_owner::update(&room.runtime, "rimz-test", |tabs| {
        tabs.insert(
            99,
            crate::mux::tab_name::TabOwnerRecord {
                base: "stale".to_owned(),
                founders: vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_99")],
            },
        );
        Ok(true)
    })
    .unwrap();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
case " $* " in
  *" action new-tab "*)
    touch "$dir/opened"
    printf '45\n' ;;
  *" action list-tabs "*)
    printf '[{"tab_id":42,"name":"main","selectable_tiled_panes_count":1}'
    if [ -f "$dir/opened" ]; then
      printf ',{"tab_id":45,"name":"new","selectable_tiled_panes_count":1}'
    fi
    printf ']\n' ;;
  *" action list-panes "*)
    if [ -f "$dir/opened" ]; then
      touch "$dir/listing"
      while [ ! -f "$dir/listing-continue" ]; do sleep 0.01; done
    fi
    printf '[{"id":7,"tab_id":42,"tab_name":"main"},{"id":8,"tab_id":45,"tab_name":"new"}]\n' ;;
esac
exit 0
"#,
    );
    let backend = room.backend(&shim);
    let lock_path = room.runtime.lock_path("tab-owners.lock");
    let peer_owner = crate::mux::tab_name::TabOwnerRecord {
        base: "peer".to_owned(),
        founders: vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_88")],
    };
    let mut lock_free_during_listing = false;
    std::thread::scope(|scope| {
        let open = scope.spawn(|| {
            backend.open_tab(&TabOptions {
                env: Default::default(),
                title: "new".to_owned(),
                panes: LayoutPanes {
                    columns: vec![LayoutColumn {
                        panes: vec![PaneCmd {
                            argv: vec!["sleep".to_owned(), "600".to_owned()],
                            name: None,
                        }],
                        stacked: false,
                    }],
                    focused_pane: 0,
                },
                focus: false,
                after: None,
                sidebar: room.sidebar_options(120),
            })
        });
        let release = ReleaseContinue(temp.path().join("listing-continue"));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !temp.path().join("listing").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "open_tab did not reach record_new_tab list-panes"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let guard = crate::disk::lock::WorkspaceLock::try_acquire(&lock_path).unwrap();
        lock_free_during_listing = guard.is_some();
        drop(guard);
        if lock_free_during_listing {
            tab_owner::update(&room.runtime, "rimz-test", |tabs| {
                tabs.insert(88, peer_owner.clone());
                Ok(true)
            })
            .unwrap();
        }
        drop(release);
        open.join().unwrap().unwrap();
    });
    assert!(
        lock_free_during_listing,
        "record_new_tab must not hold tab-owners.lock across list-panes"
    );
    let owners = tab_owner::read(&room.runtime, "rimz-test");
    assert!(
        !owners.contains_key(&99),
        "pre-existing dead tab 99 should be pruned: {owners:?}"
    );
    assert_eq!(
        owners.get(&88),
        Some(&peer_owner),
        "concurrently created tab 88 must survive: {owners:?}"
    );
    assert_eq!(
        owners.get(&45),
        Some(&crate::mux::tab_name::TabOwnerRecord {
            base: "new".to_owned(),
            founders: vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_8")],
        }),
        "new tab 45 must record its founders: {owners:?}"
    );
}

#[cfg(unix)]
#[test]
fn list_panes_joins_ownership_by_stable_id_on_cached_and_native_paths() {
    let room = TestRoom::new();
    room.publish_workspace();
    let panes = r#"[{"id":7,"tab_id":42,"tab_position":3,"stable_tab_id":42,"tab_name":"debugger"},{"id":8,"tab_id":43,"tab_position":4,"tab_name":"legacy"}]"#;
    let (_temp, shim) = support::pane_roster_shim(panes);
    let backend = room.backend(&shim);
    let cached = panes
        .replace("\"tab_id\":42,", "")
        .replace("\"tab_id\":43,", "");
    room.write_cache(
        unix_now_ms(),
        None,
        None,
        serde_json::from_str(&cached).unwrap(),
    );
    let owner = crate::mux::tab_name::TabOwnerRecord {
        base: "debugger".to_owned(),
        founders: vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_7")],
    };
    std::fs::write(
        room.runtime.lane_path("tab-owners.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "session_name": "rimz-test", "tabs": {"42": owner, "43": owner},
        }))
        .unwrap(),
    )
    .unwrap();
    for consistency in [
        PaneReadConsistency::Cached,
        PaneReadConsistency::PreferAuthoritative,
        PaneReadConsistency::RequireAuthoritative,
    ] {
        let listing = backend
            .list_panes(PaneListOptions {
                session_name: Some("rimz-test".to_owned()),
                runtime_paths: Some(room.runtime.clone()),
                workspace_id: Some(room.workspace_id.clone()),
                consistency,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            listing.authoritative,
            consistency != PaneReadConsistency::Cached
        );
        let views = listing
            .views
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            views.get("tab_3").and_then(|view| view.owner.as_ref()),
            Some(&owner)
        );
        assert_eq!(
            views.get("tab_4").and_then(|view| view.owner.as_ref()),
            (consistency != PaneReadConsistency::Cached).then_some(&owner)
        );
    }
}

#[cfg(unix)]
fn terminal_pane(
    id: u64,
    tab_position: u64,
    pane_columns: u64,
    pane_x: u64,
    title: &str,
) -> PaneTopologyPane {
    PaneTopologyPane {
        id,
        is_plugin: false,
        is_fullscreen: false,
        is_held: false,
        exited: false,
        is_suppressed: false,
        is_floating: false,
        tab_position,
        tab_viewed: true,
        stable_tab_id: Some(tab_position),
        tab_name: Some("work".to_owned()),
        pane_columns: Some(pane_columns),
        pane_x: Some(pane_x),
        title: Some(title.to_owned()),
        pane_command: None,
        pane_cwd: None,
        pane_pid: None,
        terminal_command: None,
    }
}

#[cfg(unix)]
#[test]
fn fullscreen_tabs_hold_sidebar_geometry_reconcile() {
    let sidebar = terminal_pane(1, 0, 200, 0, crate::pane::SIDEBAR_CHROME_TITLE);
    let mut work = terminal_pane(2, 0, 120, 80, "zsh");
    let panes = [sidebar.clone(), work.clone()];
    assert_eq!(off_spec_sidebars(&panes, &[], None, 50), vec![(0, 1)]);

    work.is_fullscreen = true;
    assert!(off_spec_sidebars(&[sidebar, work], &[], None, 50).is_empty());
}

#[cfg(unix)]
#[test]
fn reconcile_mapping_classifies_native_sidebar_daemon_and_work_panes() {
    let mut sidebar = terminal_pane(1, 4, 20, 0, crate::pane::SIDEBAR_CHROME_TITLE);
    sidebar.stable_tab_id = Some(40);
    sidebar.is_held = true;
    let mut named_daemon = terminal_pane(2, 5, 80, 20, "host");
    named_daemon.tab_name = Some(crate::pane::DAEMONS_VIEW_NAME.to_owned());
    let mut command_daemon = terminal_pane(3, 6, 80, 20, "host");
    command_daemon.terminal_command = Some("rimz codex app-server serve".to_owned());
    let mut work = terminal_pane(4, 7, 80, 20, "work");
    work.exited = true;
    let mut plugin = terminal_pane(5, 8, 80, 20, "plugin");
    plugin.is_plugin = true;

    let mapped = [
        reconcile_pane(&sidebar).expect("held sidebar remains structural"),
        reconcile_pane(&named_daemon).expect("named daemon remains structural"),
        reconcile_pane(&command_daemon).expect("command daemon remains structural"),
        reconcile_pane(&work).expect("exited work pane remains structural"),
    ];
    assert!(mapped[0].is_sidebar);
    assert_eq!(mapped[0].view, "40", "repair keys must survive tab removal");
    assert!(!mapped[1].is_sidebar);
    assert!(!mapped[2].is_sidebar);
    assert!(!mapped[3].is_sidebar);
    assert!(reconcile_pane(&plugin).is_none());
}

fn option_map(args: &[String]) -> std::collections::BTreeMap<&str, &str> {
    assert!(
        args.len().is_multiple_of(2),
        "option argv must be pairs: {args:?}"
    );
    args.chunks_exact(2)
        .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        .collect()
}

fn expected_option_map(spec: &str) -> std::collections::BTreeMap<&str, &str> {
    spec.split_whitespace()
        .map(|entry| entry.split_once('=').expect("flag=value"))
        .collect()
}

#[cfg(unix)]
#[test]
fn split_pane_routes_directional_and_anchored_requests() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log"
case " $* " in
  *" action list-panes --all --json "*)
    printf '[{"id":7,"is_plugin":false,"tab_id":42,"tab_position":3}]\n' ;;
esac
exit 0
"#,
    );
    let backend =
        ZellijBackend::with_program_for_test(&shim).with_ambient_session_for_test("caller");
    for direction in [SplitDirection::Right, SplitDirection::Down] {
        let created = backend
            .split_pane(SplitPaneOptions {
                placement: SplitPlacement::Directional(direction),
                focus: true,
                title: Some("rimz managed pane".into()),
                ..Default::default()
            })
            .expect("directional split");
        assert_eq!(created, None, "no printed id is still a successful split");
    }
    backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            placement: SplitPlacement::Directional(SplitDirection::Right),
            focus: true,
            ..Default::default()
        })
        .expect("explicit session-pane split");
    backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            placement: SplitPlacement::Directional(SplitDirection::Right),
            focus: false,
            ..Default::default()
        })
        .expect("background directional split");
    backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            placement: SplitPlacement::Stacked,
            focus: false,
            ..Default::default()
        })
        .expect("anchored stack");

    let log = shim_log(&temp);
    let shell = crate::proc::shell_pane_name();
    for command in [
        "--session caller action new-pane --direction right --name rimz managed pane",
        "--session caller action new-pane --direction down --name rimz managed pane",
    ] {
        assert!(log.contains(command), "{log}");
    }
    assert_eq!(
        command_count(
            &log,
            &format!(
                "--session rimz-test action new-pane --direction right --no-focus --name {shell} | pane=7"
            )
        ),
        2,
        "focus-taking and background splits both name the exact anchor:\n{log}"
    );
    let anchored = log.lines().last().expect("anchored command");
    assert!(
        anchored.contains(&format!(
            "action new-pane --stacked --no-focus --name {shell} | pane=7"
        )),
        "{log}"
    );
    assert!(
        !log.contains("--tab-id") && !log.contains("focus-pane-id"),
        "{log}"
    );
    assert_eq!(log.lines().count(), 5, "expected split calls:\n{log}");

    for target in [
        SplitTarget::Ambient,
        SplitTarget::SessionPane {
            session_name: "rimz-test".into(),
            pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
        },
    ] {
        for focus in [false, true] {
            for direction in [SplitDirection::Right, SplitDirection::Down] {
                let start = shim_log(&temp).lines().count();
                for placement in [
                    SplitPlacement::Directional(direction),
                    SplitPlacement::Rejoin(direction),
                ] {
                    backend
                        .split_pane(SplitPaneOptions {
                            target: target.clone(),
                            placement,
                            focus,
                            ..Default::default()
                        })
                        .expect("directional or rejoin split");
                }
                let log = shim_log(&temp);
                let commands = log.lines().skip(start).collect::<Vec<_>>();
                assert_eq!(commands.len(), 2, "{log}");
                assert_eq!(
                    commands[0], commands[1],
                    "{target:?}, {focus}, {direction:?}"
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn split_pane_focuses_the_printed_pane_after_an_exact_anchor_spawn() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log"
case " $* " in
  *" action new-pane "*) printf 'terminal_9\n' ;;
  *" action focus-pane-id "*) exit 1 ;;
esac
exit 0
"#,
    );
    let backend = ZellijBackend::with_program_for_test(&shim);
    for focus in [true, false] {
        let created = backend
            .split_pane(SplitPaneOptions {
                target: SplitTarget::SessionPane {
                    session_name: "rimz-test".to_owned(),
                    pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
                },
                placement: SplitPlacement::Directional(SplitDirection::Down),
                focus,
                ..Default::default()
            })
            .expect("a spawned pane outlives its failed focus jump");
        assert_eq!(
            created,
            Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_9"))
        );
    }

    let log = shim_log(&temp);
    let lines = log.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(
        lines[0].contains("action new-pane --direction down --no-focus")
            && lines[0].ends_with("pane=7"),
        "{log}"
    );
    assert!(
        lines[1].starts_with("--session rimz-test action focus-pane-id terminal_9 "),
        "{log}"
    );
    assert_eq!(lines[2], lines[0], "{log}");
}

#[cfg(unix)]
fn split_clearance_shim(files: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-panes "*) printf '[{"id":7,"is_plugin":false,"tab_id":42,"tab_position":3},{"id":8,"is_plugin":false,"tab_id":43,"tab_position":4},{"id":9,"is_plugin":false,"is_floating":true,"tab_id":42,"tab_position":3},{"id":7,"is_plugin":true,"is_floating":true,"tab_id":42,"tab_position":3}]\n' ;;
  *" action hide-floating-panes "*) cat "$dir/stderr" >&2; exit "$(cat "$dir/exit")" ;;
  *" action list-tabs "*) printf '[{"tab_id":42,"name":"main","are_floating_panes_visible":%s},{"tab_id":43,"name":"other","are_floating_panes_visible":true}]\n' "$(cat "$dir/visible")" ;;
  *" action focus-pane-id "*) cat "$dir/stderr" >&2; exit "$(cat "$dir/exit")" ;;
esac
exit 0
"#,
    );
    for (name, contents) in files {
        std::fs::write(temp.path().join(name), contents).unwrap();
    }
    (temp, shim)
}

#[cfg(unix)]
#[test]
fn clear_way_for_split_hides_the_panes_tab_floats_and_confirms_them_hidden() {
    let opener = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    for (case, exit, stderr, visible, cleared) in [
        ("hid", "0", "", "false", true),
        ("already hidden", "2", "", "false", true),
        ("still visible", "0", "", "true", false),
        ("tab gone", "2", "Tab not found\n", "false", false),
    ] {
        let (temp, shim) =
            split_clearance_shim(&[("exit", exit), ("stderr", stderr), ("visible", visible)]);
        let result =
            ZellijBackend::with_program_for_test(&shim).clear_way_for_split("rimz-test", &opener);
        assert_eq!(result.is_ok(), cleared, "{case}: {result:?}");
        let log = shim_log(&temp);
        assert_eq!(
            command_count(
                &log,
                "--session rimz-test action hide-floating-panes --tab-id 42"
            ),
            1,
            "{case}: {log}"
        );
        assert_eq!(
            command_count(&log, "action list-tabs"),
            usize::from(exit == "0" || stderr.is_empty()),
            "{case}: {log}"
        );
    }
}

#[cfg(unix)]
#[test]
fn clear_way_for_split_refuses_an_absent_or_floating_pane_before_hiding_anything() {
    for (pane, refusal) in [
        ("terminal_99", "target pane `zellij:terminal_99` is absent"),
        ("terminal_9", "target pane `zellij:terminal_9` is floating"),
    ] {
        let (temp, shim) =
            split_clearance_shim(&[("exit", "0"), ("stderr", ""), ("visible", "false")]);
        let err = ZellijBackend::with_program_for_test(&shim)
            .clear_way_for_split(
                "rimz-test",
                &PaneId::from_parts(crate::MuxName::Zellij, pane),
            )
            .unwrap_err();
        assert_eq!(err.reason(), Some(refusal), "{err}");
        assert_eq!(
            command_count(&shim_log(&temp), "hide-floating-panes"),
            0,
            "{pane} hides nothing"
        );
    }
}

#[cfg(unix)]
#[test]
fn revealing_or_focusing_an_already_focused_pane_succeeds() {
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    for (case, exit, stderr, revealed) in [
        ("focused", "0", "", true),
        (
            "already focused",
            "2",
            "Pane Terminal(7) is already focused\n",
            true,
        ),
        ("pane gone", "2", "Pane not found\n", false),
        ("failed", "1", "boom\n", false),
    ] {
        let (temp, shim) = split_clearance_shim(&[("exit", exit), ("stderr", stderr)]);
        let backend = ZellijBackend::with_program_for_test(&shim);
        for result in [
            backend.reveal_pane("rimz-test", &pane),
            backend.focus_pane(&pane, Some("rimz-test")),
        ] {
            assert_eq!(result.is_ok(), revealed, "{case}: {result:?}");
        }
        assert_eq!(
            shim_log(&temp).lines().collect::<Vec<_>>(),
            ["--session rimz-test action focus-pane-id terminal_7"; 2],
            "{case}"
        );
    }
}

#[cfg(unix)]
#[test]
fn split_pane_focus_taking_directional_split_keeps_the_tab_anchor_below_zellij_045() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log"
case " $* " in
  *" action list-panes "*) printf '[{"id":7,"is_plugin":false,"tab_id":42,"tab_position":3}]\n' ;;
  *" action new-pane "*) printf 'terminal_9\n' ;;
esac
exit 0
"#,
    );
    let created = ZellijBackend::with_program_for_test(&shim)
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            placement: SplitPlacement::Directional(SplitDirection::Down),
            focus: true,
            ..Default::default()
        })
        .expect("legacy focus-taking split");
    assert_eq!(
        created,
        Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_9"))
    );

    let log = shim_log(&temp);
    assert!(
        log.contains("action new-pane --direction down --tab-id 42 "),
        "{log}"
    );
    assert!(
        !log.contains("--no-focus") && !log.contains("focus-pane-id"),
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn split_pane_defaults_to_command_title_and_prefixes_environment() {
    let (temp, shim) = support::logging_shim();
    ZellijBackend::with_program_for_test(&shim)
        .with_ambient_session_for_test("caller")
        .split_pane(SplitPaneOptions {
            focus: true,
            command: Some(vec!["/usr/bin/sleep".to_owned(), "600".to_owned()]),
            env: [("RIMZ_TEST_VALUE".to_owned(), "present".to_owned())].into(),
            ..Default::default()
        })
        .expect("command split");
    assert_eq!(
        shim_log(&temp).trim(),
        "--session caller action new-pane --direction right --name sleep -- env RIMZ_TEST_VALUE=present /usr/bin/sleep 600"
    );
}

#[cfg(unix)]
#[test]
fn companion_append_stacks_on_bottom_member_not_sidebar_or_tallest() {
    let panes = serde_json::json!([
        {"id": 8, "tab_id": 42, "pane_x": 30, "pane_y": 29, "pane_columns": 120, "pane_rows": 1},
        {"id": 1, "tab_id": 42, "pane_x": 0, "pane_y": 0, "pane_columns": 30,
            "pane_rows": 30, "title": "rimz-sidebar"},
        {"id": 7, "tab_id": 42, "pane_x": 30, "pane_y": 0, "pane_columns": 120, "pane_rows": 29}
    ]);
    let log = assert_companion_stack_append(panes, 1, crate::mux::CompanionPaneAppend::Opened);
    let spawn = log.lines().find(|line| line.contains("new-pane")).unwrap();
    assert!(spawn.contains("--stacked --no-focus"), "{log}");
    assert!(
        spawn.contains("--name child --cwd /tmp -- env KEY=value sleep 600"),
        "{log}"
    );
    assert!(spawn.ends_with("pane=8"), "{log}");
}

#[cfg(unix)]
#[test]
fn companion_append_resolves_view_from_floating_anchor() {
    assert_companion_stack_append(
        serde_json::json!([
            {"id": 7, "tab_id": 42, "pane_x": 30, "pane_y": 0,
                "pane_columns": 120, "pane_rows": 30},
            {"id": 8, "tab_id": 42, "is_floating": true}
        ]),
        8,
        crate::mux::CompanionPaneAppend::Opened,
    );
}

#[cfg(unix)]
#[test]
fn companion_append_room_floor_uses_content_rows_with_outer_fallback() {
    for (outer, content, expected) in [
        (13, None, true),
        (12, None, false),
        (13, Some(11), true),
        (13, Some(10), false),
    ] {
        let mut pane = serde_json::json!({
            "id": 7, "tab_id": 42, "pane_x": 30, "pane_y": 0,
            "pane_columns": 120, "pane_rows": outer
        });
        if let Some(content) = content {
            pane["pane_content_rows"] = serde_json::json!(content);
        }
        assert_companion_stack_append(
            serde_json::json!([pane]),
            7,
            if expected {
                crate::mux::CompanionPaneAppend::Opened
            } else {
                crate::mux::CompanionPaneAppend::Full
            },
        );
    }
}

#[cfg(unix)]
#[test]
fn companion_append_rejects_two_columns_and_two_expanded_members() {
    for (x, y, rows) in [(90, 0, 30), (30, 30, 30)] {
        assert_companion_stack_append(
            serde_json::json!([
                {"id": 7, "tab_id": 42, "pane_x": 30, "pane_y": 0,
                    "pane_columns": 60, "pane_rows": 30},
                {"id": 8, "tab_id": 42, "pane_x": x, "pane_y": y,
                    "pane_columns": 60, "pane_rows": rows}
            ]),
            7,
            crate::mux::CompanionPaneAppend::Full,
        );
    }
}

#[cfg(unix)]
#[test]
fn companion_append_ignores_floating_panes_but_refuses_fullscreen_and_suppressed() {
    let pane = serde_json::json!({
        "id": 7, "tab_id": 42, "pane_x": 30, "pane_y": 0,
        "pane_columns": 120, "pane_rows": 30
    });
    assert_companion_stack_append(
        serde_json::json!([pane.clone(), {"id": 8, "tab_id": 42, "is_floating": true}]),
        7,
        crate::mux::CompanionPaneAppend::Opened,
    );
    for flag in ["is_fullscreen", "is_suppressed"] {
        let mut blocked = pane.clone();
        blocked[flag] = serde_json::json!(true);
        assert_companion_stack_append(
            serde_json::json!([blocked]),
            7,
            crate::mux::CompanionPaneAppend::Full,
        );
    }
}

#[cfg(unix)]
fn assert_companion_stack_append(
    panes: serde_json::Value,
    anchor: u64,
    expected: crate::mux::CompanionPaneAppend,
) -> String {
    let (temp, shim) = zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log"
case " $* " in
  *" list-panes "*) printf '%s\n' '{panes}' ;;
  *" new-pane "*) printf 'terminal_99\n' ;;
esac
"#
    ));
    let result = ZellijBackend::with_program_for_test(&shim)
        .append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, format!("terminal_{anchor}")),
            },
            title: Some("child".into()),
            cwd: Some("/tmp".to_owned()),
            command: Some(vec!["sleep".to_owned(), "600".to_owned()]),
            env: [("KEY".to_owned(), "value".to_owned())].into(),
            focus: true,
            ..Default::default()
        })
        .expect("append decision");
    assert_eq!(result, expected, "{panes}");
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action list-panes --all --json"),
        1,
        "{log}"
    );
    assert_eq!(
        command_count(&log, "action new-pane"),
        usize::from(expected == crate::mux::CompanionPaneAppend::Opened),
        "{log}"
    );
    assert!(!log.contains("action resize"), "{log}");
    log
}

#[cfg(unix)]
#[test]
fn companion_append_counts_held_terminals_before_spawning() {
    let panes = (0..9)
        .map(|id| {
            serde_json::json!({
                "id": id, "tab_id": 42, "is_held": true, "exited": true,
                "pane_x": 30, "pane_y": if id == 0 { 0 } else { 20 + id },
                "pane_columns": 120, "pane_rows": if id == 0 { 21 } else { 1 },
            })
        })
        .collect::<Vec<_>>();
    let (temp, shim) = zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
printf '%s\n' '{}'
"#,
        serde_json::to_string(&panes).unwrap()
    ));
    let result = ZellijBackend::with_program_for_test(&shim)
        .append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_0"),
            },
            ..Default::default()
        })
        .expect("held stack");
    assert_eq!(result, crate::mux::CompanionPaneAppend::Opened);
    assert_eq!(command_count(&shim_log(&temp), "action new-pane"), 1);
}

#[cfg(unix)]
#[test]
fn companion_append_returns_full_below_zellij_045() {
    let (temp, shim) = support::logging_shim();
    let result = ZellijBackend::with_program_for_test(&shim)
        .append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            ..Default::default()
        })
        .expect("unsupported companion append");
    assert_eq!(result, crate::mux::CompanionPaneAppend::Full);
    let log = shim_log(&temp);
    assert_eq!(log.trim(), "--version");
    assert!(!log.contains("new-pane"), "{log}");
}

#[cfg(unix)]
#[test]
fn companion_append_recovers_from_transient_geometry_reply() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
case " $* " in
  *" new-pane "*) touch "$dir/opened" ;;
  *" action list-panes --all --json "*)
    n=$(($(cat "$dir/runs" 2>/dev/null || echo 0) + 1))
    echo "$n" > "$dir/runs"
    if [ "$n" -eq 1 ]; then exit 0; fi
    if [ -f "$dir/opened" ]; then
      printf '[{"id":7,"tab_id":42,"pane_x":30,"pane_y":0,"pane_columns":80,"pane_rows":80},{"id":8,"tab_id":42,"pane_x":110,"pane_y":0,"pane_columns":40,"pane_rows":80}]\n'
    else
      printf '[{"id":7,"tab_id":42,"pane_x":30,"pane_y":0,"pane_columns":120,"pane_rows":80}]\n'
    fi ;;
esac
exit 0
"#,
    );
    let result =
        ZellijBackend::with_program_for_test(&shim).append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            command: Some(vec!["sleep".to_owned(), "600".to_owned()]),
            ..Default::default()
        });
    assert!(
        matches!(result, Ok(crate::mux::CompanionPaneAppend::Opened)),
        "{result:?}"
    );
    let log = shim_log(&temp);
    assert_eq!(command_count(&log, "action new-pane"), 1, "{log}");
    assert_eq!(
        command_count(&log, "action list-panes --all --json"),
        2,
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn companion_append_spawns_nothing_when_geometry_stays_unreadable() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; fi
exit 0
"#,
    );
    let result =
        ZellijBackend::with_program_for_test(&shim).append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            ..Default::default()
        });
    assert!(
        matches!(
            &result,
            Err(crate::mux::CompanionAppendErr::BeforeSpawn(MuxErr::Output { reason, .. }))
                if reason.contains("returned no array on every attempt")
        ),
        "{result:?}"
    );
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action list-panes --all --json"),
        TRANSIENT_EMPTY_ATTEMPTS as usize,
        "{log}"
    );
    assert_eq!(command_count(&log, "action new-pane"), 0, "{log}");
}

#[cfg(unix)]
#[test]
fn companion_append_does_not_retry_after_geometry_failure() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log"
case " $* " in
  *" new-pane "*) touch "$dir/opened" ;;
  *" list-panes "*)
    if [ -f "$dir/opened" ]; then printf 'invalid json'; else
      printf '[{"id":7,"tab_id":42,"pane_x":30,"pane_y":0,"pane_columns":120,"pane_rows":80}]\n'
    fi ;;
esac
"#,
    );
    let result = ZellijBackend::with_program_for_test(&shim)
        .append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            command: Some(vec!["sleep".to_owned(), "600".to_owned()]),
            ..Default::default()
        })
        .expect("opened without a post-spawn geometry read");
    assert_eq!(result, crate::mux::CompanionPaneAppend::Opened);
    let log = shim_log(&temp);
    let spawns = log
        .lines()
        .filter(|line| line.contains("new-pane"))
        .collect::<Vec<_>>();
    assert_eq!(spawns.len(), 1);
    assert!(spawns[0].contains("--stacked --no-focus"), "{log}");
    assert!(spawns[0].ends_with("pane=7"), "{log}");
    assert!(!spawns[0].contains("--tab-id"), "{log}");
    assert_eq!(
        command_count(&log, "action list-panes --all --json"),
        1,
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn companion_append_new_pane_failure_is_spawn_error() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
case " $* " in
  *" list-panes "*)
    printf '[{"id":7,"tab_id":42,"pane_x":30,"pane_y":0,"pane_columns":120,"pane_rows":80}]\n' ;;
  *" new-pane "*) printf 'spawn refused\n' >&2; exit 1 ;;
esac
"#,
    );
    let result =
        ZellijBackend::with_program_for_test(&shim).append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            ..Default::default()
        });
    assert!(
        matches!(
            &result,
            Err(crate::mux::CompanionAppendErr::Spawn(MuxErr::Command { stderr, .. }))
                if stderr.contains("spawn refused")
        ),
        "{result:?}"
    );
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action list-panes --all --json"),
        1,
        "{log}"
    );
    assert_eq!(command_count(&log, "action new-pane"), 1, "{log}");
}

#[cfg(unix)]
#[test]
fn split_pane_keeps_the_legacy_anchor_below_zellij_045() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log"
exit 0
"#,
    );
    ZellijBackend::with_program_for_test(&shim)
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "rimz-test".to_owned(),
                pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
            },
            placement: SplitPlacement::Stacked,
            focus: false,
            ..Default::default()
        })
        .expect("anchored stack");

    let log = shim_log(&temp);
    let shell = crate::proc::shell_pane_name();
    assert!(
        log.contains(&format!(
            "action new-pane --stacked --near-current-pane --name {shell} | pane=7"
        )),
        "{log}"
    );
    assert!(!log.contains("--no-focus"), "{log}");
}

#[cfg(unix)]
#[test]
fn split_pane_background_restores_client_instead_of_anchor_on_zellij_044() {
    assert_background_split_restores_client(true);
}

#[cfg(unix)]
#[test]
fn split_pane_background_restores_the_callers_session_client_on_zellij_044() {
    assert_background_split_restores_client(false);
}

#[cfg(unix)]
fn assert_background_split_restores_client(named_session: bool) {
    let room = TestRoom::new();
    room.write_cache(
        9_999_999_999_999,
        Some(9),
        None,
        vec![terminal_pane(9, 1, 120, 0, "zsh")],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
if [ "$1" = "--session" ] && [ -z "$2" ]; then exit 1; fi
case " $* " in
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    if [ -f "$dir/spawned" ] && [ ! -f "$dir/restored" ]; then printf '1 terminal_8 work\n'; else printf '1 terminal_9 work\n'; fi ;;
  *" action list-panes "*) printf '[{"id":7,"tab_id":42,"tab_position":0},{"id":9,"tab_id":43,"tab_position":1}]\n' ;;
  *" action new-pane "*) touch "$dir/spawned" ;;
  *" action focus-pane-id terminal_9 "*) touch "$dir/restored" ;;
esac
exit 0
"#,
    );
    room.backend(&shim)
        .with_ambient_session_for_test("caller")
        .split_pane(SplitPaneOptions {
            target: if named_session {
                SplitTarget::SessionPane {
                    session_name: "rimz-test".to_owned(),
                    pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"),
                }
            } else {
                SplitTarget::Pane(PaneId::from_parts(crate::MuxName::Zellij, "terminal_7"))
            },
            env: [(
                crate::workspace::ENV_WORKSPACE_ID.to_owned(),
                room.workspace_id.to_string(),
            )]
            .into(),
            focus: false,
            ..Default::default()
        })
        .expect("background split");
    let log = shim_log(&temp);
    if !named_session {
        assert_actions_name(&log, "caller");
    }
    assert!(log.contains("action focus-pane-id terminal_9"), "{log}");
    assert!(!log.contains("action focus-pane-id terminal_7"), "{log}");
    assert!(
        log.find("action list-clients").unwrap() < log.find("action new-pane").unwrap(),
        "{log}"
    );
}

#[cfg(unix)]
fn assert_actions_name(log: &str, session: &str) {
    let prefix = format!("--session {session} action ");
    assert!(!log.is_empty(), "no action ran");
    for line in log.lines().filter(|line| *line != "--version") {
        assert!(
            line.starts_with(&prefix),
            "not addressed to {session}: {line}"
        );
    }
}

#[cfg(unix)]
fn versioned_action_shim(version: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_9 work\n' ;;
  *" action list-panes "*) printf '[{{"id":7,"tab_id":42,"tab_position":0}},{{"id":9,"tab_id":43,"tab_position":1}}]\n' ;;
esac
exit 0
"#
    ))
}

#[cfg(unix)]
#[test]
fn every_split_focus_client_and_detach_action_names_the_session() {
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    for version in ["0.44.3", "0.45.0"] {
        for (target, session) in [
            (SplitTarget::Ambient, "caller"),
            (SplitTarget::Pane(pane.clone()), "caller"),
            (SplitTarget::Session("room-a".to_owned()), "room-a"),
            (
                SplitTarget::SessionPane {
                    session_name: "room-a".to_owned(),
                    pane_id: pane.clone(),
                },
                "room-a",
            ),
        ] {
            for focus in [true, false] {
                let (temp, shim) = versioned_action_shim(version);
                ZellijBackend::with_program_for_test(&shim)
                    .with_ambient_session_for_test("caller")
                    .split_pane(SplitPaneOptions {
                        target: target.clone(),
                        focus,
                        ..Default::default()
                    })
                    .expect("split");
                let log = shim_log(&temp);
                assert_actions_name(&log, session);
                assert_eq!(command_count(&log, " action new-pane "), 1, "{log}");
            }
        }
    }

    let (temp, shim) = versioned_action_shim("0.45.0");
    let backend =
        ZellijBackend::with_program_for_test(&shim).with_ambient_session_for_test("caller");
    backend.focus_pane(&pane, None).expect("focus");
    backend
        .client_view(crate::mux::ClientFocusOptions::default())
        .expect("client view");
    backend.detach("room-a").expect("detach");
    assert_eq!(
        shim_log(&temp),
        "--session caller action focus-pane-id terminal_7\n\
         --session caller action list-clients\n\
         --session caller action detach\n"
    );
}

#[cfg(unix)]
#[test]
fn an_action_with_no_session_to_address_refuses_before_zellij_is_spawned() {
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    for version in ["0.44.3", "0.45.0"] {
        let (temp, shim) = versioned_action_shim(version);
        let backend = ZellijBackend::with_program_for_test(&shim);
        let mut refusals = Vec::new();
        for target in [SplitTarget::Ambient, SplitTarget::Pane(pane.clone())] {
            for focus in [true, false] {
                refusals.push(
                    backend
                        .split_pane(SplitPaneOptions {
                            target: target.clone(),
                            focus,
                            ..Default::default()
                        })
                        .map(|_| ()),
                );
            }
        }
        refusals.push(backend.focus_pane(&pane, None));
        refusals.push(
            backend
                .client_view(crate::mux::ClientFocusOptions::default())
                .map(|_| ()),
        );
        refusals.push(backend.detach("room-a"));
        for refusal in refusals {
            assert!(
                matches!(refusal, Err(MuxErr::NoSessionToAddress)),
                "{refusal:?}"
            );
        }
        assert_eq!(shim_log(&temp), "", "zellij {version}");
    }
}

#[cfg(unix)]
#[test]
fn toggle_fullscreen_runs_one_session_action_with_pane_id() {
    let (temp, shim) = versioned_action_shim("0.45.0");
    let backend = ZellijBackend::with_program_for_test(&shim);
    let terminal = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let plugin = PaneId::from_parts(crate::MuxName::Zellij, "plugin_9");

    backend
        .toggle_fullscreen(&terminal, Some("room-a"))
        .expect("toggle terminal fullscreen");
    backend
        .toggle_fullscreen(&plugin, Some("room-a"))
        .expect("toggle plugin fullscreen");

    assert_eq!(
        shim_log(&temp),
        "--session room-a action toggle-fullscreen --pane-id terminal_7\n\
         --session room-a action toggle-fullscreen --pane-id plugin_9\n"
    );
}

#[cfg(unix)]
#[test]
fn zellij_pane_target_precedence_checks_backend_session_and_width_before_parsing() {
    let room = TestRoom::new();
    let (temp, shim) = support::logging_shim();
    let backend = room.backend(&shim);
    let malformed = PaneId::from_parts(crate::MuxName::Zellij, "not_a_zellij_pane");
    let tmux_pane = PaneId::from_parts(crate::MuxName::Tmux, "%1");

    let focus_err = backend
        .focus_pane_from(&malformed, &tmux_pane, "rimz-test", &room.runtime)
        .expect_err("source backend mismatch must precede target parse");
    assert!(
        matches!(
            focus_err,
            MuxErr::PaneBackendMismatch {
                ref pane_id,
                expected: crate::MuxName::Zellij,
                actual: crate::MuxName::Tmux,
            } if pane_id == &tmux_pane
        ),
        "expected PaneBackendMismatch for source, got: {focus_err:?}"
    );

    let fullscreen_err = backend
        .toggle_fullscreen(&malformed, None)
        .expect_err("missing session must precede target parse");
    assert!(
        matches!(
            fullscreen_err,
            MuxErr::Output { ref program, ref reason }
                if program == "zellij" && reason == "fullscreen toggle requires a session name"
        ),
        "expected missing-session Output error, got: {fullscreen_err:?}"
    );

    backend
        .nudge_sidebar_width("rimz-test", &malformed, 40, 40)
        .expect("equal width must return Ok before target parse");
    assert_eq!(shim_log(&temp), "", "equal-width nudge must run no command");
}

#[cfg(unix)]
#[test]
fn zellij_close_and_rename_check_pane_backend_before_running() {
    let room = TestRoom::new();
    let (temp, shim) = support::logging_shim();
    let backend = room.backend(&shim);
    let tmux_pane = PaneId::from_parts(crate::MuxName::Tmux, "%1");

    let cases: [(&str, Result<()>); 4] = [
        ("close_pane", backend.close_pane("rimz-test", &tmux_pane)),
        (
            "close_tab_of_pane",
            backend.close_tab_of_pane("rimz-test", &tmux_pane),
        ),
        (
            "rename_tab(status)",
            backend.rename_tab(
                "rimz-test",
                &tmux_pane,
                "title",
                crate::mux::tab_name::TabNameIntent::Status {
                    observed: "title".to_owned(),
                },
            ),
        ),
        (
            "rename_tab(claim)",
            backend.rename_tab(
                "rimz-test",
                &tmux_pane,
                "title",
                crate::mux::tab_name::TabNameIntent::Claim {
                    pane_name: "agent".into(),
                },
            ),
        ),
    ];

    let mismatched: Vec<&str> = cases
        .iter()
        .filter_map(|(label, outcome)| match outcome {
            Err(MuxErr::PaneBackendMismatch {
                pane_id,
                expected: crate::MuxName::Zellij,
                actual: crate::MuxName::Tmux,
            }) if pane_id == &tmux_pane => None,
            _ => Some(*label),
        })
        .collect();
    assert!(
        mismatched.is_empty(),
        "expected PaneBackendMismatch for {mismatched:?}, got: {cases:?}"
    );
    assert_eq!(
        shim_log(&temp),
        "",
        "backend mismatch must run no zellij command"
    );
}

#[cfg(unix)]
#[test]
fn split_pane_emits_close_on_exit_only_when_requested() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
exit 0
"#,
    );
    let backend =
        ZellijBackend::with_program_for_test(&shim).with_ambient_session_for_test("caller");

    backend
        .split_pane(SplitPaneOptions {
            close_on_exit: true,
            focus: true,
            ..Default::default()
        })
        .expect("self-closing split");
    backend
        .split_pane(SplitPaneOptions {
            focus: true,
            ..Default::default()
        })
        .expect("default split");

    let log = shim_log(&temp);
    let mut commands = log.lines();
    assert!(
        commands
            .next()
            .is_some_and(|command| command.contains("--close-on-exit")),
        "{log}"
    );
    assert!(
        commands
            .next()
            .is_some_and(|command| !command.contains("--close-on-exit")),
        "{log}"
    );
    assert!(commands.next().is_none(), "{log}");
}

#[cfg(unix)]
#[test]
fn wait_for_sidebar_layout_reads_server_not_topology() {
    let room = TestRoom::new();
    room.write_cache(
        unix_now_ms(),
        Some(9),
        None,
        vec![
            terminal_pane(8, 1, 30, 0, "rimz-sidebar"),
            terminal_pane(9, 1, 70, 30, "zsh"),
        ],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
case " $* " in
  *" action list-panes --all --json "*)
    printf '[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]\n' ;;
esac
exit 0
"#,
    );
    let backend = room.backend(&shim);

    assert!(backend.wait_for_sidebar_layout("rimz-test"));
    let log = shim_log(&temp);
    assert!(command_count(&log, "list-panes") >= 1, "{log}");
    assert_eq!(command_count(&log, "rimz:dump_topology"), 0, "{log}");
}

#[cfg(unix)]
#[test]
fn wait_for_sidebar_layout_bounds_empty_replies_and_fails_fast_on_absence() {
    let room = TestRoom::new();
    let (absent_temp, absent_shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "list-sessions" ]; then exit 0; fi
exit 0
"#,
    );
    let started = std::time::Instant::now();
    assert!(
        !room
            .backend(&absent_shim)
            .wait_for_sidebar_layout_within("rimz-test", Duration::from_secs(5))
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(command_count(&shim_log(&absent_temp), LIST_PANES), 0);

    let (empty_temp, empty_shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 0s ago]\n'; exit 0; fi
exit 0
"#,
    );
    let started = std::time::Instant::now();
    assert!(
        !room
            .backend(&empty_shim)
            .wait_for_sidebar_layout_within("rimz-test", Duration::from_millis(250))
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "empty replies must stop at the caller deadline: {:?}",
        started.elapsed()
    );
    assert!(command_count(&shim_log(&empty_temp), LIST_PANES) >= 1);
}

#[cfg(unix)]
#[test]
fn list_panes_uses_fresh_topology_and_honors_explicit_floor() {
    let room = TestRoom::new();
    let floor = unix_now_ms();
    room.write_cache(
        floor.saturating_sub(1),
        Some(7),
        Some(TopologyClients {
            human_clients: Some(2),
            viewed_panes: Some(vec![7]),
            views: Vec::new(),
        }),
        vec![PaneTopologyPane {
            pane_command: Some("zsh".to_owned()),
            pane_cwd: Some(room.project_root.path().to_string_lossy().into_owned()),
            terminal_command: None,
            ..terminal_pane(7, 0, 100, 0, "zsh")
        }],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
exit 1
"#,
    );
    let backend = room.backend(&shim);
    let listing = backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            workspace_id: Some(room.workspace_id.clone()),
            ..Default::default()
        })
        .expect("fresh topology");
    assert_eq!(listing.panes.len(), 1);
    let pane = &listing.panes[0];
    assert_eq!(
        (pane.pane_id.raw(), pane.view_id.as_deref()),
        ("terminal_7", Some("tab_0"))
    );
    assert_eq!(
        (pane.command.as_deref(), pane.spawn_command.as_deref()),
        (Some("zsh"), None)
    );
    assert_eq!(
        pane.cwd.as_deref(),
        Some(room.project_root.path().to_string_lossy().as_ref())
    );
    let client = listing.client_view.expect("client view");
    assert_eq!(
        (
            client.presence.human_clients,
            client.presence.last_input_ms()
        ),
        (2, None)
    );
    assert_eq!(client.viewed_panes, vec![pane.pane_id.clone()]);
    assert!(
        shim_log(&temp).is_empty(),
        "fresh cache must avoid Zellij actions"
    );

    backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            workspace_id: Some(room.workspace_id.clone()),
            min_topology_produced_at_ms: Some(floor),
            command_timeout: Some(Duration::from_millis(1)),
            ..Default::default()
        })
        .expect_err("explicit floor rejects pre-floor cache");
}

#[cfg(unix)]
#[test]
fn both_client_view_builders_join_only_attached_clients_input_records() {
    use super::pane_topology::{TopologyClientView, ZellijPaneId};
    use crate::ids::MuxClientId;
    let room = TestRoom::new();
    room.publish_workspace();
    room.write_cache(
        unix_now_ms(),
        None,
        Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: vec![
                TopologyClientView {
                    client_id: 1,
                    pane_id: ZellijPaneId::Terminal(7),
                },
                TopologyClientView {
                    client_id: 2,
                    pane_id: ZellijPaneId::Terminal(8),
                },
                TopologyClientView {
                    client_id: 3,
                    pane_id: ZellijPaneId::Plugin(9),
                },
            ],
        }),
        vec![
            terminal_pane(7, 0, 100, 0, "zsh"),
            terminal_pane(8, 0, 100, 0, "zsh"),
        ],
    );
    for (id, stamp) in [(1, 1_000), (2, 2_000), (3, 3_000), (99, 99_000)] {
        crate::disk::atomic::write_temp_then_rename_cache(
            &room.runtime.zellij_client_input_paths("rimz-test", id).0,
            &serde_json::json!({
                "session_name": "rimz-test", "client_id": id, "last_input_ms": stamp,
            }),
        )
        .unwrap();
        crate::disk::atomic::write_temp_then_rename_cache(
            &room.runtime.zellij_client_mode_paths("rimz-test", id).0,
            &serde_json::json!({
                "session_name": "rimz-test", "client_id": id, "mode": "tmux", "at_ms": stamp,
            }),
        )
        .unwrap();
    }
    let (_temp, shim) = zellij_shim(
        r#"#!/bin/sh
printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 zsh\n2 terminal_8 zsh\n3 plugin_9 plugin\n4 terminal_7 zsh\n'
"#,
    );
    let backend = room.backend(&shim);
    let direct = backend
        .client_view(ClientFocusOptions {
            session_name: Some("rimz-test".to_owned()),
            ..Default::default()
        })
        .unwrap();
    let listed = backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            ..Default::default()
        })
        .unwrap()
        .client_view
        .unwrap();
    let expected = [
        (MuxClientId::Zellij(1), 1_000),
        (MuxClientId::Zellij(2), 2_000),
        (MuxClientId::Zellij(3), 3_000),
    ]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    assert_eq!(
        [
            direct.presence.client_input_ms.clone(),
            listed.presence.client_input_ms.clone()
        ],
        [expected.clone(), expected]
    );
    for view in [direct, listed] {
        assert_eq!(
            view.presence.client_modes,
            [1, 2, 3]
                .map(|id| (MuxClientId::Zellij(id), crate::pane::RoomMode::Prefix))
                .into()
        );
        assert_eq!(view.presence.last_input_ms(), Some(3_000));
        let source = crate::mux::typing::InputSource::ClientClocks {
            clients: &view.clients,
            input_ms: &view.presence.client_input_ms,
        };
        assert_eq!(
            source.deadline(
                &PaneId::from(ZellijPaneId::Terminal(7)),
                Some(Duration::from_secs(30))
            ),
            Some(31_000)
        );
        assert_eq!(
            source.deadline(
                &PaneId::from(ZellijPaneId::Terminal(8)),
                Some(Duration::from_secs(30))
            ),
            Some(32_000)
        );
    }
}

#[test]
fn client_mode_lane_keeps_newest_observation_including_normal() {
    let room = TestRoom::new();
    for (mode, at, expected) in [
        ("tmux", 200, "tmux"),
        ("resize", 100, "tmux"),
        ("normal", 300, "normal"),
        ("move", 200, "normal"),
    ] {
        pane_topology::write_client_mode(&room.runtime, "rimz-test", 7, mode, at).unwrap();
        let bytes = std::fs::read(room.runtime.zellij_client_mode_paths("rimz-test", 7).0)
            .unwrap_or_default();
        let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(record["mode"], expected);
    }
}

#[test]
fn client_mode_lane_maps_raw_words_and_rejects_foreign_identity() {
    use crate::pane::RoomMode;
    let room = TestRoom::new();
    for (word, mode) in [
        ("tmux", Some(RoomMode::Prefix)),
        ("resize", Some(RoomMode::Resize)),
        ("move", Some(RoomMode::Move)),
        ("scroll", Some(RoomMode::Scrollback)),
        ("search", Some(RoomMode::Scrollback)),
        ("entersearch", Some(RoomMode::Scrollback)),
        ("pane", Some(RoomMode::Pane)),
        ("tab", Some(RoomMode::Tab)),
        ("normal", None),
        ("locked", None),
        ("unknown", None),
    ] {
        let path = room.runtime.zellij_client_mode_paths("rimz-test", 7).0;
        crate::disk::atomic::write_temp_then_rename_cache(
            &path,
            &serde_json::json!({
                "session_name":"rimz-test", "client_id":7, "mode":word, "at_ms":100,
            }),
        )
        .unwrap();
        assert_eq!(
            pane_topology::read_client_mode(&room.runtime, "rimz-test", 7),
            mode,
            "{word}"
        );
    }
    for (session, id) in [("other", 7), ("rimz-test", 8)] {
        crate::disk::atomic::write_temp_then_rename_cache(
            &room.runtime.zellij_client_mode_paths("rimz-test", 7).0,
            &serde_json::json!({"session_name":session,"client_id":id,"mode":"tmux","at_ms":100}),
        )
        .unwrap();
        assert_eq!(
            pane_topology::read_client_mode(&room.runtime, "rimz-test", 7),
            None
        );
    }
}

#[cfg(unix)]
#[test]
fn detached_writer_reads_dump_once_per_identity_and_recovery_interval() {
    let room = TestRoom::new();
    room.write_cache(
        unix_now_ms(),
        None,
        Some(TopologyClients {
            human_clients: Some(1),
            viewed_panes: None,
            views: vec![pane_topology::TopologyClientView {
                client_id: 1,
                pane_id: pane_topology::ZellijPaneId::Terminal(7),
            }],
        }),
        vec![terminal_pane(7, 0, 100, 0, "work")],
    );
    let mut cache = pane_topology::read_pane_topology_cache(&room.runtime, "rimz-test").unwrap();
    cache.writer = Some(pane_topology::TopologyWriter {
        plugin_id: 9,
        client_id: Some(2),
        loaded_at_ms: 200,
        build: None,
        config: None,
    });
    write_pane_topology_cache(&room.runtime, &cache).unwrap();
    let (temp, shim) = support::failing_roster_shim();
    let read = || {
        room.backend(&shim)
            .list_panes(PaneListOptions {
                session_name: Some("rimz-test".to_owned()),
                workspace_id: Some(room.workspace_id.clone()),
                ..Default::default()
            })
            .expect("detached writer still supplies the cached listing")
    };
    assert_eq!(read().panes.len(), 1);
    let count =
        || support::command_count(&support::shim_log(&temp), "pipe --name rimz:dump_topology");
    assert_eq!(count(), 1, "{}", support::shim_log(&temp));
    let _ = read();
    assert_eq!(
        count(),
        1,
        "a fresh backend shares the limiter, even after a failed pipe"
    );
    cache.writer.as_mut().unwrap().loaded_at_ms += 1;
    write_pane_topology_cache(&room.runtime, &cache).unwrap();
    let _ = read();
    assert_eq!(
        count(),
        2,
        "a different writer triggers recovery immediately"
    );
    std::thread::sleep(Duration::from_millis(5_010));
    let _ = read();
    assert_eq!(count(), 3, "{}", support::shim_log(&temp));
    assert!(
        !support::shim_log(&temp).contains("--plugin"),
        "recovery never loads a plugin"
    );
}

#[cfg(unix)]
#[test]
fn attached_or_unknown_writer_reads_never_request_recovery() {
    for (client_id, clients, withheld) in [
        (Some(1), Some(vec![1]), false),
        (Some(2), Some(vec![]), false),
        (Some(2), None, false),
        (Some(2), Some(vec![1]), true),
        (None, Some(vec![1]), false),
    ] {
        let room = TestRoom::new();
        room.write_cache(
            unix_now_ms(),
            None,
            None,
            vec![terminal_pane(7, 0, 100, 0, "work")],
        );
        let mut cache =
            pane_topology::read_pane_topology_cache(&room.runtime, "rimz-test").unwrap();
        cache.writer = Some(pane_topology::TopologyWriter {
            plugin_id: 9,
            client_id,
            loaded_at_ms: 200,
            build: None,
            config: None,
        });
        cache.clients = clients.map(|ids| TopologyClients {
            human_clients: Some(ids.len() as u32),
            viewed_panes: None,
            views: ids
                .into_iter()
                .map(|id| pane_topology::TopologyClientView {
                    client_id: id,
                    pane_id: pane_topology::ZellijPaneId::Terminal(7),
                })
                .collect(),
        });
        cache.clients_withheld = withheld;
        write_pane_topology_cache(&room.runtime, &cache).unwrap();
        let (temp, shim) = support::failing_roster_shim();
        assert_eq!(
            room.backend(&shim)
                .list_panes(PaneListOptions {
                    session_name: Some("rimz-test".to_owned()),
                    workspace_id: Some(room.workspace_id.clone()),
                    ..Default::default()
                })
                .unwrap()
                .panes
                .len(),
            1
        );
        let log = support::shim_log(&temp);
        assert_eq!(
            support::command_count(&log, "pipe --name rimz:dump_topology"),
            0,
            "{log}"
        );
    }
}

#[cfg(unix)]
#[test]
fn reconcile_sidebars_requires_a_live_listing_before_any_mutation() {
    let room = TestRoom::new();
    let produced_at_ms = unix_now_ms();
    room.write_cache(
        produced_at_ms,
        Some(1),
        None,
        vec![
            terminal_pane(1, 0, 50, 0, "rimz-sidebar"),
            terminal_pane(2, 0, 150, 50, "work"),
        ],
    );
    let (temp, shim) = support::failing_roster_shim();
    let backend = room.backend(&shim);
    let live = SidebarLiveness {
        claimed_panes: [PaneId::from_parts(
            crate::ids::MuxName::Zellij,
            "terminal_1",
        )]
        .into(),
        ..SidebarLiveness::default()
    };

    backend
        .reconcile_sidebars(
            &room.sidebar_options(200),
            &live,
            crate::mux::ReconcileScope::Full,
        )
        .expect_err("a cached roster cannot license structural repair");
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action list-panes --all --json"),
        1,
        "{log}"
    );
    assert!(
        !log.contains("new-pane") && !log.contains("close-pane"),
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn reconcile_samples_liveness_once_after_the_native_listing() {
    use crate::mux::SidebarLivenessSource;
    use std::cell::Cell;

    struct AfterListing<'a> {
        temp: &'a tempfile::TempDir,
        samples: Cell<usize>,
    }
    impl SidebarLivenessSource for AfterListing<'_> {
        fn sample(&self) -> SidebarLiveness {
            self.samples.set(self.samples.get() + 1);
            let mut live = SidebarLiveness::default();
            if shim_log(self.temp).contains("action list-panes --all --json") {
                live.young_panes
                    .insert(PaneId::from_parts(crate::MuxName::Zellij, "terminal_1"));
            }
            live
        }
    }

    let room = TestRoom::new();
    let (temp, shim) = support::pane_roster_shim(
        r#"[{"id":1,"tab_id":0,"tab_position":0,"pane_columns":50,"pane_x":0,"title":"rimz-sidebar"},{"id":2,"tab_id":0,"tab_position":0,"pane_columns":150,"pane_x":50,"title":"work"}]"#,
    );
    let live = AfterListing {
        temp: &temp,
        samples: Cell::new(0),
    };
    let mut opts = room.sidebar_options(200);
    opts.rimz_bin = shim.clone();
    let report = room
        .backend(&shim)
        .reconcile_sidebars(&opts, &live, crate::mux::ReconcileScope::Full)
        .unwrap();
    let log = shim_log(&temp);
    assert_eq!(live.samples.get(), 1);
    assert_eq!(command_count(&log, "action list-panes --all --json"), 1);
    assert!(
        !log.contains("new-pane") && !log.contains("close-pane"),
        "{log}"
    );
    assert_eq!(report, crate::mux::SidebarRecovery::default());
}

#[cfg(unix)]
#[test]
fn close_duplicates_closes_unkept_sidebars_by_stable_tab_and_records_a_failed_close() {
    let room = TestRoom::new();
    let roster = r#"[{"id":1,"tab_id":10,"tab_position":0,"pane_columns":40,"pane_x":0,"title":"rimz-sidebar"},{"id":2,"tab_id":10,"tab_position":0,"pane_columns":120,"pane_x":40,"title":"work"},{"id":3,"tab_id":10,"tab_position":0,"pane_columns":40,"pane_x":160,"title":"rimz-sidebar"},{"id":4,"tab_id":11,"tab_position":1,"pane_columns":40,"pane_x":0,"title":"rimz-sidebar"},{"id":5,"tab_id":11,"tab_position":1,"pane_columns":40,"pane_x":40,"title":"rimz-sidebar"},{"id":6,"tab_id":11,"tab_position":1,"pane_columns":120,"pane_x":80,"title":"work"}]"#;
    let (temp, shim) = zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n' ;;
  *" action list-panes --all --json "*) printf '%s\n' '{roster}' ;;
  *" close-pane --pane-id terminal_5 "*) echo refused >&2; exit 1 ;;
esac
exit 0
"#
    ));
    let zellij = |id| {
        PaneId::from(crate::mux::zellij::pane_topology::ZellijPaneId::Terminal(
            id,
        ))
    };
    let live = SidebarLiveness {
        claimed_panes: [zellij(1), zellij(4)].into(),
        ..SidebarLiveness::default()
    };

    let report = room
        .backend(&shim)
        .close_duplicate_sidebars("rimz-test", &room.workspace_id, &live)
        .unwrap();

    let log = shim_log(&temp);
    assert_eq!(command_count(&log, "action list-panes --all --json"), 1);
    assert_eq!(command_count(&log, "close-pane --pane-id terminal_3"), 1);
    assert_eq!(command_count(&log, "close-pane --pane-id terminal_5"), 1);
    assert_eq!(command_count(&log, "close-pane"), 2, "{log}");
    assert!(
        !log.contains("new-pane") && !log.contains("resize") && !log.contains("move-pane"),
        "close-only: {log}"
    );
    assert_eq!((report.closed, report.failed), (1, 1));
    assert_eq!(
        report.repairs,
        [crate::mux::SidebarViewRepair {
            view: "10".to_owned(),
            closed: vec![zellij(3)],
            added: None,
        }],
    );
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].view, "11", "views key by stable tab id");
    assert_eq!(report.failures[0].pane, Some(zellij(5)));
    assert_eq!(
        report.failures[0].step,
        crate::diag::record::SidebarRepairStep::Close
    );
}

#[cfg(unix)]
#[test]
fn an_attached_sidebar_claims_the_pane_id_the_reconcile_listing_names() {
    let mut sidebar = terminal_pane(7, 0, 40, 0, crate::pane::SIDEBAR_CHROME_TITLE);
    sidebar.stable_tab_id = Some(3);
    let listed = reconcile_pane(&sidebar)
        .expect("sidebar is structural")
        .pane_id;
    assert_eq!(
        crate::mux::pane_from_env_value(crate::MuxName::Zellij, "7"),
        listed,
        "a host subscriber's own pane comes from ZELLIJ_PANE_ID",
    );
}

#[cfg(unix)]
#[test]
fn reconcile_rejects_a_terminal_without_a_stable_tab_id() {
    let room = TestRoom::new();
    room.write_cache(9_999_999_999_999, None, None, vec![]);
    let (temp, shim) = support::pane_roster_shim(r#"[{"id":7,"tab_position":1,"title":"work"}]"#);
    let result = room.backend(&shim).reconcile_sidebars(
        &room.sidebar_options(240),
        &SidebarLiveness::default(),
        crate::mux::ReconcileScope::Full,
    );
    assert!(
        result.is_err_and(|err| err.to_string().contains("stable tab id")),
        "unreadable live tab identities must fail the pass"
    );
    let log = shim_log(&temp);
    assert!(
        !log.contains("new-pane") && !log.contains("close-pane"),
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn reconcile_sidebars_defers_detached_adds_and_geometry_repairs() {
    let (report, log) = detached_reconcile_with_off_spec_sidebar(true);
    assert_eq!(
        report,
        crate::mux::SidebarRecovery {
            deferred: 2,
            deferred_adds: 1,
            ..Default::default()
        }
    );
    assert!(log.contains("action list-clients"), "{log}");
    assert!(
        !log.contains("new-pane") && !log.contains("resize"),
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn detached_geometry_only_deferral_counts_no_deferred_add() {
    let (report, log) = detached_reconcile_with_off_spec_sidebar(false);
    assert_eq!(
        report,
        crate::mux::SidebarRecovery {
            deferred: 1,
            ..Default::default()
        }
    );
    assert!(
        !log.contains("new-pane") && !log.contains("resize"),
        "{log}"
    );
}

#[cfg(unix)]
fn detached_reconcile_with_off_spec_sidebar(
    sidebarless_tab: bool,
) -> (crate::mux::SidebarRecovery, String) {
    let room = TestRoom::new();
    let mut panes = vec![
        terminal_pane(1, 0, 50, 150, "rimz-sidebar"),
        terminal_pane(2, 0, 150, 0, "work"),
    ];
    let mut listing = vec![
        r#"{"id":1,"tab_id":0,"tab_position":0,"pane_columns":50,"pane_x":150,"title":"rimz-sidebar"}"#,
        r#"{"id":2,"tab_id":0,"tab_position":0,"pane_columns":150,"pane_x":0,"title":"work"}"#,
    ];
    if sidebarless_tab {
        panes.push(terminal_pane(3, 1, 200, 0, "work"));
        listing.push(
            r#"{"id":3,"tab_id":1,"tab_position":1,"pane_columns":200,"pane_x":0,"title":"work"}"#,
        );
    }
    room.write_cache(unix_now_ms(), None, None, panes);
    let (temp, shim) = support::pane_roster_shim(&format!("[{}]", listing.join(",")));
    let live = SidebarLiveness {
        claimed_panes: [PaneId::from_parts(crate::MuxName::Zellij, "terminal_1")].into(),
        ..Default::default()
    };
    let mut opts = room.sidebar_options(200);
    opts.rimz_bin = shim.clone();
    let report = room
        .backend(&shim)
        .reconcile_sidebars(&opts, &live, crate::mux::ReconcileScope::Full)
        .expect("detached reconcile");
    (report, shim_log(&temp))
}

#[cfg(unix)]
#[test]
fn reconcile_judges_width_only_on_live_client_viewed_tabs() {
    for viewed in [false, true] {
        let room = TestRoom::new();
        room.write_cache(
            unix_now_ms(),
            Some(1),
            None,
            vec![
                terminal_pane(1, 0, 150, 0, "rimz-sidebar"),
                terminal_pane(2, 0, 50, 150, "work"),
                terminal_pane(5, 2, 150, 0, "rimz-sidebar"),
                terminal_pane(6, 2, 50, 150, "hidden-work"),
            ],
        );
        let (temp, shim) = zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'; {client}; exit 0 ;;
  *" action list-panes --all --json "*)
    cols=150; if [ -f "$dir/resized" ]; then cols=50; fi
    printf '[{{"id":1,"tab_id":40,"tab_position":0,"pane_columns":%s,"pane_x":0,"title":"rimz-sidebar"}},{{"id":2,"tab_id":40,"tab_position":0,"pane_columns":%s,"pane_x":%s,"title":"work"}},{{"id":2,"is_plugin":true,"tab_id":40,"tab_position":0,"title":"bar"}},{{"id":3,"is_plugin":true,"tab_id":99,"tab_position":1,"title":"other-tab"}},{{"id":5,"tab_id":2,"tab_position":2,"pane_columns":150,"pane_x":0,"title":"rimz-sidebar"}},{{"id":6,"tab_id":2,"tab_position":2,"pane_columns":50,"pane_x":150,"title":"hidden-work"}}]\n' "$cols" "$((200 - cols))" "$cols"; exit 0 ;;
  *" action resize decrease right --pane-id terminal_1 "*) touch "$dir/resized"; exit 0 ;;
esac
exit 0
"#,
            client = if viewed {
                "printf '1 plugin_2 bar\\n'"
            } else {
                "printf '1 plugin_3 other-tab\\n'"
            }
        ));
        let backend = room.backend(&shim);
        let live = SidebarLiveness {
            claimed_panes: [
                PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_1"),
                PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_5"),
            ]
            .into(),
            ..SidebarLiveness::default()
        };

        let report = backend
            .reconcile_sidebars(
                &{
                    let mut opts = room.sidebar_options(200);
                    opts.rimz_bin = shim;
                    opts
                },
                &live,
                crate::mux::ReconcileScope::Full,
            )
            .expect("live structural reconcile");

        assert_eq!(
            report,
            crate::mux::SidebarRecovery {
                redocked: usize::from(viewed),
                ..Default::default()
            },
            "viewed={viewed}: {report:?}"
        );
        let log = shim_log(&temp);
        assert!(
            !log.contains("--pane-id terminal_5"),
            "hidden equal-width tab: {log}"
        );
        assert_eq!(
            command_count(&log, "action resize"),
            usize::from(viewed),
            "{log}"
        );
        assert!(
            !log.contains("new-pane") && !log.contains("close-pane"),
            "{log}"
        );
    }
}

#[cfg(unix)]
#[test]
fn sidebar_dock_outcome_does_not_assume_unreadable_or_unknown_geometry_is_docked() {
    use super::sidebar::DockOutcome;
    let room = TestRoom::new();
    for panes in [
        None,
        Some(r#"[{"id":1,"tab_id":40,"tab_position":0,"title":"rimz-sidebar"}]"#),
    ] {
        let (_temp, shim) =
            panes.map_or_else(support::failing_roster_shim, support::pane_roster_shim);
        let outcome = room.backend(&shim).sidebar_dock_outcome(
            "rimz-test",
            &room.workspace_id,
            40,
            1,
            &HashSet::new(),
        );
        if panes.is_some() {
            assert_eq!(outcome.expect("readable live list"), DockOutcome::Misdocked);
        } else {
            assert!(outcome.is_err(), "a failed live read must fail the pass");
        }
    }
}

#[cfg(unix)]
#[test]
fn reconcile_counts_unknown_dock_geometry_as_misdocked_not_redocked() {
    let room = TestRoom::new();
    let mut sidebar = terminal_pane(1, 1, 60, 0, "rimz-sidebar");
    sidebar.pane_x = None;
    sidebar.pane_columns = None;
    room.write_cache(
        9_999_999_999_999,
        None,
        None,
        vec![sidebar, terminal_pane(2, 1, 180, 60, "work")],
    );
    let (_temp, shim) = zellij_shim(
        r#"#!/bin/sh
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_2 work\n' ;;
  *" action list-panes --all --json "*) printf '[{"id":1,"tab_id":1,"tab_position":1,"title":"rimz-sidebar"},{"id":2,"tab_id":1,"tab_position":1,"title":"work","pane_columns":180,"pane_x":60}]\n' ;;
esac
exit 0
"#,
    );
    let mut opts = room.sidebar_options(240);
    opts.rimz_bin = shim.clone();
    let live = SidebarLiveness {
        claimed_panes: [PaneId::from_parts(crate::MuxName::Zellij, "terminal_1")].into(),
        ..Default::default()
    };
    let report = room
        .backend(&shim)
        .reconcile_sidebars(&opts, &live, crate::mux::ReconcileScope::Full)
        .expect("unknown geometry report");
    assert_eq!(report.misdocked, 1, "{report:?}");
    assert_eq!(report.redocked, 0, "no action succeeded: {report:?}");
}

#[cfg(unix)]
#[test]
fn sidebar_add_cleans_new_sidebars_that_never_mount_live() {
    let room = TestRoom::new();
    room.write_cache(
        9_999_999_999_999,
        None,
        None,
        vec![terminal_pane(7, 1, 240, 0, "work")],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-panes --all --json "*)
    printf '[{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":0,"pane_columns":240}'
    if [ -f "$dir/spawned" ]; then printf ',{"id":9,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","is_held":true}'; fi
    printf ']\n'; exit 0 ;;
  *" action new-pane "*) touch "$dir/spawned"; printf 'terminal_7\n'; exit 0 ;;
  *" action close-pane --pane-id terminal_9 "*) rm "$dir/spawned"; exit 0 ;;
esac
exit 0
"#,
    );
    let result =
        room.backend(&shim)
            .add_sidebar_to_tab(&room.sidebar_options(240), 1, &[], &HashSet::new());
    assert!(result.is_err(), "a held sidebar never mounted: {result:?}");
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action close-pane --pane-id terminal_9"),
        2,
        "each missed mount must be cleaned: {log}"
    );
    assert!(
        !log.contains("close-pane --pane-id terminal_7"),
        "a cross-talk hint is not cleanup authority: {log}"
    );
}

#[cfg(unix)]
#[test]
fn reconcile_keeps_stable_add_target_after_an_orphan_tab_closes() {
    let room = TestRoom::new();
    room.write_cache(
        9_999_999_999_999,
        None,
        None,
        vec![
            terminal_pane(8, 1, 240, 0, "rimz-sidebar"),
            terminal_pane(7, 2, 240, 0, "work"),
        ],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 work\n'; exit 0 ;;
  *" action close-pane --pane-id terminal_8 "*) touch "$dir/closed"; exit 0 ;;
  *" action new-pane "*) touch "$dir/spawned"; printf 'terminal_9\n'; exit 0 ;;
  *" action list-panes --all --json "*)
    pos=2; if [ -f "$dir/closed" ]; then pos=1; fi
    printf '['
    if [ ! -f "$dir/closed" ]; then printf '{"id":8,"tab_id":10,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":240},'; fi
    x=0; if [ -f "$dir/spawned" ]; then
      x=60; printf '{"id":9,"tab_id":40,"tab_position":%s,"title":"rimz-sidebar","pane_x":0,"pane_columns":60},' "$pos"
    fi
    printf '{"id":7,"tab_id":40,"tab_position":%s,"title":"work","pane_x":%s,"pane_columns":%s}]\n' "$pos" "$x" "$((240 - x))"; exit 0 ;;
esac
exit 0
"#,
    );
    let mut opts = room.sidebar_options(240);
    opts.rimz_bin = shim.clone();
    opts.extra_env.insert(
        "RIMZ_TEST_ASSUME_SIDEBAR_HEARTBEAT".to_owned(),
        "1".to_owned(),
    );
    let report = room
        .backend(&shim)
        .reconcile_sidebars(
            &opts,
            &SidebarLiveness::default(),
            crate::mux::ReconcileScope::Full,
        )
        .expect("reconcile");
    let log = shim_log(&temp);
    assert!(
        log.contains("action new-pane --tab-id 40"),
        "tab positions must not steer the Add: {log}"
    );
    assert_eq!(report.recovered, 1, "{report:?}: {log}");
    assert_eq!(report.closed, 1);
}

#[cfg(unix)]
#[test]
fn sidebar_replacement_anchors_only_supported_docked_wide_panes() {
    for (version, cols, x, anchored) in [
        ("0.45.1", 60, 0, true),
        ("0.44.3", 60, 0, false),
        ("0.45.1", 8, 0, false),
        ("0.45.1", 60, 180, false),
    ] {
        let room = TestRoom::new();
        let work_x = if x == 0 { cols } else { 0 };
        room.write_cache(
            9_999_999_999_999,
            None,
            None,
            vec![
                terminal_pane(8, 1, cols, x, "rimz-sidebar"),
                terminal_pane(7, 1, 240 - cols, work_x, "work"),
            ],
        );
        let (temp, shim) = zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0"); printf 'pane=%s args=%s\n' "$ZELLIJ_PANE_ID" "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij {version}\n'; exit 0; fi
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 work\n'; exit 0 ;;
  *" action new-pane "*) touch "$dir/spawned"; printf 'terminal_9\n'; exit 0 ;;
  *" action close-pane --pane-id terminal_9 "*) rm "$dir/spawned"; exit 0 ;;
  *" action list-panes --all --json "*)
    printf '[{{"id":8,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":{x},"pane_columns":{cols}}},{{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":{work_x},"pane_columns":{work_cols}}}'
    if [ -f "$dir/spawned" ]; then printf ',{{"id":9,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","is_held":true}}'; fi
    printf ']\n'; exit 0 ;;
esac
exit 0
"#,
            work_cols = 240 - cols
        ));
        let mut opts = room.sidebar_options(240);
        opts.rimz_bin = shim.clone();
        let report = room
            .backend(&shim)
            .reconcile_sidebars(
                &opts,
                &SidebarLiveness::default(),
                crate::mux::ReconcileScope::Full,
            )
            .expect("repair report");
        let log = shim_log(&temp);
        let adds: Vec<_> = log
            .lines()
            .filter(|line| line.contains("action new-pane "))
            .collect();
        assert_eq!(
            adds.len(),
            if anchored { 1 } else { 2 },
            "anchored misses must not fall back: {log}"
        );
        assert!(
            adds.iter().all(|line| if anchored {
                line.contains("pane=8 ")
                    && line.contains("--direction right --no-focus")
                    && !line.contains("--tab-id")
            } else {
                line.contains("new-pane --tab-id 1") && !line.contains("--direction")
            }),
            "{log}"
        );
        assert!(
            adds.iter()
                .all(|line| line.contains("--name rimz-sidebar --borderless true --close-on-exit")),
            "{log}"
        );
        assert_eq!(
            command_count(&log, "close-pane --pane-id terminal_9"),
            adds.len(),
            "{log}"
        );
        assert!(
            !log.contains("close-pane --pane-id terminal_8"),
            "an unverified replacement must not close the old pane: {log}"
        );
        assert_eq!(report.failed, 1, "{report:?}");
    }
}

#[cfg(unix)]
#[test]
fn reconcile_preserves_completed_counts_after_post_plan_read_failures() {
    for (failed_reads, post_reads, restored) in [
        (&[1][..], 2, true),
        (&[2][..], 3, true),
        (&[3][..], 4, true),
        (&[4][..], 5, true),
        (&[5][..], 5, false),
        (&[1, 2][..], 2, false),
    ] {
        let room = TestRoom::new();
        let (temp, shim) = replacement_shim_with_failed_post_plan_reads(failed_reads);
        let mut opts = room.sidebar_options(240);
        opts.rimz_bin = shim.clone();
        opts.extra_env.insert(
            "RIMZ_TEST_ASSUME_SIDEBAR_HEARTBEAT".to_owned(),
            "1".to_owned(),
        );
        let warnings_path = temp.path().join("warnings.log");
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::sync::Mutex::new(
                std::fs::File::create(&warnings_path).unwrap(),
            ))
            .finish();
        let result = tracing::subscriber::with_default(subscriber, || {
            room.backend(&shim).reconcile_sidebars(
                &opts,
                &SidebarLiveness::default(),
                crate::mux::ReconcileScope::Full,
            )
        });
        assert!(
            result.is_ok(),
            "post-plan read failures must retain the repair report: {failed_reads:?}: {result:?}"
        );
        assert_eq!(
            result.unwrap(),
            crate::mux::SidebarRecovery {
                recovered: 1,
                closed: 1,
                failed: 1,
                repairs: vec![crate::mux::SidebarViewRepair {
                    view: "40".to_owned(),
                    closed: vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_8")],
                    added: Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_9")),
                }],
                ..Default::default()
            },
            "failed reads: {failed_reads:?}"
        );
        let log = shim_log(&temp);
        for (endpoint, count) in [
            ("--version", 1),
            ("action list-panes --all --json", 6 + post_reads),
            ("action new-pane --tab-id 40", 1),
            ("action close-pane --pane-id terminal_8", 1),
            ("action close-pane --pane-id terminal_9", 0),
            ("action go-to-tab", usize::from(restored)),
            (
                "action focus-pane-id terminal_7",
                if restored { 5 } else { 0 },
            ),
            ("action resize", 0),
            ("action move-pane", 0),
        ] {
            assert_eq!(command_count(&log, endpoint), count, "{endpoint}: {log}");
        }
        assert!(
            command_count(&log, "action list-clients") >= 2 + usize::from(restored),
            "{log}"
        );
        let warnings = std::fs::read_to_string(warnings_path).unwrap();
        assert_eq!(warnings.lines().count(), 1, "{warnings}");
        assert!(
            warnings.contains(&format!("post-plan listing {} failed", failed_reads[0])),
            "the first error must be retained: {warnings}"
        );
        assert!(!warnings.contains("post-plan listing 2 failed") || failed_reads[0] == 2);
    }
}

#[cfg(unix)]
#[test]
fn reconcile_reports_missing_mount_heartbeat_without_a_parse_error() {
    let room = TestRoom::new();
    let (temp, shim) = replacement_shim_with_failed_post_plan_reads(&[]);
    let mut opts = room.sidebar_options(240);
    opts.rimz_bin = shim.clone();
    let warnings_path = temp.path().join("warnings.log");
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::sync::Mutex::new(
            std::fs::File::create(&warnings_path).unwrap(),
        ))
        .finish();
    let report = tracing::subscriber::with_default(subscriber, || {
        room.backend(&shim).reconcile_sidebars(
            &opts,
            &SidebarLiveness::default(),
            crate::mux::ReconcileScope::Full,
        )
    })
    .expect("failed mount proof is reported");
    assert_eq!(
        report,
        crate::mux::SidebarRecovery {
            failed: 1,
            failures: vec![crate::mux::SidebarRepairFailure {
                view: "40".to_owned(),
                step: crate::diag::record::SidebarRepairStep::Add,
                pane: Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_9")),
                error: "sidebar zellij:terminal_9 mounted in tab 40 but published no \
                        current-build heartbeat within 6 s"
                    .to_owned(),
            }],
            ..Default::default()
        }
    );
    let warnings = std::fs::read_to_string(warnings_path).unwrap();
    assert!(
        !warnings.contains("could not parse mux output"),
        "{warnings}"
    );
    assert!(
        warnings.contains(
            "sidebar zellij:terminal_9 mounted in tab 40 but published no \
             current-build heartbeat within 6 s"
        ),
        "{warnings}"
    );
    let log = shim_log(&temp);
    for (endpoint, count) in [
        ("--version", 1),
        ("action list-panes --all --json", 7),
        ("action new-pane --tab-id 40", 1),
        ("action close-pane --pane-id terminal_9", 1),
        ("action close-pane --pane-id terminal_8", 0),
        ("action focus-pane-id terminal_7", 5),
    ] {
        assert_eq!(command_count(&log, endpoint), count, "{endpoint}: {log}");
    }
}

#[cfg(unix)]
fn replacement_shim_with_failed_post_plan_reads(
    failed_reads: &[usize],
) -> (tempfile::TempDir, std::path::PathBuf) {
    let failures = if failed_reads.is_empty() {
        "never".to_owned()
    } else {
        failed_reads
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("|")
    };
    zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij 0.44.3\n'; exit 0; fi
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 work\n'; exit 0 ;;
  *" action new-pane "*) touch "$dir/spawned"; printf 'terminal_9\n'; exit 0 ;;
  *" action close-pane --pane-id terminal_8 "*) touch "$dir/closed"; exit 0 ;;
  *" action close-pane --pane-id terminal_9 "*) rm "$dir/spawned"; exit 0 ;;
  *" action list-panes --all --json "*)
    if [ -f "$dir/closed" ]; then
      reads=0; if [ -f "$dir/post-reads" ]; then read -r reads < "$dir/post-reads"; fi
      reads=$((reads + 1)); printf '%s\n' "$reads" > "$dir/post-reads"
      case "$reads" in {failures}) printf 'post-plan listing %s failed\n' "$reads" >&2; exit 1 ;; esac
    fi
    printf '['
    if [ ! -f "$dir/closed" ]; then
      x=0; if [ -f "$dir/spawned" ]; then x=60; fi
      printf '{{"id":8,"tab_id":40,"tab_position":1,"title":"rimz-sidebar","pane_x":%s,"pane_columns":60}},' "$x"
    fi
    if [ -f "$dir/spawned" ]; then
      printf '{{"id":9,"tab_id":40,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":60}},'
    fi
    printf '{{"id":7,"tab_id":40,"tab_position":1,"title":"work","pane_x":60,"pane_columns":180}}]\n'; exit 0 ;;
esac
exit 0
"#,
    ))
}

#[cfg(unix)]
#[test]
fn completed_replacement_is_verified_even_when_a_later_add_fails() {
    let room = TestRoom::new();
    room.write_cache(
        9_999_999_999_999,
        None,
        None,
        vec![
            terminal_pane(8, 1, 60, 0, "rimz-sidebar"),
            terminal_pane(7, 1, 180, 60, "work"),
            terminal_pane(17, 2, 240, 0, "work"),
        ],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 work\n'; exit 0 ;;
  *" action new-pane --tab-id 2 "*) exit 1 ;;
  *" action new-pane "*)
    if [ "$ZELLIJ_PANE_ID" = 17 ]; then exit 1; fi
    touch "$dir/spawned"; printf 'terminal_9\n'; exit 0 ;;
  *" action close-pane --pane-id terminal_8 "*) touch "$dir/closed"; exit 0 ;;
  *" action resize decrease right --pane-id terminal_9 "*) touch "$dir/resized"; exit 0 ;;
  *" action list-panes --all --json "*)
    printf '['
    if [ ! -f "$dir/closed" ]; then
      old_cols=60; if [ -f "$dir/spawned" ]; then old_cols=30; fi
      printf '{"id":8,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":%s},' "$old_cols"
    fi
    work_x=60
    if [ -f "$dir/spawned" ]; then
      x=30; cols=30
      if [ -f "$dir/closed" ]; then x=0; cols=150; work_x=150; fi
      if [ -f "$dir/resized" ]; then cols=60; work_x=60; fi
      printf '{"id":9,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":%s,"pane_columns":%s},' "$x" "$cols"
    fi
    printf '{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":%s,"pane_columns":%s},{"id":17,"tab_id":2,"tab_position":2,"title":"work","pane_x":0,"pane_columns":240}]\n' "$work_x" "$((240 - work_x))"; exit 0 ;;
esac
exit 0
"#,
    );
    let mut opts = room.sidebar_options(240);
    opts.rimz_bin = shim.clone();
    opts.extra_env.insert(
        "RIMZ_TEST_ASSUME_SIDEBAR_HEARTBEAT".to_owned(),
        "1".to_owned(),
    );
    let report = room
        .backend(&shim)
        .reconcile_sidebars(
            &opts,
            &SidebarLiveness::default(),
            crate::mux::ReconcileScope::Full,
        )
        .expect("repair report");
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "resize decrease right --pane-id terminal_9"),
        1,
        "completed Replace must still be checked: {report:?}: {log}"
    );
    assert_eq!(report.recovered, 1);
    assert_eq!(report.failed, 1);
    assert_eq!(report.redocked, 1);
    assert_eq!(report.misdocked, 0);
}

#[cfg(unix)]
#[test]
fn cached_pane_roster_reads_only_fresh_normalized_terminal_ids() {
    let room = TestRoom::new();
    let produced_at_ms = unix_now_ms();
    room.write_cache(
        produced_at_ms,
        None,
        None,
        vec![
            terminal_pane(7, 0, 80, 0, "zsh"),
            PaneTopologyPane {
                is_plugin: true,
                ..terminal_pane(9, 0, 0, 0, "plugin")
            },
        ],
    );
    let backend = ZellijBackend::with_runtime_dir(room.runtime_root.path());

    assert_eq!(
        backend.cached_pane_roster("rimz-test", &room.workspace_id),
        Some(crate::mux::CachedPaneRoster {
            pane_ids: vec![PaneId::from_parts(
                crate::ids::MuxName::Zellij,
                "terminal_7",
            )],
            observed_at_ms: produced_at_ms,
        }),
    );

    room.write_cache(
        produced_at_ms
            .saturating_sub(crate::mux::PRESENCE_STAMP_FRESH.as_millis() as u64)
            .saturating_sub(1),
        None,
        None,
        vec![terminal_pane(7, 0, 80, 0, "zsh")],
    );
    assert_eq!(
        backend.cached_pane_roster("rimz-test", &room.workspace_id),
        None,
    );
}

#[cfg(unix)]
#[test]
fn authoritative_list_panes_preserves_server_identity_and_cache_enrichment() {
    let room = TestRoom::new();
    room.write_cache(
        1,
        None,
        None,
        vec![
            PaneTopologyPane {
                tab_name: Some("old".to_owned()),
                pane_command: Some("vim".to_owned()),
                pane_cwd: Some(room.project_root.path().to_string_lossy().into_owned()),
                pane_pid: Some(707),
                ..terminal_pane(7, 0, 999, 999, "zsh")
            },
            PaneTopologyPane {
                is_plugin: true,
                pane_command: Some("plugin-command".to_owned()),
                pane_cwd: Some("/plugin".to_owned()),
                pane_pid: Some(909),
                ..terminal_pane(7, 0, 888, 888, "plugin")
            },
            PaneTopologyPane {
                pane_command: Some("rimz-sidebar".to_owned()),
                terminal_command: Some("rimz".to_owned()),
                ..terminal_pane(8, 1, 40, 0, "rimz-sidebar")
            },
            PaneTopologyPane {
                pane_command: Some("rimz-sidebar".to_owned()),
                terminal_command: Some("rimz".to_owned()),
                ..terminal_pane(9, 2, 50, 0, "rimz-sidebar")
            },
        ],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-panes --all --json "*)
    printf '[{"id":7,"is_plugin":true,"tab_position":0,"tab_name":"work","title":"plugin"},{"id":7,"is_plugin":false,"tab_position":0,"tab_name":"work","pane_columns":100,"pane_x":0,"title":"zsh","terminal_command":"/bin/zsh","pane_command":"cargo test","pane_cwd":"/native"},{"id":8,"is_plugin":false,"tab_position":1,"tab_name":"background","pane_columns":40,"pane_x":0,"title":"rimz-sidebar","terminal_command":"rimz"},{"id":10,"is_plugin":false,"tab_position":0,"tab_name":"work","title":"zsh","pane_command":"rimz agents claude --worktree=x","pane_cwd":""}]\n'
    exit 0 ;;
esac
exit 1
"#,
    );
    let listing = room
        .backend(&shim)
        .authoritative_pane_listing(
            "rimz-test",
            None,
            Some(&room.workspace_id),
            Duration::from_secs(1),
        )
        .expect("authoritative listing");
    assert_eq!(listing.panes.len(), 4, "cache-only pane stays absent");
    let plugin = listing
        .panes
        .iter()
        .find(|pane| pane.is_plugin && pane.id == 7)
        .expect("plugin");
    assert_eq!(plugin.pane_command.as_deref(), Some("plugin-command"));
    assert_eq!(plugin.pane_cwd.as_deref(), Some("/plugin"));
    assert_eq!(plugin.pane_pid, Some(909));
    let active = listing
        .panes
        .iter()
        .find(|pane| !pane.is_plugin && pane.id == 7)
        .expect("active");
    assert_eq!((active.pane_columns, active.pane_x), (Some(100), Some(0)));
    assert_eq!(
        (active.pane_command.as_deref(), active.pane_cwd.as_deref()),
        (Some("cargo test"), Some("/native")),
        "Zellij's live command and cwd outrank the cached copy",
    );
    assert_eq!(active.pane_pid, Some(707));
    let launcher = listing
        .panes
        .iter()
        .find(|pane| pane.id == 10)
        .expect("launcher");
    assert_eq!(
        (
            launcher.pane_command.as_deref(),
            launcher.pane_cwd.as_deref()
        ),
        (None, None),
        "launch chrome and empty fields read as absent",
    );
    let background = listing
        .panes
        .iter()
        .find(|pane| pane.id == 8)
        .expect("background");
    assert_eq!(
        (background.pane_columns, background.pane_x),
        (Some(40), Some(0))
    );
    assert_eq!(background.pane_command.as_deref(), Some("rimz-sidebar"));
    assert_eq!(listing.focused_pane, None, "pane roster is not focus truth");
    assert!(listing.produced_at_ms >= unix_now_ms().saturating_sub(1_000));
    assert!(shim_log(&temp).contains("action list-panes --all --json"));
}

#[cfg(unix)]
#[test]
fn authoritative_list_panes_falls_back_unless_required() {
    let room = TestRoom::new();
    room.write_cache(
        unix_now_ms(),
        Some(8),
        None,
        vec![PaneTopologyPane {
            tab_name: Some("fallback".to_owned()),
            pane_command: Some("zsh".to_owned()),
            ..terminal_pane(8, 1, 80, 0, "zsh")
        }],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
exit 1
"#,
    );
    let backend = room.backend(&shim);
    let listing = backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::PreferAuthoritative,
            ..Default::default()
        })
        .expect("optional authoritative read falls back");
    assert!(!listing.authoritative);
    assert_eq!(listing.panes[0].pane_id.raw(), "terminal_8");
    let err = backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::RequireAuthoritative,
            ..Default::default()
        })
        .expect_err("required authoritative read propagates failure");
    assert!(matches!(err, crate::mux::MuxErr::Command { .. }));
    assert_eq!(
        command_count(&shim_log(&temp), "action list-panes --all --json"),
        2
    );
}

#[cfg(unix)]
#[test]
fn list_panes_fails_fast_when_session_absent() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "list-sessions" ]; then exit 0; fi
exit 1
"#,
    );
    let err = room
        .backend(&shim)
        .list_panes(PaneListOptions {
            session_name: Some("rimz-dead".to_owned()),
            workspace_id: Some(room.workspace_id.clone()),
            command_timeout: Some(Duration::from_secs(5)),
            ..Default::default()
        })
        .expect_err("absent session");
    assert!(
        matches!(err, crate::mux::MuxErr::SessionNotFound { session } if session == "rimz-dead")
    );
    let log = shim_log(&temp);
    assert!(
        log.contains("list-sessions --no-formatting") && !log.contains("rimz:dump_topology"),
        "{log}"
    );
}

#[cfg(unix)]
fn assert_stepwise_width(
    name: &str,
    initial: u64,
    step: i64,
    view: u64,
    target: u16,
    direction: &str,
    calls: usize,
) {
    let room = TestRoom::new();
    room.write_cache(
        unix_now_ms().saturating_sub(1_000),
        Some(8),
        None,
        vec![
            terminal_pane(8, 1, initial, 0, "rimz-sidebar"),
            terminal_pane(9, 1, view - initial, initial, "zsh"),
        ],
    );
    let script = format!(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; state="$dir/resize-count"; attempts="$dir/resize-attempts"
printf '%s\n' "$*" >> "$log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
case " $* " in
  *" action list-panes --all --json "*|*" --name rimz:dump_topology "*)
    count=$(cat "$state" 2>/dev/null || printf 0); cols=$(({initial} + count * {step})); work=$(({view} - cols))
    now=$(perl -MTime::HiRes=time -e 'printf "%d\n", time()*1000')
    printf '{{"session_name":"rimz-test","produced_at_ms":%s,"focused_pane":8,"panes":[{{"id":8,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"rimz-sidebar","pane_x":0,"pane_columns":%s}},{{"id":9,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"zsh","pane_x":%s,"pane_columns":%s}}]}}\n' "$now" "$cols" "$cols" "$work" > "{cache}"
    printf '[{{"id":8,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":%s}},{{"id":9,"tab_id":1,"tab_position":1,"title":"zsh","pane_x":%s,"pane_columns":%s}}]\n' "$cols" "$cols" "$work"
    exit 0 ;;
  *" action resize {direction} right --pane-id terminal_8 "*)
    attempt=$(cat "$attempts" 2>/dev/null || printf 0); attempt=$((attempt + 1)); printf '%s\n' "$attempt" > "$attempts"
    if [ "$attempt" -eq 1 ]; then exit 1; fi
    count=$(cat "$state" 2>/dev/null || printf 0); printf '%s\n' "$((count + 1))" > "$state"; sleep 0.01; exit 0 ;;
esac
exit 0
"#,
        cache = room.runtime.lane_path("pane-topology.json").display(),
    );
    let (temp, shim) = zellij_shim(&script);
    let backend = room.backend(&shim);
    let target_cols = std::num::NonZeroU16::new(target).expect("target");
    let view_cols = std::num::NonZeroU16::new(u16::try_from(view).expect("test view"))
        .expect("nonzero test view");
    let width = WidthSyncOptions {
        session_name: "rimz-test".to_owned(),
        workspace_id: room.workspace_id.clone(),
        max_percent: 50,
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_cols(target_cols, view_cols),
            max_cols: target_cols,
            pinned: true,
        },
    };
    let resized = backend
        .converge_sidebar_widths_stepwise(&width, 1, 8, &HashSet::from([1]))
        .expect("live width repair");
    assert!(resized, "{name}: expected resize");
    let log = shim_log(&temp);
    assert_eq!(
        command_count(
            &log,
            &format!("action resize {direction} right --pane-id terminal_8")
        ),
        calls,
        "{name}:\n{log}"
    );
    let final_cols = backend
        .structural_geometry_listing("rimz-test", &room.workspace_id, &HashSet::from([1]))
        .expect("final topology")
        .panes
        .into_iter()
        .find(|pane| pane.is_terminal() && pane.id == 8)
        .and_then(|pane| pane.pane_columns)
        .expect("sidebar columns");
    let target = u64::from(
        width
            .target
            .zellij_step(Some(view_cols.get()), width.max_percent)
            .1
            .get(),
    );
    assert!(
        !crate::mux::width::sidebar_width_off_spec(
            final_cols,
            target,
            crate::mux::width::zellij_resize_stop_step_cols(view)
        ),
        "{name}: final width {final_cols}"
    );
}

#[cfg(unix)]
#[test]
fn stepwise_sidebar_width_converges_across_supported_steps() {
    for (name, initial, step, view, target, direction, calls) in [
        ("shrink", 90, -1, 360, 72, "decrease", 10),
        ("grow", 40, 19, 380, 72, "increase", 3),
        ("full-step-below", 53, 10, 213, 64, "increase", 2),
    ] {
        assert_stepwise_width(name, initial, step, view, target, direction, calls);
    }
}

#[cfg(unix)]
fn assert_stepwise_park(
    name: &str,
    widths: &[u64],
    target: u16,
    expected_increase: usize,
    expected_decrease: usize,
) {
    let initial = widths[0];
    let last = widths[widths.len() - 1];
    let geometry_cases = widths
        .iter()
        .enumerate()
        .map(|(count, width)| format!("      {count}) cols={width} ;;\n"))
        .collect::<String>();
    let room = TestRoom::new();
    room.write_cache(
        unix_now_ms().saturating_sub(1_000),
        Some(8),
        None,
        vec![
            terminal_pane(8, 1, initial, 0, "rimz-sidebar"),
            terminal_pane(9, 1, 213 - initial, initial, "zsh"),
        ],
    );
    let script = format!(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; state="$dir/resize-count"
printf '%s\n' "$*" >> "$log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
case " $* " in
  *" action list-panes --all --json "*|*" --name rimz:dump_topology "*)
    count=$(cat "$state" 2>/dev/null || printf 0)
    case "$count" in
{geometry_cases}      *) cols={last} ;;
    esac
    work=$((213 - cols))
    now=$(perl -MTime::HiRes=time -e 'printf "%d\n", time()*1000')
    printf '{{"session_name":"rimz-test","produced_at_ms":%s,"focused_pane":8,"panes":[{{"id":8,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"rimz-sidebar","pane_x":0,"pane_columns":%s}},{{"id":9,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"zsh","pane_x":%s,"pane_columns":%s}}]}}\n' "$now" "$cols" "$cols" "$work" > "{cache}"
    printf '[{{"id":8,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":%s}},{{"id":9,"tab_id":1,"tab_position":1,"title":"zsh","pane_x":%s,"pane_columns":%s}}]\n' "$cols" "$cols" "$work"
    exit 0 ;;
  *" action resize increase right --pane-id terminal_8 "*)
    count=$(cat "$state" 2>/dev/null || printf 0); printf '%s\n' "$((count + 1))" > "$state"; sleep 0.01; exit 0 ;;
  *" action resize decrease right --pane-id terminal_8 "*)
    count=$(cat "$state" 2>/dev/null || printf 0); printf '%s\n' "$((count + 1))" > "$state"; sleep 0.01; exit 0 ;;
esac
exit 0
"#,
        cache = room.runtime.lane_path("pane-topology.json").display(),
    );
    let (temp, shim) = zellij_shim(&script);
    let backend = room.backend(&shim);
    let target_cols = std::num::NonZeroU16::new(target).expect("target");
    let view_cols = std::num::NonZeroU16::new(213).expect("view");
    let width = WidthSyncOptions {
        session_name: "rimz-test".to_owned(),
        workspace_id: room.workspace_id.clone(),
        max_percent: 50,
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_cols(target_cols, view_cols),
            max_cols: target_cols,
            pinned: true,
        },
    };

    let resized = backend
        .converge_sidebar_widths_stepwise(&width, 1, 8, &HashSet::from([1]))
        .expect("live width repair");
    assert_eq!(
        resized,
        expected_increase + expected_decrease > 0,
        "{name}: resize outcome",
    );
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action resize increase right --pane-id terminal_8"),
        expected_increase,
        "{name}:\n{log}",
    );
    assert_eq!(
        command_count(&log, "action resize decrease right --pane-id terminal_8"),
        expected_decrease,
        "{name}:\n{log}",
    );
    let action_count = std::fs::read_to_string(temp.path().join("resize-count"))
        .unwrap_or_else(|_| "0".to_owned())
        .trim()
        .parse::<usize>()
        .expect("numeric resize count");
    let final_cols = widths.get(action_count).copied().unwrap_or(last);
    let target = u64::from(
        width
            .target
            .zellij_step(Some(view_cols.get()), width.max_percent)
            .1
            .get(),
    );
    assert!(
        !crate::mux::width::sidebar_width_off_spec(
            final_cols,
            target,
            crate::mux::width::zellij_resize_stop_step_cols(213),
        ),
        "{name}: final width {final_cols}",
    );
}

#[cfg(unix)]
#[test]
fn stepwise_sidebar_width_parks_at_the_nearest_reachable_width() {
    assert_stepwise_park("default-between-lattice-points", &[53, 64], 54, 0, 0);
    assert_stepwise_park("grow", &[48, 59, 70], 64, 1, 0);
    assert_stepwise_park("shrink", &[82, 71, 60], 64, 0, 2);
    assert_stepwise_park(
        "coarse-step undershoot reverses once",
        &[53, 76, 63],
        64,
        1,
        1,
    );
}

#[cfg(unix)]
#[test]
fn stepwise_sidebar_width_uses_authoritative_geometry_over_fresh_stale_cache() {
    let room = TestRoom::new();
    room.write_cache(
        unix_now_ms().saturating_sub(1_000),
        Some(8),
        None,
        vec![
            terminal_pane(8, 1, 171, 0, "rimz-sidebar"),
            terminal_pane(9, 1, 209, 171, "zsh"),
        ],
    );
    let script = format!(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; state="$dir/resize-count"
printf '%s\n' "$*" >> "$log"
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
case " $* " in
  *" action list-panes --all --json "*)
    count=$(cat "$state" 2>/dev/null || printf 0); cols=$((171 - count * 19)); if [ "$cols" -lt 72 ]; then cols=72; fi
    now=$(perl -MTime::HiRes=time -e 'printf "%d\n", time()*1000')
    printf '{{"session_name":"rimz-test","produced_at_ms":%s,"focused_pane":8,"panes":[{{"id":8,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"rimz-sidebar","pane_x":0,"pane_columns":72}},{{"id":9,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"zsh","pane_x":72,"pane_columns":308}}]}}\n' "$now" > "{cache}"
    printf '[{{"id":8,"is_plugin":false,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":%s}},{{"id":9,"is_plugin":false,"tab_id":1,"tab_position":1,"title":"zsh","pane_x":%s,"pane_columns":%s}}]\n' "$cols" "$cols" "$((380 - cols))"; exit 0 ;;
  *" action resize decrease right --pane-id terminal_8 "*)
    count=$(cat "$state" 2>/dev/null || printf 0); printf '%s\n' "$((count + 1))" > "$state"; exit 0 ;;
esac
exit 0
"#,
        cache = room.runtime.lane_path("pane-topology.json").display(),
    );
    let (temp, shim) = zellij_shim(&script);
    let backend = room.backend(&shim);
    let target_cols = std::num::NonZeroU16::new(72).expect("target");
    let view_cols = std::num::NonZeroU16::new(380).expect("view");
    let width = WidthSyncOptions {
        session_name: "rimz-test".to_owned(),
        workspace_id: room.workspace_id.clone(),
        max_percent: 50,
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_cols(target_cols, view_cols),
            max_cols: target_cols,
            pinned: true,
        },
    };
    assert!(
        backend
            .converge_sidebar_widths_stepwise(&width, 1, 8, &HashSet::from([1]))
            .expect("live width repair")
    );
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action resize decrease right --pane-id terminal_8"),
        5,
        "{log}"
    );
    let final_cols = backend
        .authoritative_pane_listing(
            "rimz-test",
            None,
            Some(&room.workspace_id),
            crate::mux::zellij::RECONCILE_LIST_TIMEOUT,
        )
        .expect("final listing")
        .panes
        .into_iter()
        .find(|pane| pane.is_terminal() && pane.id == 8)
        .and_then(|pane| pane.pane_columns)
        .expect("sidebar columns");
    assert!(!crate::mux::width::sidebar_width_off_spec(
        final_cols,
        u64::from(
            width
                .target
                .zellij_step(Some(view_cols.get()), width.max_percent)
                .1
                .get()
        ),
        crate::mux::width::zellij_resize_stop_step_cols(380)
    ));
}

#[cfg(unix)]
#[test]
fn redock_moves_across_every_adjacent_pane_before_resizing() {
    let room = TestRoom::new();
    let mut stale: Vec<_> = (1..=7)
        .map(|id| PaneTopologyPane {
            ..terminal_pane(id, 1, 140, (id - 1) * 140, "zsh")
        })
        .collect();
    stale.push(terminal_pane(8, 1, 140, 980, "rimz-sidebar"));
    room.write_cache(9_999_999_999_999, Some(1), None, stale);
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; moves="$dir/move-count"; published="$dir/published-count"; resized="$dir/resized"
printf '%s\n' "$*" >> "$log"
case " $* " in
  *" action list-panes --all --json "*)
    count=$(cat "$moves" 2>/dev/null || printf 0); if [ "$count" -gt 7 ]; then count=7; fi
    visible=$(cat "$published" 2>/dev/null || printf 0); if [ "$visible" -lt "$count" ]; then printf '%s\n' "$count" > "$published"; fi
    slot=$((7 - visible)); sidebar_x=$((slot * 140)); cols=140; if [ -f "$resized" ]; then cols=72; fi
    printf '['; i=0
    while [ "$i" -lt 7 ]; do
      if [ "$i" -ge "$slot" ]; then x=$(((i + 1) * 140)); else x=$((i * 140)); fi
      if [ "$i" -gt 0 ]; then printf ','; fi
      printf '{"id":%s,"is_plugin":false,"tab_id":1,"tab_position":1,"pane_columns":140,"pane_x":%s,"title":"zsh"}' "$((i + 1))" "$x"; i=$((i + 1))
    done
    printf ',{"id":8,"is_plugin":false,"tab_id":1,"tab_position":1,"pane_columns":%s,"pane_x":%s,"title":"rimz-sidebar"}]\n' "$cols" "$sidebar_x"; exit 0 ;;
  *" action move-pane left --pane-id terminal_8 "*) count=$(cat "$moves" 2>/dev/null || printf 0); printf '%s\n' "$((count + 1))" > "$moves"; exit 0 ;;
  *" action resize decrease right --pane-id terminal_8 "*) : > "$resized"; exit 0 ;;
esac
exit 1
"#,
    );
    let backend = room.backend(&shim);
    backend
        .converge_sidebar_geometry(&room.sidebar_options(1120), 1, 8, &HashSet::from([1]))
        .expect("live dock repair");
    let log = shim_log(&temp);
    let lines: Vec<_> = log.lines().collect();
    let moves: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| line.contains("action move-pane left").then_some(i))
        .collect();
    let resize = lines
        .iter()
        .position(|line| line.contains("action resize decrease right"))
        .expect("resize");
    assert_eq!(moves.len(), 7, "{log}");
    assert!(resize > *moves.last().expect("moves"), "{log}");
    let listing = backend
        .structural_geometry_listing("rimz-test", &room.workspace_id, &HashSet::from([1]))
        .expect("final geometry");
    assert_eq!(
        listing
            .panes
            .iter()
            .find(|pane| pane.id == 8)
            .and_then(|pane| pane.pane_x),
        Some(0)
    );
}

#[cfg(unix)]
#[test]
fn redock_stops_on_authoritative_no_progress() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-panes --all --json "*) printf '[{"id":1,"is_plugin":false,"tab_id":1,"tab_position":1,"pane_columns":90,"pane_x":0,"title":"zsh"},{"id":2,"is_plugin":false,"tab_id":1,"tab_position":1,"pane_columns":90,"pane_x":90,"title":"zsh"},{"id":8,"is_plugin":false,"tab_id":1,"tab_position":1,"pane_columns":90,"pane_x":180,"title":"rimz-sidebar"}]\n'; exit 0 ;;
  *" action move-pane left --pane-id terminal_8 "*) exit 0 ;;
esac
exit 1
"#,
    );
    room.backend(&shim)
        .converge_sidebar_geometry(&room.sidebar_options(270), 1, 8, &HashSet::from([1]))
        .expect("live dock repair");
    let log = shim_log(&temp);
    assert_eq!(command_count(&log, "action move-pane left"), 1, "{log}");
    assert!(!log.contains("action resize"), "{log}");
}

#[cfg(unix)]
#[test]
fn width_nudge_targets_only_named_pane() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"; exit 0
"#,
    );
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_8");
    ZellijBackend::with_program_for_test(&shim)
        .nudge_sidebar_width("rimz-test", &pane, 40, 72)
        .expect("nudge");
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action resize increase right --pane-id terminal_8"),
        1
    );
    assert!(
        !log.contains("list-panes") && !log.contains("list-clients"),
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn sidebar_plain_add_anchors_only_a_lone_live_work_pane_and_converges() {
    for (other_state, anchored) in [
        ("absent", true),
        ("live", false),
        ("is_held", true),
        ("exited", true),
        ("is_suppressed", true),
        ("is_floating", true),
        ("is_plugin", true),
    ] {
        let room = TestRoom::new();
        let panes = |work_x, work_cols, sidebar: Option<(u64, u64)>| {
            let mut panes = vec![serde_json::json!({
                "id": 7, "tab_id": 1, "tab_position": 1, "title": "work",
                "pane_x": work_x, "pane_columns": work_cols,
            })];
            if other_state != "absent" {
                let mut other = panes[0].clone();
                other["id"] = serde_json::json!(17);
                if other_state != "live" {
                    other[other_state] = serde_json::json!(true);
                }
                panes.push(other);
            }
            if let Some((x, cols)) = sidebar {
                panes.push(serde_json::json!({
                    "id": 9, "tab_id": 1, "tab_position": 1, "title": "rimz-sidebar",
                    "pane_x": x, "pane_columns": cols,
                }));
            }
            serde_json::to_string(&panes).unwrap()
        };
        let (temp, shim) = zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0"); printf 'pane=%s args=%s\n' "$ZELLIJ_PANE_ID" "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action new-pane "*) touch "$dir/spawned"; printf 'terminal_9\n' ;;
  *" action move-pane left --pane-id terminal_9 "*) touch "$dir/moved" ;;
  *" action resize decrease right --pane-id terminal_9 "*) touch "$dir/resized" ;;
  *" action list-panes --all --json "*)
    if [ -f "$dir/resized" ]; then printf '%s\n' '{resized}';
    elif [ -f "$dir/moved" ]; then printf '%s\n' '{moved}';
    elif [ -f "$dir/spawned" ]; then printf '%s\n' '{mounted}';
    else printf '%s\n' '{before}'; fi ;;
esac
exit 0
"#,
            before = panes(0, 180, None),
            mounted = panes(0, 90, Some((90, 90))),
            moved = panes(90, 90, Some((0, 90))),
            resized = panes(45, 135, Some((0, 45))),
        ));
        let result = room
            .backend(&shim)
            .add_sidebar_to_tab(&room.sidebar_options(180), 1, &[], &HashSet::from([1]))
            .expect("plain add");
        let log = shim_log(&temp);
        let adds: Vec<_> = log
            .lines()
            .filter(|line| line.contains("action new-pane "))
            .collect();
        assert_eq!(adds.len(), 1, "{other_state}: {log}");
        let add = adds[0];
        if anchored {
            assert!(
                add.contains("pane=7 ")
                    && add.contains("--direction right --no-focus")
                    && !add.contains("--tab-id"),
                "{other_state}: {log}"
            );
        } else {
            assert!(
                add.contains("new-pane --tab-id 1")
                    && !add.contains("--direction")
                    && !add.contains("--no-focus"),
                "{log}"
            );
        }
        assert!(
            add.contains("--name rimz-sidebar --borderless true --close-on-exit --cwd"),
            "{log}"
        );
        assert_eq!(
            result.pane,
            PaneId::from_parts(crate::MuxName::Zellij, "terminal_9")
        );
        assert_eq!(
            result.dock,
            sidebar::DockOutcome::Docked,
            "{other_state}: {log}"
        );
        let move_command = "action move-pane left --pane-id terminal_9";
        let resize_command = "action resize decrease right --pane-id terminal_9";
        assert_eq!(command_count(&log, move_command), 1, "{log}");
        assert_eq!(command_count(&log, resize_command), 1, "{log}");
        assert!(
            log.find(move_command).unwrap() < log.find(resize_command).unwrap(),
            "{log}"
        );
        assert!(!log.contains("close-pane"), "{log}");
    }
}

#[cfg(unix)]
#[test]
fn sidebar_lone_anchored_miss_falls_back_to_a_plain_split() {
    for (anchored, plain) in [
        ("unmounted", "mounted"),
        ("failed", "mounted"),
        ("unmounted", "unmounted"),
        ("unmounted", "failed"),
    ] {
        let room = TestRoom::new();
        let (temp, shim) = zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0"); state="$dir/add-count"
printf 'pane=%s args=%s\n' "$ZELLIJ_PANE_ID" "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action new-pane "*)
    count=$(cat "$state" 2>/dev/null || printf 0); count=$((count + 1))
    printf '%s\n' "$count" > "$state"
    if [ "$count" = 1 ] && [ '{anchored}' = failed ]; then
      printf 'anchored spawn failed\n' >&2; exit 1
    fi
    if [ "$count" = 2 ] && [ '{plain}' = failed ]; then
      printf 'plain spawn failed\n' >&2; exit 1
    fi
    printf 'terminal_%s\n' "$((count + 8))" ;;
  *" action list-panes --all --json "*)
    if [ '{plain}' = mounted ] && [ -f "$state" ] && [ "$(cat "$state")" = 2 ]; then
      printf '[{{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":45,"pane_columns":135}},{{"id":10,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":45}}]\n'
    else
      printf '[{{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":0,"pane_columns":180}}]\n'
    fi ;;
esac
exit 0
"#,
        ));
        let result = room.backend(&shim).add_sidebar_to_tab(
            &room.sidebar_options(180),
            1,
            &[],
            &HashSet::from([1]),
        );
        let log = shim_log(&temp);
        let adds: Vec<_> = log
            .lines()
            .filter(|line| line.contains("action new-pane "))
            .collect();
        assert_eq!(adds.len(), 2, "{anchored}, {plain}: {result:?}: {log}");
        assert!(
            adds[0].contains("pane=7 ")
                && adds[0].contains("--direction right --no-focus")
                && !adds[0].contains("--tab-id"),
            "{log}"
        );
        assert!(
            adds[1].starts_with("pane= args=")
                && adds[1].contains("new-pane --tab-id 1")
                && !adds[1].contains("--direction")
                && !adds[1].contains("--no-focus"),
            "{log}"
        );
        if plain == "mounted" {
            let added = result.expect("the plain fallback must mount");
            assert_eq!(
                added.pane,
                PaneId::from_parts(crate::MuxName::Zellij, "terminal_10")
            );
            assert_eq!(added.dock, sidebar::DockOutcome::Docked);
        } else {
            let error = result.expect_err("both attempts missed").to_string();
            let expected = if plain == "failed" {
                "plain spawn failed"
            } else {
                "new-pane never mounted a sidebar pane in tab 1"
            };
            assert!(error.contains(expected), "{error}: {log}");
        }
        assert!(
            !log.contains("close-pane"),
            "unlisted hints must not close: {log}"
        );
    }
}

#[cfg(unix)]
#[test]
fn sidebar_anchored_replacement_miss_preserves_the_spawn_error() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); printf 'pane=%s args=%s\n' "$ZELLIJ_PANE_ID" "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action new-pane "*) printf 'replacement spawn failed\n' >&2; exit 1 ;;
  *" action list-panes --all --json "*)
    printf '[{"id":8,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":60},{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":60,"pane_columns":180}]\n' ;;
esac
exit 0
"#,
    );
    let error = room
        .backend(&shim)
        .add_sidebar_to_tab(
            &room.sidebar_options(240),
            1,
            &[PaneId::from_parts(crate::MuxName::Zellij, "terminal_8")],
            &HashSet::from([1]),
        )
        .expect_err("a failed anchored replacement must not fall back")
        .to_string();
    let log = shim_log(&temp);
    assert!(error.contains("replacement spawn failed"), "{error}: {log}");
    assert!(!error.contains("floating panes"), "{error}");
    let adds: Vec<_> = log
        .lines()
        .filter(|line| line.contains("action new-pane "))
        .collect();
    assert_eq!(adds.len(), 1, "{log}");
    assert!(
        adds[0].contains("pane=8 ") && adds[0].contains("--direction right --no-focus"),
        "{log}"
    );
    assert!(
        !log.contains("close-pane"),
        "the old sidebar must stay open: {log}"
    );
}

#[cfg(unix)]
#[test]
fn sidebar_lone_anchored_retry_miss_keeps_the_earlier_misdocked_mount() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); state="$dir/add-count"
printf 'pane=%s args=%s\n' "$ZELLIJ_PANE_ID" "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action new-pane "*)
    count=$(cat "$state" 2>/dev/null || printf 0); count=$((count + 1))
    printf '%s\n' "$count" > "$state"; printf 'terminal_%s\n' "$((count + 8))" ;;
  *" action list-panes --all --json "*)
    if [ -f "$state" ]; then
      printf '[{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":0,"pane_columns":90},{"id":9,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":90,"pane_columns":90}]\n'
    else
      printf '[{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":0,"pane_columns":180}]\n'
    fi ;;
esac
exit 0
"#,
    );
    let result = room.backend(&shim).add_sidebar_to_tab(
        &room.sidebar_options(180),
        1,
        &[],
        &HashSet::from([1]),
    );
    let log = shim_log(&temp);
    let added = result.expect("the first working sidebar must survive the retry miss");
    assert_eq!(
        added.pane,
        PaneId::from_parts(crate::MuxName::Zellij, "terminal_9")
    );
    assert_eq!(added.dock, sidebar::DockOutcome::Misdocked);
    let adds: Vec<_> = log
        .lines()
        .filter(|line| line.contains("action new-pane "))
        .collect();
    assert_eq!(adds.len(), 2, "{log}");
    assert!(
        adds.iter().all(|line| line.contains("pane=7 ")
            && line.contains("--direction right --no-focus")
            && !line.contains("--tab-id")),
        "{log}"
    );
    assert!(
        !log.contains("close-pane"),
        "neither the existing mount nor an unlisted hint may close: {log}"
    );
}

#[cfg(unix)]
#[test]
fn sidebar_retry_error_returns_clean_up_earlier_misdocked_mount() {
    let cases = [
        (
            "tab_disappeared",
            r#"[{"id":20,"tab_id":2,"tab_position":0,"title":"other","pane_x":0,"pane_columns":180}]"#,
            "tab 1 is no longer listed",
        ),
        (
            "no_work_pane",
            r#"[{"id":9,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":180}]"#,
            "tab 1 has no stable work pane to target",
        ),
    ];
    for (label, retry_panes, expected_err) in cases {
        let room = TestRoom::new();
        let script = format!(
            r#"#!/bin/sh
dir=$(dirname "$0"); count_file="$dir/list-count"
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = --version ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action new-pane "*) printf 'terminal_9\n'; exit 0 ;;
  *" action move-pane "*) exit 1 ;;
  *" action list-panes --all --json "*)
    count=$(cat "$count_file" 2>/dev/null || printf 0); count=$((count + 1))
    printf '%s\n' "$count" > "$count_file"
    if [ "$count" -eq 1 ]; then
      printf '[{{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":0,"pane_columns":180}}]\n'
    elif [ "$count" -le 5 ]; then
      printf '[{{"id":7,"tab_id":1,"tab_position":1,"title":"work","pane_x":0,"pane_columns":90}},{{"id":9,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":90,"pane_columns":90}}]\n'
    else
      printf '%s\n' '{retry_panes}'
    fi ;;
esac
exit 0
"#
        );
        let (temp, shim) = zellij_shim(&script);
        let err = room
            .backend(&shim)
            .add_sidebar_to_tab(&room.sidebar_options(180), 1, &[], &HashSet::from([1]))
            .expect_err("retry precondition failure must error");
        let log = shim_log(&temp);
        assert!(
            err.to_string().contains(expected_err),
            "{label}: unexpected error {err}; log:\n{log}"
        );
        assert!(
            log.contains("action close-pane --pane-id terminal_9"),
            "{label}: earlier misdocked mount terminal_9 must be closed on retry error:\n{log}"
        );
    }
}

#[cfg(unix)]
#[test]
fn sidebar_add_never_cleans_cross_talk_hint_and_uses_supported_split() {
    let room = TestRoom::new();
    room.write_cache(
        unix_now_ms(),
        Some(7),
        None,
        vec![PaneTopologyPane {
            pane_command: Some("zsh".to_owned()),
            terminal_command: Some("zsh".to_owned()),
            ..terminal_pane(7, 1, 120, 0, "zsh")
        }],
    );
    let script = format!(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; state="$dir/new-pane-count"
printf 'pane=%s args=%s\n' "$ZELLIJ_PANE_ID" "$*" >> "$log"
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
if [ "$1" = "list-sessions" ]; then printf 'rimz-test [Created 1s ago]\n'; exit 0; fi
case " $* " in
  *" --name rimz:dump_topology "*)
    count=$(cat "$state" 2>/dev/null || printf 0)
    now=$(perl -MTime::HiRes=time -e 'printf "%d\n", time()*1000')
    if [ "$count" -ge 2 ]; then
      printf '{{"session_name":"rimz-test","produced_at_ms":%s,"focused_pane":7,"panes":[{{"id":9,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"rimz-sidebar","pane_x":0,"pane_columns":30}},{{"id":7,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"zsh","pane_x":30,"pane_columns":90}}]}}\n' "$now" > "{cache}"
    else
      printf '{{"session_name":"rimz-test","produced_at_ms":%s,"focused_pane":7,"panes":[{{"id":7,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"zsh","pane_x":0,"pane_columns":90}},{{"id":8,"is_plugin":false,"tab_position":1,"tab_viewed":true,"title":"rimz-sidebar","pane_x":90,"pane_columns":30}}]}}\n' "$now" > "{cache}"
    fi
    exit 0 ;;
  *" action list-panes --all --json "*)
    count=$(cat "$state" 2>/dev/null || printf 0)
    if [ "$count" -ge 2 ]; then printf '[{{"id":9,"is_plugin":false,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":0,"pane_columns":30}},{{"id":7,"is_plugin":false,"tab_id":1,"tab_position":1,"title":"zsh","pane_x":30,"pane_columns":90}}]\n';
    elif [ "$count" -ge 1 ]; then printf '[{{"id":7,"is_plugin":false,"tab_id":1,"tab_position":1,"title":"zsh","pane_x":0,"pane_columns":90}},{{"id":8,"is_plugin":false,"tab_id":1,"tab_position":1,"title":"rimz-sidebar","pane_x":90,"pane_columns":30}}]\n';
    else printf '[{{"id":7,"is_plugin":false,"tab_id":1,"tab_position":1,"title":"zsh","pane_x":0,"pane_columns":120}}]\n'; fi
    exit 0 ;;
  *" action new-pane "*) count=$(cat "$state" 2>/dev/null || printf 0); printf '%s\n' "$((count + 1))" > "$state"; printf 'terminal_7\n'; exit 0 ;;
esac
exit 0
"#,
        cache = room.runtime.lane_path("pane-topology.json").display(),
    );
    let (temp, shim) = zellij_shim(&script);
    if let Err(err) = room.backend(&shim).add_sidebar_to_tab(
        &room.sidebar_options(120),
        1,
        &[],
        &HashSet::from([1]),
    ) {
        panic!("retry add: {err}\n{}", shim_log(&temp));
    }
    let log = shim_log(&temp);
    let adds: Vec<_> = log
        .lines()
        .filter(|line| line.contains(" action new-pane "))
        .collect();
    assert_eq!(adds.len(), 2, "first misdock must retry:\n{log}");
    assert!(
        adds.iter().all(|line| line.contains("new-pane --tab-id 1")
            && line.contains("--borderless true")
            && !line.contains("--near-current-pane")
            && !line.contains("--direction")),
        "{log}"
    );
    assert!(
        !log.contains("action go-to-tab") && !log.contains("action focus-pane-id"),
        "stable tab targeting must not mutate global focus:\n{log}"
    );
    assert!(
        log.contains("close-pane --pane-id terminal_8"),
        "topology-proven failed add is cleaned:\n{log}"
    );
    assert!(
        !log.contains("close-pane --pane-id terminal_7"),
        "cross-talk hint must stay open:\n{log}"
    );
}

#[cfg(unix)]
#[test]
fn commands_classify_session_not_found_for_zero_and_nonzero_exit() {
    for (name, script) in [
        (
            "zero",
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
printf '\033[32;1mrimz-other\033[m [Created 6m ago]\n'
printf "Session 'missing-room' not found. The following sessions are active:\n" >&2
exit 0
"#,
        ),
        (
            "nonzero",
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
printf "Session 'missing-room' not found. The following sessions are active:\n" >&2
printf '\033[32;1mrimz-other\033[m [Created 6m ago]\n' >&2
exit 1
"#,
        ),
    ] {
        let (_temp, shim) = zellij_shim(script);
        let err = ZellijBackend::with_program_for_test(&shim)
            .list_tabs("missing-room")
            .expect_err(name);
        assert!(
            matches!(err, crate::mux::MuxErr::SessionNotFound { ref session } if session == "missing-room"),
            "{name}: {err}"
        );
        assert!(!err.to_string().contains("rimz-other"), "{name}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn list_tabs_retries_a_parsed_empty_listing() {
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; count_file="$dir/list-tabs-count"
printf '%s\n' "$*" >> "$log"
count=$(cat "$count_file" 2>/dev/null || printf 0); count=$((count + 1)); printf '%s\n' "$count" > "$count_file"
if [ "$count" -eq 1 ]; then printf '[]\n'; else printf '[{"tab_id":0,"name":"main"}]\n'; fi
"#,
    );

    let tabs = ZellijBackend::with_program_for_test(&shim)
        .list_tabs("room")
        .expect("retry empty listing");

    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].name, "main");
    let log = shim_log(&temp);
    assert_eq!(command_count(&log, "action list-tabs --json --panes"), 2);
}

#[cfg(unix)]
#[test]
fn open_tab_finds_topology_id_without_stdout() {
    assert_open_tab_reply(
        "",
        false,
        &[("work", 2)],
        &[("work", 2), ("work", 7)],
        Some(7),
    );
}

#[cfg(unix)]
#[test]
fn open_tab_ignores_a_foreign_stdout_id() {
    assert_open_tab_reply(
        "2",
        false,
        &[("work", 2)],
        &[("work", 2), ("work", 7)],
        Some(7),
    );
}

#[cfg(unix)]
#[test]
fn open_tab_retries_a_foreign_list_reply() {
    assert_open_tab_reply(
        "7",
        true,
        &[("work", 2)],
        &[("work", 2), ("work", 7)],
        Some(7),
    );
}

#[cfg(unix)]
#[test]
fn open_tab_finds_a_new_tab_on_a_reused_id() {
    assert_open_tab_reply("", false, &[("old", 7)], &[("work", 7)], Some(7));
}

#[cfg(unix)]
#[test]
fn open_tab_rejects_ambiguous_new_namesakes() {
    assert_open_tab_reply(
        "",
        false,
        &[("work", 2)],
        &[("work", 2), ("work", 7), ("work", 8)],
        None,
    );
}

#[cfg(unix)]
fn assert_open_tab_reply(
    reply: &str,
    foreign_listing: bool,
    before: &[(&str, u64)],
    after: &[(&str, u64)],
    expected: Option<u64>,
) {
    let listing = |tabs: &[(&str, u64)]| {
        serde_json::json!(
            tabs.iter()
                .map(|(name, tab_id)| serde_json::json!({
                    "name": name,
                    "tab_id": tab_id,
                    "selectable_tiled_panes_count": 1,
                }))
                .collect::<Vec<_>>()
        )
        .to_string()
    };
    let (before, after) = (listing(before), listing(after));
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action new-tab "*) touch "$dir/opened"; printf '%s\n' '{reply}' ;;
  *" action list-tabs "*)
    if {foreign_listing} && [ ! -f "$dir/listed" ]; then touch "$dir/listed"; printf '1\n'; exit 0; fi
    if [ -f "$dir/opened" ]; then printf '%s\n' '{after}'; else printf '%s\n' '{before}'; fi ;;
  *" action list-panes "*) printf '[]\n' ;;
esac
"#,
    ));
    let result = room.backend(&shim).open_tab(&TabOptions {
        env: Default::default(),
        title: "work".into(),
        panes: LayoutPanes {
            columns: vec![LayoutColumn {
                panes: vec![PaneCmd {
                    argv: vec!["sleep".into(), "600".into()],
                    name: None,
                }],
                stacked: false,
            }],
            focused_pane: 0,
        },
        focus: true,
        after: None,
        sidebar: room.sidebar_options(120),
    });
    if let Some(tab_id) = expected {
        assert!(result.is_ok(), "{result:?}");
        let owners = tab_owner::read(&room.runtime, "rimz-test");
        assert_eq!(owners.keys().copied().collect::<Vec<_>>(), vec![tab_id]);
    } else {
        let error = result.expect_err("ambiguous new tabs");
        assert!(error.to_string().contains("ambiguous"), "{error}");
    }
    let log = shim_log(&temp);
    assert!(!log.contains("action close-tab"), "{log}");
    assert_eq!(command_count(&log, "action new-tab "), 1, "{log}");
}

#[cfg(unix)]
#[test]
fn new_tab_keeps_layout_until_panes_materialize() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; tab="$dir/tab-created"; layout_ref="$dir/layout-path"; count_file="$dir/list-tabs-count"
printf '%s\n' "$*" >> "$log"
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
case " $* " in
  *" action new-tab "*) while [ "$#" -gt 0 ]; do if [ "$1" = "--layout" ]; then shift; printf '%s' "$1" > "$layout_ref"; fi; shift; done; : > "$tab"; printf '7\n'; exit 0 ;;
  *" action list-tabs "*)
    count=$(cat "$count_file" 2>/dev/null || printf 0); count=$((count + 1)); printf '%s\n' "$count" > "$count_file"
    printf '[{"tab_id":0,"name":"main","selectable_tiled_panes_count":1}'
    if [ -f "$tab" ]; then panes=0; layout=$(cat "$layout_ref" 2>/dev/null || true); if [ "$count" -ge 3 ]; then if [ -n "$layout" ] && [ -f "$layout" ]; then panes=2; else printf 'layout-missing-before-materialized\n' >> "$log"; fi; fi; printf ',{"name":"work","tab_id":7,"selectable_tiled_panes_count":%s}' "$panes"; fi
    printf ']\n'; exit 0 ;;
esac
exit 0
"#,
    );
    room.backend(&shim)
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "work".to_owned(),
            panes: LayoutPanes {
                columns: vec![LayoutColumn {
                    panes: vec![PaneCmd {
                        argv: vec!["sleep".to_owned(), "600".to_owned()],
                        name: None,
                    }],
                    stacked: false,
                }],
                focused_pane: 0,
            },
            focus: true,
            after: None,
            sidebar: room.sidebar_options(120),
        })
        .expect("open tab");
    let log = shim_log(&temp);
    assert!(
        command_count(&log, "action list-tabs --json --panes") >= 3,
        "{log}"
    );
    assert!(!log.contains("layout-missing-before-materialized"), "{log}");
    assert!(!log.contains("query-tab-names"), "{log}");
    assert_eq!(command_count(&log, "action new-tab "), 1, "{log}");
}

#[cfg(unix)]
#[test]
fn unconfirmed_tab_is_closed_by_id_without_closing_an_existing_namesake() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); tab="$dir/tab-created"
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action new-tab "*) touch "$tab"; printf '7\n' ;;
  *" action list-tabs "*)
    printf '[{"name":"work","tab_id":2,"selectable_tiled_panes_count":1}'
    if [ -f "$tab" ]; then printf ',{"name":"work","tab_id":7,"selectable_tiled_panes_count":0}'; fi
    printf ']\n' ;;
esac
"#,
    );
    let error = room
        .backend(&shim)
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "work".into(),
            panes: LayoutPanes {
                columns: vec![LayoutColumn {
                    panes: vec![PaneCmd {
                        argv: vec!["sleep".into(), "600".into()],
                        name: None,
                    }],
                    stacked: false,
                }],
                focused_pane: 0,
            },
            focus: true,
            after: None,
            sidebar: room.sidebar_options(120),
        })
        .expect_err("unmaterialized tab");
    assert!(error.to_string().contains("did not materialize"), "{error}");
    let log = shim_log(&temp);
    assert_eq!(command_count(&log, "action new-tab "), 1, "{log}");
    assert_eq!(
        command_count(&log, "action close-tab --tab-id 7"),
        1,
        "{log}"
    );
    assert!(!log.contains("action close-tab --tab-id 2"), "{log}");
}

#[cfg(unix)]
#[test]
fn tab_of_a_pane_is_closed_by_its_stable_id() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.45.1\n'; exit 0; fi
case " $* " in
  *" action list-panes "*)
    printf '[{"id":3,"is_plugin":false,"tab_id":2,"tab_position":0},{"id":7,"is_plugin":false,"tab_id":5,"tab_position":1}]\n' ;;
esac
"#,
    );
    let pane = PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_7");
    MuxBackend::close_tab_of_pane(&room.backend(&shim), "work", &pane).unwrap();
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "action close-tab --tab-id 5"),
        1,
        "{log}"
    );
    assert_eq!(command_count(&log, "close-pane"), 0, "{log}");
    assert_eq!(command_count(&log, "--tab-id 1"), 0, "{log}");
}

#[cfg(unix)]
#[test]
fn open_tab_moves_by_tab_id_on_zellij_044() {
    assert_open_tab_move_confirmation("0.44.3", true);
}

#[cfg(unix)]
#[test]
fn open_tab_stops_after_first_unconfirmed_move() {
    assert_open_tab_move_confirmation("0.45.0", false);
}

#[cfg(unix)]
#[test]
fn open_tab_moves_by_tab_id_on_zellij_045() {
    assert_open_tab_move_confirmation("0.45.0", true);
}

#[cfg(unix)]
fn assert_open_tab_move_confirmation(version: &str, move_confirms: bool) {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
case " $* " in
  *" action move-tab "*) printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log" ;;
  *) printf '%s\n' "$*" >> "$dir/zellij.log" ;;
esac
case " $* " in
  *" action new-tab "*) touch "$dir/opened"; printf '45\n' ;;
  *" action move-tab "*)
    position=$(cat "$dir/position" 2>/dev/null || printf 3)
    printf '%s' "$((position - 1))" > "$dir/position" ;;
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 work\n' ;;
  *" action list-tabs "*)
    printf '[{{"tab_id":0,"name":"main","selectable_tiled_panes_count":1}},{{"tab_id":1,"name":"two","selectable_tiled_panes_count":1}},{{"tab_id":2,"name":"three","selectable_tiled_panes_count":1}}'
    if [ -f "$dir/opened" ]; then printf ',{{"tab_id":45,"name":"new","selectable_tiled_panes_count":1}}'; fi
    printf ']\n' ;;
  *" action list-panes "*)
    position=3
    if {move_confirms}; then position=$(cat "$dir/position" 2>/dev/null || printf 3); fi
    printf '[{{"id":7,"tab_id":42,"tab_position":0,"pane_columns":120,"pane_x":0}},{{"id":8,"tab_id":45,"tab_position":%s,"pane_columns":120,"pane_x":0}}]\n' "$position" ;;
esac
exit 0
"#,
    ));
    room.backend(&shim)
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "new".to_owned(),
            panes: LayoutPanes {
                columns: vec![LayoutColumn {
                    panes: vec![PaneCmd {
                        argv: vec!["sleep".to_owned(), "600".to_owned()],
                        name: None,
                    }],
                    stacked: false,
                }],
                focused_pane: 0,
            },
            focus: version == "0.44.3",
            after: Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_7")),
            sidebar: room.sidebar_options(120),
        })
        .expect("tab opens even when placement fails");
    let log = shim_log(&temp);
    let actions = log
        .lines()
        .skip_while(|line| !line.contains("action move-tab"))
        .collect::<Vec<_>>();
    let attempts = usize::try_from(FOCUS_RESTORE_ATTEMPTS).unwrap();
    let move_tab = "--session rimz-test action move-tab left --tab-id 45 | pane=";
    let list = "--session rimz-test action list-panes --all --json";
    let mut expected = vec![];
    if move_confirms {
        expected.extend([move_tab, list].repeat(2));
    } else {
        expected.push(move_tab);
        expected.extend(std::iter::repeat_n(list, attempts));
    }
    assert_eq!(actions, expected, "{log}");
    assert!(
        !log.contains("focus-pane-id") && !log.contains("list-clients"),
        "{log}"
    );
}

#[cfg(unix)]
#[test]
fn open_tab_moves_confirmed_tab_when_another_tab_appends_last() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.45.0\n'; exit 0; fi
case " $* " in
  *" action move-tab "*) printf '%s | pane=%s\n' "$*" "$ZELLIJ_PANE_ID" >> "$dir/zellij.log" ;;
  *) printf '%s\n' "$*" >> "$dir/zellij.log" ;;
esac
case " $* " in
  *" action new-tab "*) touch "$dir/opened"; printf '45\n' ;;
  *" action move-tab left --tab-id 45 "*)
    pos=$(cat "$dir/pos45" 2>/dev/null || printf 2)
    printf '%s' "$((pos - 1))" > "$dir/pos45" ;;
  *" action move-tab left --tab-id 46 "*)
    pos=$(cat "$dir/pos46" 2>/dev/null || printf 3)
    printf '%s' "$((pos - 1))" > "$dir/pos46" ;;
  *" action list-tabs "*)
    printf '[{"tab_id":42,"name":"main","selectable_tiled_panes_count":1},{"tab_id":43,"name":"two","selectable_tiled_panes_count":1}'
    if [ -f "$dir/opened" ]; then
      printf ',{"tab_id":45,"name":"new","selectable_tiled_panes_count":1},{"tab_id":46,"name":"racer","selectable_tiled_panes_count":1}'
    fi
    printf ']\n' ;;
  *" action list-panes "*)
    pos45=$(cat "$dir/pos45" 2>/dev/null || printf 2)
    pos46=$(cat "$dir/pos46" 2>/dev/null || printf 3)
    printf '[{"id":7,"tab_id":42,"tab_position":0,"pane_columns":120,"pane_x":0},{"id":8,"tab_id":45,"tab_position":%s,"pane_columns":120,"pane_x":0},{"id":9,"tab_id":46,"tab_position":%s,"pane_columns":120,"pane_x":0}]\n' "$pos45" "$pos46" ;;
esac
exit 0
"#,
    );
    room.backend(&shim)
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "new".to_owned(),
            panes: LayoutPanes {
                columns: vec![LayoutColumn {
                    panes: vec![PaneCmd {
                        argv: vec!["sleep".to_owned(), "600".to_owned()],
                        name: None,
                    }],
                    stacked: false,
                }],
                focused_pane: 0,
            },
            focus: false,
            after: Some(PaneId::from_parts(crate::MuxName::Zellij, "terminal_7")),
            sidebar: room.sidebar_options(120),
        })
        .expect("open tab with racing appended tab");
    let log = shim_log(&temp);
    let move_tabs = log
        .lines()
        .filter(|line| line.contains("action move-tab"))
        .collect::<Vec<_>>();
    assert_eq!(
        move_tabs,
        vec!["--session rimz-test action move-tab left --tab-id 45 | pane="],
        "expected only confirmed tab 45 to move once:\n{log}"
    );
    assert!(
        !log.contains("--tab-id 46"),
        "racing tab 46 must never be moved:\n{log}"
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("action list-tabs"))
            .count(),
        2,
        "move_new_tab_after should not re-query list-tabs:\n{log}"
    );
}

#[cfg(unix)]
#[test]
fn open_tab_restore_switches_tab_between_request_and_dispatch() {
    assert_open_tab_background("0.44.3");
}

#[cfg(unix)]
#[test]
fn open_tab_background_never_moves_client_on_zellij_045() {
    assert_open_tab_background("0.45.0");
}

#[cfg(unix)]
fn assert_open_tab_background(version: &str) {
    let room = TestRoom::new();
    let pane = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    room.write_cache(
        9_999_999_999_999,
        Some(7),
        None,
        vec![terminal_pane(7, 0, 120, 0, "zsh")],
    );
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0"); log="$dir/zellij.log"; tab="$dir/tab-created"
if [ "$1" = "--version" ]; then printf 'zellij VERSION\n'; exit 0; fi
printf '%s\n' "$*" >> "$log"
case " $* " in
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 zsh\n'; exit 0 ;;
  *" action list-panes --all --json "*) printf '[{"id":7,"is_plugin":false,"tab_position":0,"pane_columns":120,"pane_x":0,"title":"zsh"}]\n'; exit 0 ;;
  *" action list-tabs "*)
    if [ -f "$tab" ]; then printf '[{"tab_id":0,"name":"main","selectable_tiled_panes_count":1},{"tab_id":45,"name":"new","selectable_tiled_panes_count":1}]\n';
    else printf '[{"tab_id":0,"name":"main","selectable_tiled_panes_count":1}]\n'; fi
    exit 0 ;;
  *" action new-tab "*) : > "$tab"; printf '7\n'; exit 0 ;;
esac
exit 0
"#.replace("VERSION", version).as_str(),
    );

    room.backend(&shim)
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "new".to_owned(),
            panes: LayoutPanes {
                columns: vec![LayoutColumn {
                    panes: vec![PaneCmd {
                        argv: vec!["sleep".to_owned(), "600".to_owned()],
                        name: None,
                    }],
                    stacked: false,
                }],
                focused_pane: 0,
            },
            focus: false,
            after: None,
            sidebar: room.sidebar_options(120),
        })
        .expect("open unfocused tab");

    let log = shim_log(&temp);
    if version == "0.45.0" {
        assert!(
            log.lines()
                .any(|line| line.contains("action new-tab") && line.contains("--no-focus")),
            "{log}"
        );
        for forbidden in ["list-clients", "go-to-tab", "focus-pane-id"] {
            assert!(!log.contains(forbidden), "{log}");
        }
        return;
    }
    let request = log.rfind("action list-clients").expect("request sample");
    let switch = log
        .find("--session rimz-test action go-to-tab 1")
        .expect("tab switch");
    let dispatch = log
        .find("--session rimz-test action focus-pane-id terminal_7")
        .expect("focus dispatch");
    assert!(request < switch && switch < dispatch, "{log}");

    let anchor = crate::mux::focus_anchor::load(&room.runtime).expect("focus anchor");
    assert_eq!(
        anchor.state,
        crate::mux::focus_anchor::FocusIntentState::Applied
    );
    assert_eq!(anchor.pane_id, pane);
}

#[test]
fn runtime_dir_pins_full_zellij_env_surface() {
    let runtime = tempfile::TempDir::new().expect("runtime");
    let runtime = runtime.path().to_string_lossy().into_owned();
    let pinned = ZellijBackend::with_runtime_dir(&runtime).cmd();
    let keys = [
        "XDG_RUNTIME_DIR",
        "RIMZ_HOME",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "HOME",
        "TMPDIR",
    ];
    for key in keys {
        assert_eq!(pinned.env.get(key), Some(&runtime), "{key}");
    }
    assert_eq!(
        pinned.env.get("SHELL").map(String::as_str),
        Some("/bin/sh"),
        "with_runtime_dir must pin SHELL=/bin/sh",
    );
    assert!(
        pinned.env_remove.contains("ENV"),
        "with_runtime_dir must remove ENV",
    );
    let default = ZellijBackend::default().cmd();
    for key in keys {
        assert!(
            !default.env.contains_key(key),
            "production must inherit {key}"
        );
    }
    assert!(
        !default.env.contains_key("SHELL"),
        "production must inherit SHELL",
    );
    assert!(
        !default.env_remove.contains("ENV"),
        "production must inherit ENV",
    );
}

#[test]
fn version_parser_accepts_zellij_output_shapes() {
    assert_eq!(parse_version("zellij 0.41.2"), Some((0, 41, 2)));
    assert_eq!(parse_version("  zellij 1.2.3  \n"), Some((1, 2, 3)));
    assert_eq!(parse_version("zellij 0.44"), Some((0, 44, 0)));
    assert_eq!(parse_version("garbage"), None);
}

#[test]
fn version_serves_the_memoized_probe() {
    let backend = ZellijBackend::default();
    backend
        .version
        .set("zellij 9.9.9".to_owned())
        .expect("fresh cache");
    assert_eq!(backend.version().expect("cached version"), "zellij 9.9.9");
}

#[test]
fn early_attach_drop_hazard_ends_at_zellij_046() {
    for (version, hazard) in [
        ("zellij 0.45.1", true),
        ("zellij 0.46.0", false),
        ("zellij 0.47.0", false),
        ("unparsable", false),
    ] {
        let backend = ZellijBackend::default();
        backend.version.set(version.to_owned()).unwrap();
        assert_eq!(backend.attach_may_drop_early(), hazard, "{version}");
    }
    assert!(!crate::mux::tmux::TmuxBackend::default().attach_may_drop_early());
}

#[test]
fn bars_link_background_plugin_default_starts_at_zellij_046() {
    for (version, uses_bars) in [
        ("zellij 0.44.2", false),
        ("zellij 0.45.1", false),
        ("zellij 0.46.0", true),
        ("zellij 0.46.1", true),
        ("unparsable", false),
    ] {
        let backend = ZellijBackend::default();
        backend.version.set(version.to_owned()).unwrap();
        assert_eq!(backend.uses_bars_link_plugin(), uses_bars, "{version}");
        assert_eq!(
            backend.default_background_plugins(),
            if uses_bars {
                background_plugins::DefaultBackgroundPlugins::BarsLink
            } else {
                background_plugins::DefaultBackgroundPlugins::Link
            },
            "{version}"
        );
    }
}

#[test]
fn detached_tab_zero_focus_workaround_starts_at_zellij_046() {
    for (version, focused_first) in [
        ("zellij 0.44.2", false),
        ("zellij 0.45.1", false),
        ("zellij 0.46.0", true),
        ("zellij 0.46.1", true),
        ("unparsable", false),
    ] {
        let backend = ZellijBackend::default();
        backend.version.set(version.to_owned()).unwrap();
        assert_eq!(
            backend.births_focused_tab_first(),
            focused_first,
            "{version}"
        );
    }
}

#[test]
fn client_scoped_plugins_gate_starts_at_zellij_046() {
    for (version, unloads) in [
        ("zellij 0.44.2", false),
        ("zellij 0.45.1", false),
        ("zellij 0.46.0", true),
        ("zellij 0.46.1", true),
        ("unparsable", false),
    ] {
        let backend = ZellijBackend::default();
        backend.version.set(version.to_owned()).unwrap();
        assert_eq!(
            backend.unloads_plugins_without_clients(),
            unloads,
            "{version}"
        );
    }
}

#[cfg(unix)]
#[test]
fn detached_cached_topology_falls_back_to_authoritative_listing_only_on_zellij_046() {
    let shim_body = |version: &str, clients_row: &str| {
        format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" list-sessions "*) printf 'rimz-test [Created 0s ago]\n' ;;
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    {clients_row}
    ;;
  *" action list-panes "*)
    printf '[{{"id":1,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"sh","pane_columns":90,"pane_x":30}}]\n' ;;
esac
exit 0
"#
        )
    };

    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(&shim_body("0.46.1", ""));
    let backend = room.backend(&shim);
    let listing = backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            min_topology_produced_at_ms: None,
            consistency: PaneReadConsistency::Cached,
            command_timeout: Some(Duration::from_millis(100)),
        })
        .expect("detached 0.46+ room must list panes without cached plugin topology");
    assert!(listing.authoritative);
    assert_eq!(listing.panes.len(), 1);
    let log = shim_log(&temp);
    assert!(
        !log.contains("rimz:dump_topology"),
        "detached 0.46+ fallback should not send a futile topology dump pipe:\n{log}"
    );

    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(&shim_body("0.45.1", ""));
    let backend = room.backend(&shim);
    let err = backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            min_topology_produced_at_ms: None,
            consistency: PaneReadConsistency::Cached,
            command_timeout: Some(Duration::from_millis(80)),
        })
        .expect_err("pre-0.46 silent plugin must keep reporting unavailable topology");
    assert!(
        err.to_string().contains("Zellij topology unavailable"),
        "{err}"
    );
    assert!(shim_log(&temp).contains("rimz:dump_topology"));

    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(&shim_body("0.46.1", "printf '2 terminal_1 sh\\n'"));
    let backend = room.backend(&shim);
    let err = backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            min_topology_produced_at_ms: None,
            consistency: PaneReadConsistency::Cached,
            command_timeout: Some(Duration::from_millis(80)),
        })
        .expect_err("attached 0.46+ room must not mask a silent presence plugin");
    assert!(
        err.to_string().contains("Zellij topology unavailable"),
        "{err}"
    );
    assert!(shim_log(&temp).contains("rimz:dump_topology"));
}

#[cfg(unix)]
#[test]
fn detached_birth_and_reentry_skip_duplicate_presence_pipe_only_on_zellij_046() {
    use crate::mux::zellij::pane_topology::read_presence_desired;

    let make_shim = |version: &str, clients_line: &str| {
        zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" list-sessions "*) printf 'rimz-test [Created 0s ago]\n' ;;
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    {clients_line}
    ;;
  *" action list-panes "*)
    printf '[{{"id":0,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"rimz-sidebar","pane_columns":30,"pane_x":0}},{{"id":1,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"sh","pane_columns":90,"pane_x":30}}]\n' ;;
esac
exit 0
"#
        ))
    };

    let room = TestRoom::new();
    let (temp, shim) = make_shim("0.46.1", "");
    let backend = room.backend(&shim);
    let sidebar = room.sidebar_options(120);
    backend
        .create_session_with_sidebar(&sidebar, &[])
        .expect("0.46.1 birth");
    let desired = read_presence_desired(&room.runtime).expect("birth records desired identity");
    assert_eq!(desired.build, presence_plugin_build());
    let log = shim_log(&temp);
    assert!(
        !log.contains("rimz_presence_boot"),
        "0.46.1 detached birth with load_plugins must not pipe a duplicate presence plugin:\n{log}"
    );
    let presence_opts = crate::mux::PresencePluginOptions::from_config(
        &sidebar.session_name,
        &sidebar.workspace_id,
        ensure_presence_plugin_artifact().expect("embedded presence wasm"),
        backend
            .state_paths_for_workspace(room.workspace_id.clone())
            .unwrap()
            .room_bin,
        &crate::config::MachineConfig::default(),
        &sidebar.project_root,
    );
    backend
        .ensure_presence_plugin_for(&presence_opts)
        .expect("matching detached re-entry");
    let log = shim_log(&temp);
    assert!(
        !log.contains("rimz_presence_boot"),
        "0.46.1 detached re-entry with matching desired identity must not pipe a duplicate:\n{log}"
    );

    let plain_room = TestRoom::new();
    let (plain_temp, plain_shim) = make_shim("0.46.1", "");
    let plain_backend = plain_room.backend(&plain_shim);
    let plain_opts = crate::mux::PresencePluginOptions::from_config(
        "rimz-test",
        &plain_room.workspace_id,
        ensure_presence_plugin_artifact().expect("embedded presence wasm"),
        plain_backend
            .state_paths_for_workspace(plain_room.workspace_id.clone())
            .unwrap()
            .room_bin,
        &crate::config::MachineConfig::default(),
        plain_room.project_root.path(),
    );
    plain_backend
        .ensure_presence_plugin_for(&plain_opts)
        .expect("plain detached load");
    assert_eq!(
        shim_log(&plain_temp).matches("rimz_presence_boot").count(),
        1,
        "plain detached session without birth desired identity must still pipe once"
    );

    let (attached_temp, attached_shim) = make_shim("0.46.1", "printf '2 terminal_1 sh\\n'");
    let attached_backend = room.backend(&attached_shim);
    attached_backend
        .ensure_presence_plugin_for(&presence_opts)
        .expect("attached re-entry");
    assert_eq!(
        shim_log(&attached_temp)
            .matches("rimz_presence_boot")
            .count(),
        1,
        "attached 0.46.1 re-entry must still pipe to the live instance"
    );

    let legacy_room = TestRoom::new();
    let (legacy_temp, legacy_shim) = make_shim("0.45.1", "");
    legacy_room
        .backend(&legacy_shim)
        .create_session_with_sidebar(&legacy_room.sidebar_options(120), &[])
        .expect("0.45.1 birth");
    assert!(
        shim_log(&legacy_temp).contains("rimz_presence_boot"),
        "pre-0.46 detached birth must keep its boot pipe"
    );
}

#[cfg(unix)]
#[test]
fn stale_non_empty_cached_clients_drop_only_on_zellij_046() {
    use super::pane_topology::{TopologyClientView, ZellijPaneId};

    let make_shim = |version: &str| {
        zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
exit 1
"#
        ))
    };
    let non_empty_clients = TopologyClients {
        human_clients: None,
        viewed_panes: None,
        views: vec![TopologyClientView {
            client_id: 2,
            pane_id: ZellijPaneId::Terminal(7),
        }],
    };
    let empty_clients = TopologyClients {
        human_clients: Some(0),
        viewed_panes: Some(Vec::new()),
        views: Vec::new(),
    };
    let now_ms = unix_now_ms();
    let stale_clients_ms =
        now_ms.saturating_sub(super::CLIENT_SCOPED_CACHED_CLIENTS_FRESH.as_millis() as u64 + 1_000);

    let room = TestRoom::new();
    room.write_cache(
        stale_clients_ms,
        Some(7),
        Some(non_empty_clients.clone()),
        vec![terminal_pane(7, 0, 100, 0, "zsh")],
    );
    let (_temp, shim) = make_shim("0.46.1");
    let listing = room
        .backend(&shim)
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::Cached,
            ..Default::default()
        })
        .expect("stale-clients 0.46 cache still serves panes");
    assert_eq!(listing.panes.len(), 1);
    assert!(
        listing.client_view.is_none(),
        "0.46+ must drop stale non-empty cached clients so full detach resolves: {:?}",
        listing.client_view
    );
    assert!(listing.session_focus.is_none());

    let room = TestRoom::new();
    room.write_cache(
        now_ms,
        None,
        Some(non_empty_clients.clone()),
        vec![terminal_pane(7, 0, 100, 0, "zsh")],
    );
    let (fresh_temp, fresh_shim) = make_shim("0.46.1");
    let fresh_listing = room
        .backend(&fresh_shim)
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::Cached,
            ..Default::default()
        })
        .expect("fresh 0.46 cache serves panes and clients");
    assert_eq!(
        fresh_listing
            .client_view
            .expect("fresh cache keeps pushed clients")
            .presence
            .human_clients,
        1
    );
    assert!(
        shim_log(&fresh_temp).is_empty(),
        "fresh non-empty cache must not even probe zellij --version:\n{}",
        shim_log(&fresh_temp)
    );

    let room = TestRoom::new();
    room.write_cache(
        stale_clients_ms,
        None,
        Some(empty_clients),
        vec![terminal_pane(7, 0, 100, 0, "zsh")],
    );
    let (empty_temp, empty_shim) = make_shim("0.46.1");
    let empty_listing = room
        .backend(&empty_shim)
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::Cached,
            ..Default::default()
        })
        .expect("empty cached clients stay readable when list-clients fails");
    assert_eq!(
        empty_listing
            .client_view
            .expect("empty clients remain cached on probe failure")
            .presence
            .human_clients,
        0
    );
    assert_eq!(
        command_count(&shim_log(&empty_temp), "action list-clients"),
        1
    );

    let room = TestRoom::new();
    room.write_cache(
        stale_clients_ms,
        None,
        Some(non_empty_clients),
        vec![terminal_pane(7, 0, 100, 0, "zsh")],
    );
    let (_legacy_temp, legacy_shim) = make_shim("0.45.1");
    let legacy_listing = room
        .backend(&legacy_shim)
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::Cached,
            ..Default::default()
        })
        .expect("0.45.1 cache keeps non-empty clients");
    assert_eq!(
        legacy_listing
            .client_view
            .expect("pre-0.46 must keep pushed clients within PRESENCE_STAMP_FRESH")
            .presence
            .human_clients,
        1
    );
}

#[cfg(unix)]
#[test]
fn detached_046_fresh_cache_older_than_revalidation_window_reads_authoritative_roster() {
    use super::pane_topology::{TopologyClientView, ZellijPaneId};

    let make_shim = |version: &str, client_row: &str, panes_json: &str| {
        zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" list-sessions "*) printf 'rimz-test [Created 0s ago]\n' ;;
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    {client_row}
    ;;
  *" action list-panes --all --json "*)
    printf '%s\n' '{panes_json}'
    ;;
esac
exit 0
"#
        ))
    };
    let non_empty_clients = TopologyClients {
        human_clients: None,
        viewed_panes: None,
        views: vec![TopologyClientView {
            client_id: 2,
            pane_id: ZellijPaneId::Terminal(7),
        }],
    };
    let empty_clients = TopologyClients {
        human_clients: Some(0),
        viewed_panes: Some(Vec::new()),
        views: Vec::new(),
    };
    let now_ms = unix_now_ms();
    let revalidation_ms =
        now_ms.saturating_sub(super::CLIENT_SCOPED_CACHED_CLIENTS_FRESH.as_millis() as u64 + 1_000);
    let live_panes_json = r#"[{"id":7,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"zsh","pane_columns":60,"pane_x":0},{"id":8,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"detached-new","pane_columns":60,"pane_x":60}]"#;

    for (label, cached_clients) in [
        ("non-empty clients", Some(non_empty_clients.clone())),
        ("empty clients", Some(empty_clients)),
        ("no clients", None),
    ] {
        let room = TestRoom::new();
        room.write_cache(
            revalidation_ms,
            Some(7),
            cached_clients,
            vec![terminal_pane(7, 0, 100, 0, "zsh")],
        );
        let (temp, shim) = make_shim("0.46.1", "", live_panes_json);
        let listing = room
            .backend(&shim)
            .list_panes(PaneListOptions {
                session_name: Some("rimz-test".to_owned()),
                runtime_paths: Some(room.runtime.clone()),
                workspace_id: Some(room.workspace_id.clone()),
                consistency: PaneReadConsistency::Cached,
                ..Default::default()
            })
            .expect("detached 0.46 cached read falls back to live panes");
        assert!(
            listing.authoritative,
            "{label}: detached 0.46 read must return authoritative listing"
        );
        let pane_ids: Vec<&str> = listing.panes.iter().map(|p| p.pane_id.as_str()).collect();
        assert_eq!(
            pane_ids,
            vec!["zellij:terminal_7", "zellij:terminal_8"],
            "{label}: must include pane added while detached"
        );
        assert_eq!(
            listing
                .client_view
                .as_ref()
                .map(|view| view.presence.human_clients),
            Some(0),
            "{label}: carries the single list-clients read so caller does not repeat it"
        );
        let log = shim_log(&temp);
        assert_eq!(
            command_count(&log, "action list-clients"),
            1,
            "{label}:\n{log}"
        );
        assert_eq!(
            command_count(&log, "action list-panes --all --json"),
            1,
            "{label}:\n{log}"
        );
    }

    let room = TestRoom::new();
    room.write_cache(
        revalidation_ms,
        Some(7),
        Some(non_empty_clients.clone()),
        vec![terminal_pane(7, 0, 100, 0, "zsh")],
    );
    let (attached_temp, attached_shim) =
        make_shim("0.46.1", "printf '2 terminal_7 zsh\\n'", live_panes_json);
    let attached_listing = room
        .backend(&attached_shim)
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::Cached,
            ..Default::default()
        })
        .expect("attached 0.46 cached read keeps cached panes");
    assert!(!attached_listing.authoritative);
    assert_eq!(attached_listing.panes.len(), 1);
    assert_eq!(
        attached_listing
            .client_view
            .as_ref()
            .map(|view| view.presence.human_clients),
        Some(1)
    );
    let attached_log = shim_log(&attached_temp);
    assert_eq!(
        command_count(&attached_log, "action list-clients"),
        1,
        "{attached_log}"
    );
    assert_eq!(
        command_count(&attached_log, "action list-panes --all --json"),
        0,
        "attached 0.46 read must keep cached panes:\n{attached_log}"
    );

    let room = TestRoom::new();
    room.write_cache(
        revalidation_ms,
        Some(7),
        Some(non_empty_clients),
        vec![terminal_pane(7, 0, 100, 0, "zsh")],
    );
    let (legacy_temp, legacy_shim) = make_shim("0.45.1", "", live_panes_json);
    let legacy_listing = room
        .backend(&legacy_shim)
        .list_panes(PaneListOptions {
            session_name: Some("rimz-test".to_owned()),
            runtime_paths: Some(room.runtime.clone()),
            workspace_id: Some(room.workspace_id.clone()),
            consistency: PaneReadConsistency::Cached,
            ..Default::default()
        })
        .expect("0.45.1 keeps cached roster");
    assert!(!legacy_listing.authoritative);
    assert_eq!(legacy_listing.panes.len(), 1);
    let legacy_log = shim_log(&legacy_temp);
    assert_eq!(
        command_count(&legacy_log, "action list-clients"),
        0,
        "{legacy_log}"
    );
    assert_eq!(
        command_count(&legacy_log, "action list-panes --all --json"),
        0,
        "{legacy_log}"
    );
}

#[cfg(unix)]
#[test]
fn birth_on_zellij_046_leads_daemon_tab_via_detached_move_tab() {
    for (version, expect_focused_first) in [("0.45.1", false), ("0.46.1", true)] {
        let room = TestRoom::new();
        let (temp, shim) = zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" attach --create-background "*)
    prev=""
    for arg in "$@"; do
      if [ "$prev" = "--default-layout" ]; then cp "$arg" "$dir/birth-layout.kdl"; fi
      prev="$arg"
    done
    ;;
  *" list-sessions "*) printf 'rimz-test [Created 0s ago]\n' ;;
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n' ;;
  *" action list-panes "*)
    printf '[{{"id":0,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"rimz-sidebar","pane_columns":30,"pane_x":0}},{{"id":1,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"sh","pane_columns":90,"pane_x":30}},{{"id":2,"tab_id":1,"tab_position":1,"tab_name":"dashboard","title":"rimz-sidebar","pane_columns":30,"pane_x":0}}]\n' ;;
  *" action move-tab "*) touch "$dir/moved" ;;
  *" action list-tabs "*)
    if [ -f "$dir/moved" ]; then
      printf '[{{"tab_id":1,"position":0,"name":"dashboard","selectable_tiled_panes_count":1}},{{"tab_id":0,"position":1,"name":"Tab #1","selectable_tiled_panes_count":2}}]\n'
    else
      printf '[{{"tab_id":0,"position":0,"name":"Tab #1","selectable_tiled_panes_count":2}},{{"tab_id":1,"position":1,"name":"dashboard","selectable_tiled_panes_count":1}}]\n'
    fi ;;
esac
exit 0
"#,
        ));
        let dashboard = crate::mux::DaemonView {
            name: "dashboard".to_owned(),
            panes: vec![crate::mux::HostPane {
                argv: vec!["/usr/bin/rimz".to_owned(), "stats".to_owned()],
                cwd: room.project_root.path().to_path_buf(),
            }],
            lead: true,
        };
        let backend = room.backend(&shim);
        backend
            .create_session_with_sidebar(&room.sidebar_options(120), &[dashboard])
            .expect("session birth succeeds");
        let layout = std::fs::read_to_string(temp.path().join("birth-layout.kdl"))
            .expect("captured birth layout");
        let work_at = layout.find("    tab focus=true").expect("working tab");
        let daemon_at = layout
            .find(r#"tab name="dashboard""#)
            .expect("dashboard tab");
        let log = shim_log(&temp);
        if expect_focused_first {
            assert!(
                work_at < daemon_at,
                "0.46+ birth must place focused tab before dashboard:\n{layout}"
            );
            assert!(
                log.contains("--session rimz-test action move-tab left --tab-id 1"),
                "0.46+ birth must move dashboard left to position 0 while detached:\n{log}"
            );
        } else {
            assert!(
                daemon_at < work_at,
                "pre-0.46 birth must keep dashboard first:\n{layout}"
            );
            assert!(
                !log.contains("action move-tab"),
                "pre-0.46 birth must not invoke move-tab:\n{log}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn birth_waits_through_empty_listings_before_recording_owners_and_leading_daemon() {
    use crate::mux::zellij::pane_topology::read_presence_desired;

    for (version, is_046) in [("0.45.1", false), ("0.46.1", true)] {
        let room = TestRoom::new();
        let (temp, shim) = zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" list-sessions "*) printf 'rimz-test [Created 0s ago]\n' ;;
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n' ;;
  *" action list-panes "*)
    n=$(($(cat "$dir/list-panes-count" 2>/dev/null || echo 0) + 1))
    echo "$n" > "$dir/list-panes-count"
    if [ "$n" -le 7 ]; then
      exit 0
    fi
    if [ "$n" -eq 8 ]; then
      printf '[]\n'
      exit 0
    fi
    printf '[{{"id":0,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"rimz-sidebar","pane_columns":30,"pane_x":0}},{{"id":1,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"sh","pane_columns":90,"pane_x":30}},{{"id":2,"tab_id":1,"tab_position":1,"tab_name":"dashboard","title":"rimz-sidebar","pane_columns":30,"pane_x":0}},{{"id":3,"tab_id":1,"tab_position":1,"tab_name":"dashboard","title":"rimz daemon content","pane_columns":90,"pane_x":30}}]\n' ;;
  *" action move-tab "*) touch "$dir/moved" ;;
  *" action list-tabs "*)
    n=$(cat "$dir/list-panes-count" 2>/dev/null || echo 0)
    if [ "$n" -lt 9 ]; then
      exit 0
    fi
    if [ -f "$dir/moved" ]; then
      printf '[{{"tab_id":1,"position":0,"name":"dashboard","selectable_tiled_panes_count":2}},{{"tab_id":0,"position":1,"name":"Tab #1","selectable_tiled_panes_count":2}}]\n'
    else
      printf '[{{"tab_id":0,"position":0,"name":"Tab #1","selectable_tiled_panes_count":2}},{{"tab_id":1,"position":1,"name":"dashboard","selectable_tiled_panes_count":2}}]\n'
    fi ;;
esac
exit 0
"#
        ));
        let dashboard = crate::mux::DaemonView {
            name: "dashboard".to_owned(),
            panes: vec![crate::mux::HostPane {
                argv: vec!["/usr/bin/rimz".to_owned(), "stats".to_owned()],
                cwd: room.project_root.path().to_path_buf(),
            }],
            lead: true,
        };
        let backend = room.backend(&shim);
        let sidebar = room.sidebar_options(120);
        backend
            .create_session_with_sidebar(&sidebar, &[dashboard])
            .unwrap_or_else(|err| {
                panic!("zellij {version} birth must wait for ready listing: {err}")
            });

        let log = shim_log(&temp);
        assert!(
            command_count(&log, LIST_PANES) >= 9,
            "zellij {version}: birth must wait past empty and [] listings:\n{log}"
        );
        let owners = super::tab_owner::read(&room.runtime, "rimz-test");
        let daemon_owner = owners.get(&1).unwrap_or_else(|| {
            panic!("zellij {version}: dashboard owner must be recorded: {owners:?}")
        });
        assert_eq!(daemon_owner.base, "dashboard");
        assert_eq!(
            daemon_owner.founders,
            vec![PaneId::from_parts(crate::MuxName::Zellij, "terminal_3")]
        );
        if is_046 {
            let desired =
                read_presence_desired(&room.runtime).expect("0.46 birth records desired identity");
            assert_eq!(desired.build, presence_plugin_build());
            assert!(
                log.contains("--session rimz-test action move-tab left --tab-id 1"),
                "0.46 birth must move dashboard to position 0 after layout materializes:\n{log}"
            );
            assert!(
                !log.contains("rimz_presence_boot"),
                "0.46 birth with load_plugins must not pipe a duplicate presence plugin:\n{log}"
            );
            let presence_opts = crate::mux::PresencePluginOptions::from_config(
                &sidebar.session_name,
                &sidebar.workspace_id,
                ensure_presence_plugin_artifact().expect("embedded presence wasm"),
                backend
                    .state_paths_for_workspace(room.workspace_id.clone())
                    .unwrap()
                    .room_bin,
                &crate::config::MachineConfig::default(),
                &sidebar.project_root,
            );
            backend
                .ensure_presence_plugin_for(&presence_opts)
                .expect("follow-up load_presence");
            assert!(
                !shim_log(&temp).contains("rimz_presence_boot"),
                "follow-up load_presence after 0.46 birth must not pipe a duplicate:\n{}",
                shim_log(&temp)
            );
        } else {
            assert!(
                log.contains("rimz_presence_boot"),
                "0.45 birth must keep its boot pipe:\n{log}"
            );
            assert!(
                !log.contains("action move-tab"),
                "0.45 birth must not invoke move-tab:\n{log}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn birth_clears_inherited_topology_and_desired_presence_across_versions_and_missing_config() {
    use super::pane_topology::{
        PresenceDesired, read_pane_topology_cache, read_presence_desired, write_presence_desired,
    };

    let make_shim = |version: &str| {
        zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" list-sessions "*) printf 'rimz-test [Created 0s ago]\n' ;;
  *" action list-clients "*) printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n' ;;
  *" action list-panes "*)
    printf '[{{"id":0,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"rimz-sidebar","pane_columns":30,"pane_x":0}},{{"id":1,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"sh","pane_columns":90,"pane_x":30}}]\n' ;;
esac
exit 0
"#
        ))
    };

    for (version, is_046) in [("0.45.1", false), ("0.46.1", true)] {
        let room = TestRoom::new();
        room.write_cache(
            unix_now_ms(),
            Some(99),
            None,
            vec![terminal_pane(99, 0, 100, 0, "dead-server-pane")],
        );
        write_presence_desired(
            &room.runtime,
            &PresenceDesired {
                build: "dead-incarnation-build".to_owned(),
                config: "dead-incarnation-config".to_owned(),
                recorded_at_ms: 1,
            },
        )
        .unwrap();
        let (temp, shim) = make_shim(version);
        let backend = room.backend(&shim);
        let sidebar = room.sidebar_options(120);
        backend
            .create_session_with_sidebar(&sidebar, &[])
            .expect("session rebirth succeeds");

        assert!(
            read_pane_topology_cache(&room.runtime, "rimz-test").is_none(),
            "zellij {version}: birth must clear dead incarnation's pane-topology.json"
        );
        let desired =
            read_presence_desired(&room.runtime).expect("birth writes new presence-desired.json");
        assert_eq!(desired.build, presence_plugin_build());
        assert_ne!(desired.config, "dead-incarnation-config");

        let log = shim_log(&temp);
        if is_046 {
            assert!(
                !log.contains("rimz_presence_boot"),
                "0.46 birth with load_plugins must not pipe a duplicate:\n{log}"
            );
            let listing = backend
                .list_panes(PaneListOptions {
                    session_name: Some("rimz-test".to_owned()),
                    runtime_paths: Some(room.runtime.clone()),
                    workspace_id: Some(room.workspace_id.clone()),
                    consistency: PaneReadConsistency::Cached,
                    ..Default::default()
                })
                .expect("post-rebirth detached cached read lists new server panes");
            let pane_ids: Vec<&str> = listing.panes.iter().map(|p| p.pane_id.as_str()).collect();
            assert_eq!(pane_ids, vec!["zellij:terminal_0", "zellij:terminal_1"]);
        } else {
            assert!(
                log.contains("rimz_presence_boot"),
                "0.45 birth must keep its boot pipe:\n{log}"
            );
        }
    }

    let room = TestRoom::new();
    let (temp, shim) = make_shim("0.46.1");
    let backend = room.backend(&shim);
    let mut sidebar = room.sidebar_options(120);
    sidebar.extra_env.insert(
        "ZELLIJ_CONFIG_FILE".to_owned(),
        temp.path()
            .join("missing-zellij-config.kdl")
            .display()
            .to_string(),
    );
    let presence_opts = crate::mux::PresencePluginOptions::from_config(
        &sidebar.session_name,
        &sidebar.workspace_id,
        ensure_presence_plugin_artifact().expect("embedded presence wasm"),
        backend
            .state_paths_for_workspace(room.workspace_id.clone())
            .unwrap()
            .room_bin,
        &crate::config::MachineConfig::default(),
        &sidebar.project_root,
    );
    backend.record_presence_desired(&presence_opts);
    room.write_cache(
        unix_now_ms(),
        Some(99),
        None,
        vec![terminal_pane(99, 0, 100, 0, "dead-server-pane")],
    );

    backend
        .create_session_with_sidebar(&sidebar, &[])
        .expect("0.46 rebirth without load_plugins succeeds");

    assert!(
        read_pane_topology_cache(&room.runtime, "rimz-test").is_none(),
        "0.46 rebirth without load_plugins must clear dead pane-topology.json"
    );
    let log = shim_log(&temp);
    assert_eq!(
        command_count(&log, "rimz_presence_boot"),
        1,
        "0.46 rebirth without load_plugins must fire boot pipe instead of deferring on inherited presence-desired.json:\n{log}"
    );
    backend
        .ensure_presence_plugin_for(&presence_opts)
        .expect("follow-up load_presence defers after boot pipe");
    assert_eq!(
        command_count(&shim_log(&temp), "rimz_presence_boot"),
        1,
        "follow-up load_presence must not pipe a second copy:\n{}",
        shim_log(&temp)
    );
}

#[test]
fn zellij_session_options_respect_defaults_overrides_and_order() {
    use crate::config::{ZellijClipboard, ZellijForceClose};
    use ZellijOptionValue::{Bool, Int, Word};

    let pairs = |config: &ZellijConfig| {
        zellij_session_options(config)
            .into_iter()
            .map(|option| (option.key, option.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pairs(&ZellijConfig::default()),
        vec![
            ("auto_layout", Bool(false)),
            ("stacked_resize", Bool(true)),
            ("stacked_pane_list", Bool(false)),
            ("serialize_pane_viewport", Bool(false)),
            ("mouse_click_through", Bool(true)),
            ("focus_follows_mouse", Bool(false)),
            ("session_serialization", Bool(false)),
            ("disable_session_metadata", Bool(true)),
        ]
    );
    let configured = ZellijConfig {
        mouse_mode: Some(true),
        mouse_click_through: false,
        focus_follows_mouse: true,
        session_serialization: true,
        disable_session_metadata: false,
        advanced_mouse_actions: Some(true),
        mouse_hover_effects: Some(false),
        pane_frames: Some(true),
        on_force_close: Some(ZellijForceClose::Quit),
        scroll_buffer_size: Some(200_000),
        show_startup_tips: Some(true),
        show_release_notes: Some(false),
        copy_clipboard: Some(ZellijClipboard::Primary),
        copy_on_select: Some(false),
        support_kitty_keyboard_protocol: Some(true),
        osc8_hyperlinks: Some(false),
    };
    assert_eq!(
        pairs(&configured),
        vec![
            ("auto_layout", Bool(false)),
            ("stacked_resize", Bool(true)),
            ("stacked_pane_list", Bool(false)),
            ("serialize_pane_viewport", Bool(false)),
            ("mouse_click_through", Bool(false)),
            ("focus_follows_mouse", Bool(true)),
            ("session_serialization", Bool(true)),
            ("disable_session_metadata", Bool(false)),
            ("advanced_mouse_actions", Bool(true)),
            ("mouse_hover_effects", Bool(false)),
            ("pane_frames", Bool(true)),
            ("on_force_close", Word("quit")),
            ("scroll_buffer_size", Int(200_000)),
            ("show_startup_tips", Bool(true)),
            ("show_release_notes", Bool(false)),
            ("copy_clipboard", Word("primary")),
            ("copy_on_select", Bool(false)),
            ("support_kitty_keyboard_protocol", Bool(true)),
            ("osc8_hyperlinks", Bool(false)),
        ]
    );
}

#[test]
fn zellij_client_options_never_enable_xor_booleans() {
    for mouse_mode in [None, Some(true), Some(false)] {
        for kitty in [None, Some(true), Some(false)] {
            let config = ZellijConfig {
                mouse_mode,
                support_kitty_keyboard_protocol: kitty,
                pane_frames: Some(true),
                focus_follows_mouse: true,
                session_serialization: true,
                ..ZellijConfig::default()
            };
            let args = zellij_client_options_args(&config);
            let mut expected = expected_option_map("--default-mode=locked");
            if mouse_mode == Some(false) {
                expected.insert("--mouse-mode", "false");
            }
            if let Some(value) = kitty {
                expected.insert(
                    "--support-kitty-keyboard-protocol",
                    if value { "true" } else { "false" },
                );
            }
            assert_eq!(option_map(&args), expected);
            for pair in args.chunks_exact(2) {
                if pair[1] == "true" {
                    assert_eq!(pair[0], "--support-kitty-keyboard-protocol");
                }
            }
        }
    }
}

#[cfg(unix)]
fn counting_action_shim(answer: &str) -> (tempfile::TempDir, ZellijBackend) {
    let (temp, shim) = zellij_shim(&format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
n=$(($(cat "$dir/runs" 2>/dev/null || echo 0) + 1))
echo "$n" > "$dir/runs"
{answer}
"#
    ));
    let backend =
        ZellijBackend::with_program_and_runtime_for_test(&shim, runtime_dir_beside_shim(&temp));
    (temp, backend)
}

#[cfg(unix)]
fn action_runs(temp: &tempfile::TempDir) -> u32 {
    std::fs::read_to_string(temp.path().join("runs"))
        .expect("shim run count")
        .trim()
        .parse()
        .expect("numeric run count")
}

#[cfg(unix)]
fn pinned(temp: &tempfile::TempDir, spec: CommandSpec) -> CommandSpec {
    spec.env(
        "ZELLIJ_SOCKET_DIR",
        temp.path().join("sock").to_string_lossy(),
    )
}

#[cfg(unix)]
fn leave_session_socket(temp: &tempfile::TempDir, session: &str) {
    let socket = socket::spec_socket_path(&pinned(temp, CommandSpec::new("zellij")), session);
    std::fs::create_dir_all(socket.parent().expect("socket dir")).expect("socket dir");
    std::fs::write(socket, "").expect("socket entry");
}

#[cfg(unix)]
#[test]
fn a_spec_socket_path_follows_the_commands_own_environment() {
    let spec = CommandSpec::new("zellij")
        .env("XDG_RUNTIME_DIR", "/x")
        .env("TMPDIR", "/t");
    let set = spec.clone().env("ZELLIJ_SOCKET_DIR", "/s");
    assert_eq!(
        socket::spec_socket_path(&set, "room"),
        Path::new("/s/contract_version_1/room")
    );
    let removed = spec.env_remove("ZELLIJ_SOCKET_DIR");
    let xdg_home = if cfg!(target_os = "linux") {
        "/x/zellij/contract_version_1/room"
    } else {
        "/t"
    };
    assert!(socket::spec_socket_path(&removed, "room").starts_with(xdg_home));
    let no_xdg = CommandSpec::new("zellij")
        .env("TMPDIR", "/t")
        .env_remove("ZELLIJ_SOCKET_DIR")
        .env_remove("XDG_RUNTIME_DIR");
    assert!(
        socket::spec_socket_path(&no_xdg, "room").starts_with("/t"),
        "falls to the command's TMPDIR"
    );
}

#[cfg(unix)]
#[test]
fn a_rerun_that_outlasts_the_deadline_reports_the_callers_bound() {
    let (temp, backend) = counting_action_shim(&format!(
        "if [ \"$n\" -lt 2 ]; then {REFUSE}; fi; exec sleep 30"
    ));
    leave_session_socket(&temp, "rimz-test");

    let err = pinned(&temp, backend.zellij_action("rimz-test"))
        .arg("new-pane")
        .run_with_timeout(Duration::from_secs(1))
        .expect_err("the rerun hangs");

    assert!(
        matches!(err, MuxErr::Timeout { timeout, .. } if timeout == Duration::from_secs(1)),
        "{err:?}"
    );
    assert_eq!(action_runs(&temp), 2);
}

#[cfg(unix)]
const REFUSE: &str = "printf 'There is no active session!\\n' >&2; exit 1";

#[cfg(unix)]
#[test]
fn a_refusal_of_a_live_session_is_rerun_until_the_action_lands() {
    let (temp, backend) = counting_action_shim(&format!(
        "if [ \"$n\" -lt 3 ]; then {REFUSE}; fi; printf 'done\\n'"
    ));
    leave_session_socket(&temp, "rimz-test");

    let output = pinned(&temp, backend.zellij_action("rimz-test"))
        .arg("new-pane")
        .run()
        .expect("the refusal clears");

    assert_eq!(output.stdout, b"done\n");
    assert_eq!(action_runs(&temp), 3);
}

#[cfg(unix)]
#[test]
fn a_refusal_that_never_clears_stops_at_its_bound() {
    let (temp, backend) = counting_action_shim(REFUSE);
    leave_session_socket(&temp, "rimz-test");

    let err = pinned(&temp, backend.zellij_action("rimz-test"))
        .arg("new-pane")
        .run()
        .expect_err("the refusal stands");

    assert!(matches!(err, MuxErr::Command { .. }), "{err:?}");
    assert_eq!(action_runs(&temp), 1 + PREDISPATCH_REFUSAL_RERUNS);
}

#[cfg(unix)]
#[test]
fn an_absent_session_and_an_unrelated_failure_are_answered_once() {
    let (temp, backend) = counting_action_shim(REFUSE);
    let err = pinned(&temp, backend.zellij_action("rimz-test"))
        .arg("new-pane")
        .run()
        .expect_err("absent session");
    assert!(
        matches!(&err, MuxErr::Command { stderr, .. } if stderr.contains("no active session")),
        "{err:?}"
    );
    assert_eq!(action_runs(&temp), 1);

    leave_session_socket(&temp, "rimz-other");
    pinned(&temp, backend.zellij_action("rimz-test"))
        .arg("new-pane")
        .run()
        .expect_err("absent session beside a live one");
    assert_eq!(action_runs(&temp), 2);

    let (temp, backend) = counting_action_shim("printf 'pane not found\\n' >&2; exit 1");
    leave_session_socket(&temp, "rimz-test");
    pinned(&temp, backend.zellij_action("rimz-test"))
        .arg("close-pane")
        .run()
        .expect_err("unrelated failure");
    assert_eq!(action_runs(&temp), 1);

    let (temp, backend) = counting_action_shim("printf 'There is no active session!\\n' >&2");
    leave_session_socket(&temp, "rimz-test");
    pinned(&temp, backend.zellij_action("rimz-test"))
        .arg("list-panes")
        .run()
        .expect("exit 0");
    assert_eq!(action_runs(&temp), 1);
}

#[cfg(unix)]
fn planned_resume_tab(label: &str, panes: usize) -> crate::mux::ResumeTab {
    crate::mux::ResumeTab {
        label: label.to_owned(),
        cwd: std::path::PathBuf::from("/tmp"),
        env: Default::default(),
        layout: LayoutPanes {
            columns: vec![LayoutColumn {
                panes: vec![
                    PaneCmd {
                        argv: vec!["sh".to_owned()],
                        name: None,
                    };
                    panes
                ],
                stacked: false,
            }],
            focused_pane: 0,
        },
    }
}

#[cfg(unix)]
#[test]
fn resume_confirmation_counts_work_panes_per_live_tab() {
    use crate::mux::{ResumeTabShape, ResumeTabUnconfirmed, confirm_resume_tab_shapes};

    let theme = crate::config::ThemeConfig::default();
    let glyph = format!(
        " {}",
        crate::theme::unicode_glyph(crate::config::GlyphRole::StatusWorking)
    );
    let panes: Vec<backend::RawListedPane> = serde_json::from_str(&format!(
        r##"[
  {{"id":1,"tab_id":10,"tab_name":"#seeded","title":"rimz-sidebar"}},
  {{"id":2,"tab_id":10,"tab_name":"#seeded","title":"claude"}},
  {{"id":3,"tab_id":10,"tab_name":"#seeded","title":"codex"}},
  {{"id":4,"tab_id":10,"tab_name":"#seeded","title":"gone","exited":true}},
  {{"id":5,"tab_id":10,"tab_name":"#seeded","title":"float","is_floating":true}},
  {{"id":0,"tab_id":10,"tab_name":"#seeded","is_plugin":true}},
  {{"id":6,"tab_id":11,"tab_name":"#thin{glyph}","title":"rimz-sidebar"}},
  {{"id":7,"tab_id":11,"tab_name":"#thin{glyph}","title":"claude"}}
]"##
    ))
    .expect("listing");
    let live = backend::live_tab_shapes(&panes, &theme);
    assert_eq!(
        live,
        [
            ResumeTabShape {
                name: "#seeded".to_owned(),
                panes: 2
            },
            ResumeTabShape {
                name: "#thin".to_owned(),
                panes: 1
            },
        ]
    );
    let planned =
        [("#seeded", 2), ("#absent", 1), ("#seeded", 2), ("#thin", 2)].map(|(name, panes)| {
            ResumeTabShape {
                name: name.to_owned(),
                panes,
            }
        });
    assert_eq!(
        confirm_resume_tab_shapes(&planned, &live),
        [
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
            Err(ResumeTabUnconfirmed::Absent),
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
            Err(ResumeTabUnconfirmed::ShortOfPanes {
                found: 1,
                planned: 2
            }),
        ]
    );
}

#[cfg(unix)]
#[test]
fn resume_confirmation_waits_for_panes_and_fails_every_tab_on_a_dead_listing() {
    use crate::mux::ResumeTabUnconfirmed;

    let (temp, shim) = zellij_shim(
        r##"#!/bin/sh
dir=$(dirname "$0"); printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-panes --all --json "*)
    if [ -e "$dir/listed" ]; then
      printf '[{"id":1,"tab_id":10,"tab_name":"#seeded","title":"claude"},{"id":2,"tab_id":10,"tab_name":"#seeded","title":"codex"}]\n'
    else
      : > "$dir/listed"
      printf '[{"id":1,"tab_id":10,"tab_name":"#seeded","title":"claude"}]\n'
    fi
    exit 0 ;;
esac
exit 1
"##,
    );
    assert_eq!(
        ZellijBackend::with_program_for_test(&shim)
            .confirm_resume_tabs("rimz-test", &[planned_resume_tab("#seeded", 2)]),
        [Ok(())]
    );
    assert_eq!(command_count(&shim_log(&temp), LIST_PANES), 2);

    let (_temp, shim) = zellij_shim("#!/bin/sh\necho 'no server' >&2; exit 1\n");
    let outcomes = ZellijBackend::with_program_for_test(&shim).confirm_resume_tabs(
        "rimz-test",
        &[
            planned_resume_tab("#seeded", 2),
            planned_resume_tab("#thin", 1),
        ],
    );
    assert!(
        matches!(
            outcomes[..],
            [
                Err(ResumeTabUnconfirmed::Unlisted(_)),
                Err(ResumeTabUnconfirmed::Unlisted(_))
            ]
        ),
        "{outcomes:?}"
    );

    let (_temp, shim) = zellij_shim("#!/bin/sh\nexec sleep 60\n");
    let started = std::time::Instant::now();
    let outcomes = ZellijBackend::with_program_for_test(&shim)
        .confirm_resume_tabs("rimz-test", &[planned_resume_tab("#seeded", 2)]);
    assert!(matches!(
        outcomes[..],
        [Err(ResumeTabUnconfirmed::Unlisted(_))]
    ));
    assert!(
        started.elapsed() < NEW_TAB_MATERIALIZE_WINDOW + std::time::Duration::from_secs(5),
        "a stalled listing must share the confirmation deadline: {:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[test]
fn resume_confirmation_keeps_last_observation_when_its_deadline_expires() {
    use crate::mux::ResumeTabUnconfirmed;

    let (_temp, shim) = zellij_shim(
        r##"#!/bin/sh
dir=$(dirname "$0")
if [ -e "$dir/listed" ]; then exec sleep 60; fi
: > "$dir/listed"
printf '[{"id":1,"tab_id":10,"tab_name":"#seeded","title":"claude"}]\n'
"##,
    );
    assert_eq!(
        ZellijBackend::with_program_for_test(&shim).confirm_resume_tabs(
            "rimz-test",
            &[
                planned_resume_tab("#seeded", 1),
                planned_resume_tab("#absent", 1),
            ],
        ),
        [Ok(()), Err(ResumeTabUnconfirmed::Absent)]
    );
}

#[test]
fn confirm_resume_tab_shapes_confirms_namesakes_all_or_nothing() {
    use crate::mux::{ResumeTabShape, ResumeTabUnconfirmed, confirm_resume_tab_shapes};

    let shapes = |entries: &[(&str, usize)]| -> Vec<ResumeTabShape> {
        entries
            .iter()
            .map(|&(name, panes)| ResumeTabShape {
                name: name.to_owned(),
                panes,
            })
            .collect()
    };

    struct Case<'a> {
        label: &'a str,
        planned: &'a [(&'a str, usize)],
        live: &'a [(&'a str, usize)],
        expected: Vec<std::result::Result<(), ResumeTabUnconfirmed>>,
    }

    let cases = [
        Case {
            label: "N plans and N live namesakes all confirm",
            planned: &[("coder", 1), ("coder", 1), ("coder", 1)],
            live: &[("coder", 1), ("coder", 1), ("coder", 1)],
            expected: vec![Ok(()), Ok(()), Ok(())],
        },
        Case {
            label: "N plans and N-1 live confirm none of the namesake group while unrelated singleton confirms",
            planned: &[("coder", 1), ("#other", 1), ("coder", 1)],
            live: &[("coder", 1), ("#other", 1)],
            expected: vec![
                Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                    opened: 1,
                    planned: 2,
                }),
                Ok(()),
                Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                    opened: 1,
                    planned: 2,
                }),
            ],
        },
        Case {
            label: "N plans and zero live namesakes report zero opened whole",
            planned: &[("coder", 1), ("coder", 1)],
            live: &[],
            expected: vec![
                Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                    opened: 0,
                    planned: 2,
                }),
                Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                    opened: 0,
                    planned: 2,
                }),
            ],
        },
        Case {
            label: "a namesake live tab with no surviving work pane does not count as opened whole",
            planned: &[("coder", 1), ("coder", 1)],
            live: &[("coder", 0), ("coder", 1)],
            expected: vec![
                Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                    opened: 1,
                    planned: 2,
                }),
                Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                    opened: 1,
                    planned: 2,
                }),
            ],
        },
        Case {
            label: "singletons keep Absent and ShortOfPanes unchanged",
            planned: &[("#ok", 2), ("#absent", 1), ("#thin", 2)],
            live: &[("#ok", 2), ("#thin", 1)],
            expected: vec![
                Ok(()),
                Err(ResumeTabUnconfirmed::Absent),
                Err(ResumeTabUnconfirmed::ShortOfPanes {
                    found: 1,
                    planned: 2,
                }),
            ],
        },
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|case| {
            (
                case.label,
                confirm_resume_tab_shapes(&shapes(case.planned), &shapes(case.live)),
            )
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|case| (case.label, case.expected.clone()))
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(
        ResumeTabUnconfirmed::IncompleteNamesakes {
            opened: 1,
            planned: 2,
        }
        .to_string(),
        "1 of 2 tabs of that name opened whole"
    );
}

#[cfg(unix)]
#[test]
fn zellij_cmd_resolves_per_frame_path_and_override() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let dir_a = temp.path().join("bin-a");
    let dir_b = temp.path().join("bin-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let zellij_a = dir_a.join("zellij");
    let zellij_b = dir_b.join("zellij");
    let custom = dir_b.join("custom-zellij");
    for bin in [&zellij_a, &zellij_b, &custom] {
        std::fs::write(bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let first = crate::utils::env::with_frame(
        BTreeMap::from([("PATH".to_owned(), dir_a.display().to_string())]),
        temp.path().to_path_buf(),
        || ZellijBackend::default().cmd().program,
    );
    let second = crate::utils::env::with_frame(
        BTreeMap::from([("PATH".to_owned(), dir_b.display().to_string())]),
        temp.path().to_path_buf(),
        || ZellijBackend::default().cmd().program,
    );
    let third = crate::utils::env::with_frame(
        BTreeMap::from([
            ("PATH".to_owned(), dir_b.display().to_string()),
            ("RIMZ_ZELLIJ_BIN".to_owned(), "custom-zellij".to_owned()),
        ]),
        temp.path().to_path_buf(),
        || ZellijBackend::default().cmd().program,
    );

    assert_eq!(PathBuf::from(first), zellij_a);
    assert_eq!(PathBuf::from(second), zellij_b);
    assert_eq!(PathBuf::from(third), custom);
}

#[test]
fn presence_pipe_names_match_the_plugin_wire() {
    let wire = include_str!("../../../../rimz-presence-zellij/src/wire.rs");
    for (wire_const, host_value) in [
        ("DUMP_TOPOLOGY_PIPE", PRESENCE_TOPOLOGY_PIPE),
        ("RETIRE_PIPE", PRESENCE_RETIRE_PIPE),
        ("FOCUS_PANE_PIPE", PRESENCE_FOCUS_PANE_PIPE),
    ] {
        let needle = format!("pub const {wire_const}: &str = \"{host_value}\";");
        assert!(wire.contains(&needle), "missing {needle}");
    }
}

#[test]
fn session_option_words_are_bare_kdl_identifiers() {
    use crate::config::{ZellijClipboard, ZellijForceClose};

    let configs = [
        ZellijConfig::default(),
        ZellijConfig {
            on_force_close: Some(ZellijForceClose::Detach),
            copy_clipboard: Some(ZellijClipboard::System),
            ..ZellijConfig::default()
        },
        ZellijConfig {
            on_force_close: Some(ZellijForceClose::Quit),
            copy_clipboard: Some(ZellijClipboard::Primary),
            ..ZellijConfig::default()
        },
    ];
    let mut word_count = 0;
    for config in configs {
        for option in zellij_session_options(&config) {
            if let ZellijOptionValue::Word(word) = option.value {
                word_count += 1;
                assert!(!word.is_empty(), "{} must not be empty", option.key);
                assert!(
                    word.chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_'),
                    "{} has non-identifier word {word:?}",
                    option.key
                );
                let line = format!("{} {}\n", option.key, option.value.kdl());
                let doc: kdl::KdlDocument = line
                    .parse()
                    .unwrap_or_else(|err| panic!("invalid KDL {line:?}: {err}"));
                assert_eq!(
                    doc.nodes()[0]
                        .get(0)
                        .and_then(|entry| entry.value().as_string()),
                    Some(word),
                    "{line}"
                );
            }
        }
    }
    assert!(word_count >= 4);
}

#[cfg(unix)]
#[test]
fn tab_position_zero_goes_to_tab_one() {
    let (temp, shim) = support::logging_shim();
    let backend = ZellijBackend::with_program_for_test(&shim);
    backend.go_to_tab_position("room-a", 0).unwrap();
    backend.go_to_tab_position("room-a", 2).unwrap();
    let log = shim_log(&temp);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "--session room-a action go-to-tab 1",
            "--session room-a action go-to-tab 3",
        ]
    );
}

#[cfg(unix)]
#[test]
fn cached_topology_rereads_clients_after_the_wait_times_out() {
    let room = TestRoom::new();
    let (temp, shim) = zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.46.1\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" list-sessions "*) printf 'rimz-test [Created 0s ago]\n' ;;
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    if [ ! -f "$dir/listed-once" ]; then
      : > "$dir/listed-once"
      printf '2 terminal_1 sh\n'
    fi
    ;;
  *" action list-panes "*)
    printf '[{"id":1,"tab_id":0,"tab_position":0,"tab_name":"Tab #1","title":"sh","pane_columns":90,"pane_x":30}]\n'
    ;;
esac
exit 0
"#,
    );
    let backend = room.backend(&shim);
    let listing = backend.list_panes(PaneListOptions {
        session_name: Some("rimz-test".to_owned()),
        runtime_paths: Some(room.runtime.clone()),
        workspace_id: Some(room.workspace_id.clone()),
        min_topology_produced_at_ms: None,
        consistency: PaneReadConsistency::Cached,
        command_timeout: Some(Duration::from_secs(1)),
    });
    let log = shim_log(&temp);
    let listing = listing.unwrap_or_else(|err| {
        panic!(
            "detaching during topology wait must fall back to authoritative listing: {err}\n{log}"
        )
    });
    assert!(listing.authoritative);
    assert_eq!(listing.panes.len(), 1);
    assert!(log.contains("rimz:dump_topology"), "{log}");
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("action list-clients"))
            .count(),
        2,
        "{log}"
    );
}
