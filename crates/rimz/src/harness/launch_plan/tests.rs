use super::*;
use crate::harness::launch::{ExecAction, ExecIdentity, ProviderAccountState, ReminderSection};
use crate::ids::AgentKind;

mod notes;
#[path = "session_step_tests.rs"]
mod session_step;

#[path = "idle_compact_tests.rs"]
mod idle_compact;

#[path = "auto_continue_tests.rs"]
mod auto_continue;

#[path = "mcp_tests.rs"]
mod mcp;

fn long_cache_env(
    project: &Path,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
    request: &ExecRequest,
    ambient: &BTreeMap<String, String>,
) -> (Option<String>, bool, Option<String>, bool) {
    let id = crate::WorkspaceId::from_project_root(project);
    let runtime = RuntimePaths::under(id.clone(), project).unwrap();
    let state = StatePaths::under(id, project).unwrap();
    let plan = compile(LaunchPlanInputs {
        request,
        cwd: project,
        project_root: project,
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        machine,
        effective,
        accounts: &machine.accounts,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: ambient,
        agent_shell: None,
        hibernate: false,
        recorded_system_prompt_digest: None,
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let process = plan.process();
    (
        process.env.get("PI_CACHE_RETENTION").cloned(),
        process.unset.contains("PI_CACHE_RETENTION"),
        process.env.get("RIMZ_LONG_CACHE_ENV").cloned(),
        process.unset.contains("RIMZ_LONG_CACHE_ENV"),
    )
}

#[test]
fn long_cache_follows_the_declared_seat_horizon() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/pi.md"),
        "---\ndescription: Pi base\n---\nPi house.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/warm.md"),
        "---\ndescription: Warm pi\nharness: pi\nkeep-warm: 2h\n---\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/cold.md"),
        "---\ndescription: Cold pi\nextends: warm\nkeep-warm: off\n---\n",
    )
    .unwrap();
    let mut machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    machine.agents.teams = toml::from_str(
        "[forge]\nkeep-warm = 'off'\nroles = [\
         {role = 'warm', profile = 'cold', keep-warm = '2h'}]\n\
         [held]\nkeep-warm = '2h'\nroles = [\
         {role = 'cold', profile = 'warm', keep-warm = 'off'}]\n\
         [staged]\nkeep-warm = {while = 'team.stage!=Done'}",
    )
    .unwrap();
    let cases = [
        ("profile", "", Some("warm"), None, (false, false), true),
        (
            "global",
            "keep_warm = '2h'",
            None,
            None,
            (false, false),
            true,
        ),
        (
            "profile off",
            "keep_warm = '2h'",
            Some("cold"),
            None,
            (false, false),
            false,
        ),
        (
            "role on",
            "",
            None,
            Some(("forge", "warm")),
            (false, false),
            true,
        ),
        (
            "role off",
            "",
            Some("warm"),
            Some(("held", "cold")),
            (false, false),
            false,
        ),
        (
            "team",
            "",
            Some("cold"),
            Some(("held", "other")),
            (false, false),
            true,
        ),
        (
            "missing team",
            "keep_warm = '2h'",
            Some("warm"),
            Some(("missing", "warm")),
            (false, false),
            false,
        ),
        (
            "while cap",
            "",
            None,
            Some(("staged", "warm")),
            (false, false),
            true,
        ),
        (
            "while uncapped",
            "cache_keepalive_max = 'off'",
            None,
            Some(("staged", "warm")),
            (false, false),
            false,
        ),
        (
            "pings off",
            "cache_keepalive = false",
            Some("warm"),
            None,
            (false, false),
            false,
        ),
        ("child", "", Some("warm"), None, (true, true), false),
        ("peer", "", Some("warm"), None, (false, true), true),
        ("parent only", "", Some("warm"), None, (true, false), true),
        ("off", "", None, None, (false, false), false),
        (
            "floor above 1h",
            "keep_warm_min_ttl = '2h'",
            Some("warm"),
            None,
            (false, false),
            true,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, harness, profile, seat, (parent, depth), _)| {
            machine.harness = toml::from_str(harness).unwrap();
            let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("pi"), Vec::new());
            request.identity.params.profile = profile.map(str::to_owned);
            request.identity.params.team = seat.map(|(team, _)| team.to_owned());
            request.identity.params.role = seat.map(|(_, role)| role.to_owned());
            request.identity.params.parent_agent_id = parent.then(|| "parent".into());
            request.identity.params.launch_depth = depth.then_some(1);
            // Effective tables override a cold machine snapshot; failure falls back to it.
            let mut effective =
                crate::config::effective::load_with_roots(&machine, project.path(), project.path())
                    .unwrap();
            effective
                .profiles
                .0
                .insert("effective".into(), effective.profiles.0["warm"].clone());
            let mut effective_request = request.clone();
            if *profile == Some("warm") && seat.is_none() {
                effective_request.identity.params.profile = Some("effective".into());
            }
            (
                *label,
                long_cache_env(
                    project.path(),
                    &machine,
                    Some(&effective),
                    &effective_request,
                    &BTreeMap::new(),
                ),
                long_cache_env(project.path(), &machine, None, &request, &BTreeMap::new()),
            )
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, _, _, _, enabled)| {
            let env = if *enabled {
                (
                    Some("long".into()),
                    false,
                    Some("PI_CACHE_RETENTION=long".into()),
                    false,
                )
            } else {
                (None, false, None, true)
            };
            (*label, env.clone(), env)
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn long_cache_ownership_is_recomputed_on_every_launch() {
    let project = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig {
        harness: toml::from_str("keep_warm = '2h'").unwrap(),
        ..Default::default()
    };
    let untouched = (None, false, None, true);
    let cleared = (None, true, None, true);
    let stamped = (
        Some("long".into()),
        false,
        Some("PI_CACHE_RETENTION=long".into()),
        false,
    );
    let cases = [
        ("pi", false, None, None, stamped.clone()),
        (
            "pi",
            false,
            Some("long"),
            Some("PI_CACHE_RETENTION=long"),
            stamped,
        ),
        (
            "pi",
            true,
            Some("long"),
            Some("PI_CACHE_RETENTION=long"),
            cleared.clone(),
        ),
        ("pi", false, Some("short"), None, untouched.clone()),
        ("pi", false, Some("long"), None, untouched.clone()),
        (
            "pi",
            false,
            Some("short"),
            Some("PI_CACHE_RETENTION=long"),
            untouched.clone(),
        ),
        ("pi", false, Some(""), None, untouched.clone()),
        (
            "pi",
            false,
            Some("short"),
            Some("broken marker"),
            untouched.clone(),
        ),
        ("claude", false, None, None, untouched.clone()),
        (
            "claude",
            false,
            Some("long"),
            Some("PI_CACHE_RETENTION=long"),
            cleared.clone(),
        ),
        (
            "claude",
            false,
            Some("long=extra"),
            Some("PI_CACHE_RETENTION=long=extra"),
            cleared.clone(),
        ),
        (
            "claude",
            false,
            Some("short"),
            Some("PI_CACHE_RETENTION=long"),
            untouched,
        ),
    ];
    let mut actual: Vec<_> = cases
        .iter()
        .map(|(kind, child, value, marker, _)| {
            let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked(*kind), Vec::new());
            if *child {
                request.identity.params.parent_agent_id = Some("parent".into());
                request.identity.params.launch_depth = Some(1);
            }
            let ambient = [
                ("PI_CACHE_RETENTION", *value),
                ("RIMZ_LONG_CACHE_ENV", *marker),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned())))
            .collect();
            long_cache_env(project.path(), &machine, None, &request, &ambient)
        })
        .collect();
    let mut expected: Vec<_> = cases.iter().map(|(_, _, _, _, env)| env.clone()).collect();
    machine.harness.keep_warm = crate::config::KeepWarm::Off;
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("pi"), Vec::new());
    let ambient = BTreeMap::from([
        ("PI_CACHE_RETENTION".into(), "long".into()),
        (
            "RIMZ_LONG_CACHE_ENV".into(),
            "PI_CACHE_RETENTION=long".into(),
        ),
    ]);
    actual.push(long_cache_env(
        project.path(),
        &machine,
        None,
        &request,
        &ambient,
    ));
    expected.push(cleared);
    assert_eq!(actual, expected);
}

#[test]
fn long_cache_preserves_trusted_project_retention_over_an_inherited_pair() {
    if std::env::var_os("RIMZ_TEST_LONG_CACHE_ENV").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch_plan::tests::long_cache_preserves_trusted_project_retention_over_an_inherited_pair",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_TEST_LONG_CACHE_ENV", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz")).unwrap();
    let ambient = BTreeMap::from([
        ("PI_CACHE_RETENTION".into(), "long".into()),
        (
            "RIMZ_LONG_CACHE_ENV".into(),
            "PI_CACHE_RETENTION=long".into(),
        ),
    ]);
    let cases = [
        ("short", false, true),
        ("long", true, true),
        ("long", false, false),
        ("long", false, true),
    ];
    let actual = cases.map(|(value, child, warm)| {
        std::fs::write(
            project.path().join(".rimz/config.toml"),
            format!("[[agents]]\nname = 'pi'\nenv = {{PI_CACHE_RETENTION = '{value}'}}\n"),
        )
        .unwrap();
        crate::trust::grant_with_roots(project.path(), &crate::disk::paths::rimz_home()).unwrap();
        let machine = crate::config::MachineConfig {
            harness: toml::from_str(if warm {
                "keep_warm = '2h'"
            } else {
                "keep_warm = 'off'"
            })
            .unwrap(),
            ..Default::default()
        };
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("pi"), Vec::new());
        if child {
            request.identity.params.parent_agent_id = Some("parent".into());
            request.identity.params.launch_depth = Some(1);
        }
        long_cache_env(project.path(), &machine, None, &request, &ambient)
    });
    assert_eq!(
        actual,
        cases.map(|(value, _, _)| (Some(value.into()), false, None, true))
    );
}

fn compile_prompt_request(
    project: &Path,
    request: &ExecRequest,
    baseline: Option<&str>,
    agent_shell: Option<&Path>,
) -> LaunchPlan {
    compile_isolated_request(project, request, baseline, agent_shell, Isolation::Host)
}

fn compile_isolated_request(
    project: &Path,
    request: &ExecRequest,
    baseline: Option<&str>,
    agent_shell: Option<&Path>,
    isolation: Isolation,
) -> LaunchPlan {
    let id = crate::WorkspaceId::from_project_root(project);
    let runtime = RuntimePaths::under(id.clone(), project).unwrap();
    let state = StatePaths::under(id, project).unwrap();
    let machine = crate::config::MachineConfig::default();
    compile(LaunchPlanInputs {
        request,
        cwd: project,
        project_root: project,
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: None,
        machine: &machine,
        accounts: &machine.accounts,
        isolation,
        bwrap: isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap")),
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &BTreeMap::new(),
        agent_shell,
        hibernate: false,
        recorded_system_prompt_digest: baseline,
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap()
}

#[test]
fn named_launches_share_rewritten_skill_copies() {
    let project = tempfile::tempdir().unwrap();
    let home = project.path().join("home");
    let skill = home.join("skills/commit");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: commit\ndescription: test\n---\nSkill.",
    )
    .unwrap();
    let skill = skill.canonicalize().unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("CLAUDE_CONFIG_DIR".into(), home.display().to_string()),
        (
            "RIMZ_AGENTS_HOME".into(),
            project.path().join("agents").display().to_string(),
        ),
    ]);
    let copies = ["otter", "fox"].map(|handle| {
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
        request.identity.name = Some(handle.into());
        request.skills = Some(Vec::new());
        let plan = compile(LaunchPlanInputs {
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Scoped,
            bwrap: Some(Path::new("/usr/bin/bwrap")),
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        plan.sandbox
            .unwrap()
            .plan
            .mounts
            .into_iter()
            .find_map(|mount| match mount {
                sandbox::Mount::RoBind { source, target } if target == skill => Some(source),
                _ => None,
            })
            .expect("unlisted skill binds a rewritten copy")
    });
    assert_eq!(copies[0], copies[1]);
    assert_eq!(copies[0].parent(), Some(state.skills_dir.as_path()));
}

fn project_skill_plan(
    project: &Path,
    kind: &str,
    listed: &[&str],
    isolation: Isolation,
) -> Result<LaunchPlan, LaunchPlanErr> {
    let home = project.join("home");
    let id = crate::WorkspaceId::from_project_root(project);
    let runtime = RuntimePaths::under(id.clone(), project).unwrap();
    let state = StatePaths::under(id, project).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("CLAUDE_CONFIG_DIR".into(), home.display().to_string()),
        ("CODEX_HOME".into(), home.display().to_string()),
        (
            "RIMZ_AGENTS_HOME".into(),
            project.join("agents").display().to_string(),
        ),
    ]);
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
    request.skills = Some(listed.iter().map(|name| name.parse().unwrap()).collect());
    compile(LaunchPlanInputs {
        request: &request,
        cwd: project,
        project_root: project,
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: None,
        machine: &machine,
        accounts: &machine.accounts,
        isolation,
        bwrap: isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap")),
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &ambient,
        agent_shell: None,
        hibernate: false,
        recorded_system_prompt_digest: None,
        host_mnt_ns: None,
        host_relay: None,
    })
}

fn write_project_skill(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let name = dir.file_name().unwrap().to_str().unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Project.\n---\nProject."),
    )
    .unwrap();
}

