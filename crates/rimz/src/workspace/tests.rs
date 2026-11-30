use super::*;
use std::process::Command;

#[test]
fn resolve_under_reads_only_the_selected_home_record() {
    let project = tempfile::tempdir().unwrap();
    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(project.path(), None).unwrap();
    let paths = crate::StatePaths::for_project_root_under(project.path(), home_a.path()).unwrap();
    let mut record = WorkspaceRecord::from_resolved(&workspace);
    record.session_name = "custom-session".to_owned();
    record::write(&paths, &record).unwrap();

    assert_eq!(
        WorkspaceResolver::resolve_under(project.path(), None, home_a.path())
            .unwrap()
            .session_name,
        "custom-session"
    );
    let empty = WorkspaceResolver::resolve_under(project.path(), None, home_b.path()).unwrap();
    assert_eq!(empty.session_name, paths.dir_name.as_str());
    assert_eq!(empty.session_name.rsplit('-').next().unwrap().len(), 4);
}

#[test]
fn resolve_under_extends_a_non_owned_collision_prefix() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(project.path(), home.path()).unwrap();
    let prefix = paths.dir_name.as_str().rsplit('-').next().unwrap();
    std::fs::create_dir_all(home.path().join("ws").join(format!("collide-{prefix}"))).unwrap();

    let workspace = WorkspaceResolver::resolve_under(project.path(), None, home.path()).unwrap();
    let suffix = workspace.session_name.rsplit('-').next().unwrap();
    assert_eq!(suffix.len(), 6);
    assert!(suffix.starts_with(prefix));
}

