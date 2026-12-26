use super::*;

fn parse(input: &str) -> RemoteTarget {
    RemoteTarget::parse(input).expect("target parses")
}

fn attach_plan(
    target: &str,
    no_resume: bool,
    mux: Option<MuxName>,
    term: TermPlan,
    truecolor: bool,
) -> SshAttachPlan {
    SshAttachPlan {
        target: parse(target),
        lineage: "0123456789abcdef".to_owned(),
        supervised: true,
        force_version: false,
        resume: !no_resume,
        mux,
        term,
        truecolor,
        client_size: None,
    }
}

#[test]
fn target_grammar_accepts_supported_forms() {
    struct TargetCase {
        input: &'static str,
        destination: &'static str,
        host: &'static str,
        spec: RemoteSpec,
    }

    for case in [
        TargetCase {
            input: "dev-box:query-engine",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Auto("query-engine".to_owned()),
        },
        TargetCase {
            input: "dev-box:.agents",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Auto(".agents".to_owned()),
        },
        TargetCase {
            input: "dev-box:session:.agents",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Session(".agents".to_owned()),
        },
        TargetCase {
            input: "dev-box:~/code/query-engine",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Path("$HOME/code/query-engine".to_owned()),
        },
        TargetCase {
            input: "dev-box:~",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Path("$HOME".to_owned()),
        },
        TargetCase {
            input: "dev-box:/workspace/hello-world",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Path("/workspace/hello-world".to_owned()),
        },
        TargetCase {
            input: "dev-box:code/query-engine",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Path("code/query-engine".to_owned()),
        },
        TargetCase {
            input: "agent@1.1.1.1:/workspace/hello-world",
            destination: "agent@1.1.1.1",
            host: "1.1.1.1",
            spec: RemoteSpec::Path("/workspace/hello-world".to_owned()),
        },
        TargetCase {
            input: "dev-box:build@2",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Auto("build@2".to_owned()),
        },
        TargetCase {
            input: "dev-box:~/code/foo@v2",
            destination: "dev-box",
            host: "dev-box",
            spec: RemoteSpec::Path("$HOME/code/foo@v2".to_owned()),
        },
        TargetCase {
            input: "alice@corp.com@dev-box:query-engine",
            destination: "alice@corp.com@dev-box",
            host: "dev-box",
            spec: RemoteSpec::Auto("query-engine".to_owned()),
        },
        TargetCase {
            input: "user@[::1]:/srv/app",
            destination: "user@[::1]",
            host: "::1",
            spec: RemoteSpec::Path("/srv/app".to_owned()),
        },
        TargetCase {
            input: "[::1]:query-engine",
            destination: "[::1]",
            host: "::1",
            spec: RemoteSpec::Auto("query-engine".to_owned()),
        },
    ] {
        let target = parse(case.input);
        assert_eq!(
            target.ssh_destination().as_str(),
            case.destination,
            "{}",
            case.input
        );
        assert_eq!(target.host_display(), case.host, "{}", case.input);
        assert_eq!(target.spec, case.spec, "{}", case.input);
    }
}

#[test]
fn target_grammar_rejects_malformed_forms() {
    enum ErrorKind {
        Empty,
        MissingColon,
        EmptyTarget,
        EmptySession,
        EmptyHost,
        UnclosedBracket,
        TildeUser,
    }

    for (input, kind) in [
        ("", ErrorKind::Empty),
        ("dev-box", ErrorKind::MissingColon),
        ("dev-box:", ErrorKind::EmptyTarget),
        ("dev-box:session:", ErrorKind::EmptySession),
        (":query-engine", ErrorKind::EmptyHost),
        ("user@:", ErrorKind::EmptyHost),
        ("user@:query-engine", ErrorKind::EmptyHost),
        ("[::1:query-engine", ErrorKind::UnclosedBracket),
        ("dev-box:~alice", ErrorKind::TildeUser),
        ("dev-box:~alice/code", ErrorKind::TildeUser),
    ] {
        let err = RemoteTarget::parse(input).expect_err("target must fail");
        assert!(
            matches!(
                (kind, err),
                (ErrorKind::Empty, RemoteTargetError::Empty)
                    | (ErrorKind::MissingColon, RemoteTargetError::MissingColon(_))
                    | (ErrorKind::EmptyTarget, RemoteTargetError::EmptyTarget(_))
                    | (ErrorKind::EmptySession, RemoteTargetError::EmptySession(_))
                    | (ErrorKind::EmptyHost, RemoteTargetError::EmptyHost(_))
                    | (
                        ErrorKind::UnclosedBracket,
                        RemoteTargetError::UnclosedBracket(_)
                    )
                    | (ErrorKind::TildeUser, RemoteTargetError::TildeUser(_))
            ),
            "{input} returned wrong error"
        );
    }
}

