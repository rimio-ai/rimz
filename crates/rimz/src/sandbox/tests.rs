use super::*;

#[test]
fn launch_preflight_host_skips_unsupported_skills() {
    assert_eq!(
        preflight_launch(Isolation::Host, &AgentKind::new_unchecked("amp"), true)
            .map_err(|err| err.to_string()),
        Ok(None)
    );
}

#[test]
fn launch_preflight_rejects_unsupported_skills_before_probing() {
    assert!(matches!(
        preflight_launch(Isolation::Scoped, &AgentKind::new_unchecked("amp"), true),
        Err(SandboxErr::ManualSkillsUnsupported { kind }) if kind == "amp"
    ));
}

#[test]
fn launch_preflight_without_skills_preserves_the_probe_result() {
    for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
        let expected = if isolation.is_scoped() {
            preflight().map(Some)
        } else {
            Ok(None)
        };
        assert_eq!(
            preflight_launch(isolation, &AgentKind::new_unchecked("amp"), false)
                .map_err(|err| err.to_string()),
            expected.map_err(|err| err.to_string())
        );
    }
}

#[test]
fn backstop_refusal_names_the_current_command_and_fix() {
    let command = crate::utils::env::process::args()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    let expected_cmd = if command.is_empty() { "rimz" } else { &command };
    assert_eq!(
        backstop_refusal(),
        format!(
            "`{expected_cmd}` reached launch preflight inside a scoped view; this is a RimZ bug \
             (the command was not forwarded to the host); run it from a room terminal"
        )
    );
}

#[test]
fn skipped_skill_explains_the_omission() {
    for (reason, explanation) in [
        (
            SkipReason::Metadata("YAML anchors, aliases, and tags are not supported"),
            "yet rewrite its metadata (/skills/demo/SKILL.md: YAML anchors, aliases, and tags are not supported)",
        ),
        (
            SkipReason::Unreadable(std::io::Error::other("permission denied")),
            "read it (/skills/demo/SKILL.md: permission denied)",
        ),
    ] {
        let skipped = SkippedSkill {
            name: "demo".to_owned(),
            path: "/skills/demo/SKILL.md".into(),
            reason,
        };
        assert_eq!(
            skipped.to_string(),
            format!(
                "starting without skill \"demo\": RimZ cannot {explanation}; the installed skill is untouched and unaffected skills stay available"
            )
        );
    }
}

fn state() -> StatePaths {
    StatePaths::under(
        crate::ids::WorkspaceId::from_project_root(Path::new("/project")),
        Path::new("/state"),
    )
    .unwrap()
}

