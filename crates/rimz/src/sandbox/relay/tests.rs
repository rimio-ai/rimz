use super::*;

#[test]
fn build_host_env_strips_view_markers_restores_temp_and_falls_back_to_wrapper_identity() {
    let context = WrapperContext {
        v: WRAPPER_EDGE_VERSION,
        caller_view: CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: vec![PathBuf::from("/tmp/shared")],
        },
        wrapper_temp_env: BTreeMap::from([
            ("TMPDIR".to_owned(), Some("/var/tmp/host".to_owned())),
            ("CLAUDE_CODE_TMPDIR".to_owned(), None),
            ("RIMZ_USER_TMPDIR".to_owned(), None),
        ]),
        wrapper_identity_env: BTreeMap::from([
            ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
            ("RIMZ_AGENT_ID".to_owned(), "launch-1".to_owned()),
            ("RIMZ_AGENT_NAME".to_owned(), "scout".to_owned()),
        ]),
        agent_handle: Some("scout".to_owned()),
    };
    let client_env = vec![
        (OsString::from("TMPDIR"), OsString::from("/tmp")),
        (OsString::from("CLAUDE_CODE_TMPDIR"), OsString::from("/tmp")),
        (
            OsString::from(Isolation::SCOPED_HOST_PATHS_ENV),
            OsString::from("[]"),
        ),
        (
            OsString::from(HOST_RELAY_ENV),
            OsString::from("/run/sock/relay.1.sock"),
        ),
        (
            OsString::from(Isolation::HOST_MNT_NS_ENV),
            OsString::from("5:100"),
        ),
        (OsString::from("BRIEF"), OsString::from("/tmp/brief.md")),
        (OsString::from("SHARED"), OsString::from("/tmp/shared/x")),
    ];
    let built: BTreeMap<String, String> = build_host_env(&client_env, &context)
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    assert_eq!(
        built.get("TMPDIR").map(String::as_str),
        Some("/var/tmp/host")
    );
    assert!(!built.contains_key("CLAUDE_CODE_TMPDIR"));
    assert!(!built.contains_key(Isolation::SCOPED_HOST_PATHS_ENV));
    assert!(!built.contains_key(HOST_RELAY_ENV));
    assert!(!built.contains_key(Isolation::HOST_MNT_NS_ENV));
    assert_eq!(
        built.get("BRIEF").map(String::as_str),
        Some("/state/tmp/parent/brief.md")
    );
    assert_eq!(
        built.get("SHARED").map(String::as_str),
        Some("/tmp/shared/x")
    );
    assert_eq!(
        built.get("RIMZ_AGENT_KIND").map(String::as_str),
        Some("claude")
    );
    assert_eq!(
        built.get("RIMZ_AGENT_NAME").map(String::as_str),
        Some("scout")
    );
}

#[test]
fn build_host_env_preserves_client_agent_or_loop_fire_identity() {
    let context = WrapperContext {
        v: WRAPPER_EDGE_VERSION,
        caller_view: CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::from([
            ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
            ("RIMZ_AGENT_ID".to_owned(), "wrapper-id".to_owned()),
        ]),
        agent_handle: None,
    };
    let fire_id = crate::ids::FireId::new(&crate::ids::TaskId::new()).to_string();
    let with_fire = vec![(OsString::from("RIMZ_LOOP_FIRE"), OsString::from(&fire_id))];
    let built: BTreeMap<String, String> = build_host_env(&with_fire, &context)
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    assert!(!built.contains_key("RIMZ_AGENT_ID"));
    assert_eq!(
        built.get("RIMZ_LOOP_FIRE").map(String::as_str),
        Some(fire_id.as_str())
    );
}