#[test]
fn known_workspaces_skips_legacy_rooms() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
    let paths =
        crate::disk::paths::StatePaths::for_project_root_under(&project, home.path()).unwrap();
    record::write(&paths, &WorkspaceRecord::from_resolved(&workspace)).unwrap();
    assert_eq!(
        known_workspaces_under(&home.path().join("ws"))
            .unwrap()
            .len(),
        1
    );
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
    value.as_object_mut().unwrap().remove("layout");
    std::fs::write(&paths.workspace_record, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(
        known_workspaces_under(&home.path().join("ws"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn resolution_without_record_uses_state_dir_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut names = Vec::new();
    for relative in ["one/project", "two/project"] {
        let root = dir.path().join(relative);
        std::fs::create_dir_all(&root).unwrap();
        let workspace = WorkspaceResolver::resolve(&root, None).unwrap();
        let paths = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
        assert_eq!(workspace.session_name, paths.dir_name.as_str());
        assert_eq!(
            WorkspaceResolver::resolve(&root, None)
                .unwrap()
                .session_name,
            workspace.session_name
        );
        names.push(workspace.session_name);
    }
    assert_ne!(names[0], names[1]);
}

#[test]
fn recorded_session_survives_resolution() {
    let home = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(home.path(), None).unwrap();
    let paths =
        crate::StatePaths::for_project_root_under(&workspace.project_root, home.path()).unwrap();
    let mut record = WorkspaceRecord::from_resolved(&workspace);
    record.session_name = "rimz-old-123456".to_owned();
    record::write(&paths, &record).unwrap();
    assert_eq!(
        recorded_session_name(&paths, ResolveMode::Create),
        record.session_name
    );
}

#[test]
fn known_workspaces_reads_records_and_skips_recordless_dirs() {
    use crate::disk::paths::{StatePaths, workspaces_dir_under};
    use crate::workspace::record::{self, WorkspaceRecord};

    let dir = tempfile::TempDir::new().expect("tempdir");
    let state_root = dir.path();
    let root = workspaces_dir_under(state_root);

    // Two workspaces with records, written through the canonical path.
    for project in ["/home/user/alpha", "/home/user/beta"] {
        let project_root = std::path::PathBuf::from(project);
        let workspace_id = WorkspaceId::from_project_root(&project_root);
        let paths =
            StatePaths::for_project_root_under(&project_root, state_root).expect("state paths");
        std::fs::create_dir_all(&paths.root).expect("mkdir workspace");
        record::write(
            &paths,
            &WorkspaceRecord {
                layout: 2,
                workspace_id,
                project_root: project_root.clone(),
                worktree_root: None,
                session_name: paths.dir_name.as_str().to_owned(),
                root_class: RootClass::Repo,
                rimz_bin: None,
                rimz_build: None,
                pins: Default::default(),
                remote_control_off: Default::default(),
                agent_shell: None,
                terminal_path: None,
                skipped: Vec::new(),
                updated_at: jiff::Timestamp::UNIX_EPOCH,
            },
        )
        .expect("write record");
    }
    // An invalid directory name and a workspace dir with no
    // record, are both skipped silently.
    std::fs::create_dir_all(root.join("not-a-workspace-id")).expect("mkdir junk");
    std::fs::create_dir_all(root.join("unfinished-abcd")).expect("mkdir recordless");

    let mut sessions: Vec<String> = known_workspaces_under(&root)
        .expect("enumerate")
        .into_iter()
        .map(|ws| ws.session_name)
        .collect();
    sessions.sort();
    assert_eq!(
        sessions,
        ["/home/user/alpha", "/home/user/beta"]
            .into_iter()
            .map(
                |project| StatePaths::for_project_root_under(Path::new(project), state_root)
                    .unwrap()
                    .dir_name
                    .to_string()
            )
            .collect::<Vec<_>>(),
    );
}

#[test]
fn known_workspaces_repairs_record_fields_for_the_canonical_workspace_dir() {
    use crate::disk::paths::{StatePaths, workspaces_dir_under};
    use crate::workspace::record::{self, WorkspaceRecord};

    let dir = tempfile::TempDir::new().expect("tempdir");
    let state_root = dir.path().join("state");
    let project_root = dir.path().join("project");
    std::fs::create_dir_all(&project_root).expect("mkdir project");

    let canonical_root = project_root.canonicalize().expect("canonical project");
    let noncanonical_root = project_root.join("..").join("project");
    let workspace_id = WorkspaceId::from_project_root(&canonical_root);
    let paths = StatePaths::under(workspace_id.clone(), &state_root).expect("state paths");
    std::fs::create_dir_all(&paths.root).expect("mkdir workspace");
    record::write(
        &paths,
        &WorkspaceRecord {
            layout: 2,
            workspace_id: workspace_id.clone(),
            project_root: noncanonical_root,
            worktree_root: None,
            session_name: "rimz-stale".to_owned(),
            root_class: RootClass::Repo,
            rimz_bin: None,
            rimz_build: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: jiff::Timestamp::UNIX_EPOCH,
        },
    )
    .expect("write stale record");

    let bytes = std::fs::read(&paths.workspace_record).unwrap();
    let known = known_workspaces_read_only_under(&workspaces_dir_under(&state_root)).unwrap();
    assert_eq!(known.len(), 1, "read-only enumeration must keep the room");
    assert_eq!(known[0].project_root, canonical_root);
    assert_eq!(std::fs::read(&paths.workspace_record).unwrap(), bytes);
    assert!(
        !paths.workspace_lock.exists(),
        "read-only enumeration takes no lock"
    );

    let guard = crate::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let before = record::read(&paths.workspace_record).unwrap();
    known_workspaces_under(&workspaces_dir_under(&state_root)).unwrap();
    assert_eq!(
        record::read(&paths.workspace_record).unwrap().project_root,
        before.project_root,
        "discovery must not rewrite a record while another writer holds its lock"
    );
    drop(guard);
    let known = known_workspaces_under(&workspaces_dir_under(&state_root)).expect("enumerate");
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].workspace_id, workspace_id);
    assert_eq!(known[0].dir_name, paths.dir_name);
    assert_eq!(known[0].project_root, canonical_root);
    assert_eq!(known[0].session_name, "rimz-stale");
    assert_eq!(known[0].updated_at, jiff::Timestamp::UNIX_EPOCH);

    let repaired = record::read(&paths.workspace_record).expect("read repaired");
    assert_eq!(repaired.workspace_id, workspace_id);
    assert_eq!(repaired.project_root, project_root.canonicalize().unwrap());
    assert_eq!(repaired.session_name, "rimz-stale");
    assert_eq!(repaired.updated_at, jiff::Timestamp::UNIX_EPOCH);
}

#[test]
fn known_workspaces_repairs_roots_without_changing_duplicate_session_winner() {
    use crate::disk::paths::{StatePaths, workspaces_dir_under};
    use crate::workspace::record::{self, WorkspaceRecord};

    let dir = tempfile::TempDir::new().expect("tempdir");
    let state_root = dir.path().join("state");
    let older_root = dir.path().join("older");
    let newer_root = dir.path().join("newer");
    std::fs::create_dir_all(&older_root).expect("mkdir older project");
    std::fs::create_dir_all(&newer_root).expect("mkdir newer project");
    let older_root = older_root.canonicalize().expect("canonical older project");
    let newer_root = newer_root.canonicalize().expect("canonical newer project");
    let older_id = WorkspaceId::from_project_root(&older_root);
    let newer_id = WorkspaceId::from_project_root(&newer_root);
    let older_paths = StatePaths::under(older_id.clone(), &state_root).expect("older paths");
    let newer_paths = StatePaths::under(newer_id.clone(), &state_root).expect("newer paths");
    let newer_at = jiff::Timestamp::from_second(1).unwrap();

    for (paths, workspace_id, project_root, updated_at) in [
        (
            &older_paths,
            older_id,
            older_root.join("..").join("older"),
            jiff::Timestamp::UNIX_EPOCH,
        ),
        (&newer_paths, newer_id.clone(), newer_root, newer_at),
    ] {
        std::fs::create_dir_all(&paths.root).expect("mkdir workspace");
        record::write(
            paths,
            &WorkspaceRecord {
                layout: 2,
                workspace_id,
                project_root,
                worktree_root: None,
                session_name: "recorded-session".to_owned(),
                root_class: RootClass::Repo,
                rimz_bin: None,
                rimz_build: None,
                pins: Default::default(),
                remote_control_off: Default::default(),
                agent_shell: None,
                terminal_path: None,
                skipped: Vec::new(),
                updated_at,
            },
        )
        .expect("write record");
    }

    let root = workspaces_dir_under(&state_root);
    let read_only = known_workspaces_read_only_under(&root).expect("enumerate read-only");
    assert_eq!(read_only.len(), 1);
    assert_eq!(read_only[0].workspace_id, newer_id);
    assert_eq!(read_only[0].updated_at, newer_at);

    let repairing = known_workspaces_under(&root).expect("enumerate repairing");
    assert_eq!(
        repairing, read_only,
        "root repair must not change the duplicate-session winner"
    );
    let repaired = record::read(&older_paths.workspace_record).expect("read repaired");
    assert_eq!(repaired.project_root, older_root);
    assert_eq!(repaired.updated_at, jiff::Timestamp::UNIX_EPOCH);
}

#[test]
fn known_workspaces_skips_obsolete_noncanonical_duplicate_records() {
    use crate::disk::paths::{StatePaths, workspaces_dir_under};
    use crate::workspace::record::{self, WorkspaceRecord};

    let dir = tempfile::TempDir::new().expect("tempdir");
    let state_root = dir.path().join("state");
    let project_root = dir.path().join("project");
    std::fs::create_dir_all(&project_root).expect("mkdir project");

    let canonical_root = project_root.canonicalize().expect("canonical project");
    let canonical_id = WorkspaceId::from_project_root(&canonical_root);
    let canonical_paths =
        StatePaths::under(canonical_id.clone(), &state_root).expect("canonical paths");
    std::fs::create_dir_all(&canonical_paths.root).expect("mkdir canonical");
    record::write(
        &canonical_paths,
        &WorkspaceRecord {
            layout: 2,
            workspace_id: canonical_id.clone(),
            project_root: canonical_root.clone(),
            worktree_root: None,
            session_name: "recorded-session".to_owned(),
            root_class: RootClass::Repo,
            rimz_bin: None,
            rimz_build: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: jiff::Timestamp::UNIX_EPOCH,
        },
    )
    .expect("write canonical record");

    let noncanonical_root = project_root.join("..").join("project");
    let stale_id = WorkspaceId::from_project_root(&noncanonical_root);
    assert_ne!(stale_id, canonical_id);
    let stale_paths = StatePaths::under(stale_id.clone(), &state_root).expect("stale paths");
    std::fs::create_dir_all(&stale_paths.root).expect("mkdir stale");
    record::write(
        &stale_paths,
        &WorkspaceRecord {
            layout: 2,
            workspace_id: stale_id,
            project_root: noncanonical_root,
            worktree_root: None,
            session_name: "recorded-session".to_owned(),
            root_class: RootClass::Repo,
            rimz_bin: None,
            rimz_build: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: jiff::Timestamp::now(),
        },
    )
    .expect("write stale duplicate");

    let known = known_workspaces_under(&workspaces_dir_under(&state_root)).expect("enumerate");
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].workspace_id, canonical_id);
    assert_eq!(known[0].project_root, canonical_root);
    assert_eq!(known[0].session_name, "recorded-session");
}