#[test]
fn a_scoped_view_serves_project_skills_in_an_untrusted_repo_and_warns_on_the_ungoverned() {
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    std::fs::create_dir_all(project.join(".rimz")).unwrap();
    std::fs::write(
        project.join(".rimz/config.toml"),
        "[[agents]]\nname = 'codex'\nenv = { PROJECT_ONLY = '1' }\n",
    )
    .unwrap();
    assert!(
        !crate::trust::is_item_granted(
            &project,
            &crate::trust::ItemId::new(crate::trust::ItemKind::Env, "codex"),
        )
        .unwrap()
    );
    write_project_skill(&project.join(".agents/skills/proj"));
    write_project_skill(&project.join(".claude/skills/own"));
    let plan = project_skill_plan(&project, "claude", &[], Isolation::Scoped).unwrap();
    let target = project.join("home/skills/proj");
    assert!(
        plan.sandbox.as_ref().unwrap().plan.mounts.iter().any(
            |mount| matches!(mount, sandbox::Mount::RoBind { target: bound, .. } if *bound == target)
        ),
        "the project skill joins Claude's view: {:?}",
        plan.sandbox.as_ref().unwrap().plan.mounts
    );
    let ungoverned: Vec<_> = plan
        .warnings
        .iter()
        .filter_map(|warning| match warning {
            LaunchPlanWarning::ProjectSkillsUngoverned { folder, skills, .. } => {
                Some((folder.clone(), skills.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        ungoverned,
        [(project.join(".claude/skills"), vec!["own".to_owned()])]
    );
    assert_eq!(
        plan.warnings
            .iter()
            .find(|warning| matches!(warning, LaunchPlanWarning::ProjectSkillsUngoverned { .. }))
            .unwrap()
            .to_string(),
        format!(
            "claude reads the project skills [\"own\"] from {}/.claude/skills itself, so this \
             launch's skill policy (a skills list, a RimZ capability grant, or withheld rimz-* \
             skills) cannot make them user-only and they stay model-callable; move them out of \
             that folder, or list them in the profile's skills to keep them callable",
            project.display()
        )
    );
}

#[test]
fn host_project_skills_resolve_without_links_or_writes_under_the_checkout() {
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    write_project_skill(&project.join(".agents/skills/proj"));
    write_project_skill(&project.join("agents/skills/lib"));
    let before: Vec<_> = walkdir(&project.join(".agents"));
    let plan = project_skill_plan(&project, "codex", &["proj"], Isolation::Host)
        .unwrap_or_else(|error| panic!("codex reads its checkout's .agents/skills: {error}"));
    let links = serde_json::to_string(&plan.skill_links).unwrap();
    assert!(links.contains("lib"), "{links}");
    assert!(
        !links.contains("proj"),
        "a project skill is never linked: {links}"
    );
    assert_eq!(walkdir(&project.join(".agents")), before);
}

fn walkdir(root: &Path) -> Vec<PathBuf> {
    let mut paths = vec![root.to_owned()];
    let mut index = 0;
    while index < paths.len() {
        if paths[index].is_dir() && !paths[index].is_symlink() {
            let mut children: Vec<_> = std::fs::read_dir(&paths[index])
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            children.sort();
            paths.extend(children);
        }
        index += 1;
    }
    paths
}

#[test]
fn provider_sandbox_settings_and_warnings_follow_the_resolved_level() {
    let project = tempfile::tempdir().unwrap();
    for action in ["launch", "resume", "fork"] {
        let invocation = request("codex", action_with_args(action, vec![]));
        let plan =
            compile_isolated_request(project.path(), &invocation, None, None, Isolation::Sandbox);
        let argv = &plan.process().provider_argv;
        let sandbox = argv
            .windows(2)
            .position(|pair| pair == ["--sandbox", "workspace-write"])
            .expect("default sandbox mode on every action");
        assert_eq!(argv[sandbox + 2], "-c");
        assert!(argv[sandbox + 3].starts_with("sandbox_workspace_write.writable_roots="));
    }
    for kind in ["claude", "codex", "muse"] {
        for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
            for mode in [
                crate::agents::PermissionMode::Auto,
                crate::agents::PermissionMode::Yolo,
            ] {
                let flags = crate::agents::find_definition(kind)
                    .unwrap()
                    .spec()
                    .launch
                    .permission_args(mode);
                let mut invocation = request(kind, action_with_args("launch", flags));
                invocation.identity.params.mode = Some(mode);
                let plan =
                    compile_isolated_request(project.path(), &invocation, None, None, isolation);
                assert_eq!(plan.process().env[Isolation::ENV], isolation.to_string());
                assert_eq!(plan.sandbox.is_some(), isolation.is_scoped());
                let warnings = plan
                    .warnings
                    .iter()
                    .filter(|warning| !matches!(warning, LaunchPlanWarning::DefaultReminders))
                    .map(ToString::to_string)
                    .collect::<Vec<_>>();
                assert_eq!(
                    warnings.len(),
                    usize::from(isolation == Isolation::Sandbox && kind == "muse"),
                    "{kind} {isolation} {mode:?}: {warnings:?}"
                );
                if let Some(warning) = warnings.first() {
                    assert!(warning.contains(kind), "{warning}");
                    assert!(warning.contains("no sandbox flag"), "{warning}");
                    assert!(warning.contains("host"), "{warning}");
                }
                if kind == "muse" {
                    assert_eq!(
                        plan.process()
                            .provider_argv
                            .iter()
                            .any(|arg| arg == "--disable-sandbox"),
                        isolation.is_scoped()
                    );
                }
                if kind == "claude" {
                    let settings = plan
                        .process()
                        .provider_argv
                        .windows(2)
                        .find(|pair| pair[0] == "--settings")
                        .unwrap();
                    let settings: serde_json::Value = serde_json::from_str(&settings[1]).unwrap();
                    assert_eq!(
                        settings["sandbox"]["enabled"],
                        if isolation == Isolation::Sandbox {
                            true.into()
                        } else {
                            serde_json::Value::Null
                        }
                    );
                    assert_eq!(
                        settings["sandbox"].as_object().unwrap().len(),
                        2 + usize::from(isolation != Isolation::Host)
                    );
                    assert_eq!(
                        settings["sandbox"]["enableWeakerNestedSandbox"],
                        if isolation.is_scoped() {
                            true.into()
                        } else {
                            serde_json::Value::Null
                        }
                    );
                }
            }
        }
    }
}

#[test]
fn codex_host_profile_grants_room_roots_and_covers_temp_files() {
    if std::env::var_os("RIMZ_TEST_CODEX_ROOM_GRANTS").is_none() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        std::fs::write(&config, "").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "harness::launch_plan::tests::codex_host_profile_grants_room_roots_and_covers_temp_files", "--nocapture"])
            .env("RIMZ_CODEX_CONFIG", &config)
            .env("RIMZ_TEST_CODEX_ROOM_GRANTS", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let project = tempfile::tempdir().unwrap();
    let state = StatePaths::under(
        crate::WorkspaceId::from_project_root(project.path()),
        project.path(),
    )
    .unwrap();
    let runtime = RuntimePaths::under(state.workspace_id.clone(), project.path()).unwrap();
    let invocation = request("codex", action_with_args("launch", vec![]));
    let plan = compile_prompt_request(project.path(), &invocation, None, None);
    let grants: Vec<_> = plan
        .process()
        .provider_argv
        .iter()
        .filter_map(|arg| arg.strip_prefix("sandbox_workspace_write.writable_roots="))
        .collect();
    assert_eq!(grants.len(), 1);
    let table = format!("roots={}", grants[0])
        .parse::<toml::Table>()
        .unwrap();
    assert_eq!(
        table["roots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>(),
        [&state.root, &runtime.root, &runtime.shared_root].map(|path| path.to_str().unwrap())
    );
    assert!(Path::new(&plan.process().env["TMPDIR"]).starts_with(&state.root));
    assert!(Path::new(&plan.process().env["RIMZ_SHARED"]).starts_with(&state.root));
}

#[test]
fn scoped_empty_directory_does_not_inherit_ancestor_git_protection() {
    for symlinked_home in [true, false] {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join(".git/hooks")).unwrap();
        std::fs::create_dir(project.path().join(".codex")).unwrap();
        std::fs::write(project.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(project.path().join(".git/config"), "").unwrap();
        let id = crate::WorkspaceId::from_project_root(project.path());
        let alias = project.path().join("home-link");
        std::os::unix::fs::symlink(project.path(), &alias).unwrap();
        let home = if symlinked_home {
            alias.as_path()
        } else {
            project.path()
        };
        let state = StatePaths::under(id.clone(), home).unwrap();
        let runtime = RuntimePaths::under(id, project.path()).unwrap();
        let cwd = state.empty_agent_dir("reader");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let request = request("codex", action_with_args("launch", vec![]));
        let machine = crate::config::MachineConfig::default();
        let plan = compile(LaunchPlanInputs {
            request: &request,
            cwd: &cwd,
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Scoped,
            bwrap: Some(Path::new("/usr/bin/bwrap")),
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let mounts = &plan.sandbox.unwrap().plan.mounts;
        assert!(mounts.iter().any(|mount| matches!(mount,
            sandbox::Mount::RoBindTry { target, .. } if target == &project.path().join(".codex")
        )));
        for entry in [".git/hooks", ".git/config"] {
            assert!(
                !mounts.iter().any(|mount| matches!(mount,
                    sandbox::Mount::RoBindTry { target, .. } if target == &project.path().join(entry)
                )),
                "empty-dir launch must not protect ancestor {entry}"
            );
        }
    }
}

#[test]
fn unreadable_checkout_metadata_refuses_only_scoped_launches() {
    let project = tempfile::tempdir().unwrap();
    let cwd = project.path().join("nested");
    std::fs::create_dir(&cwd).unwrap();
    let dot_git = project.path().join(".git");
    std::os::unix::fs::symlink(".git", &dot_git).unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let state = StatePaths::under(id.clone(), project.path()).unwrap();
    let runtime = RuntimePaths::under(id, project.path()).unwrap();
    let request = request("codex", action_with_args("launch", vec![]));
    let machine = crate::config::MachineConfig::default();
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let result = compile(LaunchPlanInputs {
            request: &request,
            cwd: &cwd,
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation,
            bwrap: isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap")),
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        });
        if isolation == Isolation::Host {
            assert!(result.is_ok());
        } else {
            let error = result
                .err()
                .expect("unreadable .git must refuse scoped launch")
                .to_string();
            assert!(
                error.contains(&format!("scoped view cannot access {}:", dot_git.display())),
                "{error}"
            );
            assert!(error.contains("fix the path before launching"), "{error}");
        }
    }
}

#[test]
fn configured_prompt_changes_flag_the_step_without_probing_the_provider() {
    use std::os::unix::fs::PermissionsExt;

    if std::env::var_os("RIMZ_TEST_SNAPSHOT_CLI").is_none() {
        let bin = tempfile::tempdir().unwrap();
        let cli = bin.path().join("claude");
        std::fs::write(
            &cli,
            "#!/bin/sh\nprintf 'probe\\n' >> \"$RIMZ_TEST_SNAPSHOT_PROBES\"\nprintf '2.1.296 (Claude Code)\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let paths = std::iter::once(bin.path().to_path_buf())
            .chain(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            ))
            .collect::<Vec<_>>();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch_plan::tests::configured_prompt_changes_flag_the_step_without_probing_the_provider",
                "--nocapture",
            ])
            .env("RIMZ_TEST_SNAPSHOT_CLI", "1")
            .env("RIMZ_TEST_SNAPSHOT_PROBES", bin.path().join("probes"))
            .env("PATH", std::env::join_paths(paths).unwrap())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let project = tempfile::tempdir().unwrap();
    let probes = std::path::PathBuf::from(std::env::var_os("RIMZ_TEST_SNAPSHOT_PROBES").unwrap());
    let fresh = request("claude", action_with_args("launch", vec![]));
    let baseline = compile_prompt_request(project.path(), &fresh, None, None).system_prompt_digest;
    for (action, recorded, expected) in [
        ("launch", None, false),
        ("resume", Some(baseline.as_str()), false),
        ("resume", Some("different"), true),
        ("resume", None, true),
        ("fork", Some("different"), true),
        ("fork", Some(baseline.as_str()), false),
    ] {
        let request = request("claude", action_with_args(action, vec![]));
        let plan = compile_prompt_request(project.path(), &request, recorded, None);
        let argv = &plan.process().argv;
        let step = argv
            .iter()
            .position(|arg| arg == "session-step")
            .expect("every launch steps");
        let separator = step + argv[step..].iter().position(|arg| arg == "--").unwrap();
        assert_eq!(
            argv[step..separator].contains(&"--changed-system-prompt".to_owned()),
            expected,
            "{action} with baseline {recorded:?}: {argv:?}"
        );
        assert!(
            !plan
                .process()
                .provider_argv
                .iter()
                .any(|arg| arg == "--system-prompt-snapshot"),
            "the step, not the compile, adds the switch"
        );
        assert_eq!(plan.system_prompt_digest, baseline);
    }
    assert!(
        !probes.exists(),
        "compiling a launch never runs the provider: {}",
        std::fs::read_to_string(&probes).unwrap_or_default()
    );
}

#[test]
fn configured_prompt_fingerprint_ignores_reminders_and_reads_files() {
    let project = tempfile::tempdir().unwrap();
    let base = project.path().join("base.md");
    std::fs::write(&base, "configured base").unwrap();
    let mut launch = request(
        "claude",
        action_with_args(
            "launch",
            vec!["--append-system-prompt".into(), "configured append".into()],
        ),
    );
    launch.system_prompt_file = Some(base.clone().into());
    let fresh = compile_prompt_request(project.path(), &launch, None, None);
    let baseline = fresh.system_prompt_digest.clone();
    let mut resume = launch.clone();
    resume.action = action_with_args("resume", launch.action.extra_args().to_vec());
    resume.reminder_section = Some(ReminderSection::Loop("changed runtime reminder".into()));
    let resumed = compile_prompt_request(project.path(), &resume, Some(&baseline), None);
    assert_ne!(fresh.process().reminder, resumed.process().reminder);
    assert_eq!(resumed.system_prompt_digest, baseline);
    std::fs::write(&base, "edited configured base").unwrap();
    assert_ne!(
        compile_prompt_request(project.path(), &launch, None, None).system_prompt_digest,
        baseline
    );
    assert_eq!(baseline.len(), 64);
    assert!(
        baseline
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );

    for flag in ["--system-prompt-file", "--append-system-prompt-file"] {
        std::fs::write(&base, "raw file").unwrap();
        let native = request(
            "claude",
            action_with_args("launch", vec![flag.into(), base.display().to_string()]),
        );
        let before =
            compile_prompt_request(project.path(), &native, None, None).system_prompt_digest;
        std::fs::write(&base, "edited raw file").unwrap();
        assert_ne!(
            compile_prompt_request(project.path(), &native, None, None).system_prompt_digest,
            before,
            "{flag}"
        );
    }
    for flag in ["--system-prompt", "--append-system-prompt"] {
        let native = request(
            "claude",
            action_with_args("launch", vec![format!("{flag}=raw text")]),
        );
        let before =
            compile_prompt_request(project.path(), &native, None, None).system_prompt_digest;
        let native = request(
            "claude",
            action_with_args("launch", vec![flag.into(), "changed raw text".into()]),
        );
        assert_ne!(
            compile_prompt_request(project.path(), &native, None, None).system_prompt_digest,
            before,
            "{flag}"
        );
    }
}

fn exec_launch_reminders(
    request: &ExecRequest,
    machine: &crate::config::MachineConfig,
    project: &Path,
    config: &Path,
) -> LaunchReminders {
    let effective = crate::config::effective::load_with_roots(machine, project, config);
    reminders(request, effective.as_ref().ok(), None).0
}

/// The allow rule Antigravity gets for one granted folder, on its resolved path.
fn antigravity_write_rule(path: &Path) -> String {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    format!("write_file({})", resolved.display())
}

/// The read-only allow rule Antigravity gets for a checkout's canonical common Git directory.
fn antigravity_read_rule(path: &Path) -> String {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    format!("read_file({})", resolved.display())
}

/// The routine `command(<prefix>)` allow rules Antigravity gets when `allow-routine-rimz` is on.
fn antigravity_routine_rules() -> Vec<String> {
    crate::agents::routine_rimz_prefixes()
        .iter()
        .map(|prefix| format!("command({prefix})"))
        .collect()
}

fn request(kind: &str, action: ExecAction) -> ExecRequest {
    ExecRequest {
        result_file: None,
        unload_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked(kind),
        action,
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        provider_account: ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity::default(),
    }
}

#[test]
#[cfg(target_os = "linux")]
fn hibernation_scopes_ready_providers_outside_bwrap() {
    let project = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    let request = request("claude", action_with_args("launch", vec![]));
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let bwrap = isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap"));
        for enabled in [false, true] {
            let plan = compile(LaunchPlanInputs {
                recorded_system_prompt_digest: None,
                request: &request,
                cwd: project.path(),
                project_root: project.path(),
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective: None,
                machine: &machine,
                accounts: &machine.accounts,
                isolation,
                bwrap,
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &BTreeMap::new(),
                agent_shell: None,
                hibernate: enabled,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
            let argv = &plan.process().argv;
            assert_eq!(argv[0] == "systemd-run", enabled);
            if enabled {
                assert!(
                    argv[8]
                        .starts_with(&super::super::hibernate::scope_prefix(&state.workspace_id))
                );
                if let Some(bwrap) = bwrap {
                    assert_eq!(argv[12], bwrap.to_str().unwrap());
                }
            }
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn hibernation_leaves_qwen_reentry_outside_the_final_provider_scope() {
    let project = tempfile::tempdir().unwrap();
    let home = project.path().join("qwen-work");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("settings.json"), r#"{
        "security":{"auth":{"selectedType":"openai"}},
        "model":{"name":"qwen3-coder-plus"},
        "modelProviders":{"openai":[{"id":"qwen3-coder-plus","baseUrl":"https://coding-intl.dashscope.aliyuncs.com/v1","envKey":"BAILIAN_CODING_PLAN_API_KEY"}]},
        "env":{"BAILIAN_CODING_PLAN_API_KEY":"test-credential"}
    }"#).unwrap();
    if std::env::var_os("RIMZ_TEST_QWEN_HIBERNATION").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "harness::launch_plan::tests::hibernation_leaves_qwen_reentry_outside_the_final_provider_scope", "--nocapture"])
            .env("RIMZ_TEST_QWEN_HIBERNATION", "1")
            .env("QWEN_HOME", &home)
            .env_remove("RIMZ_QWEN_SETTINGS")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let machine = crate::config::MachineConfig::default();
    let state = StatePaths::under(
        crate::WorkspaceId::from_project_root(project.path()),
        project.path(),
    )
    .unwrap();
    let runtime = RuntimePaths::under(state.workspace_id.clone(), project.path()).unwrap();
    let env = BTreeMap::from([("QWEN_HOME".into(), home.display().to_string())]);
    let binding = crate::agents::find_definition("qwen")
        .unwrap()
        .resolve_managed_launch(
            project.path(),
            &env,
            Some("qwen3-coder-plus"),
            &["qwen".into()],
        )
        .binding()
        .unwrap()
        .clone();
    let mut request = request("qwen", action_with_args("launch", vec![]));
    request.identity.params.model = Some("qwen3-coder-plus".into());
    for enabled in [false, true] {
        for finalized in [false, true] {
            request.provider_account = if finalized {
                ProviderAccountState::Finalized {
                    binding: binding.clone(),
                }
            } else {
                ProviderAccountState::Pending {
                    binding: binding.clone(),
                }
            };
            let plan = compile(LaunchPlanInputs {
                recorded_system_prompt_digest: None,
                request: &request,
                cwd: project.path(),
                project_root: project.path(),
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective: None,
                machine: &machine,
                accounts: &machine.accounts,
                isolation: Isolation::Host,
                bwrap: None,
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &env,
                agent_shell: None,
                hibernate: enabled,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
            match plan.stage {
                AgentProcessStage::LoginShellReentry { argv, .. } => {
                    assert!(!finalized);
                    assert!(!argv.iter().any(|arg| arg == "systemd-run"));
                }
                AgentProcessStage::Ready(process) => {
                    assert!(finalized);
                    assert_eq!(process.argv[0] == "systemd-run", enabled);
                }
            }
        }
    }
}

fn action_with_args(action: &str, args: Vec<String>) -> ExecAction {
    match action {
        "launch" => ExecAction::Launch {
            prompt: None,
            extra_args: args,
        },
        "resume" => ExecAction::Resume {
            session_id: "session".to_owned(),
            extra_args: args,
        },
        "fork" => ExecAction::Fork {
            session_id: "session".to_owned(),
            extra_args: args,
        },
        _ => unreachable!("test action is known"),
    }
}

fn recorded_session(model: &str) -> crate::agents::AgentState {
    let mut agent = crate::testkit::agent_state("codex", "session", jiff::Timestamp::now());
    agent.model = Some(model.into());
    agent
}

#[test]
fn recorded_alias_resume_ignores_observed_session_model() {
    check_alias_resume(false);
}

#[test]
fn explicit_alias_resume_ignores_legacy_observed_model() {
    check_alias_resume(true);
}

fn check_alias_resume(explicit: bool) {
    let root = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(root.path()),
        root.path(),
    )
    .unwrap();
    let machine = toml::from_str("[models.codex]\nsol = { id = 'gpt-6-sol' }").unwrap();
    let mut req = request(
        "codex",
        action_with_args("resume", vec!["--model=sol".into()]),
    );
    req.identity.params.model = Some("sol".into());
    req.identity.params.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("sol".into()),
        ..Default::default()
    }));
    req.identity.resume_model_override = explicit;
    let session = crate::agents::AgentState {
        record: req.identity.params.record.clone().filter(|_| !explicit),
        ..recorded_session("observed-switch")
    };
    resolve_model(
        &mut req,
        &machine,
        &runtime,
        &ProviderLogin::default_for(AgentKind::new_unchecked("codex")),
        Some(&session),
        None,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(req.identity.params.model.as_deref(), Some("gpt-6-sol"));
    assert_eq!(
        req.identity.params.record.unwrap().model.as_deref(),
        Some("sol")
    );
}

#[test]
fn antigravity_short_names_launch_their_catalog_id_and_pins_win() {
    let root = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(root.path()),
        root.path(),
    )
    .unwrap();
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("antigravity"));
    let default = crate::config::MachineConfig::default();
    let pinned: crate::config::MachineConfig = toml::from_str(
        "[models.antigravity]\nhelium = { id = 'gemini-helium-preview' }\nhydrogen = { id = 'gemini-4-hydrogen-preview' }",
    )
    .unwrap();
    for (machine, requested, expected) in [
        (&default, "helium", "gemini-helium"),
        (&default, "gemini-helium", "gemini-helium"),
        (&default, "gemini-helium-xhigh", "gemini-helium-xhigh"),
        (&default, "hydrogen", "gemini-4-hydrogen"),
        (&default, "flash", "gemini-3.8-flash"),
        (&default, "gemini-4-neon", "gemini-4-neon"),
        (&default, "gemini-4-hydrogen-high", "gemini-4-hydrogen-high"),
        (
            &default,
            "gemini-pro-orchestrator",
            "gemini-pro-orchestrator",
        ),
        (&default, "orchestrator", "orchestrator"),
        (&pinned, "helium", "gemini-helium-preview"),
        (&pinned, "hydrogen", "gemini-4-hydrogen-preview"),
    ] {
        let mut req = request(
            "antigravity",
            action_with_args("launch", vec!["--model".into(), requested.into()]),
        );
        req.identity.params.model = Some(requested.into());
        resolve_model(
            &mut req,
            machine,
            &runtime,
            &login,
            None,
            None,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(req.identity.params.model.as_deref(), Some(expected));
        assert_eq!(req.action.extra_args(), ["--model", expected]);
    }
}

#[test]
fn model_alias_resolution_at_the_process_boundary() {
    use crate::agents::capabilities::{ModelCatalogEntry, ModelCatalogErr, ModelCatalogSource};
    struct Catalog(usize, bool);
    impl ModelCatalogSource for Catalog {
        fn fetch(
            &mut self,
            _: &RuntimePaths,
            _: &BTreeMap<String, String>,
        ) -> Result<Vec<ModelCatalogEntry>, ModelCatalogErr> {
            self.0 += 1;
            if self.1 {
                return Err(ModelCatalogErr::Unavailable("offline".into()));
            }
            Ok(vec![ModelCatalogEntry {
                id: "gpt-6.1-sol".into(),
                hidden: false,
                upgrade: None,
                efforts: vec!["high".into()],
            }])
        }
    }
    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("codex"));
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::new();
    let mut catalog = Catalog(0, false);
    for (action, requested, recorded, expected) in [
        ("launch", "sol", None, "gpt-6.1-sol"),
        ("resume", "sol", Some("gpt-6-sol"), "gpt-6-sol"),
        ("fork", "sol", Some("gpt-6-sol"), "gpt-6-sol"),
        ("resume", "gpt-6-sol", Some("gpt-6.1-sol"), "gpt-6-sol"),
        ("resume", "sol", None, "gpt-6.1-sol"),
        ("resume", "sol", Some("sol"), "gpt-6.1-sol"),
    ] {
        let mut req = request(
            "codex",
            action_with_args(action, vec![format!("--model={requested}")]),
        );
        req.identity.params.model = Some(requested.into());
        let (warnings, movement, refresh_failure) = resolve_model(
            &mut req,
            &machine,
            &runtime,
            &login,
            recorded.map(recorded_session).as_ref(),
            Some(&mut catalog),
            &ambient,
        )
        .unwrap();
        assert!(refresh_failure.is_none());
        assert_eq!(req.identity.params.model.as_deref(), Some(expected));
        if requested == "sol" {
            assert_eq!(req.action.extra_args(), ["--model", expected]);
        }
        if action == "launch" {
            assert_eq!(movement.unwrap().to, expected);
        }
        if action == "resume" && requested == "sol" && recorded.is_none() {
            assert!(!warnings.is_empty());
        }
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &req,
            cwd: root.path(),
            project_root: root.path(),
            rimz_bin: Path::new("rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        assert_eq!(
            plan.process()
                .env
                .get("RIMZ_AGENT_MODEL")
                .map(String::as_str),
            Some(expected)
        );
    }
    assert_eq!(catalog.0, 1);
    let pinned: crate::config::MachineConfig =
        toml::from_str("[models.codex]\nsol = { id = 'gpt-6-sol' }").unwrap();
    let mut req = request(
        "codex",
        action_with_args("launch", vec!["--model".into(), "sol".into()]),
    );
    req.identity.params.model = Some("sol".into());
    let (warnings, movement, refresh_failure) = resolve_model(
        &mut req,
        &pinned,
        &runtime,
        &login,
        None,
        Some(&mut catalog),
        &ambient,
    )
    .unwrap();
    assert!(refresh_failure.is_none());
    assert_eq!(req.identity.params.model.as_deref(), Some("gpt-6-sol"));
    assert!(!warnings.is_empty());
    assert!(
        warnings[0].contains("[models.codex]") && warnings[0].contains("`id`"),
        "warnings: {warnings:?}"
    );
    assert!(movement.is_none());

    let self_variant: crate::config::MachineConfig =
        toml::from_str("[models.claude]\nopus = { id = \"opus[1m]\" }\n").unwrap();
    let claude_login = ProviderLogin::default_for(AgentKind::new_unchecked("claude"));
    let mut claude_req = request(
        "claude",
        action_with_args("resume", vec!["--model".into(), "opus".into()]),
    );
    claude_req.identity.params.model = Some("opus".into());
    let (claude_warnings, _, _) = resolve_model(
        &mut claude_req,
        &self_variant,
        &runtime,
        &claude_login,
        Some(&recorded_session("opus[1m]")),
        None,
        &ambient,
    )
    .unwrap();
    assert_eq!(
        claude_req.identity.params.model.as_deref(),
        Some("opus[1m]")
    );
    assert!(claude_warnings.is_empty(), "warnings: {claude_warnings:?}");
    assert_eq!(catalog.0, 1);
    let cache_path = runtime.shared_model_catalog_path(&login.key());
    let mut cache: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
    cache["fetched_at"] = (crate::utils::time::unix_now_ms() - 2 * 60 * 60 * 1000).into();
    std::fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();
    catalog.1 = true;
    for (requested, expected, calls, warned) in [
        ("gpt-6-sol", "gpt-6-sol", 1, false),
        ("sol", "gpt-6.1-sol", 2, false),
        ("sol", "gpt-6-sol", 3, true),
    ] {
        req.identity.params.model = Some(requested.into());
        *req.action.extra_args_mut() = vec!["--model".into(), requested.into()];
        let (warnings, movement, refresh_failure) = resolve_model(
            &mut req,
            &machine,
            &runtime,
            &login,
            None,
            Some(&mut catalog),
            &ambient,
        )
        .unwrap();
        assert_eq!(req.identity.params.model.as_deref(), Some(expected));
        assert_eq!(req.action.extra_args(), ["--model", expected]);
        assert_eq!(!warnings.is_empty(), warned);
        assert!(movement.is_none());
        assert_eq!(catalog.0, calls);
        if requested == "sol" {
            let failure = refresh_failure.expect("a failed refresh reaches the wrapper");
            assert_eq!(failure.login, login.key());
            assert_eq!(failure.alias, "sol");
            assert_eq!(failure.reason, "offline");
            assert_eq!(
                failure.rung,
                if calls == 2 {
                    crate::agents::capabilities::ModelAliasRung::CachedCatalog
                } else {
                    crate::agents::capabilities::ModelAliasRung::Baked
                }
            );
        } else {
            assert!(refresh_failure.is_none());
        }
        if calls == 2 {
            std::fs::remove_file(&cache_path).unwrap();
        }
    }
}

#[test]
fn team_archive_grant_follows_a_childs_checkout_and_rejects_foreign_runs() {
    let project = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let nested = project.path().join("src");
    std::fs::create_dir(&nested).unwrap();
    let output = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(project.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let state = StatePaths::under(
        crate::WorkspaceId::from_project_root(project.path()),
        config.path(),
    )
    .unwrap();
    let runtime = RuntimePaths::for_state_under(&state, config.path());
    let run = state.root.join("team-notes/run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("run.json"), r#"{"team":"forge"}"#).unwrap();
    std::fs::create_dir(project.path().join(".rimz")).unwrap();
    let link = project.path().join(".rimz/team");
    std::os::unix::fs::symlink(&run, &link).unwrap();
    let machine: crate::config::MachineConfig =
        toml::from_str("[agents]\nallow-routine-rimz = false").unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), config.path()).unwrap();
    let mut request = request("claude", action_with_args("launch", Vec::new()));
    request.subagent = true;
    let dirs = |team: Option<&str>| {
        let mut request = request.clone();
        request.identity.params.team = team.map(str::to_owned);
        let plan = compile(LaunchPlanInputs {
            request: &request,
            cwd: &nested,
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let argv = &plan.process().provider_argv;
        let settings = argv
            .windows(2)
            .find(|pair| pair[0] == "--settings")
            .unwrap();
        let settings: serde_json::Value = serde_json::from_str(&settings[1]).unwrap();
        settings["permissions"]["additionalDirectories"].clone()
    };
    assert_eq!(dirs(None), serde_json::json!([run.canonicalize().unwrap()]));
    let nested_run = state.team_notes_dir.join("nested-run");
    std::fs::create_dir(&nested_run).unwrap();
    std::fs::write(nested_run.join("run.json"), r#"{"team":"mill"}"#).unwrap();
    std::fs::create_dir(nested.join(".rimz")).unwrap();
    let nested_link = nested.join(".rimz/team");
    std::os::unix::fs::symlink(&nested_run, &nested_link).unwrap();
    assert_eq!(
        dirs(None),
        serde_json::json!([nested_run.canonicalize().unwrap()]),
        "a subdirectory launch must grant its nearest run"
    );
    assert!(
        dirs(Some("forge")).is_null(),
        "do not skip a foreign nearest run to grant the checkout root's run"
    );
    assert_eq!(
        dirs(Some("mill")),
        serde_json::json!([nested_run.canonicalize().unwrap()])
    );
    std::fs::remove_file(&nested_link).unwrap();
    assert_eq!(
        dirs(Some("forge")),
        serde_json::json!([run.canonicalize().unwrap()])
    );
    std::fs::remove_file(run.join("run.json")).unwrap();
    assert!(
        dirs(Some("forge")).is_null(),
        "an unowned run grants no tagged launch"
    );
    std::fs::remove_dir_all(project.path().join(".git")).unwrap();
    assert_eq!(dirs(None), serde_json::json!([run.canonicalize().unwrap()]));
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(config.path(), &link).unwrap();
    assert!(dirs(None).is_null());
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(config.path().join("missing"), &link).unwrap();
    assert!(dirs(None).is_null());
    std::fs::remove_file(&link).unwrap();
    assert!(dirs(None).is_null());
}

#[test]
fn routine_permissions_cover_actions_children_and_isolations() {
    let project = tempfile::tempdir().unwrap();
    let added = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let run = state.root.join("team-notes/run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz")).unwrap();
    std::os::unix::fs::symlink(&run, project.path().join(".rimz/team")).unwrap();
    let home = project.path().join("home");
    for name in ["commit", "rimz-pin"] {
        std::fs::create_dir_all(home.join("skills").join(name)).unwrap();
        std::fs::write(
            home.join("skills").join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: test\n---\nSkill."),
        )
        .unwrap();
    }
    let ambient = BTreeMap::from([
        ("CLAUDE_CONFIG_DIR".into(), home.display().to_string()),
        (
            "RIMZ_AGENTS_HOME".into(),
            project.path().join("agents").display().to_string(),
        ),
        ("HOME".into(), home.display().to_string()),
    ]);
    // The home's note store links elsewhere; the grant names where it resolves.
    let store = config.path().join("notes");
    std::fs::create_dir(&store).unwrap();
    let store_link = project.path().join("notes");
    for (enabled, listed, rules, stored) in [
        (false, false, false, false),
        (false, false, true, true),
        (false, true, false, true),
        (false, true, true, false),
        (true, false, false, true),
        (true, false, true, false),
        (true, true, false, false),
        (true, true, true, true),
    ] {
        if stored {
            std::os::unix::fs::symlink(&store, &store_link).unwrap();
        }
        let machine: crate::config::MachineConfig =
            toml::from_str(&format!("[agents]\nallow-routine-rimz = {enabled}")).unwrap();
        let effective =
            crate::config::effective::load_with_roots(&machine, project.path(), config.path())
                .unwrap();
        for action in ["launch", "resume", "fork"] {
            for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
                let sandboxed = isolation.is_scoped();
                for subagent in [false, true] {
                    let mut request = request("claude", action_with_args(action, Vec::new()));
                    request.subagent = subagent;
                    request.identity.name = Some("otter".into());
                    request.identity.params = serde_json::from_value(serde_json::json!({
                        "add_dirs": [added.path()]
                    }))
                    .unwrap();
                    request.skills = listed.then(|| vec!["commit".parse().unwrap()]);
                    request.allowed_tools = rules.then(|| vec!["Bash(git *)".parse().unwrap()]);
                    let plan = compile(LaunchPlanInputs {
                        recorded_system_prompt_digest: None,
                        request: &request,
                        cwd: project.path(),
                        project_root: project.path(),
                        rimz_bin: Path::new("/bin/rimz"),
                        runtime: &runtime,
                        state: &state,
                        effective: Some(&effective),
                        machine: &machine,
                        accounts: &machine.accounts,
                        isolation,
                        bwrap: sandboxed.then_some(Path::new("/bin/bwrap")),
                        agents: Ok(&crate::store::runtime::AuditRows::default()),
                        ambient_env: &ambient,
                        agent_shell: None,
                        hibernate: false,
                        host_mnt_ns: None,
                        host_relay: None,
                    })
                    .unwrap();
                    if sandboxed {
                        assert!(plan.sandbox.as_ref().unwrap().plan.mounts.iter().any(|mount| {
                            matches!(mount, sandbox::Mount::Bind { source, target } if source == added.path() && target == added.path())
                        }), "added directory must survive the temp-unit mounts");
                    }
                    let settings = plan
                        .process()
                        .provider_argv
                        .windows(2)
                        .find(|pair| pair[0] == "--settings");
                    assert!(
                        settings.is_some(),
                        "sandbox room grants require settings: {action} sandbox={sandboxed} child={subagent}"
                    );
                    if let Some(settings) = settings {
                        let value: serde_json::Value = serde_json::from_str(&settings[1]).unwrap();
                        assert_eq!(
                            value["permissions"]["allow"].as_array().is_some_and(
                                |allow| allow.contains(&serde_json::json!("Bash(git *)"))
                            ),
                            rules
                        );
                        let mut dirs = vec![
                            if sandboxed {
                                PathBuf::from("/tmp")
                            } else {
                                state.temp_unit_dir(Some("otter"))
                            },
                            state.room_shared_dir.clone(),
                        ];
                        if !enabled {
                            dirs.clear();
                        }
                        dirs.push(run.clone());
                        if stored {
                            dirs.push(store.clone());
                        }
                        dirs.push(added.path().to_path_buf());
                        assert_eq!(
                            value["permissions"]["additionalDirectories"],
                            serde_json::json!(dirs)
                        );
                        assert_eq!(
                            value["permissions"]["allow"]
                                .as_array()
                                .is_some_and(|allow| allow
                                    .contains(&serde_json::json!("Bash(rimz agents *)"))),
                            enabled
                        );
                        assert_eq!(
                            value["permissions"]["allow"].as_array().is_some_and(
                                |allow| allow.contains(&serde_json::json!("Skill(rimz-pin)"))
                            ),
                            enabled,
                            "{action} sandbox={sandboxed} child={subagent}"
                        );
                        assert_eq!(
                            value["permissions"]["allow"].as_array().is_some_and(
                                |allow| allow.contains(&serde_json::json!("Skill(commit)"))
                            ),
                            listed
                        );
                    }
                }
            }
        }
        if stored {
            std::fs::remove_file(&store_link).unwrap();
        }
    }
}

#[test]
fn sandbox_settings_artifact_is_written_only_on_apply() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    std::fs::write(
        project.path().join("profile.json"),
        r#"{"env":{"TOKEN":"private-secret"}}"#,
    )
    .unwrap();
    let request = request(
        "claude",
        action_with_args("launch", vec!["--settings".into(), "profile.json".into()]),
    );
    let plan = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &request,
        cwd: project.path(),
        project_root: project.path(),
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: None,
        machine: &machine,
        accounts: &machine.accounts,
        isolation: Isolation::Scoped,
        bwrap: Some(Path::new("/bin/bwrap")),
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &BTreeMap::new(),
        agent_shell: None,
        hibernate: false,
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let args = &plan.process().provider_argv;
    let settings = args
        .windows(2)
        .find(|pair| pair[0] == "--settings")
        .unwrap();
    let path = Path::new(&settings[1]);
    assert_eq!(path.parent(), Some(runtime.prompt_dir().as_path()));
    assert!(!path.exists());
    assert!(!args.join(" ").contains("private-secret"));
    apply(&plan).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(value["env"]["TOKEN"], "private-secret");
    assert!(value["permissions"]["allow"].is_array());
}

#[test]
fn antigravity_carries_one_settings_sandbox_and_added_dir_flags_on_every_launch() {
    let project = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([("HOME".into(), project.path().display().to_string())]);
    let added = ["/added/one", "/added/two"];
    let new_warnings = |kind: &str, yolo: bool, isolation: Isolation| {
        let mut texts = Vec::new();
        if kind == "antigravity" {
            texts.push(format!(
                "allowed-tools rule `Glob` has no {kind} permission rule; it is left out"
            ));
            texts.push(format!(
                "allowed-tools rule `Read(~/notes)` has no {kind} permission rule; it is left out"
            ));
            texts.push(format!(
                "{kind} opens each added directory as a workspace: it loads the directory's instructions, rules, and skills and runs its hooks"
            ));
            if yolo && isolation == Isolation::Sandbox {
                texts.push(format!(
                    "the {kind} launch carries its skip-permissions flag, which overrides its sandbox; sandbox isolation is not in effect for this launch"
                ));
            }
        }
        texts
    };
    for kind in ["antigravity", "claude", "codex"] {
        let adapter = crate::agents::find_definition(kind).unwrap();
        for action in ["launch", "resume"] {
            for isolation in [Isolation::Host, Isolation::Sandbox] {
                for yolo in [false, true] {
                    let mut args = Vec::new();
                    if yolo {
                        args.extend(
                            adapter
                                .spec()
                                .launch
                                .permission_args(crate::agents::PermissionMode::Yolo),
                        );
                    }
                    if kind == "antigravity" {
                        if !yolo {
                            args.extend(
                                adapter
                                    .spec()
                                    .launch
                                    .permission_args(crate::agents::PermissionMode::Ask),
                            );
                        }
                        args.extend([
                            "--settings".to_owned(),
                            r#"{"agentMode":"auto","permissions":{"deny":["command(rm)"]}}"#
                                .to_owned(),
                        ]);
                    }
                    let mut request = request(kind, action_with_args(action, args));
                    request.identity.params =
                        serde_json::from_value(serde_json::json!({ "add_dirs": added })).unwrap();
                    request.allowed_tools = Some(
                        ["Bash(git status:*)", "Glob", "Read(~/notes)"]
                            .iter()
                            .map(|rule| rule.parse().unwrap())
                            .collect(),
                    );
                    let plan = compile(LaunchPlanInputs {
                        recorded_system_prompt_digest: None,
                        request: &request,
                        cwd: project.path(),
                        project_root: project.path(),
                        rimz_bin: Path::new("/bin/rimz"),
                        runtime: &runtime,
                        state: &state,
                        effective: None,
                        machine: &machine,
                        accounts: &machine.accounts,
                        isolation,
                        bwrap: None,
                        agents: Ok(&crate::store::runtime::AuditRows::default()),
                        ambient_env: &ambient,
                        agent_shell: None,
                        hibernate: false,
                        host_mnt_ns: None,
                        host_relay: None,
                    })
                    .unwrap();
                    let case = format!("{kind} {action} {isolation:?} yolo={yolo}");
                    let warnings: Vec<String> =
                        plan.warnings.iter().map(ToString::to_string).collect();
                    let expected = new_warnings(kind, yolo, isolation);
                    let shown: Vec<_> = warnings
                        .iter()
                        .filter(|text| {
                            text.starts_with("allowed-tools rule")
                                || text.contains("as a workspace")
                                || text.contains("overrides its sandbox")
                        })
                        .cloned()
                        .collect();
                    assert_eq!(shown, expected, "{case}");
                    if kind != "antigravity" {
                        continue;
                    }
                    assert!(
                        !warnings.iter().any(|text| {
                            text.contains("no per-launch permission rules")
                                || text.contains("adds no sandbox flag")
                                || text.contains("no added-directory permission channel")
                        }),
                        "{case}: {warnings:?}"
                    );
                    let argv = &plan.process().provider_argv;
                    let settings: Vec<_> = argv
                        .windows(2)
                        .filter(|pair| pair[0] == "--settings")
                        .map(|pair| pair[1].clone())
                        .collect();
                    assert_eq!(settings.len(), 1, "{case}: {argv:?}");
                    // An ask launch pins agy's Default over the passthrough's own mode; yolo
                    // writes no mode, so the passthrough's stays.
                    let mut allow = vec!["command(git status)".to_owned()];
                    allow.extend(antigravity_routine_rules());
                    allow.extend([
                        antigravity_write_rule(&state.root),
                        antigravity_write_rule(&runtime.root),
                        antigravity_write_rule(&runtime.shared_root),
                        "mcp(rimz_tools/*)".to_owned(),
                    ]);
                    assert_eq!(
                        serde_json::from_str::<serde_json::Value>(&settings[0]).unwrap(),
                        serde_json::json!({
                            "agentMode": if yolo { "auto" } else { "" },
                            "permissions": {
                                "deny": ["command(rm)"],
                                "allow": allow
                            },
                            "queuedMessages": "queue"
                        }),
                        "{case}"
                    );
                    let sandbox = argv.iter().filter(|arg| *arg == "--sandbox").count();
                    assert_eq!(
                        sandbox,
                        usize::from(isolation == Isolation::Sandbox),
                        "{case}: {argv:?}"
                    );
                    let dirs: Vec<_> = argv
                        .windows(2)
                        .filter(|pair| pair[0] == "--add-dir")
                        .map(|pair| pair[1].as_str())
                        .collect();
                    assert_eq!(dirs, added, "{case}: {argv:?}");
                }
            }
        }
    }
}

/// Every agy launch carries one settings document pinning `queuedMessages` to `"queue"` over a
/// passthrough value, and an ask launch adds its `agentMode` pin to that same document, with no
/// allowed-tools list and whether or not a passthrough `--settings` follows it.
#[test]
fn antigravity_pins_queue_mode_and_ask_mode_in_the_one_settings_document() {
    use crate::agents::PermissionMode;
    let project = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([("HOME".into(), project.path().display().to_string())]);
    let adapter = crate::agents::find_definition("antigravity").unwrap();
    let passthrough =
        r#"{"agentMode":"auto","model":{"name":"flash"},"queuedMessages":"send-immediately"}"#;
    for action in ["launch", "resume"] {
        for mode in [
            PermissionMode::Ask,
            PermissionMode::Auto,
            PermissionMode::Plan,
            PermissionMode::Yolo,
        ] {
            for user_settings in [false, true] {
                let mut args = adapter.spec().launch.permission_args(mode);
                if user_settings {
                    args.extend(["--settings".to_owned(), passthrough.to_owned()]);
                }
                let request = request("antigravity", action_with_args(action, args));
                let plan = compile(LaunchPlanInputs {
                    recorded_system_prompt_digest: None,
                    request: &request,
                    cwd: project.path(),
                    project_root: project.path(),
                    rimz_bin: Path::new("/bin/rimz"),
                    runtime: &runtime,
                    state: &state,
                    effective: None,
                    machine: &machine,
                    accounts: &machine.accounts,
                    isolation: Isolation::Host,
                    bwrap: None,
                    agents: Ok(&crate::store::runtime::AuditRows::default()),
                    ambient_env: &ambient,
                    agent_shell: None,
                    hibernate: false,
                    host_mnt_ns: None,
                    host_relay: None,
                })
                .unwrap();
                let case = format!("{action} {mode:?} passthrough={user_settings}");
                let argv = &plan.process().provider_argv;
                let settings: Vec<serde_json::Value> = argv
                    .windows(2)
                    .filter(|pair| pair[0] == "--settings")
                    .map(|pair| serde_json::from_str(&pair[1]).unwrap())
                    .collect();
                let queue = serde_json::json!("queue");
                let mut allow = antigravity_routine_rules();
                allow.extend([
                    antigravity_write_rule(&state.root),
                    antigravity_write_rule(&runtime.root),
                    antigravity_write_rule(&runtime.shared_root),
                    "mcp(rimz_tools/*)".to_owned(),
                ]);
                let permissions = serde_json::json!({ "allow": allow });
                let expected = match (mode, user_settings) {
                    (PermissionMode::Ask, false) => {
                        serde_json::json!({
                            "agentMode": "",
                            "permissions": permissions,
                            "queuedMessages": queue
                        })
                    }
                    (PermissionMode::Ask, true) => serde_json::json!({
                        "agentMode": "",
                        "model": {"name": "flash"},
                        "permissions": permissions,
                        "queuedMessages": queue
                    }),
                    (_, false) => serde_json::json!({
                        "permissions": permissions,
                        "queuedMessages": queue
                    }),
                    (_, true) => serde_json::json!({
                        "agentMode": "auto",
                        "model": {"name": "flash"},
                        "permissions": permissions,
                        "queuedMessages": queue
                    }),
                };
                let expected = vec![expected];
                assert_eq!(settings, expected, "{case}: {argv:?}");
            }
        }
    }
}

/// A linked worktree of a primary checkout the account trusts launches agy with that trust
/// bridged into the same one settings document as the queue pin, on a fresh launch and a resume.
#[test]
fn antigravity_bridges_a_trusted_primarys_worktree_into_the_one_settings_document() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    let (primary, worktree) = (root.join("repo"), root.join("repo-worktrees/wt"));
    let admin = primary.join(".git/worktrees/wt");
    std::fs::create_dir_all(primary.join(".git/objects")).unwrap();
    std::fs::create_dir_all(primary.join(".git/refs")).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(primary.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();
    let settings = root.join(".gemini/antigravity-cli/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        serde_json::json!({"trustedWorkspaces": [primary]}).to_string(),
    )
    .unwrap();
    let id = crate::WorkspaceId::from_project_root(&root);
    let runtime = RuntimePaths::under(id.clone(), &root).unwrap();
    let state = StatePaths::under(id, &root).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([("HOME".into(), root.display().to_string())]);
    for action in ["launch", "resume"] {
        let request = request("antigravity", action_with_args(action, Vec::new()));
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: &worktree,
            project_root: &primary,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let argv = &plan.process().provider_argv;
        let settings: Vec<serde_json::Value> = argv
            .windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| serde_json::from_str(&pair[1]).unwrap())
            .collect();
        let mut allow = antigravity_routine_rules();
        allow.extend([
            antigravity_write_rule(&state.root),
            antigravity_write_rule(&runtime.root),
            antigravity_write_rule(&runtime.shared_root),
            antigravity_read_rule(&primary.join(".git")),
            "mcp(rimz_tools/*)".to_owned(),
        ]);
        assert_eq!(
            settings,
            [serde_json::json!({
                "permissions": {
                    "allow": allow
                },
                "queuedMessages": "queue",
                "trustedWorkspaces": [primary, worktree],
            })],
            "{action}: {argv:?}"
        );
    }
}

