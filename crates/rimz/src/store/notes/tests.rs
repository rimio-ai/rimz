use super::*;
use std::fs;

#[test]
fn a_claim_recreates_a_pruned_date_once_without_hiding_persistent_failures() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    for keeps_disappearing in [false, true] {
        let mut calls = 0;
        let result = claim_run(&paths, Path::new("20261107"), "002336Z-forge-lane", |run| {
            calls += 1;
            if calls == 1 || keeps_disappearing {
                fs::remove_dir(run.parent().unwrap())?;
            }
            fs::create_dir(run)
        });
        assert_eq!(result.is_ok(), !keeps_disappearing, "{result:?}");
        assert_eq!(calls, 2, "a vanished date gets exactly one retry");
        if let Ok((_, run)) = result {
            assert!(run.is_dir());
            fs::remove_dir_all(run).unwrap();
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }
}

#[test]
fn allocation_dates_each_run_and_preserves_the_creation_sample() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let at: Timestamp = "2026-11-07T00:23:36Z".parse().unwrap();
    let checkout = temp.path().join("lane @");
    let actual: Vec<_> = ["forge", "land / test", "land / test"]
        .into_iter()
        .map(|team| allocate(&paths, team, None, &checkout, at).unwrap())
        .collect();
    assert_eq!(
        actual,
        [
            PathBuf::from("20261107/002336Z-forge-lane"),
            PathBuf::from("20261107/002336Z-land---test-lane"),
            PathBuf::from("20261107/002336Z-land---test-lane-2"),
        ]
    );
    for relative in &actual {
        let run = paths.team_notes_dir.join(relative);
        let manifest = Manifest::read(&run).unwrap();
        assert_eq!(manifest.created_at, at);
        assert_eq!(manifest.checkout, checkout);
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(run.join("run.json")).unwrap()).unwrap();
        assert_eq!(json["version"], 2);
        assert_eq!(json["kind"], "team");
    }
}

#[test]
fn enumeration_accepts_both_layouts_without_following_links_or_deeper_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("team-notes");
    for relative in [
        "20261107/002336Z-forge-lane/nested",
        "20260101T000000Z-forge-lane",
        "20261108",
    ] {
        fs::create_dir_all(root.join(relative)).unwrap();
    }
    std::os::unix::fs::symlink(temp.path(), root.join("foreign")).unwrap();
    std::os::unix::fs::symlink(temp.path(), root.join("20261107/foreign")).unwrap();
    let folders = enumerate(&root).unwrap();
    assert_eq!(
        folders.runs,
        [
            root.join("20260101T000000Z-forge-lane"),
            root.join("20261107/002336Z-forge-lane")
        ]
    );
    assert_eq!(
        folders.dates,
        [root.join("20261107"), root.join("20261108")]
    );
}

#[test]
fn version_one_manifest_without_a_kind_reads_as_a_team() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("run.json"),
        br#"{"version":1,"team":"forge","created_at":"2026-11-07T00:23:36Z","checkout":"/repo"}"#,
    )
    .unwrap();
    let result = Manifest::read(temp.path());
    assert!(
        matches!(&result, Ok(Manifest { team, .. }) if team == "forge"),
        "{result:?}"
    );
}

#[test]
fn allocate_writes_exact_run_json_bytes_with_and_without_worktree() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let at: Timestamp = "2026-11-07T00:23:36Z".parse().unwrap();
    let checkout = Path::new("/repo/lane");

    let plain = allocate(&paths, "forge", None, checkout, at).unwrap();
    let plain_bytes =
        fs::read_to_string(paths.team_notes_dir.join(&plain).join("run.json")).unwrap();
    assert_eq!(
        plain_bytes,
        "{\n  \"version\": 2,\n  \"created_at\": \"2026-11-07T00:23:36Z\",\n  \"checkout\": \"/repo/lane\",\n  \"kind\": \"team\",\n  \"team\": \"forge\"\n}\n"
    );

    let worktree = Worktree {
        name: "feat".into(),
        branch: "feat/x".into(),
        base_branch: Some("main".into()),
        from_pr: Some(42),
        repo_root: PathBuf::from("/repo"),
    };
    let with_worktree = allocate(&paths, "forge", Some(&worktree), checkout, at).unwrap();
    let worktree_bytes =
        fs::read_to_string(paths.team_notes_dir.join(&with_worktree).join("run.json")).unwrap();
    assert_eq!(
        worktree_bytes,
        "{\n  \"version\": 2,\n  \"created_at\": \"2026-11-07T00:23:36Z\",\n  \"checkout\": \"/repo/lane\",\n  \"kind\": \"team\",\n  \"team\": \"forge\",\n  \"name\": \"feat\",\n  \"branch\": \"feat/x\",\n  \"base_branch\": \"main\",\n  \"from_pr\": 42,\n  \"repo_root\": \"/repo\"\n}\n"
    );
}

