use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn paths(root: &Path) -> StatePaths {
    StatePaths::for_project_root_under(&root.join("project"), root).unwrap()
}

#[test]
fn account_verdict_uses_the_empty_root_and_its_git_ancestry() {
    let temp = tempfile::tempdir().unwrap();
    let paths = paths(temp.path());
    let root = temp.path().join("empty");
    let config = temp.path().join("claude.json");
    let env = BTreeMap::from([
        ("HOME".into(), temp.path().display().to_string()),
        (
            "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
            config.display().to_string(),
        ),
        (
            "RIMZ_CODEX_CONFIG".into(),
            temp.path().join("codex.toml").display().to_string(),
        ),
    ]);
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let grok = AgentKind::new_unchecked("grok");
    assert!(matches!(
        verdict_at(&root, &claude, &env),
        Verdict::Grant(gap) if gap.grant.is_ok() && gap.key == root
    ));
    assert!(matches!(
        verdict_at(&root, &grok, &env),
        Verdict::ExactKey(gap) if gap.grant.is_err() && gap.key == root
    ));
    fs::write(&config, serde_json::to_vec(&serde_json::json!({"projects": {root.display().to_string(): {"hasTrustDialogAccepted": true}}})).unwrap()).unwrap();
    assert_eq!(verdict_at(&root, &claude, &env), Verdict::Applies);
    assert_eq!(verdict_at(&root, &codex, &env), Verdict::Applies);
    assert_eq!(
        verdict_at(&root, &AgentKind::new_unchecked("pi"), &env),
        Verdict::Applies
    );
    let grok_trust = temp.path().join(".grok/trusted_folders.toml");
    fs::create_dir_all(grok_trust.parent().unwrap()).unwrap();
    fs::write(
        &grok_trust,
        format!(
            "[folders.{}]\ntrusted = true\ndecided_at = 1700000000\n",
            toml::Value::String(root.display().to_string())
        ),
    )
    .unwrap();
    assert!(matches!(
        verdict_at(&root, &grok, &env),
        Verdict::ExactKey(gap) if gap.grant.is_err() && gap.key == root
    ));
    fs::write(
        &grok_trust,
        format!(
            "[folders.{}]\ntrusted = false\ndecided_at = 1700000000\n",
            toml::Value::String(root.display().to_string())
        ),
    )
    .unwrap();
    assert!(matches!(
        verdict_at(&root, &grok, &env),
        Verdict::ExactKey(gap) if gap.grant.is_err() && gap.key == root
    ));
    fs::write(
        temp.path().join("codex.toml"),
        format!(
            "[projects.{}]\ntrust_level = 'untrusted'\n",
            toml::Value::String(root.display().to_string())
        ),
    )
    .unwrap();
    assert!(matches!(verdict_at(&root, &codex, &env), Verdict::Restricted { key } if key == root));
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(temp.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        matches!(verdict_at(&root, &claude, &env), Verdict::Fallback(gap) if gap.grant.is_err() && gap.key == temp.path())
    );
    assert!(matches!(
        verdict_at(&root, &grok, &env),
        Verdict::Fallback(gap)
            if gap.grant.is_ok() && gap.key == temp.path()
    ));
    fs::remove_file(temp.path().join("codex.toml")).unwrap();
    assert!(matches!(
        verdict_at(&root, &codex, &env),
        Verdict::Fallback(gap)
            if gap.grant.is_ok() && gap.key == temp.path()
    ));
    assert_eq!(paths.empty_dir_root(), root);
}