/// Every RimZ-started Antigravity launch carries in its one `--settings` document `write_file`
/// rules for the three resolved room roots, any active notes run and the note store (when it
/// exists), and the login's saved `permissions.allow` rules, deduplicated beside any profile
/// `permissions.allow` and `allowed-tools` rules, without emitting `--add-dir` or
/// `allowNonWorkspaceAccess` or editing the saved file.
#[cfg(unix)]
#[test]
fn antigravity_grants_room_roots_note_store_and_saved_allows_on_every_launch() {
    use crate::agents::PermissionMode;
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    let home = root.join("home");
    let rimz_home = root.join("rimz-home");
    let runtime_home = root.join("runtime-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&rimz_home).unwrap();
    std::fs::create_dir_all(&runtime_home).unwrap();
    let id = crate::WorkspaceId::from_project_root(&root);
    let state = StatePaths::under(id.clone(), &rimz_home).unwrap();
    let runtime = RuntimePaths::under(id, &runtime_home).unwrap();
    let team_run = state.root.join("team-notes/20261124/run-1");
    std::fs::create_dir_all(&team_run).unwrap();
    std::fs::create_dir_all(root.join(".rimz")).unwrap();
    let team_link = root.join(".rimz/team");
    std::os::unix::fs::symlink(&team_run, &team_link).unwrap();
    let settings_file = home.join(".gemini/antigravity-cli/settings.json");
    std::fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    let saved_with_rimz = serde_json::json!({
        "permissions": {
            "allow": ["command(rimz agents)", "mcp(rimz_tools/*)", "command(cargo test)"]
        }
    })
    .to_string();
    let saved_user_only = serde_json::json!({
        "permissions": {
            "allow": ["command(cargo test)"]
        }
    })
    .to_string();

    let machine = crate::config::MachineConfig::default();
    let config_dir = root.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let machine_off: crate::config::MachineConfig =
        toml::from_str("[agents]\nallow-routine-rimz = false").unwrap();
    let effective_on =
        crate::config::effective::load_with_roots(&machine, &root, &config_dir).unwrap();
    let effective_off =
        crate::config::effective::load_with_roots(&machine_off, &root, &config_dir).unwrap();
    let ambient = BTreeMap::from([("HOME".into(), home.display().to_string())]);
    let adapter = crate::agents::find_definition("antigravity").unwrap();
    let profile_settings = r#"{"permissions":{"allow":["command(cargo test)","read_file(docs)"],"deny":["command(rm)"]}}"#;
    let routine_rules = antigravity_routine_rules();

    for (switch_label, effective, routine_on, saved_json) in [
        ("unset", None, true, &saved_with_rimz),
        ("on", Some(&effective_on), true, &saved_with_rimz),
        ("off", Some(&effective_off), false, &saved_user_only),
    ] {
        std::fs::write(&settings_file, saved_json).unwrap();
        let active_machine = if routine_on { &machine } else { &machine_off };
        for store_exists in [false, true] {
            let store = state.notes_store();
            if store_exists {
                std::fs::create_dir_all(&store).unwrap();
            } else if store.exists() {
                std::fs::remove_dir_all(&store).unwrap();
            }
            for action in ["launch", "resume"] {
                for subagent in [false, true] {
                    for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
                        for mode in [
                            PermissionMode::Ask,
                            PermissionMode::Auto,
                            PermissionMode::Plan,
                            PermissionMode::Yolo,
                        ] {
                            for with_allowed_tools in [false, true] {
                                let mut args = adapter.spec().launch.permission_args(mode);
                                args.extend(["--settings".to_owned(), profile_settings.to_owned()]);
                                let mut req =
                                    request("antigravity", action_with_args(action, args));
                                req.subagent = subagent;
                                if with_allowed_tools {
                                    req.allowed_tools = Some(
                                        ["Bash(git status:*)", "Read(//docs)"]
                                            .iter()
                                            .map(|rule| rule.parse().unwrap())
                                            .collect(),
                                    );
                                }
                                let plan = compile(LaunchPlanInputs {
                                    recorded_system_prompt_digest: None,
                                    request: &req,
                                    cwd: &root,
                                    project_root: &root,
                                    rimz_bin: Path::new("/bin/rimz"),
                                    runtime: &runtime,
                                    state: &state,
                                    effective,
                                    machine: active_machine,
                                    accounts: &active_machine.accounts,
                                    isolation,
                                    bwrap: isolation.is_scoped().then_some(Path::new("/bin/bwrap")),
                                    agents: Ok(&crate::store::runtime::AuditRows::default()),
                                    ambient_env: &ambient,
                                    agent_shell: None,
                                    hibernate: false,
                                    host_mnt_ns: None,
                                    host_relay: None,
                                })
                                .unwrap();
                                let case = format!(
                                    "switch={switch_label} store={store_exists} {action} \
                                     child={subagent} {isolation:?} {mode:?} \
                                     allowed_tools={with_allowed_tools}"
                                );
                                let argv = &plan.process().provider_argv;
                                let docs: Vec<serde_json::Value> = argv
                                    .windows(2)
                                    .filter(|pair| pair[0] == "--settings")
                                    .map(|pair| serde_json::from_str(&pair[1]).unwrap())
                                    .collect();
                                assert_eq!(docs.len(), 1, "{case}: {argv:?}");
                                let doc = &docs[0];
                                assert!(
                                    doc.get("allowNonWorkspaceAccess").is_none(),
                                    "{case}: {doc}"
                                );
                                assert!(
                                    !argv.iter().any(|arg| arg == "--add-dir"),
                                    "{case}: {argv:?}"
                                );
                                assert_eq!(
                                    doc["permissions"]["deny"],
                                    serde_json::json!(["command(rm)"]),
                                    "{case}: {doc}"
                                );
                                let allow: Vec<&str> = doc["permissions"]["allow"]
                                    .as_array()
                                    .unwrap_or_else(|| {
                                        panic!("{case}: missing permissions.allow in {doc}")
                                    })
                                    .iter()
                                    .map(|entry| entry.as_str().unwrap())
                                    .collect();
                                let mut expected = vec![
                                    "command(cargo test)".to_owned(),
                                    "read_file(docs)".to_owned(),
                                ];
                                if with_allowed_tools {
                                    expected.push("command(git status)".to_owned());
                                    expected.push("read_file(/docs)".to_owned());
                                }
                                if routine_on {
                                    expected.extend(routine_rules.iter().cloned());
                                    // Saved file already holds `command(rimz agents)` and
                                    // `mcp(rimz_tools/*)`; deduplication keeps first occurrence.
                                    expected.push("mcp(rimz_tools/*)".to_owned());
                                }
                                expected.push(antigravity_write_rule(&team_run));
                                if store_exists {
                                    expected.push(antigravity_write_rule(&store));
                                }
                                expected.push(antigravity_write_rule(&state.root));
                                expected.push(antigravity_write_rule(&runtime.root));
                                expected.push(antigravity_write_rule(&runtime.shared_root));
                                let expected_refs: Vec<&str> =
                                    expected.iter().map(String::as_str).collect();
                                assert_eq!(allow, expected_refs, "{case}: {doc}");
                                if !routine_on {
                                    assert!(
                                        !allow.iter().any(|rule| {
                                            rule.starts_with("command(rimz ")
                                                || *rule == "mcp(rimz_tools/*)"
                                        }),
                                        "{case}: routine rules leaked while switch off: {allow:?}"
                                    );
                                }
                                assert!(
                                    !allow.iter().any(|rule| rule.contains(".rimz/team")),
                                    "{case}: link spelling must not appear: {allow:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(
            std::fs::read_to_string(&settings_file).unwrap(),
            *saved_json,
            "saved settings.json must never be written by launch compile ({switch_label})"
        );
    }

    // An unreadable or wrong-shaped saved file skips saved rules, still succeeds, and still emits
    // routine, notes, room-root, and served-MCP rules in one settings document.
    std::fs::write(&settings_file, r#"{"permissions":{"allow":"broken"}}"#).unwrap();
    let req = request("antigravity", action_with_args("launch", Vec::new()));
    let plan = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &req,
        cwd: &root,
        project_root: &root,
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: None,
        machine: &machine,
        accounts: &machine.accounts,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &ambient,
        agent_shell: None,
        hibernate: false,
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let argv = &plan.process().provider_argv;
    let docs: Vec<serde_json::Value> = argv
        .windows(2)
        .filter(|pair| pair[0] == "--settings")
        .map(|pair| serde_json::from_str(&pair[1]).unwrap())
        .collect();
    assert_eq!(docs.len(), 1, "{argv:?}");
    let mut expected_broken = routine_rules;
    expected_broken.extend([
        antigravity_write_rule(&team_run),
        antigravity_write_rule(&state.notes_store()),
        antigravity_write_rule(&state.root),
        antigravity_write_rule(&runtime.root),
        antigravity_write_rule(&runtime.shared_root),
        "mcp(rimz_tools/*)".to_owned(),
    ]);
    assert_eq!(
        docs[0]["permissions"]["allow"],
        serde_json::json!(expected_broken)
    );

    // A malformed passthrough `permissions` fails the launch naming the key.
    for bad in [
        r#"{"permissions":false}"#,
        r#"{"permissions":{"allow":null}}"#,
    ] {
        let req = request(
            "antigravity",
            action_with_args("launch", vec!["--settings".to_owned(), bad.to_owned()]),
        );
        let error = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &req,
            cwd: &root,
            project_root: &root,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective_on),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .err()
        .expect("malformed passthrough permissions must fail launch")
        .to_string();
        assert!(error.contains("permissions"), "{bad}: {error}");
    }
}

/// Every Antigravity launch in a linked worktree carries exactly one `read_file` rule for the
/// canonical common Git directory of the primary checkout, beside room-root, note-store, and
/// saved-allow rules, across fresh launch, resume, and restart at every isolation level, and
/// never emits a `write_file` rule at or under that directory; Claude's settings stay unchanged.
#[cfg(unix)]
#[test]
fn antigravity_grants_common_git_dir_read_rule_across_launch_resume_restart_and_isolations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    let rimz_home = root.join("rimz-home");
    let runtime_home = root.join("runtime-home");
    let plain = root.join("plain");
    let primary = root.join("repo");
    let primary_git = primary.join(".git");
    let admin = primary_git.join("worktrees/wt");
    let worktree = root.join("repo-worktrees/wt");
    for path in [
        &home,
        &rimz_home,
        &runtime_home,
        &plain,
        &primary_git.join("objects"),
        &primary_git.join("refs"),
        &admin,
        &worktree,
    ] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();

    let id = crate::WorkspaceId::from_project_root(&primary);
    let state = StatePaths::under(id.clone(), &rimz_home).unwrap();
    let runtime = RuntimePaths::under(id, &runtime_home).unwrap();
    let store = state.notes_store();
    std::fs::create_dir_all(&store).unwrap();

    let expected_read = antigravity_read_rule(&primary_git);
    let settings_file = home.join(".gemini/antigravity-cli/settings.json");
    std::fs::create_dir_all(settings_file.parent().unwrap()).unwrap();

    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([("HOME".into(), home.display().to_string())]);
    let routine_rules = antigravity_routine_rules();

    let restarted_agent = crate::testkit::agent_state(
        "antigravity",
        "wt-agent",
        jiff::Timestamp::from_second(1_700_000_000).unwrap(),
    );
    let restart_posture = crate::harness::resume::ResumePosture::default();
    let requests = [
        (
            "launch",
            request("antigravity", action_with_args("launch", Vec::new())),
        ),
        (
            "resume",
            request("antigravity", action_with_args("resume", Vec::new())),
        ),
        (
            "restart-resume",
            crate::launcher::swap::relaunch_request(
                &restarted_agent,
                &restart_posture,
                action_with_args("resume", Vec::new()),
                None,
                None,
            ),
        ),
        (
            "restart-fresh",
            crate::launcher::swap::relaunch_request(
                &restarted_agent,
                &restart_posture,
                action_with_args("launch", Vec::new()),
                None,
                None,
            ),
        ),
    ];

    for (saved_label, saved_allow) in [
        ("distinct-saved", vec!["command(cargo test)".to_owned()]),
        (
            "duplicate-saved",
            vec!["command(cargo test)".to_owned(), expected_read.clone()],
        ),
    ] {
        std::fs::write(
            &settings_file,
            serde_json::json!({
                "trustedWorkspaces": [primary],
                "permissions": {"allow": saved_allow}
            })
            .to_string(),
        )
        .unwrap();
        for (req_label, req) in &requests {
            for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
                let plan = compile(LaunchPlanInputs {
                    recorded_system_prompt_digest: None,
                    request: req,
                    cwd: &worktree,
                    project_root: &primary,
                    rimz_bin: Path::new("/bin/rimz"),
                    runtime: &runtime,
                    state: &state,
                    effective: None,
                    machine: &machine,
                    accounts: &machine.accounts,
                    isolation,
                    bwrap: isolation.is_scoped().then_some(Path::new("/bin/bwrap")),
                    agents: Ok(&crate::store::runtime::AuditRows::default()),
                    ambient_env: &ambient,
                    agent_shell: None,
                    hibernate: false,
                    host_mnt_ns: None,
                    host_relay: None,
                })
                .unwrap();
                let case = format!("{saved_label} {req_label} {isolation:?}");
                let argv = &plan.process().provider_argv;
                let docs: Vec<serde_json::Value> = argv
                    .windows(2)
                    .filter(|pair| pair[0] == "--settings")
                    .map(|pair| serde_json::from_str(&pair[1]).unwrap())
                    .collect();
                assert_eq!(docs.len(), 1, "{case}: {argv:?}");
                let allow: Vec<String> = docs[0]["permissions"]["allow"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{case}: missing permissions.allow in {}", docs[0]))
                    .iter()
                    .map(|entry| entry.as_str().unwrap().to_owned())
                    .collect();
                let mut expected = routine_rules.clone();
                expected.push("command(cargo test)".to_owned());
                if saved_label == "duplicate-saved" {
                    expected.push(expected_read.clone());
                }
                expected.extend([
                    antigravity_write_rule(&store),
                    antigravity_write_rule(&state.root),
                    antigravity_write_rule(&runtime.root),
                    antigravity_write_rule(&runtime.shared_root),
                ]);
                if saved_label != "duplicate-saved" {
                    expected.push(expected_read.clone());
                }
                expected.push("mcp(rimz_tools/*)".to_owned());
                assert_eq!(allow, expected, "{case}: {}", docs[0]);
                assert_eq!(
                    allow.iter().filter(|rule| *rule == &expected_read).count(),
                    1,
                    "{case}: expected exactly one common Git dir read rule in {allow:?}"
                );
                assert!(
                    !allow.iter().any(|rule| {
                        rule.strip_prefix("write_file(")
                            .and_then(|rest| rest.strip_suffix(')'))
                            .is_some_and(|target| Path::new(target).starts_with(&primary_git))
                    }),
                    "{case}: no write_file rule may target the common Git directory: {allow:?}"
                );
            }
        }
    }

    // Claude's compiled settings are identical between the linked worktree and a plain directory.
    let claude_req = request("claude", action_with_args("launch", Vec::new()));
    let compile_claude_settings = |cwd: &Path, isolation: Isolation| {
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &claude_req,
            cwd,
            project_root: &primary,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation,
            bwrap: isolation.is_scoped().then_some(Path::new("/bin/bwrap")),
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let argv = &plan.process().provider_argv;
        let docs: Vec<serde_json::Value> = argv
            .windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| serde_json::from_str(&pair[1]).unwrap())
            .collect();
        assert_eq!(docs.len(), 1, "claude {isolation:?}: {argv:?}");
        docs.into_iter().next().unwrap()
    };
    for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
        assert_eq!(
            compile_claude_settings(&worktree, isolation),
            compile_claude_settings(&plain, isolation),
            "claude settings must be unchanged in a linked worktree ({isolation:?})"
        );
    }
}

/// Every checkout root shape (submodule with `..` in `gitdir:`, separate Git directory, primary
/// checkout, symlinked linked worktree) receives its canonical common Git directory read rule
/// with no `write_file` rule on it, while subdirectories, stray `.git` directories, and missing
/// or non-Git metadata add no rule and still compile.
#[cfg(unix)]
#[test]
fn antigravity_grants_common_git_dir_read_rule_for_every_checkout_shape_and_skips_broken_metadata()
{
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    let rimz_home = root.join("rimz-home");
    let runtime_home = root.join("runtime-home");
    for path in [&home, &rimz_home, &runtime_home] {
        std::fs::create_dir_all(path).unwrap();
    }

    let init_common_git = |git_dir: &Path| {
        std::fs::create_dir_all(git_dir.join("objects")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs")).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    };

    // Primary checkout + subdirectory.
    let primary = root.join("primary");
    let primary_git = primary.join(".git");
    let primary_sub = primary.join("crates/app");
    init_common_git(&primary_git);
    std::fs::create_dir_all(&primary_sub).unwrap();

    // Submodule (relative `gitdir:` with `..`) + subdirectory.
    let submodule = primary.join("vendor/sub");
    let submodule_sub = submodule.join("src");
    let submodule_git = primary_git.join("modules/vendor/sub");
    std::fs::create_dir_all(&submodule_sub).unwrap();
    init_common_git(&submodule_git);
    std::fs::write(
        submodule.join(".git"),
        "gitdir: ../../.git/modules/vendor/sub\n",
    )
    .unwrap();

    // Separate Git directory.
    let separate = root.join("separate");
    let separate_git = root.join("git-dirs/separate.git");
    std::fs::create_dir_all(&separate).unwrap();
    init_common_git(&separate_git);
    std::fs::write(
        separate.join(".git"),
        format!("gitdir: {}\n", separate_git.display()),
    )
    .unwrap();

    // Symlinked linked worktree + subdirectory holding a stray non-Git `.git` directory.
    let admin = primary_git.join("worktrees/wt");
    let worktree = root.join("wt");
    let worktree_link = root.join("wt-link");
    let worktree_stray_git = worktree.join("nested");
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(worktree_stray_git.join(".git")).unwrap();
    std::fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(&worktree, &worktree_link).unwrap();

    // Broken metadata cases + plain non-checkout directory.
    let not_git = root.join("not-git");
    std::fs::create_dir_all(&not_git).unwrap();

    let admin_no_head = root.join("admin-no-head");
    let admin_no_head_dir = primary_git.join("worktrees/no-head");
    std::fs::create_dir_all(&admin_no_head).unwrap();
    std::fs::create_dir_all(&admin_no_head_dir).unwrap();
    std::fs::write(admin_no_head_dir.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        admin_no_head.join(".git"),
        format!("gitdir: {}\n", admin_no_head_dir.display()),
    )
    .unwrap();

    let head_only_common = root.join("head-only-common");
    std::fs::create_dir_all(&head_only_common).unwrap();
    std::fs::write(head_only_common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let common_head_only = root.join("common-head-only");
    let common_head_only_admin = root.join("common-head-only-admin");
    std::fs::create_dir_all(&common_head_only).unwrap();
    std::fs::create_dir_all(&common_head_only_admin).unwrap();
    std::fs::write(common_head_only_admin.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(
        common_head_only_admin.join("commondir"),
        format!("{}\n", head_only_common.display()),
    )
    .unwrap();
    std::fs::write(
        common_head_only.join(".git"),
        format!("gitdir: {}\n", common_head_only_admin.display()),
    )
    .unwrap();

    let gitfile_missing = root.join("gitfile-missing");
    std::fs::create_dir_all(&gitfile_missing).unwrap();
    std::fs::write(gitfile_missing.join(".git"), "gitdir: ../missing-dir\n").unwrap();

    let gitfile_non_git = root.join("gitfile-non-git");
    std::fs::create_dir_all(&gitfile_non_git).unwrap();
    std::fs::write(
        gitfile_non_git.join(".git"),
        format!("gitdir: {}\n", not_git.display()),
    )
    .unwrap();

    let commondir_missing = root.join("commondir-missing");
    let commondir_missing_admin = root.join("commondir-missing-admin");
    std::fs::create_dir_all(&commondir_missing).unwrap();
    std::fs::create_dir_all(&commondir_missing_admin).unwrap();
    std::fs::write(commondir_missing_admin.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(
        commondir_missing_admin.join("commondir"),
        "../missing-dir\n",
    )
    .unwrap();
    std::fs::write(
        commondir_missing.join(".git"),
        format!("gitdir: {}\n", commondir_missing_admin.display()),
    )
    .unwrap();

    let commondir_non_git = root.join("commondir-non-git");
    let commondir_non_git_admin = root.join("commondir-non-git-admin");
    std::fs::create_dir_all(&commondir_non_git).unwrap();
    std::fs::create_dir_all(&commondir_non_git_admin).unwrap();
    std::fs::write(commondir_non_git_admin.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(
        commondir_non_git_admin.join("commondir"),
        format!("{}\n", not_git.display()),
    )
    .unwrap();
    std::fs::write(
        commondir_non_git.join(".git"),
        format!("gitdir: {}\n", commondir_non_git_admin.display()),
    )
    .unwrap();

    let plain = root.join("plain");
    std::fs::create_dir_all(&plain).unwrap();

    let id = crate::WorkspaceId::from_project_root(&primary);
    let state = StatePaths::under(id.clone(), &rimz_home).unwrap();
    let runtime = RuntimePaths::under(id, &runtime_home).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([("HOME".into(), home.display().to_string())]);
    let req = request("antigravity", action_with_args("launch", Vec::new()));

    let cases: [(&str, &Path, Option<&Path>); 14] = [
        ("primary", &primary, Some(&primary_git)),
        ("primary-sub", &primary_sub, None),
        ("submodule", &submodule, Some(&submodule_git)),
        ("submodule-sub", &submodule_sub, None),
        ("separate-git-dir", &separate, Some(&separate_git)),
        ("symlinked-worktree", &worktree_link, Some(&primary_git)),
        ("stray-dot-git-in-worktree", &worktree_stray_git, None),
        ("admin-no-head", &admin_no_head, None),
        ("common-head-only", &common_head_only, None),
        ("gitfile-missing", &gitfile_missing, None),
        ("gitfile-non-git", &gitfile_non_git, None),
        ("commondir-missing", &commondir_missing, None),
        ("commondir-non-git", &commondir_non_git, None),
        ("plain", &plain, None),
    ];

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (label, cwd, expected_git) in cases {
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &req,
            cwd,
            project_root: &primary,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap_or_else(|err| panic!("{label}: launch must compile: {err}"));
        let argv = &plan.process().provider_argv;
        let docs: Vec<serde_json::Value> = argv
            .windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| serde_json::from_str(&pair[1]).unwrap())
            .collect();
        assert_eq!(docs.len(), 1, "{label}: {argv:?}");
        let allow: Vec<&str> = docs[0]["permissions"]["allow"]
            .as_array()
            .unwrap_or_else(|| panic!("{label}: missing permissions.allow in {}", docs[0]))
            .iter()
            .map(|entry| entry.as_str().unwrap())
            .collect();
        let read_rules: Vec<String> = allow
            .iter()
            .filter(|rule| rule.starts_with("read_file("))
            .map(|rule| (*rule).to_owned())
            .collect();
        let write_under_git = expected_git.is_some_and(|git| {
            allow.iter().any(|rule| {
                rule.strip_prefix("write_file(")
                    .and_then(|rest| rest.strip_suffix(')'))
                    .is_some_and(|target| Path::new(target).starts_with(git))
            })
        });
        actual.push((label, read_rules, write_under_git));
        expected.push((
            label,
            expected_git
                .map(|git| vec![antigravity_read_rule(git)])
                .unwrap_or_default(),
            false,
        ));
    }
    assert_eq!(actual, expected);
}

/// An empty-directory Antigravity launch receives no Git read rule at host, scoped, or sandbox
/// isolation, even when a repository encloses the empty-directory root or the home is symlinked.
#[cfg(unix)]
#[test]
fn antigravity_empty_directory_launch_adds_no_git_read_rule_under_enclosing_repo() {
    if std::env::var_os("RIMZ_TEST_ANTIGRAVITY_EMPTY_DIR_GIT").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let enclosing = root.join("enclosing");
        std::fs::create_dir_all(enclosing.join(".git/objects")).unwrap();
        std::fs::create_dir_all(enclosing.join(".git/refs")).unwrap();
        std::fs::write(enclosing.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let real_home = enclosing.join(".rimz");
        std::fs::create_dir_all(real_home.join("empty/room/agent")).unwrap();
        let link_home = root.join("rimz-link");
        std::os::unix::fs::symlink(&real_home, &link_home).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch_plan::tests::antigravity_empty_directory_launch_adds_no_git_read_rule_under_enclosing_repo",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &link_home)
            .env("RIMZ_TEST_ANTIGRAVITY_EMPTY_DIR_GIT", "1")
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

    let rimz_home = crate::disk::paths::rimz_home();
    let cwd_link = crate::disk::paths::empty_dir_root().join("room/agent");
    let cwd_real = cwd_link.canonicalize().unwrap();
    let enclosing_repo = rimz_home.canonicalize().unwrap();
    let enclosing_repo = enclosing_repo.parent().unwrap();
    assert_eq!(
        crate::worktree::common_git_dir(enclosing_repo),
        Some(enclosing_repo.join(".git")),
        "fixture repository enclosing the empty-dir root must resolve"
    );
    assert_eq!(
        crate::worktree::common_git_dir(&cwd_real),
        None,
        "empty-dir cwd holds no .git and must not resolve"
    );

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let runtime_home = dir.path().join("runtime");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&runtime_home).unwrap();
    let id = crate::WorkspaceId::from_project_root(&cwd_real);
    let state = StatePaths::under(id.clone(), &rimz_home).unwrap();
    let runtime = RuntimePaths::under(id, &runtime_home).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([("HOME".into(), home.display().to_string())]);
    let req = request("antigravity", action_with_args("launch", Vec::new()));

    let mut expected = antigravity_routine_rules();
    expected.extend([
        antigravity_write_rule(&state.root),
        antigravity_write_rule(&runtime.root),
        antigravity_write_rule(&runtime.shared_root),
        "mcp(rimz_tools/*)".to_owned(),
    ]);

    for (label, cwd) in [
        ("link", cwd_link.as_path()),
        ("canonical", cwd_real.as_path()),
    ] {
        for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
            let plan = compile(LaunchPlanInputs {
                recorded_system_prompt_digest: None,
                request: &req,
                cwd,
                project_root: &cwd_real,
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective: None,
                machine: &machine,
                accounts: &machine.accounts,
                isolation,
                bwrap: isolation.is_scoped().then_some(Path::new("/bin/bwrap")),
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &ambient,
                agent_shell: None,
                hibernate: false,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
            let argv = &plan.process().provider_argv;
            let docs: Vec<serde_json::Value> = argv
                .windows(2)
                .filter(|pair| pair[0] == "--settings")
                .map(|pair| serde_json::from_str(&pair[1]).unwrap())
                .collect();
            assert_eq!(docs.len(), 1, "{label} {isolation:?}: {argv:?}");
            let allow: Vec<String> = docs[0]["permissions"]["allow"]
                .as_array()
                .unwrap_or_else(|| {
                    panic!(
                        "{label} {isolation:?}: missing permissions.allow in {}",
                        docs[0]
                    )
                })
                .iter()
                .map(|entry| entry.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(
                allow, expected,
                "{label} {isolation:?}: empty-dir launch must add no Git read rule"
            );
        }
    }
}

#[test]
fn allowed_tools_warn_on_unsupported_kind_without_changing_argv() {
    let project = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    let ambient = BTreeMap::from([("HOME".into(), project.path().display().to_string())]);
    let compile_request = |request: &ExecRequest| {
        compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap()
    };
    let mut request = request("codex", action_with_args("launch", Vec::new()));
    let baseline = compile_request(&request);
    for rules in [Some(vec!["Read".parse().unwrap()]), Some(Vec::new()), None] {
        request.allowed_tools = rules;
        let plan = compile_request(&request);
        assert_eq!(
            plan.process().provider_argv,
            baseline.process().provider_argv
        );
        let warnings: Vec<_> = plan
            .warnings
            .iter()
            .map(ToString::to_string)
            .filter(|text| text.contains("allowed-tools"))
            .collect();
        if request
            .allowed_tools
            .as_ref()
            .is_some_and(|rules| !rules.is_empty())
        {
            assert_eq!(
                warnings,
                [
                    "codex has no per-launch permission rules; allowed-tools is not applied and the agent prompts as usual: remove allowed-tools from the definition or run it on claude"
                ]
            );
        } else {
            assert!(warnings.is_empty());
        }
    }
}

#[test]
fn host_settings_are_private_artifacts_written_only_on_apply() {
    use std::os::unix::fs::PermissionsExt;
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let workspace_id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), project.path()).unwrap();
    let state = StatePaths::under(workspace_id, project.path()).unwrap();
    let settings = project.path().join("settings.json");
    std::fs::write(
        &settings,
        r#"{"env":{"ANTHROPIC_API_KEY":"sk-secret-123"}}"#,
    )
    .unwrap();
    let mut request = ExecRequest::bare_launch(
        AgentKind::new_unchecked("claude"),
        vec![
            "--settings".into(),
            settings.display().to_string(),
            "--settings".into(),
            r#"{"fastMode":true}"#.into(),
        ],
    );
    request.skills = Some(Vec::new());
    let plan = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &request,
        cwd: project.path(),
        project_root: project.path(),
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: None,
        machine: &machine,
        accounts: &machine.accounts,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &BTreeMap::new(),
        agent_shell: None,
        hibernate: false,
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let process = plan.process();
    assert!(!process.provider_argv.join(" ").contains("sk-secret-123"));
    assert!(!process.argv.join(" ").contains("sk-secret-123"));
    assert!(!format!("{process:?}").contains("sk-secret-123"));
    let values: Vec<_> = process
        .provider_argv
        .windows(2)
        .filter(|pair| pair[0] == "--settings")
        .collect();
    assert_eq!(values.len(), 1);
    let path = Path::new(&values[0][1]);
    assert_eq!(path.parent(), Some(runtime.prompt_dir().as_path()));
    assert!(!path.exists());
    std::fs::create_dir_all(runtime.prompt_dir()).unwrap();
    std::fs::set_permissions(runtime.prompt_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
    apply(&plan).unwrap();
    let merged: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(merged["env"]["ANTHROPIC_API_KEY"], "sk-secret-123");
    assert!(merged["skillOverrides"].is_object());
    assert_eq!(merged["fastMode"], true);
    assert_eq!(merged["idleCompaction"], false);
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(runtime.prompt_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[test]
fn shared_lsp_configuration_reaches_child_reminders_without_a_live_server() {
    let machine: crate::config::MachineConfig = toml::from_str("[lsp.servers.rust]\ncommand = ['rust-analyzer']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']").unwrap();
    let project = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), config.path()).unwrap();
    for subagent in [false, true] {
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
        request.subagent = subagent;
        let (reminder, _) = reminders(&request, Some(&effective), None);
        assert!(reminder.lsp_configured);
        assert!(reminder.lsp_servers.is_empty());
    }
}

#[test]
fn broken_effective_config_skips_launch_reminder() {
    let project = tempfile::tempdir().expect("project");
    let config = tempfile::tempdir().expect("config");
    let project_config = project.path().join(".rimz");
    std::fs::create_dir_all(&project_config).expect("create project config dir");
    std::fs::write(
        project_config.join("config.toml"),
        "[lsp.servers.rust]\ncommand = [\"rust-analyzer\"]\n",
    )
    .expect("write project config");
    let report =
        crate::trust::grant_with_roots(project.path(), config.path()).expect("trust project");
    let record_path = std::fs::read_dir(&report.record_dir)
        .expect("read trust record dir")
        .map(|entry| entry.expect("trust record entry").path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("toml"))
        .expect("granted LSP trust record");
    std::fs::remove_file(&record_path).expect("remove trust record file");
    std::fs::create_dir(&record_path).expect("replace trust record with directory");
    let machine_config = crate::config::MachineConfig::default();
    assert!(
        crate::config::effective::load_with_roots(&machine_config, project.path(), config.path())
            .is_err()
    );
    let request = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );

    let reminders = exec_launch_reminders(&request, &machine_config, project.path(), config.path());
    assert!(reminders.subagent_catalog.is_none());
    assert!(reminders.team.is_none());
    assert!(reminders.model);
}

#[test]
fn profile_model_reminder_flag_reaches_launch_reminders() {
    let project = tempfile::tempdir().expect("project");
    let config = tempfile::tempdir().expect("config");
    let mut machine_config = crate::config::MachineConfig::default();
    for (name, agent, model_reminder) in [
        ("quiet", "claude", false),
        ("loud", "quiet", true),
        ("team-child", "claude", false),
    ] {
        machine_config.agents.profiles.0.insert(
            name.to_owned(),
            crate::config::Profile {
                empty_dir: None,
                variant: None,
                definition: None,
                kind_defaults: false,
                kind_base: false,
                built_in_base: false,
                base_native_wins: Vec::new(),
                tools: None,
                auto_compact_default: None,
                model_tier: None,
                tier_stamp: None,
                agent: agent.to_owned(),
                isolation: None,
                model_reminder: Some(model_reminder),
                keep_warm: None,
                headroom: None,
                idle_compact: None,
                smart_compact: None,
                description: None,
                subagents: None,
                mode: None,
                model: None,
                inherit_model: false,
                effort: None,
                fast: None,
                code_mode: None,
                budget: None,
                timeout: None,
                auto_compact: None,
                system_prompt_file: None,
                append_system_prompt_files: Vec::new(),
                skills: None,
                seat_consensus_skill: false,
                mcps: None,
                allowed_tools: None,
                env: Default::default(),
            },
        );
    }
    for (name, model_reminder) in [("quiet", true), ("child", false)] {
        machine_config.subagents.profiles.0.insert(
            name.to_owned(),
            crate::config::Profile {
                empty_dir: None,
                variant: None,
                definition: None,
                kind_defaults: false,
                kind_base: false,
                built_in_base: false,
                base_native_wins: Vec::new(),
                tools: None,
                auto_compact_default: None,
                model_tier: None,
                tier_stamp: None,
                agent: "claude".to_owned(),
                isolation: None,
                model_reminder: Some(model_reminder),
                keep_warm: None,
                headroom: None,
                idle_compact: None,
                smart_compact: None,
                description: None,
                subagents: None,
                mode: None,
                model: None,
                inherit_model: false,
                effort: None,
                fast: None,
                code_mode: None,
                budget: None,
                timeout: None,
                auto_compact: None,
                system_prompt_file: None,
                append_system_prompt_files: Vec::new(),
                skills: None,
                seat_consensus_skill: false,
                mcps: None,
                allowed_tools: None,
                env: Default::default(),
            },
        );
    }
    for (profile, subagent, recorded, expected) in [
        (Some("quiet"), false, false, false),
        (Some("loud"), false, false, true),
        (Some("quiet"), true, false, true),
        (Some("child"), true, false, false),
        (Some("team-child"), true, false, false),
        (None, false, false, true),
        (None, true, false, true),
        (Some("child"), false, true, false),
        (Some("quiet"), false, true, true),
    ] {
        let mut request = request(
            "claude",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        request.identity.params.profile = profile.map(str::to_owned);
        request.subagent = subagent;
        request.identity.params.profile_scope = recorded.then_some(ProfileScope::Subagents);
        let reminders =
            exec_launch_reminders(&request, &machine_config, project.path(), config.path());
        assert_eq!(
            reminders.model, expected,
            "{profile:?}, subagent={subagent}, recorded={recorded}"
        );
    }
}

#[test]
fn malformed_opencode_delegation_config_surfaces_as_a_launch_warning() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("opencode"), Vec::new());
    request.subagent = true;
    let mut actual = Vec::new();
    for raw in ["not JSON", "[]", r#"{"plugins":false}"#] {
        let ambient_env = BTreeMap::from([("OPENCODE_CONFIG_CONTENT".into(), raw.into())]);
        let plan = compile(LaunchPlanInputs {
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient_env,
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        actual.push(
            plan.warnings
                .iter()
                .filter(|warning| matches!(warning, LaunchPlanWarning::LaunchEnv(_)))
                .count(),
        );
    }
    assert_eq!(actual, [1, 1, 1]);
}

#[test]
fn malformed_opencode_cli_config_warns_on_every_launch_after_delegation_config() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let mut actual = Vec::new();
    for subagent in [false, true] {
        let mut request =
            ExecRequest::bare_launch(AgentKind::new_unchecked("opencode"), Vec::new());
        request.subagent = subagent;
        let mut ambient_env =
            BTreeMap::from([("OPENCODE_CLI_CONFIG_CONTENT".into(), "not JSON".into())]);
        if subagent {
            ambient_env.insert("OPENCODE_CONFIG_CONTENT".into(), "not JSON".into());
        }
        let plan = compile(LaunchPlanInputs {
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient_env,
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        actual.push(
            plan.warnings
                .iter()
                .filter(|warning| !matches!(warning, LaunchPlanWarning::DefaultReminders))
                .map(|warning| {
                    (
                        matches!(warning, LaunchPlanWarning::LaunchEnv(_)),
                        warning
                            .to_string()
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_owned(),
                    )
                })
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        actual,
        [
            vec![(true, "OPENCODE_CLI_CONFIG_CONTENT".to_owned())],
            vec![
                (true, "OPENCODE_CONFIG_CONTENT".to_owned()),
                (true, "OPENCODE_CLI_CONFIG_CONTENT".to_owned()),
            ],
        ]
    );
}

#[test]
fn resolves_team_for_launch_context_from_effective_config() {
    let project = tempfile::tempdir().expect("project");
    let config = tempfile::tempdir().expect("config");
    let mut machine_config = crate::config::MachineConfig::default();
    machine_config.subagents.profiles = toml::from_str("[explorer]\nagent = 'claude'\n").unwrap();
    machine_config.agents.teams.0.insert(
        "forge".to_owned(),
        crate::config::Team {
            keep_warm: None,
            roles: vec![
                crate::config::RoleBinding {
                    signals: Vec::new(),
                    owns: Vec::new(),
                    flip_compact: None,
                    idle_compact: None,
                    smart_compact: None,
                    keep_warm: None,
                    auto_compact: None,
                    role: "planner".to_owned(),
                    profile: "claude".to_owned(),
                    mode: None,
                    model: None,
                    effort: None,
                    fast: None,
                    budget: None,
                },
                crate::config::RoleBinding {
                    signals: Vec::new(),
                    owns: Vec::new(),
                    flip_compact: None,
                    idle_compact: None,
                    smart_compact: None,
                    keep_warm: None,
                    auto_compact: None,
                    role: "coder".to_owned(),
                    profile: "codex".to_owned(),
                    mode: None,
                    model: None,
                    effort: None,
                    fast: None,
                    budget: None,
                },
            ],
            leader: Some("planner".to_owned()),
            layout: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );
    let mut request = request(
        "codex",
        ExecAction::Resume {
            session_id: "session".to_owned(),
            extra_args: Vec::new(),
        },
    );
    request.identity.params = crate::agents::LaunchParams {
        team: Some("forge".to_owned()),
        role: Some("coder".to_owned()),
        profile: Some("forge.coder".to_owned()),
        channel: Some("feature".to_owned()),
        ..crate::agents::LaunchParams::default()
    };

    let reminders = exec_launch_reminders(&request, &machine_config, project.path(), config.path());
    assert!(matches!(
        reminders.subagent_catalog,
        Some(super::super::subagent_policy::SubagentCatalog::Available(ref profiles))
            if profiles.len() == 1 && profiles[0].name == "explorer"
    ));
    let team = reminders.team.expect("team");
    assert_eq!(team.team.leader.as_deref(), Some("planner"));
    assert_eq!(
        team.team
            .roles
            .iter()
            .map(|role| role.role.as_str())
            .collect::<Vec<_>>(),
        ["planner", "coder"]
    );
    // The effective team supplies the member identities, not model names.
    let context = crate::harness::launch_context::team_launch_context(
        &request.identity.params,
        request.identity.name.as_deref(),
        &request.action,
        &team,
        project.path(),
    )
    .expect("team context");
    assert!(crate::harness::launch_context::reminder(&context).contains(
        "Resumed session; your earlier context continues.\n\nMembers: @planner, @coder (you)."
    ));
}

#[test]
fn machine_teams_request_picks_machine_team_for_loop_automation() {
    let project = tempfile::tempdir().expect("project");
    let config = tempfile::tempdir().expect("config");
    std::fs::create_dir_all(config.path().join("agents")).unwrap();
    std::fs::write(
        config.path().join("agents/reviewer.md"),
        "---\ndescription: Reviewer\nharness: claude\n---\nReview.\n",
    )
    .unwrap();
    std::fs::create_dir_all(config.path().join("teams")).unwrap();
    std::fs::write(
        config.path().join("teams/forge.md"),
        "---\ndescription: Home forge\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [HomeStage]\n  - role: helper\n    profile: reviewer\n---\nHome forge.\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/forge.md"),
        "---\ndescription: Repo forge\nleader: repo_lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [RepoStage]\n  - role: repo_lead\n    profile: reviewer\n---\nRepo forge.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let machine_config = crate::config::MachineConfig::parse_text(
        &config.path().join("config.toml"),
        "",
        config.path(),
    )
    .unwrap();

    let mut request = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    request.identity.params = crate::agents::LaunchParams {
        team: Some("forge".to_owned()),
        role: Some("lead".to_owned()),
        profile: Some("reviewer".to_owned()),
        automation: Some(crate::agents::Automation::Loop),
        ..crate::agents::LaunchParams::default()
    };

    request.machine_teams = true;
    let machine_team =
        exec_launch_reminders(&request, &machine_config, project.path(), config.path())
            .team
            .expect("machine team");
    assert_eq!(machine_team.team.leader.as_deref(), Some("lead"));
    assert_eq!(machine_team.team.stages, ["HomeStage"]);

    request.machine_teams = false;
    let repo_team = exec_launch_reminders(&request, &machine_config, project.path(), config.path())
        .team
        .expect("repo team");
    assert_eq!(repo_team.team.leader.as_deref(), Some("repo_lead"));
    assert_eq!(repo_team.team.stages, ["RepoStage"]);
}

#[test]
fn omits_team_context_without_team_identity_and_catalog_for_children() {
    let project = tempfile::tempdir().expect("project");
    let config = tempfile::tempdir().expect("config");
    let machine_config = crate::config::MachineConfig::default();
    let request = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let reminders = exec_launch_reminders(&request, &machine_config, project.path(), config.path());
    assert!(reminders.subagent_catalog.is_some());
    assert!(reminders.team.is_none());
    assert!(reminders.model);

    let mut child = request;
    child.subagent = true;
    let reminders = exec_launch_reminders(&child, &machine_config, project.path(), config.path());
    assert!(reminders.subagent_catalog.is_none());
    assert!(reminders.team.is_none());
    assert!(reminders.model);
}

#[test]
fn materialized_prompt_replaces_raw_prompt_args_for_every_action() {
    let materialized = MaterializedSystemPrompt {
        args: vec![
            "--system-prompt-file".to_owned(),
            "/runtime/prompt/sys.composed.md".to_owned(),
        ],
        env: BTreeMap::new(),
        ..Default::default()
    };
    for action in ["launch", "resume", "fork"] {
        let mut request = request(
            "claude",
            action_with_args(
                action,
                vec![
                    "--system-prompt-file".to_owned(),
                    "/raw.md".to_owned(),
                    "--verbose".to_owned(),
                ],
            ),
        );
        apply_materialized_system_prompt(&mut request, &materialized);
        assert_eq!(
            request.action.extra_args(),
            [
                "--verbose",
                "--system-prompt-file",
                "/runtime/prompt/sys.composed.md"
            ],
            "{action}"
        );
    }

    let mut codex = request(
        "codex",
        action_with_args(
            "resume",
            vec![
                "-c".to_owned(),
                "model_instructions_file=/raw.md".to_owned(),
            ],
        ),
    );
    apply_materialized_system_prompt(
        &mut codex,
        &MaterializedSystemPrompt {
            args: vec![
                "-c".to_owned(),
                "model_instructions_file=/runtime/prompt/sys.composed.md".to_owned(),
            ],
            env: BTreeMap::new(),
            ..Default::default()
        },
    );
    assert_eq!(
        codex.action.extra_args(),
        [
            "-c",
            "model_instructions_file=/runtime/prompt/sys.composed.md"
        ]
    );

    let mut pi = request(
        "pi",
        action_with_args(
            "fork",
            vec!["--system-prompt".to_owned(), "raw text".to_owned()],
        ),
    );
    apply_materialized_system_prompt(
        &mut pi,
        &MaterializedSystemPrompt {
            args: vec![
                "--system-prompt".to_owned(),
                "base text\n\nfragment text\n".to_owned(),
            ],
            env: BTreeMap::new(),
            ..Default::default()
        },
    );
    assert_eq!(
        pi.action.extra_args(),
        ["--system-prompt", "base text\n\nfragment text\n"]
    );
}

#[test]
fn opencode_file_prompt_reaches_launch_and_resume_as_an_artifact_without_prompt_argv() {
    let project = tempfile::tempdir().unwrap();
    let base = project.path().join("base}.md");
    std::fs::write(&base, "base {env:HOME}\n").unwrap();
    // RimZ's MCP members ride the same value; `mcp_tests` pins them.
    let mut machine = crate::config::MachineConfig::default();
    machine.agents.rimz_mcp_server = false;
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for action in ["launch", "resume"] {
        for raw in [
            None,
            Some("not JSON"),
            Some(r#"{"agents":{"build":false}}"#),
        ] {
            let mut request = request("opencode", action_with_args(action, Vec::new()));
            request.system_prompt_file = Some(base.clone().into());
            request.subagent = true;
            let ambient_env = raw
                .map(|raw| BTreeMap::from([("OPENCODE_CONFIG_CONTENT".into(), raw.into())]))
                .unwrap_or_default();
            let result = compile(LaunchPlanInputs {
                request: &request,
                cwd: project.path(),
                project_root: project.path(),
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective: None,
                machine: &machine,
                accounts: &machine.accounts,
                isolation: Isolation::Host,
                bwrap: None,
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &ambient_env,
                agent_shell: None,
                hibernate: false,
                recorded_system_prompt_digest: Some("previous"),
                host_mnt_ns: None,
                host_relay: None,
            });
            let outcome = match result {
                Ok(plan) => {
                    let artifact = plan
                        .prompt
                        .artifact
                        .as_ref()
                        .expect("artifact for a lone file");
                    assert_eq!(artifact.parent(), Some(runtime.prompt_dir().as_path()));
                    assert_ne!(artifact, &base);
                    let config: serde_json::Value =
                        serde_json::from_str(&plan.process().env["OPENCODE_CONFIG_CONTENT"])
                            .unwrap();
                    let reference = format!("{{file:{}}}", artifact.display());
                    assert_eq!(
                        config,
                        serde_json::json!({
                            "agents":{"build":{"system":reference}},
                            "plugins":["-opencode.tool.subagent"],
                        })
                    );
                    let argv = if action == "launch" {
                        vec!["opencode", "--standalone"]
                    } else {
                        vec!["opencode", "--session", "session", "--standalone"]
                    };
                    assert_eq!(plan.process().provider_argv, argv);
                    assert!(plan.process().env.contains_key("RIMZ_LAUNCH_REMINDERS"));
                    apply(&plan).unwrap();
                    assert_eq!(
                        std::fs::read_to_string(artifact).unwrap(),
                        "base {env:HOME}\n"
                    );
                    Ok(plan
                        .warnings
                        .iter()
                        .filter(|warning| matches!(warning, LaunchPlanWarning::LaunchEnv(_)))
                        .count())
                }
                Err(error) => Err(error.to_string()),
            };
            actual.push(outcome);
            expected.push(Ok(usize::from(raw.is_some())));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn prompt_environment_reaches_qwen_without_entering_argv() {
    let project = tempfile::tempdir().expect("project");
    let base = project.path().join("base.md");
    let fragment = project.path().join("fragment.md");
    std::fs::write(&base, "base\n\n").unwrap();
    std::fs::write(&fragment, "fragment").unwrap();
    let machine = crate::config::MachineConfig::default();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .unwrap();
    for kind in ["qwen", "claude", "pi", "amp"] {
        let root = project.path().join(kind);
        let workspace_id = crate::WorkspaceId::from_project_root(&root);
        let runtime = RuntimePaths::under(workspace_id.clone(), &root).unwrap();
        let state = StatePaths::under(workspace_id, &root).unwrap();
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        request.identity.params.model = Some("test-model".to_owned());
        request.identity.name = Some("swift-otter".to_owned());
        if kind != "amp" {
            request.system_prompt_file = Some(base.clone().into());
            request.append_system_prompt_files = vec![fragment.clone().into()];
        }
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        assert!(!root.exists(), "{kind} compilation must not write");
        assert!(plan.sandbox.is_none());
        assert!(!plan.process().env.contains_key("SCCACHE_CLIENT_SIDE"));
        let unit = state.temp_unit_dir(Some("swift-otter"));
        assert_eq!(
            plan.process().env.get("TMPDIR").map(PathBuf::from),
            Some(unit.clone())
        );
        assert_eq!(
            plan.process().env.get("RIMZ_SHARED").map(PathBuf::from),
            Some(state.room_shared_dir.clone())
        );
        assert!(!plan.process().env.keys().any(|key| key.contains("SCRATCH")));
        let reminder = &plan.process().reminder;
        assert!(reminder.contains("<system_reminder>"));
        assert_eq!(
            plan.reminder_channel.is_some(),
            matches!(kind, "claude" | "qwen" | "pi")
        );
        if kind == "amp" {
            continue;
        }
        assert_eq!(plan.prompt.composed.as_deref(), Some("base\n\nfragment\n"));
        let artifact = plan.prompt.artifact.as_ref().unwrap();
        assert!(!artifact.exists());
        let process = plan.process();
        if kind == "qwen" {
            assert_eq!(
                process.env.get("QWEN_SYSTEM_MD"),
                artifact.to_str().map(str::to_owned).as_ref()
            );
            assert!(!process.provider_argv.iter().any(|arg| arg.contains("sys.")));
        }
        if kind == "claude" {
            assert!(
                process.provider_argv.windows(2).any(
                    |args| args[0] == "--system-prompt-file" && Path::new(&args[1]) == artifact
                )
            );
            assert!(
                process
                    .provider_argv
                    .windows(2)
                    .any(|args| args[0] == "--append-system-prompt" && &args[1] == reminder)
            );
        }
        apply(&plan).unwrap();
        assert_eq!(
            std::fs::read_to_string(artifact).unwrap(),
            plan.prompt.composed.as_deref().unwrap()
        );
        assert!(
            unit.is_dir() && state.room_shared_dir.is_dir(),
            "{kind}: host launches create their temp unit and the shared dir"
        );
    }
}

#[test]
fn minimax_composed_prompt_rides_inline_beside_the_reminder_without_an_artifact() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("base.md"), "file base").unwrap();
    std::fs::write(project.path().join("raw.md"), "raw file").unwrap();
    let text = |name: &str, text: &str| crate::config::PromptSource::Text {
        origin: project.path().join(format!("agents/{name}.md")),
        text: text.to_owned(),
    };
    let adapter = crate::agents::find_definition("minimax").unwrap();
    let machine = crate::config::MachineConfig::default();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (case, base, crafts, composed) in [
        (
            "body",
            text("minimax", "You are a MiniMax agent."),
            vec![text("mm", "Do careful work.")],
            "You are a MiniMax agent.\n\nDo careful work.\n",
        ),
        (
            "bodyless",
            text("minimax", "You are a MiniMax agent."),
            Vec::new(),
            "You are a MiniMax agent.",
        ),
        (
            "file",
            project.path().join("base.md").into(),
            Vec::new(),
            "file base",
        ),
    ] {
        let root = project.path().join(case);
        let id = crate::WorkspaceId::from_project_root(&root);
        let runtime = RuntimePaths::under(id.clone(), &root).unwrap();
        let state = StatePaths::under(id, &root).unwrap();
        let raw = [
            "--append-system-prompt-file",
            "raw.md",
            "--append-system-prompt=raw text",
        ];
        let mut request = request(
            "minimax",
            action_with_args("launch", raw.map(str::to_owned).to_vec()),
        );
        request.system_prompt_file = Some(base);
        request.append_system_prompt_files = crafts;
        let outcome = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .map(|plan| {
            let process = plan.process();
            let argv = &process.provider_argv;
            let slots: Vec<_> = argv
                .iter()
                .enumerate()
                .filter(|(_, arg)| arg.starts_with("--append-system-prompt"))
                .map(|(index, arg)| {
                    let value = argv
                        .get(index + 1)
                        .map(|value| value.replace(process.reminder.as_str(), "<reminder>"));
                    (arg.clone(), value)
                })
                .collect();
            let digest =
                configured_system_prompt_digest(adapter, &[], Some(composed), project.path())
                    .unwrap();
            (
                slots,
                plan.system_prompt_digest == digest,
                runtime.prompt_dir().exists(),
            )
        })
        .map_err(|error| error.to_string());
        actual.push((case, outcome));
        expected.push((
            case,
            Ok((
                vec![(
                    "--append-system-prompt".to_owned(),
                    Some(format!("{composed}\n\n<reminder>")),
                )],
                true,
                false,
            )),
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn env_reminder_compile_resolves_worktree_from_launch_cwd() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let created = crate::worktree::create(
        &repo,
        &crate::config::WorktreeConfig {
            dir: root.join("worktrees").display().to_string(),
            ..Default::default()
        },
        Some("demo"),
        None,
        None,
        false,
        crate::worktree::LaunchBase::Configured,
    )
    .unwrap();
    let cwd = &created.marker.worktree_path;
    let machine = crate::config::MachineConfig::default();
    let mut effective = crate::config::effective::load_with_roots(&machine, &root, &root).unwrap();
    let id = crate::WorkspaceId::from_project_root(&root);
    let runtime = RuntimePaths::under(id.clone(), &root).unwrap();
    let state = StatePaths::under(id, &root).unwrap();
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    for subagent in [false, true] {
        request.subagent = subagent;
        for enabled in [true, false] {
            effective.env_reminder = enabled;
            let plan = compile(LaunchPlanInputs {
                recorded_system_prompt_digest: None,
                request: &request,
                cwd,
                project_root: &root,
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective: Some(&effective),
                machine: &machine,
                accounts: &machine.accounts,
                isolation: Isolation::Host,
                bwrap: None,
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &BTreeMap::new(),
                agent_shell: None,
                hibernate: false,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
            let reminder = &plan.process().reminder;
            assert_eq!(
                reminder.contains(&format!(
                    "- cwd: {}\n- worktree: branched from main; primary checkout at {}",
                    cwd.display(),
                    repo.display()
                )),
                enabled
            );
            assert_eq!(reminder.contains("- worktree:"), enabled);
            assert!(plan.warnings.is_empty());
        }
    }
}

#[test]
fn env_reminder_compile_uses_launch_cwd_and_effective_switch_for_children_too() {
    let project = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let mut effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), project.path()).unwrap();
    let state = StatePaths::under(workspace_id, project.path()).unwrap();
    for subagent in [false, true] {
        for enabled in [false, true] {
            effective.env_reminder = enabled;
            for cwd in [project.path(), other.path()] {
                let mut request =
                    ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
                request.subagent = subagent;
                let plan = compile(LaunchPlanInputs {
                    recorded_system_prompt_digest: None,
                    request: &request,
                    cwd,
                    project_root: project.path(),
                    rimz_bin: Path::new("/bin/rimz"),
                    runtime: &runtime,
                    state: &state,
                    effective: Some(&effective),
                    machine: &machine,
                    accounts: &machine.accounts,
                    isolation: Isolation::Host,
                    bwrap: None,
                    agents: Ok(&crate::store::runtime::AuditRows::default()),
                    ambient_env: &BTreeMap::new(),
                    agent_shell: None,
                    hibernate: false,
                    host_mnt_ns: None,
                    host_relay: None,
                })
                .unwrap();
                assert_eq!(
                    plan.process()
                        .reminder
                        .contains(&format!("### Environment\n\n- cwd: {}", cwd.display())),
                    enabled
                );
                assert!(!plan.process().reminder.contains("git status"));
                assert!(plan.warnings.is_empty());
            }
        }
    }
}

#[test]
fn runtime_env_compile_stamps_the_switch_and_moves_the_listing_out_of_the_reminder() {
    use crate::harness::launch::ENV_RUNTIME_ENV;

    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let mut effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .unwrap();
    effective.teams.0.insert(
        "forge".to_owned(),
        toml::from_str(
            "leader = 'planner'\n[[roles]]\nrole = 'planner'\nprofile = 'claude'\nowns = ['Plan']",
        )
        .unwrap(),
    );
    let workspace_id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), project.path()).unwrap();
    let state = StatePaths::under(workspace_id, project.path()).unwrap();
    #[derive(Clone, Copy, Debug)]
    enum Hooks {
        Absent,
        Untrusted,
        Wired,
    }
    for (kind, flag, configured, hooks, runtime_env) in [
        ("claude", true, true, Hooks::Wired, true),
        ("codex", true, true, Hooks::Wired, true),
        ("claude", true, false, Hooks::Wired, true),
        ("claude", false, true, Hooks::Wired, false),
        ("droid", true, true, Hooks::Wired, false),
        ("claude", true, true, Hooks::Absent, false),
        ("codex", true, true, Hooks::Absent, false),
        ("codex", true, true, Hooks::Untrusted, false),
    ] {
        let home = tempfile::tempdir().unwrap();
        let ambient = BTreeMap::from(
            [
                (ENV_RUNTIME_ENV, "1".to_owned()),
                ("HOME", home.path().display().to_string()),
                ("CLAUDE_CONFIG_DIR", home.path().display().to_string()),
                ("CODEX_HOME", home.path().display().to_string()),
            ]
            .map(|(key, value)| (key.to_owned(), value)),
        );
        let adapter = crate::agents::find_definition(kind).unwrap();
        if !matches!(hooks, Hooks::Absent) {
            adapter.install_hooks(&ambient, Default::default()).unwrap();
        }
        if matches!(hooks, Hooks::Wired) && kind == "codex" {
            let config = home.path().join("config.toml");
            crate::agents::trust_hook_config_for_test(&config, &["Interrupt"]).unwrap();
        }
        effective.runtime_env = flag;
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        request.identity.params.team = Some("forge".to_owned());
        request.identity.params.role = Some("planner".to_owned());
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: configured.then_some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let process = plan.process();
        let case = format!("{kind} flag={flag} configured={configured} hooks={hooks:?}");
        assert_eq!(
            process.env.get(ENV_RUNTIME_ENV).map(String::as_str),
            runtime_env.then_some("1"),
            "{case}"
        );
        assert_eq!(
            process.unset.contains(ENV_RUNTIME_ENV),
            !runtime_env,
            "{case}"
        );
        assert_eq!(
            process.reminder.contains("$ ls .rimz/team/*.md"),
            configured && !runtime_env,
            "{case}: the listing is in the reminder or at prompt submit, never both"
        );
    }
}

/// A room whose `workspace.json` freezes `logins`, with the machine config
/// that declares those accounts.
fn room_with_accounts(
    root: &Path,
    accounts_toml: &str,
    logins: &[(&str, &str)],
) -> (crate::config::MachineConfig, StatePaths) {
    let machine = crate::config::MachineConfig {
        accounts: toml::from_str(accounts_toml).expect("accounts config"),
        ..crate::config::MachineConfig::default()
    };
    let workspace = crate::workspace::WorkspaceResolver::resolve(root, None).expect("workspace");
    let state = StatePaths::under(workspace.workspace_id.clone(), root).expect("state paths");
    state.ensure_dirs().expect("state dirs");
    let mut record = crate::workspace::record::WorkspaceRecord::from_resolved(&workspace);
    record.pins = logins
        .iter()
        .map(|(kind, name)| {
            (
                AgentKind::new_unchecked(*kind),
                name.parse().expect("login name"),
            )
        })
        .collect();
    crate::workspace::record::write(&state, &record).expect("write record");
    (machine, state)
}

#[test]
fn the_stamped_account_sets_the_provider_home_after_the_room_switches() {
    let project = tempfile::tempdir().expect("project");
    let home = project.path().join("claude-work");
    let (machine, state) = room_with_accounts(
        project.path(),
        &format!(
            "[claude.work]\nhome = {:?}\n[claude.personal]\nhome = {:?}",
            home.display().to_string(),
            project.path().join("personal").display().to_string()
        ),
        &[("claude", "personal")],
    );
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .expect("effective config");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(project.path()),
        project.path(),
    )
    .expect("runtime paths");
    for action in ["launch", "resume", "fork"] {
        let mut request = request("claude", action_with_args(action, Vec::new()));
        request.identity.params.login = Some("work".parse().unwrap());

        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .expect("compile");

        assert_eq!(plan.login.key().to_string(), "claude@work");
        assert_eq!(
            plan.process()
                .env
                .get("CLAUDE_CONFIG_DIR")
                .map(String::as_str),
            Some(home.to_string_lossy().as_ref())
        );
        assert_eq!(plan.process().env.get("CODEX_HOME"), None);
    }
}

#[test]
fn the_default_account_leaves_the_provider_home_to_the_provider() {
    let project = tempfile::tempdir().expect("project");
    let machine = crate::config::MachineConfig::default();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .expect("effective config");
    let workspace_id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), project.path()).expect("runtime");
    let state = StatePaths::under(workspace_id, project.path()).expect("state");

    for kind in ["claude", "codex"] {
        let request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .expect("compile");

        assert!(plan.login.is_default(), "{kind}");
        assert_eq!(plan.process().env.get("CLAUDE_CONFIG_DIR"), None);
        assert_eq!(plan.process().env.get("CODEX_HOME"), None);
        assert_eq!(
            plan.process().env.get(Isolation::ENV).map(String::as_str),
            Some("host"),
            "{kind}"
        );
    }
}

#[test]
fn default_launch_unsets_only_an_exported_declared_home() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig {
        accounts: toml::from_str("[claude.work]\nhome = '/srv/work'\n").unwrap(),
        ..Default::default()
    };
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), project.path()).unwrap();
    let state = StatePaths::under(workspace_id, project.path()).unwrap();
    for (exported, unset) in [("/srv/work", true), ("/srv/elsewhere", false)] {
        let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
        let ambient = BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), exported.to_owned())]);
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        assert_eq!(
            plan.process().unset.contains("CLAUDE_CONFIG_DIR"),
            unset,
            "{exported}"
        );
    }
}

#[test]
fn default_launch_keeps_a_trusted_project_home_over_an_exported_declared_one() {
    if std::env::var_os("RIMZ_TEST_PROJECT_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch_plan::tests::default_launch_keeps_a_trusted_project_home_over_an_exported_declared_one",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_TEST_PROJECT_HOME", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz")).unwrap();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        "[[agents]]\nname = \"claude\"\nenv = { CLAUDE_CONFIG_DIR = \"/srv/project\" }\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), &crate::disk::paths::rimz_home()).unwrap();
    let machine = crate::config::MachineConfig {
        accounts: toml::from_str("[claude.work]\nhome = '/srv/work'\n").unwrap(),
        ..Default::default()
    };
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), project.path()).unwrap();
    let state = StatePaths::under(workspace_id, project.path()).unwrap();
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let ambient = BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), "/srv/work".to_owned())]);
    let plan = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &request,
        cwd: project.path(),
        project_root: project.path(),
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: Some(&effective),
        machine: &machine,
        accounts: &machine.accounts,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &ambient,
        agent_shell: None,
        hibernate: false,
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    assert!(!plan.process().unset.contains("CLAUDE_CONFIG_DIR"));
    assert_eq!(
        plan.process()
            .env
            .get("CLAUDE_CONFIG_DIR")
            .map(String::as_str),
        Some("/srv/project")
    );
}

