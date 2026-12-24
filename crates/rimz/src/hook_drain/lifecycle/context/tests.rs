use super::*;

#[test]
fn an_agy_turn_end_prices_the_named_accounts_transcript() {
    let dir = tempfile::TempDir::new().unwrap();
    let session = "6b1f8f2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b";
    let named_home = dir.path().join("named");
    let logs = named_home
        .join(".gemini/antigravity-cli/brain")
        .join(session)
        .join(".system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let row = serde_json::json!({"step_index": 1, "source": "MODEL",
        "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-07-13T23:23:10Z",
        "content": "answer", "model": "gemini-4-neon", "input_tokens": 1000,
        "cache_read_tokens": 0, "output_tokens": 100});
    std::fs::write(logs.join("transcript_full.jsonl"), format!("{row}\n")).unwrap();
    let prices = dir.path().join("pricing.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &prices,
        r#"{"gemini-4-neon":{"input_cost_per_token":3e-6,"output_cost_per_token":1.5e-5}}"#,
    );
    let frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: crate::ids::AgentKind::new_unchecked("antigravity"),
        event: Some("Stop".into()),
        payload: "{}".into(),
        cwd: dir.path().to_path_buf(),
        hook_pid: std::process::id(),
        env: std::collections::BTreeMap::from([("HOME".into(), named_home.display().to_string())]),
    };
    let agent = crate::agents::definition_by_kind("antigravity").unwrap();
    let stop = serde_json::json!({"conversationId": session, "fullyIdle": true});
    let decoded = agent.decode_hook("Stop", &stop, &frame.env).unwrap();
    let turn_ended =
        super::super::ends_turn(decoded.lifecycle().map(|observation| &observation.signal));
    let mut refresh = None;
    crate::hook_drain::with_frame_env(&frame, crate::hook_drain::FrameAttempt::First, || {
        supplement_realtime_cost(agent, session, &prices, turn_ended, None, &mut refresh);
    });
    let usd = refresh_total_cost(refresh.as_ref()).expect("the turn end is priced");
    assert!(
        (usd - (1000.0 * 3e-6 + 100.0 * 1.5e-5)).abs() < 1e-12,
        "{usd}"
    );
}

struct SessionEndRefreshAdapter;

impl crate::agents::capabilities::CoreCapability for SessionEndRefreshAdapter {
    fn spec(&self) -> &'static crate::agents::AgentSpec {
        crate::agents::definition_by_kind("grok").unwrap().spec()
    }
}

impl crate::agents::capabilities::HookCapability for SessionEndRefreshAdapter {
    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &std::collections::BTreeMap<String, String>,
    ) -> crate::agents::Result<crate::agents::HookOutput> {
        crate::agents::definition_by_kind("grok")
            .unwrap()
            .decode_hook(event_name, payload, login_env)
    }
}

impl crate::agents::capabilities::ContextCapability for SessionEndRefreshAdapter {
    fn local_context_refresh(
        &self,
        _trigger: crate::agents::RefreshTrigger<'_>,
        _ctx: &crate::agents::LocalContextRefreshCtx<'_>,
    ) -> Option<crate::agents::LocalContextRefresh> {
        let mut refresh = crate::agents::LocalContextRefresh::default();
        refresh.context.session_preview =
            crate::agents::FieldPatch::Set("final local context".to_owned());
        Some(refresh)
    }
}

#[test]
fn native_session_end_repopulates_context_from_local_refresh() {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id,
        project_root: "/tmp/hooks-test".into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: "/tmp/hooks-test".into(),
        worktree_branch: None,
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    };
    let adapter = Box::leak(Box::new(SessionEndRefreshAdapter));
    let definition = crate::agents::AgentDefinition::new(adapter);
    let payload = serde_json::json!({
        "sessionId": "root-session",
        "cwd": "/tmp/hooks-test"
    });
    let mut decoded = definition
        .decode_hook("SessionEnd", &payload, &std::collections::BTreeMap::new())
        .expect("session end decodes");
    assert!(decoded.ends_session());
    let event_name = decoded.event_name().to_owned();
    let agent_id = decoded.context_agent_id().unwrap().to_string();

    let mut context = crate::agents::AgentContext::new("grok", jiff::Timestamp::now());
    context.model_id = Some("stale-model".to_owned());
    crate::store::agent_context::merge_observed(
        store.runtime_paths(),
        "grok",
        "root-session",
        context,
    )
    .expect("context sidecar writes");
    let signal = decoded.lifecycle().map(|obs| obs.signal.clone());
    manage_agent_context(AgentContextHook {
        workspace: &workspace,
        store: &store,
        agent: &definition,
        context: LifecycleEventContext {
            event_name: &event_name,
            decoded: &mut decoded,
            agent_id: &agent_id,
            parent_agent_id: None,
            parent_activity_id: None,
            model_hint: None,
            transcript_path: None,
            turn_ended: false,
            clears_retry: false,
            tool_run: crate::agent_activity::ToolRun::Reset,
            tool_used: false,
            ping_edge: false,
            signal: signal.as_ref(),
        },
    });

    let context =
        crate::store::agent_context::read_one(store.runtime_paths(), "grok", "root-session")
            .expect("local refresh repopulates ended context")
            .context;
    assert_eq!(context.model_id, None);
    assert_eq!(
        context.session_preview.as_deref(),
        Some("final local context")
    );
}