#[test]
fn known_workspaces_under_missing_root_is_empty() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let missing = dir.path().join("nope");
    assert!(known_workspaces_under(&missing).expect("ok").is_empty());
}

#[test]
fn recorded_room_bin_prefers_stable_then_recorded_then_current() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths =
        crate::disk::paths::StatePaths::for_workspace(workspace_id.clone()).expect("state paths");
    let recorded = dir.path().join("recorded-rimz");
    std::fs::write(&recorded, b"recorded").expect("write recorded");
    std::fs::create_dir_all(&paths.root).expect("create workspace state");
    std::fs::write(&paths.room_bin, b"stable").expect("write stable");

    assert_eq!(
        resolve_recorded_rimz_bin(&workspace_id, Some(&recorded)),
        paths.room_bin
    );
    std::fs::remove_file(&paths.room_bin).expect("remove stable");
    assert_eq!(
        resolve_recorded_rimz_bin(&workspace_id, Some(&recorded)),
        recorded
    );
    std::fs::remove_file(&recorded).expect("remove recorded");
    assert_eq!(
        resolve_recorded_rimz_bin(&workspace_id, Some(&recorded)),
        crate::proc::rimz_exe()
    );

    std::fs::remove_dir_all(&paths.root).expect("clean workspace state");
}