#[test]
fn a_stamped_account_the_config_no_longer_declares_fails_the_launch() {
    let project = tempfile::tempdir().expect("project");
    let (machine, state) = room_with_accounts(project.path(), "", &[("claude", "work")]);
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .expect("effective config");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(project.path()),
        project.path(),
    )
    .expect("runtime");
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.params.login = Some("work".parse().unwrap());

    let error = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &request,
        cwd: project.path(),
        project_root: project.path(),
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: Some(&effective),
        machine: &machine,
        accounts: &machine.accounts,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &BTreeMap::new(),
        agent_shell: None,
        hibernate: false,
        host_mnt_ns: None,
        host_relay: None,
    });

    let error = match error {
        Err(error) => error,
        Ok(_) => panic!("an undeclared account cannot launch"),
    };
    assert!(
        error.to_string().contains("rimz accounts add claude work"),
        "{error}"
    );
}

#[test]
fn the_scoped_view_binds_and_pins_the_stamped_account_home() {
    let project = tempfile::tempdir().expect("project");
    let home = project.path().join("codex-personal");
    std::fs::create_dir_all(&home).expect("account home");
    let (machine, state) = room_with_accounts(
        project.path(),
        &format!("[codex.personal]\nhome = {:?}", home.display().to_string()),
        &[("codex", "personal")],
    );
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .expect("effective config");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(project.path()),
        project.path(),
    )
    .expect("runtime paths");
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
    request.identity.params.login = Some("personal".parse().unwrap());

    for (cwd, expected) in [
        (project.path().to_path_buf(), project.path().to_path_buf()),
        (
            state.temp_unit_dir(None).join("clean"),
            PathBuf::from("/tmp/clean"),
        ),
    ] {
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: &cwd,
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Scoped,
            bwrap: Some(Path::new("/usr/bin/bwrap")),
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::from([(
                "HOME".to_owned(),
                project.path().display().to_string(),
            )]),
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .expect("compile cwd");
        assert_eq!(plan.cwd, cwd);
        assert!(
            plan.process()
                .argv
                .windows(2)
                .any(|pair| pair[0] == "--chdir" && Path::new(&pair[1]) == expected)
        );
    }

    let plan = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &request,
        cwd: project.path(),
        project_root: project.path(),
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: Some(&effective),
        machine: &machine,
        accounts: &machine.accounts,
        isolation: Isolation::Scoped,
        bwrap: Some(Path::new("/usr/bin/bwrap")),
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &BTreeMap::from([
            ("HOME".to_owned(), project.path().display().to_string()),
            ("SCCACHE_CLIENT_SIDE".to_owned(), "0".to_owned()),
            (
                crate::child_process::TEMP_ROOT_KEYS_ENV.to_owned(),
                "CLAUDE_CODE_TMPDIR".to_owned(),
            ),
        ]),
        agent_shell: None,
        hibernate: false,
        host_mnt_ns: None,
        host_relay: None,
    })
    .expect("compile");

    assert!(
        !plan
            .process()
            .argv
            .windows(2)
            .any(|pair| pair == ["--sandbox", "danger-full-access"])
    );
    assert_eq!(
        plan.process().env.get(Isolation::ENV).map(String::as_str),
        Some("scoped")
    );
    assert_eq!(
        plan.process().env.get("TMPDIR").map(String::as_str),
        Some("/tmp")
    );
    assert!(
        !plan
            .process()
            .env
            .contains_key(crate::child_process::USER_TMPDIR_ENV),
        "a mux child inside the view keeps /tmp"
    );
    assert!(
        plan.process().unset.contains("CLAUDE_CODE_TMPDIR"),
        "a parent's temp root stays unset after the sandbox pins"
    );
    assert_eq!(
        plan.process().env.get("RIMZ_SHARED").map(PathBuf::from),
        Some(state.room_shared_dir.clone())
    );
    assert_eq!(
        plan.process()
            .env
            .get("SCCACHE_CLIENT_SIDE")
            .map(String::as_str),
        Some("1"),
        "the view compiles client-side over an ambient opt-out"
    );
    let sandbox = plan.sandbox.as_ref().expect("sandbox plan");
    assert!(
        sandbox.plan.mounts.contains(&crate::sandbox::Mount::Bind {
            source: state.temp_unit_dir(None),
            target: "/tmp".into(),
        }),
        "a launch without a handle binds the unnamed unit"
    );
    assert!(
        sandbox.plan.mounts.iter().any(
            |mount| matches!(mount, crate::sandbox::Mount::Bind { source, .. } if source == &home)
        ),
        "the named account home is bind-mounted"
    );
    assert_eq!(
        sandbox.pins.get("CODEX_HOME"),
        Some(&crate::sandbox::EnvPin::Set(
            home.to_string_lossy().into_owned()
        ))
    );
}