#[test]
fn subagent_stop_touches_child_and_parent_activity() {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id,
        project_root: "/tmp/hooks-test".into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: "/tmp/hooks-test".into(),
        worktree_branch: None,
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    };
    let definition = crate::agents::definition_by_kind("claude").unwrap();
    let payload = serde_json::json!({
        "session_id": "root-session",
        "agent_id": "child-session",
        "agent_type": "Explore",
    });
    let mut decoded = definition
        .decode_hook("SubagentStop", &payload, &std::collections::BTreeMap::new())
        .expect("subagent stop decodes");

    let signal = decoded.lifecycle().map(|obs| obs.signal.clone());
    manage_agent_context(AgentContextHook {
        workspace: &workspace,
        store: &store,
        agent: definition,
        context: LifecycleEventContext {
            event_name: "SubagentStop",
            decoded: &mut decoded,
            agent_id: "child-session",
            parent_agent_id: Some("root-session"),
            parent_activity_id: Some("root-session"),
            model_hint: None,
            transcript_path: None,
            turn_ended: false,
            clears_retry: false,
            tool_run: crate::agent_activity::ToolRun::Reset,
            tool_used: false,
            ping_edge: false,
            signal: signal.as_ref(),
        },
    });

    let mut touched = crate::agent_activity::read_for_keys(
        store.runtime_paths(),
        [("claude", "child-session"), ("claude", "root-session")],
    )
    .into_iter()
    .map(|activity| activity.agent_id.to_string())
    .collect::<Vec<_>>();
    touched.sort();
    assert_eq!(touched, ["child-session", "root-session"]);
}