#[test]
fn staged_room_bin_matches_only_staged_executables_and_defers_state_lookup() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let real_home = dir.path().join("real-home");
    let real_builds = crate::disk::paths::builds_dir_under(&real_home);
    let staged_exe = real_builds.join("build-1").join("rimz");
    std::fs::create_dir_all(staged_exe.parent().unwrap()).expect("create staged dir");
    std::fs::write(&staged_exe, b"staged").expect("write staged exe");

    let real_room_bin = real_home.join("ws").join("proj-1234").join("rimz");
    std::fs::create_dir_all(real_room_bin.parent().unwrap()).expect("create room dir");
    std::fs::write(&real_room_bin, b"room").expect("write room bin");

    let missing_room_bin = real_home.join("ws").join("missing-1234").join("rimz");
    let dir_room_bin = real_home.join("ws").join("dir-1234").join("rimz");
    std::fs::create_dir_all(&dir_room_bin).expect("create non-file room_bin dir");

    let outside_exe = dir.path().join("target").join("debug").join("rimz");
    std::fs::create_dir_all(outside_exe.parent().unwrap()).expect("create outside dir");
    std::fs::write(&outside_exe, b"branch").expect("write outside exe");

    let sibling_builds_exe = real_home.join("builds-dev").join("build-1").join("rimz");
    std::fs::create_dir_all(sibling_builds_exe.parent().unwrap()).expect("create sibling dir");
    std::fs::write(&sibling_builds_exe, b"sibling").expect("write sibling exe");

    let reinstalled_exe = dir.path().join("installed").join("rimz");
    std::fs::create_dir_all(reinstalled_exe.parent().unwrap()).expect("create installed dir");
    std::fs::write(&reinstalled_exe, b"installed").expect("write installed exe");
    let reinstalled_deleted = dir.path().join("installed").join("rimz (deleted)");

    let override_bin = dir.path().join("explicit-rimz");
    let swept_deleted = real_builds.join("swept-build").join("rimz (deleted)");
    let swept_plain = real_builds.join("swept-build").join("rimz");

    let eval = |rimz_bin_env: Option<&Path>,
                current_exe: Option<&Path>,
                builds_dir: &Path,
                room_bin: &Path| {
        let mut derive_calls = 0u32;
        let staged = staged_room_bin_with(rimz_bin_env, current_exe, builds_dir, || {
            derive_calls += 1;
            Some(room_bin.to_path_buf())
        });
        let stored_helper = staged
            .clone()
            .filter(|path| path.is_file())
            .unwrap_or_else(|| {
                rimz_bin_env
                    .map(Path::to_path_buf)
                    .or_else(|| current_exe.and_then(crate::proc::resolve_existing_or_replacement))
                    .unwrap_or_else(|| PathBuf::from("rimz"))
            });
        (derive_calls, staged, stored_helper)
    };

    let mut cases = vec![
        (
            "staged_with_room_bin",
            eval(None, Some(&staged_exe), &real_builds, &real_room_bin),
            (1, Some(real_room_bin.clone()), real_room_bin.clone()),
        ),
        (
            "staged_without_room_bin",
            eval(None, Some(&staged_exe), &real_builds, &missing_room_bin),
            (1, Some(missing_room_bin), staged_exe.clone()),
        ),
        (
            "staged_with_non_file_room_bin",
            eval(None, Some(&staged_exe), &real_builds, &dir_room_bin),
            (1, Some(dir_room_bin), staged_exe.clone()),
        ),
        (
            "outside_builds_with_room_bin",
            eval(None, Some(&outside_exe), &real_builds, &real_room_bin),
            (0, None, outside_exe),
        ),
        (
            "sibling_builds_prefix_with_room_bin",
            eval(
                None,
                Some(&sibling_builds_exe),
                &real_builds,
                &real_room_bin,
            ),
            (0, None, sibling_builds_exe),
        ),
        (
            "rimz_bin_env_overrides_staged",
            eval(
                Some(&override_bin),
                Some(&staged_exe),
                &real_builds,
                &real_room_bin,
            ),
            (0, None, override_bin),
        ),
        (
            "swept_staged_with_deleted_suffix",
            eval(None, Some(&swept_deleted), &real_builds, &real_room_bin),
            (1, Some(real_room_bin.clone()), real_room_bin.clone()),
        ),
        (
            "swept_staged_without_deleted_suffix",
            eval(None, Some(&swept_plain), &real_builds, &real_room_bin),
            (1, Some(real_room_bin.clone()), real_room_bin.clone()),
        ),
        (
            "reinstalled_outside_builds_strips_deleted_suffix",
            eval(
                None,
                Some(&reinstalled_deleted),
                &real_builds,
                &real_room_bin,
            ),
            (0, None, reinstalled_exe),
        ),
        (
            "missing_current_exe_skips_state_lookup",
            eval(None, None, &real_builds, &real_room_bin),
            (0, None, PathBuf::from("rimz")),
        ),
    ];

    #[cfg(unix)]
    {
        let link_home = dir.path().join("link-home");
        std::os::unix::fs::symlink(&real_home, &link_home).expect("symlink home");
        let link_builds = crate::disk::paths::builds_dir_under(&link_home);
        let link_room_bin = link_home.join("ws").join("proj-1234").join("rimz");
        let link_staged_exe = link_builds.join("build-1").join("rimz");

        cases.push((
            "symlinked_home_with_kernel_resolved_exe",
            eval(None, Some(&staged_exe), &link_builds, &link_room_bin),
            (1, Some(link_room_bin.clone()), link_room_bin.clone()),
        ));
        cases.push((
            "real_home_with_symlinked_exe",
            eval(None, Some(&link_staged_exe), &real_builds, &real_room_bin),
            (1, Some(real_room_bin.clone()), real_room_bin),
        ));
        cases.push((
            "symlinked_home_with_swept_deleted_exe",
            eval(None, Some(&swept_deleted), &link_builds, &link_room_bin),
            (1, Some(link_room_bin.clone()), link_room_bin),
        ));
    }

    let actual: Vec<_> = cases
        .iter()
        .map(|(name, actual, _)| (*name, actual.clone()))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(name, _, expected)| (*name, expected.clone()))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn staged_room_bin_is_none_for_non_staged_process_when_room_bin_exists() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths =
        crate::disk::paths::StatePaths::for_workspace(workspace_id.clone()).expect("state paths");
    std::fs::create_dir_all(&paths.root).expect("create workspace state");
    std::fs::write(&paths.room_bin, b"stable").expect("write stable");

    assert_eq!(staged_room_bin(&workspace_id), None);

    std::fs::remove_dir_all(&paths.root).expect("clean workspace state");
}

#[test]
fn resolve_marker_finds_cargo_toml_ancestor() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let resolved =
        resolve_marker(here, &crate::disk::paths::rimz_home()).expect("Cargo.toml above us");
    assert!(resolved.join("Cargo.toml").exists());
}

use std::ffi::OsString;

/// An injected env carrying the identity pin, the test-side twin of the
/// session environment a real pane inherits.
fn pin_of(workspace_id: String, project_root: PathBuf) -> impl Fn(&str) -> Option<OsString> {
    move |key: &str| match key {
        ENV_WORKSPACE_ID => Some(workspace_id.clone().into()),
        ENV_PROJECT_ROOT => Some(project_root.clone().into_os_string()),
        _ => None,
    }
}

fn no_env(_key: &str) -> Option<OsString> {
    None
}

/// A bare directory and a marker directory, the fixture every pin test
/// shares: the pin names the bare dir, the cwd sits in the marker dir.
fn pin_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let pinned_root = dir.path().join("room");
    let marker_dir = dir.path().join("project");
    std::fs::create_dir_all(&pinned_root).expect("mkdir room");
    std::fs::create_dir_all(&marker_dir).expect("mkdir project");
    std::fs::write(marker_dir.join("Cargo.toml"), "[package]\n").expect("marker");
    (dir, pinned_root, marker_dir)
}

fn init_git_repo(path: &Path) {
    std::fs::create_dir_all(path).expect("mkdir repo");
    let run = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(path)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "rimz@example.test"]);
    run(&["config", "user.name", "RimZ Test"]);
    std::fs::write(path.join("README.md"), "base\n").expect("base file");
    run(&["add", "README.md"]);
    run(&["commit", "-m", "base"]);
}