#[test]
fn a_launch_saves_the_user_tmpdir_it_replaces() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let other_unit = state.temp_unit_dir(Some("otter")).display().to_string();
    let saved = |ambient: &[(&str, &str)]| {
        let ambient = ambient
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            agent_shell: None,
            hibernate: false,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        assert_eq!(
            plan.process().env.get("TMPDIR").map(PathBuf::from),
            Some(state.temp_unit_dir(None))
        );
        plan.process()
            .env
            .get(crate::child_process::USER_TMPDIR_ENV)
            .cloned()
    };
    let user = crate::child_process::USER_TMPDIR_ENV;

    assert_eq!(
        saved(&[("TMPDIR", "/var/folders/t")]).as_deref(),
        Some("/var/folders/t")
    );
    assert_eq!(saved(&[]).as_deref(), Some(""), "present and empty is none");
    assert_eq!(saved(&[("TMPDIR", "")]).as_deref(), Some(""));
    assert_eq!(
        saved(&[(user, "/var/folders/t"), ("TMPDIR", &other_unit)]).as_deref(),
        Some("/var/folders/t"),
        "a launch inside an agent's tree carries the user's value forward"
    );
    assert_eq!(
        saved(&[(user, ""), ("TMPDIR", &other_unit)]).as_deref(),
        Some("")
    );
}

#[test]
fn a_provider_temp_root_follows_tmpdir() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let keys = crate::child_process::TEMP_ROOT_KEYS_ENV;
    for (kind, ambient, listed, unset) in [
        ("claude", None, "CLAUDE_CODE_TMPDIR", &[][..]),
        ("codex", None, "", &[]),
        (
            "codex",
            Some("CLAUDE_CODE_TMPDIR"),
            "",
            &["CLAUDE_CODE_TMPDIR"],
        ),
        (
            "claude",
            Some("CLAUDE_CODE_TMPDIR X_TMPDIR"),
            "CLAUDE_CODE_TMPDIR",
            &["X_TMPDIR"],
        ),
    ] {
        let request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        let ambient = ambient
            .map(|list| BTreeMap::from([(keys.to_owned(), list.to_owned())]))
            .unwrap_or_default();
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            agent_shell: None,
            hibernate: false,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let env = &plan.process().env;
        assert!(!plan.process().reminder.contains("- workflow:"));
        let expected = (kind == "claude").then(|| env["TMPDIR"].clone());
        assert_eq!(env.get("CLAUDE_CODE_TMPDIR").cloned(), expected, "{kind}");
        assert_eq!(
            env.get(keys).map(String::as_str),
            Some(listed),
            "{kind} over {ambient:?}"
        );
        assert_eq!(
            plan.process()
                .unset
                .iter()
                .map(String::as_str)
                // Identity pins and launch switches have their own rules, not
                // temp-root policy.
                .filter(|key| {
                    !matches!(
                        *key,
                        "RIMZ_WORKFLOW_RUN"
                            | "RIMZ_WORKFLOW_DIR"
                            | "RIMZ_WORKFLOW_FILES"
                            | "RIMZ_WORKFLOW_SHARED"
                            | "RIMZ_WORKFLOW_STEP"
                            | "RIMZ_LAUNCH_FAST"
                            | "RIMZ_LAUNCH_AUTO_APPROVE"
                            | "RIMZ_LONG_CACHE_ENV"
                            | "RIMZ_CODE_MODE_ENV"
                            | "RIMZ_CODE_MODE_CONFIG"
                            | "RIMZ_PERMISSION_MODE_ENV"
                            | "RIMZ_MCP_SERVE"
                            | "RIMZ_MCP_CWD"
                    )
                        && *key != crate::harness::launch::ENV_RUNTIME_ENV
                        && *key != crate::harness::launch::ENV_SELF_COMPACT_TOOL
                        && *key != crate::harness::launch::ENV_AGENT_MODEL
                        && *key != crate::harness::launch::ENV_TEAM
                        && *key != crate::harness::launch::ENV_AGENT_ROLE
                        && *key != crate::harness::launch_reminders::ENV_DEFINITION_ENV_KEYS
                })
                .collect::<Vec<_>>(),
            unset,
            "{kind} over {ambient:?}"
        );
    }
}