#[test]
fn pre_tool_start_and_clear_round_trip_in_activity_sidecar() {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id,
        project_root: "/tmp/hooks-test".into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: "/tmp/hooks-test".into(),
        worktree_branch: None,
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    };
    let definition = crate::agents::definition_by_kind("claude").unwrap();
    let apply_hook = |event_name: &str, payload: serde_json::Value, ping_edge: bool| {
        let mut decoded = definition
            .decode_hook(event_name, &payload, &std::collections::BTreeMap::new())
            .expect("hook decodes");
        let signal = decoded.lifecycle().map(|obs| obs.signal.clone());
        manage_agent_context(AgentContextHook {
            workspace: &workspace,
            store: &store,
            agent: definition,
            context: LifecycleEventContext {
                event_name,
                decoded: &mut decoded,
                agent_id: "root-session",
                parent_agent_id: None,
                parent_activity_id: None,
                model_hint: None,
                transcript_path: None,
                turn_ended: matches!(
                    signal.as_ref(),
                    Some(
                        crate::agents::LifecycleSignal::TurnEnded { .. }
                            | crate::agents::LifecycleSignal::TurnInterrupted { .. }
                            | crate::agents::LifecycleSignal::Ended
                    )
                ),
                tool_run: crate::agent_activity::ToolRun::Reset,
                tool_used: matches!(
                    signal.as_ref(),
                    Some(crate::agents::LifecycleSignal::ToolUsed { .. })
                ),
                ping_edge,
                clears_retry: false,
                signal: signal.as_ref(),
            },
        });
    };
    let current = || {
        crate::agent_activity::read_for_keys(store.runtime_paths(), [("claude", "root-session")])
            .into_iter()
            .next()
            .and_then(|activity| activity.current_tool())
    };

    apply_hook(
        "PreToolUse",
        serde_json::json!({
            "session_id": "root-session",
            "cwd": "/tmp/hooks-test",
            "tool_name": "Read",
            "tool_use_id": "t1",
            "tool_input": { "file_path": "/tmp/hooks-test/src/lib.rs" }
        }),
        false,
    );
    assert_eq!(
        current(),
        Some(crate::agent_activity::ToolUse {
            name: "Read".to_owned(),
            target: Some("src/lib.rs".to_owned()),
        })
    );

    apply_hook(
        "PreToolUse",
        serde_json::json!({
            "session_id": "root-session",
            "cwd": "/tmp/hooks-test",
            "tool_name": "Bash",
            "tool_use_id": "t2",
            "tool_input": { "command": "cargo test" }
        }),
        false,
    );
    assert_eq!(
        current(),
        Some(crate::agent_activity::ToolUse {
            name: "Bash".to_owned(),
            target: Some("cargo test".to_owned()),
        })
    );

    apply_hook(
        "PermissionRequest",
        serde_json::json!({
            "session_id": "root-session",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test" }
        }),
        false,
    );
    assert_eq!(current().map(|tool| tool.name), Some("Bash".to_owned()));

    apply_hook(
        "PostToolUse",
        serde_json::json!({
            "session_id": "root-session",
            "tool_name": "Bash",
            "tool_use_id": "t2"
        }),
        true,
    );
    assert_eq!(current().map(|tool| tool.name), Some("Bash".to_owned()));

    apply_hook(
        "PostToolUse",
        serde_json::json!({
            "session_id": "root-session",
            "tool_name": "Bash",
            "tool_use_id": "t2"
        }),
        false,
    );
    assert_eq!(current(), None);

    apply_hook(
        "PreToolUse",
        serde_json::json!({
            "session_id": "root-session",
            "cwd": "/repo",
            "tool_name": "Read",
            "tool_use_id": "t3",
            "tool_input": { "file_path": "/repo/src/lib.rs" }
        }),
        false,
    );
    assert_eq!(
        current(),
        Some(crate::agent_activity::ToolUse {
            name: "Read".to_owned(),
            target: Some("src/lib.rs".to_owned()),
        })
    );

    apply_hook(
        "Stop",
        serde_json::json!({
            "session_id": "root-session"
        }),
        false,
    );
    assert_eq!(current(), None);
}

#[test]
fn realtime_cost_policy_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let policy = |agent: &AgentDefinition| match realtime_cost_reconciliation(agent) {
        crate::agents::definition::RealtimeCostReconciliation::Supplement => "supplement",
        crate::agents::definition::RealtimeCostReconciliation::Replace => "replace",
        crate::agents::definition::RealtimeCostReconciliation::None => "skip",
    };
    let mut actual: Vec<_> = builtins
        .iter()
        .map(|agent| (agent.spec().kind, policy(agent)))
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", "skip"),
            ("antigravity", "supplement"),
            ("claude", "supplement"),
            ("codex", "supplement"),
            ("copilot", "replace"),
            ("deepseek", "supplement"),
            ("droid", "replace"),
            ("grok", "replace"),
            ("hermes", "skip"),
            ("kimi", "supplement"),
            ("kiro", "skip"),
            ("minimax", "skip"),
            ("muse", "skip"),
            ("omp", "replace"),
            ("opencode", "supplement"),
            ("pi", "supplement"),
            ("qoder", "skip"),
            ("qwen", "replace"),
        ]
    );

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    assert_eq!(
        policy(crate::agents::definition_by_kind("testbot").unwrap()),
        "supplement"
    );
    assert_eq!(
        policy(crate::agents::definition_by_kind("minimalbot").unwrap()),
        "skip"
    );
}