#[test]
fn at_launch_dir_preserves_the_room_and_resolves_the_directories_own_repo() {
    let dir = tempfile::tempdir().unwrap();
    let room = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let repo = repo.canonicalize().unwrap();
    let linked = dir.path().join("linked");
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["worktree", "add", "-b", "linked"])
            .arg(&linked)
            .status()
            .unwrap()
            .success()
    );
    let plain = dir.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    for (path, root, branch) in [
        (&repo, Some(&repo), Some("main")),
        (&linked, Some(&repo), Some("linked")),
        (&plain, None, None),
    ] {
        let path = path.canonicalize().unwrap();
        let launch = room.at_launch_dir(&path).unwrap();
        assert_eq!(launch.worktree_root, path);
        assert_eq!(launch.cwd_project_root.as_ref(), root);
        assert_eq!(launch.worktree_branch.as_deref(), branch);
        assert_eq!(launch.project_root, room.project_root);
        assert_eq!(launch.workspace_id, room.workspace_id);
        assert_eq!(launch.session_name, room.session_name);
        assert_eq!(launch.root_class, room.root_class);
        assert_eq!(launch.mux_hint, room.mux_hint);
    }
}

#[test]
fn git_resolution_batches_probes_without_changing_roots_or_branches() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let repo = repo.canonicalize().unwrap();
    let linked = dir.path().join("linked");
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["worktree", "add", "-b", "linked"])
            .arg(&linked)
            .status()
            .unwrap()
            .success()
    );
    let env = pin_of(
        WorkspaceId::from_project_root(&repo).to_string(),
        repo.clone(),
    );
    for (start, branch) in [(&repo, "main"), (&linked, "linked")] {
        let before = crate::proc::testkit::spawn_count();
        let resolved = WorkspaceResolver::resolve_with_home(
            ResolveMode::Participate,
            start,
            None,
            &env,
            NO_SCAN,
            dir.path(),
        )
        .unwrap();
        assert_eq!(crate::proc::testkit::spawn_count() - before, 1);
        assert_eq!(resolved.project_root, repo);
        assert_eq!(resolved.cwd_project_root.as_ref(), Some(&repo));
        assert_eq!(resolved.worktree_root, start.canonicalize().unwrap());
        assert_eq!(resolved.worktree_branch.as_deref(), Some(branch));
        assert_eq!(resolved.root_class, RootClass::Repo);
    }
    assert!(
        Command::new("git")
            .current_dir(&linked)
            .args(["checkout", "--detach"])
            .status()
            .unwrap()
            .success()
    );
    let before = crate::proc::testkit::spawn_count();
    let detached = WorkspaceResolver::resolve_with_home(
        ResolveMode::Participate,
        &linked,
        None,
        &env,
        NO_SCAN,
        dir.path(),
    )
    .unwrap();
    assert_eq!(crate::proc::testkit::spawn_count() - before, 1);
    assert_eq!(detached.worktree_branch, None);
    for (name, class) in [
        ("unborn", RootClass::Repo),
        ("bare", RootClass::Directory),
        ("marker", RootClass::Marker),
    ] {
        let root = dir.path().join(name);
        std::fs::create_dir(&root).unwrap();
        if name == "unborn" {
            assert!(
                Command::new("git")
                    .current_dir(&root)
                    .args(["init", "-b", "unborn"])
                    .status()
                    .unwrap()
                    .success()
            );
        } else if name == "marker" {
            std::fs::write(root.join("Cargo.toml"), "[package]\n").unwrap();
        }
        let before = crate::proc::testkit::spawn_count();
        let resolved = WorkspaceResolver::resolve_with_home(
            ResolveMode::Create,
            &root,
            None,
            &no_env,
            NO_SCAN,
            dir.path(),
        )
        .unwrap();
        assert_eq!(crate::proc::testkit::spawn_count() - before, 2);
        assert_eq!(resolved.project_root, root.canonicalize().unwrap());
        assert_eq!(resolved.worktree_root, resolved.project_root);
        assert_eq!(resolved.root_class, class);
        assert_eq!(resolved.worktree_branch, None);
    }
    let pinned = dir.path().join("bare").canonicalize().unwrap();
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned).to_string(),
        pinned.clone(),
    );
    let before = crate::proc::testkit::spawn_count();
    let resolved = WorkspaceResolver::resolve_with_home(
        ResolveMode::Participate,
        &repo,
        None,
        &env,
        NO_SCAN,
        dir.path(),
    )
    .unwrap();
    assert_eq!(crate::proc::testkit::spawn_count() - before, 2);
    assert_eq!(resolved.project_root, pinned);
    assert_eq!(resolved.cwd_project_root, Some(repo));
    assert_eq!(resolved.root_class, RootClass::Directory);
    assert_eq!(resolved.worktree_branch.as_deref(), Some("main"));
}

#[test]
fn participant_pin_beats_the_static_ladder() {
    let (_dir, pinned_root, marker_dir) = pin_fixture();
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned_root).to_string(),
        pinned_root.clone(),
    );

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &marker_dir, None, &env, NO_SCAN)
            .expect("resolve");
    assert_eq!(resolved.project_root, pinned_root);
    assert_eq!(
        resolved.workspace_id,
        WorkspaceId::from_project_root(&pinned_root),
    );
    // The cwd still names the worktree the participant works in.
    assert_eq!(
        resolved.worktree_root,
        marker_dir.canonicalize().expect("canonical project"),
    );
    assert_eq!(resolved.root_class, RootClass::Directory);
    assert_eq!(resolved.cwd_project_root, None);
}

#[test]
fn participant_pin_tracks_the_starting_paths_repo_root() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let pinned_root = dir.path().join("room");
    let current_root = dir.path().join("current");
    init_git_repo(&pinned_root);
    init_git_repo(&current_root);
    let start = current_root.join("nested");
    std::fs::create_dir(&start).expect("nested cwd");
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let current_root = current_root.canonicalize().expect("canonical current");
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned_root).to_string(),
        pinned_root.clone(),
    );

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &start, None, &env, NO_SCAN)
            .expect("resolve");

    assert_eq!(resolved.project_root, pinned_root);
    assert_eq!(resolved.cwd_project_root, Some(current_root));
}