#[test]
fn manifest_of_another_kind_fails_both_reads() {
    for raw in [
        br#"{"version":2,"created_at":"2026-11-07T00:23:36Z","checkout":"/repo","kind":"workflow","team":"forge"}"#.as_slice(),
        br#"{"version":1,"created_at":"2026-11-07T00:23:36Z","checkout":"/repo","kind":"loop","team":"forge"}"#.as_slice(),
    ] {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("run.json"), raw).unwrap();
        let manifest_err = Manifest::read(temp.path()).unwrap_err();
        assert_eq!(manifest_err.kind(), io::ErrorKind::InvalidData);
        let team_err = read_team(temp.path()).unwrap_err();
        assert_eq!(team_err.kind(), io::ErrorKind::InvalidData);
    }
}

#[test]
fn team_only_manifest_still_names_its_team() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("run.json"), br#"{"team":"forge"}"#).unwrap();
    let result = read_team(temp.path());
    assert!(matches!(&result, Ok(team) if team == "forge"), "{result:?}");
}

#[test]
fn legacy_publish_preserves_not_found_for_date_retry() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let legacy = paths.team_notes_dir.join("20261107T002336Z-forge-lane");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("run.json"), br#"{"version":1,"team":"forge"}"#).unwrap();

    let mut calls = 0;
    let (_, moved) = claim_run(
        &paths,
        Path::new("20261107"),
        "002336Z-forge-lane",
        |destination| {
            calls += 1;
            if calls == 1 {
                fs::remove_dir(destination.parent().unwrap())?;
            }
            publish_legacy_run(&legacy, destination)
        },
    )
    .expect("vanished date dir should be recreated once and move the legacy run");
    assert_eq!(calls, 2);
    assert!(moved.join("run.json").is_file());
    assert!(!legacy.exists());

    let err = publish_legacy_run(
        &paths.team_notes_dir.join("missing-source"),
        &paths.team_notes_dir.join("20261107/dest"),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn read_subdirectories_treats_vanished_root_as_empty() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("vanished");
    assert_eq!(
        read_subdirectories(&missing).unwrap(),
        Vec::<PathBuf>::new()
    );
}

#[test]
fn manifest_and_team_reads_reject_unknown_or_invalid_versions() {
    for raw in [
        br#"{"version":0,"kind":"team","team":"forge","created_at":"2026-11-07T00:23:36Z","checkout":"/repo"}"#.as_slice(),
        br#"{"version":3,"kind":"team","team":"forge","created_at":"2026-11-07T00:23:36Z","checkout":"/repo"}"#.as_slice(),
        br#"{"version":"2","kind":"team","team":"forge","created_at":"2026-11-07T00:23:36Z","checkout":"/repo"}"#.as_slice(),
        br#"{"version":null,"kind":"team","team":"forge","created_at":"2026-11-07T00:23:36Z","checkout":"/repo"}"#.as_slice(),
    ] {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("run.json"), raw).unwrap();
        let manifest_err = Manifest::read(temp.path()).unwrap_err();
        assert_eq!(manifest_err.kind(), io::ErrorKind::InvalidData);
        let team_err = read_team(temp.path()).unwrap_err();
        assert_eq!(
            team_err.kind(),
            io::ErrorKind::InvalidData,
            "read_team must reject invalid manifest version: {}",
            String::from_utf8_lossy(raw)
        );
    }

    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("run.json"),
        br#"{"team":"forge","created_at":"2026-11-07T00:23:36Z","checkout":"/repo"}"#,
    )
    .unwrap();
    assert_eq!(
        Manifest::read(temp.path()).unwrap_err().kind(),
        io::ErrorKind::InvalidData,
        "Manifest::read still requires a version field"
    );
    assert_eq!(read_team(temp.path()).unwrap(), "forge");
}

#[cfg(unix)]
#[test]
fn allocate_failure_leaves_no_empty_run_directory() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let at: Timestamp = "2026-11-07T00:23:36Z".parse().unwrap();

    let bad_checkout = Path::new(OsStr::from_bytes(b"/repo/\xfflane"));
    assert!(allocate(&paths, "forge", None, bad_checkout, at).is_err());
    let folders = enumerate(&paths.team_notes_dir).unwrap();
    assert!(
        folders.runs.is_empty(),
        "failed allocate must not leave an empty run directory: {:?}",
        folders.runs
    );

    let bad_worktree = Worktree {
        name: "feat".into(),
        branch: "feat/x".into(),
        base_branch: Some("main".into()),
        from_pr: None,
        repo_root: PathBuf::from(OsStr::from_bytes(b"/repo/\xffroot")),
    };
    assert!(
        allocate(
            &paths,
            "forge",
            Some(&bad_worktree),
            Path::new("/repo/lane"),
            at
        )
        .is_err()
    );
    let folders = enumerate(&paths.team_notes_dir).unwrap();
    assert!(
        folders.runs.is_empty(),
        "failed worktree allocate must not leave an empty run directory: {:?}",
        folders.runs
    );
}