#[test]
fn supplement_realtime_cost_pins_replace_supplement_and_skip_for_builtins_and_plugins() {
    let dir = tempfile::TempDir::new().unwrap();
    let prices = dir.path().join("pricing.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &prices,
        r#"{"gpt-5":{"input_cost_per_token":1e-5,"output_cost_per_token":2e-5,"cache_creation_input_token_cost":1.25e-5,"cache_read_input_token_cost":1e-6}}"#,
    );

    let droid_transcript = dir.path().join("sess-1.settings.json");
    std::fs::write(
        &droid_transcript,
        r#"{"model":"gpt-5","tokenUsage":{"inputTokens":100,"outputTokens":20,"cacheCreationTokens":10,"cacheReadTokens":30,"thinkingTokens":5}}"#,
    )
    .unwrap();
    let droid_stat = crate::agents::TranscriptStat::from_path(&droid_transcript).unwrap();
    let make_prior = |kind: &str,
                      path: &std::path::Path,
                      stat: Option<crate::agents::TranscriptStat>,
                      cost: Option<f64>| {
        let mut context = crate::agents::AgentContext::new(kind, jiff::Timestamp::now());
        context.cost = cost.map(|usd| crate::agents::AgentCost {
            total_cost_usd: Some(usd),
            ..crate::agents::AgentCost::default()
        });
        let mut record =
            crate::agents::context::record::AgentContextRecord::new(kind, "sess-1", context);
        record.transcript_path = Some(path.to_string_lossy().into_owned());
        record.transcript_stat = stat;
        record
    };

    let droid = crate::agents::definition_by_kind("droid").unwrap();
    let droid_prior = make_prior("droid", &droid_transcript, Some(droid_stat), Some(99.0));
    let mut droid_refresh = None;
    supplement_realtime_cost(
        droid,
        "sess-1",
        &prices,
        true,
        Some(&droid_prior),
        &mut droid_refresh,
    );
    let droid_usd = refresh_total_cost(droid_refresh.as_ref()).expect("replace updates downward");
    assert!(droid_usd > 0.0 && droid_usd < 1.0, "{droid_usd}");

    let amp = crate::agents::definition_by_kind("amp").unwrap();
    let amp_prior = make_prior("amp", &droid_transcript, None, None);
    let mut amp_refresh = None;
    supplement_realtime_cost(
        amp,
        "sess-1",
        &prices,
        true,
        Some(&amp_prior),
        &mut amp_refresh,
    );
    assert!(amp_refresh.is_none());

    let probe_cmd = serde_json::to_string(
        r#"IFS= read -r request && printf '{"entries":[{"thread_id":"sess-1","timestamp":"2026-07-13T23:23:10Z","model":"m","input_tokens":10,"output_tokens":5,"cost_usd":1.25}]}\n'"#,
    )
    .unwrap();
    let cost_manifest = format!(
        "protocol = 1\nkind = \"costbot\"\ndisplay-name = \"Cost Bot\"\nprocess-names = [\"costbot\"]\nemits = [\"session_start\", \"context\"]\nsetup-doc = \"README.md\"\n[probes]\nspend = [\"/bin/sh\", \"-c\", {probe_cmd}]\n"
    );
    let silent_manifest = format!(
        "protocol = 1\nkind = \"silentbot\"\ndisplay-name = \"Silent Bot\"\nprocess-names = [\"silentbot\"]\nemits = [\"session_start\"]\nsetup-doc = \"README.md\"\n[probes]\nspend = [\"/bin/sh\", \"-c\", {probe_cmd}]\n"
    );
    let _plugins = crate::agents::registry::overlay_test_plugins(&[
        ("costbot", &cost_manifest),
        ("silentbot", &silent_manifest),
    ]);
    let plugin_transcript = dir.path().join("plugin.jsonl");
    std::fs::write(&plugin_transcript, "{}\n").unwrap();

    let costbot = crate::agents::definition_by_kind("costbot").unwrap();
    let cost_prior_empty = make_prior("costbot", &plugin_transcript, None, None);
    let mut cost_refresh = None;
    supplement_realtime_cost(
        costbot,
        "sess-1",
        &prices,
        true,
        Some(&cost_prior_empty),
        &mut cost_refresh,
    );
    assert_eq!(refresh_total_cost(cost_refresh.as_ref()), Some(1.25));

    let cost_prior_higher = make_prior("costbot", &plugin_transcript, None, Some(2.50));
    let mut higher_refresh = None;
    supplement_realtime_cost(
        costbot,
        "sess-1",
        &prices,
        true,
        Some(&cost_prior_higher),
        &mut higher_refresh,
    );
    assert!(higher_refresh.is_none());

    let silentbot = crate::agents::definition_by_kind("silentbot").unwrap();
    let silent_prior = make_prior("silentbot", &plugin_transcript, None, None);
    let mut silent_refresh = None;
    supplement_realtime_cost(
        silentbot,
        "sess-1",
        &prices,
        true,
        Some(&silent_prior),
        &mut silent_refresh,
    );
    assert!(silent_refresh.is_none());
}

