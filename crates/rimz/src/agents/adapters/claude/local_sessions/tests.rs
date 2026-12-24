mod pane;

use std::io::Write as _;
use std::time::Duration;

use super::*;

fn write_session(dir: &Path, id: &str, records: &[&str]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(format!("{id}.jsonl")), records.join("\n")).unwrap();
}

#[test]
fn exact_locator_stays_in_named_home_and_reads_cwd() {
    use crate::agents::capabilities::SessionCapability as _;
    use crate::agents::session::LocalSessionLookup;
    let temp = tempfile::tempdir().unwrap();
    let id = AgentSessionId::from("22222222-2222-4222-8222-222222222222");
    let named = temp.path().join("named");
    let env = std::collections::BTreeMap::from([
        ("HOME".to_owned(), temp.path().display().to_string()),
        ("CLAUDE_CONFIG_DIR".to_owned(), named.display().to_string()),
    ]);
    let record = r#"{"cwd":"/original/cwd","timestamp":"2025-01-01T00:00:00Z"}"#;
    write_session(
        &temp.path().join(".claude/projects/-original-cwd"),
        &id,
        &[record],
    );
    assert!(matches!(
        super::super::ClaudeAdapter.locate_session(&id, &env),
        LocalSessionLookup::NotFound
    ));
    for prefix in [
        String::new(),
        serde_json::json!({"snapshot": "x".repeat(128 * 1024)}).to_string(),
        "{}\n".repeat(40),
    ] {
        write_session(
            &named.join("projects/-original-cwd"),
            &id,
            &[&prefix, record],
        );
        let LocalSessionLookup::Found(found) =
            super::super::ClaudeAdapter.locate_session(&id, &env)
        else {
            panic!("must find the named account's session past leading records");
        };
        assert_eq!(found.workspace, Path::new("/original/cwd"));
        assert_eq!(found.session_id, id);
        assert!(found.transcript_path.starts_with(&named));
    }
    assert!(matches!(
        super::super::ClaudeAdapter.locate_session(&"../../escape".into(), &env),
        LocalSessionLookup::NotFound
    ));
}

#[test]
fn named_login_discovers_only_its_own_sessions() {
    use crate::agents::capabilities::SessionCapability as _;

    let temp = tempfile::tempdir().unwrap();
    let fixture = fixture_observation();
    let named_home = temp.path().join("named");
    let home_env = std::collections::BTreeMap::from([(
        "HOME".to_owned(),
        temp.path().to_string_lossy().into_owned(),
    )]);
    let named_env = crate::agents::ProviderLogin::named(
        fixture.kind.clone(),
        "work".parse().unwrap(),
        named_home.clone(),
    )
    .unwrap()
    .env(&home_env);
    let record = serde_json::json!({
        "timestamp": fixture.created_at.to_string(), "cwd": fixture.workspace,
    })
    .to_string();
    for (home, id) in [
        (
            temp.path().join(".claude"),
            "22222222-2222-4222-8222-222222222222",
        ),
        (named_home, fixture.session_id.as_str()),
    ] {
        write_session(&home.join("projects/-workspace-project"), id, &[&record]);
    }
    let adapter = super::super::ClaudeAdapter;
    let default = adapter.discover_local_sessions(&[&fixture.workspace], &home_env);
    assert_eq!(default.len(), 1);
    assert_ne!(default[0].session_id, fixture.session_id);
    let named = adapter.discover_local_sessions(&[&fixture.workspace], &named_env);
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].session_id, fixture.session_id);
}

#[test]
fn named_login_with_an_empty_home_discovers_no_sessions() {
    use crate::agents::capabilities::SessionCapability as _;

    let temp = tempfile::tempdir().unwrap();
    let fixture = fixture_observation();
    let named_home = temp.path().join("named");
    fs::create_dir(&named_home).unwrap();
    let home_env = std::collections::BTreeMap::from([(
        "HOME".to_owned(),
        temp.path().to_string_lossy().into_owned(),
    )]);
    let named_env = crate::agents::ProviderLogin::named(
        fixture.kind.clone(),
        "work".parse().unwrap(),
        named_home,
    )
    .unwrap()
    .env(&home_env);
    let record = serde_json::json!({
        "timestamp": fixture.created_at.to_string(), "cwd": fixture.workspace,
    })
    .to_string();
    write_session(
        &temp.path().join(".claude/projects/-workspace-project"),
        fixture.session_id.as_str(),
        &[&record],
    );
    let adapter = super::super::ClaudeAdapter;
    assert_eq!(
        adapter
            .discover_local_sessions(&[&fixture.workspace], &home_env)
            .len(),
        1
    );
    assert!(
        adapter
            .discover_local_sessions(&[&fixture.workspace], &named_env)
            .is_empty()
    );
}