#[test]
fn ssh_destination_grammar_accepts_supported_forms() {
    for (input, destination, host) in [
        ("dev-box", "dev-box", "dev-box"),
        ("alice@dev-box", "alice@dev-box", "dev-box"),
        (
            "alice@corp.com@dev-box",
            "alice@corp.com@dev-box",
            "dev-box",
        ),
        ("[::1]", "[::1]", "::1"),
        ("user@[::1]", "user@[::1]", "::1"),
    ] {
        let parsed = SshDestination::parse(input).expect("destination parses");
        assert_eq!(parsed.as_str(), destination, "{input}");
        assert_eq!(parsed.host_display(), host, "{input}");
    }
}

#[test]
fn ssh_destination_grammar_rejects_malformed_forms() {
    enum ErrorKind {
        Empty,
        EmptyHost,
        MissingColon,
        UnclosedBracket,
    }

    for (input, kind) in [
        ("", ErrorKind::Empty),
        ("user@", ErrorKind::EmptyHost),
        ("@", ErrorKind::EmptyHost),
        ("dev-box:room", ErrorKind::MissingColon),
        ("[::1", ErrorKind::UnclosedBracket),
    ] {
        let err = SshDestination::parse(input).expect_err("destination must fail");
        assert!(
            matches!(
                (kind, err),
                (ErrorKind::Empty, RemoteTargetError::Empty)
                    | (ErrorKind::EmptyHost, RemoteTargetError::EmptyHost(_))
                    | (ErrorKind::MissingColon, RemoteTargetError::MissingColon(_))
                    | (
                        ErrorKind::UnclosedBracket,
                        RemoteTargetError::UnclosedBracket(_)
                    )
            ),
            "{input} returned wrong error"
        );
    }
}

#[test]
fn quote_and_display_are_shell_safe() {
    assert_eq!(sh_quote("it's"), "'it'\\''s'");
    assert_eq!(sh_quote(""), "''");
    assert_eq!(quote_remote_path("$HOME"), "\"$HOME\"");
    assert_eq!(
        quote_remote_path("$HOME/code/query-engine"),
        "\"$HOME\"'/code/query-engine'"
    );
    assert_eq!(quote_remote_path("/abs path"), "'/abs path'");
    assert_eq!(
        quote_remote_path("code/query-engine"),
        "\"$HOME\"/'code/query-engine'"
    );

    let line = display_ssh_command(
        &attach_plan("dev-box:query-engine", false, None, TermPlan::Keep, false)
            .attach(SshAttempt::default()),
    );
    assert!(line.starts_with("ssh -o ServerAliveInterval=5"), "{line}");
    assert!(line.contains(" -t -- dev-box '"), "{line}");
    assert!(line.ends_with('\''), "{line}");

    let v6 = display_ssh_command(
        &attach_plan("[::1]:query-engine", false, None, TermPlan::Keep, false)
            .attach(SshAttempt::default()),
    );
    assert!(
        v6.contains(" -- '[::1]' "),
        "bracketed destinations quote against shell globbing: {v6}"
    );
}

#[test]
fn quote_remote_path_only_expands_whole_home_component() {
    assert_eq!(quote_remote_path("$HOME"), "\"$HOME\"");
    assert_eq!(quote_remote_path("$HOME/"), "\"$HOME\"'/'");
    assert_eq!(
        quote_remote_path("$HOME/code/query-engine"),
        "\"$HOME\"'/code/query-engine'"
    );
    assert_eq!(quote_remote_path("$HOMEBREW/x"), "\"$HOME\"/'$HOMEBREW/x'");
    assert_eq!(quote_remote_path("$HOME_DIR/x"), "\"$HOME\"/'$HOME_DIR/x'");

    let plan = attach_plan("dev-box:$HOMEBREW/x", false, None, TermPlan::Keep, false);
    let (preflight, path) = plan
        .path_preflight(Path::new("/tmp/rimz.sock"))
        .expect("path target has a preflight");
    assert_eq!(path, "$HOMEBREW/x");
    assert_eq!(
        preflight.args.last().map(String::as_str),
        Some("test -d \"$HOME\"/'$HOMEBREW/x'")
    );

    for (raw, expected) in [
        ("$HOME", "/home/u"),
        ("$HOME/code/query-engine", "/home/u/code/query-engine"),
        ("$HOMEBREW/x", "/home/u/$HOMEBREW/x"),
        ("$HOME_DIR/x", "/home/u/$HOME_DIR/x"),
    ] {
        let quoted = quote_remote_path(raw);
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s' {quoted}")])
            .env("HOME", "/home/u")
            .env("HOMEBREW", "/opt/homebrew")
            .env("HOME_DIR", "/var/other")
            .output()
            .expect("expand quoted path in /bin/sh");
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).expect("utf-8"),
            expected,
            "quoted form {quoted} for {raw}"
        );
    }
}