#[test]
fn build_host_env_falls_back_to_wrapper_identity_on_partial_agent_env() {
    let context = WrapperContext {
        v: WRAPPER_EDGE_VERSION,
        caller_view: CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::from([
            ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
            ("RIMZ_AGENT_ID".to_owned(), "wrapper-id".to_owned()),
            ("RIMZ_AGENT_NAME".to_owned(), "scout".to_owned()),
        ]),
        agent_handle: Some("scout".to_owned()),
    };
    let partial = vec![(OsString::from("RIMZ_AGENT_NAME"), OsString::from("scout"))];
    let built: BTreeMap<String, String> = build_host_env(&partial, &context)
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    assert_eq!(
        built.get("RIMZ_AGENT_KIND").map(String::as_str),
        Some("claude")
    );
    assert_eq!(
        built.get("RIMZ_AGENT_ID").map(String::as_str),
        Some("wrapper-id")
    );
    assert_eq!(
        built.get("RIMZ_AGENT_NAME").map(String::as_str),
        Some("scout")
    );
}

#[test]
fn build_host_env_drops_launch_answers_env() {
    let context = WrapperContext {
        v: WRAPPER_EDGE_VERSION,
        caller_view: CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::from([("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned())]),
        agent_handle: Some("scout".to_owned()),
    };
    let client_env = vec![
        (OsString::from("RIMZ_LAUNCH_ANSWERS"), OsString::from("3")),
        (OsString::from("KEEP_ME"), OsString::from("yes")),
    ];
    let built: BTreeMap<String, String> = build_host_env(&client_env, &context)
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    assert!(
        !built.contains_key("RIMZ_LAUNCH_ANSWERS"),
        "build_host_env must drop RIMZ_LAUNCH_ANSWERS: {built:?}"
    );
    assert_eq!(built.get("KEEP_ME").map(String::as_str), Some("yes"));
}

#[test]
fn read_frame_with_cancel_preserves_partial_line_across_timeouts() {
    use std::os::unix::net::UnixStream;

    let (mut writer_end, reader_end) = UnixStream::pair().unwrap();
    let (mut dummy_tx, _dummy_rx) = UnixStream::pair().unwrap();
    reader_end
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let mut reader = BufReader::new(reader_end);

    let frame = ServerFrame::McpAnswer {
        answer: McpAnswerWire::Text {
            text: "split—across—timeout".to_owned(),
        },
    };
    let encoded = format!("{}\n", serde_json::to_string(&frame).unwrap());
    let bytes = encoded.into_bytes();
    let em_dash = bytes.windows(3).position(|w| w == "—".as_bytes()).unwrap();
    let split_at = em_dash + 1;
    let head = bytes[..split_at].to_vec();
    let tail = bytes[split_at..].to_vec();

    let writer_thread = std::thread::spawn(move || {
        writer_end.write_all(&head).unwrap();
        writer_end.flush().unwrap();
        std::thread::sleep(Duration::from_millis(160));
        writer_end.write_all(&tail).unwrap();
        writer_end.flush().unwrap();
    });

    let parsed = read_frame_with_cancel(&mut reader, &mut dummy_tx, &|| false).unwrap();
    writer_thread.join().unwrap();
    match parsed {
        Some(ServerFrame::McpAnswer {
            answer: McpAnswerWire::Text { text },
        }) => assert_eq!(text, "split—across—timeout"),
        other => panic!("expected complete split McpAnswer frame, got {other:?}"),
    }
}

#[test]
fn server_hello_read_times_out_as_dead_relay() {
    use std::os::unix::net::UnixStream;

    let (mut server_end, client_end) = UnixStream::pair().unwrap();
    let (mut dummy_tx, _dummy_rx) = UnixStream::pair().unwrap();
    client_end
        .set_read_timeout(Some(Duration::from_millis(40)))
        .unwrap();
    let mut reader = BufReader::new(client_end);

    let server_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let _ = write_json_line(
            &mut server_end,
            &ServerHello {
                v: CLIENT_PROTOCOL_VERSION,
                status: HelloStatus::Ok,
            },
        );
    });

    let result = read_server_hello_with_timeout(
        &mut reader,
        &mut dummy_tx,
        &|| false,
        Duration::from_millis(100),
    );
    let _ = server_thread.join();
    assert_eq!(result, Err(RelayRefusal::DeadRelay));
}

#[test]
fn client_hello_to_a_relay_that_closed_unread_is_a_version_mismatch() {
    let (mut client_end, server_end) = std::os::unix::net::UnixStream::pair().unwrap();
    drop(server_end);
    let hello = ClientHello {
        v: CLIENT_PROTOCOL_VERSION,
        request: ClientRequest::Cli {
            argv: vec!["rimz".into()],
            cwd: PathBuf::from("/"),
            env: Vec::new(),
            ignore_hangup: false,
        },
    };

    let result = write_client_hello(&mut client_end, &hello);
    assert!(
        matches!(result, Err(RelayRefusal::VersionMismatch { .. })),
        "{result:?}"
    );

    let (mut client_end, server_end) = std::os::unix::net::UnixStream::pair().unwrap();
    write_client_hello(&mut client_end, &hello).unwrap();
    drop(server_end);
    let mut reader = BufReader::new(client_end.try_clone().unwrap());
    let read_result = read_server_hello_with_timeout(
        &mut reader,
        &mut client_end,
        &|| false,
        Duration::from_millis(100),
    );
    assert!(
        matches!(read_result, Err(RelayRefusal::VersionMismatch { .. })),
        "{read_result:?}"
    );
}

#[test]
fn relay_refusals_carry_contract_8_facts() {
    let cases = [
        (
            RelayRefusal::MissingRelay {
                handle: Some("scout".to_owned()),
            },
            "this agent (@scout) was started before RimZ ran pane launches on the host",
            "run `rimz agents restart @scout` from a room terminal, or run this command there",
        ),
        (
            RelayRefusal::MissingRelay { handle: None },
            "this agent was started before RimZ ran pane launches on the host",
            "run `rimz agents restart` from a room terminal, or run this command there",
        ),
        (
            RelayRefusal::VersionMismatch {
                handle: Some("scout".to_owned()),
            },
            "RimZ on the host changed since this agent (@scout) started",
            "run `rimz agents restart @scout` from a room terminal, or run this command there",
        ),
        (
            RelayRefusal::VersionMismatch { handle: None },
            "RimZ on the host changed since this agent started",
            "run `rimz agents restart` from a room terminal, or run this command there",
        ),
        (
            RelayRefusal::DeadRelay,
            "the agent that owned this pane has ended",
            "run this command from a room terminal",
        ),
        (
            RelayRefusal::Io("x".to_owned()),
            "communicating with the host launch relay failed: x",
            "run this command from a room terminal",
        ),
    ];
    for (refusal, fact, hint) in cases {
        assert_eq!(refusal.to_string(), format!("{fact}; {hint}"));
        let failure = refusal.into_failure();
        assert_eq!(failure.error, fact);
        assert_eq!(failure.hint.as_deref(), Some(hint));
    }
}

#[test]
fn build_host_env_uses_last_entry_for_agent_kind_and_loop_fire() {
    let context = WrapperContext {
        v: WRAPPER_EDGE_VERSION,
        caller_view: CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::from([
            ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
            ("RIMZ_AGENT_ID".to_owned(), "wrapper-id".to_owned()),
        ]),
        agent_handle: None,
    };
    let valid_fire = crate::ids::FireId::new(&crate::ids::TaskId::new()).to_string();
    let cases = [
        (
            vec![
                (OsString::from("RIMZ_AGENT_KIND"), OsString::from("codex")),
                (OsString::from("RIMZ_AGENT_KIND"), OsString::from("")),
            ],
            Some("wrapper-id"),
            Some("claude"),
        ),
        (
            vec![
                (OsString::from("RIMZ_AGENT_KIND"), OsString::from("")),
                (OsString::from("RIMZ_AGENT_KIND"), OsString::from("codex")),
            ],
            None,
            Some("codex"),
        ),
        (
            vec![
                (
                    OsString::from("RIMZ_LOOP_FIRE"),
                    OsString::from(&valid_fire),
                ),
                (OsString::from("RIMZ_LOOP_FIRE"), OsString::from("invalid")),
            ],
            Some("wrapper-id"),
            Some("claude"),
        ),
        (
            vec![
                (OsString::from("RIMZ_LOOP_FIRE"), OsString::from("invalid")),
                (
                    OsString::from("RIMZ_LOOP_FIRE"),
                    OsString::from(&valid_fire),
                ),
            ],
            None,
            None,
        ),
    ];
    for (client_env, expected_id, expected_kind) in cases {
        let built: BTreeMap<String, String> = build_host_env(&client_env, &context)
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(built.get("RIMZ_AGENT_ID").map(String::as_str), expected_id);
        assert_eq!(
            built.get("RIMZ_AGENT_KIND").map(String::as_str),
            expected_kind
        );
    }
}

#[test]
fn mint_relay_id_is_twelve_lowercase_hex_chars() {
    for _ in 0..16 {
        let id = mint_relay_id();
        assert_eq!(id.len(), 12, "{id:?}");
        assert!(
            id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{id:?}"
        );
    }
}

#[test]
fn verify_reply_wire_v1_keeps_every_field_an_older_host_relay_requires() {
    const V1_OUTCOME: &str = r#"{"outcome":{"passed":true,"timed_out":false,"interrupted":false,"terminated":false,"output":"ok\nerr\n","code":0,"signal":null,"stderr_line":"err","stdout":null}}"#;

    assert_eq!(CLIENT_PROTOCOL_VERSION, 1);
    let sample: serde_json::Value = serde_json::from_str(V1_OUTCOME).unwrap();
    let decoded: VerifyOutcomeWire = serde_json::from_str(V1_OUTCOME).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), sample);
}