#[test]
fn empty_dir_inside_linked_worktree_is_keyed_and_trusted_by_the_main_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let main = temp.path().join("main");
    let wt = temp.path().join("wt");
    fs::create_dir_all(&main).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["commit", "--allow-empty", "-q", "-m", "init"],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&main)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    assert!(
        std::process::Command::new("git")
            .current_dir(&main)
            .args(["worktree", "add", "-q", "-b", "wt"])
            .arg(&wt)
            .status()
            .unwrap()
            .success()
    );
    let root = wt.join("empty");
    let claude_config = temp.path().join("claude.json");
    let codex_config = temp.path().join("codex.toml");
    let env = BTreeMap::from([
        ("HOME".into(), temp.path().display().to_string()),
        (
            "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
            claude_config.display().to_string(),
        ),
        (
            "RIMZ_CODEX_CONFIG".into(),
            codex_config.display().to_string(),
        ),
    ]);
    let main_canon = main.canonicalize().unwrap();
    for kind in ["grok", "claude", "codex"] {
        let verdict = verdict_at(&root, &AgentKind::new_unchecked(kind), &env);
        assert!(
            matches!(
                &verdict,
                Verdict::Fallback(gap) if gap.grant.is_ok() && gap.key == main_canon
            ),
            "{kind}: {verdict:?}"
        );
    }
    fs::write(
        &claude_config,
        serde_json::json!({"projects": {main_canon.display().to_string(): {"hasTrustDialogAccepted": true}}}).to_string(),
    )
    .unwrap();
    fs::write(
        &codex_config,
        format!(
            "[projects.{}]\ntrust_level = 'trusted'\n",
            toml::Value::String(main_canon.display().to_string())
        ),
    )
    .unwrap();
    let agent_dir = root.join("room/calm-fox");
    fs::create_dir_all(agent_dir.join(".git")).unwrap();
    for kind in ["claude", "codex"] {
        assert_eq!(
            verdict_at(&root, &AgentKind::new_unchecked(kind), &env),
            Verdict::Applies,
            "{kind}"
        );
        super::super::preflight_launch_dir(
            super::super::definition_by_kind(kind).unwrap(),
            &agent_dir,
            None,
            &env,
            super::super::LaunchDirMode::Supervised,
        )
        .unwrap();
    }
}

#[test]
fn exact_key_provider_falls_back_with_trust_on_and_applies_with_trust_off() {
    let temp = tempfile::tempdir().unwrap();
    let paths = paths(temp.path());
    let root = paths.empty_dir_root();
    let grok_home = temp.path().join("grok");
    let grok_trust = grok_home.join("trusted_folders.toml");
    fs::create_dir_all(&grok_home).unwrap();
    let grok = AgentKind::new_unchecked("grok");
    let adapter = super::super::find_definition("grok").unwrap();

    let env = BTreeMap::from([
        ("HOME".into(), temp.path().display().to_string()),
        ("GROK_HOME".into(), grok_home.display().to_string()),
    ]);

    let result = settle_trust(&root, &grok, &env, |_| {
        panic!("exact-key provider must never grant the empty root")
    });
    let err = result.unwrap_err();
    assert!(
        err.contains("trusts each folder separately") && !err.contains("would also trust"),
        "expected exact-key fallback cause, got: {err}"
    );
    assert!(!grok_trust.exists());

    fs::write(
        &grok_trust,
        format!(
            "[folders.{}]\ntrusted = true\ndecided_at = 1700000000\n",
            toml::Value::String(resolved_root(&root).display().to_string())
        ),
    )
    .unwrap();
    let child_probe = paths.empty_agent_dir("calm-fox");
    assert!(
        matches!(
            adapter.folder_trust(&child_probe, None, &env),
            Some(FolderTrust::Undecided(_))
        ),
        "hand-trusting the empty root must leave Grok's per-agent child undecided"
    );
    let result = settle_trust(&root, &grok, &env, |_| {
        panic!("hand-trusted empty root must not trigger a write")
    });
    assert!(
        result
            .as_ref()
            .is_err_and(|err| err.contains("trusts each folder separately")),
        "hand-trusted empty root must still fall back for exact-key provider: {result:?}"
    );

    let mut env_off = env.clone();
    env_off.insert("GROK_FOLDER_TRUST".into(), "0".into());
    assert_eq!(verdict_at(&root, &grok, &env_off), Verdict::Applies);
    assert_eq!(
        settle_trust(&root, &grok, &env_off, |_| {
            panic!("trust-off account needs no grant")
        }),
        Ok(None)
    );
    let prepared = prepare(&paths, &[], Some("calm-fox")).unwrap();
    assert_eq!(
        adapter.folder_trust(&prepared.cwd, None, &env_off),
        Some(FolderTrust::Decided),
        "prepared child directory must pass Grok folder trust when trust is off"
    );

    fs::write(
        grok_home.join("config.toml"),
        "[folder_trust]\nenabled = false\n",
    )
    .unwrap();
    assert_eq!(verdict_at(&root, &grok, &env), Verdict::Applies);
    assert_eq!(
        adapter.folder_trust(&prepared.cwd, None, &env),
        Some(FolderTrust::Decided),
        "prepared child directory must pass Grok folder trust when config disables trust"
    );

    fs::remove_file(grok_home.join("config.toml")).unwrap();
    let real_empty_child = crate::disk::paths::empty_dir_root()
        .join("ws-exact-key-check")
        .join("calm-fox");
    let refusal = super::super::preflight_launch_dir(
        adapter,
        &real_empty_child,
        None,
        &env,
        super::super::LaunchDirMode::Supervised,
    )
    .unwrap_err()
    .to_string();
    assert!(
        !refusal.contains("rimz trust grant --empty-dir")
            && refusal.contains("rimz trust grant --harness grok"),
        "preflight_launch_dir must not offer --empty-dir for an exact-key provider: {refusal}"
    );
    let notice = crate::launcher::trust::preflight(
        "grok",
        &real_empty_child,
        adapter.folder_trust(&real_empty_child, None, &env),
        None,
    )
    .unwrap()
    .unwrap()
    .to_string();
    assert!(
        !notice.contains("rimz trust grant --empty-dir")
            && notice.contains("rimz trust grant --harness grok"),
        "launcher::trust::preflight must not offer --empty-dir for an exact-key provider: {notice}"
    );
}

