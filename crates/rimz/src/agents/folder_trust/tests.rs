use super::*;
use std::collections::BTreeMap;

fn gap(kind: &str, config: &Path, cwd: &Path, root: Option<&Path>) -> FolderTrustGap {
    if kind == "codex" {
        let root = root.unwrap_or(cwd);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }
    let env = BTreeMap::from([
        ("RIMZ_CODEX_CONFIG".into(), config.display().to_string()),
        (
            "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
            config.display().to_string(),
        ),
    ]);
    let trust = crate::agents::definition_by_kind(kind)
        .unwrap()
        .folder_trust(cwd, root, &env);
    match trust {
        Some(FolderTrust::Undecided(gap)) => gap,
        other => panic!("expected a modeled gap, got {other:?}"),
    }
}

#[test]
fn empty_dir_fix_names_only_the_machine_wide_grant() {
    let gap = FolderTrustGap {
        path: "/config".into(),
        key: "/empty".into(),
        grant: Ok(FolderTrustPreview::new(None, String::new())),
    };
    assert_eq!(
        gap.empty_dir_fix("claude"),
        "run `rimz trust grant --empty-dir`"
    );
}

#[test]
fn empty_dir_fix_keeps_non_grantable_reason_and_prompt() {
    let gap = FolderTrustGap {
        path: "/config".into(),
        key: "/empty".into(),
        grant: Err("cannot read /config".into()),
    };
    assert_eq!(
        gap.empty_dir_fix("claude"),
        "cannot read /config; or answer claude's folder-trust prompt once in `/empty`"
    );
}

#[test]
fn an_unreadable_trust_file_is_reported_without_naming_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let cwd = home.join("project");
    std::fs::create_dir(&cwd).unwrap();
    let file = |name: &str| home.join(name).display().to_string();
    let env = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("RIMZ_CODEX_CONFIG".into(), file("codex.toml")),
        ("RIMZ_CLAUDE_GLOBAL_CONFIG".into(), file("claude.json")),
    ]);
    for (kind, path) in [
        ("antigravity", ".gemini/antigravity-cli/settings.json"),
        ("claude", "claude.json"),
        ("codex", "codex.toml"),
        ("grok", ".grok/trusted_folders.toml"),
        ("qoder", ".qoder/settings.json"),
    ] {
        std::fs::create_dir_all(home.join(path)).unwrap();
        let trust = crate::agents::definition_by_kind(kind)
            .unwrap()
            .folder_trust(&cwd, None, &env);
        let Some(FolderTrust::Undecided(gap)) = trust else {
            panic!("{kind}: expected a gap, got {trust:?}");
        };
        let reason = gap.grant.unwrap_err();
        assert!(
            reason.contains(&file(path)) && !reason.contains("hooks"),
            "{kind}: {reason}"
        );
    }
}

#[test]
fn empty_dir_launch_refusal_names_the_machine_wide_grant() {
    if std::env::var_os("RIMZ_TEST_LAUNCH_DIR_LINKED_HOME").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        std::fs::create_dir_all(real.join("empty/child")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agents::folder_trust::tests::empty_dir_launch_refusal_names_the_machine_wide_grant",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &link)
            .env("RIMZ_TEST_LAUNCH_DIR_LINKED_HOME", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let login_env = BTreeMap::from([(
        "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
        dir.path().join(".claude.json").display().to_string(),
    )]);
    let cwd = crate::disk::paths::empty_dir_root().join("child");
    let resolved = cwd.canonicalize().unwrap();
    for cwd in [&cwd, &resolved] {
        let error = crate::agents::preflight_launch_dir(
            crate::agents::definition_by_kind("claude").unwrap(),
            cwd,
            None,
            &login_env,
            crate::agents::LaunchDirMode::Supervised,
        )
        .unwrap_err();
        let crate::agents::LaunchDirRefusal::Undecided { fix, .. } = error else {
            panic!("expected an undecided folder, got {error:?}");
        };
        assert_eq!(fix, "run `rimz trust grant --empty-dir`");
    }
}

#[test]
fn codex_preview_preserves_config_and_uses_main_root() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let original = "# keep me\nmodel = \"test\"\n\n[projects.\"/other\"]\ntrust_level = \"untrusted\" # choice\n\n[hooks]\n# hook comment\n";
    std::fs::write(&config, original).unwrap();
    let gap = gap(
        "codex",
        &config,
        &dir.path().join("linked"),
        Some(dir.path()),
    );
    let preview = gap.grant.as_ref().unwrap();
    assert_eq!(preview.original.as_deref(), Some(original));
    assert!(preview.candidate.starts_with(original));
    assert_eq!(gap.key, dir.path().canonicalize().unwrap());
    let parsed: toml::Value = toml::from_str(&preview.candidate).unwrap();
    assert_eq!(
        parsed["projects"][gap.key.to_str().unwrap()]["trust_level"].as_str(),
        Some("trusted")
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    assert!(
        gap.fix("codex")
            .contains("rimz trust grant --harness codex")
    );
}

#[test]
fn codex_missing_file_preview_is_only_the_project_table() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let gap = gap("codex", &config, dir.path(), None);
    let preview = gap.grant.unwrap();
    assert_eq!(preview.original, None);
    assert_eq!(
        preview.candidate,
        format!(
            "[projects.{}]\ntrust_level = \"trusted\"\n",
            toml::Value::String(gap.key.display().to_string())
        )
    );
    assert!(!config.exists());
}

#[test]
fn claude_previews_change_only_the_trust_leaf() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".claude.json");
    let key = dir.path().canonicalize().unwrap().display().to_string();
    let quoted = serde_json::to_string(&key).unwrap();
    for projects in [
        String::new(),
        ",\"projects\": {}".into(),
        format!(",\"projects\": {{{quoted}: {{\"other\": 7}}}}"),
        format!(",\"projects\": {{{quoted}: {{\"hasTrustDialogAccepted\": false}}}}"),
    ] {
        let original =
            format!("{{\n  \"z\": [1,  2], \"a\": \"escaped \\\" braces {{}}\"{projects}\n}}\n");
        std::fs::write(&config, &original).unwrap();
        let gap = gap("claude", &config, dir.path(), None);
        let preview = gap.grant.unwrap();
        let mut expected: serde_json::Value = serde_json::from_str(&original).unwrap();
        expected["projects"][&key]["hasTrustDialogAccepted"] = true.into();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&preview.candidate).unwrap(),
            expected
        );
        assert!(
            preview
                .candidate
                .contains("\"z\": [1,  2], \"a\": \"escaped \\\" braces {}\"")
        );
        assert_eq!(preview.original.as_deref(), Some(original.as_str()));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    }
}