#[test]
fn a_launched_child_shares_its_parent_unit_across_restart() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let mut parent =
        crate::testkit::agent_state("claude", "parent-session", jiff::Timestamp::UNIX_EPOCH);
    parent.name = Some("otter".to_owned());
    // The unit follows the durable parent stamp, not the `subagent` flag.
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.name = Some("fox".to_owned());
    request.identity.params.parent_agent_id = Some("parent-session".into());
    request.identity.params.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    request.identity.params.checkout = Some("/parent-checkout".to_owned());
    let empty_cwd = project.path().join("empty-agent");
    let ambient = BTreeMap::from([("XDG_RUNTIME_DIR".to_owned(), "/run/user/1000".to_owned())]);
    let compile_with = |agents: Result<&crate::store::runtime::AuditRows, &str>| {
        compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: &empty_cwd,
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            agent_shell: None,
            hibernate: false,
            isolation: Isolation::Host,
            bwrap: None,
            agents,
            ambient_env: &ambient,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap()
    };
    let parented = |plan: &LaunchPlan| {
        plan.warnings
            .iter()
            .any(|warning| warning.to_string().contains("parent-session"))
    };

    let parent_audit = crate::store::runtime::AuditRows::from(vec![parent.clone()]);
    let empty_audit = crate::store::runtime::AuditRows::default();
    let plan = compile_with(Ok(&parent_audit));
    assert_eq!(plan.cwd, empty_cwd);
    assert_eq!(
        plan.process()
            .env
            .get(crate::workspace::ENV_WORKTREE_PATH)
            .map(String::as_str),
        Some("/parent-checkout")
    );
    assert_eq!(
        plan.process().env.get("RIMZ_SHARED").map(PathBuf::from),
        Some(state.room_shared_dir.clone())
    );
    assert_eq!(
        plan.process().env.get("TMPDIR").map(PathBuf::from),
        Some(state.temp_unit_dir(Some("otter")))
    );
    assert!(
        plan.process()
            .reminder
            .contains("every temporary file you make. You share it with your caller;")
    );
    assert!(!parented(&plan));
    if cfg!(target_os = "linux") {
        assert_eq!(
            plan.process()
                .env
                .get("ZELLIJ_SOCKET_DIR")
                .map(String::as_str),
            Some("/run/user/1000/zellij"),
            "moving TMPDIR pins the socket base the wrapper resolved"
        );
    }

    let orphan = compile_with(Ok(&empty_audit));
    assert_eq!(
        orphan.process().env.get("TMPDIR").map(PathBuf::from),
        Some(state.temp_unit_dir(Some("fox")))
    );
    assert!(
        orphan
            .process()
            .reminder
            .contains("every temporary file you make. You share it with your caller;"),
        "a child is never told it has subagents"
    );
    assert!(parented(&orphan), "a lost parent row warns");
    let unread = compile_with(Err("snapshot unreadable"));
    let warning = unread
        .warnings
        .iter()
        .map(ToString::to_string)
        .find(|warning| warning.contains("parent-session"))
        .expect("an unread room warns");
    assert!(
        warning.contains("snapshot unreadable") && !warning.contains("has no row"),
        "{warning}"
    );
    assert_eq!(
        unread.process().env.get("TMPDIR").map(PathBuf::from),
        Some(state.temp_unit_dir(Some("fox")))
    );

    let mut child =
        crate::testkit::agent_state("claude", "child-session", jiff::Timestamp::UNIX_EPOCH);
    child.name = Some("fox".to_owned());
    child.parent_agent_id = Some("parent-session".into());
    assert_eq!(
        agent_temp_unit(&child, &parent_audit, &state),
        state.temp_unit_dir(Some("otter")),
        "agents show names the unit the launch used"
    );
}

#[test]
fn indexed_temp_owners_match_single_agent_selection() {
    let at = jiff::Timestamp::UNIX_EPOCH;
    let parent = |id: &str, name: Option<&str>, launch: &str, ended: bool| {
        let mut row = crate::testkit::agent_state("claude", id, at);
        row.name = name.map(str::to_owned);
        row.launch_id = Some(launch.into());
        row.ended_at = ended.then_some(at);
        row
    };
    let mut restarted = parent("restarted", Some("restart-owner"), "current-launch", false);
    restarted.prior_launch_ids = vec!["prior-launch".into()];
    let mut rows = vec![
        parent(
            "legacy-alias",
            Some("old-alias-owner"),
            "alias-launch",
            true,
        ),
        parent("alias-current", Some("alias-owner"), "alias-launch", false),
        parent(
            "prior-parent",
            Some("old-restart-owner"),
            "prior-launch",
            true,
        ),
        restarted,
        parent("many-ended", Some("ended-owner"), "many-launch", true),
        parent("many-live-a", Some("live-owner-a"), "many-launch", false),
        parent("many-live-b", Some("live-owner-b"), "many-launch", false),
        parent("nameless-parent", None, "nameless-launch", false),
    ];
    let cases = [
        ("alias-child", Some("legacy-alias")),
        ("prior-child", Some("prior-launch")),
        ("current-child", Some("current-launch")),
        ("many-child", Some("many-launch")),
        ("missing-child", Some("missing-parent")),
        ("unparented", None),
        ("nameless-child", Some("nameless-launch")),
    ];
    for (name, parent) in cases {
        let mut row = crate::testkit::agent_state("codex", name, at);
        row.name = Some(name.to_owned());
        row.parent_agent_id = parent.map(Into::into);
        row.parent_agent_kind = parent.map(|_| AgentKind::new_unchecked("claude"));
        rows.push(row);
    }
    let audit = crate::store::runtime::AuditRows::from(rows);
    let indexed = AgentTempOwners::new(audit.iter());
    for row in audit.iter() {
        assert_eq!(
            indexed.owner(row),
            agent_temp_owner(row, &audit),
            "owner of {}",
            row.agent_id
        );
    }
    for (name, expected) in [
        ("alias-child", Some("alias-owner")),
        ("prior-child", Some("restart-owner")),
        ("current-child", Some("restart-owner")),
        ("missing-child", Some("missing-child")),
        ("unparented", Some("unparented")),
        ("nameless-child", None),
    ] {
        let row = audit
            .iter()
            .find(|row| row.agent_id.as_str() == name)
            .unwrap();
        assert_eq!(indexed.owner(row), expected, "{name}");
    }
}

#[test]
fn a_shared_codex_account_points_its_databases_at_the_default_home_without_touching_either() {
    let project = tempfile::tempdir().expect("project");
    let work = project.path().join("codex-work");
    let solo = project.path().join("codex-solo");
    let native = project.path().join("home/.codex");
    for dir in [&work, &solo, &native] {
        std::fs::create_dir_all(dir).expect("home");
    }
    std::fs::write(native.join("config.toml"), "").expect("default config");
    let (machine, state) = room_with_accounts(
        project.path(),
        &format!(
            "[codex.work]\nhome = {:?}\n[codex.solo]\nhome = {:?}\nhistory = \"standalone\"",
            work.display().to_string(),
            solo.display().to_string()
        ),
        &[("codex", "work")],
    );
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .expect("effective config");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(project.path()),
        project.path(),
    )
    .expect("runtime paths");
    // The pane this launch starts from runs on the other account.
    let ambient = BTreeMap::from([
        (
            "HOME".to_owned(),
            project.path().join("home").display().to_string(),
        ),
        ("CODEX_HOME".to_owned(), solo.display().to_string()),
    ]);
    for (login, databases) in [("work", Some(&native)), ("solo", None)] {
        let mut request = request("codex", action_with_args("launch", Vec::new()));
        request.identity.params.login = Some(login.parse().unwrap());
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .expect("compile");
        assert_eq!(
            plan.process()
                .env
                .get("CODEX_SQLITE_HOME")
                .map(PathBuf::from),
            databases.cloned(),
            "{login}"
        );
    }
    for home in [&work, &solo] {
        assert_eq!(std::fs::read_dir(home).expect("home").count(), 0);
    }
}

fn host_request(kind: &str, action: ExecAction) -> ExecRequest {
    let mut request = request(kind, action);
    request.identity.params.isolation = Some(Isolation::Host);
    request
}

fn envelope(request: &ExecRequest, prompt_file: Option<&Path>) -> launch::ExecEnvelope {
    let mut wire = serde_json::to_value(request).unwrap();
    if let Some(path) = prompt_file {
        wire["prompt_file"] = path.display().to_string().into();
    }
    launch::decode_exec_envelope(request.kind.as_str(), None, &wire.to_string()).unwrap()
}

fn prepare(
    request: &ExecRequest,
    prompt_file: Option<&Path>,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
    room_agents: &dyn Fn() -> Result<Vec<crate::agents::AgentState>, String>,
) -> ExecPreparation {
    prepare_with(
        request,
        prompt_file,
        machine,
        effective,
        room_agents,
        &|| Ok(crate::store::runtime::AuditRows::default()),
    )
}

fn prepare_with(
    request: &ExecRequest,
    prompt_file: Option<&Path>,
    machine: &crate::config::MachineConfig,
    effective: Option<&LaunchAgents>,
    room_agents: &dyn Fn() -> Result<Vec<crate::agents::AgentState>, String>,
    audit_rows: &dyn Fn() -> Result<crate::store::runtime::AuditRows, String>,
) -> ExecPreparation {
    let root = tempfile::tempdir().unwrap();
    prepare_exec(
        envelope(request, prompt_file),
        root.path(),
        root.path(),
        Path::new("/bin/rimz"),
        machine,
        effective,
        room_agents,
        audit_rows,
        |_, _| Ok(None),
        None,
    )
}

#[test]
fn prepare_exec_routes_account_link_notices_and_preserves_maintenance_on_failure() {
    for quiet in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let named = root.path().join("named");
        let native = root.path().join(".claude");
        for home in [&named, &native] {
            std::fs::create_dir_all(home).unwrap();
            std::fs::write(home.join("settings.json"), "{}").unwrap();
            if quiet {
                std::fs::write(home.join("history.jsonl"), "history").unwrap();
            }
        }
        let machine: crate::config::MachineConfig = toml::from_str(&format!(
            "[accounts.claude.work]\nhome = '{}'\n",
            named.display()
        ))
        .unwrap();
        let mut request = host_request(
            "claude",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        request.identity.params.login = Some("work".parse().unwrap());
        request.system_prompt_file = Some(root.path().join("missing-prompt.txt").into());
        let ambient = BTreeMap::from([("HOME".into(), root.path().display().to_string())]);
        let prepared = prepare_exec(
            envelope(&request, None),
            root.path(),
            root.path(),
            Path::new("/bin/rimz"),
            &machine,
            None,
            &|| Ok(Vec::new()),
            &|| Ok(crate::store::runtime::AuditRows::default()),
            |_, login| crate::agents::account_links::reconcile(login, &ambient, &|| Some(0)),
            None,
        );
        assert_eq!(
            prepared.link_warnings.len(),
            1,
            "{:?}",
            prepared.link_warnings
        );
        assert!(prepared.link_warnings[0].contains("/settings.json "));
        assert!(prepared.outcome.is_err(), "later compilation must fail");
        assert_eq!(prepared.link_maintenance.is_some(), quiet);
        if quiet {
            let event = serde_json::to_value(prepared.link_maintenance.unwrap()).unwrap();
            assert_eq!(event["kind"], "account_links_maintained");
            assert_eq!(event["login"], "claude@work");
            assert_eq!(event["account_home"], named.display().to_string());
            assert_eq!(event["removed"], serde_json::json!([]));
            assert_eq!(event["set_aside"], serde_json::json!(["history.jsonl"]));
            assert_eq!(event["repeated"], serde_json::json!([]));
            let aside = PathBuf::from(event["aside_dir"].as_str().unwrap());
            assert_eq!(
                std::fs::read_to_string(aside.join("history.jsonl")).unwrap(),
                "history"
            );
        }
    }
}

#[test]
fn pi_resume_and_fork_restore_the_session_model_unless_overridden() {
    let machine: crate::config::MachineConfig =
        toml::from_str("[models.pi]\nsonnet = { id = 'pinned-model' }\n").unwrap();
    for action in ["resume", "fork"] {
        for override_model in [false, true] {
            for recorded in [false, true] {
                for typed in [false, true] {
                    let mut request = host_request(
                        "pi",
                        action_with_args(
                            action,
                            vec![
                                "--provider".into(),
                                "anthropic".into(),
                                "--model".into(),
                                "sonnet".into(),
                                "--model=raw-model".into(),
                                "--thinking".into(),
                                "high".into(),
                            ],
                        ),
                    );
                    request.identity.params.model = typed.then(|| "sonnet".into());
                    request.identity.params.record = recorded.then(|| {
                        Box::new(crate::agents::LaunchRecord {
                            model: Some("sonnet".into()),
                            ..Default::default()
                        })
                    });
                    request.identity.resume_model_override = override_model;
                    let prepared = prepare(&request, None, &machine, None, &|| Ok(Vec::new()));
                    let (plan, _) = prepared.outcome.expect("Pi session compiles");
                    let args = plan.request.action.extra_args();
                    let matcher = crate::agents::find_definition("pi")
                        .unwrap()
                        .spec()
                        .launch
                        .preset_arg_matcher(crate::agents::PresetField::Model)
                        .unwrap();
                    let models = matcher.occurrences(args);
                    let providers =
                        crate::agents::PresetArgMatcher::Flag(vec!["--provider".into()])
                            .occurrences(args);
                    assert_eq!(
                        providers.len(),
                        usize::from(override_model),
                        "{action} record={recorded} typed={typed}: {args:?}"
                    );
                    if override_model && typed {
                        assert_eq!(
                            models
                                .iter()
                                .map(|model| model.value.as_str())
                                .collect::<Vec<_>>(),
                            ["pinned-model"]
                        );
                    } else if override_model {
                        assert_eq!(
                            models
                                .iter()
                                .map(|model| model.value.as_str())
                                .collect::<Vec<_>>(),
                            ["sonnet", "raw-model"]
                        );
                    } else {
                        assert!(
                            models.is_empty(),
                            "{action} record={recorded} typed={typed}: {args:?}"
                        );
                        assert!(prepared.model_warnings.is_empty());
                    }
                    assert!(args.windows(2).any(|pair| pair == ["--thinking", "high"]));
                    assert_eq!(
                        plan.request
                            .identity
                            .params
                            .record
                            .as_deref()
                            .unwrap()
                            .model
                            .as_deref(),
                        (recorded || typed).then_some("sonnet")
                    );
                }
            }
        }
    }
}

#[test]
fn pi_session_restore_does_not_claim_the_requested_model_in_the_reminder() {
    let machine: crate::config::MachineConfig =
        toml::from_str("[models.pi]\nsonnet = { id = 'pinned-model' }\n").unwrap();
    let mut session = crate::testkit::agent_state("pi", "session", jiff::Timestamp::now());
    session.model = Some("observed-switch".into());
    for action in ["resume", "fork"] {
        for override_model in [false, true] {
            let mut request = host_request("pi", action_with_args(action, Vec::new()));
            request.identity.params.model = Some("sonnet".into());
            request.identity.resume_model_override = override_model;
            let prepared = prepare(&request, None, &machine, None, &|| {
                Ok(vec![session.clone()])
            });
            let (plan, _) = prepared.outcome.unwrap();
            let reminder = &plan.process().reminder;
            assert_eq!(
                reminder.contains("running on"),
                override_model,
                "{action} override={override_model}: {reminder}"
            );
        }
    }
}

#[test]
fn pi_session_restore_does_not_seed_the_requested_model_as_running() {
    let machine: crate::config::MachineConfig =
        toml::from_str("[models.pi]\nsonnet = { id = 'pinned-model' }\n").unwrap();
    let mut session = crate::testkit::agent_state("pi", "session", jiff::Timestamp::now());
    session.model = Some("observed-switch".into());
    for action in ["resume", "fork"] {
        for override_model in [false, true] {
            let mut request = host_request("pi", action_with_args(action, Vec::new()));
            request.identity.params.model = Some("sonnet".into());
            request.identity.resume_model_override = override_model;
            let prepared = prepare(&request, None, &machine, None, &|| {
                Ok(vec![session.clone()])
            });
            let (plan, _) = prepared.outcome.unwrap();
            assert_eq!(
                plan.process()
                    .env
                    .get(launch::ENV_AGENT_MODEL)
                    .map(String::as_str),
                override_model.then_some("pinned-model"),
                "{action} override={override_model}"
            );
            assert_eq!(
                plan.process().unset.contains(launch::ENV_AGENT_MODEL),
                !override_model,
                "{action} override={override_model}: inherited model must be cleared"
            );
        }
    }
}

#[test]
fn exec_scope_requires_cached_admission_even_when_explicitly_enabled() {
    let mut machine = crate::config::MachineConfig::default();
    machine.agents.hibernate.enabled = Some(true);
    let request = host_request("claude", action_with_args("launch", Vec::new()));
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    for available in [false, true] {
        if available {
            crate::disk::atomic::write_temp_then_rename_cache(
                &runtime.live_path("hibernate").join("admission.json"),
                &super::super::hibernate::Admission {
                    available,
                    reason: None,
                    unload_available: false,
                    unload_reason: None,
                },
            )
            .unwrap();
        }
        let prepared = prepare_exec(
            envelope(&request, None),
            root.path(),
            root.path(),
            Path::new("/bin/rimz"),
            &machine,
            None,
            &|| Ok(Vec::new()),
            &|| Ok(crate::store::runtime::AuditRows::default()),
            |_, _| Ok(None),
            None,
        );
        let (plan, _) = prepared.outcome.unwrap();
        assert_eq!(
            plan.process().argv[0] == "systemd-run",
            available && cfg!(target_os = "linux")
        );
    }
}

#[test]
fn fresh_exec_of_a_child_fork_judges_the_subagent_profile_definition() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig::default();
    machine
        .notices
        .failed_definitions
        .insert("worker".into(), [PathBuf::from("/tmp/worker.md")].into());
    machine
        .notices
        .definition_errors
        .push(crate::config::definitions::DefinitionErr {
            path: PathBuf::from("/tmp/worker.md"),
            message: "invalid frontmatter".into(),
            cause: crate::config::definitions::DefinitionCause::Invalid,
        });
    machine.subagents.profiles = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "codex"}
    }))
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, root.path(), &root.path().join("home"))
            .unwrap();
    let mut request = request(
        "codex",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    request.identity.params = crate::agents::LaunchParams {
        profile: Some("worker".into()),
        profile_scope: Some(ProfileScope::Subagents),
        ..Default::default()
    };
    assert_eq!(
        definition_failure(&request, &machine, Some(&effective)),
        None
    );
}

#[test]
fn mini_restart_gate_refuses_a_failed_kind_base() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/opencode.md"),
        "---\ndescription: Base\n---\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
    let mut request = request(
        "opencode",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    request.identity.params.profile = Some("opencode-mini".into());
    assert_eq!(
        definition_failure(&request, &machine, Some(&effective)),
        Some(machine.definition_failure_for("opencode").unwrap())
    );
}

#[test]
fn exec_refuses_only_fresh_launches_of_an_unshadowed_failed_profile() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig::default();
    let path = PathBuf::from("/tmp/.agents/agents/worker.md");
    machine
        .notices
        .failed_definitions
        .insert("worker".to_owned(), [path.clone()].into());
    machine
        .notices
        .definition_errors
        .push(crate::config::definitions::DefinitionErr {
            path,
            message: "invalid frontmatter".to_owned(),
            cause: crate::config::definitions::DefinitionCause::Invalid,
        });
    let request = |action| {
        let mut request = request("codex", action);
        request.identity.params.profile = Some("worker".to_owned());
        request
    };
    let launch = request(ExecAction::Launch {
        prompt: None,
        extra_args: Vec::new(),
    });
    let resume = request(ExecAction::Resume {
        session_id: "s".to_owned(),
        extra_args: Vec::new(),
    });
    let fork = request(ExecAction::Fork {
        session_id: "s".to_owned(),
        extra_args: Vec::new(),
    });
    let mut effective =
        crate::config::effective::load_with_roots(&machine, root.path(), &root.path().join("home"))
            .unwrap();

    let detail = "/tmp/.agents/agents/worker.md: invalid frontmatter";
    assert_eq!(
        definition_failure(&launch, &machine, Some(&effective)).as_deref(),
        Some(detail)
    );
    let refused = prepare(&launch, None, &machine, Some(&effective), &|| {
        panic!("the definition gate reads no room")
    })
    .outcome
    .err()
    .expect("a failed definition refuses a fresh launch");
    assert_eq!(refused.to_string(), detail);
    assert!(std::error::Error::source(&refused).is_none());
    assert!(definition_failure(&launch, &machine, None).is_some());
    assert_eq!(
        definition_failure(&resume, &machine, Some(&effective)),
        None
    );
    assert_eq!(definition_failure(&fork, &machine, Some(&effective)), None);

    let shadow: crate::config::Profile = toml::from_str("agent = 'claude'").unwrap();
    effective.profiles.0.insert("worker".to_owned(), shadow);
    assert_eq!(
        definition_failure(&launch, &machine, Some(&effective)),
        None
    );

    let path = PathBuf::from("/tmp/.agents/agents/amp.md");
    machine
        .notices
        .failed_definitions
        .insert("amp".into(), [path.clone()].into());
    machine
        .notices
        .definition_errors
        .push(crate::config::definitions::DefinitionErr {
            path,
            message: "invalid frontmatter".into(),
            cause: crate::config::definitions::DefinitionCause::Invalid,
        });
    let mut effective =
        crate::config::effective::load_with_roots(&machine, root.path(), &root.path().join("home"))
            .unwrap();
    let dependent: crate::config::Profile = toml::from_str("agent = 'amp'").unwrap();
    let safe: crate::config::Profile = toml::from_str("agent = 'codex'").unwrap();
    effective
        .profiles
        .0
        .insert("dependent".into(), dependent.clone());
    effective
        .subagent_profiles
        .0
        .insert("dependent".into(), safe.clone());
    let mut chained = launch.clone();
    chained.identity.params.profile = Some("dependent".into());
    let mut pick = chained.clone();
    pick.action = ExecAction::Pick {
        extra_args: Vec::new(),
    };
    let mut bare = chained.clone();
    bare.identity.params.profile = None;
    bare.identity.params.record = Some(Box::default());
    bare.kind = crate::ids::AgentKind::new_unchecked("amp");
    let mut overridden = chained.clone();
    overridden.identity.params.profile = None;
    overridden.identity.params.record = Some(Box::new(crate::agents::LaunchRecord {
        agent: Some("dependent".into()),
        ..Default::default()
    }));
    let mut actual: Vec<_> = [&chained, &pick, &bare]
        .map(|request| definition_failure(request, &machine, Some(&effective)))
        .into();
    // Legacy `record.agent` naming a profile on an unrelated kind is discarded under D6 rather
    // than blocking on that profile's failed harness base.
    assert_eq!(
        definition_failure(&overridden, &machine, Some(&effective)),
        None
    );
    for action in [resume.action.clone(), fork.action.clone()] {
        let mut continued = chained.clone();
        continued.action = action;
        assert_eq!(
            definition_failure(&continued, &machine, Some(&effective)),
            None
        );
    }
    let mut child = chained.clone();
    child.subagent = true;
    assert_eq!(definition_failure(&child, &machine, Some(&effective)), None);
    effective.profiles.0.insert("dependent".into(), safe);
    effective
        .subagent_profiles
        .0
        .insert("dependent".into(), dependent);
    assert_eq!(
        definition_failure(&chained, &machine, Some(&effective)),
        None
    );
    actual.push(definition_failure(&child, &machine, Some(&effective)));
    let mut seat = child.clone();
    seat.identity.params.role = Some("worker".into());
    assert_eq!(
        definition_failure(&seat, &machine, Some(&effective)),
        None,
        "a child with a role may be a team seat, whose profile resolves in [agents.profiles]"
    );
    let failing = effective.subagent_profiles.0["dependent"].clone();
    effective.profiles.0.insert("dependent".into(), failing);
    actual.push(definition_failure(&seat, &machine, Some(&effective)));
    effective.profiles.0.remove("dependent");
    actual.push(definition_failure(&seat, &machine, Some(&effective)));
    assert_eq!(actual, vec![machine.definition_failure_for("amp"); 6]);

    let mut legacy = bare;
    legacy.identity.params.record = None;
    for action in [launch.action, pick.action] {
        legacy.action = action;
        assert_eq!(
            definition_failure(&legacy, &machine, Some(&effective)),
            None,
            "a legacy bare row consumes no definitions, even when relaunched fresh"
        );
    }
}

#[test]
fn exec_preparation_reads_the_room_only_for_a_resume_or_a_child() {
    let machine = crate::config::MachineConfig::default();
    let runtime_reads = std::cell::Cell::new(0);
    let audit_reads = std::cell::Cell::new(0);
    let unreadable_runtime = || {
        runtime_reads.set(runtime_reads.get() + 1);
        Err("snapshot unreadable".to_owned())
    };
    let unreadable_audit = || {
        audit_reads.set(audit_reads.get() + 1);
        Err("audit unreadable".to_owned())
    };

    let fresh = host_request("codex", action_with_args("launch", Vec::new()));
    let prepared = prepare_with(
        &fresh,
        None,
        &machine,
        None,
        &|| panic!("a fresh launch reads no runtime room"),
        &|| panic!("a fresh launch reads no audit rows"),
    );
    let (plan, isolation) = prepared.outcome.expect("a fresh launch compiles");
    assert_eq!(isolation, Isolation::Host);
    assert!(
        plan.warnings
            .iter()
            .all(|warning| !matches!(warning, LaunchPlanWarning::ParentUnitUnread { .. }))
    );

    let mut peer = host_request("codex", action_with_args("launch", Vec::new()));
    peer.identity.params.launched_by = Some(Box::new(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "launcher-session".into(),
    }));
    prepare_with(
        &peer,
        None,
        &machine,
        None,
        &|| panic!("a peer launch reads no runtime room"),
        &|| panic!("a peer launch reads no audit rows"),
    )
    .outcome
    .expect("a peer launch compiles");

    let resume = host_request("codex", action_with_args("resume", Vec::new()));
    let prepared = prepare_with(&resume, None, &machine, None, &unreadable_runtime, &|| {
        panic!("a non-child resume reads no audit rows")
    });
    assert!(
        prepared.outcome.is_ok(),
        "an unread room never fails a resume"
    );
    assert_eq!((runtime_reads.get(), audit_reads.get()), (1, 0));

    let mut child = host_request("codex", action_with_args("launch", Vec::new()));
    child.identity.name = Some("fox".to_owned());
    child.identity.params.parent_agent_id = Some("parent-session".into());
    let prepared = prepare_with(
        &child,
        None,
        &machine,
        None,
        &|| panic!("a fresh child launch reads no runtime room"),
        &unreadable_audit,
    );
    let (plan, _) = prepared.outcome.expect("a child compiles without its room");
    assert_eq!((runtime_reads.get(), audit_reads.get()), (1, 1));
    assert!(plan.warnings.iter().any(|warning| matches!(
        warning,
        LaunchPlanWarning::ParentUnitUnread { error, .. } if error == "audit unreadable"
    )));

    let mut resumed_child = host_request("codex", action_with_args("resume", Vec::new()));
    resumed_child.identity.name = Some("fox".to_owned());
    resumed_child.identity.params.parent_agent_id = Some("parent-session".into());
    let prepared = prepare_with(
        &resumed_child,
        None,
        &machine,
        None,
        &unreadable_runtime,
        &unreadable_audit,
    );
    assert!(prepared.outcome.is_ok());
    assert_eq!((runtime_reads.get(), audit_reads.get()), (2, 2));
}