#[test]
fn merge_observed_context_uses_frame_timestamp_for_reading_ordering() {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = crate::disk::paths::RuntimePaths::under(workspace_id, dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let agent = crate::agents::definition_by_kind("pi").unwrap();

    let t = |secs: i64| jiff::Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let make_frame = |ts: jiff::Timestamp| crate::store::ingress::HookIngress {
        boot_id: None,
        schema_version: "1".to_owned(),
        event_id: crate::ids::EventId::new(),
        ts,
        source: crate::ids::AgentKind::new_unchecked("pi"),
        event: Some("turn_end".to_owned()),
        payload: "{}".to_owned(),
        cwd: std::path::PathBuf::from("/tmp/hooks-test"),
        hook_pid: 1,
        env: std::collections::BTreeMap::new(),
        soft_compact_claim: None,
    };
    let make_output = |input: u64| {
        agent
            .decode_hook(
                "agent_end",
                &serde_json::json!({
                    "session_id": "sess-frame",
                    "context_window": 200_000,
                    "input_tokens": input,
                    "output_tokens": 5,
                }),
                &std::collections::BTreeMap::new(),
            )
            .expect("pi agent_end decodes")
    };

    let newer_frame = make_frame(t(200));
    crate::hook_drain::with_frame_env(&newer_frame, crate::hook_drain::FrameAttempt::First, || {
        let mut decoded = make_output(20_000);
        merge_observed_context(&store, agent, &mut decoded);
    });
    let older_frame = make_frame(t(100));
    crate::hook_drain::with_frame_env(&older_frame, crate::hook_drain::FrameAttempt::First, || {
        let mut decoded = make_output(5_000);
        merge_observed_context(&store, agent, &mut decoded);
    });

    let stored =
        crate::store::agent_context::read_one(store.runtime_paths(), "pi", "sess-frame").unwrap();
    let tokens = stored.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_observed_at(), Some(t(200)));
    assert_eq!(
        tokens.reading().and_then(|r| r.occupancy_tokens()),
        Some(20_000)
    );
}

#[test]
fn opencode_request_retry_sets_and_clears_across_hook_drain() {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id,
        project_root: "/tmp/hooks-test".into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: "/tmp/hooks-test".into(),
        worktree_branch: None,
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    };
    let agent = crate::agents::definition_by_kind("opencode").unwrap();
    let owner = crate::agents::HookIngressOwner::agent(Some(std::process::id()));
    let send = |event: &str, payload: serde_json::Value| {
        let mut decoded = agent
            .decode_hook(event, &payload, &std::collections::BTreeMap::new())
            .unwrap();
        handle_lifecycle_hook(
            &workspace,
            &store,
            agent,
            &mut decoded,
            &payload,
            owner,
            None,
        )
        .unwrap();
    };
    let read_retry = || {
        crate::store::agent_context::read_one(store.runtime_paths(), "opencode", "ses_retry")
            .and_then(|record| record.context.request_retry)
    };

    send(
        "chat_message",
        serde_json::json!({ "session_id": "ses_retry", "prompt": "hi" }),
    );
    assert_eq!(read_retry(), None);

    send(
        "session_retry",
        serde_json::json!({
            "session_id": "ses_retry",
            "retry_attempt": 2,
            "retry_wait_ms": 1_691,
        }),
    );
    assert_eq!(
        read_retry(),
        Some(crate::agents::RequestRetry {
            attempt: Some(2),
            wait_ms: Some(1_691),
        })
    );
    assert!(
        crate::store::agent_context::read_one(store.runtime_paths(), "opencode", "ses_retry")
            .unwrap()
            .context
            .turn_error
            .is_none()
    );

    send(
        "session_retry_cleared",
        serde_json::json!({ "session_id": "ses_retry" }),
    );
    assert_eq!(read_retry(), None);

    for (event, payload) in [
        (
            "tool_after",
            serde_json::json!({ "session_id": "ses_retry", "tool_name": "read" }),
        ),
        (
            "session_idle",
            serde_json::json!({ "session_id": "ses_retry" }),
        ),
        (
            "session_error",
            serde_json::json!({ "session_id": "ses_retry", "error_message": "boom" }),
        ),
        (
            "session_ended",
            serde_json::json!({ "session_id": "ses_retry", "reason": "dispose" }),
        ),
    ] {
        send(
            "session_retry",
            serde_json::json!({ "session_id": "ses_retry", "retry_attempt": 3 }),
        );
        assert_eq!(
            read_retry(),
            Some(crate::agents::RequestRetry {
                attempt: Some(3),
                wait_ms: None,
            })
        );
        send(event, payload);
        assert_eq!(read_retry(), None, "{event} must clear request_retry");
    }
}