#[test]
fn participant_pin_tracks_main_repo_from_a_linked_worktree() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let pinned_root = dir.path().join("room");
    let current_root = dir.path().join("current");
    let linked = dir.path().join("linked");
    std::fs::create_dir_all(&pinned_root).expect("room");
    init_git_repo(&current_root);
    let status = std::process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "linked",
            linked.to_str().expect("utf8 path"),
        ])
        .current_dir(&current_root)
        .status()
        .expect("add linked worktree");
    assert!(status.success());
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let current_root = current_root.canonicalize().expect("canonical current");
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned_root).to_string(),
        pinned_root,
    );

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &linked, None, &env, NO_SCAN)
            .expect("resolve");

    assert_eq!(resolved.cwd_project_root, Some(current_root));
}

#[test]
fn create_mode_ignores_the_pin() {
    let (_dir, pinned_root, marker_dir) = pin_fixture();
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned_root).to_string(),
        pinned_root,
    );

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Create, &marker_dir, None, &env, NO_SCAN)
            .expect("resolve");
    assert_eq!(
        resolved.project_root,
        marker_dir.canonicalize().expect("canonical project"),
    );
    assert_eq!(resolved.root_class, RootClass::Marker);
    assert_eq!(resolved.cwd_project_root, None);
}

#[test]
fn create_mode_refuses_a_missing_starting_path() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let missing = dir.path().join("missing");

    let err =
        WorkspaceResolver::resolve_with(ResolveMode::Create, &missing, None, &no_env, NO_SCAN)
            .expect_err("missing path must fail");

    assert_eq!(
        err.to_string(),
        format!(
            "could not resolve workspace from {}: the path does not exist; check the path or create the directory first",
            missing.display()
        )
    );
}

#[test]
fn participate_mode_keeps_missing_path_fallback() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let missing = dir.path().join("missing");

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &missing, None, &no_env, NO_SCAN)
            .expect("participant resolution must not fail");

    assert_eq!(resolved.project_root, missing);
}

#[test]
fn root_override_beats_the_pin() {
    let (dir, pinned_root, marker_dir) = pin_fixture();
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned_root).to_string(),
        pinned_root,
    );
    let forced = dir.path().join("forced");
    init_git_repo(&forced);

    let resolved = WorkspaceResolver::resolve_with(
        ResolveMode::Participate,
        &marker_dir,
        Some(forced.clone()),
        &env,
        NO_SCAN,
    )
    .expect("resolve");
    assert_eq!(
        resolved.project_root,
        forced.canonicalize().expect("canonical forced"),
    );
    assert_eq!(
        resolved.cwd_project_root,
        Some(resolved.project_root.clone())
    );
}

#[test]
fn mismatched_pin_falls_back_to_the_static_ladder() {
    let (_dir, pinned_root, marker_dir) = pin_fixture();
    // An id that does not hash from the pinned root: stale or corrupt env.
    let env = pin_of(
        WorkspaceId::from_project_root(Path::new("/somewhere/else")).to_string(),
        pinned_root,
    );

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &marker_dir, None, &env, NO_SCAN)
            .expect("resolve");
    assert_eq!(
        resolved.project_root,
        marker_dir.canonicalize().expect("canonical project"),
    );
    assert_eq!(resolved.root_class, RootClass::Marker);
}

#[test]
fn vanished_pin_root_falls_back_to_the_static_ladder() {
    let (dir, pinned_root, marker_dir) = pin_fixture();
    let gone = dir.path().join("gone");
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned_root).to_string(),
        gone,
    );

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &marker_dir, None, &env, NO_SCAN)
            .expect("resolve");
    assert_eq!(resolved.root_class, RootClass::Marker);
}

#[test]
fn unparseable_pin_falls_back_to_the_static_ladder() {
    let (_dir, pinned_root, marker_dir) = pin_fixture();
    let env = pin_of("not-a-workspace-id".to_owned(), pinned_root);

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &marker_dir, None, &env, NO_SCAN)
            .expect("resolve");
    assert_eq!(resolved.root_class, RootClass::Marker);
}

#[test]
fn bare_directory_resolves_as_a_directory_workspace() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&scratch).expect("mkdir scratch");

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Create, &scratch, None, &no_env, NO_SCAN)
            .expect("resolve");
    assert_eq!(resolved.root_class, RootClass::Directory);
    assert_eq!(
        resolved.project_root,
        scratch.canonicalize().expect("canonical scratch"),
    );
    assert_eq!(resolved.project_root, resolved.worktree_root);
    assert_eq!(resolved.cwd_project_root, None);
}

#[test]
fn persisted_project_root_absolutizes_a_vanished_relative_root() {
    let relative = Path::new("target/rimz-vanished-persisted-root");
    assert!(!relative.exists(), "fixture root must stay nonexistent");
    let absolute = crate::utils::path::normalize_path_lexical(
        &std::env::current_dir().expect("current dir").join(relative),
    );

    assert_eq!(
        WorkspaceResolver::persisted_project_root(relative).expect("resolve persisted root"),
        absolute
    );
}

#[test]
fn fresh_git_resolution_tracks_the_project_root() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Create, &repo, None, &no_env, NO_SCAN)
            .expect("resolve");

    assert_eq!(
        resolved.cwd_project_root.as_deref(),
        Some(resolved.project_root.as_path())
    );
}

#[test]
fn nonexistent_dotted_root_override_is_normalized_before_identity() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let dotted = dir.path().join("missing").join("..").join("project");
    assert!(!dotted.exists(), "fixture root must stay nonexistent");

    let resolved = WorkspaceResolver::resolve(dir.path(), Some(dotted)).expect("resolve");
    let expected = crate::utils::path::normalize_path_lexical(&dir.path().join("project"));

    assert!(resolved.project_root.is_absolute());
    assert!(
        resolved
            .project_root
            .components()
            .all(|component| !matches!(
                component,
                std::path::Component::CurDir | std::path::Component::ParentDir
            ))
    );
    assert_eq!(resolved.project_root, expected);
    assert_eq!(
        resolved.workspace_id,
        WorkspaceId::from_project_root(&expected),
    );
}