#[test]
fn root_under_symlinked_home_keeps_one_trust_key_before_and_after_creation() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    let root = link.join("missing/empty");
    let env = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        (
            "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
            home.join("claude.json").display().to_string(),
        ),
    ]);
    let trust = probe_at(&root, &AgentKind::new_unchecked("claude"), &env);
    assert!(
        matches!(
            &trust,
            Some((FolderTrust::Undecided(gap), _)) if gap.key == home.join("missing/empty")
        ),
        "missing roots must use the key that later reads resolve: {trust:?}"
    );
    assert!(!root.exists());
    fs::create_dir_all(&root).unwrap();
    assert_eq!(
        resolved_root(&root).as_os_str(),
        root.canonicalize().unwrap().as_os_str(),
        "an existing root resolves to its canonical path, with no trailing separator"
    );
}

#[test]
fn a_missing_root_resolves_to_the_path_it_has_once_created() {
    let temp = tempfile::tempdir().unwrap();
    let canonical = temp.path().canonicalize().unwrap();
    assert_eq!(
        resolved_root(&temp.path().join("missing/../home/empty")),
        canonical.join("home/empty")
    );
    let relative = Path::new("no-such-rimz-home/empty");
    assert_eq!(
        resolved_root(relative),
        std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(relative)
    );
}

struct GrantFixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
    env: BTreeMap<String, String>,
}

impl GrantFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("empty");
        let config = temp.path().join("provider.json");
        fs::write(&config, r#"{"other_writer": 0}"#).unwrap();
        let env = BTreeMap::from([
            ("HOME".into(), temp.path().display().to_string()),
            (
                "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
                config.display().to_string(),
            ),
            ("RIMZ_CODEX_CONFIG".into(), config.display().to_string()),
        ]);
        Self {
            _temp: temp,
            root,
            config,
            env,
        }
    }
}

#[test]
fn grant_retries_several_changes_and_preserves_the_other_writer() {
    let fixture = GrantFixture::new();
    let mut attempts = 0;
    let result = settle_trust(
        &fixture.root,
        &AgentKind::new_unchecked("claude"),
        &fixture.env,
        |gap| {
            attempts += 1;
            if attempts < 3 {
                let mut value: serde_json::Value =
                    serde_json::from_slice(&fs::read(&gap.path).unwrap()).unwrap();
                value["other_writer"] = attempts.into();
                fs::write(&gap.path, serde_json::to_vec(&value).unwrap()).unwrap();
            }
            super::super::grant_folder_trust(gap)
        },
    );
    assert!(
        matches!(&result, Ok(Some(gap)) if gap.key == fixture.root),
        "must grant after changed-file retries: {result:?}"
    );
    assert_eq!(attempts, 3);
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(&fixture.config).unwrap()).unwrap();
    assert_eq!(value["other_writer"], 2);
    assert_eq!(
        value["projects"][fixture.root.to_str().unwrap()]["hasTrustDialogAccepted"],
        true
    );
}