#[test]
fn master_spec_pins_supervised_lifecycle_and_has_no_remote_command() {
    let spec = attach_plan("dev-box:query-engine", false, None, TermPlan::Keep, false).master(
        Path::new("/tmp/rimz.sock"),
        ReconnectPolicy::default().master_connect_timeout,
    );

    assert_eq!(
        spec.args,
        [
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ConnectTimeout=5",
            "-o",
            "Compression=yes",
            "-M",
            "-N",
            "-o",
            "BatchMode=yes",
            "-o",
            "ControlPersist=no",
            "-o",
            "ConnectionAttempts=1",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ControlPath=/tmp/rimz.sock",
            "--",
            "dev-box",
        ]
    );
    assert!(!spec.args.iter().any(|arg| arg == "-t"));

    let subsecond = attach_plan("dev-box:query-engine", false, None, TermPlan::Keep, false)
        .master(Path::new("/tmp/rimz.sock"), Duration::from_millis(1));
    assert!(subsecond.args.iter().any(|arg| arg == "ConnectTimeout=1"));
}

#[test]
fn path_preflight_reuses_the_master_and_quotes_the_remote_path() {
    let plan = attach_plan(
        "dev-box:~/code/query engine",
        false,
        None,
        TermPlan::Keep,
        false,
    );
    let (spec, path) = plan
        .path_preflight(Path::new("/tmp/rimz.sock"))
        .expect("path target has a preflight");

    assert_eq!(
        spec.args,
        [
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ControlMaster=auto",
            "-o",
            "ControlPath=/tmp/rimz.sock",
            "-o",
            "ControlPersist=no",
            "--",
            "dev-box",
            "test -d \"$HOME\"'/code/query engine'",
        ]
    );
    assert_eq!(path, "$HOME/code/query engine");

    for target in ["dev-box:query-engine", "dev-box:session:query-engine"] {
        assert!(
            attach_plan(target, false, None, TermPlan::Keep, false)
                .path_preflight(Path::new("/tmp/rimz.sock"))
                .is_none()
        );
    }
}

#[test]
fn ssh_error_summary_uses_the_last_open_ssh_line() {
    assert_eq!(
        ssh_error_summary("debug noise\nssh: connect to host dev port 22: Connection refused\n"),
        Some("connect to host dev port 22: Connection refused".to_owned())
    );
    assert_eq!(
        ssh_error_summary("Permission denied (publickey).\n"),
        Some("Permission denied (publickey).".to_owned())
    );
    assert_eq!(
        ssh_error_summary("ssh: Could not resolve hostname dev: Name or service not known\n"),
        Some("Could not resolve hostname dev: Name or service not known".to_owned())
    );
    assert_eq!(ssh_error_summary("\n \n"), None);
    assert!(ssh_error_summary(&"x".repeat(100)).unwrap().ends_with('…'));
}

#[test]
fn attach_error_summary_filters_detach_noise_and_names_control_failures() {
    assert_eq!(
        attach_error_summary(
            "mux_client_request_session: read from master failed: Broken pipe\nConnection to dev-box closed.\n"
        ),
        Some("SSH control connection dropped".to_owned())
    );
    assert_eq!(
        attach_error_summary(
            "Control socket connect(/tmp/rimz.sock): Connection refused\nConnection to dev-box closed.\n"
        ),
        Some("SSH control connection dropped".to_owned())
    );
    assert_eq!(
        attach_error_summary(
            "ssh: Permission denied (publickey).\nConnection to dev-box closed.\n"
        ),
        Some("Permission denied (publickey).".to_owned())
    );
    assert_eq!(
        attach_error_summary("\nConnection to dev-box closed.\n"),
        None
    );
    assert_eq!(
        attach_error_summary("Shared connection to dev-box closed.\n"),
        None
    );
    assert_eq!(
        attach_error_summary("Connection to dev-box closed by remote host.\n"),
        None
    );
}

