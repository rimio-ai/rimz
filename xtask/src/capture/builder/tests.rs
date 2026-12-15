use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::capture::recipe::{
    BinarySpec, BuilderSpec, CredentialMode, CredentialsSpec, DriveSpec, HookRouteKind, HooksSpec,
    IsolationSpec, PathRoot, ScenarioMode, ScratchRootKind, SqliteBuilderSpec,
    TranscriptChannelKind,
};

fn test_recipe() -> (Recipe, ScenarioRecipe) {
    let scenario = ScenarioRecipe {
        slug: "turn_ends".to_owned(),
        requires_credentials: true,
        real_login: false,
        mode: ScenarioMode::Tmux,
        citation_anchors: vec!["#event-catalog".to_owned()],
        citation_note: Some("fixture".to_owned()),
        install_hooks: Some(true),
        trusted: Some(true),
        scratch_root: None,
        init_git: None,
        extra_args: Vec::new(),
        replace_default_args: false,
        extra_env: BTreeMap::new(),
        config_json_merge: None,
        fault_stub: None,
        workspace_files: BTreeMap::new(),
        seed_files: Vec::new(),
        extra_workspaces: Vec::new(),
        keep_credential: false,
        db_workspace: None,
        other_workspace: None,
        steps: Vec::new(),
    };
    let recipe = Recipe {
        adapter: "opencode".to_owned(),
        display_name: "OpenCode".to_owned(),
        citation_doc: "docs/externals/agent-adapter/opencode-reference.md".to_owned(),
        default_citation_anchors: vec!["#opencode-2-events-and-http".to_owned()],
        dry_run_only: false,
        binary: BinarySpec {
            program: "opencode".to_owned(),
            search_paths: Vec::new(),
            version_args: vec!["--version".to_owned()],
        },
        isolation: IsolationSpec {
            provider_home_rel: Some(".provider".to_owned()),
            provider_home_env: None,
            scratch_root: ScratchRootKind::Tmp,
            base_env: BTreeMap::new(),
            init_git: false,
            seed_files: Vec::new(),
            trust_file: None,
            real_home_leak_dirs: Vec::new(),
            leak_ignore_dirs: Vec::new(),
            leak_ignore_files: Vec::new(),
            config_root: PathRoot::ProviderHome,
            config_path: None,
        },
        credentials: CredentialsSpec {
            env_var: None,
            mode: CredentialMode::None,
            target_env: None,
            db_rel_path: None,
            init_commands: Vec::new(),
            table: None,
            scrub_json_fields: Vec::new(),
            scrub_placeholder: None,
            dest_root: PathRoot::ProviderHome,
            dest_rel_path: None,
            forbid_rotation: false,
            forbid_logout: true,
            forbidden_scratch_files: Vec::new(),
        },
        hooks: HooksSpec {
            install_command: Vec::new(),
            route: HookRouteKind::RimzBinEnv,
            forward_to_rimz: true,
            shim_name: None,
            expected_installed_files: Vec::new(),
            snapshot_files: Vec::new(),
        },
        drive: DriveSpec {
            cols: 120,
            rows: 35,
            default_args: Vec::new(),
            exit_hold_ms: 1000,
            ready_hook: None,
            ready_pane: None,
            ready_timeout_secs: 30,
            ready_settle_ms: 500,
            quit_text: None,
            quit_keys: Vec::new(),
            dry_run_args: None,
            dry_run_timeout_secs: 15,
        },
        builder: BuilderSpec {
            workspace: "/workspace/sample".to_owned(),
            transcript_globs: vec!["transcripts/*.jsonl".to_owned()],
            transcript_channel: TranscriptChannelKind::Transcript,
            file_globs: vec!["meta.json".to_owned()],
            sqlite_files: vec![SqliteBuilderSpec {
                root: PathRoot::Home,
                path: ".local/share/opencode/opencode.db".to_owned(),
                include_tables: vec!["session_v2".to_owned()],
                credential_table: Some("credential".to_owned()),
                json_columns: vec!["data".to_owned()],
                workspace_literal_columns: vec!["directory".to_owned()],
            }],
            dedup_statusline: true,
            keep_prompts: false,
            id_prefixes: vec!["ses".to_owned(), "msg".to_owned()],
            workspace_slug_replace: true,
            workspace_literal_fields: vec!["cwd".to_owned(), "worktree_path".to_owned()],
            chunk_list_fields: Vec::new(),
        },
        scenarios: vec![scenario.clone()],
        skip: Vec::new(),
    };
    (recipe, scenario)
}