#[test]
fn concurrent_grant_applies_without_reporting_a_write() {
    let fixture = GrantFixture::new();
    let mut attempts = 0;
    let result = settle_trust(
        &fixture.root,
        &AgentKind::new_unchecked("claude"),
        &fixture.env,
        |gap| {
            attempts += 1;
            fs::write(&gap.path, &gap.grant.as_ref().unwrap().candidate).unwrap();
            super::super::grant_folder_trust(gap)
        },
    );
    assert!(
        matches!(&result, Ok(None)),
        "another writer's grant must apply with no grant reported: {result:?}"
    );
    assert_eq!(attempts, 1);
}

#[test]
fn continuously_changed_file_exhausts_three_attempts_and_falls_back() {
    let fixture = GrantFixture::new();
    let mut attempts = 0;
    let result = settle_trust(
        &fixture.root,
        &AgentKind::new_unchecked("claude"),
        &fixture.env,
        |gap| {
            attempts += 1;
            fs::write(
                &gap.path,
                serde_json::json!({"other_writer": attempts}).to_string(),
            )
            .unwrap();
            super::super::grant_folder_trust(gap)
        },
    );
    assert!(
        matches!(
            &result,
            Err(notice) if notice.contains(fixture.config.to_str().unwrap())
                && notice.contains("changed") && notice.contains("3 attempts")
        ),
        "continued changes must name the file and bound: {result:?}"
    );
    assert_eq!(attempts, 3);
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(&fixture.config).unwrap()).unwrap();
    assert!(value.get("projects").is_none());
}

#[test]
fn failed_grant_write_falls_back_with_the_file_and_error() {
    let fixture = GrantFixture::new();
    let original = fs::read(&fixture.config).unwrap();
    let result = settle_trust(
        &fixture.root,
        &AgentKind::new_unchecked("claude"),
        &fixture.env,
        |gap| {
            Err(crate::disk::atomic::AtomicErr::Io {
                path: gap.path.clone(),
                source: io::Error::new(io::ErrorKind::PermissionDenied, "blocked write"),
            }
            .into())
        },
    );
    assert!(
        matches!(
            &result,
            Err(notice) if notice.contains(fixture.config.to_str().unwrap())
                && notice.contains("blocked write")
        ),
        "write failure must fall back with its cause: {result:?}"
    );
    assert_eq!(fs::read(&fixture.config).unwrap(), original);
}

#[test]
fn saved_untrusted_falls_back_without_calling_the_writer() {
    let fixture = GrantFixture::new();
    fs::write(
        &fixture.config,
        format!(
            "[projects.{}]\ntrust_level = 'untrusted'\n",
            toml::Value::String(fixture.root.display().to_string())
        ),
    )
    .unwrap();
    let original = fs::read(&fixture.config).unwrap();
    let result = settle_trust(
        &fixture.root,
        &AgentKind::new_unchecked("codex"),
        &fixture.env,
        |_| panic!("must not rewrite saved distrust"),
    );
    assert!(
        matches!(
            &result,
            Err(notice) if notice.contains("saved the empty folder as untrusted")
                && notice.contains("rimz doctor")
        ),
        "saved distrust must explain the fallback: {result:?}"
    );
    assert_eq!(fs::read(&fixture.config).unwrap(), original);
}