#[test]
fn exec_preparation_names_a_missing_launch_prompt() {
    let missing = tempfile::tempdir().unwrap().path().join("task.md");
    let launch = host_request("codex", action_with_args("launch", Vec::new()));
    let err = prepare(
        &launch,
        Some(&missing),
        &crate::config::MachineConfig::default(),
        None,
        &|| panic!("a fresh launch reads no room"),
    )
    .outcome
    .err()
    .expect("a missing prompt artifact fails the launch");
    assert_eq!(err.to_string(), "materializing launch prompt");
    assert!(matches!(
        std::error::Error::source(&err)
            .and_then(|source| source.downcast_ref::<launch::ExecWireErr>()),
        Some(launch::ExecWireErr::PromptRead { path, .. }) if *path == missing
    ));
}

#[test]
fn exec_preparation_returns_model_warnings_when_compile_fails() {
    let machine: crate::config::MachineConfig =
        toml::from_str("[models.claude]\nnova = { id = 'claude-nova-1' }").unwrap();
    let mut resume = host_request("claude", action_with_args("resume", Vec::new()));
    resume.identity.params.model = Some("nova".into());
    resume.system_prompt_file = Some(crate::config::PromptSource::File(
        tempfile::tempdir().unwrap().path().join("missing.md"),
    ));
    let prepared = prepare(&resume, None, &machine, None, &|| Ok(Vec::new()));
    assert!(
        prepared.outcome.is_err(),
        "the missing prompt fails compile"
    );
    assert!(
        prepared
            .model_warnings
            .iter()
            .any(|warning| warning.contains("has no recorded session model")),
        "{:?}",
        prepared.model_warnings
    );
}

fn compile_with_ambient(
    project: &Path,
    request: &ExecRequest,
    ambient: &BTreeMap<String, String>,
) -> Result<LaunchPlan, LaunchPlanErr> {
    let id = crate::WorkspaceId::from_project_root(project);
    let runtime = RuntimePaths::under(id.clone(), project).unwrap();
    let state = StatePaths::under(id, project).unwrap();
    let machine = crate::config::MachineConfig::default();
    compile(LaunchPlanInputs {
        request,
        cwd: project,
        project_root: project,
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: None,
        machine: &machine,
        accounts: &machine.accounts,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: ambient,
        agent_shell: None,
        hibernate: false,
        recorded_system_prompt_digest: None,
        host_mnt_ns: None,
        host_relay: None,
    })
}