#[test]
fn attach_interruption_distinguishes_ctrl_c_from_transport_loss() {
    assert!(attach_interrupted(
        Some(SSH_TRANSPORT_EXIT),
        "Killed by signal 2.\nShared connection to dev-box closed.\n"
    ));
    assert!(!attach_interrupted(
        Some(SSH_TRANSPORT_EXIT),
        "Connection to dev-box closed by remote host.\n"
    ));
    assert!(!attach_interrupted(Some(130), "Killed by signal 2.\n"));
}

#[test]
fn term_plan_selects_keep_copy_or_downgrade() {
    for term in ["alacritty", "xterm-kitty", "xterm-ghostty"] {
        assert!(term_needs_terminfo_copy(term), "{term}");
    }
    for term in ["xterm-256color", "screen-256color", "tmux-256color"] {
        assert!(!term_needs_terminfo_copy(term), "{term}");
    }

    struct TermCase {
        term: Option<&'static str>,
        infocmp: Option<&'static str>,
        expected: TermPlan,
    }

    for case in [
        TermCase {
            term: None,
            infocmp: None,
            expected: TermPlan::Keep,
        },
        TermCase {
            term: Some(""),
            infocmp: None,
            expected: TermPlan::Keep,
        },
        TermCase {
            term: Some("xterm-256color"),
            infocmp: None,
            expected: TermPlan::Keep,
        },
        TermCase {
            term: Some("alacritty"),
            infocmp: Some("ALACRITTY|fake,"),
            expected: TermPlan::Copy {
                name: "alacritty".to_owned(),
                source: "ALACRITTY|fake,".to_owned(),
            },
        },
        TermCase {
            term: Some("xterm-kitty"),
            infocmp: None,
            expected: TermPlan::Downgrade,
        },
        TermCase {
            term: Some("xterm-ghostty"),
            infocmp: Some("  "),
            expected: TermPlan::Downgrade,
        },
    ] {
        assert_eq!(
            term_plan_from(case.term, |_| case.infocmp.map(ToOwned::to_owned)),
            case.expected
        );
    }
}

