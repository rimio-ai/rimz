use super::*;
use std::time::Duration;

fn write_wal_turn_model_db(session_dir: &Path, json_value: &str) -> Connection {
    let db_path = session_dir.join("session.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);")
        .unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES ('agentHost:turnModel', ?1)",
        [json_value],
    )
    .unwrap();
    conn
}

#[test]
fn sidecars_and_wal_sqlite_context_window_parse_without_contending() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("agent-host/sessions/s1");
    fs::create_dir_all(&session_dir).unwrap();

    fs::write(
        session_dir.join("meta.json"),
        r#"{"schemaVersion":1,"sessionId":"s1","origin":"host-native","createdAtMs":1796167459943,"updatedAtMs":1796167517459,"title":"Check tests","isArchived":false,"workspacePaths":["/workspace/project"]}"#,
    )
    .unwrap();
    fs::write(session_dir.join("grok-session-model"), "grok-4.7\n").unwrap();
    fs::write(session_dir.join("grok-session-effort"), "grok-4.7\n").unwrap();
    fs::write(session_dir.join("grok-fork"), "parent-1").unwrap();

    let meta = read_meta(&session_dir, "s1").expect("valid meta");
    assert_eq!(meta.title().as_deref(), Some("Check tests"));
    assert_eq!(
        meta.primary_workspace().as_deref(),
        Some("/workspace/project")
    );
    assert!(read_meta(&session_dir, "other").is_none());

    assert_eq!(read_model(&session_dir).as_deref(), Some("grok-4.7"));
    assert_eq!(read_effort_state(&session_dir), Some(None));
    assert_eq!(read_effort_state(&session_dir).flatten(), None);
    assert_eq!(read_fork_parent(&session_dir).as_deref(), Some("parent-1"));

    fs::write(session_dir.join("grok-session-effort"), "grok-4.6\nhigh\n").unwrap();
    assert_eq!(
        read_effort_state(&session_dir).flatten().as_deref(),
        Some("high")
    );

    // Keep WAL writer connection open so tables sit in the uncheckpointed WAL.
    let _writer = write_wal_turn_model_db(
        &session_dir,
        r#"{"modelId":"grok-4.7","parameters":[{"id":"context","value":"256k"},{"id":"reasoning_effort","value":"medium"}]}"#,
    );
    assert!(session_dir.join("session.sqlite-wal").exists());
    assert_eq!(read_context_window(&session_dir), Some(256_000));

    // Child `turnModel` without context parameter yields None and never leaks modelId.
    let child_dir = dir.path().join("agent-host/sessions/child-1");
    fs::create_dir_all(&child_dir).unwrap();
    let _child_writer = write_wal_turn_model_db(&child_dir, r#"{"modelId":"grok-4.7-medium"}"#);
    assert_eq!(read_context_window(&child_dir), None);
}

#[test]
fn combined_stat_tracks_wal_and_sidecars_and_stays_stable_when_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("agent-host/sessions/s1");
    let transcript = dir
        .path()
        .join("agent-host/projects/work/agent-transcripts/s1/s1.jsonl");
    fs::create_dir_all(&session_dir).unwrap();
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(&transcript, "").unwrap();
    fs::write(session_dir.join("meta.json"), "{}").unwrap();
    fs::write(session_dir.join("session.sqlite"), b"db").unwrap();

    let initial = combined_stat(Some(&transcript), Some(&session_dir)).unwrap();
    assert_eq!(
        combined_stat(Some(&transcript), Some(&session_dir)).unwrap(),
        initial
    );

    let wal = session_dir.join("session.sqlite-wal");
    fs::write(&wal, b"wal-frame-1").unwrap();
    let with_wal = combined_stat(Some(&transcript), Some(&session_dir)).unwrap();
    assert_ne!(with_wal, initial);

    // `-shm` stays outside the stat gate.
    fs::write(session_dir.join("session.sqlite-shm"), b"shm").unwrap();
    assert_eq!(
        combined_stat(Some(&transcript), Some(&session_dir)).unwrap(),
        with_wal
    );

    // Works even when no transcript exists yet (e.g. right after `SessionStart new`).
    assert!(combined_stat(None, Some(&session_dir)).is_some());
}