#[test]
fn retry_clear_skips_kinds_without_request_retry_support() {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id,
        project_root: "/tmp/hooks-test".into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: "/tmp/hooks-test".into(),
        worktree_branch: None,
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    };
    let claude = crate::agents::definition_by_kind("claude").unwrap();
    assert!(!claude.spec().may_supply(crate::agents::ValueClass::Card(
        crate::agents::CardValue::RequestRetry
    )));

    let planted = crate::agents::RequestRetry {
        attempt: Some(2),
        wait_ms: Some(1_500),
    };
    let mut context = crate::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.request_retry = Some(planted);
    crate::store::agent_context::merge_observed(
        store.runtime_paths(),
        "claude",
        "sess-no-retry",
        context,
    )
    .unwrap();

    let payload = serde_json::json!({
        "session_id": "sess-no-retry",
        "tool_name": "Bash",
    });
    let mut decoded = claude
        .decode_hook("PostToolUse", &payload, &std::collections::BTreeMap::new())
        .unwrap();
    manage_agent_context(AgentContextHook {
        workspace: &workspace,
        store: &store,
        agent: claude,
        context: LifecycleEventContext {
            event_name: "PostToolUse",
            decoded: &mut decoded,
            agent_id: "sess-no-retry",
            parent_agent_id: None,
            parent_activity_id: None,
            model_hint: None,
            transcript_path: None,
            turn_ended: false,
            clears_retry: true,
            tool_run: crate::agent_activity::ToolRun::Reset,
            tool_used: true,
            ping_edge: false,
            signal: None,
        },
    });

    let remaining =
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-no-retry")
            .and_then(|record| record.context.request_retry);
    assert_eq!(
        remaining,
        Some(planted),
        "kinds without request_retry support must skip clear_request_retry"
    );
}

#[test]
fn claude_child_permission_request_never_writes_root_context_sidecar() {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id,
        project_root: "/tmp/hooks-test".into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: "/tmp/hooks-test".into(),
        worktree_branch: None,
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    };
    let claude = crate::agents::definition_by_kind("claude").unwrap();
    let owner = crate::agents::HookIngressOwner::agent(Some(std::process::id()));
    let send = |event: &str, payload: serde_json::Value| {
        let mut decoded = claude
            .decode_hook(event, &payload, &std::collections::BTreeMap::new())
            .unwrap();
        handle_lifecycle_hook(
            &workspace,
            &store,
            claude,
            &mut decoded,
            &payload,
            owner,
            None,
        )
        .unwrap();
    };

    send(
        "SessionStart",
        serde_json::json!({
            "session_id": "sess-root",
            "effort": { "level": "high" },
        }),
    );
    let before =
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-root")
            .expect("root sidecar");
    assert_eq!(before.context.effort.as_deref(), Some("high"));

    send(
        "PermissionRequest",
        serde_json::json!({
            "session_id": "sess-root",
            "agent_id": "child-1",
            "tool_name": "AskUserQuestion",
            "permission_mode": "auto",
            "effort": { "level": "medium" },
            "context_window": { "context_window_size": 1_000_000 },
        }),
    );
    let after = crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-root")
        .expect("root sidecar");
    assert_eq!(after.context.effort.as_deref(), Some("high"));
    assert_eq!(after.context.tokens, None);

    send(
        "PermissionRequest",
        serde_json::json!({
            "session_id": "sess-clean",
            "agent_id": "child-2",
            "tool_name": "AskUserQuestion",
            "effort": { "level": "medium" },
        }),
    );
    assert!(
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-clean")
            .is_none()
    );
}

impl crate::agents::capabilities::InstallationCapability for SessionEndRefreshAdapter {}
impl crate::agents::capabilities::LaunchCapability for SessionEndRefreshAdapter {}
impl crate::agents::capabilities::SessionCapability for SessionEndRefreshAdapter {}
impl crate::agents::capabilities::TranscriptCapability for SessionEndRefreshAdapter {}
impl crate::agents::capabilities::AccountCapability for SessionEndRefreshAdapter {}
impl crate::agents::capabilities::SpendingCapability for SessionEndRefreshAdapter {}
impl crate::agents::capabilities::RuntimeControlCapability for SessionEndRefreshAdapter {}