#[test]
fn ssh_attach_plan_compiles_session_path_flags_control_and_term() {
    struct SpecCase {
        name: &'static str,
        target: &'static str,
        no_resume: bool,
        mux: Option<MuxName>,
        term: TermPlan,
        truecolor: bool,
        control: Option<&'static Path>,
        destination_index: usize,
        snippet_contains: &'static [&'static str],
    }

    for case in [
        SpecCase {
            name: "session attach",
            target: "dev-box:session:query-engine",
            no_resume: false,
            mux: None,
            term: TermPlan::Keep,
            truecolor: false,
            control: None,
            destination_index: 10,
            snippet_contains: &[
                "command -v rimz",
                "rimz not found on dev-box",
                "rimz remote setup",
                "exit 127",
                "exec rimz attach --attach -- 'query-engine'",
            ],
        },
        SpecCase {
            name: "path start",
            target: "dev-box:~/code/query-engine",
            no_resume: false,
            mux: None,
            term: TermPlan::Keep,
            truecolor: false,
            control: None,
            destination_index: 10,
            snippet_contains: &[
                "test -d \"$HOME\"'/code/query-engine'",
                "remote path does not exist on dev-box: $HOME/code/query-engine",
                "exit 67",
                "exec rimz start --attach -- \"$HOME\"'/code/query-engine'",
            ],
        },
        SpecCase {
            name: "no resume and mux",
            target: "dev-box:session:query-engine",
            no_resume: true,
            mux: Some(MuxName::Tmux),
            term: TermPlan::Keep,
            truecolor: false,
            control: None,
            destination_index: 10,
            snippet_contains: &["exec rimz attach --attach --no-resume --mux tmux -- "],
        },
        SpecCase {
            name: "control master",
            target: "dev-box:query-engine",
            no_resume: false,
            mux: None,
            term: TermPlan::Keep,
            truecolor: false,
            control: Some(Path::new("/tmp/rimz.sock")),
            destination_index: 16,
            snippet_contains: &[
                "if test -d \"$HOME\"/'query-engine'; then exec rimz start --attach -- \"$HOME\"/'query-engine';",
                "else exec rimz attach --attach -- 'query-engine'; fi",
            ],
        },
        SpecCase {
            name: "term downgrade",
            target: "dev-box:session:query-engine",
            no_resume: false,
            mux: None,
            term: TermPlan::Downgrade,
            truecolor: false,
            control: None,
            destination_index: 10,
            snippet_contains: &["export TERM=xterm-256color; exec rimz"],
        },
        SpecCase {
            name: "truecolor keep",
            target: "dev-box:session:query-engine",
            no_resume: false,
            mux: None,
            term: TermPlan::Keep,
            truecolor: true,
            control: None,
            destination_index: 10,
            snippet_contains: &["export COLORTERM=truecolor; exec rimz"],
        },
        SpecCase {
            name: "truecolor and term downgrade",
            target: "dev-box:session:query-engine",
            no_resume: false,
            mux: None,
            term: TermPlan::Downgrade,
            truecolor: true,
            control: None,
            destination_index: 10,
            snippet_contains: &[
                "export COLORTERM=truecolor; export TERM=xterm-256color; exec rimz",
            ],
        },
        SpecCase {
            name: "term copy",
            target: "dev-box:session:query-engine",
            no_resume: false,
            mux: None,
            term: TermPlan::Copy {
                name: "alacritty".to_owned(),
                source: "ALACRITTY|fake,".to_owned(),
            },
            truecolor: false,
            control: None,
            destination_index: 10,
            snippet_contains: &[concat!(
                "export TERM=xterm-256color; printf '%s\\n' 'ALACRITTY|fake,' | ",
                "tic -x - >/dev/null 2>&1 && export TERM='alacritty'; exec rimz"
            )],
        },
    ] {
        let plan = attach_plan(
            case.target,
            case.no_resume,
            case.mux,
            case.term,
            case.truecolor,
        );
        let spec = plan.attach(SshAttempt {
            control: case.control,
            ..Default::default()
        });
        assert_eq!(spec.program, "ssh", "{}", case.name);
        assert_eq!(
            spec.args[..8],
            [
                "-o",
                "ServerAliveInterval=5",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "Compression=yes",
            ],
            "{}",
            case.name
        );
        if case.control.is_some() {
            assert_eq!(
                spec.args[8..14],
                [
                    "-o",
                    "ControlMaster=auto",
                    "-o",
                    "ControlPath=/tmp/rimz.sock",
                    "-o",
                    "ControlPersist=no",
                ],
                "{}",
                case.name
            );
        }
        assert_eq!(spec.args[case.destination_index - 2], "-t", "{}", case.name);
        assert_eq!(spec.args[case.destination_index - 1], "--", "{}", case.name);
        assert_eq!(
            spec.args[case.destination_index], "dev-box",
            "{}",
            case.name
        );
        assert_eq!(
            spec.args.len(),
            case.destination_index + 2,
            "snippet is a single argv element: {}",
            case.name
        );
        let snippet = spec.args.last().expect("snippet");
        assert!(
            snippet.starts_with("PATH=\"$HOME/.cargo/bin"),
            "{}",
            case.name
        );
        for needle in case.snippet_contains {
            assert!(
                snippet.contains(needle),
                "{} missing {needle}: {snippet}",
                case.name
            );
        }
        assert_eq!(
            snippet.contains(&format!("exit {REMOTE_PATH_MISSING_EXIT}")),
            plan.target.remote_path().is_some(),
            "only explicit paths fail the missing-directory guard: {snippet}"
        );
        assert!(
            !snippet.contains(crate::mux::CLIENT_SIZE_ENV),
            "{} has no client-size export: {snippet}",
            case.name,
        );
    }
}

#[test]
fn ssh_attach_plan_exports_client_size_when_present() {
    let plan = SshAttachPlan {
        target: parse("dev-box:session:query-engine"),
        lineage: "0123456789abcdef".to_owned(),
        supervised: true,
        force_version: false,
        resume: true,
        mux: None,
        term: TermPlan::Keep,
        truecolor: false,
        client_size: Some((180, 50)),
    };
    let snippet = plan
        .attach(SshAttempt::default())
        .args
        .pop()
        .expect("snippet");

    assert!(
        snippet.contains("export RIMZ_CLIENT_SIZE=180x50; exec rimz"),
        "{snippet}",
    );
}