#[test]
fn claude_decisions_cover_ancestors_and_main_root_but_not_false() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".claude.json");
    let cwd = dir.path().join("child");
    std::fs::create_dir(&cwd).unwrap();
    let env = BTreeMap::from([(
        "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
        config.display().to_string(),
    )]);
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    for accepted in [false, true] {
        std::fs::write(&config, serde_json::json!({"projects": {dir.path().to_str().unwrap(): {"hasTrustDialogAccepted": accepted}}}).to_string()).unwrap();
        for root in [None, Some(dir.path())] {
            assert_eq!(
                matches!(
                    adapter.folder_trust(&cwd, root, &env),
                    Some(FolderTrust::Decided)
                ),
                accepted
            );
        }
    }
    assert!(matches!(
        adapter.folder_trust(&cwd, Some(&cwd), &env),
        Some(FolderTrust::Undecided(_))
    ));
}

#[test]
fn claude_unwritable_shapes_and_home_have_no_preview() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".claude.json");
    for text in ["[]", "{", "{\"projects\": false}"] {
        std::fs::write(&config, text).unwrap();
        assert!(gap("claude", &config, dir.path(), None).grant.is_err());
    }
    std::fs::write(&config, "{}").unwrap();
    let env = BTreeMap::from([("HOME".into(), dir.path().display().to_string())]);
    let Some(FolderTrust::Undecided(gap)) = crate::agents::definition_by_kind("claude")
        .unwrap()
        .folder_trust(dir.path(), None, &env)
    else {
        panic!("home must remain undecided")
    };
    assert!(gap.grant.unwrap_err().contains("never persists"));
}

#[test]
fn grants_refuse_changed_bytes_and_non_grantable_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    let mut gap = FolderTrustGap {
        path: path.clone(),
        key: dir.path().into(),
        grant: Ok(FolderTrustPreview::new(None, "approved".into())),
    };
    std::fs::write(&path, "concurrent write").unwrap();
    assert!(matches!(
        grant_folder_trust(&gap),
        Err(FolderTrustErr::Changed { .. })
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "concurrent write");
    gap.grant = Err("repair file".into());
    assert!(matches!(
        grant_folder_trust(&gap),
        Err(FolderTrustErr::NotGrantable(_))
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "concurrent write");
}

#[test]
fn grants_publish_approved_bytes_for_missing_and_existing_files() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("nested/config");
    let path = dir.path().join("shared-config");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    for original in [None, Some("first".to_owned())] {
        let candidate = if original.is_none() {
            "first"
        } else {
            "second"
        };
        let gap = FolderTrustGap {
            path: path.clone(),
            key: dir.path().into(),
            grant: Ok(FolderTrustPreview::new(original, candidate.into())),
        };
        grant_folder_trust(&gap).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), candidate);
        assert_eq!(std::fs::read_link(&path).unwrap(), target);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), candidate);
    }
}