#[test]
fn full_scan_discovers_root_sessions_filters_subagents_and_caches_stats() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".grok");
    let workspace = PathBuf::from("/workspace/project");
    let other_workspace = PathBuf::from("/workspace/other");

    let write_session = |id: &str, ws: &Path, archived: bool, with_transcript: bool| {
        let sdir = home.join("agent-host/sessions").join(id);
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            sdir.join("meta.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "sessionId": id,
                "origin": "host-native",
                "createdAtMs": 1_796_167_459_943_i64,
                "updatedAtMs": 1_796_167_517_459_i64,
                "title": format!("title-{id}"),
                "isArchived": archived,
                "workspacePaths": [ws],
            })
            .to_string(),
        )
        .unwrap();
        if with_transcript {
            let slug = paths::workspace_slug(ws).unwrap();
            let tpath = home
                .join("agent-host/projects")
                .join(slug)
                .join("agent-transcripts")
                .join(id)
                .join(format!("{id}.jsonl"));
            fs::create_dir_all(tpath.parent().unwrap()).unwrap();
            fs::write(&tpath, "{\"role\":\"user\",\"message\":{\"content\":[]}}\n").unwrap();
        }
    };

    write_session("root-1", &workspace, false, true);
    write_session("child-1", &workspace, false, true);
    fs::create_dir_all(home.join("agent-host/grok-task-depths")).unwrap();
    fs::write(home.join("agent-host/grok-task-depths/child-1"), "1").unwrap();
    write_session("no-transcript", &workspace, false, false);
    write_session("archived-1", &workspace, true, true);
    write_session("other-ws", &other_workspace, false, true);

    let mut snapshot = GrokDiscoverySnapshot::default();
    let key = DiscoveryKey {
        home: home.clone(),
        workspaces: normalized_workspace_inputs(&[&workspace]),
    };
    let t0 = Instant::now();
    let first = snapshot.refresh(key.clone(), t0);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].session_id.as_str(), "root-1");
    assert_eq!(first[0].workspace, workspace);
    assert_eq!(first[0].projection, LocalSessionProjection::IdentityOnly);
    assert_eq!(snapshot.work.full_scans, 1);
    let parses_after_first = snapshot.work.candidate_parses;

    // Second pass within backstop hits stat cache with zero rescan/reparse.
    let second = snapshot.refresh(key.clone(), t0 + Duration::from_secs(5));
    assert_eq!(second, first);
    assert_eq!(snapshot.work.full_scans, 1);
    assert_eq!(snapshot.work.candidate_parses, parses_after_first);

    // Creating the missing transcript promotes `no-transcript` without waiting for the 30s
    // backstop.
    let late_tpath = home.join(
        "agent-host/projects/workspace-project/agent-transcripts/no-transcript/no-transcript.jsonl",
    );
    fs::create_dir_all(late_tpath.parent().unwrap()).unwrap();
    fs::write(
        &late_tpath,
        "{\"role\":\"user\",\"message\":{\"content\":[]}}\n",
    )
    .unwrap();
    let promoted = snapshot.refresh(key, t0 + Duration::from_secs(6));
    assert_eq!(
        promoted
            .iter()
            .map(|obs| obs.session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["no-transcript", "root-1"]
    );
}

#[test]
fn full_scan_cap_ignores_other_workspaces_and_keeps_freshest_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".grok");
    let workspace = PathBuf::from("/workspace/project");
    let other_workspace = PathBuf::from("/workspace/other");

    for index in 0..(MAX_DISCOVERED_SESSIONS + 8) {
        let id = format!("other-{index:04}");
        let sdir = home.join("agent-host/sessions").join(&id);
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            sdir.join("meta.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "sessionId": id,
                "createdAtMs": 1_796_167_459_000_i64 + index as i64,
                "updatedAtMs": 1_796_167_459_000_i64 + index as i64,
                "isArchived": false,
                "workspacePaths": [&other_workspace],
            })
            .to_string(),
        )
        .unwrap();
    }

    let target_id = "zzz-target-root";
    let sdir = home.join("agent-host/sessions").join(target_id);
    fs::create_dir_all(&sdir).unwrap();
    fs::write(
        sdir.join("meta.json"),
        serde_json::json!({
            "schemaVersion": 1,
            "sessionId": target_id,
            "createdAtMs": 1_796_167_500_000_i64,
            "updatedAtMs": 1_796_167_500_000_i64,
            "isArchived": false,
            "workspacePaths": [&workspace],
        })
        .to_string(),
    )
    .unwrap();
    let tpath = home
        .join("agent-host/projects/workspace-project/agent-transcripts")
        .join(target_id)
        .join(format!("{target_id}.jsonl"));
    fs::create_dir_all(tpath.parent().unwrap()).unwrap();
    fs::write(&tpath, "{\"role\":\"user\",\"message\":{\"content\":[]}}\n").unwrap();

    let mut snapshot = GrokDiscoverySnapshot::default();
    let key = DiscoveryKey {
        home,
        workspaces: normalized_workspace_inputs(&[&workspace]),
    };
    let found = snapshot.refresh(key, Instant::now());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id.as_str(), target_id);
}