#[test]
fn wrapper_context_for_plan_fills_version_view_temp_identity_and_handle() {
    use super::super::{Mount, MountPlan};

    let unit = PathBuf::from("/state/tmp/scout");
    let shared = PathBuf::from("/tmp/shared");
    let bind = |source: PathBuf, target: PathBuf| Mount::Bind { source, target };
    let plan = SandboxPlan {
        plan: MountPlan {
            mounts: vec![
                bind(unit.clone(), "/tmp".into()),
                bind(shared.clone(), shared.clone()),
            ],
        },
        pins: BTreeMap::new(),
        skipped: Vec::new(),
        copies: Vec::new(),
        ungoverned: None,
        tmp_dir: unit.clone(),
        file_bind_targets: Vec::new(),
        guarded_entries: Vec::new(),
    };
    let identity = BTreeMap::from([("RIMZ_AGENT_KIND".into(), "claude".into())]);
    let ctx = crate::utils::env::with_frame(
        BTreeMap::from([("TMPDIR".into(), "/host/tmp".into())]),
        PathBuf::from("/"),
        || WrapperContext::for_plan(&plan, identity.clone(), Some("scout".into())),
    );
    assert_eq!(ctx.v, WRAPPER_EDGE_VERSION);
    assert_eq!(
        ctx.caller_view,
        CallerView {
            temp_unit_dir: Some(unit),
            host_bound_paths: vec![shared],
        }
    );
    assert_eq!(
        ctx.wrapper_temp_env.get("TMPDIR"),
        Some(&Some("/host/tmp".into()))
    );
    assert_eq!(
        ctx.wrapper_temp_env
            .get(crate::child_process::USER_TMPDIR_ENV),
        Some(&None)
    );
    assert_eq!(ctx.wrapper_identity_env, identity);
    assert_eq!(ctx.agent_handle.as_deref(), Some("scout"));
}