#[test]
fn lexical_normalization_folds_bare_cur_dir_to_empty() {
    // The sharp edge `normalized_root` guards against: folding `.` lexically
    // erases it, so an unresolved relative root must never reach the hash.
    assert_eq!(
        crate::utils::path::normalize_path_lexical(std::path::Path::new(".")),
        std::path::PathBuf::new(),
    );
}

#[test]
fn relative_root_refuses_when_the_cwd_is_unlinked() {
    // nextest runs each test in its own process, so unlinking this process's
    // cwd cannot disturb a sibling test.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&scratch).expect("create scratch");
    std::env::set_current_dir(&scratch).expect("enter scratch");
    std::fs::remove_dir(&scratch).expect("unlink scratch");

    // `canonicalize(".")` and `current_dir()` now fail together — the exact
    // shape that used to fold to `""` and mint one shared identity.
    let err = super::normalized_root(std::path::PathBuf::from("."))
        .expect_err("an unlinked cwd must refuse, not resolve to an empty root");
    assert!(
        err.to_string().contains("current directory is unreadable"),
        "error should name the unreadable cwd and its fix, got: {err}"
    );
}

#[test]
fn resolution_refuses_rather_than_minting_the_empty_root_identity() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&scratch).expect("create scratch");
    std::env::set_current_dir(&scratch).expect("enter scratch");
    std::fs::remove_dir(&scratch).expect("unlink scratch");

    let resolved = WorkspaceResolver::resolve(std::path::Path::new("."), None);
    assert!(
        resolved.is_err(),
        "resolving from an unlinked cwd must fail; \
         succeeding collapses every caller into one shared store"
    );
}

#[test]
fn create_mode_accepts_home_like_directory_root() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("mkdir home");
    let home_env = |key: &str| (key == "HOME").then(|| home.clone().into_os_string());

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Create, &home, None, &home_env, NO_SCAN)
            .expect("resolve");
    assert_eq!(resolved.root_class, RootClass::Directory);
    assert_eq!(resolved.project_root, home.canonicalize().expect("home"));
}

#[test]
fn participants_never_refuse_a_pathological_root() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("mkdir home");
    let home_env = |key: &str| (key == "HOME").then(|| home.clone().into_os_string());

    // A hook on the agent's critical path degrades, never errors: the
    // pinless fallback still resolves the directory tier at $HOME.
    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &home, None, &home_env, NO_SCAN)
            .expect("resolve");
    assert_eq!(resolved.root_class, RootClass::Directory);
}

#[test]
fn pin_env_carries_both_identity_keys() {
    assert_eq!(ENV_CHANNEL, "RIMZ_CHANNEL");
    assert_eq!(ENV_WORKTREE_PATH, "RIMZ_WORKTREE_PATH");
    let root = Path::new("/repo");
    let env = pin_env(&WorkspaceId::from_project_root(root), root);
    assert_eq!(
        env.get(ENV_WORKSPACE_ID),
        Some(&WorkspaceId::from_project_root(root).to_string()),
    );
    assert_eq!(env.get(ENV_PROJECT_ROOT), Some(&"/repo".to_owned()));
}

#[test]
fn pane_pin_env_extends_the_session_pin_with_worktree_and_channel() {
    let project_root = Path::new("/proj root");
    let worktree_path = Path::new("/proj root/wt");
    let ws = WorkspaceId::from_project_root(project_root);
    let mut expected = pin_env(&ws, project_root);
    expected.insert("RIMZ".to_owned(), "1".to_owned());
    expected.insert(ENV_WORKTREE_PATH.to_owned(), "/proj root/wt".to_owned());
    expected.insert(ENV_CHANNEL.to_owned(), String::new());
    for channel in [None, Some("")] {
        assert_eq!(
            pane_pin_env(&ws, project_root, worktree_path, channel),
            expected,
            "channel {channel:?}"
        );
    }
    expected.insert(ENV_CHANNEL.to_owned(), "feature".to_owned());
    assert_eq!(
        pane_pin_env(&ws, project_root, worktree_path, Some("feature")),
        expected
    );
}

/// The scan-side twin of [`pin_of`]: a sibling agent process carrying the
/// room's pin at the hook's cwd.
fn scan_of(root: PathBuf) -> impl Fn(&Path) -> Vec<PathBuf> {
    move |_cwd: &Path| vec![root.clone()]
}

#[test]
fn recovered_pin_beats_the_static_ladder() {
    let (_dir, pinned_root, marker_dir) = pin_fixture();
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let scan = scan_of(pinned_root.clone());

    let resolved = WorkspaceResolver::resolve_with(
        ResolveMode::Participate,
        &marker_dir,
        None,
        &no_env,
        &scan,
    )
    .expect("resolve");
    assert_eq!(resolved.project_root, pinned_root);
    assert_eq!(
        resolved.workspace_id,
        WorkspaceId::from_project_root(&pinned_root),
    );
    // The cwd still names the worktree the participant works in.
    assert_eq!(
        resolved.worktree_root,
        marker_dir.canonicalize().expect("canonical project"),
    );
    assert_eq!(resolved.root_class, RootClass::Directory);
}

#[test]
fn env_pin_beats_the_recovered_pin() {
    let (dir, pinned_root, marker_dir) = pin_fixture();
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let other_root = dir.path().join("other");
    std::fs::create_dir_all(&other_root).expect("mkdir other");
    let env = pin_of(
        WorkspaceId::from_project_root(&pinned_root).to_string(),
        pinned_root.clone(),
    );
    let scan = scan_of(other_root.canonicalize().expect("canonical other"));

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Participate, &marker_dir, None, &env, &scan)
            .expect("resolve");
    assert_eq!(resolved.project_root, pinned_root);
}