#[test]
fn non_grantable_falls_back_without_calling_the_writer() {
    let fixture = GrantFixture::new();
    fs::write(&fixture.config, "{ malformed").unwrap();
    let original = fs::read(&fixture.config).unwrap();
    let result = settle_trust(
        &fixture.root,
        &AgentKind::new_unchecked("claude"),
        &fixture.env,
        |_| panic!("must not rewrite malformed trust"),
    );
    assert!(
        matches!(
            &result,
            Err(notice) if notice.contains("cannot write its folder trust")
                && notice.contains("rimz doctor")
        ),
        "non-grantable trust must explain the fallback: {result:?}"
    );
    assert_eq!(fs::read(&fixture.config).unwrap(), original);
}

#[test]
fn verdict_reports_restricted_and_non_grantable_fallbacks() {
    let fixture = GrantFixture::new();
    fs::write(
        &fixture.config,
        format!(
            "[projects.{}]\ntrust_level = 'untrusted'\n",
            toml::Value::String(fixture.root.display().to_string())
        ),
    )
    .unwrap();
    let restricted = verdict_at(
        &fixture.root,
        &AgentKind::new_unchecked("codex"),
        &fixture.env,
    );
    assert!(
        matches!(&restricted, Verdict::Restricted { key } if key == &fixture.root),
        "expected restricted fallback, got: {restricted:?}"
    );

    fs::write(&fixture.config, "{ malformed").unwrap();
    let non_grantable = verdict_at(
        &fixture.root,
        &AgentKind::new_unchecked("claude"),
        &fixture.env,
    );
    assert!(
        matches!(&non_grantable, Verdict::Fallback(gap) if gap.grant.is_err() && gap.key == fixture.root),
        "expected non-grantable fallback, got: {non_grantable:?}"
    );
}

#[test]
fn parent_checks_allow_only_empty_codex_stubs() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for room_level in [false, true] {
        for name in [".agents", ".aws", ".codex", ".git"] {
            let temp = tempfile::tempdir().unwrap();
            let paths = paths(temp.path());
            let parent = if room_level {
                paths.empty_room_dir()
            } else {
                paths.empty_dir_root()
            };
            let stub = parent.join(name);
            fs::create_dir_all(&stub).unwrap();
            let empty = check(&paths).map_err(|error| error.to_string());
            fs::write(stub.join("file"), "not empty").unwrap();
            let dirty = matches!(check(&paths), Err(EmptyDirErr::Dirty(path)) if path == stub);
            results.push((room_level, name, empty, dirty));
            expected.push((room_level, name, Ok(()), true));
        }
    }
    assert_eq!(results, expected);
}

#[test]
fn parent_checks_reject_instructions_files_and_hidden_directories() {
    for room_level in [false, true] {
        for name in ["CLAUDE.md", "AGENTS.md", "plain", ".git", ".claude"] {
            let temp = tempfile::tempdir().unwrap();
            let paths = paths(temp.path());
            let parent = if room_level {
                paths.empty_room_dir()
            } else {
                paths.empty_dir_root()
            };
            let expected_parent = if room_level {
                temp.path().join("empty").join(paths.dir_name.as_str())
            } else {
                temp.path().join("empty")
            };
            fs::create_dir_all(&expected_parent).unwrap();
            let offending = expected_parent.join(name);
            if name == ".claude" {
                fs::create_dir(&offending).unwrap();
            } else {
                fs::write(&offending, "instructions").unwrap();
            }
            assert!(
                matches!(check(&paths), Err(EmptyDirErr::Dirty(path)) if path == offending),
                "{parent:?}: {offending:?}"
            );
            if name == ".git" {
                fs::remove_file(&offending).unwrap();
                let target = temp.path().join("target");
                fs::create_dir(&target).unwrap();
                std::os::unix::fs::symlink(target, &offending).unwrap();
                assert!(
                    matches!(check(&paths), Err(EmptyDirErr::Dirty(path)) if path == offending),
                    "symlink {offending:?}"
                );
            }
        }
    }
}