#[test]
fn builder_tokenizes_paths_maps_jsonl_and_builds_sqlite_steps() {
    let dir = TempDir::new().unwrap();
    let raw_dir = dir.path();
    let scratch_home = "/tmp/cap-xyz/home";
    let scratch_provider = "/tmp/cap-xyz/home/.provider";
    let scratch_ws = "/tmp/cap-xyz/ws";

    let meta = RawMeta {
        scenario: "turn_ends".to_owned(),
        adapter: "opencode".to_owned(),
        version: "2.5.1".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: scratch_home.to_owned(),
        scratch_provider_home: scratch_provider.to_owned(),
        scratch_workspace: scratch_ws.to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: Some(2),
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: vec!["Say OK".to_owned()],
        session_ids: vec!["ses_real12345678".to_owned()],
    };
    let meta_json = serde_json::to_string_pretty(&meta).unwrap();
    assert!(!meta_json.contains("fixture-redacted-val"));
    assert!(!meta_json.contains("extra_secrets"));
    std::fs::write(raw_dir.join("meta.json"), meta_json).unwrap();

    let tr_path = raw_dir.join("files/provider_home/transcripts/run.jsonl");
    std::fs::create_dir_all(tr_path.parent().unwrap()).unwrap();
    std::fs::write(
        &tr_path,
        format!(
            "{}\n",
            json!({
                "role": "user",
                "text": "hello from /tmp/cap-xyz/home/.provider/note and user@host.example",
                "session": "ses_real12345678"
            })
        ),
    )
    .unwrap();

    let snap_db = raw_dir.join("snapshots/seq-0002/home/.local/share/opencode/opencode.db");
    std::fs::create_dir_all(snap_db.parent().unwrap()).unwrap();
    let conn = Connection::open(&snap_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, data TEXT);
         CREATE TABLE credential (id TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session_v2 (id, directory, data) VALUES (?1, ?2, ?3)",
        (
            "ses_real12345678",
            scratch_ws,
            r#"{"marker":"fixture-redacted-val","note":"/tmp/cap-xyz/home/file"}"#,
        ),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO credential (id, value) VALUES ('c1', '{\"access\":\"fixture-redacted-val\"}')",
        [],
    )
    .unwrap();
    drop(conn);

    let ev1 = RawEvent {
        seq: 1,
        ts_ms: 1_797_033_600_100,
        channel: "hook".to_owned(),
        event: Some("chat_message".to_owned()),
        payload: json!({
            "hook_event_name": "chat_message",
            "session_id": "ses_real12345678",
            "cwd": scratch_ws,
            "transcript_path": format!("{scratch_provider}/transcripts/run.jsonl"),
            "prompt": "Say OK"
        }),
        transcript_lines: BTreeMap::from([("transcripts/run.jsonl".to_owned(), 1)]),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: BTreeMap::new(),
    };
    let mut sqlite_snaps = BTreeMap::new();
    sqlite_snaps.insert(
        "home:.local/share/opencode/opencode.db".to_owned(),
        "snapshots/seq-0002/home/.local/share/opencode/opencode.db".to_owned(),
    );
    let ev2 = RawEvent {
        seq: 2,
        ts_ms: 1_797_033_601_200,
        channel: "hook".to_owned(),
        event: Some("session_idle".to_owned()),
        payload: json!({
            "hook_event_name": "session_idle",
            "session_id": "ses_real12345678",
            "cwd": scratch_ws,
            "worktree_path": scratch_ws,
            "is_error": false
        }),
        transcript_lines: BTreeMap::from([("transcripts/run.jsonl".to_owned(), 1)]),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: sqlite_snaps,
    };
    let ev3_after_preserve = RawEvent {
        seq: 3,
        ts_ms: 1_797_033_605_000,
        channel: "hook".to_owned(),
        event: Some("session_ended".to_owned()),
        payload: json!({
            "hook_event_name": "session_ended",
            "session_id": "ses_real12345678"
        }),
        transcript_lines: BTreeMap::new(),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: BTreeMap::new(),
    };
    std::fs::write(
        raw_dir.join("events.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&ev1).unwrap(),
            serde_json::to_string(&ev2).unwrap(),
            serde_json::to_string(&ev3_after_preserve).unwrap()
        ),
    )
    .unwrap();

    let (recipe, scenario) = test_recipe();
    let sample = build_sample_from_raw(
        &recipe,
        &scenario,
        raw_dir,
        &["fixture-redacted-val".to_owned()],
    )
    .unwrap();
    let rendered = serde_json::to_string_pretty(&sample).unwrap();

    assert_eq!(sample["adapter"], "opencode");
    assert_eq!(sample["version"], "2.5.1");
    assert_eq!(sample["scenario"], "turn_ends");
    assert_eq!(sample["provenance"], "captured");
    assert!(
        sample["citation"].as_str().unwrap().contains("2026-12-13"),
        "citation missing capture date: {}",
        sample["citation"]
    );
    assert!(
        !rendered.contains("/tmp/cap-xyz"),
        "scratch path leaked into sample:\n{rendered}"
    );
    assert!(
        !rendered.contains("fixture-redacted-val"),
        "secret leaked into sample:\n{rendered}"
    );
    assert!(
        !rendered.contains("user@host.example"),
        "email leaked into sample:\n{rendered}"
    );
    assert!(
        !rendered.contains("ses_real12345678"),
        "raw session id leaked into sample:\n{rendered}"
    );
    assert!(
        !rendered.contains("session_ended"),
        "events past preserve_seq must be cut:\n{rendered}"
    );

    let steps = sample["steps"].as_array().unwrap();
    let has_transcript = steps
        .iter()
        .any(|step| step["channel"]["type"] == "transcript");
    let sqlite_step = steps
        .iter()
        .find(|step| step["channel"]["type"] == "sqlite")
        .expect("expected sqlite step");
    let hook1 = steps
        .iter()
        .find(|step| step["channel"]["event"] == "chat_message")
        .expect("expected chat_message hook");

    assert!(has_transcript);
    assert_eq!(
        hook1["channel"]["payload"]["transcript_path"],
        "{{provider_home}}/transcripts/run.jsonl"
    );
    assert_eq!(hook1["channel"]["payload"]["cwd"], "/workspace/sample");
    assert_eq!(sqlite_step["channel"]["root"], "home");
    assert_eq!(
        sqlite_step["channel"]["path"],
        ".local/share/opencode/opencode.db"
    );
    assert!(sqlite_step["channel"]["tables"]["session_v2"].is_object());
    assert!(sqlite_step["channel"]["tables"]["credential"].is_null());
    assert_eq!(
        sqlite_step["channel"]["tables"]["session_v2"]["rows"][0]["directory"],
        "/workspace/sample"
    );
}