#[test]
fn antigravity_fresh_launch_selects_an_agent_file_in_rimz_plugin() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let ambient = BTreeMap::from([("HOME".to_owned(), home.path().display().to_string())]);
    let profile_agent = || vec!["--agent".to_owned(), "mine".to_owned()];
    let prompted = |action: ExecAction, text: &str| {
        let mut request = request("antigravity", action);
        request.system_prompt_file = Some(crate::config::PromptSource::Text {
            origin: project.path().join("antigravity.md"),
            text: text.to_owned(),
        });
        request
    };
    let launch = |text: &str| {
        prompted(
            ExecAction::Launch {
                prompt: None,
                extra_args: profile_agent(),
            },
            text,
        )
    };
    let refusal = |request: &ExecRequest| {
        compile_with_ambient(project.path(), request, &ambient)
            .map(|_| ())
            .unwrap_err()
            .to_string()
    };

    let missing = refusal(&launch("Base.\n"));
    assert!(
        missing.contains("does not hold it")
            && missing.ends_with("run `rimz hooks install antigravity`"),
        "{missing}"
    );
    let manifest = home.path().join(".gemini/config/plugins/rimz/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(&manifest, r#"{"name":"rimz","author":"RimZ"}"#).unwrap();

    let plan = compile_with_ambient(project.path(), &launch("Base.\n"), &ambient).unwrap();
    let file = plan
        .agent_file
        .clone()
        .expect("a fresh launch plans an agent file");
    let agents = home.path().join(".gemini/config/plugins/rimz/agents");
    assert_eq!(file.path, agents.join(format!("{}.md", file.name)));
    assert!(file.name.starts_with("rimz-antigravity-"), "{}", file.name);
    let process = plan.process();
    let text = String::from_utf8(file.bytes.clone()).unwrap();
    assert!(
        text.starts_with(&format!(
            "---\nname: {}\ndescription: \"Written by RimZ for an antigravity launch\"\nmainAgent: true\nhidden: true\ntools: [",
            file.name
        )),
        "{text}"
    );
    assert!(!process.reminder.is_empty());
    assert!(
        text.ends_with(&format!("---\nBase.\n\n{}", process.reminder)),
        "{text}"
    );
    let agent_flags = process.provider_argv.iter().filter(|arg| *arg == "--agent");
    assert_eq!(agent_flags.count(), 1, "{:?}", process.provider_argv);
    assert!(
        process
            .provider_argv
            .ends_with(&["--agent".to_owned(), file.name.clone()]),
        "{:?}",
        process.provider_argv
    );
    assert!(!process.provider_argv.contains(&"mine".to_owned()));
    assert_eq!(plan.reminder_channel, Some(SystemTextChannel::AgentFile));
    assert!(!file.path.exists(), "compile writes nothing");
    apply(&plan).unwrap();
    assert_eq!(std::fs::read(&file.path).unwrap(), file.bytes);

    let again = compile_with_ambient(project.path(), &launch("Base.\n"), &ambient).unwrap();
    assert_eq!(again.agent_file.unwrap().name, file.name);
    let changed = compile_with_ambient(project.path(), &launch("Other.\n"), &ambient).unwrap();
    assert_ne!(changed.agent_file.unwrap().name, file.name);

    for (tools, line) in [
        (Vec::new(), "tools: []\n"),
        (
            vec!["Read".to_owned(), "Bash".to_owned(), "Bogus".to_owned()],
            "tools: [read_file, run_command]\n",
        ),
    ] {
        let mut request = launch("Base.\n");
        request.tools = Some(tools);
        let plan = compile_with_ambient(project.path(), &request, &ambient).unwrap();
        let bytes = plan.agent_file.unwrap().bytes;
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(line), "{text}");
    }

    // A subagent keeps native delegation off, so its file grants no subagent tool; a plain launch
    // with no catalog keeps them.
    for (subagent, kept) in [(false, true), (true, false)] {
        let mut request = launch("Base.\n");
        request.subagent = subagent;
        let plan = compile_with_ambient(project.path(), &request, &ambient).unwrap();
        let text = String::from_utf8(plan.agent_file.unwrap().bytes).unwrap();
        let tools = text
            .lines()
            .find(|line| line.starts_with("tools: "))
            .unwrap();
        for name in [
            "invoke_subagent",
            "define_subagent",
            "manage_subagents",
            "run_workflow",
        ] {
            assert_eq!(tools.contains(name), kept, "subagent={subagent}: {tools}");
        }
    }

    // agy has no picker or fork, so a resume is the one relaunch that reaches compile.
    let resume = ExecAction::Resume {
        session_id: "session".to_owned(),
        extra_args: profile_agent(),
    };
    let plan =
        compile_with_ambient(project.path(), &prompted(resume, "Base.\n"), &ambient).unwrap();
    assert!(plan.agent_file.is_none());
    assert!(
        !plan.process().provider_argv.contains(&"--agent".to_owned()),
        "{:?}",
        plan.process().provider_argv
    );
    assert_ne!(plan.reminder_channel, Some(SystemTextChannel::AgentFile));
    let agents_dir = home.path().join(".gemini/config/plugins/rimz/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let legacy_resume = agents_dir.join("rimz-legacy-000000000000.md");
    std::fs::write(
        &legacy_resume,
        "---\nname: rimz-legacy-000000000000\ndescription: \"Written by RimZ for an antigravity launch\"\nmainAgent: true\ntools: [read_file]\n---\nLegacy.\n",
    )
    .unwrap();
    apply(&plan).unwrap();
    assert!(
        std::fs::read_to_string(&legacy_resume)
            .unwrap()
            .contains("\nhidden: true\n"),
        "a resume launch that serves RimZ's MCP server must heal unhidden legacy agent files"
    );

    let bare = request(
        "antigravity",
        ExecAction::Launch {
            prompt: None,
            extra_args: profile_agent(),
        },
    );
    let plan = compile_with_ambient(project.path(), &bare, &ambient).unwrap();
    assert!(plan.agent_file.is_none());
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let mut allow = antigravity_routine_rules();
    allow.extend([
        antigravity_write_rule(&state.root),
        antigravity_write_rule(&runtime.root),
        antigravity_write_rule(&runtime.shared_root),
        "mcp(rimz_tools/*)".to_owned(),
    ]);
    assert_eq!(
        plan.process().provider_argv,
        [
            "agy",
            "--agent",
            "mine",
            "--settings",
            &serde_json::json!({
                "permissions": {
                    "allow": allow
                },
                "queuedMessages": "queue"
            })
            .to_string(),
        ]
    );

    let config = home.path().join(".gemini/config/config.json");
    std::fs::write(&config, r#"{"plugins":{"rimz":{"enabled":false}}}"#).unwrap();
    let disabled = refusal(&launch("Base.\n"));
    assert!(
        disabled.ends_with("run `agy plugin enable rimz`"),
        "{disabled}"
    );
    std::fs::remove_file(&config).unwrap();
    std::fs::write(&manifest, r#"{"name":"rimz","author":"someone else"}"#).unwrap();
    let foreign = refusal(&launch("Base.\n"));
    assert!(
        foreign.ends_with("run `rimz hooks install antigravity`"),
        "{foreign}"
    );
}

#[test]
fn actual_kind_base_governs_model_reminder_subagent_catalog_and_withholding() {
    use crate::agents::LaunchRecord;
    use crate::harness::subagent_policy::SubagentCatalog;
    use crate::mcp::catalog::Capability;

    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/antigravity.md",
            "---\ndescription: Antigravity base\nmodel-reminder: true\nsubagents: [other]\nkeep-warm: 1h\nidle-compact: 50k\ntools: [Read]\n---\nAntigravity.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\nmodel-reminder: false\nsubagents: [advisor]\nkeep-warm: 3h\nidle-compact: 90k\ntools: [Read]\n---\nCodex.",
        ),
        (
            "agents/pi.md",
            "---\ndescription: Pi base\nmodel-reminder: true\nsubagents: []\n---\nPi.",
        ),
        (
            "agents/mute.md",
            "---\ndescription: Mute\nharness: codex\nsubagents: []\n---\nMute.",
        ),
        (
            "agents/reviewer.md",
            "---\ndescription: Reviewer\nharness: antigravity\n---\nReviewer.",
        ),
        (
            "subagents/advisor.md",
            "---\ndescription: Advisor\nharness: antigravity\n---\nAdvisor.",
        ),
        (
            "subagents/other.md",
            "---\ndescription: Other\nharness: codex\n---\nOther.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let mut machine = crate::config::MachineConfig::default();
    machine.harness.cache_keepalive = true;
    machine.harness.keep_warm = crate::config::KeepWarm::Off;
    machine.harness.idle_compact = crate::config::IdleCompact::Off;
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    machine.subagents.profiles = definitions.subagent_profiles;
    let effective =
        crate::config::effective::load_with_roots(&machine, root.path(), &root.path().join("home"))
            .unwrap();

    let make = |kind: &str,
                profile: Option<&str>,
                legacy_agent: Option<&str>,
                subagent: bool,
                scope: Option<ProfileScope>| {
        let mut req = request(
            kind,
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        req.subagent = subagent;
        req.identity.params.profile = profile.map(str::to_owned);
        req.identity.params.profile_scope = scope;
        if let Some(base) = legacy_agent {
            req.identity.params.record = Some(Box::new(LaunchRecord {
                agent: Some(base.to_owned()),
                ..Default::default()
            }));
        }
        req
    };
    let catalog_summary = |catalog: Option<&SubagentCatalog>| match catalog {
        None => "none".to_owned(),
        Some(SubagentCatalog::NoneAllowed) => "none_allowed".to_owned(),
        Some(SubagentCatalog::Disabled) => "disabled".to_owned(),
        Some(SubagentCatalog::Available(specs)) => specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>()
            .join(","),
    };
    let check = |req: &ExecRequest| {
        let (rem, _) = reminders(req, Some(&effective), None);
        let denies_subagents = rem
            .denied_capabilities(req)
            .contains(&Capability::Subagents);
        (
            rem.model,
            catalog_summary(rem.subagent_catalog.as_ref()),
            denies_subagents,
            long_cache_requested(req, &machine, Some(&effective), None),
            idle_compact_covered(req, &machine, Some(&effective), None),
        )
    };
    let cases = [
        (
            "child advisor on codex reads codex base model-reminder",
            make(
                "codex",
                Some("advisor"),
                None,
                true,
                Some(ProfileScope::Subagents),
            ),
        ),
        (
            "direct reviewer on codex reads codex base",
            make("codex", Some("reviewer"), None, false, None),
        ),
        (
            "direct reviewer on codex ignores legacy record.agent",
            make("codex", Some("reviewer"), Some("mute"), false, None),
        ),
        (
            "direct reviewer on pi withholds rimz-subagents",
            make("pi", Some("reviewer"), None, false, None),
        ),
        (
            "bare codex reads codex base",
            make("codex", None, None, false, None),
        ),
        (
            "bare pi withholds rimz-subagents",
            make("pi", None, None, false, None),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, req)| (*label, check(req)))
        .collect();
    let expected = vec![
        (
            "child advisor on codex reads codex base model-reminder",
            (false, "none".into(), true, false, false),
        ),
        (
            "direct reviewer on codex reads codex base",
            (false, "advisor".into(), false, true, true),
        ),
        (
            "direct reviewer on codex ignores legacy record.agent",
            (false, "advisor".into(), false, true, true),
        ),
        (
            "direct reviewer on pi withholds rimz-subagents",
            (true, "none_allowed".into(), true, false, false),
        ),
        (
            "bare codex reads codex base",
            (false, "advisor".into(), false, true, true),
        ),
        (
            "bare pi withholds rimz-subagents",
            (true, "none_allowed".into(), true, false, false),
        ),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn unchanged_profile_reads_model_reminder_directly_and_changed_kind_uses_recorded_base() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join(".rimz")).unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (rel, content) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\ntools: [Read]\nmodel-reminder: true\n---\nClaude.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\ntools: [Read]\nmodel-reminder: false\n---\nCodex.",
        ),
        (
            "agents/reviewer.md",
            "---\ndescription: Reviewer\nharness: claude\ntools: [Read]\n---\nReviewer.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    std::fs::create_dir_all(project.join(".rimz/agents")).unwrap();
    std::fs::write(
        project.join(".rimz/agents/parent.md"),
        "---\ndescription: Parent\nharness: claude\nmodel-reminder: false\n---\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/agents/child.md"),
        "---\ndescription: Child\nextends: parent\n---\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&project, root.path()).unwrap();

    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let effective = crate::config::effective::load_with_roots(&machine, &project, root.path())
        .expect("effective config");
    let state = crate::StatePaths::for_project_root(&project).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();

    let check_model_reminder = |kind: &str, profile: &str| {
        let mut req = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        req.identity.params.profile = Some(profile.to_owned());
        req.identity.params.model = Some("opus".to_owned());
        let plan = compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &req,
            cwd: &project,
            project_root: &project,
            rimz_bin: Path::new("rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation: crate::config::Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let display = crate::config::display_profile_name(profile);
        plan.process()
            .reminder
            .contains(&format!("You are @{display}, running on"))
    };

    assert!(!check_model_reminder("claude", "~child"));
    assert!(!check_model_reminder("claude", "~parent"));
    // Unchanged Markdown reviewer on claude gets claude base's true; when moved to codex with no
    // override (e.g. via `--model`), it reads under codex's base (false), not claude's.
    assert!(check_model_reminder("claude", "reviewer"));
    assert!(!check_model_reminder("codex", "reviewer"));
}

#[test]
fn agent_tool_definition_ignores_lower_subagents_lists_across_all_readers() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\nsubagents: []\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/helper.md"),
        "---\ndescription: Helper\nharness: claude\ntools: [Read]\n---\nHelp.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/native.md"),
        "---\ndescription: Native agent\nharness: claude\ntools: [Read, Agent]\n---\nNative.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();

    for (label, harness_name) in [
        ("native --harness codex", Some("codex")),
        ("native --model astra (no --harness)", None),
    ] {
        assert_eq!(
            crate::harness::subagent_policy::allowed_specs(
                Some("native"),
                Some("codex"),
                ProfileScope::Agents,
                &machine.agents.profiles,
                &machine.subagents.profiles,
            ),
            None,
            "{label}: allowed_specs must not inherit codex.md's subagents: []"
        );
        let cat = crate::harness::subagent_policy::catalog(
            Some("native"),
            Some("codex"),
            ProfileScope::Agents,
            &machine.agents.profiles,
            &machine.subagents.profiles,
            |_| false,
            |_| false,
        );
        assert!(
            matches!(cat, crate::harness::subagent_policy::SubagentCatalog::Available(ref items) if items.iter().any(|p| p.name == "helper")),
            "{label}: catalog must stay Available with helper, got {cat:?}"
        );
        let mut req = request(
            "codex",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        req.identity.params.profile = Some("native".into());
        req.identity.params.record = Some(Box::new(crate::agents::LaunchRecord {
            harness: harness_name.map(str::to_owned),
            ..Default::default()
        }));
        let (rem, _) = reminders(&req, Some(&effective), None);
        assert!(
            !rem.denied_capabilities(&req)
                .contains(&crate::mcp::catalog::Capability::Subagents),
            "{label}: rimz-subagents capability must not be withheld"
        );
    }
}

#[test]
fn antigravity_shared_launch_binds_login_files_while_standalone_binds_the_directory() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let work = home.path().join("accounts/work");
    let solo = home.path().join("accounts/solo");
    let default_dir = home.path().join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&solo).unwrap();
    std::fs::write(work.join("antigravity-oauth-token"), "").unwrap();

    let machine: crate::config::MachineConfig = toml::from_str(&format!(
        "[accounts.antigravity.work]\nhome = '{}'\n\
         [accounts.antigravity.solo]\nhome = '{}'\nhistory = 'standalone'\n",
        work.display(),
        solo.display(),
    ))
    .unwrap();
    let ambient = BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();

    let compile_for = |login_name: Option<&str>,
                       isolation: Isolation,
                       bwrap: Option<&Path>,
                       project_dir: &Path,
                       runtime: &RuntimePaths,
                       state: &StatePaths| {
        let mut req = request(
            "antigravity",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        req.identity.params.login = login_name.map(|name| name.parse().unwrap());
        compile(LaunchPlanInputs {
            request: &req,
            cwd: project_dir,
            project_root: project_dir,
            rimz_bin: Path::new("/bin/rimz"),
            runtime,
            state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation,
            bwrap,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
    };

    let binds_in = |argv: &[String]| -> Vec<(String, String)> {
        argv.windows(3)
            .filter(|window| window[0] == "--bind")
            .map(|window| (window[1].clone(), window[2].clone()))
            .collect()
    };

    // Scoped shared launch with missing default_dir: compile is read-only,
    // binds token file only (never the account dir), pins LOGIN_HOME, unsets HOME_ENV.
    let plan = compile_for(
        Some("work"),
        Isolation::Scoped,
        Some(Path::new("/usr/bin/bwrap")),
        project.path(),
        &runtime,
        &state,
    )
    .unwrap();
    assert!(plan.account_view.is_none());
    let scoped_ssh_copy = plan
        .sandbox
        .as_ref()
        .unwrap()
        .copies
        .iter()
        .find(|copy| copy.source == Path::new("/etc/ssh/ssh_config"));
    assert!(!default_dir.exists(), "compile must stay read-only");
    let token_bind = (
        work.join("antigravity-oauth-token").display().to_string(),
        default_dir
            .join("antigravity-oauth-token")
            .display()
            .to_string(),
    );
    let id_bind = (
        work.join("installation_id").display().to_string(),
        default_dir.join("installation_id").display().to_string(),
    );
    let dir_bind = (
        work.display().to_string(),
        default_dir.display().to_string(),
    );
    let scoped_binds = binds_in(&plan.process().argv);
    assert!(scoped_binds.contains(&token_bind), "{scoped_binds:?}");
    assert!(!scoped_binds.contains(&id_bind), "{scoped_binds:?}");
    assert!(!scoped_binds.contains(&dir_bind), "{scoped_binds:?}");
    let pins = &plan.sandbox.as_ref().unwrap().pins;
    assert_eq!(
        pins.get("RIMZ_ANTIGRAVITY_LOGIN_HOME"),
        Some(&sandbox::EnvPin::Set(work.display().to_string()))
    );
    assert_eq!(
        pins.get("RIMZ_ANTIGRAVITY_HOME"),
        Some(&sandbox::EnvPin::Unset)
    );
    assert_eq!(
        plan.process()
            .env
            .get("RIMZ_ANTIGRAVITY_LOGIN_HOME")
            .map(String::as_str),
        Some(work.to_str().unwrap())
    );
    assert!(!plan.process().env.contains_key("RIMZ_ANTIGRAVITY_HOME"));

    // compile creates nothing (read-only for `rimz agents explain`), while apply creates the
    // missing default directory and its 0600 token target so bwrap never leaves a 0444 file.
    assert!(!default_dir.exists());
    apply(&plan).unwrap();
    let applied_meta = std::fs::symlink_metadata(default_dir.join("antigravity-oauth-token"))
        .expect("apply creates missing default token target at 0600");
    assert!(applied_meta.is_file());
    assert_eq!(applied_meta.len(), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(applied_meta.permissions().mode() & 0o777, 0o600);
    }

    // installation_id is bound only when both sides hold one.
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::write(work.join("installation_id"), "work-id").unwrap();
    let only_acct = compile_for(
        Some("work"),
        Isolation::Scoped,
        Some(Path::new("/usr/bin/bwrap")),
        project.path(),
        &runtime,
        &state,
    )
    .unwrap();
    assert!(!binds_in(&only_acct.process().argv).contains(&id_bind));

    std::fs::write(default_dir.join("installation_id"), "default-id").unwrap();
    let both = compile_for(
        Some("work"),
        Isolation::Scoped,
        Some(Path::new("/usr/bin/bwrap")),
        project.path(),
        &runtime,
        &state,
    )
    .unwrap();
    let both_binds = binds_in(&both.process().argv);
    assert!(both_binds.contains(&token_bind), "{both_binds:?}");
    assert!(both_binds.contains(&id_bind), "{both_binds:?}");
    assert!(!both_binds.contains(&dir_bind), "{both_binds:?}");

    // Standalone launch still binds the directory, never the individual login files.
    let solo_plan = compile_for(
        Some("solo"),
        Isolation::Scoped,
        Some(Path::new("/usr/bin/bwrap")),
        project.path(),
        &runtime,
        &state,
    )
    .unwrap();
    assert!(solo_plan.account_view.is_none());
    let solo_binds = binds_in(&solo_plan.process().argv);
    assert!(
        solo_binds.contains(&(
            solo.display().to_string(),
            default_dir.display().to_string()
        )),
        "{solo_binds:?}"
    );
    assert!(
        !solo_binds.contains(&(
            solo.join("antigravity-oauth-token").display().to_string(),
            default_dir
                .join("antigravity-oauth-token")
                .display()
                .to_string(),
        )),
        "{solo_binds:?}"
    );

    // Account-only branch (Host and Sandbox isolation, bwrap: None) carries account_view
    // beside sandbox: None, renders only the view's mounts with the SSH mirror last when
    // the host config has a readable Include graph, and writes the planned copy in apply.
    let mount_args = |argv: &[String]| -> Vec<String> {
        let start = argv
            .iter()
            .position(|arg| arg == "--die-with-parent")
            .expect("bwrap argv has --die-with-parent")
            + 1;
        let end = argv
            .iter()
            .position(|arg| arg == "--chdir")
            .expect("bwrap argv has --chdir");
        argv[start..end].to_vec()
    };
    if let Ok(Some(bwrap_path)) = sandbox::preflight(Isolation::Scoped) {
        let mut results = Vec::new();
        for isolation in [Isolation::Host, Isolation::Sandbox] {
            for (login_name, shared) in [("work", true), ("solo", false)] {
                let case_project = tempfile::tempdir().unwrap();
                let case_id = crate::WorkspaceId::from_project_root(case_project.path());
                let case_runtime =
                    RuntimePaths::under(case_id.clone(), case_project.path()).unwrap();
                let case_state = StatePaths::under(case_id, case_project.path()).unwrap();
                let compiled = compile_for(
                    Some(login_name),
                    isolation,
                    None,
                    case_project.path(),
                    &case_runtime,
                    &case_state,
                )
                .unwrap();

                assert!(compiled.sandbox.is_none(), "{isolation} {login_name}");
                assert_eq!(
                    compiled.process().env[Isolation::ENV],
                    isolation.to_string()
                );
                assert_eq!(
                    compiled
                        .process()
                        .provider_argv
                        .iter()
                        .any(|arg| arg == "--sandbox"),
                    isolation == Isolation::Sandbox,
                    "{isolation} {login_name}: {:?}",
                    compiled.process().provider_argv
                );

                let view = compiled
                    .account_view
                    .as_ref()
                    .expect("named Antigravity launch at host/sandbox must carry account_view");
                let expected_argv =
                    sandbox::bwrap_argv(&bwrap_path, &view.plan, case_project.path(), &[]);
                let actual_mounts = mount_args(&compiled.process().argv);
                assert_eq!(
                    actual_mounts,
                    mount_args(&expected_argv),
                    "{isolation} {login_name}: argv mounts must match account_view.plan"
                );
                let expected_account_mounts = if shared {
                    vec![
                        sandbox::Mount::Bind {
                            source: work.join("antigravity-oauth-token"),
                            target: default_dir.join("antigravity-oauth-token"),
                        },
                        sandbox::Mount::Bind {
                            source: work.join("installation_id"),
                            target: default_dir.join("installation_id"),
                        },
                    ]
                } else {
                    vec![sandbox::Mount::Bind {
                        source: solo.clone(),
                        target: default_dir.clone(),
                    }]
                };
                assert!(
                    view.plan.mounts.starts_with(&expected_account_mounts),
                    "{isolation} {login_name}: {:?}",
                    view.plan.mounts
                );
                assert!(
                    !case_state.ssh_config_copies_dir.exists(),
                    "{isolation} {login_name}: compile must not write ssh_config_copies_dir"
                );

                let has_copy = view.ssh_config_copy.is_some();
                let applied_copy_exists = if let Some(copy) = &view.ssh_config_copy {
                    let expected_target = Path::new("/etc/ssh/ssh_config").canonicalize().unwrap();
                    let Some(sandbox::Mount::RoBind { source, target }) = view.plan.mounts.last()
                    else {
                        panic!(
                            "{isolation} {login_name}: mirror must be last mount: {:?}",
                            view.plan.mounts
                        );
                    };
                    assert_eq!(view.plan.mounts.len(), expected_account_mounts.len() + 1);
                    assert_eq!(source.parent(), Some(copy.target.as_path()));
                    assert_eq!(target, &expected_target);
                    assert_eq!(
                        &actual_mounts[actual_mounts.len() - 3..],
                        [
                            "--ro-bind".to_owned(),
                            source.display().to_string(),
                            target.display().to_string(),
                        ],
                        "{isolation} {login_name}: mirror must be last mount before --chdir"
                    );
                    apply(&compiled).unwrap();
                    copy.target.is_dir()
                } else {
                    assert_eq!(view.plan.mounts.len(), expected_account_mounts.len());
                    apply(&compiled).unwrap();
                    false
                };
                results.push((isolation, login_name, has_copy, applied_copy_exists));
            }
        }
        let expected_mirror = scoped_ssh_copy.is_some();
        let expected_results: Vec<_> = [Isolation::Host, Isolation::Sandbox]
            .into_iter()
            .flat_map(|isolation| {
                [("work", isolation), ("solo", isolation)].into_iter().map(
                    move |(login_name, iso)| (iso, login_name, expected_mirror, expected_mirror),
                )
            })
            .collect();
        assert_eq!(results, expected_results);
    }

    // Default Antigravity launch at host carries neither sandbox nor account_view.
    let default_host = compile_for(
        None,
        Isolation::Host,
        None,
        project.path(),
        &runtime,
        &state,
    )
    .unwrap();
    assert!(default_host.sandbox.is_none());
    assert!(default_host.account_view.is_none());
}

#[test]
fn prepare_exec_reconciles_shared_antigravity_and_refuses_placeholder_failure() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let root = tempfile::tempdir().unwrap();
    let named = root.path().join("accounts/work");
    let default_dir = root.path().join(".gemini/antigravity-cli");
    let default_token = default_dir.join("antigravity-oauth-token");
    std::fs::create_dir_all(named.join("conversations")).unwrap();
    std::fs::write(named.join("conversations/old.db"), "old").unwrap();
    std::fs::write(named.join("antigravity-oauth-token"), "{\"id\":1}").unwrap();
    let machine: crate::config::MachineConfig = toml::from_str(&format!(
        "[accounts.antigravity.work]\nhome = '{}'\n",
        named.display()
    ))
    .unwrap();
    let mut req = host_request(
        "antigravity",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    req.identity.params.login = Some("work".parse().unwrap());
    let ambient = BTreeMap::from([("HOME".into(), root.path().display().to_string())]);
    assert!(!default_dir.exists());
    // Reconcile sets aside standalone conversations and creates no links; default dir
    // stays untouched during reconcile, and prepare_exec_in creates it and its 0600
    // token destination before launch.
    let prepared = prepare_exec_in(
        envelope(&req, None),
        root.path(),
        root.path(),
        Path::new("/bin/rimz"),
        &machine,
        None,
        &|| Ok(Vec::new()),
        &|| Ok(crate::store::runtime::AuditRows::default()),
        |_, login| {
            let report = crate::agents::account_links::reconcile(login, &ambient, &|| Some(0))?;
            assert!(
                !default_dir.exists(),
                "reconcile must leave default dir untouched"
            );
            Ok(report)
        },
        &ambient,
        None,
        None,
    );
    assert!(
        default_dir.is_dir(),
        "prepare_exec_in must create missing default directory"
    );
    let token_meta = std::fs::symlink_metadata(&default_token)
        .expect("prepare_exec_in must create missing default token at 0600");
    assert!(token_meta.is_file());
    assert_eq!(token_meta.len(), 0);
    assert_eq!(token_meta.permissions().mode() & 0o777, 0o600);
    assert!(
        !named.join("conversations").exists(),
        "conversations should be set aside"
    );
    assert!(named.join(".rimz-aside").is_dir());
    assert!(
        !default_dir.join("conversations").exists(),
        "nothing moved into default dir"
    );
    assert!(
        !prepared.link_warnings.is_empty(),
        "{:?}",
        prepared.link_warnings
    );

    // A symlinked default token destination refuses launch clearly with the path and fix.
    let elsewhere = root.path().join("elsewhere-token");
    std::fs::write(&elsewhere, "{}").unwrap();
    std::fs::remove_file(&default_token).unwrap();
    symlink(&elsewhere, &default_token).unwrap();
    let symlinked = prepare_exec_in(
        envelope(&req, None),
        root.path(),
        root.path(),
        Path::new("/bin/rimz"),
        &machine,
        None,
        &|| Ok(Vec::new()),
        &|| Ok(crate::store::runtime::AuditRows::default()),
        |_, login| crate::agents::account_links::reconcile(login, &ambient, &|| Some(0)),
        &ambient,
        None,
        None,
    );
    let sym_err = match symlinked.outcome {
        Ok(_) => panic!("symlinked default token destination must refuse launch"),
        Err(err) => err.to_string(),
    };
    assert!(
        sym_err.contains(&default_token.display().to_string()),
        "{sym_err}"
    );
    assert!(sym_err.contains("symlink"), "{sym_err}");

    // Host-isolation compile also refuses a symlinked default token destination. It probes
    // bubblewrap first, so a host without user namespaces refuses before the target check.
    if sandbox::preflight(Isolation::Scoped).is_ok() {
        let state = StatePaths::for_project_root(root.path()).unwrap();
        let runtime = RuntimePaths::for_state(&state).unwrap();
        let host_compile_err = match compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &req,
            cwd: root.path(),
            project_root: root.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        }) {
            Ok(_) => panic!("symlinked default token must refuse host-isolation compile"),
            Err(err) => err.to_string(),
        };
        assert!(
            host_compile_err.contains(&default_token.display().to_string()),
            "{host_compile_err}"
        );
        assert!(host_compile_err.contains("symlink"), "{host_compile_err}");
    }

    // A placeholder write failure (directory at the token slot) refuses launch with path and error.
    let bad = tempfile::tempdir().unwrap();
    let bad_named = bad.path().join("accounts/bad");
    let bad_token = bad_named.join("antigravity-oauth-token");
    std::fs::create_dir_all(&bad_token).unwrap();
    let bad_machine: crate::config::MachineConfig = toml::from_str(&format!(
        "[accounts.antigravity.bad]\nhome = '{}'\n",
        bad_named.display()
    ))
    .unwrap();
    let mut bad_req = host_request(
        "antigravity",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    bad_req.identity.params.login = Some("bad".parse().unwrap());
    let bad_ambient = BTreeMap::from([("HOME".into(), bad.path().display().to_string())]);
    let failed = prepare_exec_in(
        envelope(&bad_req, None),
        bad.path(),
        bad.path(),
        Path::new("/bin/rimz"),
        &bad_machine,
        None,
        &|| Ok(Vec::new()),
        &|| Ok(crate::store::runtime::AuditRows::default()),
        |_, login| crate::agents::account_links::reconcile(login, &bad_ambient, &|| Some(0)),
        &bad_ambient,
        None,
        None,
    );
    let err = match failed.outcome {
        Ok(_) => panic!("placeholder failure must refuse launch"),
        Err(err) => err.to_string(),
    };
    assert!(err.contains(&bad_token.display().to_string()), "{err}");
}

#[test]
fn commands_only_home_leaves_subagents_disabled_and_keeps_native_delegation() {
    let root = tempfile::tempdir().unwrap();
    let mut machine: crate::config::MachineConfig =
        toml::from_str("[agents.commands]\nreflect-notes = 'rimz notes'\n").unwrap();
    machine.agents.profiles = toml::from_str("[worker]\nagent = 'claude'\n").unwrap();
    let mut req = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    req.identity.params.profile = Some("worker".into());

    let effective =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
    assert!(effective.profiles.0.contains_key("worker"));
    let (mut rem, _) = reminders(&req, Some(&effective), None);
    rem.mcp_server = Some((PathBuf::from("/bin/rimz"), Vec::new()));
    assert!(
        !rem.built_in_base,
        "worker row without built-in base table must set built_in_base = false"
    );
    assert_eq!(
        rem.subagent_catalog,
        Some(crate::harness::subagent_policy::SubagentCatalog::Disabled)
    );
    assert!(
        !rem.disable_native_subagents(&req),
        "commands-only config must not switch native delegation off"
    );
    let rendered = crate::harness::launch_reminders::render(&req, &rem, root.path(), None);
    assert!(
        rendered.contains("No subagent profile is configured for you"),
        "{rendered}"
    );
    assert!(!rendered.contains("reflect-notes"), "{rendered}");

    machine.subagents.profiles =
        toml::from_str("[explorer]\nagent = 'claude'\ndescription = 'Sweeps.'\n").unwrap();
    let effective_with_subagent =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
    let (mut rem_with_subagent, _) = reminders(&req, Some(&effective_with_subagent), None);
    rem_with_subagent.mcp_server = Some((PathBuf::from("/bin/rimz"), Vec::new()));
    assert!(!rem_with_subagent.built_in_base);
    assert!(
        rem_with_subagent.disable_native_subagents(&req),
        "adding a subagent profile on the same caller must switch native delegation off"
    );
}

#[test]
fn named_grok_launch_unsets_grok_auth_path_while_default_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    let named_home = dir.path().join("grok-work");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(home.join(".grok")).unwrap();
    std::fs::create_dir_all(&named_home).unwrap();
    let project = project.canonicalize().unwrap();
    let id = crate::WorkspaceId::from_project_root(&project);
    let runtime = RuntimePaths::under(id.clone(), &project).unwrap();
    let state = StatePaths::under(id, &project).unwrap();
    let machine = crate::config::MachineConfig {
        accounts: toml::from_str(&format!("[grok.work]\nhome = {named_home:?}\n")).unwrap(),
        ..Default::default()
    };

    for exported in [true, false] {
        let mut ambient = BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("XAI_API_KEY".into(), "shared-api-key".into()),
        ]);
        if exported {
            ambient.insert("GROK_AUTH_PATH".into(), "/srv/other/auth.json".into());
        }

        let mut named_req = ExecRequest::bare_launch(AgentKind::new_unchecked("grok"), Vec::new());
        named_req.identity.params.login = Some("work".parse().unwrap());
        let named_plan = compile(LaunchPlanInputs {
            request: &named_req,
            cwd: &project,
            project_root: &project,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        assert_eq!(
            named_plan
                .process()
                .env
                .get("GROK_HOME")
                .map(String::as_str),
            Some(named_home.to_string_lossy().as_ref()),
            "exported={exported}"
        );
        assert!(
            named_plan.process().unset.contains("GROK_AUTH_PATH"),
            "named grok launch must unset GROK_AUTH_PATH (exported={exported}): {:?}",
            named_plan.process().unset
        );
        assert!(
            !named_plan.process().unset.contains("XAI_API_KEY"),
            "named grok launch keeps XAI_API_KEY fallback (exported={exported})"
        );

        let default_req = ExecRequest::bare_launch(AgentKind::new_unchecked("grok"), Vec::new());
        let default_plan = compile(LaunchPlanInputs {
            request: &default_req,
            cwd: &project,
            project_root: &project,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: None,
            machine: &machine,
            accounts: &machine.accounts,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        assert!(
            !default_plan.process().unset.contains("GROK_AUTH_PATH"),
            "default grok launch must keep GROK_AUTH_PATH (exported={exported}): {:?}",
            default_plan.process().unset
        );
    }
}

#[test]
fn workflow_launches_unset_rimz_workflow_shared() {
    let project = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let keys = [
        "RIMZ_WORKFLOW_RUN",
        "RIMZ_WORKFLOW_DIR",
        "RIMZ_WORKFLOW_FILES",
        "RIMZ_WORKFLOW_SHARED",
        "RIMZ_WORKFLOW_STEP",
    ];
    let ambient: BTreeMap<String, String> = keys
        .iter()
        .map(|key| ((*key).to_owned(), format!("inherited-{key}")))
        .collect();

    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let plan = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &request,
        cwd: project.path(),
        project_root: project.path(),
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: None,
        machine: &machine,
        accounts: &machine.accounts,
        agent_shell: None,
        hibernate: false,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &ambient,
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    for key in keys {
        assert!(
            plan.process().unset.contains(key),
            "provider launch must unset {key}: {:?}",
            plan.process().unset
        );
        assert!(
            !plan.process().env.contains_key(key),
            "provider launch must not set {key}"
        );
    }
}

#[test]
fn definition_env_follows_final_kind_and_settles_skills() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    let custom_claude = home.path().join("custom-claude");
    std::fs::create_dir_all(custom_claude.join("skills/rimz-message")).unwrap();
    std::fs::write(
        custom_claude.join("skills/rimz-message/SKILL.md"),
        "---\nname: rimz-message\ndescription: msg\n---\nbody\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/claude.md"),
        format!(
            "---\ndescription: Claude base\ntools: [Read, Skill]\nenv:\n  CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG: 1\n  \
             CLAUDE_CONFIG_DIR: {}\n  SHARED: claude-base\n---\nClaude.\n",
            custom_claude.display()
        ),
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read, Skill]\nenv:\n  CODEX_BASE_FLAG: 1\n  \
         SHARED: codex-base\n---\nCodex.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/worker.md"),
        "---\ndescription: Claude worker\nharness: claude\nmodel: opus\nenv:\n  \
         SHARED: worker\n  WORKER_KEY: from-worker\n---\nWorker.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("subagents/scout.md"),
        "---\ndescription: Scout\nharness: claude\nenv:\n  SCOUT_KEY: 9\n---\nScout.\n",
    )
    .unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = crate::config::MachineConfig::parse_text(&cfg_path, "", home.path()).unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let compile_one = |request: &ExecRequest| {
        compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            agent_shell: None,
            hibernate: false,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &BTreeMap::new(),
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap()
    };

    // Profile on Claude gets Claude base + worker env (worker wins on SHARED), and skill
    // settlement sees CLAUDE_CONFIG_DIR from definition env so rimz-message stays callable.
    let mut claude_req = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    claude_req.identity.params.profile = Some("worker".into());
    claude_req.skills = Some(vec!["rimz-message".parse().unwrap()]);
    claude_req.seat_consensus_skill = true;
    let claude_plan = compile_one(&claude_req);
    let claude_env = &claude_plan.process().env;
    assert_eq!(
        claude_env
            .get("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(claude_env.get("SHARED").map(String::as_str), Some("worker"));
    assert_eq!(
        claude_env.get("WORKER_KEY").map(String::as_str),
        Some("from-worker")
    );
    assert!(
        claude_plan
            .request
            .skills
            .as_deref()
            .is_some_and(|skills| skills.iter().any(|s| s.as_str() == "rimz-message")),
        "seat skill settlement must read definition env: {:?}",
        claude_plan.request.skills
    );

    // Same Claude profile launched on Codex gets Codex base + worker env, never Claude base.
    let mut codex_req = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
    codex_req.identity.params.profile = Some("worker".into());
    let codex_plan = compile_one(&codex_req);
    let codex_env = &codex_plan.process().env;
    assert_eq!(
        codex_env.get("CODEX_BASE_FLAG").map(String::as_str),
        Some("1")
    );
    assert_eq!(codex_env.get("SHARED").map(String::as_str), Some("worker"));
    assert_eq!(
        codex_env.get("WORKER_KEY").map(String::as_str),
        Some("from-worker")
    );
    assert!(!codex_env.contains_key("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG"));

    // Subagent profile falls back to agent harness base.
    let mut sub_req = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    sub_req.subagent = true;
    sub_req.identity.params.profile = Some("scout".into());
    let sub_plan = compile_one(&sub_req);
    let sub_env = &sub_plan.process().env;
    assert_eq!(
        sub_env
            .get("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(sub_env.get("SCOUT_KEY").map(String::as_str), Some("9"));
}

#[test]
fn definition_env_marker_lifecycle_and_nested_launch_unsets() {
    let marker = crate::harness::launch_reminders::ENV_DEFINITION_ENV_KEYS;
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read, Skill]\nenv:\n  Z_KEY: z-val\n  A_KEY: a-val\n---\nClaude.\n",
    )
    .unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "[harness]\nkeep_warm = '2h'\n").unwrap();
    let machine = crate::config::MachineConfig::parse_text(
        &cfg_path,
        "[harness]\nkeep_warm = '2h'\n",
        home.path(),
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let compile_with = |kind: &str, ambient: &BTreeMap<String, String>| {
        let request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            agent_shell: None,
            hibernate: false,
            isolation: Isolation::Host,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: ambient,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap()
    };

    // Non-empty definition env writes sorted keys-only marker and keeps it out of unset and
    // secret_keys.
    let claude = compile_with("claude", &BTreeMap::new());
    let claude_proc = claude.process();
    assert_eq!(
        claude_proc.env.get(marker).map(String::as_str),
        Some("A_KEY Z_KEY")
    );
    assert!(!claude_proc.unset.contains(marker));
    assert!(!claude_proc.secret_keys.contains(marker));
    assert!(claude_proc.secret_keys.contains("A_KEY"));
    assert!(claude_proc.secret_keys.contains("Z_KEY"));

    // Empty definition env (codex has no base env) omits the marker and unsets it.
    let codex = compile_with("codex", &BTreeMap::new());
    let codex_proc = codex.process();
    assert!(!codex_proc.env.contains_key(marker));
    assert!(codex_proc.unset.contains(marker));

    // Nested launch from a parent carrying RIMZ_DEFINITION_ENV_KEYS unsets every valid listed key
    // it does not set itself, keeps keys it sets (own def env or RimZ long_cache), ignores invalid
    // marker tokens without disabling login-shell wrapping, and lets long_cache run on Pi.
    let ambient = BTreeMap::from([
        (
            marker.to_owned(),
            "PARENT_ONLY A_KEY PI_CACHE_RETENTION -u BAD=KEY".to_owned(),
        ),
        ("PARENT_ONLY".to_owned(), "from-parent".to_owned()),
        ("A_KEY".to_owned(), "from-parent".to_owned()),
        ("PI_CACHE_RETENTION".to_owned(), "short".to_owned()),
    ]);
    let nested_claude = compile_with("claude", &ambient);
    let nc = nested_claude.process();
    assert!(nc.unset.contains("PARENT_ONLY"));
    assert!(nc.unset.contains("PI_CACHE_RETENTION"));
    assert!(!nc.unset.contains("A_KEY"));
    assert!(!nc.unset.contains("-u"));
    assert!(!nc.unset.contains("BAD=KEY"));
    assert_eq!(nc.env.get("A_KEY").map(String::as_str), Some("a-val"));
    assert_eq!(nc.env.get(marker).map(String::as_str), Some("A_KEY Z_KEY"));

    let nested_pi = compile_with("pi", &ambient);
    let np = nested_pi.process();
    assert!(np.unset.contains("PARENT_ONLY"));
    assert!(np.unset.contains("A_KEY"));
    assert!(np.unset.contains(marker));
    assert!(!np.unset.contains("PI_CACHE_RETENTION"));
    assert_eq!(
        np.env.get("PI_CACHE_RETENTION").map(String::as_str),
        Some("long"),
        "parent definition PI_CACHE_RETENTION must not block child's long_cache"
    );
}

#[test]
fn long_cache_preserves_definition_env_retention_over_an_inherited_pair() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    let ambient = BTreeMap::from([
        ("PI_CACHE_RETENTION".into(), "long".into()),
        (
            "RIMZ_LONG_CACHE_ENV".into(),
            "PI_CACHE_RETENTION=long".into(),
        ),
    ]);
    let cases = [
        ("short", false, true),
        ("long", true, true),
        ("long", false, false),
        ("long", false, true),
    ];
    let actual = cases.map(|(value, child, warm)| {
        std::fs::write(
            home.path().join("agents/pi.md"),
            format!("---\ndescription: Pi base\nenv:\n  PI_CACHE_RETENTION: {value}\n---\nPi.\n"),
        )
        .unwrap();
        let cfg_path = home.path().join("config.toml");
        let cfg = if warm {
            "[harness]\nkeep_warm = '2h'\n"
        } else {
            "[harness]\nkeep_warm = 'off'\n"
        };
        std::fs::write(&cfg_path, cfg).unwrap();
        let machine =
            crate::config::MachineConfig::parse_text(&cfg_path, cfg, home.path()).unwrap();
        let effective =
            crate::config::effective::load_with_roots(&machine, project.path(), home.path())
                .unwrap();
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("pi"), Vec::new());
        if child {
            request.identity.params.parent_agent_id = Some("parent".into());
            request.identity.params.launch_depth = Some(1);
        }
        long_cache_env(
            project.path(),
            &machine,
            Some(&effective),
            &request,
            &ambient,
        )
    });
    assert_eq!(
        actual,
        cases.map(|(value, _, _)| (Some(value.into()), false, None, true))
    );
}

#[test]
fn degraded_relaunch_applies_final_kind_base_env_only_not_profile_env() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read, Skill]\nenv:\n  CLAUDE_BASE_KEY: from-base\n---\nClaude.\n",
    )
    .unwrap();
    // Profile exists now, e.g. declared for codex while the saved session is claude (or broken at
    // posture resolution): degrade_to_bare drops the profile posture while params.profile keeps
    // the saved name.
    std::fs::write(
        home.path().join("agents/coder.md"),
        "---\ndescription: Codex coder\nharness: codex\nmodel: gpt-5\ntools: [Read]\nenv:\n  \
         PROFILE_ONLY_KEY: from-profile\n  CLAUDE_BASE_KEY: from-profile\n---\nCoder.\n",
    )
    .unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = crate::config::MachineConfig::parse_text(&cfg_path, "", home.path()).unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();

    // Resolving a claude session whose saved profile `coder` moved to codex with a codex model
    // degrades to bare.
    let claude = AgentKind::new_unchecked("claude");
    let posture = crate::harness::resume::resolve_posture_under(
        crate::harness::resume::PostureRequest {
            record: None,
            profile: Some("coder"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &effective.profiles,
        None,
        &crate::config::Selection::default(),
    );
    assert!(
        posture.degraded.is_some(),
        "expected kind-changed profile to degrade to bare"
    );
    assert!(posture.launch.degraded_to_bare);

    // Cell round-trip preserves degraded_to_bare.
    let cell = posture
        .launch
        .clone()
        .into_cell(claude.clone(), Some("coder".into()));
    let replayed = crate::harness::plan::ResumeLaunchPosture::from(&cell);
    assert!(replayed.degraded_to_bare);

    let mut request = replayed.exec_request(
        claude,
        launch::ExecAction::Resume {
            session_id: "sess-1".into(),
            extra_args: Vec::new(),
        },
    );
    request.identity.params.profile = Some("coder".into());

    // Wire JSON carries only the boolean flag, never env values; non-degraded requests omit it.
    let wire_json = serde_json::to_string(&request).unwrap();
    assert!(
        wire_json.contains("\"degraded_to_bare\":true"),
        "{wire_json}"
    );
    assert!(!wire_json.contains("from-base"), "{wire_json}");
    assert!(!wire_json.contains("from-profile"), "{wire_json}");
    let decoded: ExecRequest = serde_json::from_str(&wire_json).unwrap();
    assert!(decoded.degraded_to_bare);
    let normal_json = serde_json::to_string(&ExecRequest::bare_launch(
        AgentKind::new_unchecked("claude"),
        Vec::new(),
    ))
    .unwrap();
    assert!(
        !normal_json.contains("degraded_to_bare"),
        "false flag must be skipped in JSON: {normal_json}"
    );

    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let plan = compile(LaunchPlanInputs {
        recorded_system_prompt_digest: None,
        request: &decoded,
        cwd: project.path(),
        project_root: project.path(),
        rimz_bin: Path::new("/bin/rimz"),
        runtime: &runtime,
        state: &state,
        effective: Some(&effective),
        machine: &machine,
        accounts: &machine.accounts,
        agent_shell: None,
        hibernate: false,
        isolation: Isolation::Host,
        bwrap: None,
        agents: Ok(&crate::store::runtime::AuditRows::default()),
        ambient_env: &BTreeMap::new(),
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let env = &plan.process().env;
    assert_eq!(
        env.get("CLAUDE_BASE_KEY").map(String::as_str),
        Some("from-base")
    );
    assert!(
        !env.contains_key("PROFILE_ONLY_KEY"),
        "degraded relaunch must skip saved profile env: {env:?}"
    );
}

#[test]
fn compile_respects_machine_allow_routine_rimz_when_effective_is_none() {
    let project = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
    let state = StatePaths::under(id, project.path()).unwrap();
    let request = request("claude", action_with_args("launch", Vec::new()));

    let machine_off: crate::config::MachineConfig =
        toml::from_str("[agents]\nallow-routine-rimz = false").unwrap();
    let machine_on = crate::config::MachineConfig::default();
    let effective_off =
        crate::config::effective::load_with_roots(&machine_off, project.path(), config.path())
            .unwrap();
    let effective_on =
        crate::config::effective::load_with_roots(&machine_on, project.path(), config.path())
            .unwrap();

    let has_routine_allow =
        |machine: &crate::config::MachineConfig,
         effective: Option<&crate::config::effective::LaunchAgents>| {
            let plan = compile(LaunchPlanInputs {
                recorded_system_prompt_digest: None,
                request: &request,
                cwd: project.path(),
                project_root: project.path(),
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective,
                machine,
                accounts: &machine.accounts,
                agent_shell: None,
                hibernate: false,
                isolation: Isolation::Host,
                bwrap: None,
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &BTreeMap::new(),
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
            plan.process()
                .provider_argv
                .windows(2)
                .find(|pair| pair[0] == "--settings")
                .and_then(|pair| serde_json::from_str::<serde_json::Value>(&pair[1]).ok())
                .and_then(|value| value["permissions"]["allow"].as_array().cloned())
                .is_some_and(|allow| {
                    allow
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .any(|entry| entry.contains("rimz "))
                })
        };

    assert!(
        !has_routine_allow(&machine_off, None),
        "allow-routine-rimz = false must withhold routine permissions when effective is None"
    );
    assert!(
        has_routine_allow(&machine_on, None),
        "allow-routine-rimz = true must grant routine permissions when effective is None"
    );
    assert!(
        !has_routine_allow(&machine_on, Some(&effective_off)),
        "effective.allow_routine_rimz = false must override machine when Some"
    );
    assert!(
        has_routine_allow(&machine_off, Some(&effective_on)),
        "effective.allow_routine_rimz = true must override machine when Some"
    );
}

#[test]
fn bracketed_variant_rewrites_base_id_and_leaves_unpinned_builtin_verbatim() {
    let root = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(root.path()),
        root.path(),
    )
    .unwrap();
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("claude"));
    let machine: crate::config::MachineConfig =
        toml::from_str("[models.claude]\nnova = { id = 'claude-nova-6' }\n").unwrap();

    for (requested, expected) in [("nova[1m]", "claude-nova-6[1m]"), ("opus[1m]", "opus[1m]")] {
        let mut req = request(
            "claude",
            action_with_args("launch", vec!["--model".into(), requested.into()]),
        );
        req.identity.params.model = Some(requested.into());
        resolve_model(
            &mut req,
            &machine,
            &runtime,
            &login,
            None,
            None,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(req.identity.params.model.as_deref(), Some(expected));
        assert!(
            req.action
                .extra_args()
                .windows(2)
                .any(|pair| pair == ["--model", expected]),
            "{requested} -> {:?}",
            req.action.extra_args()
        );
    }
}