#[test]
fn conversation_presence_never_reads_past_the_named_home() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = fixture_observation();
    let named_home = temp.path().join("named");
    let home_env = std::collections::BTreeMap::from([(
        "HOME".to_owned(),
        temp.path().to_string_lossy().into_owned(),
    )]);
    let named_env = crate::agents::ProviderLogin::named(
        fixture.kind.clone(),
        "work".parse().unwrap(),
        named_home.clone(),
    )
    .unwrap()
    .env(&home_env);
    write_session(
        &temp.path().join(".claude/projects/-workspace-project"),
        fixture.session_id.as_str(),
        &[r#"{"type":"user"}"#],
    );
    assert_eq!(
        conversation_present(&fixture.session_id, &fixture.workspace, &home_env),
        Some(true)
    );
    let missing = conversation_present(&fixture.session_id, &fixture.workspace, &named_env);
    fs::create_dir(&named_home).unwrap();
    let empty = conversation_present(&fixture.session_id, &fixture.workspace, &named_env);
    assert_eq!([missing, empty], [None, Some(false)]);
}

#[test]
fn conversation_presence_follows_the_workspace_the_resume_would_open() {
    let temp = tempfile::tempdir().unwrap();
    let config_dirs = vec![temp.path().to_path_buf()];
    let workspace = Path::new("/repo/account-change");
    let id = AgentSessionId::from("06e78f43-ecc1-486b-b50d-3c1f7770a5ae");
    let project = temp.path().join("projects").join("-repo-account-change");

    assert!(!conversation_present_under(&config_dirs, &id, workspace));

    write_session(&project, id.as_str(), &[r#"{"type":"user"}"#]);
    assert!(conversation_present_under(&config_dirs, &id, workspace));

    assert!(!conversation_present_under(
        &config_dirs,
        &id,
        Path::new("/repo/other")
    ));

    let unwritten = AgentSessionId::from("11111111-1111-4111-8111-111111111111");
    write_session(&project, unwritten.as_str(), &[]);
    assert!(!conversation_present_under(
        &config_dirs,
        &unwritten,
        workspace
    ));

    #[cfg(unix)]
    {
        let unreadable = AgentSessionId::from("22222222-2222-4222-8222-222222222222");
        let path = project.join(format!("{unreadable}.jsonl"));
        std::os::unix::fs::symlink(&path, &path).unwrap();
        assert!(conversation_present_under(
            &config_dirs,
            &unreadable,
            workspace
        ));
    }
}

#[test]
fn conversation_presence_normalizes_the_workspace_path() {
    let temp = tempfile::tempdir().unwrap();
    let config_dirs = vec![temp.path().to_path_buf()];
    let id = AgentSessionId::from("06e78f43-ecc1-486b-b50d-3c1f7770a5ae");
    write_session(
        &temp.path().join("projects").join("-repo-worktrees-lane"),
        id.as_str(),
        &[r#"{"type":"user"}"#],
    );
    assert!(conversation_present_under(
        &config_dirs,
        &id,
        Path::new("/repo/nested/../worktrees/lane")
    ));
}

#[test]
fn discovers_only_root_sessions_for_the_exact_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Path::new("/home/marvin/.agents");
    let project = temp.path().join("projects").join("-home-marvin--agents");
    write_session(
        &project,
        "11111111-1111-4111-8111-111111111111",
        &[
            r#"{"type":"mode","mode":"default"}"#,
            r#"{"type":"permission-mode","mode":"default"}"#,
            r#"{"type":"bridge-session","sessionId":"11111111-1111-4111-8111-111111111111"}"#,
            r#"{"type":"file-history-snapshot","snapshot":{}}"#,
            r#"{"timestamp":"2025-01-01T00:00:00Z","cwd":"/home/marvin/.agents"}"#,
            r#"{"timestamp":"2025-01-01T00:05:00Z","cwd":"/home/marvin/.agents"}"#,
        ],
    );
    write_session(
        &project,
        "22222222-2222-4222-8222-222222222222",
        &[r#"{"timestamp":"2025-01-02T00:00:00Z","cwd":"/home/marvin/.agents"}"#],
    );
    write_session(
        &project,
        "33333333-3333-4333-8333-333333333333",
        &[r#"{"timestamp":"2025-01-03T00:00:00Z","cwd":"/other"}"#],
    );
    write_session(
        &project,
        "44444444-4444-4444-8444-444444444444",
        &[
            r#"{"timestamp":"2025-01-04T00:00:00Z","cwd":"/home/marvin/.agents","isSidechain":true}"#,
        ],
    );
    write_session(&project, "55555555-5555-4555-8555-555555555555", &[]);
    write_session(
        &project,
        "agent-not-a-root-session",
        &[r#"{"timestamp":"2025-01-05T00:00:00Z","cwd":"/home/marvin/.agents"}"#],
    );

    let observations = discover_under(temp.path(), workspace);

    assert_eq!(
        observations
            .iter()
            .map(|observation| observation.session_id.as_str())
            .collect::<Vec<_>>(),
        [
            "22222222-2222-4222-8222-222222222222",
            "11111111-1111-4111-8111-111111111111"
        ]
    );
    assert_eq!(
        observations[1].last_activity,
        "2025-01-01T00:05:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(
        observations[1].created_at,
        "2025-01-01T00:00:00Z".parse::<Timestamp>().unwrap()
    );
    assert!(
        observations
            .iter()
            .all(|observation| observation.projection == LocalSessionProjection::IdentityOnly)
    );
}

#[test]
fn cached_discovery_reparses_only_changed_candidates_and_backstops() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = PathBuf::from("/workspace/project");
    let project = temp.path().join("projects").join("-workspace-project");
    let id = "11111111-1111-4111-8111-111111111111";
    write_session(
        &project,
        id,
        &[r#"{"timestamp":"2025-01-01T00:00:00Z","cwd":"/workspace/project"}"#],
    );
    let key = DiscoveryKey {
        config_dirs: vec![temp.path().to_path_buf()],
        workspaces: vec![workspace],
        project_dir_name: None,
    };
    let start = Instant::now();
    let mut snapshot = ClaudeDiscoverySnapshot::default();

    assert_eq!(snapshot.refresh(key.clone(), start).len(), 1);
    assert_eq!(snapshot.work.full_scans, 1);
    assert_eq!(snapshot.work.candidate_parses, 1);
    assert_eq!(snapshot.refresh(key.clone(), start).len(), 1);
    assert_eq!(snapshot.work.candidate_parses, 1);

    fs::OpenOptions::new()
        .append(true)
        .open(project.join(format!("{id}.jsonl")))
        .unwrap()
        .write_all(b"\n{\"timestamp\":\"2025-01-01T00:01:00Z\",\"cwd\":\"/workspace/project\"}\n")
        .unwrap();
    assert_eq!(snapshot.refresh(key.clone(), start).len(), 1);
    assert_eq!(snapshot.work.full_scans, 1);
    assert_eq!(snapshot.work.candidate_parses, 2);

    assert_eq!(
        snapshot.refresh(key, start + Duration::from_secs(30)).len(),
        1
    );
    assert_eq!(snapshot.work.full_scans, 2);
    assert_eq!(snapshot.work.candidate_parses, 3);
}

#[test]
fn batched_discovery_retains_the_cap_for_each_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let config_dir = temp.path().to_path_buf();
    let first = PathBuf::from("/workspace/first");
    let second = PathBuf::from("/workspace/second");
    let key = DiscoveryKey {
        config_dirs: vec![config_dir.clone()],
        workspaces: vec![first.clone(), second.clone()],
        project_dir_name: None,
    };
    let start = Instant::now();
    let mut snapshot = ClaudeDiscoverySnapshot::default();
    let mut fixtures = Vec::new();

    for (workspace, count, timestamp) in [(&first, MAX_DISCOVERED_SESSIONS, 2), (&second, 2, 1)] {
        for index in 0..count {
            let path = temp.path().join(format!("{}-{index}.jsonl", timestamp));
            fs::write(&path, []).unwrap();
            let entry = CatalogEntry {
                config_dir: config_dir.clone(),
                workspace: workspace.clone(),
                path: path.clone(),
            };
            let at = Timestamp::from_second(timestamp).unwrap();
            let observation = LocalSessionObservation {
                login: None,
                kind: AgentKind::new_unchecked("claude"),
                session_id: AgentSessionId::from(format!("{timestamp}-{index}")),
                workspace: workspace.clone(),
                transcript_path: path,
                created_at: at,
                fresh_binding_at: Some(at),
                first_event_at: Some(at),
                last_activity: at,
                projection: LocalSessionProjection::IdentityOnly,
            };
            fixtures.push((entry, observation));
        }
    }
    snapshot.catalog.refresh(key.clone(), start, |_| {
        fixtures.iter().map(|(entry, _)| entry.clone()).collect()
    });
    for (entry, observation) in fixtures {
        snapshot.candidates.refresh(
            entry.clone(),
            StampedPaths::exact([entry.path.clone()]),
            false,
            |_| Some(observation),
        );
    }

    let observations = snapshot.refresh(key, start);
    assert_eq!(observations.len(), MAX_DISCOVERED_SESSIONS + 2);
    assert_eq!(
        observations
            .iter()
            .filter(|observation| observation.workspace == first)
            .count(),
        MAX_DISCOVERED_SESSIONS
    );
    assert_eq!(
        observations
            .iter()
            .filter(|observation| observation.workspace == second)
            .count(),
        2
    );
}

#[test]
fn project_directory_override_precedes_the_flattened_fallback() {
    assert_eq!(
        project_directory_names_from(Path::new("/repo/main"), Some("short-name")),
        ["short-name", "-repo-main"]
    );
    assert_eq!(
        project_directory_names_from(Path::new("/repo/main"), Some("")),
        ["-repo-main"]
    );
    assert_eq!(
        project_directory_names_from(Path::new("/repo/main"), Some("-repo-main")),
        ["-repo-main"]
    );
}

#[test]
fn project_directory_override_rejects_escapes_and_non_strict_paths() {
    for (raw, kept) in [
        ("/etc/passwd", false),
        ("..", false),
        (".", false),
        ("../outside", false),
        ("a/..", false),
        ("a/../../projects/escape", false),
        ("../../projects/escape", false),
        ("nested/bucket", true),
        ("a/../b", true),
    ] {
        let expected: Vec<&str> = if kept {
            vec![raw, "-repo-main"]
        } else {
            vec!["-repo-main"]
        };
        assert_eq!(
            project_directory_names_from(Path::new("/repo/main"), Some(raw)),
            expected,
            "{raw}"
        );
    }
}

#[test]
fn override_bucket_discovery_keeps_transcript_cwd_authoritative() {
    let temp = tempfile::tempdir().unwrap();
    let first = PathBuf::from("/workspace/first");
    let second = PathBuf::from("/workspace/second");
    let shared = temp.path().join("projects/shared");
    write_session(
        &shared,
        "11111111-1111-4111-8111-111111111111",
        &[r#"{"timestamp":"2025-01-01T00:00:00Z","cwd":"/workspace/first"}"#],
    );
    write_session(
        &shared,
        "22222222-2222-4222-8222-222222222222",
        &[r#"{"timestamp":"2025-01-02T00:00:00Z","cwd":"/workspace/second"}"#],
    );
    let key = DiscoveryKey {
        config_dirs: vec![temp.path().to_path_buf()],
        workspaces: vec![first.clone(), second.clone()],
        project_dir_name: Some("shared".to_owned()),
    };

    let observations = ClaudeDiscoverySnapshot::default().refresh(key, Instant::now());
    assert_eq!(observations.len(), 2);
    assert!(observations.iter().any(|observation| {
        observation.session_id == "11111111-1111-4111-8111-111111111111"
            && observation.workspace == first
    }));
    assert!(observations.iter().any(|observation| {
        observation.session_id == "22222222-2222-4222-8222-222222222222"
            && observation.workspace == second
    }));
}

#[test]
fn conversation_presence_checks_override_and_flattened_buckets() {
    let temp = tempfile::tempdir().unwrap();
    let config_dirs = vec![temp.path().to_path_buf()];
    let workspace = Path::new("/repo/main");
    let override_id = AgentSessionId::from("11111111-1111-4111-8111-111111111111");
    let fallback_id = AgentSessionId::from("22222222-2222-4222-8222-222222222222");
    write_session(
        &temp.path().join("projects/short-name"),
        override_id.as_str(),
        &[r#"{"type":"user"}"#],
    );
    write_session(
        &temp.path().join("projects/-repo-main"),
        fallback_id.as_str(),
        &[r#"{"type":"user"}"#],
    );

    assert!(conversation_present_under_with(
        &config_dirs,
        &override_id,
        workspace,
        Some("short-name")
    ));
    assert!(conversation_present_under_with(
        &config_dirs,
        &fallback_id,
        workspace,
        Some("short-name")
    ));
}

#[test]
fn pre_epoch_mtime_without_timestamped_record_yields_no_activity_time() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("untimestamped.jsonl");
    fs::write(&path, "{\"type\":\"user\"}\n").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH - Duration::from_secs(60))
        .unwrap();
    assert_eq!(tail_timestamp(&path), None);
    assert_eq!(file_mtime(&path), None);

    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(60))
        .unwrap();
    assert_eq!(file_mtime(&path), Some(Timestamp::from_second(60).unwrap()));
}

#[test]
fn discovery_skips_subagent_dirs_and_non_uuid_files_before_cap() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Path::new("/workspace/project");
    let project = temp.path().join("projects").join("-workspace-project");
    let root_id = "11111111-1111-4111-8111-111111111111";
    write_session(
        &project,
        root_id,
        &[r#"{"timestamp":"2025-01-01T00:00:00Z","cwd":"/workspace/project"}"#],
    );
    fs::OpenOptions::new()
        .write(true)
        .open(project.join(format!("{root_id}.jsonl")))
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
        .unwrap();

    let subagents = project.join(root_id).join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    for i in 0..300 {
        fs::write(
            subagents.join(format!("agent-child-{i}.jsonl")),
            r#"{"timestamp":"2025-01-02T00:00:00Z","cwd":"/workspace/project"}"#,
        )
        .unwrap();
        fs::write(
            project.join(format!("agent-noise-{i}.jsonl")),
            r#"{"timestamp":"2025-01-02T00:00:00Z","cwd":"/workspace/project"}"#,
        )
        .unwrap();
    }
    write_session(
        &subagents,
        "99999999-9999-4999-8999-999999999999",
        &[r#"{"timestamp":"2025-01-03T00:00:00Z","cwd":"/workspace/project"}"#],
    );

    let observations = discover_under(temp.path(), workspace);
    assert_eq!(
        observations
            .iter()
            .map(|o| o.session_id.as_str())
            .collect::<Vec<_>>(),
        [root_id]
    );
}

#[test]
fn project_directory_name_replaces_non_ascii_per_character() {
    assert_eq!(project_directory_name(Path::new("/tmp/café")), "-tmp-caf-");
    assert_eq!(project_directory_name(Path::new("/tmp/日本語")), "-tmp----");
}

#[test]
fn long_workspace_paths_over_200_chars_match_hashed_project_buckets() {
    let temp = tempfile::tempdir().unwrap();
    let long_workspace = PathBuf::from(format!("/w/{}", "a".repeat(205)));
    let flattened = project_directory_name(&long_workspace);
    assert!(flattened.len() > 200);
    let prefix = &flattened[..200];

    let exact_200_workspace = PathBuf::from(format!("/w/{}", "a".repeat(197)));
    assert_eq!(project_directory_name(&exact_200_workspace), prefix);

    let matching_bucket = temp
        .path()
        .join("projects")
        .join(format!("{prefix}-abc12345"));
    let other_bucket = temp
        .path()
        .join("projects")
        .join(format!("{prefix}-def67890"));
    let exact_200_bucket = temp.path().join("projects").join(prefix);

    let session_id = "11111111-1111-4111-8111-111111111111";
    let other_id = "22222222-2222-4222-8222-222222222222";
    let exact_200_id = "33333333-3333-4333-8333-333333333333";

    write_session(
        &matching_bucket,
        session_id,
        &[&format!(
            r#"{{"timestamp":"2025-01-01T00:00:00Z","cwd":"{}"}}"#,
            long_workspace.display()
        )],
    );
    write_session(
        &other_bucket,
        other_id,
        &[r#"{"timestamp":"2025-01-01T00:00:00Z","cwd":"/w/other"}"#],
    );
    write_session(
        &exact_200_bucket,
        exact_200_id,
        &[&format!(
            r#"{{"timestamp":"2025-01-01T00:00:00Z","cwd":"{}"}}"#,
            exact_200_workspace.display()
        )],
    );

    let observations = discover_under(temp.path(), &long_workspace);
    assert_eq!(
        observations
            .iter()
            .map(|o| o.session_id.as_str())
            .collect::<Vec<_>>(),
        [session_id]
    );
    assert!(conversation_present_under(
        &[temp.path().to_path_buf()],
        &AgentSessionId::from(session_id),
        &long_workspace,
    ));
    assert!(!conversation_present_under(
        &[temp.path().to_path_buf()],
        &AgentSessionId::from(session_id),
        &exact_200_workspace,
    ));
}

#[cfg(unix)]
#[test]
fn long_workspace_symlinked_projects_sees_new_hashed_bucket_immediately() {
    let temp = tempfile::tempdir().unwrap();
    let long_workspace = PathBuf::from(format!("/w/{}", "a".repeat(205)));
    let flattened = project_directory_name(&long_workspace);
    assert!(flattened.len() > MAX_PROJECT_NAME_LEN);
    let prefix = &flattened[..MAX_PROJECT_NAME_LEN];

    let shared_projects = temp.path().join("shared/projects");
    let named_home = temp.path().join("named");
    fs::create_dir_all(&shared_projects).unwrap();
    fs::create_dir_all(&named_home).unwrap();
    std::os::unix::fs::symlink(&shared_projects, named_home.join("projects")).unwrap();

    let first_id = "11111111-1111-4111-8111-111111111111";
    let second_id = "22222222-2222-4222-8222-222222222222";
    let record = serde_json::json!({
        "cwd": long_workspace,
        "timestamp": "2025-01-02T00:00:00Z",
    })
    .to_string();
    write_session(
        &shared_projects.join(format!("{prefix}-abc12345")),
        first_id,
        &[&record],
    );
    fs::File::open(&shared_projects)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();

    let key = DiscoveryKey {
        config_dirs: vec![named_home],
        workspaces: vec![long_workspace],
        project_dir_name: None,
    };
    let now = Instant::now();
    let mut snapshot = ClaudeDiscoverySnapshot::default();

    let found = snapshot.refresh(key.clone(), now);
    assert_eq!(
        found
            .iter()
            .map(|row| row.session_id.as_str())
            .collect::<Vec<_>>(),
        [first_id]
    );
    assert_eq!(snapshot.work.full_scans, 1);

    let warm = snapshot.refresh(key.clone(), now);
    assert_eq!(
        warm.iter()
            .map(|row| row.session_id.as_str())
            .collect::<Vec<_>>(),
        [first_id]
    );
    assert_eq!(snapshot.work.full_scans, 1);

    write_session(
        &shared_projects.join(format!("{prefix}-def67890")),
        second_id,
        &[&record],
    );
    let updated = snapshot.refresh(key, now);
    let mut updated_ids = updated
        .iter()
        .map(|row| row.session_id.as_str())
        .collect::<Vec<_>>();
    updated_ids.sort();
    assert_eq!(updated_ids, [first_id, second_id]);
    assert_eq!(snapshot.work.full_scans, 2);
}