fn unit_plan(unit: &Path, cwd: &Path) -> Result<SandboxPlan, SandboxErr> {
    plan(&SandboxInputs {
        env: &BTreeMap::new(),
        cwd,
        project_root: Path::new("/project"),
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: unit,
        skills_dir: &state().skills_dir,
        ssh_config_file: Path::new("/state/missing-ssh-config"),
        ssh_config_copies_dir: Path::new("/state/ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "claude",
            home: None,
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
}

#[test]
fn provider_home_file_binds_follow_tmp_reach_rebinds() {
    let root = tempfile::tempdir().unwrap();
    let default_dir = root.path().join(".gemini/antigravity-cli");
    let account_dir = root.path().join("accounts/work");
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::create_dir_all(&account_dir).unwrap();
    let token_src = account_dir.join("antigravity-oauth-token");
    let token_dst = default_dir.join("antigravity-oauth-token");
    let env = BTreeMap::from([("HOME".into(), root.path().display().to_string())]);

    let shared = plan(&SandboxInputs {
        env: &env,
        cwd: root.path(),
        project_root: root.path(),
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: Path::new("/state/tmp/unit"),
        skills_dir: Path::new("/state/skills"),
        ssh_config_file: Path::new("/state/missing-ssh-config"),
        ssh_config_copies_dir: Path::new("/state/ssh-config-copies"),
        provider_home: Some(ProviderHome {
            source: default_dir.clone(),
            target: default_dir.clone(),
            file_binds: vec![(token_src.clone(), token_dst.clone())],
        }),
        provider_home_env_keys: &["RIMZ_ANTIGRAVITY_HOME", "RIMZ_ANTIGRAVITY_LOGIN_HOME"],
        default_home: Some(default_dir.clone()),
        skills: SkillInputs {
            kind: "antigravity",
            home: None,
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let mounts = &shared.plan.mounts;
    let reach = mounts
        .iter()
        .position(|mount| {
            matches!(mount, Mount::Bind { source, target } if source == root.path() && target == root.path())
        })
        .unwrap();
    let file_bind = mounts
        .iter()
        .position(|mount| {
            matches!(mount, Mount::Bind { source, target } if source == &token_src && target == &token_dst)
        })
        .unwrap();
    assert!(reach < file_bind, "{mounts:?}");
}

#[test]
fn protected_skill_overlay_parent_remounts_ro_after_tmpfs() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let checkout = base.join("checkout");
    let parent = checkout.join(".agents");
    let skill_root = parent.join("skills");
    let library = base.join("agents/skills/lib");
    std::fs::create_dir_all(&skill_root).unwrap();
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(
        library.join("SKILL.md"),
        "---\ndescription: Lib.\n---\nLib.\n",
    )
    .unwrap();
    let env = BTreeMap::from([
        ("HOME".into(), base.join("home").display().to_string()),
        (
            "RIMZ_AGENTS_HOME".into(),
            base.join("agents").display().to_string(),
        ),
    ]);

    let planned = plan(&SandboxInputs {
        env: &env,
        cwd: &checkout,
        project_root: &checkout,
        worktree: None,
        checkout: Some(&checkout),
        add_dirs: &[],
        tmp_dir: &base.join("unit"),
        skills_dir: &base.join("state/skills"),
        ssh_config_file: Path::new("/state/missing-ssh-config"),
        ssh_config_copies_dir: Path::new("/state/ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: Some(skill_root.clone()),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();

    let mounts = &planned.plan.mounts;
    let parent_bind = mounts
        .iter()
        .position(|mount| {
            mount
                == &Mount::Bind {
                    source: parent.clone(),
                    target: parent.clone(),
                }
        })
        .expect("writable parent bind");
    let tmpfs = mounts
        .iter()
        .position(|mount| {
            mount
                == &Mount::Tmpfs {
                    target: skill_root.clone(),
                }
        })
        .expect("skill root tmpfs");
    let remount_parent = mounts
        .iter()
        .position(|mount| {
            mount
                == &Mount::RemountRo {
                    target: parent.clone(),
                }
        })
        .expect("parent remount-ro");
    let remount_root = mounts
        .iter()
        .position(|mount| {
            mount
                == &Mount::RemountRo {
                    target: skill_root.clone(),
                }
        })
        .expect("skill root remount-ro");
    assert!(parent_bind < tmpfs, "{mounts:?}");
    assert!(tmpfs < remount_parent, "{mounts:?}");
    assert!(tmpfs < remount_root, "{mounts:?}");
    assert!(
        !mounts
            .iter()
            .any(|mount| matches!(mount, Mount::RoBindTry { target, .. } if target == &parent)),
        "{mounts:?}"
    );
    assert!(!planned.guarded_entries().contains(&parent));
}

#[test]
fn the_temp_unit_binds_at_tmp_and_var_tmp() {
    let unit = state().temp_unit_dir(Some("otter"));
    let plan = unit_plan(&unit, Path::new("/project")).unwrap();
    let tmp = plan
        .plan
        .mounts
        .iter()
        .position(|mount| {
            mount
                == &Mount::Bind {
                    source: unit.clone(),
                    target: "/tmp".into(),
                }
        })
        .expect("unit at /tmp");
    assert_eq!(
        plan.plan.mounts.get(tmp + 1),
        Some(&Mount::Bind {
            source: unit.clone(),
            target: "/var/tmp".into(),
        })
    );
    assert_eq!(
        plan.pins.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "HOME",
            "RIMZ_AGENTS_HOME",
            "RIMZ_HOME",
            "RIMZ_HOST_MNT_NS",
            "RIMZ_HOST_RELAY",
            "RIMZ_SANDBOX_HOST_PATHS",
            "RIMZ_TEMP_ROOT_KEYS",
            "RIMZ_USER_TMPDIR",
            "SCCACHE_CLIENT_SIDE",
            "TMPDIR",
            "TMUX",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "XDG_STATE_HOME",
            "ZELLIJ_SOCKET_DIR",
        ]
    );
    assert_eq!(plan.pins["TMPDIR"], EnvPin::Set("/tmp".to_owned()));
    assert_eq!(plan.pins["RIMZ_HOST_MNT_NS"], EnvPin::Unset);
    assert_eq!(plan.pins["RIMZ_HOST_RELAY"], EnvPin::Unset);
    assert_eq!(plan.pins["RIMZ_USER_TMPDIR"], EnvPin::Unset);
    assert_eq!(plan.pins["RIMZ_TEMP_ROOT_KEYS"], EnvPin::Unset);
}

#[test]
fn a_required_path_at_either_mount_point_collides() {
    let unit = state().temp_unit_dir(Some("otter"));
    for mount in ["/tmp", "/var/tmp", "/var/tmp/"] {
        let error = unit_plan(&unit, Path::new(mount)).err().expect(mount);
        let expected = Path::new(mount).components().collect::<PathBuf>();
        assert!(
            matches!(&error, SandboxErr::TmpCollision { path } if *path == expected),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .contains(&format!("required path {}", expected.display()))
        );
    }
}

#[test]
fn tmp_view_maps_the_owner_unit_only() {
    let paths = state();
    let unit = paths.temp_unit_dir(Some("otter"));
    let other = paths.temp_unit_dir(Some("fox")).join("f");
    let sandbox = TmpView::current(Isolation::Scoped, Some("otter"), &paths);
    for (host, agent) in [
        (unit.join("f"), "/tmp/f"),
        (unit.clone(), "/tmp"),
        (other.clone(), other.to_str().unwrap()),
        (PathBuf::from("/elsewhere/file"), "/elsewhere/file"),
    ] {
        assert_eq!(sandbox.agent_path(&host), Path::new(agent));
        assert_eq!(sandbox.host_path(Path::new(agent)), host);
    }
    assert_eq!(sandbox.host_path(Path::new("/var/tmp/x")), unit.join("x"));
    assert_eq!(sandbox.host_path(Path::new("/var/tmp")), unit);
    assert_eq!(
        sandbox.host_path(Path::new("/tmp/../home/x")),
        Path::new("/home/x")
    );
    assert_eq!(
        TmpView::current(Isolation::Scoped, None, &paths)
            .agent_path(&paths.temp_unit_dir(None).join("f")),
        Path::new("/tmp/f")
    );
    let host = TmpView::current(Isolation::Host, Some("otter"), &paths);
    assert_eq!(host.agent_path(&unit.join("f")), unit.join("f"));
    for path in ["/tmp/f", "/var/tmp/f"] {
        assert_eq!(host.host_path(Path::new(path)), Path::new(path));
    }
}

#[test]
fn sandbox_preflight_errors_end_with_fix() {
    insta::assert_debug_snapshot!([
        SandboxErr::UnsupportedOs.to_string(),
        SandboxErr::MissingBwrap.to_string(),
        SandboxErr::ProbeFailed { status: "exit status: 1".into(), stderr: "namespace denied".into() }.to_string(),
    ], @r###"
    [
        "scoped isolation requires Linux; set agents.isolation = \"host\"",
        "scoped isolation needs bwrap on PATH; install bubblewrap or set agents.isolation = \"host\"",
        "bubblewrap probe failed (exit status: 1): namespace denied; check kernel.unprivileged_userns_clone, user.max_user_namespaces and AppArmor/LSM policy, or set agents.isolation = \"host\"",
    ]
    "###);
}

#[test]
fn required_mount_reasons_leave_out_host_isolation() {
    insta::assert_debug_snapshot!([
        SandboxErr::UnsupportedOs.required_mount_reason(),
        SandboxErr::MissingBwrap.required_mount_reason(),
        SandboxErr::ProbeFailed { status: "exit status: 1".into(), stderr: "namespace denied".into() }.required_mount_reason(),
    ], @r###"
    [
        "this host is not Linux",
        "bwrap is not on PATH; install bubblewrap",
        "bubblewrap probe failed (exit status: 1): namespace denied; check kernel.unprivileged_userns_clone, user.max_user_namespaces and AppArmor/LSM policy",
    ]
    "###);
}

#[test]
fn start_blockers_keep_host_isolation_a_user_run_security_fix() {
    for error in [
        SandboxErr::UnsupportedOs,
        SandboxErr::MissingBwrap,
        SandboxErr::ProbeFailed {
            status: "exit status: 1".into(),
            stderr: "namespace denied".into(),
        },
    ] {
        let blocker = crate::blocker::Blocker::from(error);
        assert!(
            blocker.fixes.iter().any(|fix| {
                fix.command.as_deref() == Some("rimz config set agents.isolation host")
                    && fix.surface == crate::blocker::Surface::Security
            }),
            "{blocker:?}"
        );
    }
}

#[test]
fn bwrap_argv_renders_mount_view_in_order() {
    let plan = MountPlan {
        mounts: vec![
            Mount::Bind {
                source: "/home/user/.claude".into(),
                target: "/home/user/.claude".into(),
            },
            Mount::Bind {
                source: "/state/tmp/otter".into(),
                target: "/tmp".into(),
            },
            Mount::Bind {
                source: "/tmp/runtime".into(),
                target: "/tmp/runtime".into(),
            },
            Mount::RoBindTry {
                source: "/project/.mcp.json".into(),
                target: "/project/.mcp.json".into(),
            },
            Mount::Tmpfs {
                target: "/home/user/.agents/skills".into(),
            },
            Mount::RoBind {
                source: "/skills/one".into(),
                target: "/home/user/.agents/skills/one".into(),
            },
            Mount::Symlink {
                target: "../../.agents/skills/one".into(),
                path: "/home/user/.claude/skills/one".into(),
            },
        ],
    };
    insta::assert_debug_snapshot!(bwrap_argv(Path::new("/usr/bin/bwrap"), &plan, Path::new("/project"), &["agent".into(), "two words".into()]), @r###"
    [
        "/usr/bin/bwrap",
        "--bind",
        "/",
        "/",
        "--dev-bind",
        "/dev",
        "/dev",
        "--die-with-parent",
        "--bind",
        "/home/user/.claude",
        "/home/user/.claude",
        "--bind",
        "/state/tmp/otter",
        "/tmp",
        "--bind",
        "/tmp/runtime",
        "/tmp/runtime",
        "--ro-bind-try",
        "/project/.mcp.json",
        "/project/.mcp.json",
        "--tmpfs",
        "/home/user/.agents/skills",
        "--ro-bind",
        "/skills/one",
        "/home/user/.agents/skills/one",
        "--symlink",
        "../../.agents/skills/one",
        "/home/user/.claude/skills/one",
        "--chdir",
        "/project",
        "--",
        "agent",
        "two words",
    ]
    "###);
}