#[test]
fn read_context_window_fails_fast_when_sqlite_is_exclusively_locked() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("agent-host/sessions/locked");
    fs::create_dir_all(&session_dir).unwrap();
    let db_path = session_dir.join("session.sqlite");
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO ItemTable (key, value) VALUES (
                 'agentHost:turnModel',
                 '{\"modelId\":\"grok-4.7\",\"parameters\":[{\"id\":\"context\",\"value\":\"256k\"}]}'
             );
             BEGIN EXCLUSIVE;",
        )
        .unwrap();

    let started = Instant::now();
    let window = read_context_window(&session_dir);
    let elapsed = started.elapsed();

    assert_eq!(window, None);
    assert!(
        elapsed < Duration::from_millis(500),
        "read_context_window stalled for {elapsed:?} under an exclusive lock"
    );
}

#[test]
fn archived_sessions_do_not_displace_live_pending_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".grok");
    let workspace = PathBuf::from("/workspace/project");

    // Create more archived sessions than the pending cap, with newer mtimes than
    // the live pending session below.
    let live_id = "aaa-live-pending";
    let live_dir = home.join("agent-host/sessions").join(live_id);
    fs::create_dir_all(&live_dir).unwrap();
    let live_meta = live_dir.join("meta.json");
    fs::write(
        &live_meta,
        serde_json::json!({
            "schemaVersion": 1,
            "sessionId": live_id,
            "createdAtMs": 1_796_167_400_000_i64,
            "updatedAtMs": 1_796_167_400_000_i64,
            "isArchived": false,
            "workspacePaths": [&workspace],
        })
        .to_string(),
    )
    .unwrap();
    fs::File::options()
        .write(true)
        .open(&live_meta)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();

    for index in 0..(MAX_DISCOVERED_SESSIONS + 8) {
        let id = format!("archived-{index:04}");
        let sdir = home.join("agent-host/sessions").join(&id);
        fs::create_dir_all(&sdir).unwrap();
        let meta = sdir.join("meta.json");
        fs::write(
            &meta,
            serde_json::json!({
                "schemaVersion": 1,
                "sessionId": id,
                "createdAtMs": 1_796_167_500_000_i64 + index as i64,
                "updatedAtMs": 1_796_167_500_000_i64 + index as i64,
                "isArchived": true,
                "workspacePaths": [&workspace],
            })
            .to_string(),
        )
        .unwrap();
    }
    let live_tpath = home.join(format!(
        "agent-host/projects/workspace-project/agent-transcripts/{live_id}/{live_id}.jsonl"
    ));
    // Pre-create the transcript directory before the initial scan so creating the
    // file later does not change `projects/` mtime and trigger a topology rescan.
    fs::create_dir_all(live_tpath.parent().unwrap()).unwrap();

    let mut snapshot = GrokDiscoverySnapshot::default();
    let key = DiscoveryKey {
        home: home.clone(),
        workspaces: normalized_workspace_inputs(&[&workspace]),
    };
    let t0 = Instant::now();
    assert!(snapshot.refresh(key.clone(), t0).is_empty());
    assert_eq!(snapshot.work.full_scans, 1);

    // Now write the live session's transcript before the 30s backstop expires;
    // it must have retained a pending catalog slot and promote without a rescan.
    fs::write(
        &live_tpath,
        "{\"role\":\"user\",\"message\":{\"content\":[]}}\n",
    )
    .unwrap();
    let promoted = snapshot.refresh(key, t0 + Duration::from_secs(5));
    assert_eq!(snapshot.work.full_scans, 1);
    assert_eq!(
        promoted
            .iter()
            .map(|obs| obs.session_id.as_str())
            .collect::<Vec<_>>(),
        vec![live_id]
    );
}