#[test]
fn daemon_mode_sibling_pin_beats_a_valid_ambient_pin() {
    let (dir, ambient_root, marker_dir) = pin_fixture();
    let ambient_root = ambient_root.canonicalize().expect("canonical ambient");
    let sibling_root = dir.path().join("sibling");
    std::fs::create_dir_all(&sibling_root).expect("mkdir sibling");
    let env = pin_of(
        WorkspaceId::from_project_root(&ambient_root).to_string(),
        ambient_root,
    );
    let sibling_root = sibling_root.canonicalize().expect("canonical sibling");
    let scan = scan_of(sibling_root.clone());

    let resolved = WorkspaceResolver::resolve_with(
        ResolveMode::ParticipateDaemon,
        &marker_dir,
        None,
        &env,
        &scan,
    )
    .expect("resolve");
    assert_eq!(resolved.project_root, sibling_root);
}

#[test]
fn daemon_mode_without_sibling_ignores_the_ambient_pin() {
    let (_dir, ambient_root, marker_dir) = pin_fixture();
    let ambient_root = ambient_root.canonicalize().expect("canonical ambient");
    let env = pin_of(
        WorkspaceId::from_project_root(&ambient_root).to_string(),
        ambient_root,
    );

    let resolved = WorkspaceResolver::resolve_with(
        ResolveMode::ParticipateDaemon,
        &marker_dir,
        None,
        &env,
        NO_SCAN,
    )
    .expect("resolve");
    assert_eq!(
        resolved.project_root,
        marker_dir.canonicalize().expect("canonical marker"),
    );
}

#[test]
fn daemon_mode_root_override_wins() {
    let (dir, ambient_root, marker_dir) = pin_fixture();
    let ambient_root = ambient_root.canonicalize().expect("canonical ambient");
    let sibling_root = dir.path().join("sibling");
    let forced_root = dir.path().join("forced");
    std::fs::create_dir_all(&sibling_root).expect("mkdir sibling");
    std::fs::create_dir_all(&forced_root).expect("mkdir forced");
    let env = pin_of(
        WorkspaceId::from_project_root(&ambient_root).to_string(),
        ambient_root,
    );
    let scan = scan_of(sibling_root.canonicalize().expect("canonical sibling"));

    let resolved = WorkspaceResolver::resolve_with(
        ResolveMode::ParticipateDaemon,
        &marker_dir,
        Some(forced_root.clone()),
        &env,
        &scan,
    )
    .expect("resolve");
    assert_eq!(
        resolved.project_root,
        forced_root.canonicalize().expect("canonical forced"),
    );
}

#[test]
fn daemon_mode_split_sibling_pins_fall_back_to_the_static_ladder() {
    let (dir, ambient_root, marker_dir) = pin_fixture();
    let ambient_root = ambient_root.canonicalize().expect("canonical ambient");
    let sibling_root = dir.path().join("sibling");
    let other_sibling_root = dir.path().join("other-sibling");
    std::fs::create_dir_all(&sibling_root).expect("mkdir sibling");
    std::fs::create_dir_all(&other_sibling_root).expect("mkdir other sibling");
    let env = pin_of(
        WorkspaceId::from_project_root(&ambient_root).to_string(),
        ambient_root,
    );
    let sibling_root = sibling_root.canonicalize().expect("canonical sibling");
    let other_sibling_root = other_sibling_root
        .canonicalize()
        .expect("canonical other sibling");
    let scan = move |_cwd: &Path| vec![sibling_root.clone(), other_sibling_root.clone()];

    let resolved = WorkspaceResolver::resolve_with(
        ResolveMode::ParticipateDaemon,
        &marker_dir,
        None,
        &env,
        &scan,
    )
    .expect("resolve");
    assert_eq!(
        resolved.project_root,
        marker_dir.canonicalize().expect("canonical marker"),
    );
}

#[test]
fn split_recovered_pins_fall_back_to_the_static_ladder() {
    let (dir, pinned_root, marker_dir) = pin_fixture();
    let other_root = dir.path().join("other");
    std::fs::create_dir_all(&other_root).expect("mkdir other");
    let pinned_root = pinned_root.canonicalize().expect("canonical room");
    let other_root = other_root.canonicalize().expect("canonical other");
    let scan = move |_cwd: &Path| vec![pinned_root.clone(), other_root.clone()];

    let resolved = WorkspaceResolver::resolve_with(
        ResolveMode::Participate,
        &marker_dir,
        None,
        &no_env,
        &scan,
    )
    .expect("resolve");
    assert_eq!(resolved.root_class, RootClass::Marker);
}

#[test]
fn agreeing_recovered_pins_dedup_to_one_root() {
    let root = PathBuf::from("/repo");
    assert_eq!(
        recover_pinned_root(Path::new("/cwd"), &|_| vec![root.clone(), root.clone()]),
        Some(root),
    );
}

#[test]
fn create_mode_ignores_the_recovered_pin() {
    let (_dir, pinned_root, marker_dir) = pin_fixture();
    let scan = scan_of(pinned_root.canonicalize().expect("canonical room"));

    let resolved =
        WorkspaceResolver::resolve_with(ResolveMode::Create, &marker_dir, None, &no_env, &scan)
            .expect("resolve");
    assert_eq!(resolved.root_class, RootClass::Marker);
}

#[test]
fn verify_pin_is_the_single_validation_path() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical root");
    let id = WorkspaceId::from_project_root(&root).to_string();

    assert_eq!(verify_pin(&id, &root), Some(root.clone()));
    assert_eq!(verify_pin("not-a-workspace-id", &root), None);
    assert_eq!(verify_pin(&id, &dir.path().join("gone")), None);
    let other = WorkspaceId::from_project_root(Path::new("/somewhere/else")).to_string();
    assert_eq!(verify_pin(&other, &root), None);
}