#[test]
fn ssh_attach_plan_supervises_every_attempt_and_marks_only_reconnects() {
    let plan = attach_plan(
        "dev-box:~/code/query-engine",
        false,
        None,
        TermPlan::Keep,
        false,
    );
    let attended = plan.attach(SshAttempt::default());
    let retry = plan.attach(SshAttempt {
        reconnect: true,
        ..Default::default()
    });

    for attempt in [&attended, &retry] {
        let snippet = attempt.args.last().unwrap();
        assert!(
            snippet.contains("export RIMZ_REMOTE_LINEAGE='0123456789abcdef';"),
            "every attempt carries the stable client lineage"
        );
        assert!(
            snippet.contains(&format!(
                "export RIMZ_REMOTE_CLIENT_VERSION='{}';",
                crate::build_id::VERSION
            )),
            "every attempt carries the local RimZ version: {snippet}"
        );
        assert!(
            snippet.contains("export RIMZ_REMOTE_SUPERVISED=1;"),
            "every supervised attempt is marked: {snippet}"
        );
    }
    assert!(
        !attended.args.last().unwrap().contains(REMOTE_RECONNECT_ENV),
        "the first connect stays attended"
    );
    assert!(
        retry
            .args
            .last()
            .unwrap()
            .contains("export RIMZ_REMOTE_RECONNECT=1;"),
        "retry snippet marks an unattended reconnect"
    );
    let plan = SshAttachPlan {
        target: parse("dev-box:query-engine"),
        lineage: "0123456789abcdef".to_owned(),
        supervised: false,
        force_version: false,
        resume: true,
        mux: None,
        term: TermPlan::Keep,
        truecolor: false,
        client_size: None,
    };

    let snippet = plan
        .attach(SshAttempt::default())
        .args
        .pop()
        .expect("snippet");
    assert!(snippet.contains("export RIMZ_REMOTE_LINEAGE="));
    assert!(!snippet.contains("RIMZ_REMOTE_SUPERVISED"));
    assert!(!snippet.contains(REMOTE_RECONNECT_ENV));
}

#[test]
fn ssh_attach_attempt_marks_an_existing_outer_scroll_bracket_only_when_requested() {
    let plan = attach_plan("dev-box:query-engine", false, None, TermPlan::Keep, false);
    let unmarked = plan.attach(SshAttempt::default());
    let marked = plan.attach(SshAttempt {
        outer_scroll_bracket: true,
        ..Default::default()
    });

    assert!(
        !unmarked
            .args
            .last()
            .unwrap()
            .contains(OUTER_SCROLL_BRACKET_ENV)
    );
    assert!(
        marked
            .args
            .last()
            .unwrap()
            .contains("export RIMZ_OUTER_SCROLL_BRACKET=1;")
    );
    assert!(
        marked
            .args
            .last()
            .unwrap()
            .contains("rimz attach --attach -- 'query-engine'")
    );
}

#[test]
fn ssh_attach_plan_exports_force_version_on_every_attempt_when_set() {
    let mut plan = attach_plan("dev-box:query-engine", false, None, TermPlan::Keep, false);
    assert!(
        !plan
            .attach(SshAttempt::default())
            .args
            .last()
            .unwrap()
            .contains(REMOTE_FORCE_VERSION_ENV),
        "force stays opt-in"
    );

    plan.force_version = true;
    for attempt in [
        plan.attach(SshAttempt::default()),
        plan.attach(SshAttempt {
            reconnect: true,
            ..Default::default()
        }),
    ] {
        let snippet = attempt.args.last().unwrap();
        assert!(
            snippet.contains("export RIMZ_REMOTE_FORCE_VERSION=1;"),
            "forced attach carries the bypass across reconnects: {snippet}"
        );
    }
}

#[test]
fn remote_lineage_is_stable_and_room_scoped() {
    let target = parse("dev-box:query-engine");
    let lineage = remote_lineage(&target, "laptop", "alice");

    assert_eq!(lineage, remote_lineage(&target, "laptop", "alice"));
    assert_eq!(lineage.len(), 16);
    assert_ne!(
        lineage,
        remote_lineage(&parse("dev-box:session:query-engine"), "laptop", "alice")
    );
    assert_ne!(
        lineage,
        remote_lineage(&parse("other-box:query-engine"), "laptop", "alice")
    );
    assert_ne!(
        lineage,
        remote_lineage(&parse("dev-box:other-room"), "laptop", "alice")
    );
}