#[test]
fn sanitizer_scrubs_scratch_path_split_across_string_chunks() {
    let (mut recipe, scenario) = test_recipe();
    recipe.builder.chunk_list_fields = vec!["texts".to_owned(), "args".to_owned()];
    let meta = RawMeta {
        scenario: "turn_ends".to_owned(),
        adapter: "deepseek".to_owned(),
        version: "0.21.1".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: "/tmp/cap-xyz/home".to_owned(),
        scratch_provider_home: "/tmp/cap-xyz/home/.dsh".to_owned(),
        scratch_workspace: "/tmp/cap-xyz/ws".to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: None,
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    let mut sanitizer = Sanitizer::new(&recipe, &scenario, &meta, &[]);
    let input = json!({
        "type": "assistant/message",
        "data": {
            "stream": [
                {
                    "type": "text-chunks",
                    "texts": ["Look at /tmp/cap-", "xyz/ws/note.txt done"],
                    "dt": [0, 12]
                },
                {
                    "type": "text-chunks",
                    "texts": ["hello ", "world"],
                    "dt": [0, 5]
                }
            ]
        }
    });
    let cleaned = sanitizer.sanitize_value(&input, None);
    let rendered = serde_json::to_string(&cleaned).unwrap();
    assert!(
        !rendered.contains("/tmp/cap-"),
        "split scratch path leaked across chunks: {rendered}"
    );
    assert_eq!(
        cleaned["data"]["stream"][0]["texts"],
        json!(["Look at {{workspace}}", "/note.txt done"])
    );
    assert_eq!(
        cleaned["data"]["stream"][1]["texts"],
        json!(["hello ", "world"])
    );
}

#[test]
fn builder_rewrites_both_leading_dash_and_trimmed_workspace_slugs() {
    let (recipe, mut scenario) = test_recipe();
    scenario.other_workspace = Some("/workspace/other".to_owned());
    let meta = RawMeta {
        scenario: "spend_project_origin".to_owned(),
        adapter: "grok".to_owned(),
        version: "2.0.21".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: "/tmp/rimz-cap-abc123/home".to_owned(),
        scratch_provider_home: "/tmp/rimz-cap-abc123/home/.grok".to_owned(),
        scratch_workspace: "/tmp/rimz-cap-abc123/ws".to_owned(),
        scratch_other_workspaces: BTreeMap::from([(
            "outside".to_owned(),
            "/tmp/rimz-cap-abc123/outside".to_owned(),
        )]),
        preserve_seq: None,
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    let mut sanitizer = Sanitizer::new(&recipe, &scenario, &meta, &[]);
    assert_eq!(
        sanitizer.sanitize_str("projects/-tmp-rimz-cap-abc123-ws/run.jsonl", false),
        "projects/-workspace-sample/run.jsonl"
    );
    assert_eq!(
        sanitizer.sanitize_str(
            "agent-host/projects/tmp-rimz-cap-abc123-ws/agent-transcripts/run.jsonl",
            false
        ),
        "agent-host/projects/workspace-sample/agent-transcripts/run.jsonl"
    );
    assert_eq!(
        sanitizer.sanitize_str(
            "agent-host/projects/tmp-rimz-cap-abc123-outside/agent-transcripts/run.jsonl",
            false
        ),
        "agent-host/projects/workspace-other/agent-transcripts/run.jsonl"
    );
}

#[test]
fn builder_materializes_empty_transcript_referenced_by_hook() {
    let dir = TempDir::new().unwrap();
    let raw_dir = dir.path();
    let scratch_home = "/tmp/cap-empty/home";
    let scratch_provider = "/tmp/cap-empty/home/.grok";
    let scratch_ws = "/tmp/cap-empty/ws";

    let meta = RawMeta {
        scenario: "side_question".to_owned(),
        adapter: "grok".to_owned(),
        version: "2.0.21".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: scratch_home.to_owned(),
        scratch_provider_home: scratch_provider.to_owned(),
        scratch_workspace: scratch_ws.to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: Some(2),
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    std::fs::write(
        raw_dir.join("meta.json"),
        serde_json::to_string_pretty(&meta).unwrap(),
    )
    .unwrap();

    let empty_tr = raw_dir.join("files/provider_home/transcripts/side.jsonl");
    std::fs::create_dir_all(empty_tr.parent().unwrap()).unwrap();
    std::fs::write(&empty_tr, "").unwrap();

    let later_tr = raw_dir.join("files/provider_home/transcripts/main.jsonl");
    std::fs::write(&later_tr, format!("{}\n", json!({"role": "assistant"}))).unwrap();

    let ev1 = RawEvent {
        seq: 1,
        ts_ms: 1_797_033_600_100,
        channel: "hook".to_owned(),
        event: Some("SessionStart".to_owned()),
        payload: json!({
            "hookEventName": "session_start",
            "transcriptPath": format!("{scratch_provider}/transcripts/side.jsonl")
        }),
        transcript_lines: BTreeMap::from([("transcripts/side.jsonl".to_owned(), 0)]),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: BTreeMap::new(),
    };
    let ev2 = RawEvent {
        seq: 2,
        ts_ms: 1_797_033_600_500,
        channel: "hook".to_owned(),
        event: Some("Stop".to_owned()),
        payload: json!({
            "hookEventName": "stop",
            "transcriptPath": format!("{scratch_provider}/transcripts/main.jsonl")
        }),
        transcript_lines: BTreeMap::from([("transcripts/main.jsonl".to_owned(), 1)]),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: BTreeMap::new(),
    };
    std::fs::write(
        raw_dir.join("events.jsonl"),
        format!(
            "{}\n{}\n",
            serde_json::to_string(&ev1).unwrap(),
            serde_json::to_string(&ev2).unwrap()
        ),
    )
    .unwrap();

    let (mut recipe, scenario) = test_recipe();
    recipe.builder.sqlite_files.clear();
    let sample = build_sample_from_raw(&recipe, &scenario, raw_dir, &[]).unwrap();
    let steps = sample["steps"].as_array().unwrap();
    let side_step = steps.iter().find(|step| {
        step["channel"]["type"] == "transcript"
            && step["channel"]["path"] == "transcripts/side.jsonl"
    });
    assert!(
        side_step.is_some(),
        "expected empty transcript step for referenced side.jsonl: {steps:#?}"
    );
    assert_eq!(side_step.unwrap()["channel"]["rows"], json!([]));
    let main_step = steps.iter().find(|step| {
        step["channel"]["type"] == "transcript"
            && step["channel"]["path"] == "transcripts/main.jsonl"
    });
    assert_eq!(
        main_step.unwrap()["channel"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn builder_separates_pre_event_snapshots_from_primary_offset_and_dedups_sqlite() {
    let dir = TempDir::new().unwrap();
    let raw_dir = dir.path();
    let scratch_home = "/tmp/cap-sep/home";
    let scratch_provider = "/tmp/cap-sep/home/.provider";
    let scratch_ws = "/tmp/cap-sep/ws";

    let meta = RawMeta {
        scenario: "tool_progress".to_owned(),
        adapter: "opencode".to_owned(),
        version: "2.5.1".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: scratch_home.to_owned(),
        scratch_provider_home: scratch_provider.to_owned(),
        scratch_workspace: scratch_ws.to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: Some(2),
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    std::fs::write(
        raw_dir.join("meta.json"),
        serde_json::to_string_pretty(&meta).unwrap(),
    )
    .unwrap();

    for seq in ["seq-0001", "seq-0002"] {
        let snap_db = raw_dir.join(format!(
            "snapshots/{seq}/home/.local/share/opencode/opencode.db"
        ));
        std::fs::create_dir_all(snap_db.parent().unwrap()).unwrap();
        let conn = Connection::open(&snap_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_v2 (id, directory) VALUES ('ses_real12345678', ?1)",
            (scratch_ws,),
        )
        .unwrap();
    }

    let ev1 = RawEvent {
        seq: 1,
        ts_ms: 1_797_033_600_100,
        channel: "hook".to_owned(),
        event: Some("tool_after".to_owned()),
        payload: json!({
            "hook_event_name": "tool_after",
            "session_id": "ses_real12345678",
            "tool_name": "read"
        }),
        transcript_lines: BTreeMap::new(),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: BTreeMap::from([(
            "home:.local/share/opencode/opencode.db".to_owned(),
            "snapshots/seq-0001/home/.local/share/opencode/opencode.db".to_owned(),
        )]),
    };
    let ev2 = RawEvent {
        seq: 2,
        ts_ms: 1_797_033_601_100,
        channel: "hook".to_owned(),
        event: Some("tool_after".to_owned()),
        payload: json!({
            "hook_event_name": "tool_after",
            "session_id": "ses_real12345678",
            "tool_name": "edit"
        }),
        transcript_lines: BTreeMap::new(),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: BTreeMap::from([(
            "home:.local/share/opencode/opencode.db".to_owned(),
            "snapshots/seq-0002/home/.local/share/opencode/opencode.db".to_owned(),
        )]),
    };
    std::fs::write(
        raw_dir.join("events.jsonl"),
        format!(
            "{}\n{}\n",
            serde_json::to_string(&ev1).unwrap(),
            serde_json::to_string(&ev2).unwrap()
        ),
    )
    .unwrap();

    let (recipe, scenario) = test_recipe();
    let sample = build_sample_from_raw(&recipe, &scenario, raw_dir, &[]).unwrap();
    let steps = sample["steps"].as_array().unwrap();

    let sqlite_steps: Vec<&Value> = steps
        .iter()
        .filter(|s| s["channel"]["type"] == "sqlite")
        .collect();
    assert_eq!(
        sqlite_steps.len(),
        1,
        "identical consecutive sqlite snapshots should be deduplicated: {steps:#?}"
    );
    let first_sqlite_offset = sqlite_steps[0]["offset_ms"].as_u64().unwrap();
    let first_hook_offset = steps
        .iter()
        .find(|s| s["channel"]["type"] == "hook")
        .unwrap()["offset_ms"]
        .as_u64()
        .unwrap();
    assert!(
        first_hook_offset > first_sqlite_offset,
        "primary hook offset ({first_hook_offset}) must strictly exceed pre-event sqlite offset ({first_sqlite_offset})"
    );
}

#[test]
fn sanitizer_preserves_object_keys_sharing_id_prefix_while_scrubbing_paths_and_secrets() {
    let (mut recipe, scenario) = test_recipe();
    recipe.builder.id_prefixes = vec!["tool".to_owned(), "agent".to_owned()];
    let meta = RawMeta {
        scenario: "permission_waiting".to_owned(),
        adapter: "antigravity".to_owned(),
        version: "1.5.30".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: "/tmp/cap-key/home".to_owned(),
        scratch_provider_home: "/tmp/cap-key/home/.provider".to_owned(),
        scratch_workspace: "/tmp/cap-key/ws".to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: None,
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    let mut sanitizer = Sanitizer::new(
        &recipe,
        &scenario,
        &meta,
        &["super-secret-token-xyz".to_owned()],
    );
    let input = json!({
        "tool_confirmation_pending": true,
        "agent_transcript_path": "/tmp/cap-key/home/.provider/transcripts/run.jsonl",
        "tool_call_id": "tool_real12345678",
        "agent_id": "agent_real87654321",
        "/tmp/cap-key/ws/super-secret-token-xyz": "ok",
        "12345678-1234-4123-8123-123456789abc": "12345678-1234-4123-8123-123456789abc"
    });
    let cleaned = sanitizer.sanitize_value(&input, None);
    let obj = cleaned.as_object().unwrap();
    assert_eq!(obj.get("tool_confirmation_pending"), Some(&json!(true)));
    assert_eq!(
        obj.get("agent_transcript_path"),
        Some(&json!("{{provider_home}}/transcripts/run.jsonl"))
    );
    assert_eq!(obj.get("agent_id"), Some(&json!("agent_sample_0001")));
    assert_eq!(obj.get("tool_call_id"), Some(&json!("tool_sample_0002")));
    assert!(obj.contains_key("{{workspace}}/<REDACTED_SECRET>"));
    assert_eq!(
        obj.get("00000000-0000-4000-8000-000000000001"),
        Some(&json!("00000000-0000-4000-8000-000000000001"))
    );
    assert!(!obj.contains_key("12345678-1234-4123-8123-123456789abc"));
}

#[test]
fn truncate_after_cuts_post_truncate_transcript_rows_and_static_files() {
    let dir = TempDir::new().unwrap();
    let raw_dir = dir.path();
    let scratch_home = "/tmp/cap-trunc/home";
    let scratch_provider = "/tmp/cap-trunc/home/.provider";
    let scratch_ws = "/tmp/cap-trunc/ws";

    let meta = RawMeta {
        scenario: "turn_starts".to_owned(),
        adapter: "grok".to_owned(),
        version: "2.0.21".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: scratch_home.to_owned(),
        scratch_provider_home: scratch_provider.to_owned(),
        scratch_workspace: scratch_ws.to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: Some(1),
        preserve_probes: Some(1),
        files_snapshotted_at_truncate: true,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    std::fs::write(
        raw_dir.join("meta.json"),
        serde_json::to_string_pretty(&meta).unwrap(),
    )
    .unwrap();
    std::fs::create_dir_all(raw_dir.join("probes")).unwrap();
    for (idx, body) in [(1, "probe_before_cut"), (2, "probe_after_cut")] {
        let probe = RawProbe {
            transport: "http".to_owned(),
            url: Some("https://example.invalid/usage".to_owned()),
            status: Some(200),
            body: Some(body.to_owned()),
            program: None,
            args: Vec::new(),
            exit_code: None,
            stdout: None,
            stderr: None,
        };
        std::fs::write(
            raw_dir.join(format!("probes/probe-{idx:04}.json")),
            serde_json::to_string_pretty(&probe).unwrap(),
        )
        .unwrap();
    }

    let tr_path = raw_dir.join("files/provider_home/transcripts/run.jsonl");
    std::fs::create_dir_all(tr_path.parent().unwrap()).unwrap();
    std::fs::write(
        &tr_path,
        format!("{}\n", json!({"role": "user", "text": "before_cut"})),
    )
    .unwrap();
    let pre_meta = raw_dir.join("files/provider_home/meta.json");
    std::fs::write(&pre_meta, r#"{"state":"before_cut_file"}"#).unwrap();

    let post_snap = raw_dir.join("snapshots/seq-0002/provider_home/meta.json");
    std::fs::create_dir_all(post_snap.parent().unwrap()).unwrap();
    std::fs::write(&post_snap, r#"{"state":"after_cut_file"}"#).unwrap();

    let ev1 = RawEvent {
        seq: 1,
        ts_ms: 1_797_033_600_100,
        channel: "hook".to_owned(),
        event: Some("UserPromptSubmit".to_owned()),
        payload: json!({"hook_event_name": "UserPromptSubmit"}),
        transcript_lines: BTreeMap::from([("transcripts/run.jsonl".to_owned(), 1)]),
        snapshots_saved: Vec::new(),
        sqlite_snapshots: BTreeMap::new(),
    };
    let ev2 = RawEvent {
        seq: 2,
        ts_ms: 1_797_033_601_000,
        channel: "hook".to_owned(),
        event: Some("Stop".to_owned()),
        payload: json!({"hook_event_name": "Stop", "note": "after_cut_should_not_appear"}),
        transcript_lines: BTreeMap::from([("transcripts/run.jsonl".to_owned(), 2)]),
        snapshots_saved: vec!["snapshots/seq-0002/provider_home/meta.json".to_owned()],
        sqlite_snapshots: BTreeMap::new(),
    };
    std::fs::write(
        raw_dir.join("events.jsonl"),
        format!(
            "{}\n{}\n",
            serde_json::to_string(&ev1).unwrap(),
            serde_json::to_string(&ev2).unwrap()
        ),
    )
    .unwrap();

    let (mut recipe, scenario) = test_recipe();
    recipe.builder.sqlite_files.clear();
    let sample = build_sample_from_raw(&recipe, &scenario, raw_dir, &[]).unwrap();
    let rendered = serde_json::to_string_pretty(&sample).unwrap();
    assert!(rendered.contains("before_cut"));
    assert!(rendered.contains("before_cut_file"));
    assert!(
        !rendered.contains("after_cut_should_not_appear"),
        "post-truncate event leaked:\n{rendered}"
    );
    assert!(
        !rendered.contains("after_cut_file"),
        "post-truncate static file snapshot leaked:\n{rendered}"
    );
    assert!(rendered.contains("probe_before_cut"));
    assert!(
        !rendered.contains("probe_after_cut"),
        "post-truncate probe leaked:\n{rendered}"
    );
}

#[test]
fn sanitizer_redacts_adjacent_string_array_elements_and_split_secrets() {
    let (mut recipe, scenario) = test_recipe();
    recipe.builder.chunk_list_fields = vec!["texts".to_owned(), "args".to_owned()];
    let meta = RawMeta {
        scenario: "turn_ends".to_owned(),
        adapter: "deepseek".to_owned(),
        version: "0.21.1".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: "/tmp/cap-xyz/home".to_owned(),
        scratch_provider_home: "/tmp/cap-xyz/home/.dsh".to_owned(),
        scratch_workspace: "/tmp/cap-xyz/ws".to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: None,
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    let mut sanitizer = Sanitizer::new(&recipe, &scenario, &meta, &["sec-val-999".to_owned()]);
    let input = json!({
        "adjacent_key": ["prefix", "sk-secret12345"],
        "adjacent_uuid": ["a", "12345678-1234-4123-8123-123456789abc"],
        "adjacent_prefixed": ["foo", "ses_real12345678"],
        "split_extra_secret": ["keep", "sec-", "val-999", "tail"],
        "split_known_ws": ["Look at /tmp/cap-", "xyz/ws/file.txt"],
        "chunk_key": { "texts": ["prefix ", "sk-sec", "ret12345"] },
        "chunk_uuid": { "texts": ["id=", "12345678-1234-", "4123-8123-123456789abc"] },
        "chunk_prefixed": { "texts": ["sid=", "ses_re", "al12345678"] },
        "chunk_args": { "args": ["/t", "mp/scratch/run"] }
    });
    let cleaned = sanitizer.sanitize_value(&input, None);
    let rendered = serde_json::to_string(&cleaned).unwrap();
    for leaked in [
        "sk-secret12345",
        "ret12345",
        "12345678-1234-4123-8123-123456789abc",
        "4123-8123-123456789abc",
        "ses_real12345678",
        "al12345678",
        "sec-val-999",
        "/tmp/cap-",
        "mp/scratch/run",
    ] {
        assert!(
            !rendered.contains(leaked),
            "sensitive value `{leaked}` leaked in string array output: {rendered}"
        );
    }
    assert_eq!(cleaned["adjacent_key"], json!(["prefix", "<REDACTED_KEY>"]));
    assert_eq!(
        cleaned["adjacent_uuid"],
        json!(["a", "00000000-0000-4000-8000-000000000001"])
    );
    assert_eq!(
        cleaned["adjacent_prefixed"],
        json!(["foo", "ses_sample_0001"])
    );
    assert_eq!(
        cleaned["split_extra_secret"],
        json!(["keep", "<REDACTED_SECRET>", "", "tail"])
    );
    assert_eq!(
        cleaned["split_known_ws"],
        json!(["Look at {{workspace}}", "/file.txt"])
    );
    assert_eq!(
        cleaned["chunk_key"]["texts"],
        json!(["prefix ", "<REDACTED_KEY>", ""])
    );
    assert_eq!(
        cleaned["chunk_uuid"]["texts"],
        json!(["id=", "00000000-0000-4000-8000-000000000001", ""])
    );
    assert_eq!(
        cleaned["chunk_prefixed"]["texts"],
        json!(["sid=", "ses_sample_0001", ""])
    );
    assert_eq!(
        cleaned["chunk_args"]["args"],
        json!(["{{workspace}}/tmp", ""])
    );
}

#[test]
fn sanitizer_keeps_non_crossing_string_arrays_and_scrubs_chunk_lists() {
    let (mut recipe, scenario) = test_recipe();
    recipe.builder.id_prefixes.push("tool".to_owned());
    recipe.builder.chunk_list_fields = vec!["texts".to_owned(), "args".to_owned()];
    let meta = RawMeta {
        scenario: "turn_ends".to_owned(),
        adapter: "deepseek".to_owned(),
        version: "0.21.1".to_owned(),
        captured_date: "2026-12-13".to_owned(),
        scratch_home: "/tmp/cap-xyz/home".to_owned(),
        scratch_provider_home: "/tmp/cap-xyz/home/.dsh".to_owned(),
        scratch_workspace: "/tmp/cap-xyz/ws".to_owned(),
        scratch_other_workspaces: BTreeMap::new(),
        preserve_seq: None,
        preserve_probes: None,
        files_snapshotted_at_truncate: false,
        prompts: Vec::new(),
        session_ids: Vec::new(),
    };
    let mut sanitizer = Sanitizer::new(&recipe, &scenario, &meta, &[]);
    let input = json!({
        "bearer_adjacent": ["Bearer tok", "Bearer secret12345678"],
        "bearer_bare_prefix": ["Bearer ", "Bearer secret12345678"],
        "sk_short_then_bearer": ["sk-abc", "Bearer secret12345678"],
        "github_tok_then_bearer": ["ghp_abc", "Bearer secret12345678"],
        "ses_short_then_bearer": ["ses_1234", "Bearer secret12345678"],
        "ws_path_then_sk": ["/tmp/cap-xyz/ws/ghp_token", "sk-secret12345"],
        "argv_ls_tmp": ["ls", "/tmp/", "--all"],
        "argv_find_tmp": ["find", "/tmp/", "-name", "foo"],
        "argv_sk_flag": ["sk-1234", "-v"],
        "argv_user_email": ["--user-", "alice@corp.com"],
        "opencode_tool_types": ["tool_use", "tool_result"],
        "path_and_key": ["/tmp/cap-xyz/ws/src", "sk-secret12345"],
        "path_and_uuid": ["/tmp/cap-xyz/ws/src", "12345678-1234-4123-8123-123456789abc"],
        "path_and_id": ["/tmp/cap-xyz/ws/src", "ses_real12345678"],
        "path_list": ["/tmp/cap-xyz/ws", "/tmp/cap-xyz/ws-outside"],
        "adjacent_tmp_roots": ["/tmp/", "/tmp/other"],
        "ls_and_arg": ["-rw-r--r-- 1 alice staff 17 Dec 11 note.txt", "next_arg"],
        "chunk_ls_prefixed": { "texts": ["stdout", "-rw-r--r-- 1 ", "alice staff 17 Dec 11 note.txt"] },
        "chunk_ls_split": { "texts": ["-rw-r--r-- 1 ", "alice ", "staff 4.0K"] },
        "chunk_email_local": { "texts": ["alice.", "smith@corp.com"] },
        "chunk_email_three": { "texts": ["alice", ".", "smith@corp.com"] },
        "chunk_email_domain": { "texts": ["alice@corp", ".com"] },
        "chunk_host_prefix": { "texts": ["run in ", "/ho", "me/alice/project"] },
        "chunk_utf8": { "texts": ["café ", "/ho", "me/alice/p", " — ok"] }
    });
    let cleaned = sanitizer.sanitize_value(&input, None);
    let rendered = serde_json::to_string(&cleaned).unwrap();
    for leaked in [
        "secret12345678",
        "sk-secret12345",
        "-secret12345",
        "12345678-1234-4123-8123-123456789abc",
        "ses_real12345678",
        "alice.",
        "alice@corp",
        "smith@corp.com",
        "alice staff",
        "alice",
        "staff",
    ] {
        assert!(
            !rendered.contains(leaked),
            "sensitive value `{leaked}` leaked in string array output: {rendered}"
        );
    }
    assert_eq!(
        cleaned["bearer_adjacent"],
        json!(["<REDACTED_BEARER>", "<REDACTED_BEARER>"])
    );
    assert_eq!(
        cleaned["bearer_bare_prefix"],
        json!(["<REDACTED_BEARER>", "<REDACTED_BEARER>"])
    );
    assert_eq!(
        cleaned["sk_short_then_bearer"],
        json!(["<REDACTED_KEY>", "<REDACTED_BEARER>"])
    );
    assert_eq!(
        cleaned["github_tok_then_bearer"],
        json!(["<REDACTED_GHP>", "<REDACTED_BEARER>"])
    );
    assert_eq!(
        cleaned["ses_short_then_bearer"],
        json!(["ses_1234", "<REDACTED_BEARER>"])
    );
    assert_eq!(
        cleaned["ws_path_then_sk"],
        json!(["{{workspace}}/<REDACTED_GHP>", "<REDACTED_KEY>"])
    );
    assert_eq!(
        cleaned["argv_ls_tmp"],
        json!(["ls", "{{workspace}}/tmp", "--all"])
    );
    assert_eq!(
        cleaned["argv_find_tmp"],
        json!(["find", "{{workspace}}/tmp", "-name", "foo"])
    );
    assert_eq!(cleaned["argv_sk_flag"], json!(["<REDACTED_KEY>", "-v"]));
    assert_eq!(
        cleaned["argv_user_email"],
        json!(["--user-", "<REDACTED_EMAIL>"])
    );
    assert_eq!(
        cleaned["opencode_tool_types"],
        json!(["tool_use", "tool_result"])
    );
    assert_eq!(
        cleaned["path_and_key"],
        json!(["{{workspace}}/src", "<REDACTED_KEY>"])
    );
    assert_eq!(
        cleaned["path_and_uuid"],
        json!(["{{workspace}}/src", "00000000-0000-4000-8000-000000000001"])
    );
    assert_eq!(
        cleaned["path_and_id"],
        json!(["{{workspace}}/src", "ses_sample_0001"])
    );
    assert_eq!(
        cleaned["path_list"],
        json!(["{{workspace}}", "{{workspace}}-outside"])
    );
    assert_eq!(
        cleaned["adjacent_tmp_roots"],
        json!(["{{workspace}}/tmp", "{{workspace}}/tmp"])
    );
    assert_eq!(
        cleaned["ls_and_arg"],
        json!(["-rw-r--r-- 1 user user 17 Dec 11 note.txt", "next_arg"])
    );
    assert_eq!(
        cleaned["chunk_ls_prefixed"]["texts"],
        json!(["stdout", "-rw-r--r-- 1 ", "user user 17 Dec 11 note.txt"])
    );
    assert_eq!(
        cleaned["chunk_ls_split"]["texts"],
        json!(["-rw-r--r-- 1 ", "user user", " 4.0K"])
    );
    assert_eq!(
        cleaned["chunk_email_local"]["texts"],
        json!(["<REDACTED_EMAIL>", ""])
    );
    assert_eq!(
        cleaned["chunk_email_three"]["texts"],
        json!(["<REDACTED_EMAIL>", "", ""])
    );
    assert_eq!(
        cleaned["chunk_email_domain"]["texts"],
        json!(["<REDACTED_EMAIL>", ""])
    );
    assert_eq!(
        cleaned["chunk_host_prefix"]["texts"],
        json!(["run in ", "{{home}}/redacted", ""])
    );
    assert_eq!(
        cleaned["chunk_utf8"]["texts"],
        json!(["café ", "{{home}}/redacted", "", " — ok"])
    );
}