#[test]
fn preparation_owns_a_private_cwd_and_reuses_only_unrecorded_directories() {
    let temp = tempfile::tempdir().unwrap();
    let paths = paths(temp.path());
    let result = prepare(&paths, &[], Some("searcher"));
    assert!(result.is_ok(), "fresh empty-dir preparation: {result:?}");
    let prepared = result.unwrap();
    assert_eq!(prepared.name, "searcher");
    assert_eq!(
        prepared.cwd,
        temp.path()
            .join("empty")
            .join(paths.dir_name.as_str())
            .join("searcher")
    );
    assert_eq!(
        fs::metadata(&prepared.cwd).unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::create_dir(prepared.cwd.join(".claude")).unwrap();
    fs::write(prepared.cwd.join(".claude/settings.local.json"), "{}").unwrap();
    check(&paths).unwrap();
    prepare_reentry(&paths, &prepared.cwd).unwrap();
    assert!(prepared.cwd.join(".claude/settings.local.json").exists());
    let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let mut retained = crate::testkit::agent_state("claude", "ended", now);
    retained.name = Some("different-handle".into());
    retained.worktree_path = Some(prepared.cwd.display().to_string());
    retained.ended_at = Some(now);
    assert!(matches!(
        prepare(&paths, &[&retained], Some("searcher")),
        Err(EmptyDirErr::NameInUse(_))
    ));
    let result = prepare(&paths, &[], Some("searcher"));
    assert!(
        matches!(&result, Err(EmptyDirErr::Leftover(path)) if path == &prepared.cwd),
        "an explicit name must not clear an existing cwd: {result:?}"
    );
    assert!(prepared.cwd.join(".claude/settings.local.json").exists());
    fs::remove_dir_all(prepared.cwd.join(".claude")).unwrap();
    let retry = prepare(&paths, &[], Some("searcher"));
    assert!(
        matches!(&retry, Ok(retried) if retried.cwd == prepared.cwd),
        "an explicit name retries over its own empty leftover: {retry:?}"
    );
    for name in [".agents", ".aws", ".codex", ".git"] {
        fs::create_dir(prepared.cwd.join(name)).unwrap();
    }
    let retry = prepare(&paths, &[], Some("searcher"));
    assert!(
        matches!(&retry, Ok(retried) if retried.cwd == prepared.cwd),
        "an explicit name retries over empty Codex stubs: {retry:?}"
    );
    fs::write(prepared.cwd.join(".git/HEAD"), "not empty").unwrap();
    let retry = prepare(&paths, &[], Some("searcher"));
    assert!(
        matches!(&retry, Err(EmptyDirErr::Leftover(path)) if path == &prepared.cwd),
        "an explicit name must not reuse a non-empty stub: {retry:?}"
    );
    fs::remove_dir_all(&prepared.cwd).unwrap();
    prepare_reentry(&paths, &prepared.cwd).unwrap();
    assert_eq!(
        fs::metadata(&prepared.cwd).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(prepare(&paths, &[], Some("../escape")).is_err());
    retained.name = Some("occupied".into());
    assert!(matches!(
        prepare(&paths, &[&retained], Some("occupied")),
        Err(EmptyDirErr::NameInUse(_))
    ));
    let minted = prepare(&paths, &[&retained], None).unwrap();
    assert!(super::super::petname::valid_agent_name(&minted.name));
    assert_ne!(minted.name, "occupied");
}

#[test]
fn reentry_accepts_resolved_cwd_under_a_symlinked_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    let paths = paths(&link);
    let prepared = prepare(&paths, &[], Some("searcher")).unwrap();
    let resolved = prepared.cwd.canonicalize().unwrap();
    fs::remove_dir(&resolved).unwrap();
    let result = prepare_reentry(&paths, &resolved);
    assert!(result.is_ok(), "recreate a resolved cwd: {result:?}");
    assert!(resolved.is_dir());
}

#[test]
fn taken_check_recognizes_resolved_cwd_even_when_missing() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    let paths = paths(&link);
    let prepared = prepare(&paths, &[], Some("searcher")).unwrap();
    let resolved = prepared.cwd.canonicalize().unwrap();
    fs::remove_dir(&resolved).unwrap();
    let mut retained = crate::testkit::agent_state("claude", "ended", jiff::Timestamp::UNIX_EPOCH);
    retained.name = Some("renamed".into());
    retained.worktree_path = Some(resolved.display().to_string());
    assert!(matches!(
        prepare(&paths, &[&retained], Some("searcher")),
        Err(EmptyDirErr::NameInUse(_))
    ));
}