#[test]
fn grant_creates_missing_parent_directories_for_plain_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing/nested/config");
    let gap = FolderTrustGap {
        path: path.clone(),
        key: dir.path().into(),
        grant: Ok(FolderTrustPreview::new(None, "approved".into())),
    };
    grant_folder_trust(&gap).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "approved");
}

#[test]
fn grant_keeps_a_settings_symlink_reached_through_a_missing_directory() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared.json");
    let link = dir.path().join("config");
    std::os::unix::fs::symlink(&shared, &link).unwrap();
    let gap = FolderTrustGap {
        path: dir.path().join("missing/../config"),
        key: dir.path().into(),
        grant: Ok(FolderTrustPreview::new(None, "approved".into())),
    };
    grant_folder_trust(&gap).unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), shared);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "approved");
}

#[test]
fn rows_require_detection_and_a_model_and_use_the_room_login() {
    use crate::agents::login::LoginCatalog;
    use crate::ids::{AgentKind, RoomLogins};
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let home = dir.path().join("work");
    let accounts = toml::from_str(&format!(
        "[claude.work]\nhome = {}\n[codex.work]\nhome = {}\n[grok.work]\nhome = {}\n",
        toml::Value::String(home.display().to_string()),
        toml::Value::String(home.display().to_string()),
        toml::Value::String(home.display().to_string())
    ))
    .unwrap();
    let catalog = LoginCatalog::from_config(&accounts).unwrap();
    let selection = RoomLogins::from([
        (AgentKind::new_unchecked("claude"), "work".parse().unwrap()),
        (AgentKind::new_unchecked("codex"), "work".parse().unwrap()),
        (AgentKind::new_unchecked("grok"), "work".parse().unwrap()),
    ]);
    for overrides in [false, true] {
        let mut env = BTreeMap::from([(
            "HOME".into(),
            dir.path().join("ambient").display().to_string(),
        )]);
        if overrides {
            env.insert(
                "RIMZ_CODEX_CONFIG".into(),
                dir.path().join("override.toml").display().to_string(),
            );
            env.insert(
                "RIMZ_CLAUDE_GLOBAL_CONFIG".into(),
                dir.path().join("override.json").display().to_string(),
            );
        }
        let logins = RoomLoginSet::new(Some(selection.clone().into()), Some(catalog.clone()), env);
        let rows = rows_with_locator(&logins, dir.path(), dir.path(), |_| {
            Some("/detected".into())
        });
        assert_eq!(rows.len(), 5);
        for row in rows {
            assert_eq!(
                row.login.as_str(),
                if matches!(row.kind, "qoder" | "antigravity") {
                    "default"
                } else {
                    "work"
                }
            );
            let FolderTrust::Undecided(gap) = row.trust else {
                panic!("missing decision")
            };
            let expected = match (row.kind, overrides) {
                ("codex", _) => home.join("config.toml"),
                ("claude", false) => home.join(".claude.json"),
                ("grok", _) => home.join("trusted_folders.toml"),
                ("claude", true) => dir.path().join("override.json"),
                ("qoder", _) => dir.path().join("ambient/.qoder/settings.json"),
                ("antigravity", _) => dir
                    .path()
                    .join("ambient/.gemini/antigravity-cli/settings.json"),
                _ => panic!("unexpected model"),
            };
            assert_eq!(gap.path, expected);
        }
        assert!(rows_with_locator(&logins, dir.path(), dir.path(), |_| None).is_empty());
        let rows = rows_with_locator(&logins, dir.path(), dir.path(), |spec| {
            (spec.kind == "codex").then(|| "/detected".into())
        });
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "codex");
        let native = crate::agents::AgentState::seed(
            AgentKind::new_unchecked("codex"),
            "native".into(),
            crate::agents::AgentStatus::Idle,
            jiff::Timestamp::UNIX_EPOCH,
        );
        let mixed = logins.with_agents(&[native]);
        let rows = rows_with_locator(&mixed, dir.path(), dir.path(), |spec| {
            (spec.kind == "codex").then(|| "/detected".into())
        });
        assert_eq!(
            rows.iter()
                .map(|row| row.login.as_str())
                .collect::<Vec<_>>(),
            ["default", "work"]
        );
        let expected_default = if overrides {
            dir.path().join("override.toml")
        } else {
            dir.path().join("ambient/.codex/config.toml")
        };
        let FolderTrust::Undecided(default_gap) = &rows[0].trust else {
            panic!("missing decision")
        };
        assert_eq!(default_gap.path, expected_default);
    }
}