#[test]
fn verdict_and_backoff_classify_reconnects() {
    let base = Duration::from_secs(1);
    let cap = Duration::from_secs(30);
    let delays: Vec<Duration> = (0..7)
        .map(|failures| backoff(failures, base, cap))
        .collect();
    assert_eq!(
        delays,
        [
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(16),
            Duration::from_secs(30),
            Duration::from_secs(30),
        ]
    );

    let settle =
        |exit_code, established| ReconnectState::default().settle(exit_code, established, None);
    assert_eq!(settle(Some(0), true), Verdict::CleanExit);
    assert_eq!(settle(Some(SSH_TRANSPORT_EXIT), true), Verdict::Retry);
    assert_eq!(
        settle(Some(SSH_TRANSPORT_EXIT), false),
        Verdict::Fatal {
            code: SSH_TRANSPORT_EXIT
        }
    );
    assert_eq!(
        settle(Some(REMOTE_RIMZ_MISSING_EXIT), true),
        Verdict::Fatal {
            code: REMOTE_RIMZ_MISSING_EXIT
        }
    );
    assert_eq!(
        settle(Some(REMOTE_PATH_MISSING_EXIT), true),
        Verdict::Fatal {
            code: REMOTE_PATH_MISSING_EXIT
        }
    );
    assert_eq!(settle(None, true), Verdict::Fatal { code: 1 });
}

#[test]
fn reconnect_policy_control_check_timeout_defaults_and_honors_env_override() {
    assert_eq!(
        ReconnectPolicy::default().control_check_timeout,
        Duration::from_millis(500)
    );
    assert_eq!(
        ReconnectPolicy::from_env_with(|_| None).control_check_timeout,
        Duration::from_millis(500)
    );
    assert_eq!(
        ReconnectPolicy::from_env_with(|key| {
            (key == "RIMZ_REMOTE_CONTROL_CHECK_MS").then(|| "7500".to_owned())
        })
        .control_check_timeout,
        Duration::from_millis(7500)
    );
    for malformed in ["", "not-a-number", "-1"] {
        assert_eq!(
            ReconnectPolicy::from_env_with(|key| {
                (key == "RIMZ_REMOTE_CONTROL_CHECK_MS").then(|| malformed.to_owned())
            })
            .control_check_timeout,
            Duration::from_millis(500),
            "malformed value {malformed:?} keeps the default"
        );
    }
}

#[test]
fn reconnect_policy_each_env_key_sets_only_its_own_field() {
    let custom = Duration::from_millis(1234);
    let defaults = ReconnectPolicy::default();
    let cases = [
        (
            "RIMZ_REMOTE_GATETIME_MS",
            ReconnectPolicy {
                gatetime: custom,
                ..defaults
            },
        ),
        (
            "RIMZ_REMOTE_BACKOFF_CAP_MS",
            ReconnectPolicy {
                backoff_cap: custom,
                ..defaults
            },
        ),
        (
            "RIMZ_REMOTE_REACHABLE_RETRY_MS",
            ReconnectPolicy {
                reachable_retry: custom,
                ..defaults
            },
        ),
        (
            "RIMZ_REMOTE_FLAT_WINDOW_MS",
            ReconnectPolicy {
                flat_window: custom,
                ..defaults
            },
        ),
        (
            "RIMZ_REMOTE_MASTER_CONNECT_MS",
            ReconnectPolicy {
                master_connect_timeout: custom,
                ..defaults
            },
        ),
        (
            "RIMZ_REMOTE_MASTER_TIMEOUT_MS",
            ReconnectPolicy {
                master_deadline: custom,
                ..defaults
            },
        ),
        (
            "RIMZ_REMOTE_CONTROL_CHECK_MS",
            ReconnectPolicy {
                control_check_timeout: custom,
                ..defaults
            },
        ),
    ];

    let got = cases.map(|(env_key, _)| {
        let policy =
            ReconnectPolicy::from_env_with(|key| (key == env_key).then(|| "1234".to_owned()));
        (env_key, policy)
    });
    assert_eq!(got, cases);
}

#[test]
fn reachable_retry_delay_stays_flat_then_doubles_each_minute() {
    let policy = ReconnectPolicy::default();

    assert_eq!(
        policy.reachable_delay(Duration::from_secs(2 * 60 + 59)),
        Duration::from_secs(2)
    );
    assert_eq!(
        policy.reachable_delay(Duration::from_secs(3 * 60)),
        Duration::from_secs(4)
    );
    assert_eq!(
        policy.reachable_delay(Duration::from_secs(4 * 60)),
        Duration::from_secs(8)
    );
    assert_eq!(
        policy.reachable_delay(Duration::from_secs(5 * 60)),
        Duration::from_secs(16)
    );
    assert_eq!(
        policy.reachable_delay(Duration::from_secs(6 * 60)),
        Duration::from_secs(30)
    );
}