#[test]
fn grok_grant_creates_0600_and_preserves_existing_mode_and_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let shared_home = dir.path().join("native-grok");
    let named_home = dir.path().join("named-grok");
    std::fs::create_dir_all(&shared_home).unwrap();
    std::fs::create_dir_all(&named_home).unwrap();
    let target = shared_home.join("trusted_folders.toml");
    let link = named_home.join("trusted_folders.toml");
    symlink(&target, &link).unwrap();

    let env = BTreeMap::from([("GROK_HOME".into(), named_home.display().to_string())]);
    let grok = crate::agents::definition_by_kind("grok").unwrap();
    let Some(FolderTrust::Undecided(gap)) = grok.folder_trust(&project, None, &env) else {
        panic!("missing grok trust file must be undecided");
    };
    assert_eq!(gap.path, link);
    grant_folder_trust(&gap).unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), target);
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o600,
        "new Grok trusted_folders.toml must be created at mode 0600"
    );
    assert_eq!(
        grok.folder_trust(&project, None, &env),
        Some(FolderTrust::Decided)
    );

    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
    let second = dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let Some(FolderTrust::Undecided(second_gap)) = grok.folder_trust(&second, None, &env) else {
        panic!("second folder must be undecided");
    };
    grant_folder_trust(&second_gap).unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), target);
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o640,
        "existing Grok trusted_folders.toml must keep its mode"
    );
    assert_eq!(
        grok.folder_trust(&second, None, &env),
        Some(FolderTrust::Decided)
    );
}

#[test]
fn wider_key_under_empty_dir_launch_fix_never_suggests_empty_dir() {
    if std::env::var_os("RIMZ_TEST_WIDER_LAUNCH_FIX").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("parent");
        let rimz_home = parent.join("home/.rimz");
        std::fs::create_dir_all(rimz_home.join("empty/child")).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agents::folder_trust::tests::wider_key_under_empty_dir_launch_fix_never_suggests_empty_dir",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_home)
            .env("RIMZ_TEST_WIDER_LAUNCH_FIX", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let empty_root = crate::disk::paths::empty_dir_root();
    let cwd = empty_root.join("child");
    let wider = empty_root.parent().unwrap().parent().unwrap().to_path_buf();
    let gap = FolderTrustGap {
        path: "/config".into(),
        key: wider.clone(),
        grant: Ok(FolderTrustPreview::new(None, String::new())),
    };
    let fix = gap.launch_fix("claude", &cwd, true);
    assert!(
        !fix.contains("rimz trust grant --empty-dir")
            && fix.contains("rimz trust grant --harness claude")
            && fix.contains(&wider.display().to_string()),
        "{fix}"
    );
}

#[test]
fn grok_under_git_tracked_home_names_prompt_for_subfolder_and_grant_for_linked_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let home = home.canonicalize().unwrap();
    std::fs::create_dir_all(home.join(".git/worktrees/wt")).unwrap();
    std::fs::write(home.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(home.join(".git/worktrees/wt/HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(home.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
    let sub = home.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let wt = dir.path().join("wt");
    std::fs::create_dir(&wt).unwrap();
    let wt = wt.canonicalize().unwrap();
    std::fs::write(
        wt.join(".git"),
        format!("gitdir: {}\n", home.join(".git/worktrees/wt").display()),
    )
    .unwrap();
    let wt_sub = wt.join("nested");
    std::fs::create_dir(&wt_sub).unwrap();
    let grok_home = home.join(".grok");
    let env = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("GROK_HOME".into(), grok_home.display().to_string()),
    ]);
    let grok = crate::agents::definition_by_kind("grok").unwrap();

    let Some(FolderTrust::Undecided(gap)) = grok.folder_trust(&sub, Some(&home), &env) else {
        panic!("grok subfolder under git-tracked home must be undecided");
    };
    assert_eq!(gap.key, home);
    assert_eq!(
        gap.fix("grok"),
        format!(
            "answer grok's folder-trust prompt once in a subfolder of `{}`, or disable grok's folder trust for this account (a grant run in `{}` itself does nothing because grok always trusts it)",
            home.display(),
            home.display()
        )
    );
    assert_eq!(
        gap.launch_fix("grok", &sub, false),
        format!(
            "answer grok's folder-trust prompt once in `{}`, or disable grok's folder trust for this account (a grant run in `{}` itself does nothing because grok always trusts it)",
            sub.display(),
            home.display()
        )
    );

    let Some(FolderTrust::Undecided(wt_gap)) = grok.folder_trust(&wt, Some(&home), &env) else {
        panic!("grok linked worktree of git-tracked home must be undecided");
    };
    assert_eq!(wt_gap.key, home);
    let expected_wt_fix = format!(
        "run `rimz trust grant --harness grok` in `{}`, or answer grok's folder-trust prompt once there",
        wt.display()
    );
    assert_eq!(wt_gap.fix("grok"), expected_wt_fix);
    assert_eq!(wt_gap.launch_fix("grok", &wt_sub, false), expected_wt_fix);
}