#[test]
fn transport_failures_are_classified_conservatively() {
    for summary in [
        "Operation timed out",
        "Connection refused",
        "No route to host",
        "Network is unreachable",
        "Could not resolve hostname dev",
        "Temporary failure in name resolution",
        "Connection reset by peer",
    ] {
        assert!(transport_failure(summary), "{summary}");
    }
    for summary in [
        "Permission denied (publickey).",
        "Host key verification failed.",
    ] {
        assert!(!transport_failure(summary), "{summary}");
    }
}

#[test]
fn unreachable_retry_delay_uses_the_user_safety_ladder() {
    let policy = ReconnectPolicy::default();
    assert_eq!(
        (0..14)
            .map(|failure| policy.unreachable_delay(failure).as_secs())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 20, 30, 30, 30]
    );
}

#[test]
fn reconnect_state_settles_established_sessions_and_failures() {
    let mut state = ReconnectState::default();

    for (evidence, verdict) in [
        ((true, true), Verdict::CleanExit),
        ((true, false), Verdict::CleanExit),
        ((false, true), Verdict::Retry),
        ((false, false), Verdict::Retry),
    ] {
        assert_eq!(
            ReconnectState::default().settle(Some(SSH_TRANSPORT_EXIT), true, Some(evidence)),
            verdict,
            "transport exit with evidence {evidence:?}"
        );
    }

    assert_eq!(
        state.settle(Some(SSH_TRANSPORT_EXIT), false, None),
        Verdict::Fatal {
            code: SSH_TRANSPORT_EXIT
        }
    );

    assert_eq!(
        state.settle(Some(SSH_TRANSPORT_EXIT), true, None),
        Verdict::Retry
    );

    assert_eq!(
        state.settle(Some(SSH_TRANSPORT_EXIT), false, None),
        Verdict::Retry
    );

    state.settle_zombie_kill();
    assert_eq!(
        state.settle(Some(SSH_TRANSPORT_EXIT), false, None),
        Verdict::Retry
    );

    assert_eq!(
        state.settle(Some(REMOTE_RIMZ_MISSING_EXIT), true, None),
        Verdict::Fatal {
            code: REMOTE_RIMZ_MISSING_EXIT
        }
    );
}

#[test]
fn attached_exit_uses_control_liveness_instead_of_mux_status() {
    let settle = |control_alive, lived_past_gatetime| {
        ReconnectState::default().settle(Some(1), true, Some((control_alive, lived_past_gatetime)))
    };

    assert_eq!(settle(true, true), Verdict::Reattach);
    assert_eq!(settle(false, true), Verdict::Retry);
    assert_eq!(settle(true, false), Verdict::Fatal { code: 1 });
    assert_eq!(
        ReconnectState::default().settle(Some(REMOTE_SESSION_LOST_EXIT), true, Some((true, true)),),
        Verdict::CleanExit
    );
    assert_eq!(
        ReconnectState::default()
            .settle(Some(REMOTE_SESSION_LOST_EXIT), true, Some((false, true)),),
        Verdict::CleanExit
    );
    assert_eq!(
        ReconnectState::default()
            .settle(Some(REMOTE_SESSION_LOST_EXIT), true, Some((true, false)),),
        Verdict::CleanExit
    );
    assert_eq!(
        ReconnectState::default().settle(
            Some(REMOTE_SESSION_LOST_EXIT),
            true,
            Some((false, false)),
        ),
        Verdict::CleanExit
    );
    assert_eq!(
        ReconnectState::default().settle(Some(REMOTE_VERSION_SKEW_EXIT), true, Some((true, true)),),
        Verdict::Fatal {
            code: REMOTE_VERSION_SKEW_EXIT
        }
    );
}

#[test]
fn target_grammar_keeps_at_bracket_after_colon_in_suffix() {
    let auto = parse("dev-box:foo@[bar");
    assert_eq!(auto.ssh_destination().as_str(), "dev-box");
    assert_eq!(auto.host_display(), "dev-box");
    assert_eq!(auto.spec, RemoteSpec::Auto("foo@[bar".to_owned()));

    let path = parse("dev-box:~/dir/@[1]");
    assert_eq!(path.ssh_destination().as_str(), "dev-box");
    assert_eq!(path.host_display(), "dev-box");
    assert_eq!(path.spec, RemoteSpec::Path("$HOME/dir/@[1]".to_owned()));
}
